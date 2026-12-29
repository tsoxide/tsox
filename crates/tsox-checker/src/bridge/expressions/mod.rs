use oxc_ast::ast::Expression;
use oxc_semantic::Scoping;
use oxc_span::GetSpan;

use crate::arena::TypeId;
use crate::types::Type;

use super::context::CheckContext;

mod assignment;
mod binary;
mod calls;
mod core;
pub(in crate::bridge) use core::{is_ambient_global, is_library_type_only};
mod elaborate;
pub(crate) mod excess;
mod functions;
mod logical;
mod members;
mod objects;
pub(in crate::bridge) use objects::contains_bigint_key;
pub(in crate::bridge) mod spelling;
mod truthiness;

pub(crate) use assignment::resolve_assignment_target_type;
pub(super) use elaborate::report_mismatch;
pub(super) use excess::check_excess_properties;
pub(super) use members::infer_member_access_type;
pub(super) use truthiness::check_truthiness;

use assignment::infer_assignment_expression_type;
use binary::infer_binary_expression_type;
use calls::{infer_call_expression_type, infer_new_expression_type};
pub(super) use core::resolve_identifier_type;
use functions::{infer_arrow_function_type, infer_function_expression_type};
use logical::{
    infer_as_expression_type, infer_conditional_expression_type, infer_logical_expression_type,
    infer_non_null_expression_type, infer_satisfies_expression_type,
    infer_type_assertion_expression_type,
};
pub use members::tuple_element_union;
use members::{
    infer_chain_element_type, infer_computed_member_access_type,
    infer_member_access_type_with_optional,
};
use objects::{infer_array_expression_type, infer_object_expression_type};

// The single dispatch point for every expression kind this checker understands.
// Each arm delegates to a feature module (binary.rs, calls/, and so on); this
// function's own job is only to route, not to hold checking logic itself. An
// expression kind with no arm here falls through to the catch-all at the bottom,
// which reports it honestly as unsupported rather than guessing a type for it.
// A literal that is expected to be a type parameter is read against that parameter's
// constraint: `{ kind: "numeric" }` for a `U extends { kind: "numeric" }` keeps the literal
// `"numeric"`, as tsc does, since the constraint is what says a literal is wanted there. A
// parameter with no constraint gives no such hint and is left as it is.
fn through_constraint(expected: Option<TypeId>, ctx: &CheckContext<'_, '_>) -> Option<TypeId> {
    let expected = expected?;
    match ctx.arena.get(expected) {
        Type::GenericParameter(_, _, Some(bound)) => Some(*bound),
        _ => Some(expected),
    }
}

fn contains_bigint_type(arena: &crate::arena::TypeArena, type_id: TypeId) -> bool {
    match arena.get(type_id) {
        Type::BigInt => true,
        Type::Union(members) => members
            .iter()
            .any(|member| contains_bigint_type(arena, *member)),
        Type::GenericParameter(_, _, Some(bound)) => contains_bigint_type(arena, *bound),
        _ => false,
    }
}

fn numeric_unary_result_type(
    arena: &mut crate::arena::TypeArena,
    operand: TypeId,
) -> Option<TypeId> {
    fn collect(arena: &crate::arena::TypeArena, operand: TypeId, result: &mut Vec<TypeId>) -> bool {
        match arena.get(operand) {
            Type::Any | Type::Number | Type::NumberLiteral(_) => {
                result.push(arena.number());
                true
            }
            Type::BigInt => {
                result.push(arena.bigint());
                true
            }
            Type::Union(members) => members.iter().all(|member| collect(arena, *member, result)),
            Type::GenericParameter(_, _, Some(bound)) => {
                let mut constrained_result = Vec::new();
                if collect(arena, *bound, &mut constrained_result) {
                    result.push(arena.number());
                    true
                } else {
                    false
                }
            }
            _ => false,
        }
    }
    let mut result = Vec::new();
    collect(arena, operand, &mut result).then(|| arena.alloc_union(result))
}

pub fn infer_expression_type(
    expr: &Expression,
    scoping: &Scoping,
    ctx: &mut CheckContext<'_, '_>,
) -> TypeId {
    ctx.inferred.note(expr.span());
    // What narrowing may ask for again: a member read or a call, inferred with nothing
    // expected of it.
    let reusable = (ctx.keeps_results()
        && ctx.contextual.is_none()
        && !ctx.const_context
        && matches!(
            expr,
            Expression::StaticMemberExpression(_)
                | Expression::ComputedMemberExpression(_)
                | Expression::CallExpression(_)
        ))
    .then(|| ctx.narrow.clone());
    let type_id = infer_expression_type_inner(expr, scoping, ctx);
    if let Some(narrow) = reusable {
        ctx.keep_result((expr.span().start, expr.span().end), type_id, narrow);
    }
    // When someone asked what type is at an offset, an expression that holds it says what it
    // has. Inner expressions are typed first, so the innermost is the one kept.
    super::probe::offer(ctx, expr.span(), type_id);
    type_id
}

