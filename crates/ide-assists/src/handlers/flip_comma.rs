use crate::{AssistContext, AssistId, Assists};
use ide_db::defs::Definition;
use syntax::{
    AstNode, Direction, NodeOrToken, SyntaxKind, SyntaxToken, T,
    algo::non_trivia_sibling,
    ast::{self, HasArgList, syntax_factory::SyntaxFactory},
};

// Assist: flip_comma
//
// Flips two comma-separated items.
//
// ```
// fn main() {
//     ((1, 2),$0 (3, 4));
// }
// ```
// ->
// ```
// fn main() {
//     ((3, 4), (1, 2));
// }
// ```
pub(crate) fn flip_comma(acc: &mut Assists, ctx: &AssistContext<'_, '_>) -> Option<()> {
    flip_comma_inner(acc, ctx, false)
}

// Assist: flip_comma_and_usage
//
// Flips two comma-separated parameters and their usage.
//
// ```
// fn foo(a: i32,$0 b: i32) {}
//
// fn bar() {
//     foo(1, 2);
//     foo(3, 4);
// }
// ```
// ->
// ```
// fn foo(b: i32, a: i32) {}
//
// fn bar() {
//     foo(2, 1);
//     foo(4, 3);
// }
// ```
pub(crate) fn flip_comma_and_usage(acc: &mut Assists, ctx: &AssistContext<'_, '_>) -> Option<()> {
    flip_comma_inner(acc, ctx, true)
}

