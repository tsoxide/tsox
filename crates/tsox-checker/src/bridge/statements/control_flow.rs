use oxc_ast::ast::{
    DoWhileStatement, Expression, ForInStatement, ForOfStatement, ForStatement, ForStatementLeft,
    IfStatement, LabeledStatement, Statement, SwitchStatement, TryStatement, WhileStatement,
};
use oxc_semantic::Scoping;
use oxc_span::{GetSpan, Span};

use crate::arena::TypeId;
use crate::types::Type;

use super::super::context::CheckContext;
use super::super::expressions::infer_expression_type;
use super::super::narrow::{switch_discriminant, switch_is_exhaustive};
use super::{
    bind_pattern, check_block_statements, check_statement, check_variable_declaration,
    statement_leaves_flow_with,
};

// What a read after the branches sees is the flow walk's to answer; this only checks them.
pub(super) fn check_if_statement(
    if_stmt: &IfStatement,
    scoping: &Scoping,
    ctx: &mut CheckContext<'_, '_>,
) {
    // Snapshot the tautology set BEFORE the test is evaluated, since evaluating the test runs
    // `widen_if_narrowed`, which adds the test's tautology names to the set. The snapshot lets
    // `check_if_statement` restore the pre-test state when the code after this `if` is
    // reachable, so a tautology in this test does not suppress a later, reachable comparison.
    let tautologies_before = ctx.tautology_compared_names.clone();

    let test_type = infer_expression_type(&if_stmt.test, scoping, ctx);
    super::super::expressions::check_truthiness(&if_stmt.test, test_type, ctx);

    check_statement(&if_stmt.consequent, scoping, ctx);
    let consequent_always_exits = statement_leaves_flow_with(scoping, ctx, &if_stmt.consequent);
    let alternate_always_exits = match &if_stmt.alternate {
        Some(alternate) => {
            check_statement(alternate, scoping, ctx);
            statement_leaves_flow_with(scoping, ctx, alternate)
        }
        None => false,
    };

    // Keep the tautology set only when the code after this `if` is dead — i.e. exactly one
    // branch always exits and the other does not, so flow falls into the non-exiting branch
    // and never reaches the statement after the `if`. In every other case (both branches
    // fall through, or both exit) the next statement is either reachable or unreachable for
    // unrelated reasons, and the tautology must not suppress a later comparison.
    let next_is_dead = (consequent_always_exits && !alternate_always_exits)
        || (!consequent_always_exits && alternate_always_exits);
    if !next_is_dead {
        ctx.tautology_compared_names.replace(tautologies_before);
    }
}

// Checks a loop. A read in it is answered by the flow walk, which follows the back edge
// itself; but a type the loop infers (a `let` assigned from a variable the loop also
// writes) is only registered once its statement has been checked. So a loop that writes
// anything is first walked silently, and then for real. A loop inside such a silent pass
// is walked once, which keeps nesting linear.
fn run_loop(
    ctx: &mut CheckContext<'_, '_>,
    span: Span,
    mut pass: impl FnMut(&mut CheckContext<'_, '_>),
) {
    if !ctx.loop_probe && !ctx.writes.written_in(span.start, span.end).is_empty() {
        // The same body is checked again below, so what this pass reports would
        // otherwise be reported twice.
        ctx.loop_probe = true;
        ctx.speculate(crate::bridge::InferSite::LoopPass, &mut pass);
        ctx.loop_probe = false;
    }
    pass(ctx);
}

pub(super) fn check_while_statement(
    while_stmt: &WhileStatement,
    scoping: &Scoping,
    ctx: &mut CheckContext<'_, '_>,
) {
    run_loop(ctx, while_stmt.span(), |ctx| {
        let test_type = infer_expression_type(&while_stmt.test, scoping, ctx);
        super::super::expressions::check_truthiness(&while_stmt.test, test_type, ctx);
        check_statement(&while_stmt.body, scoping, ctx);
    });
}

pub(super) fn check_for_statement(
    for_stmt: &ForStatement,
    scoping: &Scoping,
    ctx: &mut CheckContext<'_, '_>,
) {
    if let Some(oxc_ast::ast::ForStatementInit::VariableDeclaration(decl)) = &for_stmt.init {
        check_variable_declaration(decl, scoping, ctx);
    }
    run_loop(ctx, for_stmt.span(), |ctx| {
        if let Some(test) = &for_stmt.test {
            let test_type = infer_expression_type(test, scoping, ctx);
            super::super::expressions::check_truthiness(test, test_type, ctx);
        }
        check_statement(&for_stmt.body, scoping, ctx);
        if let Some(update) = &for_stmt.update {
            infer_expression_type(update, scoping, ctx);
        }
    });
}