fn infer_expression_type_inner(
    expr: &Expression,
    scoping: &Scoping,
    ctx: &mut CheckContext<'_, '_>,
) -> TypeId {
    let expected = ctx.contextual.take();
    if crate::stack_guard::exhausted() {
        return ctx.nesting_too_deep(expr.span());
    }
    match expr {
        Expression::NumericLiteral(n) => ctx.arena.alloc(Type::NumberLiteral(n.value)),
        Expression::BigIntLiteral(_) => ctx.arena.bigint(),
        Expression::StringLiteral(s) => ctx.arena.alloc(Type::StringLiteral(s.value.to_string())),
        Expression::BooleanLiteral(b) => ctx.arena.alloc(Type::BooleanLiteral(b.value)),
        Expression::NullLiteral(_) => ctx.arena.null(),

        Expression::Identifier(ident) => resolve_identifier_type(ident, scoping, ctx),

        // Outside any class method body, current_class_instance is None. Inside a
        // function known to have no `this` at all that is an implicit any, and is
        // reported. Anywhere else it may be legitimate (an object literal method,
        // a callback whose signature supplies `this`), so it is left as an Error
        // sentinel and whatever this expression's result feeds into is what gets
        // flagged, if anything.
        Expression::ThisExpression(this) => match ctx.current_class_instance {
            Some(instance) => instance,
            None => {
                if ctx.implicit_this
                    && ctx.option(crate::check_options::OptionField::NoImplicitThis)
                {
                    ctx.error(
                        crate::diagnostic_messages::messages::this_implicitly_any(),
                        this.span,
                    );
                }
                ctx.arena.error()
            }
        },

        Expression::BinaryExpression(bin) => {
            let left = infer_expression_type(&bin.left, scoping, ctx);
            let right = infer_expression_type(&bin.right, scoping, ctx);
            let (left, right) = binary::report_nullish_literal_operands(
                bin.operator,
                [(Some(&bin.left), left), (Some(&bin.right), right)],
                ctx,
            );
            let (left, right) = binary::strip_possibly_nullish(
                bin.operator,
                [(&bin.left, left), (&bin.right, right)],
                ctx,
            );
            let (left, right) = widen_if_narrowed(bin, left, right, scoping, ctx);
            ctx.operand_spans = Some((bin.left.span(), bin.right.span()));
            let result = infer_binary_expression_type(bin.operator, left, right, bin.span(), ctx);
            ctx.operand_spans = None;
            result
        }

        Expression::CallExpression(call) => {
            truthiness::note_indirect_call(&call.callee, ctx);
            ctx.call_return_context = expected;
            infer_call_expression_type(call, scoping, ctx)
        }

        Expression::NewExpression(new_expr) => {
            if let Expression::Identifier(ident) = &new_expr.callee
                && let Some(sym) = scoping.get_reference(ident.reference_id()).symbol_id()
                && ctx.abstract_classes.get(&sym) == Some(&true)
            {
                ctx.error(
                    crate::diagnostic_messages::messages::cannot_create_abstract_class(),
                    new_expr.span,
                );
            }
            ctx.call_return_context = expected;
            infer_new_expression_type(new_expr, scoping, ctx)
        }

        // `user.address` narrowed by an earlier `user.address !== null` reads as that
        // narrowed type; every other access is typed from its object as before.
        Expression::StaticMemberExpression(member) => {
            match super::narrow::read_member(member, scoping, ctx) {
                super::narrow::MemberRead::Narrowed(narrowed) => narrowed,
                super::narrow::MemberRead::Unnarrowed {
                    object: object_type,
                } => {
                    let (object_type, short_circuits) = members::strip_nullish_object(
                        &member.object,
                        object_type,
                        member.optional,
                        ctx,
                    );
                    // A property read on a name of type `unknown` is TS18046 on the name, as tsc
                    // reports it, not a missing property on `unknown`.
                    if let Expression::Identifier(ident) = &member.object
                        && matches!(ctx.arena.get(object_type), crate::types::Type::Unknown)
                    {
                        ctx.error(
                            crate::diagnostic_messages::messages::identifier_of_type_unknown(
                                &ident.name,
                            ),
                            member.object.span(),
                        );
                        return ctx.arena.error();
                    }
                    let property_type = infer_member_access_type_with_optional(
                        object_type,
                        &member.property.name,
                        member.optional,
                        member.span(),
                        ctx,
                    );
                    members::with_chain_undefined(property_type, short_circuits, ctx)
                }
            }
        }

        Expression::ComputedMemberExpression(member) => {
            let object_type = infer_expression_type(&member.object, scoping, ctx);
            let (object_type, short_circuits) =
                members::strip_nullish_object(&member.object, object_type, member.optional, ctx);
            let element_type = infer_computed_member_access_type(
                object_type,
                &member.expression,
                member.optional,
                member.span(),
                scoping,
                ctx,
            );
            members::with_chain_undefined(element_type, short_circuits, ctx)
        }

        Expression::ChainExpression(chain) => {
            infer_chain_element_type(&chain.expression, scoping, ctx)
        }

        Expression::ObjectExpression(object) => {
            let expected = through_constraint(expected, ctx);
            infer_object_expression_type(object, expected, scoping, ctx)
        }

        Expression::ArrayExpression(array) => {
            let expected = through_constraint(expected, ctx);
            infer_array_expression_type(array, expected, scoping, ctx)
        }

        Expression::ArrowFunctionExpression(arrow) => {
            // A nested function is not the constructor: `this.x = ...` in it is a write.
            let outer = std::mem::replace(&mut ctx.in_constructor, false);
            let result = infer_arrow_function_type(arrow, scoping, expected, ctx);
            ctx.in_constructor = outer;
            result
        }

        Expression::FunctionExpression(func) => {
            let outer = std::mem::replace(&mut ctx.in_constructor, false);
            let result = infer_function_expression_type(func, scoping, expected, ctx);
            ctx.in_constructor = outer;
            result
        }

        Expression::LogicalExpression(logical) => {
            infer_logical_expression_type(logical, scoping, ctx)
        }

        Expression::ConditionalExpression(conditional) => {
            infer_conditional_expression_type(conditional, scoping, ctx)
        }

        Expression::TSAsExpression(as_expr) => infer_as_expression_type(as_expr, scoping, ctx),

        Expression::TSTypeAssertion(assertion) => {
            infer_type_assertion_expression_type(assertion, scoping, ctx)
        }

        Expression::TSSatisfiesExpression(satisfies) => {
            infer_satisfies_expression_type(satisfies, scoping, ctx)
        }

        Expression::TSNonNullExpression(non_null) => {
            infer_non_null_expression_type(non_null, scoping, ctx, expected)
        }

        Expression::AssignmentExpression(assign) => {
            infer_assignment_expression_type(assign, scoping, ctx)
        }

        Expression::UpdateExpression(update) => {
            let reported = ctx.diagnostics.len();
            let result = assignment::infer_update_expression_type(update, scoping, ctx);
            // `x++` writes the number it computes, which the flow walk narrows `x` to.
            // An update that is itself an error leaves what was known alone.
            if ctx.diagnostics.len() == reported
                && let oxc_ast::ast::SimpleAssignmentTarget::AssignmentTargetIdentifier(ident) =
                    &update.argument
                && let Some(symbol_id) = super::narrow::resolve_symbol_id(ident, scoping)
                && let Some(declared) = ctx.symbols.get(symbol_id)
            {
                ctx.flow_note_assignment(update.node_id.get().index() as u32, declared, result);
            }
            result
        }

        Expression::UnaryExpression(unary)
            if unary.operator == oxc_ast::ast::UnaryOperator::Typeof =>
        {
            // The operand is still checked for its own errors, but typeof's
            // result is always the literal runtime string "string", "number", and
            // so on, so the operand's own inferred type is discarded here rather
            // than reused.
            infer_expression_type(&unary.argument, scoping, ctx);
            ctx.arena.string()
        }

        // Same shape as typeof just above: check the operand for its own errors,
        // but !'s result is always boolean regardless of what the operand is, so
        // its inferred type is discarded rather than reused. tsc applies its
        // truthiness rules to the operand as well (TS1345, TS2872, TS2873).
        Expression::UnaryExpression(unary)
            if unary.operator == oxc_ast::ast::UnaryOperator::LogicalNot =>
        {
            let operand_type = infer_expression_type(&unary.argument, scoping, ctx);
            truthiness::check_truthiness(&unary.argument, operand_type, ctx);
            ctx.arena.boolean()
        }

        // Problem: `-x`, `+x`, `~x`, `void x` and `delete x` reached the catch-all, so
        // anything built on them (`-1`, `const n = -total`) was an error type and
        // lost its checking.
        // Picked: the operand is still checked for its own errors. `-1` keeps the
        // literal -1 so `const x = -1` reads as a literal like `const x = 1` does;
        // every other numeric operator gives number, void gives undefined, delete
        // gives boolean.
        // Cost: the operand's own type is not checked to be number-like; tsc reports
        // that for `-"a"` only under stricter rules, so nothing is lost today.
        Expression::UnaryExpression(unary) => {
            use oxc_ast::ast::UnaryOperator;
            // `delete` owns its operand's checking entirely: the operand must be a
            // property reference (TS2703) and, for `delete o.p`, the property must
            // be optional (TS2790), and the object is inferred inside that check so
            // its parts are not visited twice.
            if unary.operator == UnaryOperator::Delete {
                truthiness::check_delete_operand(&unary.argument, scoping, ctx);
                return ctx.arena.boolean();
            }
            let operand = infer_expression_type(&unary.argument, scoping, ctx);
            if unary.operator == UnaryOperator::UnaryPlus
                && contains_bigint_type(&ctx.arena, operand)
            {
                ctx.error(
                    crate::diagnostic_messages::messages::unary_plus_bigint(&ctx.arena, operand),
                    unary.span,
                );
                return ctx.arena.error();
            }
            // `-null`, `+undefined`, `~null`: the literal is the operand tsc will not take (TS18050).
            if matches!(
                unary.operator,
                UnaryOperator::UnaryNegation | UnaryOperator::UnaryPlus | UnaryOperator::BitwiseNot
            ) {
                binary::report_nullish_literal_operands(
                    oxc_ast::ast::BinaryOperator::Subtraction,
                    [(None, operand), (Some(&unary.argument), operand)],
                    ctx,
                );
            }
            if matches!(
                unary.operator,
                UnaryOperator::UnaryNegation | UnaryOperator::UnaryPlus | UnaryOperator::BitwiseNot
            ) {
                binary::report_nullish_operand(&unary.argument, operand, ctx);
            }
            match unary.operator {
                UnaryOperator::UnaryNegation => match &unary.argument {
                    Expression::NumericLiteral(n) => ctx.arena.alloc(Type::NumberLiteral(-n.value)),
                    _ => numeric_unary_result_type(&mut ctx.arena, operand)
                        .unwrap_or_else(|| ctx.arena.number()),
                },
                UnaryOperator::UnaryPlus => match &unary.argument {
                    Expression::NumericLiteral(n) => ctx.arena.alloc(Type::NumberLiteral(n.value)),
                    _ => ctx.arena.number(),
                },
                UnaryOperator::BitwiseNot => numeric_unary_result_type(&mut ctx.arena, operand)
                    .unwrap_or_else(|| ctx.arena.number()),
                UnaryOperator::Void => ctx.arena.undefined(),
                _ => {
                    let _ = operand;
                    ctx.arena.error()
                }
            }
        }

        // Problem: a template literal hit the catch-all, and an interpolated
        // expression inside it was never checked at all.
        // Picked: every interpolation is checked for its own errors. A template with
        // no interpolation is the string literal it spells; one with interpolation is
        // string, the way tsc types it.
        // Cost: a template with no interpolation and a bad escape (no cooked text)
        // falls back to string.
        Expression::TemplateLiteral(template) => {
            let parts: Vec<TypeId> = template
                .expressions
                .iter()
                .map(|inner| infer_expression_type(inner, scoping, ctx))
                .collect();
            // `\`${"s"}\`` where a literal is expected is the literal it spells.
            if !parts.is_empty()
                && expected.is_some_and(|context| wants_string_literal(context, ctx))
                && let Some(folded) = fold_template(template, &parts, ctx)
            {
                return ctx.arena.alloc(Type::StringLiteral(folded));
            }
            if template.expressions.is_empty()
                && let Some(only) = template.quasis.first()
                && let Some(cooked) = &only.value.cooked
            {
                return ctx.arena.alloc(Type::StringLiteral(cooked.to_string()));
            }
            ctx.arena.string()
        }

        // oxc keeps parens as their own node instead of discarding them, so without
        // this a parenthesized condition (`!(typeof x === "number")`) would hit the
        // catch-all below purely because of the parens, on top of narrow_condition
        // needing the same unwrap for narrowing to see through it.
        Expression::ParenthesizedExpression(inner) => {
            infer_expression_type(&inner.expression, scoping, ctx)
        }

        // `await x` is the T of a Promise<T>; anything that is not a Promise is its own value.
        Expression::AwaitExpression(await_expr) => {
            // The operand is what the await's context awaits: `return await {...}` in a
            // `Promise<Obj>` function types the literal as `Obj`, not as a `Promise` of it.
            let inner =
                expected.map(|context| ctx.arena.promise_value_type(context).unwrap_or(context));
            let prior = std::mem::replace(&mut ctx.contextual, inner);
            let operand = infer_expression_type(&await_expr.argument, scoping, ctx);
            ctx.contextual = prior;
            ctx.arena.promise_value_type(operand).unwrap_or(operand)
        }

        // `import("x")` is a Promise of the module object `typeof import("x")`, which the
        // import pass bound under that name when the specifier is a plain string and the
        // module's exports are known in full. Anything else is a Promise of `any`.
        Expression::ImportExpression(import) => {
            if let Some(specifier) = import_specifier_text(&import.source) {
                let name = format!("typeof import({specifier:?})");
                if let crate::namespace::Resolution::Resolved(module) =
                    ctx.namespace.resolve(&name, &mut ctx.arena)
                {
                    return ctx.arena.alloc_promise(module);
                }
            } else {
                // The specifier is an expression: it must be a string (TS7036). The module it names
                // is not known, so the result stays `Promise<any>`.
                let specifier_type = infer_expression_type(&import.source, scoping, ctx);
                let string = ctx.arena.string();
                if !ctx.is_assignable_instantiating(specifier_type, string) {
                    let found = crate::type_display::display_type(&ctx.arena, specifier_type);
                    ctx.error(
                        crate::diagnostic_messages::messages::dynamic_import_specifier_not_string(
                            &found,
                        ),
                        import.source.span(),
                    );
                }
            }
            let any = ctx.arena.any();
            ctx.arena.alloc_promise(any)
        }

        // `a, b` reads every part for its own errors and is typed by its last part, as
        // tsc types a sequence. Every part but the last is discarded, so tsc checks the
        // discarded ones for side effects (TS2695) — that check runs here, on each
        // non-final part.
        Expression::SequenceExpression(sequence) => {
            let last = sequence.expressions.len().saturating_sub(1);
            let mut result = ctx.arena.undefined();
            for (index, part) in sequence.expressions.iter().enumerate() {
                result = infer_expression_type(part, scoping, ctx);
                // `(assert(x), x)`: an assertion call among the discarded parts narrows
                // what follows it, as the same call as a statement does.
                if index < last {
                    crate::bridge::narrow::apply_call_effects(part, scoping, ctx);
                }
                if index < last
                    && !(ctx.option(crate::check_options::OptionField::AllowUnreachableCode)
                        && ctx.option(crate::check_options::OptionField::AllowUnreachableCodeSet))
                    && !truthiness::has_side_effects(part)
                    && !ctx.indirect_call_sequences.contains(&sequence.span.start)
                {
                    ctx.error(
                        crate::diagnostic_messages::messages::comma_left_no_side_effect(),
                        part.span(),
                    );
                }
            }
            result
        }

        // A class expression's body is not checked yet, but what is reported of a class
        // however far it resolves (untyped parameters, fields never initialized) is.
        Expression::ClassExpression(class) => {
            super::statements::report_class_surface(class, ctx);
            ctx.warning(
                crate::diagnostic_messages::messages::unimplemented_expression_kind(),
                expr.span(),
            );
            ctx.arena.error()
        }

        // An element's own checking (attributes, children, components) is not done yet; what
        // is reported is that its intrinsic tags have no `JSX.IntrinsicElements` to be looked
        // up in.
        Expression::JSXElement(element) => {
            report_jsx_without_intrinsics(element, scoping, ctx);
            ctx.warning(
                crate::diagnostic_messages::messages::unimplemented_expression_kind(),
                expr.span(),
            );
            ctx.arena.error()
        }

        Expression::JSXFragment(fragment) => {
            report_jsx_fragment_without_intrinsics(fragment, scoping, ctx);
            ctx.warning(
                crate::diagnostic_messages::messages::unimplemented_expression_kind(),
                expr.span(),
            );
            ctx.arena.error()
        }

        _ => {
            ctx.warning(
                crate::diagnostic_messages::messages::unimplemented_expression_kind(),
                expr.span(),
            );
            ctx.arena.error()
        }
    }
}

