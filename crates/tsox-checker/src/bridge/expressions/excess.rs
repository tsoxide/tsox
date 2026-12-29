use oxc_ast::ast::{Expression, ObjectPropertyKind, PropertyKey};

use crate::arena::TypeId;
use crate::types::Type;

use super::super::context::CheckContext;

// TypeScript's excess property check: a *fresh* object literal, one written
// directly where a target type is expected, may not carry a property the target
// does not declare. The same object assigned through a variable first is no
// longer fresh, which is why this inspects the expression itself rather than
// living in structural subtyping (where `{ x, y }` is, correctly, a subtype of
// `{ x }`).
//
// Called only after the ordinary assignability check has already passed, so a
// literal that is wrong in some other way reports that one error, not two.
// Applies at the three places a literal meets an expected type today: a
// variable's declared type, a call argument, and a return statement. Recurses
// into nested literals whose target property is itself an object type. A target
// that is not a plain object type (a union, an unresolved generic parameter) is
// skipped, which is always safe, just less precise.
pub fn check_excess_properties(expr: &Expression, target: TypeId, ctx: &mut CheckContext<'_, '_>) {
    // The target types each branch, and each element of an array literal.
    match expr {
        Expression::ParenthesizedExpression(inner) => {
            return check_excess_properties(&inner.expression, target, ctx);
        }
        Expression::ConditionalExpression(conditional) => {
            check_excess_properties(&conditional.consequent, target, ctx);
            return check_excess_properties(&conditional.alternate, target, ctx);
        }
        Expression::ArrayExpression(array) => {
            if let Type::Array(element) = ctx.arena.get(target) {
                let element = *element;
                for item in array
                    .elements
                    .iter()
                    .filter_map(|item| item.as_expression())
                {
                    check_excess_properties(item, element, ctx);
                }
            }
            return;
        }
        _ => {}
    }
    let Expression::ObjectExpression(object) = expr else {
        return;
    };
    // Object targets keep the path below: it handles Record and recurses into nested literals.
    if matches!(ctx.arena.get(target), Type::Union(_) | Type::Mapped(_)) {
        check_known_excess(object, target, ctx);
        return;
    }
    // Record<K, V> and Promise<T> have an empty implementation body (see
    // type_annotation::resolve_builtin_generic). A Record literal must satisfy both
    // parts of its contract: every statically named key must belong to K, and its value
    // must fit V. Do not treat the second argument as an unrestricted index signature.
    if let (Some(key_domain), Some(value_type)) = (
        ctx.arena.record_key_type(target),
        ctx.arena.record_value_type(target),
    ) {
        for property in &object.properties {
            let ObjectPropertyKind::ObjectProperty(property) = property else {
                continue;
            };
            let (name, key_type, key_span) = match &property.key {
                PropertyKey::StaticIdentifier(key) => (
                    key.name.to_string(),
                    ctx.arena.alloc(Type::StringLiteral(key.name.to_string())),
                    key.span,
                ),
                PropertyKey::StringLiteral(key) => (
                    key.value.to_string(),
                    ctx.arena.alloc(Type::StringLiteral(key.value.to_string())),
                    key.span,
                ),
                PropertyKey::NumericLiteral(key) => (
                    key.value.to_string(),
                    ctx.arena.alloc(Type::NumberLiteral(key.value)),
                    key.span,
                ),
                // Computed and spread keys do not have a statically known member name.
                _ => continue,
            };
            if !crate::subtyping::is_subtype(&ctx.arena, key_type, key_domain) {
                ctx.error(
                    crate::diagnostic_messages::messages::excess_property(
                        &ctx.arena, &name, target,
                    ),
                    key_span,
                );
                continue;
            }
            check_excess_properties(&property.value, value_type, ctx);
        }
        return;
    }
    if ctx
        .arena
        .app_parts(target)
        .is_some_and(|(name, _)| name == "Promise")
    {
        return;
    }
    let Type::Object(target_object) = ctx.arena.get(target).clone() else {
        return;
    };

    for property in &object.properties {
        // Spreads and computed keys carry no statically known name to check.
        let ObjectPropertyKind::ObjectProperty(property) = property else {
            continue;
        };
        let PropertyKey::StaticIdentifier(key) = &property.key else {
            continue;
        };

        match target_object
            .properties
            .iter()
            .find(|p| *p.name == *key.name.as_str())
        {
            // A name the target does not list is the index signature's business.
            None if target_object.string_index.is_some()
                || (target_object.number_index.is_some()
                    && key.name.as_str().chars().all(|c| c.is_ascii_digit())) =>
            {
                let value = target_object
                    .string_index
                    .as_ref()
                    .or(target_object.number_index.as_ref())
                    .map(|index| index.value);
                if let Some(value) = value {
                    check_excess_properties(&property.value, value, ctx);
                }
            }
            None => ctx.error(
                crate::diagnostic_messages::messages::excess_property(
                    &ctx.arena, &key.name, target,
                ),
                key.span,
            ),
            Some(target_property) => {
                check_excess_properties(&property.value, target_property.type_id, ctx);
            }
        }
    }
}

