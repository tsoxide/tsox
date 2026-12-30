use oxc_ast::ast::{BinaryOperator, Expression};
use oxc_span::{GetSpan, Span};

use crate::arena::TypeId;
use crate::types::Type;

use super::super::narrow::narrow_to_non_nullish;

use super::super::context::CheckContext;

// A literal `null` or `undefined` as an operand of an arithmetic, shift, bitwise or relational
// operator (or of `+` when the other side is not a string) is reported on the operand itself
// (TS18050), as tsc does. The literal side then reads as `any`, so only the other operand
// can fail the operator's own check.
pub(super) fn report_nullish_literal_operands(
    operator: BinaryOperator,
    operands: [(Option<&Expression>, TypeId); 2],
    ctx: &mut CheckContext<'_, '_>,
) -> (TypeId, TypeId) {
    let applies = matches!(
        operator,
        BinaryOperator::Subtraction
            | BinaryOperator::Multiplication
            | BinaryOperator::Division
            | BinaryOperator::Remainder
            | BinaryOperator::Exponential
            | BinaryOperator::ShiftLeft
            | BinaryOperator::ShiftRight
            | BinaryOperator::ShiftRightZeroFill
            | BinaryOperator::BitwiseAnd
            | BinaryOperator::BitwiseOR
            | BinaryOperator::BitwiseXOR
            | BinaryOperator::LessThan
            | BinaryOperator::LessEqualThan
            | BinaryOperator::GreaterThan
            | BinaryOperator::GreaterEqualThan
            | BinaryOperator::Addition
            | BinaryOperator::In
    );
    let mut types = [operands[0].1, operands[1].1];
    if !applies {
        return (types[0], types[1]);
    }
    let string_ty = ctx.arena.string();
    let any = ctx.arena.any();
    let is_string = |ctx: &mut CheckContext<'_, '_>, ty: TypeId| {
        ty != any && ctx.semantic().is_assignable(ty, string_ty)
    };
    // `+` with a string on either side concatenates, and with an `any` on either side is `any`;
    // neither looks at the other operand's value.
    if operator == BinaryOperator::Addition
        && (is_string(ctx, types[0])
            || is_string(ctx, types[1])
            || types[0] == any
            || types[1] == any)
    {
        return (types[0], types[1]);
    }
    let literal = |expr: Option<&Expression>| match expr {
        Some(Expression::NullLiteral(_)) => Some("null"),
        Some(Expression::Identifier(id)) if id.name == "undefined" => Some("undefined"),
        _ => None,
    };
    let kinds = [literal(operands[0].0), literal(operands[1].0)];
    for (index, (expr, _)) in operands.into_iter().enumerate() {
        let (Some(value), Some(expr)) = (kinds[index], expr) else {
            continue;
        };
        ctx.error(
            crate::diagnostic_messages::messages::value_cannot_be_used_here(value),
            expr.span(),
        );
    }
    // The literal is "treated as having the type of the other operand", so only the other
    // operand can fail the operator's own check: the literal side reads as `any`.
    for index in 0..2 {
        if kinds[index].is_some() {
            types[index] = any;
        }
    }
    (types[0], types[1])
}

// `-x[0]`, `+maybe`, `~a?.b`: a unary arithmetic operator needs a value that is there.
pub(super) fn report_nullish_operand(
    expr: &Expression,
    ty: TypeId,
    ctx: &mut CheckContext<'_, '_>,
) {
    if matches!(expr, Expression::NullLiteral(_))
        || matches!(expr, Expression::Identifier(id) if id.name == "undefined")
        || !ctx.option(crate::check_options::OptionField::StrictNullChecks)
    {
        return;
    }
    let (has_null, has_undefined) = nullish_members(ctx, ty);
    if has_null || has_undefined {
        ctx.error(
            crate::diagnostic_messages::messages::possibly_nullish(
                entity_name(expr).as_deref(),
                has_null,
                has_undefined,
            ),
            expr.span(),
        );
    }
}