fn flip_comma_inner(
    acc: &mut Assists,
    ctx: &AssistContext<'_, '_>,
    flip_usage: bool,
) -> Option<()> {
    let comma = ctx.find_token_syntax_at_offset(T![,])?;
    let prev = non_trivia_sibling(comma.clone().into(), Direction::Prev)?;
    let next = non_trivia_sibling(comma.clone().into(), Direction::Next)?;

    // Don't apply a "flip" in case of a last comma
    // that typically comes before punctuation
    if next.kind().is_punct() {
        return None;
    }

    // Don't apply a "flip" inside the macro call
    // since macro input are just mere tokens
    if comma.parent_ancestors().any(|it| it.kind() == SyntaxKind::MACRO_CALL) {
        return None;
    }

    // Disallow flipping self parameter.
    if prev.kind() == SyntaxKind::SELF_PARAM {
        return None;
    }

    let parent = comma.parent().unwrap();

    // Disallow flipping usage of anything other than a parameter or tuple field list.
    if flip_usage
        && !ast::ParamList::can_cast(parent.kind())
        && !ast::TupleFieldList::can_cast(parent.kind())
    {
        return None;
    }

    let (assist_id, assist_label) = if flip_usage {
        (AssistId::refactor_rewrite("flip_comma_and_usage"), "Flip comma and usage")
    } else {
        (AssistId::refactor_rewrite("flip_comma"), "Flip comma")
    };

    let target = comma.text_range();

    acc.add(assist_id, assist_label, target, |builder| {
        let editor = builder.make_editor(&parent);

        if let Some(parent) = ast::TokenTree::cast(parent.clone()) {
            // An attribute. It often contains a path followed by a
            // token tree (e.g. `align(2)`), so we have to be smarter.
            let new_tree = flip_tree(parent.clone(), comma, editor.make());
            editor.replace(parent.syntax(), new_tree.syntax());
        } else {
            editor.replace(prev.clone(), next.clone());
            editor.replace(next.clone(), prev.clone());

            if flip_usage {
                if let Some(param_list) = ast::ParamList::cast(parent.clone()) {
                    let prev_param = ast::Param::cast(prev.as_node().unwrap().clone()).unwrap();
                    let prev_index =
                        param_list.params().position(|param| param == prev_param).unwrap()
                            + if param_list.self_param().is_some() { 1 } else { 0 };

                    let definition = Definition::Function(
                        ctx.sema
                            .to_def(&ast::Fn::cast(param_list.syntax().parent().unwrap()).unwrap())
                            .unwrap(),
                    );

                    for (file_id, references) in definition.usages(&ctx.sema).all() {
                        let Some(first_reference) = references.first() else {
                            continue;
                        };

                        let editor =
                            builder.make_editor(first_reference.name.syntax().as_node().unwrap());

                        for reference in references {
                            let mut current = reference.name.syntax().as_node().unwrap().clone();

                            let mut args = None;

                            while let Some(parent) = current.parent() {
                                if let Some(call) = ast::CallExpr::cast(current.clone()) {
                                    args.replace(call.arg_list().unwrap().args().skip(prev_index));
                                    break;
                                }

                                if let Some(method_call) =
                                    ast::MethodCallExpr::cast(current.clone())
                                {
                                    args.replace(
                                        method_call.arg_list().unwrap().args().skip(prev_index - 1),
                                    );
                                    break;
                                }

                                current = parent;
                            }

                            let mut args = args.unwrap();

                            let prev = args.next().unwrap();
                            let next = args.next().unwrap();

                            let prev = prev.syntax();
                            let next = next.syntax();

                            editor.replace(prev.clone(), next.clone());
                            editor.replace(next.clone(), prev.clone());
                        }

                        builder.add_file_edits(file_id.file_id(ctx.db()), editor);
                    }
                }

                if let Some(field_list) = ast::TupleFieldList::cast(parent.clone()) {
                    let prev_field =
                        ast::TupleField::cast(prev.as_node().unwrap().clone()).unwrap();
                    let prev_index =
                        field_list.fields().position(|field| field == prev_field).unwrap();

                    let definition = if let Some(it) =
                        ast::Variant::cast(field_list.syntax().parent().unwrap())
                    {
                        Definition::EnumVariant(ctx.sema.to_def(&it).unwrap())
                    } else if let Some(it) =
                        ast::Struct::cast(field_list.syntax().parent().unwrap())
                    {
                        Definition::Adt(ctx.sema.to_def(&it).unwrap().into())
                    } else {
                        unreachable!()
                    };

                    for (file_id, references) in definition.usages(&ctx.sema).all() {
                        let Some(first_reference) = references.first() else {
                            continue;
                        };

                        let editor =
                            builder.make_editor(first_reference.name.syntax().as_node().unwrap());

                        for reference in references {
                            let mut current = reference.name.syntax().as_node().unwrap().clone();

                            let mut args = None;

                            while let Some(parent) = current.parent() {
                                if let Some(call) = ast::CallExpr::cast(current.clone()) {
                                    args.replace(call.arg_list().unwrap().args().skip(prev_index));
                                    break;
                                }

                                current = parent;
                            }

                            let mut args = args.unwrap();

                            let prev = args.next().unwrap();
                            let next = args.next().unwrap();

                            let prev = prev.syntax();
                            let next = next.syntax();

                            editor.replace(prev.clone(), next.clone());
                            editor.replace(next.clone(), prev.clone());
                        }

                        builder.add_file_edits(file_id.file_id(ctx.db()), editor);
                    }
                }
            }
        }

        builder.add_file_edits(ctx.vfs_file_id(), editor);
    })
}

