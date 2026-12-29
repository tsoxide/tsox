// Owns: which `typeof` tags exist and how a tag filters a type.

use super::*;

pub(super) fn is_known_typeof_tag(tag: &str) -> bool {
    matches!(
        tag,
        "string" | "number" | "boolean" | "bigint" | "symbol" | "undefined" | "object" | "function"
    )
}

// `typeof null` is "object" in JavaScript, so null belongs with objects and
// arrays here rather than with the primitives, and a `typeof x === "object"`
// check therefore does not remove null from x.
pub(super) fn matches_typeof_tag(arena: &TypeArena, id: TypeId, tag: &str) -> bool {
    // A branded primitive (`string & { __brand }`) answers as its primitive does.
    if let Type::Intersection(parts) = arena.get(id) {
        let primitive = parts.iter().find(|&&part| {
            matches!(
                arena.get(part),
                Type::String
                    | Type::StringLiteral(_)
                    | Type::Number
                    | Type::NumberLiteral(_)
                    | Type::Boolean
                    | Type::BooleanLiteral(_)
                    | Type::BigInt
            )
        });
        if let Some(&primitive) = primitive {
            return matches_typeof_tag(arena, primitive, tag);
        }
    }
    matches!(
        (arena.get(id), tag),
        (Type::String | Type::StringLiteral(_), "string")
            | (Type::Number | Type::NumberLiteral(_), "number")
            | (Type::Boolean | Type::BooleanLiteral(_), "boolean")
            | (Type::BigInt, "bigint")
            | (Type::Undefined, "undefined")
            | (
                Type::Object(_) | Type::Array(_) | Type::Tuple(_) | Type::Null | Type::NonPrimitive,
                "object"
            )
            | (Type::Function(_), "function")
    )
}

// `unknown` becomes the matching primitive in the true branch (`typeof x ===
// "string"` makes an unknown `x` a string) and stays unknown otherwise. `any`, the
// error type and a generic parameter are kept as they are on both sides: narrowing
// them to never would turn a gap in this checker's model into errors on valid
// source. A lone (non-union) type is handled as a one-member union, so one that
// does not match still ends up as never.
// The global `Function` type, which `typeof x === "function"` narrows an unknown `x` to. Looked up
// before a narrowing callback runs, since the callback has only the arena.
pub(super) fn global_function_type(ctx: &mut CheckContext<'_, '_>, tag: &str) -> Option<TypeId> {
    if tag != "function" {
        return None;
    }
    match ctx.namespace.resolve("Function", &mut ctx.arena) {
        Resolution::Resolved(id) => Some(id),
        _ => None,
    }
}