// tsc reports an operand that may be null or undefined where the operator needs a
// number once, on the operand, and then goes on with the operand's type without them,
// so `a + 1` with `a: number | undefined` is that one error and not an operator
// mismatch. Applies when the other operand is not a string (`"s" + a` concatenates) and
// what is left of the operand is a number (or, for a comparison, a string).
//
// Returns the operand types to carry on with.
pub(super) fn strip_possibly_nullish(
    operator: BinaryOperator,
    operands: [(&Expression, TypeId); 2],
    ctx: &mut CheckContext<'_, '_>,
) -> (TypeId, TypeId) {
    let relational = matches!(
        operator,
        BinaryOperator::LessThan
            | BinaryOperator::LessEqualThan
            | BinaryOperator::GreaterThan
            | BinaryOperator::GreaterEqualThan
    );
    let numeric = relational
        || matches!(
            operator,
            BinaryOperator::Addition
                | BinaryOperator::Subtraction
                | BinaryOperator::Multiplication
                | BinaryOperator::Division
                | BinaryOperator::Remainder
                | BinaryOperator::Exponential
        );
    if !numeric {
        return (operands[0].1, operands[1].1);
    }

    let string_ty = ctx.arena.string();
    let number_ty = ctx.arena.number();
    let is_string = |ctx: &mut CheckContext<'_, '_>, ty: TypeId| {
        ty != ctx.arena.any() && ctx.semantic().is_assignable(ty, string_ty)
    };
    let sides_are_strings = [is_string(ctx, operands[0].1), is_string(ctx, operands[1].1)];

    let mut result = [operands[0].1, operands[1].1];
    for (index, (expr, ty)) in operands.into_iter().enumerate() {
        // `+` with a string on the other side is concatenation, which accepts anything.
        if operator == BinaryOperator::Addition && sides_are_strings[1 - index] {
            continue;
        }
        let (has_null, has_undefined) = nullish_members(ctx, ty);
        if !has_null && !has_undefined {
            continue;
        }
        let rest = narrow_to_non_nullish(&mut ctx.arena, ty);
        let fits_numeric =
            is_number_or_bigint(&ctx.arena, rest) || ctx.semantic().is_assignable(rest, number_ty);
        let fits_string = relational && ctx.semantic().is_assignable(rest, string_ty);
        let fits = fits_numeric || fits_string;
        if !fits {
            continue;
        }
        let name = entity_name(expr);
        if ctx.option(crate::check_options::OptionField::StrictNullChecks) {
            ctx.error(
                crate::diagnostic_messages::messages::possibly_nullish(
                    name.as_deref(),
                    has_null,
                    has_undefined,
                ),
                expr.span(),
            );
        }
        result[index] = rest;
    }
    (result[0], result[1])
}

pub(super) fn nullish_members(ctx: &CheckContext<'_, '_>, ty: TypeId) -> (bool, bool) {
    let members = match ctx.arena.get(ty) {
        Type::Union(members) => members.clone(),
        _ => vec![ty],
    };
    let has = |wanted: fn(&Type) -> bool| members.iter().any(|&m| wanted(ctx.arena.get(m)));
    (
        has(|t| matches!(t, Type::Null)),
        has(|t| matches!(t, Type::Undefined)),
    )
}

// The source text tsc names an operand by: a plain name, or a chain of property
// accesses on one (`o.v`, `this.items`). Anything else (a call, an index) has none.
pub(super) fn entity_name(expr: &Expression) -> Option<String> {
    match expr {
        Expression::Identifier(id) => Some(id.name.to_string()),
        Expression::ThisExpression(_) => Some("this".to_string()),
        Expression::ParenthesizedExpression(inner) => entity_name(&inner.expression),
        Expression::StaticMemberExpression(member) if !member.optional => Some(format!(
            "{}.{}",
            entity_name(&member.object)?,
            member.property.name
        )),
        _ => None,
    }
}

// TS2367: the two sides of an equality comparison are not comparable. Literal-set
// and constrained-parameter cases are kept here because they also determine how the
// diagnostic prints its operands; the semantic relation itself lives in SemanticQueries.
// The literal types a type is made of, when it is one literal or a union of only literals.
fn literal_members(ctx: &CheckContext<'_, '_>, type_id: TypeId) -> Option<Vec<TypeId>> {
    let is_literal = |id: TypeId| {
        matches!(
            ctx.arena.get(id),
            Type::StringLiteral(_) | Type::NumberLiteral(_) | Type::BooleanLiteral(_)
        )
    };
    match ctx.arena.get(type_id) {
        Type::Union(members) if members.iter().all(|&m| is_literal(m)) => Some(members.to_vec()),
        _ if is_literal(type_id) => Some(vec![type_id]),
        _ => None,
    }
}

