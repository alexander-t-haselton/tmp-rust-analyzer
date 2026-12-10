use crate::{AssistContext, AssistId, Assists};
use ide_db::{
    defs::Definition,
    search::{FileReference, FileReferenceNode},
};
use syntax::{
    AstNode, Direction, NodeOrToken, SyntaxKind, SyntaxToken, T,
    algo::{non_trivia_sibling, skip_whitespace_token},
    ast::{self, HasArgList, HasGenericArgs, HasGenericParams, syntax_factory::SyntaxFactory},
    syntax_editor::{Element, Position, SyntaxEditor},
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

// FIXME: Allow flipping tuple type (argument in function signature or field in struct for example).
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

    // Disallow flipping usage of non-type level lists.
    if flip_usage
        && !ast::ParamList::can_cast(parent.kind())
        && !ast::TupleFieldList::can_cast(parent.kind())
        // FIXME: Support tuple types in more places and patterns.
        && !ast::TupleType::cast(parent.clone()).is_some_and(|it| {
            let Some(parent) = it.syntax().parent() else { return false; };
            let Some(param) = ast::Param::cast(parent.clone()) else {return false;};
            let Some(ast::Pat::IdentPat(_)) = param.pat() else {
                return false;
            };
            true
        })
        && !ast::GenericParamList::cast(parent.clone()).is_some_and(|it| {
            let Some(parent) = it.syntax().parent() else { return false };
            ast::Enum::can_cast(parent.kind())
                || ast::Fn::can_cast(parent.kind())
                || ast::Struct::can_cast(parent.kind())
                || ast::Trait::can_cast(parent.kind())
                || ast::TypeAlias::can_cast(parent.kind())
        })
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
            swap_elements(&editor, &prev, &next);

            if flip_usage {
                if let Some(param_list) = ast::ParamList::cast(parent.clone()) {
                    let prev_param = ast::Param::cast(prev.as_node().unwrap().clone()).unwrap();

                    let prev_index_without_self =
                        param_list.params().position(|param| param == prev_param).unwrap();

                    let prev_index = prev_index_without_self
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
                            if let Some(it) = get_fn_from_file_reference(&reference) {
                                let Some(it) = it.param_list() else {
                                    continue;
                                };

                                let mut params = it.params().skip(prev_index_without_self);

                                let prev = params.next();
                                let next = params.next();

                                try_swap_nodes(&editor, prev, next);
                            } else if let Some(it) = get_call_expr_from_file_reference(&reference) {
                                let Some(it) = it.arg_list() else {
                                    continue;
                                };

                                let mut args = it.args().skip(prev_index);

                                let prev = args.next();
                                let next = args.next();

                                try_swap_nodes(&editor, prev, next);
                            } else if let Some(it) =
                                get_method_call_expr_from_file_reference(&reference)
                            {
                                let Some(it) = it.arg_list() else {
                                    continue;
                                };

                                let mut args = it.args().skip(prev_index_without_self);

                                let prev = args.next();
                                let next = args.next();

                                try_swap_nodes(&editor, prev, next);
                            } else if get_path_expr_from_file_reference(&reference).is_some() {
                                // When call expression is missing parentheses.
                            } else {
                                unreachable!();
                            }
                        }

                        builder.add_file_edits(file_id.file_id(ctx.db()), editor);
                    }
                }

                if let Some(tuple_type) = ast::TupleType::cast(parent.clone()) {
                    let prev_type = ast::Type::cast(prev.as_node().unwrap().clone()).unwrap();
                    let prev_index =
                        tuple_type.fields().position(|tuple_type| tuple_type == prev_type).unwrap();
                    let next_index = prev_index + 1;

                    // FIXME: What can this be?
                    // * Parameter?
                    // * Field?
                    // * Type alias?
                    // * Constant?
                    // * What else?
                    let parameter =
                        ast::Param::cast(tuple_type.syntax().parent().unwrap()).unwrap();

                    // FIXME: Eventually allow something like this.
                    // fn test(all @ (x, y): (i32, i32)) {
                    //     all.0;
                    //     all.1;
                    //     x;
                    //     y;
                    // }
                    if let Some(ast::Pat::IdentPat(ident)) = parameter.pat() {
                        let make = editor.make();

                        let prev_name = make.name_ref(&format!("{prev_index}"));
                        let next_name = make.name_ref(&format!("{next_index}"));

                        let definition = Definition::Local(ctx.sema.to_def(&ident).unwrap());

                        for (file_id, references) in definition.usages(&ctx.sema).all() {
                            let Some(first_reference) = references.first() else {
                                continue;
                            };

                            let editor = builder
                                .make_editor(first_reference.name.syntax().as_node().unwrap());

                            for reference in references {
                                if let Some(field_expr) =
                                    get_field_expr_from_file_reference(&reference)
                                {
                                    let field_name = field_expr.name_ref().unwrap();
                                    let field_index = field_name.as_tuple_field().unwrap();

                                    if field_index == prev_index {
                                        editor.replace(field_name.syntax(), next_name.syntax());
                                    } else if field_index == next_index {
                                        editor.replace(field_name.syntax(), prev_name.syntax())
                                    }
                                }
                            }

                            builder.add_file_edits(file_id.file_id(ctx.db()), editor);
                        }
                    }
                }

                if let Some(field_list) = ast::TupleFieldList::cast(parent.clone()) {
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

                    let prev_field =
                        ast::TupleField::cast(prev.as_node().unwrap().clone()).unwrap();
                    let next_field =
                        ast::TupleField::cast(next.as_node().unwrap().clone()).unwrap();

                    let prev_index =
                        field_list.fields().position(|field| field == prev_field).unwrap();
                    let next_index = prev_index + 1;

                    let prev_field_definition =
                        Definition::Field(ctx.sema.to_def(&prev_field).unwrap());
                    let next_field_definition =
                        Definition::Field(ctx.sema.to_def(&next_field).unwrap());

                    for (file_id, prev_references) in prev_field_definition.usages(&ctx.sema).all()
                    {
                        let Some(first_reference) = prev_references.first() else {
                            continue;
                        };

                        let editor =
                            builder.make_editor(first_reference.name.syntax().as_node().unwrap());

                        for prev_reference in prev_references {
                            let prev = prev_reference.name.syntax();
                            let next = editor
                                .make()
                                .name_ref(next_field_definition.name(ctx.db()).unwrap().as_str())
                                .syntax()
                                .clone();

                            editor.replace(prev, next);
                        }

                        builder.add_file_edits(file_id.file_id(ctx.db()), editor);
                    }

                    for (file_id, next_references) in next_field_definition.usages(&ctx.sema).all()
                    {
                        let Some(first_reference) = next_references.first() else {
                            continue;
                        };

                        let editor =
                            builder.make_editor(first_reference.name.syntax().as_node().unwrap());

                        for next_reference in next_references {
                            let next = next_reference.name.syntax();
                            let prev = editor
                                .make()
                                .name_ref(prev_field_definition.name(ctx.db()).unwrap().as_str())
                                .syntax()
                                .clone();

                            editor.replace(next, prev);
                        }

                        builder.add_file_edits(file_id.file_id(ctx.db()), editor);
                    }

                    for (file_id, references) in definition.usages(&ctx.sema).all() {
                        let Some(first_reference) = references.first() else {
                            continue;
                        };

                        let editor =
                            builder.make_editor(first_reference.name.syntax().as_node().unwrap());

                        for reference in references {
                            if let Some(it) = get_call_expr_from_file_reference(&reference) {
                                let Some(it) = it.arg_list() else {
                                    continue;
                                };

                                let mut args = it.args().skip(prev_index);

                                let prev = args.next();
                                let next = args.next();

                                try_swap_nodes(&editor, prev, next);
                            } else if let Some(struct_pat) =
                                get_tuple_struct_pat_from_file_reference(&reference)
                            {
                                let def_field_count = field_list.fields().count();
                                let pat_field_count = struct_pat.fields().count();

                                let rest_index = struct_pat
                                    .fields()
                                    .position(|pat| ast::RestPat::can_cast(pat.syntax().kind()))
                                    .unwrap_or(pat_field_count);

                                let prev_reverse_index = def_field_count - prev_index;
                                let next_reverse_index = def_field_count - next_index;
                                let rest_reverse_index = pat_field_count - rest_index;

                                let prev_as_underscore = || {
                                    let make = editor.make();

                                    vec![
                                        make.token(T![,]).into(),
                                        make.whitespace(" ").into(),
                                        make.token(T![_]).into(),
                                    ]
                                };

                                let next_as_underscore = || {
                                    let make = editor.make();

                                    vec![
                                        make.token(T![_]).into(),
                                        make.token(T![,]).into(),
                                        make.whitespace(" ").into(),
                                    ]
                                };

                                let pat_contains_non_whitespace_trivia = |pat: &ast::Pat| {
                                    skip_whitespace_token(
                                        pat.syntax().first_token().unwrap().prev_token().unwrap(),
                                        Direction::Prev,
                                    )
                                    .unwrap()
                                    .kind()
                                    .is_trivia()
                                };

                                // T(*, prev, next, *, .., *)
                                if next_index < rest_index {
                                    let mut fields = struct_pat.fields().skip(prev_index);

                                    let prev = fields.next().unwrap();
                                    let next = fields.next().unwrap();

                                    // Remove redundant underscore.
                                    if let ast::Pat::WildcardPat(_) = prev
                                        && next_index + 1 == rest_index
                                        && !pat_contains_non_whitespace_trivia(&next)
                                    {
                                        editor.delete_all(
                                            prev.syntax().clone().into()
                                                ..=next.syntax().prev_sibling_or_token().unwrap(),
                                        );
                                    } else {
                                        swap_nodes(&editor, prev, next);
                                    }
                                }
                                // T(*, .., *, prev, next, *)
                                else if prev_reverse_index < rest_reverse_index {
                                    let mut fields = struct_pat
                                        .fields()
                                        .skip(rest_index + rest_reverse_index - prev_reverse_index);

                                    let prev = fields.next().unwrap();
                                    let next = fields.next().unwrap();

                                    // Remove redundant underscore.
                                    if let ast::Pat::WildcardPat(_) = next
                                        && prev_index - 1 == rest_index
                                        && !pat_contains_non_whitespace_trivia(&next)
                                    {
                                        editor.delete_all(
                                            prev.syntax().next_sibling_or_token().unwrap()
                                                ..=next.syntax().clone().into(),
                                        );
                                    } else {
                                        swap_nodes(&editor, prev, next);
                                    }
                                }
                                // T(*, prev, .., next, *)
                                else if prev_index < rest_index
                                    && next_reverse_index < rest_reverse_index
                                {
                                    let mut fields = struct_pat.fields().skip(prev_index);

                                    let prev = fields.next().unwrap();
                                    let next = fields.nth(1).unwrap();

                                    swap_nodes(&editor, prev, next);
                                }
                                // (*, prev, .., *)
                                else if prev_index < rest_index {
                                    let mut fields = struct_pat.fields().skip(prev_index);

                                    let prev = fields.next().unwrap();

                                    // Insert underscore.
                                    editor.insert_all(
                                        Position::before(prev.syntax()),
                                        next_as_underscore(),
                                    );
                                }
                                // (*, .., next, *)
                                else if next_reverse_index < rest_reverse_index {
                                    let mut fields = struct_pat
                                        .fields()
                                        .skip(rest_index + rest_reverse_index - next_reverse_index);

                                    let next = fields.next().unwrap();

                                    // Insert underscore.
                                    editor.insert_all(
                                        Position::after(next.syntax()),
                                        prev_as_underscore(),
                                    );
                                } else {
                                    // Nothing to do.
                                }
                            } else if get_path_expr_from_file_reference(&reference).is_some() {
                                // When tuple sctruct pattern is missing parentheses.
                            } else {
                                unreachable!();
                            }
                        }

                        builder.add_file_edits(file_id.file_id(ctx.db()), editor);
                    }
                }

                if let Some(param_list) = ast::GenericParamList::cast(parent.clone()) {
                    let prev_param =
                        ast::GenericParam::cast(prev.as_node().unwrap().clone()).unwrap();
                    let prev_index =
                        param_list.generic_params().position(|param| param == prev_param).unwrap();

                    let definition = {
                        let parent = param_list.syntax().parent().unwrap();

                        if let Some(it) = ast::Enum::cast(parent.clone()) {
                            Definition::Adt(ctx.sema.to_def(&it).unwrap().into())
                        } else if let Some(it) = ast::Fn::cast(parent.clone()) {
                            Definition::Function(ctx.sema.to_def(&it).unwrap())
                        } else if let Some(it) = ast::Struct::cast(parent.clone()) {
                            Definition::Adt(ctx.sema.to_def(&it).unwrap().into())
                        } else if let Some(it) = ast::Trait::cast(parent.clone()) {
                            Definition::Trait(ctx.sema.to_def(&it).unwrap())
                        } else if let Some(it) = ast::TypeAlias::cast(parent.clone()) {
                            Definition::TypeAlias(ctx.sema.to_def(&it).unwrap())
                        } else {
                            unreachable!()
                        }
                    };

                    for (file_id, references) in definition.usages(&ctx.sema).all() {
                        let Some(first_reference) = references.first() else {
                            continue;
                        };

                        let editor =
                            builder.make_editor(first_reference.name.syntax().as_node().unwrap());

                        // FIXME: Split this into multiple handlers depending on what kind of definition it is.
                        for reference in references {
                            if let Some(it) = get_assoc_type_arg_from_file_reference(&reference) {
                                let Some(it) = it.generic_arg_list() else {
                                    continue;
                                };

                                let mut args = it.generic_args().skip(prev_index);

                                let prev = args.next();
                                let next = args.next();

                                try_swap_nodes(&editor, prev, next);
                            } else if let Some(it) = get_fn_from_file_reference(&reference) {
                                let Some(it) = it.generic_param_list() else {
                                    continue;
                                };

                                let mut params = it.generic_params().skip(prev_index);

                                let prev = params.next();
                                let next = params.next();

                                try_swap_nodes(&editor, prev, next);
                            } else if let Some(it) = get_type_alias_from_file_reference(&reference)
                            {
                                let Some(it) = it.generic_param_list() else {
                                    continue;
                                };

                                let mut params = it.generic_params().skip(prev_index);

                                let prev = params.next();
                                let next = params.next();

                                try_swap_nodes(&editor, prev, next);
                            } else if let Some(it) =
                                get_path_segment_from_file_reference(&reference)
                            {
                                let Some(it) = it.generic_arg_list() else {
                                    continue;
                                };

                                let mut args = it.generic_args().skip(prev_index);

                                let prev = args.next();
                                let next = args.next();

                                try_swap_nodes(&editor, prev, next);
                            } else {
                                unreachable!();
                            }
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

fn get_assoc_type_arg_from_file_reference(reference: &FileReference) -> Option<ast::AssocTypeArg> {
    let FileReferenceNode::NameRef(name) = &reference.name else {
        return Option::None;
    };

    ast::AssocTypeArg::cast(name.syntax().parent()?)
}

fn get_fn_from_file_reference(reference: &FileReference) -> Option<ast::Fn> {
    let FileReferenceNode::Name(name) = &reference.name else {
        return Option::None;
    };

    ast::Fn::cast(name.syntax().parent()?)
}

fn get_method_call_expr_from_file_reference(
    reference: &FileReference,
) -> Option<ast::MethodCallExpr> {
    let FileReferenceNode::NameRef(name) = &reference.name else {
        return Option::None;
    };

    ast::MethodCallExpr::cast(name.syntax().parent()?)
}

fn get_path_segment_from_file_reference(reference: &FileReference) -> Option<ast::PathSegment> {
    let FileReferenceNode::NameRef(name) = &reference.name else {
        return Option::None;
    };

    ast::PathSegment::cast(name.syntax().parent()?)
}

fn get_type_alias_from_file_reference(reference: &FileReference) -> Option<ast::TypeAlias> {
    let FileReferenceNode::Name(name) = &reference.name else {
        return Option::None;
    };

    ast::TypeAlias::cast(name.syntax().parent()?)
}

fn get_path_from_file_reference(reference: &FileReference) -> Option<ast::Path> {
    get_path_segment_from_file_reference(reference).map(|it| it.parent_path())
}

fn get_path_expr_from_file_reference(reference: &FileReference) -> Option<ast::PathExpr> {
    ast::PathExpr::cast(get_path_from_file_reference(reference)?.syntax().parent()?)
}

fn get_call_expr_from_file_reference(reference: &FileReference) -> Option<ast::CallExpr> {
    ast::CallExpr::cast(get_path_expr_from_file_reference(reference)?.syntax().parent()?)
}

fn get_field_expr_from_file_reference(reference: &FileReference) -> Option<ast::FieldExpr> {
    ast::FieldExpr::cast(get_path_expr_from_file_reference(reference)?.syntax().parent()?)
}

fn get_tuple_struct_pat_from_file_reference(
    reference: &FileReference,
) -> Option<ast::TupleStructPat> {
    ast::TupleStructPat::cast(get_path_from_file_reference(reference)?.syntax().parent()?)
}

fn swap_elements<A, B>(editor: &SyntaxEditor, a: A, b: B)
where
    A: Clone + Element,
    B: Clone + Element,
{
    editor.replace(a.clone(), b.clone());
    editor.replace(b, a);
}

fn swap_nodes<A, B>(editor: &SyntaxEditor, a: A, b: B)
where
    A: AstNode,
    B: AstNode,
{
    let a = a.syntax();
    let b = b.syntax();

    swap_elements(editor, a, b)
}

fn try_swap_nodes<A, B>(editor: &SyntaxEditor, a: Option<A>, b: Option<B>) -> Option<()>
where
    A: AstNode,
    B: AstNode,
{
    a.zip(b).map(|(a, b)| swap_nodes(editor, a, b))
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
    foo(1);
    foo();
    foo;
}
"#,
            r#"
fn foo(b: i32, a: i32) {}

fn bar() {
    foo(2, 1);
    foo(4, 3);
    foo(1);
    foo();
    foo;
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

        check_assist(
            flip_comma_and_usage,
            r#"
struct A;
struct B;
struct C;

impl C {
    fn f(a: A,$0 b: B) {}
}

fn g() {
    let x = C;
    let y = C;

    x.f(B);
    y.f(B);

    C::f(A, B);
    C::f(A, B);
}
"#,
            r#"
struct A;
struct B;
struct C;

impl C {
    fn f(b: B, a: A) {}
}

fn g() {
    let x = C;
    let y = C;

    x.f(B);
    y.f(B);

    C::f(B, A);
    C::f(B, A);
}
"#,
        );

        check_assist(
            flip_comma_and_usage,
            r#"
struct A;
struct B;
struct C;
struct D;

impl D {
    fn f(a: A, b: B,$0 c: C) {}
}

fn g() {
    let x = D;
    let y = D;

    x.f(B, C);
    y.f(B, C);

    D::f(A, B, C);
    D::f(A, B, C);
}
"#,
            r#"
struct A;
struct B;
struct C;
struct D;

impl D {
    fn f(a: A, c: C, b: B) {}
}

fn g() {
    let x = D;
    let y = D;

    x.f(B, C);
    y.f(B, C);

    D::f(A, C, B);
    D::f(A, C, B);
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
    A(1);
    A();
    A;

    let a = A(1, 2);

    a.0;
    a.0;
    a.1;
    a.1;
}
"#,
            r#"
struct A(i32, i32);

fn main() {
    A(2, 1);
    A(4, 3);
    A(1);
    A();
    A;

    let a = A(2, 1);

    a.1;
    a.1;
    a.0;
    a.0;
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
}

fn main() {
    A::B(1, 2);
    A::B(3, 4);

    A::C(1, 2);
    A::C(3, 4);

    let x = match b {
        A::B(x, y) => x,
        A::C(x, y) => x,
    };

    let y = match b {
        A::B(x, y) => y,
        A::C(x, y) => y,
    };
}
"#,
            r#"
enum A {
    B(i32, i32),
    C(i32, i32),
}

fn main() {
    A::B(2, 1);
    A::B(4, 3);

    A::C(1, 2);
    A::C(3, 4);

    let x = match b {
        A::B(y, x) => x,
        A::C(x, y) => x,
    };

    let y = match b {
        A::B(y, x) => y,
        A::C(x, y) => y,
    };
}
"#,
        );

        check_assist(
            flip_comma_and_usage,
            r#"
enum A {
    B(i32, i32),
    C(i32,$0 i32),
}

fn main() {
    A::B(1, 2);
    A::B(3, 4);

    A::C(1, 2);
    A::C(3, 4);

    let x = match b {
        A::B(x, y) => x,
        A::C(x, y) => x,
    };

    let y = match b {
        A::B(x, y) => y,
        A::C(x, y) => y,
    };
}
"#,
            r#"
enum A {
    B(i32, i32),
    C(i32, i32),
}

fn main() {
    A::B(1, 2);
    A::B(3, 4);

    A::C(2, 1);
    A::C(4, 3);

    let x = match b {
        A::B(x, y) => x,
        A::C(y, x) => x,
    };

    let y = match b {
        A::B(x, y) => y,
        A::C(y, x) => y,
    };
}
"#,
        );
    }

    #[test]
    fn flip_comma_and_usage_works_for_tuple_type() {
        check_assist(
            flip_comma_and_usage,
            r#"
fn foo<A, B>(x: (A,$0 B)) -> (B, A) {
    (x.1, x.0)
}

fn bar() {
    foo((1, 2));
    foo((3, 4));
}
"#,
            r#"
fn foo<A, B>(x: (B, A)) -> (B, A) {
    (x.0, x.1)
}

fn bar() {
    foo((1, 2));
    foo((3, 4));
}
"#,
        );
    }

    #[test]
    fn flip_comma_and_usage_works_for_generic_param_list() {
        check_assist(
            flip_comma_and_usage,
            r#"
struct A;
struct B;
struct C;
struct D;

fn foo<X,$0 Y>(x: X, y: Y) -> (X, Y) {
    (x, y)
}

fn bar() {
    foo::<A, B>(A, B);
    foo::<C, D>(C, D);
    foo::<A, _>(A, B);
    foo::<_, B>(A, B);
    foo::<A>(A, B);
    foo::<>(A, B);
    foo(A, B);
}
"#,
            r#"
struct A;
struct B;
struct C;
struct D;

fn foo<Y, X>(x: X, y: Y) -> (X, Y) {
    (x, y)
}

fn bar() {
    foo::<B, A>(A, B);
    foo::<D, C>(C, D);
    foo::<_, A>(A, B);
    foo::<B, _>(A, B);
    foo::<A>(A, B);
    foo::<>(A, B);
    foo(A, B);
}
"#,
        );

        check_assist_not_applicable(
            flip_comma_and_usage,
            r#"
struct A;
struct B;

fn foo<X, Y>(x: X, y: Y) -> (X, Y) {
    (x, y)
}

fn bar() {
    foo::<A,$0 B>(A, B);
}
"#,
        );

        check_assist_not_applicable(
            flip_comma_and_usage,
            r#"
struct Pair<L, R> {
    l: L,
    r: R,
}

impl<A,$0 B> Pair<A, B> {}
"#,
        );

        check_assist(
            flip_comma_and_usage,
            r#"
struct Pair<L,$0 R> {
    l: L,
    r: R,
}

impl<A, B> Pair<A, B> {}
impl<C, D> Pair<C, D> {}

struct Test<A, B, C, D> {
    x: Pair<A, B>,
    y: Pair<C, D>,
    z: Pair<A>,
    w: Pair<>,
    v: Pair,
}

struct A;
struct B;
struct C;
struct D;

fn main() {
    let _: Pair<A, B> = Pair { l: A, r: B };
    let _: Pair<C, D> = Pair { l: C, r: D };
    let _: Pair<A, _> = Pair { l: A, r: B };
    let _: Pair<_, B> = Pair { l: A, r: B };
    let _: Pair<A> = Pair { l: A, r: B };
    let _: Pair<> = Pair { l: A, r: B };
    let _: Pair = Pair { l: A, r: B };
}
"#,
            r#"
struct Pair<R, L> {
    l: L,
    r: R,
}

impl<A, B> Pair<B, A> {}
impl<C, D> Pair<D, C> {}

struct Test<A, B, C, D> {
    x: Pair<B, A>,
    y: Pair<D, C>,
    z: Pair<A>,
    w: Pair<>,
    v: Pair,
}

struct A;
struct B;
struct C;
struct D;

fn main() {
    let _: Pair<B, A> = Pair { l: A, r: B };
    let _: Pair<D, C> = Pair { l: C, r: D };
    let _: Pair<_, A> = Pair { l: A, r: B };
    let _: Pair<B, _> = Pair { l: A, r: B };
    let _: Pair<A> = Pair { l: A, r: B };
    let _: Pair<> = Pair { l: A, r: B };
    let _: Pair = Pair { l: A, r: B };
}
"#,
        );

        check_assist(
            flip_comma_and_usage,
            r#"
enum Either<L,$0 R> {
    L(L),
    R(R),
}

struct Test<A, B, C, D> {
    x: Either<A, B>,
    y: Either<C, D>,
}

struct A;
struct B;
struct C;
struct D;

fn main() {
    let _: Either<A, B> = Pair::L(A);
    let _: Either<A, B> = Pair::R(B);
    let _: Either<C, D> = Pair::L(C);
    let _: Either<C, D> = Pair::R(D);
    let _: Either<A, _> = Pair::L(A);
    let _: Either<_, B> = Pair::R(B);
    let _: Either<A> = Pair::L(A);
    let _: Either<> = Pair::L(A);
    let _: Either = Pair::L(A);
}
"#,
            r#"
enum Either<R, L> {
    L(L),
    R(R),
}

struct Test<A, B, C, D> {
    x: Either<B, A>,
    y: Either<D, C>,
}

struct A;
struct B;
struct C;
struct D;

fn main() {
    let _: Either<B, A> = Pair::L(A);
    let _: Either<B, A> = Pair::R(B);
    let _: Either<D, C> = Pair::L(C);
    let _: Either<D, C> = Pair::R(D);
    let _: Either<_, A> = Pair::L(A);
    let _: Either<B, _> = Pair::R(B);
    let _: Either<A> = Pair::L(A);
    let _: Either<> = Pair::L(A);
    let _: Either = Pair::L(A);
}
"#,
        );

        check_assist(
            flip_comma_and_usage,
            r#"
trait Trait<X,$0 Y> {
    type Out<Z, W>;

    fn foo<Z, W>(x: X, y: Y) -> Self::Out<Z, W>;
}

struct Test<T, U>
where
    T: Trait<A, B, Out<C, D> = (C, D)>,
    U: Trait<C, D, Out<A, B> = (A, B)>,
{
    t: T,
    u: U,
}

struct A;
struct B;
struct C;
struct D;

impl Trait<A, B> for () {
    type Out<Z, W> = (Z, W);

    fn foo<Z, W>(x: A, y: B) -> Self::Out<Z, W> {
        todo!()
    }
}
"#,
            r#"
trait Trait<Y, X> {
    type Out<Z, W>;

    fn foo<Z, W>(x: X, y: Y) -> Self::Out<Z, W>;
}

struct Test<T, U>
where
    T: Trait<B, A, Out<C, D> = (C, D)>,
    U: Trait<D, C, Out<A, B> = (A, B)>,
{
    t: T,
    u: U,
}

struct A;
struct B;
struct C;
struct D;

impl Trait<B, A> for () {
    type Out<Z, W> = (Z, W);

    fn foo<Z, W>(x: A, y: B) -> Self::Out<Z, W> {
        todo!()
    }
}
"#,
        );

        check_assist(
            flip_comma_and_usage,
            r#"
trait Trait<X, Y> {
    type Out<Z,$0 W>;

    fn foo<Z, W>(x: X, y: Y) -> Self::Out<Z, W>;
}

struct Test<T, U>
where
    T: Trait<A, B, Out<C, D> = (C, D)>,
    U: Trait<C, D, Out<A, B> = (A, B)>,
{
    t: T,
    u: U,
}

struct A;
struct B;
struct C;
struct D;

impl Trait<A, B> for () {
    type Out<Z, W> = (Z, W);

    fn foo<Z, W>(x: A, y: B) -> Self::Out<Z, W> {
        todo!()
    }
}
"#,
            r#"
trait Trait<X, Y> {
    type Out<W, Z>;

    fn foo<Z, W>(x: X, y: Y) -> Self::Out<W, Z>;
}

struct Test<T, U>
where
    T: Trait<A, B, Out<D, C> = (C, D)>,
    U: Trait<C, D, Out<B, A> = (A, B)>,
{
    t: T,
    u: U,
}

struct A;
struct B;
struct C;
struct D;

impl Trait<A, B> for () {
    type Out<W, Z> = (Z, W);

    fn foo<Z, W>(x: A, y: B) -> Self::Out<W, Z> {
        todo!()
    }
}
"#,
        );

        check_assist(
            flip_comma_and_usage,
            r#"
trait Trait {
    fn foo<T,$0 U>(t: T, u: U) -> (T, U);
}

struct A;
struct B;

impl Trait for A {
    fn foo<T, U>(t: T, u: U) -> (T, U) {
        (t, u)
    }
}

impl Trait for B {
    fn foo<T, U>(t: T, u: U) -> (T, U) {
        (t, u)
    }
}
"#,
            r#"
trait Trait {
    fn foo<U, T>(t: T, u: U) -> (T, U);
}

struct A;
struct B;

impl Trait for A {
    fn foo<U, T>(t: T, u: U) -> (T, U) {
        (t, u)
    }
}

impl Trait for B {
    fn foo<U, T>(t: T, u: U) -> (T, U) {
        (t, u)
    }
}
"#,
        );
    }

    #[test]
    fn flip_comma_and_usage_works_for_tuple_struct_patterns() {
        check_assist(
            flip_comma_and_usage,
            r#"
struct T(i32,$0 i32, i32, i32);

fn main() {
    let T(a, b, c, d) = T(1, 2, 3, 4) else {
        return;
    };
}
"#,
            r#"
struct T(i32, i32, i32, i32);

fn main() {
    let T(b, a, c, d) = T(2, 1, 3, 4) else {
        return;
    };
}
"#,
        );

        check_assist(
            flip_comma_and_usage,
            r#"
struct T(i32, i32,$0 i32, i32);

fn main() {
    let T(a, b, c, d) = T(1, 2, 3, 4) else {
        return;
    };
}
"#,
            r#"
struct T(i32, i32, i32, i32);

fn main() {
    let T(a, c, b, d) = T(1, 3, 2, 4) else {
        return;
    };
}
"#,
        );

        check_assist(
            flip_comma_and_usage,
            r#"
struct T(i32,$0 i32, i32, i32);

fn main() {
    let T(a, b, ..) = T(1, 2, 3, 4) else {
        return;
    };
}
"#,
            r#"
struct T(i32, i32, i32, i32);

fn main() {
    let T(b, a, ..) = T(2, 1, 3, 4) else {
        return;
    };
}
"#,
        );

        check_assist(
            flip_comma_and_usage,
            r#"
struct T(i32, i32, i32,$0 i32);

fn main() {
    let T(a, .., c, d) = T(1, 2, 3, 4) else {
        return;
    };
}
"#,
            r#"
struct T(i32, i32, i32, i32);

fn main() {
    let T(a, .., d, c) = T(1, 2, 4, 3) else {
        return;
    };
}
"#,
        );

        check_assist(
            flip_comma_and_usage,
            r#"
struct T(i32, i32,$0 i32, i32);

fn main() {
    let T(a, b, .., c, d) = T(1, 2, 3, 4) else {
        return;
    };
}
"#,
            r#"
struct T(i32, i32, i32, i32);

fn main() {
    let T(a, c, .., b, d) = T(1, 3, 2, 4) else {
        return;
    };
}
"#,
        );

        check_assist(
            flip_comma_and_usage,
            r#"
struct T(i32,$0 i32, i32, i32);

fn main() {
    let T(a, .., d) = T(1, 2, 3, 4) else {
        return;
    };
}
"#,
            r#"
struct T(i32, i32, i32, i32);

fn main() {
    let T(_, a, .., d) = T(2, 1, 3, 4) else {
        return;
    };
}
"#,
        );

        check_assist(
            flip_comma_and_usage,
            r#"
        struct T(i32,$0 i32, i32, i32);

        fn main() {
            let T(_, b, .., d) = T(1, 2, 3, 4) else {
                return;
            };
        }
        "#,
            r#"
        struct T(i32, i32, i32, i32);

        fn main() {
            let T(b, .., d) = T(2, 1, 3, 4) else {
                return;
            };
        }
        "#,
        );

        check_assist(
            flip_comma_and_usage,
            r#"
struct T(i32,$0 i32, i32, i32);

fn main() {
    let T(/*x*/ _, /*y*/ b, /*z*/ .., d) = T(1, 2, 3, 4) else {
        return;
    };
}
"#,
            r#"
struct T(i32, i32, i32, i32);

fn main() {
    let T(/*x*/ b, /*y*/ _, /*z*/ .., d) = T(2, 1, 3, 4) else {
        return;
    };
}
"#,
        );

        check_assist(
            flip_comma_and_usage,
            r#"
struct T(i32, i32, i32,$0 i32);

fn main() {
    let T(a, .., d) = T(1, 2, 3, 4) else {
        return;
    };
}
"#,
            r#"
struct T(i32, i32, i32, i32);

fn main() {
    let T(a, .., d, _) = T(1, 2, 4, 3) else {
        return;
    };
}
"#,
        );

        check_assist(
            flip_comma_and_usage,
            r#"
struct T(i32, i32, i32,$0 i32);

fn main() {
    let T(a, .., c, _) = T(1, 2, 3, 4) else {
        return;
    };
}
"#,
            r#"
struct T(i32, i32, i32, i32);

fn main() {
    let T(a, .., c) = T(1, 2, 4, 3) else {
        return;
    };
}
"#,
        );

        check_assist(
            flip_comma_and_usage,
            r#"
struct T(i32, i32, i32,$0 i32);

fn main() {
    let T(a, /*x*/ .., /*y*/ c, /*z*/ _) = T(1, 2, 3, 4) else {
        return;
    };
}
"#,
            r#"
struct T(i32, i32, i32, i32);

fn main() {
    let T(a, /*x*/ .., /*y*/ _, /*z*/ c) = T(1, 2, 4, 3) else {
        return;
    };
}
"#,
        );

        check_assist(
            flip_comma_and_usage,
            r#"
enum Test {
	A(i32, i32, i32,$0 i32, i32),
	B(i32, i32, i32, i32, i32),
}

fn foo() {
	if let Test::A(1, 2, .., 5) = Test::A(1, 2, 3, 4, 5) {}
}
"#,
            r#"
enum Test {
	A(i32, i32, i32, i32, i32),
	B(i32, i32, i32, i32, i32),
}

fn foo() {
	if let Test::A(1, 2, .., 5) = Test::A(1, 2, 4, 3, 5) {}
}
"#,
        );
    }

    #[test]
    fn flip_comma_and_usage_works_for_traits() {
        check_assist(
            flip_comma_and_usage,
            r#"
trait Trait {
    fn foo(&self, a: A,$0 b: B);
}

struct A;
struct B;
struct C;
struct D;

impl Trait for C { fn foo(&self, a: A, b: B) {} }
impl Trait for D { fn foo(&self, a: A, b: B) {} }

fn main() {
    C.foo(A, B);
    D.foo(A, B);

    C::foo(&C, A, B);
    D::foo(&D, A, B);
}
"#,
            r#"
trait Trait {
    fn foo(&self, b: B, a: A);
}

struct A;
struct B;
struct C;
struct D;

impl Trait for C { fn foo(&self, b: B, a: A) {} }
impl Trait for D { fn foo(&self, b: B, a: A) {} }

fn main() {
    C.foo(B, A);
    D.foo(B, A);

    C::foo(&C, B, A);
    D::foo(&D, B, A);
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