fn flip_tree(tree: ast::TokenTree, comma: SyntaxToken, make: &SyntaxFactory) -> ast::TokenTree {
    let mut tree_iter = tree.token_trees_and_tokens();
    let before: Vec<_> =
        tree_iter.by_ref().take_while(|it| it.as_token() != Some(&comma)).collect();
    let after: Vec<_> = tree_iter.collect();

    let not_ws = |element: &NodeOrToken<_, SyntaxToken>| match element {
        NodeOrToken::Token(token) => token.kind() != SyntaxKind::WHITESPACE,
        NodeOrToken::Node(_) => true,
    };

    let is_comma = |element: &NodeOrToken<_, SyntaxToken>| match element {
        NodeOrToken::Token(token) => token.kind() == T![,],
        NodeOrToken::Node(_) => false,
    };

    let prev_start_untrimmed = match before.iter().rposition(is_comma) {
        Some(pos) => pos + 1,
        None => 1,
    };
    let prev_end = 1 + before.iter().rposition(not_ws).unwrap();
    let prev_start = prev_start_untrimmed
        + before[prev_start_untrimmed..prev_end].iter().position(not_ws).unwrap();

    let next_start = after.iter().position(not_ws).unwrap();
    let next_end_untrimmed = match after.iter().position(is_comma) {
        Some(pos) => pos,
        None => after.len() - 1,
    };
    let next_end = 1 + after[..next_end_untrimmed].iter().rposition(not_ws).unwrap();

    let result = [
        &before[1..prev_start],
        &after[next_start..next_end],
        &before[prev_end..],
        &[NodeOrToken::Token(comma)],
        &after[..next_start],
        &before[prev_start..prev_end],
        &after[next_end..after.len() - 1],
    ]
    .concat();
    make.token_tree(tree.left_delimiter_token().unwrap().kind(), result)
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::tests::{check_assist, check_assist_not_applicable, check_assist_target};

    #[test]
    fn flip_comma_works_for_function_parameters() {
        check_assist(
            flip_comma,
            r#"fn foo(x: i32,$0 y: Result<(), ()>) {}"#,
            r#"fn foo(y: Result<(), ()>, x: i32) {}"#,
        );

        check_assist_not_applicable(
            flip_comma,
            r#"
struct A;
struct B;
struct C;

impl C {
    fn f(&self,$0 a: A, b: B) {}
}
"#,
        );

        check_assist(
            flip_comma_and_usage,
            r#"
fn foo(a: i32,$0 b: i32) {}

fn bar() {
    foo(1, 2);
    foo(3, 4);
}
"#,
            r#"
fn foo(b: i32, a: i32) {}

fn bar() {
    foo(2, 1);
    foo(4, 3);
}
"#,
        );

        // TODO: Broken for recursive case.
        //         check_assist(
        //             flip_comma_and_usage,
        //             r#"
        // fn foo(a: i32,$0 b: i32) -> i32 {
        //     a + b
        // }

        // fn bar() {
        //     foo(foo(1, 2), foo(3, 4));
        //     foo(foo(5, 6), foo(7, 8));
        // }
        // "#,
        //             r#"
        // fn foo(b: i32, a: i32) -> i32 {
        //     a + b
        // }

        // fn bar() {
        //     foo(foo(4, 3), foo(2, 1));
        //     foo(foo(8, 7), foo(6, 5));
        // }
        // "#,
        //         );

        check_assist(
            flip_comma_and_usage,
            r#"
struct A;
struct B;
struct C;

impl C {
    fn f(&self, a: A,$0 b: B) {}
}

fn g() {
    let x = C;
    let y = C;

    x.f(A, B);
    y.f(A, B);

    C::f(&x, A, B);
    C::f(&y, A, B);
}
"#,
            r#"
struct A;
struct B;
struct C;

impl C {
    fn f(&self, b: B, a: A) {}
}

fn g() {
    let x = C;
    let y = C;

    x.f(B, A);
    y.f(B, A);

    C::f(&x, B, A);
    C::f(&y, B, A);
}
"#,
        );

        check_assist_not_applicable(
            flip_comma_and_usage,
            r#"
struct A;
struct B;
struct C;

impl C {
    fn f(&self,$0 a: A, b: B) {}
}

fn g() {
    let x = C;
    let y = C;

    x.f(A, B);
    y.f(A, B);

    C::f(&x, A, B);
    C::f(&y, A, B);
}
"#,
        );

        check_assist(
            flip_comma_and_usage,
            r#"
fn f(x: Option<i32>,$0 y: Option<i32>) {}

fn g() {
    f(1.checked_add(2), 3.checked_add(4));
    f(1.checked_add(2), 3.checked_add(4));
}
"#,
            r#"
fn f(y: Option<i32>, x: Option<i32>) {}

fn g() {
    f(3.checked_add(4), 1.checked_add(2));
    f(3.checked_add(4), 1.checked_add(2));
}
"#,
        );

        check_assist(
            flip_comma_and_usage,
            r#"
fn f(x: i32,$0 y: i32, z: i32) {}

fn g() {
    f(1 + 2, 3 + 4, 5 + 6);
    f(1 + 2, 3 + 4, 5 + 6);
}
"#,
            r#"
fn f(y: i32, x: i32, z: i32) {}

fn g() {
    f(3 + 4, 1 + 2, 5 + 6);
    f(3 + 4, 1 + 2, 5 + 6);
}
"#,
        );

        check_assist(
            flip_comma_and_usage,
            r#"
fn f(x: i32, y: i32,$0 z: i32) {}

fn g() {
    f(1 + 2, 3 + 4, 5 + 6);
    f(1 + 2, 3 + 4, 5 + 6);
}
"#,
            r#"
fn f(x: i32, z: i32, y: i32) {}

fn g() {
    f(1 + 2, 5 + 6, 3 + 4);
    f(1 + 2, 5 + 6, 3 + 4);
}
"#,
        );
    }

    #[test]
    fn flip_comma_and_usage_works_for_tuple_structs() {
        check_assist(
            flip_comma_and_usage,
            r#"
struct A(i32,$0 i32);

fn main() {
    A(1, 2);
    A(3, 4);
}
"#,
            r#"
struct A(i32, i32);

fn main() {
    A(2, 1);
    A(4, 3);
}
"#,
        );

        check_assist(
            flip_comma_and_usage,
            r#"
struct A(i32,$0 i32, i32);

fn main() {
    A(1, 2, 3);
    A(4, 5, 6);
}
"#,
            r#"
struct A(i32, i32, i32);

fn main() {
    A(2, 1, 3);
    A(5, 4, 6);
}
"#,
        );

        check_assist(
            flip_comma_and_usage,
            r#"
struct A(i32, i32,$0 i32);

fn main() {
    A(1, 2, 3);
    A(4, 5, 6);
}
"#,
            r#"
struct A(i32, i32, i32);

fn main() {
    A(1, 3, 2);
    A(4, 6, 5);
}
"#,
        );
    }

    #[test]
    fn flip_comma_and_usage_works_for_tuple_enum_variants() {
        check_assist(
            flip_comma_and_usage,
            r#"
enum A {
    B(i32,$0 i32),
    C(i32, i32),

fn main() {
    A::B(1, 2);
    A::B(3, 4);

    A::C(1, 2);
    A::C(3, 4);
}
"#,
            r#"
enum A {
    B(i32, i32),
    C(i32, i32),

fn main() {
    A::B(2, 1);
    A::B(4, 3);

    A::C(1, 2);
    A::C(3, 4);
}
"#,
        );

        check_assist(
            flip_comma_and_usage,
            r#"
enum A {
    B(i32, i32),
    C(i32,$0 i32),

fn main() {
    A::B(1, 2);
    A::B(3, 4);

    A::C(1, 2);
    A::C(3, 4);
}
"#,
            r#"
enum A {
    B(i32, i32),
    C(i32, i32),

fn main() {
    A::B(1, 2);
    A::B(3, 4);

    A::C(2, 1);
    A::C(4, 3);
}
"#,
        );
    }

    #[test]
    fn flip_comma_target() {
        check_assist_target(flip_comma, r#"fn foo(x: i32,$0 y: Result<(), ()>) {}"#, ",")
    }

    #[test]
    fn flip_comma_before_punct() {
        // See https://github.com/rust-lang/rust-analyzer/issues/1619
        // "Flip comma" assist shouldn't be applicable to the last comma in enum or struct
        // declaration body.
        check_assist_not_applicable(flip_comma, "pub enum Test { A,$0 }");
        check_assist_not_applicable(flip_comma, "pub struct Test { foo: usize,$0 }");
    }

    #[test]
    fn flip_comma_works() {
        check_assist(
            flip_comma,
            r#"fn main() {((1, 2),$0 (3, 4));}"#,
            r#"fn main() {((3, 4), (1, 2));}"#,
        )
    }

    #[test]
    fn flip_comma_not_applicable_for_macro_input() {
        // "Flip comma" assist shouldn't be applicable inside the macro call
        // See https://github.com/rust-lang/rust-analyzer/issues/7693
        check_assist_not_applicable(flip_comma, r#"bar!(a,$0 b)"#);
    }

    #[test]
    fn flip_comma_attribute() {
        check_assist(
            flip_comma,
            r#"#[repr(align(2),$0 C)] struct Foo;"#,
            r#"#[repr(C, align(2))] struct Foo;"#,
        );
        check_assist(
            flip_comma,
            r#"#[foo(bar, baz(1 + 1),$0 qux, other)] struct Foo;"#,
            r#"#[foo(bar, qux, baz(1 + 1), other)] struct Foo;"#,
        );
    }

    #[test]
    fn flip_comma_attribute_incomplete() {
        check_assist_not_applicable(flip_comma, r#"#[repr(align(2),$0)] struct Foo;"#);
    }
}