pub(super) fn check_do_while_statement(
    do_while: &DoWhileStatement,
    scoping: &Scoping,
    ctx: &mut CheckContext<'_, '_>,
) {
    run_loop(ctx, do_while.span(), |ctx| {
        check_statement(&do_while.body, scoping, ctx);
        let test_type = infer_expression_type(&do_while.test, scoping, ctx);
        super::super::expressions::check_truthiness(&do_while.test, test_type, ctx);
    });
}

// What `for (const x of xs)` binds x to. An array gives its element type; a string gives
// string; anything else (a Set, a Map, a generator, a union) is not modelled and gives
// `any`, so a gap in the model never becomes an error on the source.
fn for_of_element_type(iterable: TypeId, ctx: &mut CheckContext<'_, '_>) -> TypeId {
    if let Type::Tuple(elements) = ctx.arena.get(iterable).clone() {
        // Whatever any of the elements is; an optional one is not skipped, it is a value
        // (or `undefined`) when the loop reaches it.
        return super::super::expressions::tuple_element_union(&mut ctx.arena, &elements, true);
    }
    match ctx.arena.get(iterable) {
        Type::Array(element) => *element,
        _ if iterable == ctx.arena.string() => ctx.arena.string(),
        _ => ctx.arena.any(),
    }
}

pub(super) fn check_for_of_statement(
    for_of: &ForOfStatement,
    scoping: &Scoping,
    ctx: &mut CheckContext<'_, '_>,
) {
    let iterable = infer_expression_type(&for_of.right, scoping, ctx);
    let element = for_of_element_type(iterable, ctx);
    if holds_a_non_iterable(&ctx.arena, iterable) {
        ctx.error(
            crate::diagnostic_messages::messages::array_destructuring_requires_array(
                &ctx.arena, iterable,
            ),
            for_of.right.span(),
        );
    }
    // `for (x of xs)` / `for (o.p of xs)` assigns each element to an existing target, so an
    // element the target cannot hold is TS2322 on the target (tsc reports it at the left
    // side). A declaration on the left is bound instead, and a destructuring target is
    // left unchecked (`resolve_assignment_target_type` returns `None` for it).
    if let Some(target) = for_of.left.as_assignment_target()
        && let Some(target_type) =
            super::super::expressions::resolve_assignment_target_type(target, scoping, ctx)
        && target_type != ctx.arena.any()
        && !ctx.is_assignable_instantiating(element, target_type)
    {
        let message = crate::diagnostic_messages::messages::declared_type_mismatch(
            &ctx.arena,
            element,
            target_type,
        );
        ctx.error(message, target.span());
    }
    check_for_each(
        for_of.span(),
        &for_of.left,
        &for_of.body,
        element,
        scoping,
        ctx,
    );
}

// Whether a `for..of` source is made of primitives and arrays with a number, boolean or symbol
// among them. Anything else is left alone, and so is `null` or `undefined`, which tsc words
// differently.
fn holds_a_non_iterable(arena: &crate::arena::TypeArena, type_id: TypeId) -> bool {
    use crate::types::Type;
    let never_iterable = |id: TypeId| {
        matches!(
            arena.get(id),
            Type::Number | Type::Boolean | Type::NumberLiteral(_) | Type::BooleanLiteral(_)
        )
    };
    match arena.get(type_id) {
        Type::Union(members) => {
            members.iter().any(|&m| never_iterable(m))
                && members.iter().all(|&m| {
                    never_iterable(m)
                        || matches!(
                            arena.get(m),
                            Type::String | Type::StringLiteral(_) | Type::Array(_)
                        )
                })
        }
        _ => never_iterable(type_id),
    }
}

pub(super) fn check_for_in_statement(
    for_in: &ForInStatement,
    scoping: &Scoping,
    ctx: &mut CheckContext<'_, '_>,
) {
    infer_expression_type(&for_in.right, scoping, ctx);
    let key = ctx.arena.string();
    check_for_each(for_in.span(), &for_in.left, &for_in.body, key, scoping, ctx);
}