pub(super) fn narrow_by_typeof(
    arena: &mut TypeArena,
    id: TypeId,
    tag: &str,
    want_match: bool,
    function: Option<TypeId>,
) -> TypeId {
    let members = union_members(arena, id).unwrap_or_else(|| vec![id]);
    let mut kept = Vec::with_capacity(members.len());
    for member in members {
        // A type parameter that `typeof x === "number"` matched is a `T & number` (tsc), unless its
        // bound already is a number. Excluded, it stays `T`.
        if want_match
            && let Type::GenericParameter(_, _, constraint) = *arena.get(member)
            && let Some(primitive) = primitive_for_tag(arena, tag)
        {
            let already = constraint
                .is_some_and(|bound| crate::subtyping::is_subtype(arena, bound, primitive));
            match (already, arena.alloc_intersection(vec![member, primitive])) {
                (false, Ok(narrowed)) => kept.push(narrowed),
                _ => kept.push(member),
            }
            continue;
        }
        // A type parameter is narrowed by its constraint, as tsc does: a branch the constraint
        // can be stays, and a branch it cannot be drops the parameter.
        if let Type::GenericParameter(_, _, Some(bound)) = *arena.get(member)
            && let Some(narrowed) = narrow_by_bound(arena, member, bound, tag, want_match)
        {
            kept.push(narrowed);
            continue;
        }
        let opaque = matches!(arena.get(member), Type::Error | Type::GenericParameter(..));
        let is_any = matches!(arena.get(member), Type::Any);
        let is_unknown = matches!(arena.get(member), Type::Unknown);
        // `{}` holds every non-nullish value, strings and numbers included. `typeof x ===
        // "string"` makes it a string, and the false side of `typeof x === "object"` cannot
        // remove it (`{} | string[]` after an early return for objects still holds the `{}` a
        // string would be).
        let empty_object = matches!(arena.get(member), Type::Object(object)
            if object
                .properties
                .iter()
                .all(|p| want_match && matches!(&*p.name, "toString" | "valueOf" | "toLocaleString"))
                && object.string_index.is_none()
                && object.number_index.is_none());
        if empty_object && want_match && matches!(tag, "string" | "number" | "boolean" | "bigint") {
            kept.push(primitive_for_tag(arena, tag).unwrap_or(member));
        } else if empty_object && !want_match && tag == "object" {
            kept.push(member);
        } else if opaque
            || (is_any && !want_match)
            // `any` is narrowed only to a primitive; `object` and `function` leave it as it is.
            || (is_any && primitive_for_tag(arena, tag).is_none())
        {
            kept.push(member);
        } else if is_unknown || (is_any && want_match) {
            if want_match {
                if tag == "object" {
                    // `typeof null` is "object" too: an unknown that is an object is `object | null`.
                    kept.push(arena.alloc(Type::NonPrimitive));
                    kept.push(arena.null());
                } else {
                    kept.push(primitive_for_tag(arena, tag).or(function).unwrap_or(member));
                }
            } else {
                kept.push(member);
            }
        } else if matches_typeof_tag(arena, member, tag) == want_match {
            kept.push(member);
        }
    }
    arena.alloc_union(kept)
}

pub(super) fn primitive_for_tag(arena: &TypeArena, tag: &str) -> Option<TypeId> {
    match tag {
        "string" => Some(arena.string()),
        "number" => Some(arena.number()),
        "boolean" => Some(arena.boolean()),
        "bigint" => Some(arena.bigint()),
        "undefined" => Some(arena.undefined()),
        _ => None,
    }
}

// Whether a typeof tag can hold for a value of this type. A type with a call signature is a
// function, and not an object; a type with none is an object for the `object` tag.
fn typeof_fits(arena: &TypeArena, id: TypeId, tag: &str) -> bool {
    match tag {
        "function" => is_callable(arena, id),
        "object" => !is_callable(arena, id) && matches_typeof_tag(arena, id, "object"),
        _ => matches_typeof_tag(arena, id, tag),
    }
}

fn is_callable(arena: &TypeArena, id: TypeId) -> bool {
    match arena.get(id) {
        Type::Function(_) => true,
        Type::Intersection(parts) => parts.iter().any(|part| is_callable(arena, *part)),
        _ => false,
    }
}

// The narrowing of a type parameter by its constraint, or `None` when the constraint says
// nothing (an unconstrained parameter, or one bound by `any`, `unknown` or another parameter).
fn narrow_by_bound(
    arena: &mut TypeArena,
    member: TypeId,
    bound: TypeId,
    tag: &str,
    want_match: bool,
) -> Option<TypeId> {
    let concrete = |id: TypeId| {
        !matches!(
            arena.get(id),
            Type::Any | Type::Unknown | Type::Error | Type::GenericParameter(..)
        )
    };
    let members = union_members(arena, bound).unwrap_or_else(|| vec![bound]);
    if !members.iter().all(|&id| concrete(id)) {
        return None;
    }
    if want_match {
        let fits = members.iter().any(|&id| typeof_fits(arena, id, tag));
        return Some(if fits { member } else { arena.never() });
    }
    if primitive_for_tag(arena, tag).is_some() {
        let remaining: Vec<TypeId> = members
            .iter()
            .copied()
            .filter(|&id| !typeof_fits(arena, id, tag))
            .collect();
        if remaining.len() == members.len() {
            return Some(member);
        }
        let rest = arena.alloc_union(remaining);
        return Some(match arena.alloc_intersection(vec![member, rest]) {
            Ok(narrowed) => narrowed,
            Err(_) => member,
        });
    }
    if members.iter().all(|&id| typeof_fits(arena, id, tag)) {
        Some(arena.never())
    } else {
        Some(member)
    }
}