// The text of an `import("x")` specifier when it is a plain string: a string literal or a
// template with no substitutions.
pub(super) fn import_specifier_text(source: &Expression<'_>) -> Option<String> {
    match source {
        Expression::StringLiteral(literal) => Some(literal.value.to_string()),
        Expression::TemplateLiteral(template) if template.expressions.is_empty() => template
            .quasis
            .first()
            .and_then(|quasi| quasi.value.cooked.as_ref())
            .map(|cooked| cooked.to_string()),
        _ => None,
    }
}

// For `x == 1` after an earlier comparison of `x`: tsc reports every comparison against the
// variable's *declared* literal type, even after a previous impossible comparison narrowed
// `x` to `never` in flow. So `const x = 0; if (x == 1) {} if (x == 2) {}` is two TS2367 errors
// in tsc (`'0' and '1'`, then `'0' and '2'`), not one.
//
// tsox's earlier heuristic widened both operands to their base primitive on every comparison
// after the first, which suppressed the second legitimate TS2367. That was a workaround for a
// false positive tsox produced because it did not narrow a literal by equality in flow
// narrowing. The proper fix lives below: only widen an operand that has *actually* been
// narrowed away from its literal type (it is now `never`, a primitive, or some other shape
// the literal-vs-literal arm does not model). When the operand is still its original literal
// type — the common case at the top of a sequence of comparisons — keep it literal, so
// `comparison_has_no_overlap` reports the mismatch exactly as tsc does.
//
// The narrowed-to-`never` case is left to `SemanticQueries::is_comparable`: `never` is
// assignable to every type, so the relation stays comparable and does not report TS2367,
// matching tsc's silence inside the true branch of an impossible comparison.
//
// One tsox-specific gap remains: tsox's flow analysis does not narrow a literal binding to
// `never` after an always-true comparison that ends in `break`/`continue`/`return`/`throw`
// (e.g. `const x = 1; if (x == 1) { break; } if (x == 2) {}`), so it cannot see that the
// second comparison is in dead code and would falsely report TS2367 there. To bridge that
// gap until flow narrowing of literals lands, a name whose most recent comparison was a
// tautology — both sides the same literal, or the variable's own literal value — is tracked
// in `tautology_compared_names`, and a later comparison of that name keeps the old widening
// (suppress), matching tsc's silence on the dead code.
fn widen_if_narrowed(
    bin: &oxc_ast::ast::BinaryExpression,
    left: TypeId,
    right: TypeId,
    scoping: &oxc_semantic::Scoping,
    ctx: &mut CheckContext<'_, '_>,
) -> (TypeId, TypeId) {
    use oxc_ast::ast::BinaryOperator as Op;
    if !matches!(
        bin.operator,
        Op::Equality | Op::Inequality | Op::StrictEquality | Op::StrictInequality
    ) {
        return (left, right);
    }
    let name_of = |expression: &Expression| match expression {
        // The declaration the name refers to, so the same name in another function (or
        // another scope) is a different variable.
        Expression::Identifier(ident) => Some(
            ident
                .reference_id
                .get()
                .and_then(|reference| scoping.get_reference(reference).symbol_id())
                .map_or_else(
                    || ident.name.to_string(),
                    |symbol| format!("{}#{}", ident.name, symbol.index()),
                ),
        ),
        _ => None,
    };
    let names = [name_of(&bin.left), name_of(&bin.right)];
    // A tautology: both operands the same literal (or one name's own declared literal value
    // compared to itself), so the comparison is always true and the following code is dead.
    let is_tautology = match ctx.arena.get(left) {
        crate::types::Type::StringLiteral(_)
        | crate::types::Type::NumberLiteral(_)
        | crate::types::Type::BooleanLiteral(_) => ctx.arena.get(left) == ctx.arena.get(right),
        _ => false,
    };
    let seen = names
        .iter()
        .flatten()
        .any(|name| ctx.compared_names.contains(name));
    for name in names.iter().flatten() {
        ctx.compared_names.insert(name.clone());
    }
    // Record the tautology for `check_if_statement` to consume: when the consequent always
    // exits, the names this test made tautologies stay in the set so a later comparison of
    // one of them is suppressed; otherwise `check_if_statement` resets the set to its pre-test
    // snapshot. Adding here, regardless of `seen`, is what lets the *first* comparison of a
    // name register the tautology.
    if is_tautology {
        for name in names.iter().flatten() {
            ctx.tautology_compared_names.insert(name.clone());
        }
    }
    if !seen {
        return (left, right);
    }
    // If the previous comparison of this name was a tautology that left the following code
    // dead (the only case `tautology_compared_names` survives a `check_if_statement`), widen
    // to the primitive so `comparison_has_no_overlap` does not fire, matching tsc's silence.
    let prev_was_tautology = names
        .iter()
        .flatten()
        .any(|name| ctx.tautology_compared_names.contains(name));
    if prev_was_tautology {
        return (
            crate::types::widen(&ctx.arena, left),
            crate::types::widen(&ctx.arena, right),
        );
    }
    // Widen only operands that are no longer their original literal type — i.e. those the
    // flow narrowing has already reduced (to `never`, a primitive, an object, etc.). An
    // operand that is still a literal keeps its literal type so the literal-vs-literal arm
    // of `comparison_has_no_overlap` reports the mismatch, as tsc does on a sequence of
    // comparisons against the same `const` literal binding.
    let is_narrowed_away = |type_id: TypeId| match ctx.arena.get(type_id) {
        crate::types::Type::StringLiteral(_)
        | crate::types::Type::NumberLiteral(_)
        | crate::types::Type::BooleanLiteral(_) => false,
        // A union that is all literals is still literal-shaped: keep it. `comparison_has_no_overlap`
        // already extracts `literal_members` from such a union and compares member-by-member.
        crate::types::Type::Union(members) => !members.iter().all(|&m| {
            matches!(
                ctx.arena.get(m),
                crate::types::Type::StringLiteral(_)
                    | crate::types::Type::NumberLiteral(_)
                    | crate::types::Type::BooleanLiteral(_)
            )
        }),
        _ => true,
    };
    (
        if is_narrowed_away(left) {
            crate::types::widen(&ctx.arena, left)
        } else {
            left
        },
        if is_narrowed_away(right) {
            crate::types::widen(&ctx.arena, right)
        } else {
            right
        },
    )
}