fn comparison_has_no_overlap(ctx: &mut CheckContext<'_, '_>, left: TypeId, right: TypeId) -> bool {
    // Two sets of literals with no member in common (`"a" | "b"` against `"c"`).
    if let (Some(left_members), Some(right_members)) =
        (literal_members(ctx, left), literal_members(ctx, right))
    {
        return !left_members.iter().any(|l| {
            right_members
                .iter()
                .any(|r| ctx.arena.get(*l) == ctx.arena.get(*r))
        });
    }
    // Constraint expansion, union handling, and the comparison-specific rules for
    // unrelated object/function shapes and distinct open type parameters all live in
    // SemanticQueries. The bridge only owns diagnostic selection and rendering.
    !ctx.semantic().is_comparable(left, right)
}

pub(super) fn infer_binary_expression_type(
    operator: BinaryOperator,
    left: TypeId,
    right: TypeId,
    span: Span,
    ctx: &mut CheckContext<'_, '_>,
) -> TypeId {
    match operator {
        BinaryOperator::Equality
        | BinaryOperator::Inequality
        | BinaryOperator::StrictEquality
        | BinaryOperator::StrictInequality => {
            if comparison_has_no_overlap(ctx, left, right) {
                // tsc names the literals when both sides are literal types, and otherwise the
                // primitives they belong to. A type parameter keeps its own name on its side
                // (tsc reports `T` rather than its constraint's primitive), and the other side
                // is shown as its literal when it is one (so `T` against `"x"` reads `'T' and
                // '"x"'`, not `'T' and 'string'`).
                let literal = |ctx: &CheckContext<'_, '_>, type_id: TypeId| {
                    literal_members(ctx, type_id).is_some()
                };
                let is_generic = |ctx: &CheckContext<'_, '_>, type_id: TypeId| {
                    matches!(ctx.arena.get(type_id), Type::GenericParameter(..))
                };
                let one_generic = is_generic(ctx, left) || is_generic(ctx, right);
                let (shown_left, shown_right) = if one_generic {
                    let show = |ctx: &CheckContext<'_, '_>, type_id: TypeId| {
                        if literal(ctx, type_id) {
                            type_id
                        } else {
                            crate::types::widen(&ctx.arena, type_id)
                        }
                    };
                    (show(ctx, left), show(ctx, right))
                } else if literal(ctx, left) && literal(ctx, right) {
                    (left, right)
                } else {
                    (
                        crate::types::widen(&ctx.arena, left),
                        crate::types::widen(&ctx.arena, right),
                    )
                };
                ctx.error(
                    crate::diagnostic_messages::messages::comparison_no_overlap(
                        &ctx.arena,
                        shown_left,
                        shown_right,
                    ),
                    span,
                );
            }
            ctx.arena.boolean()
        }

        BinaryOperator::LessThan
        | BinaryOperator::LessEqualThan
        | BinaryOperator::GreaterThan
        | BinaryOperator::GreaterEqualThan => {
            // tsc accepts a relational comparison when either side is any, when both sides
            // are numeric, or when neither is numeric and the operands satisfy
            // TypeScript's symmetric `areTypesComparable` relation. Equality uses
            // the same relation with its nullable-target exception. The additional
            // numeric branch is why `1 < 2` is accepted while `string < number` is TS2365.
            // Literal types are widened to their base primitive first, so `"a" < "b"` reads as string <
            // string and a union of number literals counts as numeric.
            let error_ty = ctx.arena.error();
            if left == error_ty || right == error_ty {
                return ctx.arena.boolean();
            }
            // tsc has its own code for an `unknown` operand (TS18046) and for a `symbol`
            // one (TS2469); neither is modeled here, so such an operand stays silent
            // rather than being reported under this code.
            if may_be_unknown(ctx, left) || may_be_unknown(ctx, right) {
                return ctx.arena.boolean();
            }
            let any_ty = ctx.arena.any();
            if left == any_ty || right == any_ty {
                return ctx.arena.boolean();
            }
            let left = widen_for_comparison(ctx, left);
            let right = widen_for_comparison(ctx, right);
            let left_numeric = is_number_or_bigint(&ctx.arena, left);
            let right_numeric = is_number_or_bigint(&ctx.arena, right);
            let ok = if left_numeric && right_numeric {
                true
            } else if !left_numeric && !right_numeric {
                ctx.semantic().is_comparable(left, right)
            } else {
                false
            };
            if !ok {
                let operator = match operator {
                    BinaryOperator::LessThan => "<",
                    BinaryOperator::LessEqualThan => "<=",
                    BinaryOperator::GreaterThan => ">",
                    _ => ">=",
                };
                push_binary_op_mismatch(ctx, span, operator, left, right);
            }
            ctx.arena.boolean()
        }

        // JavaScript's + is overloaded: string concatenation if either side could
        // be a string, otherwise numeric addition if both sides could be numbers.
        // The string check is tried first since that matches runtime semantics,
        // where "1" + 1 is string concatenation, not addition.
        BinaryOperator::Addition => {
            // Read before calling ctx.semantic(): SemanticQueries borrows
            // ctx.arena and ctx.relation_cache together for as long as it lives,
            // so ctx.arena can't be reached again (even just to read a fixed
            // primitive id) while a SemanticQueries value from an earlier call
            // in this same expression is still alive.
            // Problem: after `total + x.length` reported `x` as possibly null, `x.length`
            // was the error type, which is assignable to string, so the sum counted as a
            // string concatenation and `total = ...` reported a second, unrelated
            // mismatch.
            // Picked: an operand that is already an error makes the sum an error too,
            // which every later check treats as silent, so one mistake reports once.
            let error_ty = ctx.arena.error();
            if left == error_ty || right == error_ty {
                return error_ty;
            }
            let any_ty = ctx.arena.any();
            if left == any_ty || right == any_ty {
                // Checked before the string/number rules below, not after: `any`
                // is a subtype of every type, string included, so `is_string`
                // would otherwise already be true for `any + 1` and wrongly win,
                // reporting `string` instead of the `any` real TypeScript infers.
                return ctx.arena.any();
            }
            let string_ty = ctx.arena.string();
            let number_ty = ctx.arena.number();
            let bigint_ty = ctx.arena.bigint();
            let left_is_string = ctx.semantic().is_assignable(left, string_ty);
            let right_is_string = ctx.semantic().is_assignable(right, string_ty);
            let is_string = left_is_string || right_is_string;
            let left_is_bigint = ctx.semantic().is_assignable(left, bigint_ty);
            let right_is_bigint = ctx.semantic().is_assignable(right, bigint_ty);
            let both_bigint = left_is_bigint && right_is_bigint;
            let left_is_number = ctx.semantic().is_assignable(left, number_ty);
            let right_is_number = ctx.semantic().is_assignable(right, number_ty);
            let both_number = left_is_number && right_is_number;
            if is_string {
                ctx.arena.string()
            } else if both_bigint {
                bigint_ty
            } else if both_number {
                number_ty
            } else {
                let operator = ctx.compound_operator.unwrap_or("+");
                push_binary_op_mismatch(ctx, span, operator, left, right);
                ctx.arena.error()
            }
        }

        BinaryOperator::Subtraction
        | BinaryOperator::Multiplication
        | BinaryOperator::Division
        | BinaryOperator::Remainder
        | BinaryOperator::Exponential => {
            // No `any` special-case here, unlike Addition above: verified
            // against real tsc (see
            // tests/fixtures/misc-fixes/any_minus_number_infers_number_not_any.ts),
            // `any - 1` actually infers `number`, not `any`. Only `+` propagates
            // `any` in real TypeScript, because of its ambiguity between the
            // string and number overloads when one side is `any`; every other
            // arithmetic operator only has a (number, number) => number
            // overload, and `any` simply satisfies that parameter type the same
            // way it satisfies any other. BigInt has a parallel overload whose
            // result remains bigint; mixing the two primitive domains is TS2365.
            let number_ty = ctx.arena.number();
            let bigint_ty = ctx.arena.bigint();
            let any_ty = ctx.arena.any();
            let left_number = ctx.semantic().is_assignable(left, number_ty);
            let right_number = ctx.semantic().is_assignable(right, number_ty);
            let left_bigint = left != ctx.arena.any()
                && left != ctx.arena.never()
                && ctx.semantic().is_assignable(left, bigint_ty);
            let right_bigint = right != ctx.arena.any()
                && right != ctx.arena.never()
                && ctx.semantic().is_assignable(right, bigint_ty);
            let left_any = left == any_ty;
            let right_any = right == any_ty;
            let generic_numeric_pair = (is_numeric_generic_parameter(&ctx.arena, left)
                || is_numeric_generic_parameter(&ctx.arena, right))
                && (is_number_or_bigint(&ctx.arena, left) || left_any)
                && (is_number_or_bigint(&ctx.arena, right) || right_any);
            if generic_numeric_pair {
                // TypeScript accepts arithmetic when a constrained numeric type parameter
                // participates, even with a different numeric operand, but widens the
                // result to number. A compound write back to T is checked separately.
                number_ty
            } else if left_any && right_any {
                // `any - any` follows the number overload, as in TypeScript.
                number_ty
            } else if (left_any && right_bigint) || (right_any && left_bigint) {
                // With one concrete bigint operand the bigint overload is selected:
                // `any - 1n` is bigint, not any (nor number).
                bigint_ty
            } else if left_bigint && right_bigint {
                bigint_ty
            } else if left_number && right_number {
                number_ty
            } else if (left_bigint && right_number) || (left_number && right_bigint) {
                push_binary_op_mismatch(
                    ctx,
                    span,
                    ctx.compound_operator.unwrap_or(match operator {
                        BinaryOperator::Subtraction => "-",
                        BinaryOperator::Multiplication => "*",
                        BinaryOperator::Division => "/",
                        BinaryOperator::Remainder => "%",
                        _ => "**",
                    }),
                    crate::types::widen(&ctx.arena, left),
                    crate::types::widen(&ctx.arena, right),
                );
                ctx.arena.error()
            } else {
                // One diagnostic per bad side, as tsc reports it (TS2362 and
                // TS2363). Both land on the operand spans when the bridge has them.
                if !(left_number || left_bigint || left_any) {
                    ctx.error(
                        crate::diagnostic_messages::messages::arithmetic_left_operand_invalid(),
                        ctx.operand_spans.map_or(span, |spans| spans.0),
                    );
                }
                if !(right_number || right_bigint || right_any) {
                    ctx.error(
                        crate::diagnostic_messages::messages::arithmetic_right_operand_invalid(),
                        ctx.operand_spans.map_or(span, |spans| spans.1),
                    );
                }
                ctx.arena.error()
            }
        }

        // Shifts and bitwise operators hold their operands to the same numeric-domain
        // rule as arithmetic. Number operands produce number; bigint operands produce
        // bigint except for unsigned right shift, which is forbidden.
        BinaryOperator::ShiftLeft
        | BinaryOperator::ShiftRight
        | BinaryOperator::ShiftRightZeroFill
        | BinaryOperator::BitwiseAnd
        | BinaryOperator::BitwiseOR
        | BinaryOperator::BitwiseXOR => {
            // An operand that is already an error makes the result one too, so one
            // mistake reports once, as the Addition arm does.
            let error_ty = ctx.arena.error();
            if left == error_ty || right == error_ty {
                return error_ty;
            }
            // tsc has its own code for an `unknown` operand (TS18046), which this
            // checker does not model; such an operand stays silent rather than being
            // reported under the arithmetic code.
            if may_be_unknown(ctx, left) || may_be_unknown(ctx, right) {
                return ctx.arena.number();
            }
            let number_ty = ctx.arena.number();
            let bigint_ty = ctx.arena.bigint();
            let left_number = ctx.semantic().is_assignable(left, number_ty);
            let right_number = ctx.semantic().is_assignable(right, number_ty);
            let left_bigint = left != ctx.arena.any()
                && left != ctx.arena.never()
                && ctx.semantic().is_assignable(left, bigint_ty);
            let right_bigint = right != ctx.arena.any()
                && right != ctx.arena.never()
                && ctx.semantic().is_assignable(right, bigint_ty);
            let any_ty = ctx.arena.any();
            let left_any = left == any_ty;
            let right_any = right == any_ty;
            let generic_numeric_pair = (is_numeric_generic_parameter(&ctx.arena, left)
                || is_numeric_generic_parameter(&ctx.arena, right))
                && (is_number_or_bigint(&ctx.arena, left) || left_any)
                && (is_number_or_bigint(&ctx.arena, right) || right_any);
            if generic_numeric_pair {
                // TSC accepts these operators when a numeric-constrained type parameter
                // participates, including T extends bigint and >>>. The generic result
                // is number rather than the concrete bigint result of a bigint operand.
                number_ty
            } else if operator == BinaryOperator::ShiftRightZeroFill
                && ((left_any && right_bigint) || (right_any && left_bigint))
            {
                // Unsigned right shift is forbidden for bigint even when the other side
                // is `any`; it does not acquire a valid overload through `any`.
                push_binary_op_mismatch(
                    ctx,
                    span,
                    ctx.compound_operator.unwrap_or(">>>"),
                    left,
                    right,
                );
                ctx.arena.error()
            } else if left_any && right_any {
                number_ty
            } else if (left_any && right_bigint) || (right_any && left_bigint) {
                bigint_ty
            } else if left_bigint && right_bigint {
                if operator == BinaryOperator::ShiftRightZeroFill {
                    push_binary_op_mismatch(
                        ctx,
                        span,
                        ctx.compound_operator.unwrap_or(">>>"),
                        left,
                        right,
                    );
                    ctx.arena.error()
                } else {
                    bigint_ty
                }
            } else if left_number && right_number {
                number_ty
            } else if (left_bigint && right_number) || (left_number && right_bigint) {
                push_binary_op_mismatch(
                    ctx,
                    span,
                    ctx.compound_operator.unwrap_or(match operator {
                        BinaryOperator::ShiftLeft => "<<",
                        BinaryOperator::ShiftRight => ">>",
                        BinaryOperator::ShiftRightZeroFill => ">>>",
                        BinaryOperator::BitwiseAnd => "&",
                        BinaryOperator::BitwiseOR => "|",
                        _ => "^",
                    }),
                    crate::types::widen(&ctx.arena, left),
                    crate::types::widen(&ctx.arena, right),
                );
                ctx.arena.error()
            } else {
                // One diagnostic per bad side, as tsc reports it (TS2362 and TS2363).
                if !(left_number || left_bigint || left_any) {
                    ctx.error(
                        crate::diagnostic_messages::messages::arithmetic_left_operand_invalid(),
                        ctx.operand_spans.map_or(span, |spans| spans.0),
                    );
                }
                if !(right_number || right_bigint || right_any) {
                    ctx.error(
                        crate::diagnostic_messages::messages::arithmetic_right_operand_invalid(),
                        ctx.operand_spans.map_or(span, |spans| spans.1),
                    );
                }
                ctx.arena.error()
            }
        }

        _ => ctx.arena.error(),
    }
}