// `for (const x of xs)` and `for (const k in o)`.
fn check_for_each(
    span: Span,
    left: &ForStatementLeft,
    body: &Statement,
    element: TypeId,
    scoping: &Scoping,
    ctx: &mut CheckContext<'_, '_>,
) {
    run_loop(ctx, span, |ctx| {
        if let ForStatementLeft::VariableDeclaration(decl) = left {
            for declarator in &decl.declarations {
                bind_pattern(&declarator.id, element, scoping, ctx);
            }
        }
        check_statement(body, scoping, ctx);
    });
}

// `label: statement`.
pub(super) fn check_labeled_statement(
    labeled: &LabeledStatement,
    scoping: &Scoping,
    ctx: &mut CheckContext<'_, '_>,
) {
    // TS1344: a label may prefix a real statement (a loop, `if`, block, expression statement,
    // ...), but not a declaration. tsc reports "A label is not allowed here." once per chain,
    // on the innermost label whose body is the declaration -- so fire only when the body is
    // *directly* the declaration, not another labeled statement (the recursion below reaches
    // that innermost one). `let`-bodies usually do not reach here: oxc rejects a lexical
    // declaration as a labeled body in some contexts, which is a separate parser gap.
    if matches!(
        &labeled.body,
        Statement::VariableDeclaration(_)
            | Statement::FunctionDeclaration(_)
            | Statement::ClassDeclaration(_)
    ) {
        ctx.error(
            crate::diagnostic_messages::messages::label_not_allowed_here(),
            labeled.label.span,
        );
    }
    check_statement(&labeled.body, scoping, ctx);
}

pub(super) fn check_try_statement(
    try_stmt: &TryStatement,
    scoping: &Scoping,
    ctx: &mut CheckContext<'_, '_>,
) {
    check_block_statements(&try_stmt.block.body, scoping, ctx);
    if let Some(handler) = &try_stmt.handler {
        if let Some(param) = &handler.param {
            // `catch (e: any)` says which; the two are the only annotations allowed.
            let written = param.type_annotation.as_ref().map(|a| &a.type_annotation);
            let catch_type =
                if matches!(written, Some(oxc_ast::ast::TSType::TSAnyKeyword(_))) {
                    ctx.arena.any()
                } else if ctx.option(crate::check_options::OptionField::UseUnknownInCatchVariables) {
                    ctx.arena.unknown()
                } else {
                    ctx.arena.any()
                };
            bind_pattern(&param.pattern, catch_type, scoping, ctx);
        }
        check_block_statements(&handler.body.body, scoping, ctx);
    }
    if let Some(finalizer) = &try_stmt.finalizer {
        check_block_statements(&finalizer.body, scoping, ctx);
    }
}

pub(super) fn check_switch_statement(
    switch_stmt: &SwitchStatement,
    scoping: &Scoping,
    ctx: &mut CheckContext<'_, '_>,
) {
    let discriminant_type = infer_expression_type(&switch_stmt.discriminant, scoping, ctx);

    // `switch (kind)`, `switch (shape.kind)` and `switch (typeof x)` narrow the
    // discriminant's variable in each case body. Any other discriminant is
    // inferred normally and narrows nothing.
    let discriminant = switch_discriminant(&switch_stmt.discriminant, scoping);

    // Every case test, gathered once so default can exclude all of them: it has no
    // test of its own, only the complement of what the other cases claimed.
    let all_tests: Vec<&Expression> = switch_stmt
        .cases
        .iter()
        .filter_map(|case| case.test.as_ref())
        .collect();

    let mut case_types: Vec<TypeId> = Vec::new();
    for case in &switch_stmt.cases {
        if let Some(test) = &case.test {
            case_types.push(infer_expression_type(test, scoping, ctx));
        }
        for stmt in &case.consequent {
            check_statement(stmt, scoping, ctx);
        }
    }
    // Cases that cover every value: the flow after the switch can then only come from a case.
    if !switch_stmt.cases.iter().any(|case| case.test.is_none())
        && switch_is_exhaustive(
            discriminant.as_ref(),
            discriminant_type,
            &case_types,
            &all_tests,
            ctx,
        )
    {
        ctx.exhaustive_switches.insert(switch_stmt.span.start);
    }
}