// TS7026 on each intrinsic (lowercase) tag of `element` and of the elements nested in it, when
// no `JSX.IntrinsicElements` is in scope. `ctx.jsx_intrinsics_absent` is the authority for that
// (set from the project's globals, or, in a standalone check, true unless the file declares the
// interface itself — see `bind_imports`). The remaining guards step aside for the cases tsc also
// steps aside for, even when the namespace is otherwise absent:
//   - a `/// <reference path="...react...">` directive (the referenced library supplies it);
//   - a `@jsx` / `@jsxFrag` / `@jsxImportSource` pragma, in a line or block comment (the file's
//     own factory configuration supplies it).
// The earlier broad `JSX` / `import ` / `require(` text guards are dropped: in a standalone check
// none of those loads a library, so they suppressed every TS7026 (1143 gap lines) without matching
// tsc. A handful of multi-file cases that `import React` and resolve it through the module graph
// still report TS7026 here when the graph did not register `JSX.IntrinsicElements` as a global;
// those are a known imperfection, not a correctness regression, and tsc's own answer depends on
// the same resolution this checker has not yet completed for them.
fn report_jsx_without_intrinsics(
    element: &oxc_ast::ast::JSXElement,
    scoping: &Scoping,
    ctx: &mut CheckContext<'_, '_>,
) {
    use oxc_ast::ast::{JSXChild, JSXElementName};
    if !ctx.jsx_intrinsics_absent
        || !ctx.option(crate::check_options::OptionField::NoImplicitAny)
        || references_react_lib(ctx.source_text)
        || imports_resolved_jsx_library(ctx)
        || has_jsx_factory_pragma(ctx.source_text)
    {
        return;
    }
    if let JSXElementName::Identifier(name) = &element.opening_element.name
        && name
            .name
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_lowercase())
    {
        ctx.error(
            crate::diagnostic_messages::messages::jsx_element_implicitly_any(),
            name.span,
        );
    }
    // tsc resolves the closing tag's name as an expression too, so `</h1>` is its own TS7026.
    if let Some(closing) = &element.closing_element
        && let JSXElementName::Identifier(name) = &closing.name
        && name
            .name
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_lowercase())
    {
        ctx.error(
            crate::diagnostic_messages::messages::jsx_element_implicitly_any(),
            name.span,
        );
    }
    for attr in &element.opening_element.attributes {
        if let oxc_ast::ast::JSXAttributeItem::Attribute(attr) = attr
            && let Some(oxc_ast::ast::JSXAttributeValue::ExpressionContainer(container)) =
                &attr.value
            && let Some(expr) = container.expression.as_expression()
        {
            infer_expression_type(expr, scoping, ctx);
        }
    }
    for child in &element.children {
        match child {
            JSXChild::Element(child) => report_jsx_without_intrinsics(child, scoping, ctx),
            JSXChild::Fragment(frag) => report_jsx_fragment_without_intrinsics(frag, scoping, ctx),
            JSXChild::ExpressionContainer(container) => {
                if let Some(expr) = container.expression.as_expression() {
                    infer_expression_type(expr, scoping, ctx);
                }
            }
            _ => {}
        }
    }
}