// Relational operators accept number and bigint operands in either order, including
// unions made entirely from those domains (`number | bigint < 1` is legal). This is
// deliberately broader than arithmetic operators, which reject mixed-domain unions.
fn is_number_or_bigint(arena: &crate::arena::TypeArena, id: TypeId) -> bool {
    match arena.get(id) {
        Type::Number | Type::NumberLiteral(_) | Type::BigInt => true,
        Type::Union(members) => members
            .iter()
            .all(|member| is_number_or_bigint(arena, *member)),
        // A branded primitive (`number & { __brand: any }`) is numeric through its number member.
        Type::Intersection(members) => members
            .iter()
            .any(|member| is_number_or_bigint(arena, *member)),
        Type::GenericParameter(_, _, Some(bound)) => is_number_or_bigint(arena, *bound),
        _ => false,
    }
}

fn is_numeric_generic_parameter(arena: &crate::arena::TypeArena, id: TypeId) -> bool {
    matches!(arena.get(id), Type::GenericParameter(_, _, Some(bound)) if is_number_or_bigint(arena, *bound))
}

// Whether `unknown` is the type or one of a union's members.
pub(super) fn may_be_unknown(ctx: &CheckContext<'_, '_>, id: TypeId) -> bool {
    match ctx.arena.get(id) {
        Type::Unknown => true,
        Type::Union(members) => members
            .iter()
            .any(|&member| matches!(ctx.arena.get(member), Type::Unknown)),
        _ => false,
    }
}