// An object literal for a union or a generic mapped target is checked against the names the
// target certainly has. A name none of them has is an excess property (TS2353) on that name,
// reported once for the literal, as tsc reports it. This is conservative on purpose: a union
// must be all plain objects with no index signature, a mapped type must have a literal key set
// and an `as` clause, and a discriminated union is not narrowed to the matching member first.
// So it can miss an excess name tsc finds, but reports only names no member can take. Returns
// whether it reported.
pub fn check_known_excess(
    object: &oxc_ast::ast::ObjectExpression,
    target: TypeId,
    ctx: &mut CheckContext<'_, '_>,
) -> bool {
    let Some(known) = known_names(target, ctx) else {
        return false;
    };
    for property in &object.properties {
        let ObjectPropertyKind::ObjectProperty(property) = property else {
            continue;
        };
        let PropertyKey::StaticIdentifier(key) = &property.key else {
            continue;
        };
        if !known.iter().any(|name| name == key.name.as_str()) {
            ctx.error(
                crate::diagnostic_messages::messages::excess_property(
                    &ctx.arena, &key.name, target,
                ),
                key.span,
            );
            return true;
        }
    }
    false
}

// The property names a target is known to have, or `None` when the check does not apply.
fn known_names(target: TypeId, ctx: &mut CheckContext<'_, '_>) -> Option<Vec<String>> {
    match ctx.arena.get(target).clone() {
        Type::Union(members) => {
            let mut known: Vec<String> = Vec::new();
            for member in &members {
                let Type::Object(candidate) = ctx.arena.get(*member) else {
                    return None;
                };
                if candidate.string_index.is_some() || candidate.number_index.is_some() {
                    return None;
                }
                known.extend(candidate.properties.iter().map(|p| p.name.to_string()));
            }
            Some(known)
        }
        Type::Object(object) if object.string_index.is_none() && object.number_index.is_none() => {
            Some(
                object
                    .properties
                    .iter()
                    .map(|p| p.name.to_string())
                    .collect(),
            )
        }
        Type::Mapped(mapped) => {
            let name_type = mapped.name_type?;
            let keys = literal_keys(ctx.arena.get(mapped.constraint).clone(), ctx)?;
            let mut known = Vec::new();
            for key in keys {
                let literal = ctx.arena.alloc(Type::StringLiteral(key));
                let name = crate::semantic::GenericSolver::substitute_bound_type_params(
                    &mut ctx.arena,
                    name_type,
                    &[(mapped.key, literal)],
                );
                // A name that stays generic (`${K}${T}` with `T` unknown) names no known member.
                if let Type::StringLiteral(name) = ctx.arena.get(name) {
                    known.push(name.clone());
                }
            }
            Some(known)
        }
        _ => None,
    }
}

// The literal keys a constraint stands for: one string literal, or a union of them.
fn literal_keys(constraint: Type, ctx: &CheckContext<'_, '_>) -> Option<Vec<String>> {
    match constraint {
        Type::StringLiteral(key) => Some(vec![key]),
        Type::Union(members) => members
            .iter()
            .map(|member| match ctx.arena.get(*member) {
                Type::StringLiteral(key) => Some(key.clone()),
                _ => None,
            })
            .collect(),
        _ => None,
    }
}