fn report_jsx_fragment_without_intrinsics(
    fragment: &oxc_ast::ast::JSXFragment,
    scoping: &Scoping,
    ctx: &mut CheckContext<'_, '_>,
) {
    use oxc_ast::ast::JSXChild;
    for child in &fragment.children {
        match child {
            JSXChild::Element(child) => report_jsx_without_intrinsics(child, scoping, ctx),
            JSXChild::Fragment(frag) => report_jsx_fragment_without_intrinsics(frag, scoping, ctx),
            JSXChild::ExpressionContainer(container) => {
                if let Some(expr) = container.expression.as_expression() {
                    infer_expression_type(expr, scoping, ctx);
                }
            }
            _ => {}
        }
    }
}

// A `/// <reference path="...react...">` triple-slash directive: the referenced library (react,
// react16, react18, preact, ...) declares `JSX.IntrinsicElements`, so an intrinsic tag is not
// implicitly `any`. Scanned over the file's leading comment header the way the project path's
// `report_reference_directives` scans directives; the path is matched case-insensitively so both
// `React.d.ts` and `react18.d.ts` are recognized.
// In a project, an `import ... from 'react'` (or preact) resolves a library whose `React.JSX`
// namespace is the factory's, which tsc consults for intrinsic tags; the global-namespace probe
// above does not see it, so such a file must not get TS7026.
fn imports_resolved_jsx_library(ctx: &CheckContext<'_, '_>) -> bool {
    let Some(source) = ctx.imports else {
        return false;
    };
    ctx.source_text.lines().any(|line| {
        let line = line.trim_start();
        if !line.starts_with("import ") {
            return false;
        }
        let Some(spec) = line
            .split(['\'', '"'])
            .nth(1)
            .filter(|spec| spec.starts_with("react") || spec.starts_with("preact"))
        else {
            return false;
        };
        matches!(
            source.module_exports(spec),
            crate::portable::ModuleExports::Known { .. }
        )
    })
}