// The widening tsc applies to a relational operand before comparing it
// (getBaseTypeOfLiteralTypeForComparison): a literal becomes its base
// primitive, and a union whose members all widen to the same primitive
// collapses to that primitive ("a" | "b" reads as string, 1 | 2 as number).
fn widen_for_comparison(ctx: &CheckContext<'_, '_>, id: TypeId) -> TypeId {
    if let Type::Union(members) = ctx.arena.get(id) {
        let widened = members
            .iter()
            .map(|&m| crate::types::widen_to_primitive(&ctx.arena, m))
            .collect::<Vec<_>>();
        if widened.iter().all(|&w| w == widened[0]) {
            return widened[0];
        }
        return id;
    }
    crate::types::widen_to_primitive(&ctx.arena, id)
}

// Both mismatch sites above (`+` and the arithmetic group) need the same
// diagnostic shape and differ only in which operator string to name, so it's
// pulled out here rather than duplicated: if the message format changes,
// there is one call to update instead of two that have to be kept in sync.
fn push_binary_op_mismatch(
    ctx: &mut CheckContext<'_, '_>,
    span: Span,
    operator: &str,
    left: TypeId,
    right: TypeId,
) {
    ctx.error(
        crate::diagnostic_messages::messages::binary_operand_type_mismatch(
            &ctx.arena, operator, left, right,
        ),
        span,
    );
}