fn references_react_lib(source: &str) -> bool {
    source.lines().take(40).any(|line| {
        let line = line.trim_start();
        line.starts_with("///")
            && line.contains("<reference")
            && line.contains("path=")
            && line.to_ascii_lowercase().contains("react")
    })
}

// A `@jsx`, `@jsxFrag` or `@jsxImportSource` pragma anywhere in the file's option header, whether
// it sits in a line comment (`// @jsx h`) or a block comment (`/** @jsx h */`). The file picks its
// own JSX factory, and the compiler configuration that goes with it supplies `IntrinsicElements`,
// so tsc does not report TS7026.
//
// `// @jsx: preserve` (with a colon) is not a pragma but a compiler option written in a test's
// header, and it says nothing about a factory: tsc still reports TS7026 for such a file.
fn has_jsx_factory_pragma(source: &str) -> bool {
    source.lines().take(40).any(|line| {
        let mut rest = line;
        while let Some(at) = rest.find("@jsx") {
            let after = &rest[at + "@jsx".len()..];
            let word = after
                .chars()
                .take_while(|c| c.is_ascii_alphabetic())
                .collect::<String>();
            let next = after[word.len()..].chars().next();
            if matches!(word.as_str(), "" | "Frag" | "ImportSource") && next != Some(':') {
                return true;
            }
            rest = after;
        }
        false
    })
}

fn wants_string_literal(context: TypeId, ctx: &CheckContext<'_, '_>) -> bool {
    match ctx.arena.get(context) {
        Type::StringLiteral(_) => true,
        Type::Union(members) => members
            .iter()
            .any(|&m| matches!(ctx.arena.get(m), Type::StringLiteral(_))),
        _ => false,
    }
}

// The string a template spells when every interpolation is a string literal.
fn fold_template(
    template: &oxc_ast::ast::TemplateLiteral,
    parts: &[TypeId],
    ctx: &CheckContext<'_, '_>,
) -> Option<String> {
    let mut out = String::new();
    for (index, quasi) in template.quasis.iter().enumerate() {
        out.push_str(quasi.value.cooked.as_ref()?);
        if let Some(&part) = parts.get(index) {
            let Type::StringLiteral(text) = ctx.arena.get(part) else {
                return None;
            };
            out.push_str(text);
        }
    }
    Some(out)
}
