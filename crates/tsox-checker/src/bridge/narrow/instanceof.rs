// Owns: narrowing by `x instanceof C`, including the library classes.

use super::*;

// `pet instanceof Dog`: keeps the members that are instances of the class, using the
// checker's own assignability, so a subclass counts as its parent. A member that is a
// supertype of the class (declared `Animal`, tested against `Dog`) becomes the class in
// the true branch. Types are structural here, as in TypeScript, so two classes with
// identical shapes cannot be told apart by instanceof, in tsc either.
//
// `any` and `unknown` become the class in the true branch and stay as they are in the
// false one. The error type and a generic parameter are left alone on both sides,
// because narrowing them would turn a gap in this checker's model into errors on valid
// code. The right-hand side must resolve to a declared type; anything else (a
// variable, a call, an unknown name) narrows nothing.
pub(super) fn narrow_by_instanceof(
    bin: &BinaryExpression,
    scoping: &Scoping,
    ctx: &mut CheckContext<'_, '_>,
) -> (NarrowState, NarrowState) {
    let Expression::Identifier(value) = &bin.left else {
        return empty_pair();
    };
    let Expression::Identifier(class) = &bin.right else {
        return empty_pair();
    };
    narrow_to_class(value, class, scoping, ctx)
}

// `x.constructor === C` (or `x["constructor"]`): where it holds, `x` is an instance of `C`. Where
// it does not, `x` may still be one of a subclass, so that branch is left alone.
pub(super) fn narrow_by_constructor(
    bin: &BinaryExpression,
    negated: bool,
    scoping: &Scoping,
    ctx: &mut CheckContext<'_, '_>,
) -> Option<(NarrowState, NarrowState)> {
    let (object, class) = [(&bin.left, &bin.right), (&bin.right, &bin.left)]
        .into_iter()
        .find_map(|(read, class)| {
            let object = match read {
                Expression::StaticMemberExpression(member)
                    if member.property.name == "constructor" =>
                {
                    &member.object
                }
                Expression::ComputedMemberExpression(member)
                    if matches!(&member.expression, Expression::StringLiteral(key)
                        if key.value == "constructor") =>
                {
                    &member.object
                }
                _ => return None,
            };
            match (object, class) {
                (Expression::Identifier(object), Expression::Identifier(class)) => {
                    Some((object, class))
                }
                _ => None,
            }
        })?;
    let (holds, _) = narrow_to_class(object, class, scoping, ctx);
    let (_, unchanged) = empty_pair();
    Some(if negated {
        (unchanged, holds)
    } else {
        (holds, unchanged)
    })
}

fn narrow_to_class(
    value: &oxc_ast::ast::IdentifierReference,
    class: &oxc_ast::ast::IdentifierReference,
    scoping: &Scoping,
    ctx: &mut CheckContext<'_, '_>,
) -> (NarrowState, NarrowState) {
    let Some(symbol_id) = resolve_symbol_id(value, scoping) else {
        return empty_pair();
    };
    // `x instanceof Object` and `x instanceof Function` say nothing tsc narrows by: `any` stays
    // `any`, and any other member is kept. They are library interfaces now, which would
    // otherwise be read as a class the file declares.
    if matches!(&*class.name, "Object" | "Function") && resolve_symbol_id(class, scoping).is_none()
    {
        // `instanceof Object` does rule the primitives out where it holds.
        let Some(members) = current_type(ctx, symbol_id)
            .filter(|_| &*class.name == "Object")
            .and_then(|current| union_members(&ctx.arena, current))
        else {
            return empty_pair();
        };
        // Where it does not hold, the check falls back to the primitives.
        let (objects, others): (Vec<_>, Vec<_>) = members.into_iter().partition(|&member| {
            !matches!(
                ctx.arena.get(member),
                Type::String
                    | Type::StringLiteral(_)
                    | Type::Number
                    | Type::NumberLiteral(_)
                    | Type::Boolean
                    | Type::BooleanLiteral(_)
                    | Type::BigInt
                    | Type::Null
                    | Type::Undefined
            )
        });
        if objects.is_empty() {
            return empty_pair();
        }
        // A type parameter or `any` may hold either, so it stays on both sides.
        let mut others = others;
        others.extend(objects.iter().copied().filter(|&member| {
            matches!(
                ctx.arena.get(member),
                Type::Any | Type::Unknown | Type::Error | Type::GenericParameter(..)
            )
        }));
        let holds = ctx.arena.alloc_union(objects);
        let rest = if others.is_empty() {
            empty_pair().1
        } else {
            NarrowState::from_single(symbol_id, ctx.arena.alloc_union(others))
        };
        return (NarrowState::from_single(symbol_id, holds), rest);
    }
    // A local binding of the name that is not a class (`function f(x, Promise: any)`) is a variable that
    // holds a constructor: it says nothing about the type, whatever a library declares under the
    // same name.
    if let Some(class_symbol) = resolve_symbol_id(class, scoping) {
        if !scoping.symbol_flags(class_symbol).is_class()
            && scoping.symbol_scope_id(class_symbol) != scoping.root_scope_id()
        {
            return empty_pair();
        }
    }
    let resolution = ctx.namespace.resolve(&class.name, &mut ctx.arena);
    let Resolution::Resolved(target) = resolution else {
        // A name the file binds itself (a variable holding a constructor) says nothing
        // about the type; one it does not bind may be a standard library class.
        if resolve_symbol_id(class, scoping).is_some() {
            // What a variable constructs is not followed here: `any` where it holds, so no
            // member is reported missing from the type it had.
            let holds = ctx.arena.any();
            let (_, unchanged) = empty_pair();
            return (NarrowState::from_single(symbol_id, holds), unchanged);
        }
        return narrow_by_lib_instanceof(&class.name, symbol_id, ctx);
    };
    let Some(current) = current_type(ctx, symbol_id) else {
        return empty_pair();
    };

    let members = union_members(&ctx.arena, current).unwrap_or_else(|| vec![current]);
    let mut true_members = Vec::with_capacity(members.len());
    let mut false_members = Vec::with_capacity(members.len());
    for member in members {
        let (open_ended, unknowable) = {
            let ty = ctx.arena.get(member);
            (
                matches!(ty, Type::Any | Type::Unknown),
                matches!(ty, Type::Error | Type::GenericParameter(..)),
            )
        };
        if unknowable {
            true_members.push(member);
            false_members.push(member);
        } else if open_ended {
            true_members.push(target);
            false_members.push(member);
        } else if ctx.semantic().is_assignable(member, target) {
            true_members.push(member);
            // Another class of the same shape is not an instance of this one, so the false
            // branch keeps it.
            if member != target
                && ctx.semantic().is_assignable(target, member)
                && crate::type_display::display_type(&ctx.arena, member)
                    != crate::type_display::display_type(&ctx.arena, target)
            {
                false_members.push(member);
            }
        } else {
            false_members.push(member);
            if ctx.semantic().is_assignable(target, member) {
                true_members.push(target);
            }
        }
    }
    let true_type = ctx.arena.alloc_union(true_members);
    let false_type = ctx.arena.alloc_union(false_members);
    (
        NarrowState::from_single(symbol_id, true_type),
        NarrowState::from_single(symbol_id, false_type),
    )
}

// How `instanceof` reads a standard library class the file does not declare. `Promise`
// and `Array` have types here, so their instances can be told apart; every other class
// (`Date`, `Error`, `Map`, ...) has no type and reads as `any`, like a `new Date()`.
#[derive(Clone, Copy)]
pub(super) enum LibClass {
    Promise,
    Array,
    Unmodelled,
}

pub(super) fn lib_class(name: &str) -> Option<LibClass> {
    match name {
        "Promise" => Some(LibClass::Promise),
        "Array" => Some(LibClass::Array),
        _ if is_lib_global_type(name) => Some(LibClass::Unmodelled),
        _ => None,
    }
}

// `value instanceof Date` where `Date` comes from the standard library. `unknown` and
// `any` become the class in the true branch, which for a class without a type is `any`,
// so `val.getTime()` is not an error, and stay as they are in the false one.
//
// For `Promise` and `Array` a member is kept in the true branch if it is one and in the
// false branch if it is not, so `fn instanceof Promise` leaves the function member of
// `F | Promise<T>` behind. A true branch with nothing left keeps the type it had, as a
// member this checker cannot place is not worth a `never`. Any other class narrows only
// `any` and `unknown`; a member it cannot tell apart stays on both sides.
pub(super) fn narrow_by_lib_instanceof(
    class: &str,
    symbol_id: SymbolId,
    ctx: &mut CheckContext<'_, '_>,
) -> (NarrowState, NarrowState) {
    let Some(kind) = lib_class(class) else {
        return empty_pair();
    };
    let Some(current) = current_type(ctx, symbol_id) else {
        return empty_pair();
    };

    let any = ctx.arena.any();
    let target = match kind {
        LibClass::Promise => ctx.arena.alloc_promise(any),
        LibClass::Array => ctx.arena.alloc(Type::Array(any)),
        LibClass::Unmodelled => any,
    };
    let members = union_members(&ctx.arena, current).unwrap_or_else(|| vec![current]);
    let mut true_members = Vec::with_capacity(members.len());
    let mut false_members = Vec::with_capacity(members.len());
    for member in members {
        let ty = ctx.arena.get(member);
        let open_ended = matches!(ty, Type::Any | Type::Unknown);
        let unknowable = matches!(ty, Type::Error | Type::GenericParameter(..));
        let instance = match kind {
            LibClass::Promise => ctx.arena.is_promise(member),
            LibClass::Array => matches!(ty, Type::Array(_)),
            LibClass::Unmodelled => false,
        };
        if open_ended {
            true_members.push(target);
            false_members.push(member);
        } else if unknowable || matches!(kind, LibClass::Unmodelled) {
            true_members.push(member);
            false_members.push(member);
        } else if instance {
            true_members.push(member);
        } else {
            false_members.push(member);
        }
    }
    let true_type = if true_members.is_empty() {
        current
    } else {
        ctx.arena.alloc_union(true_members)
    };
    let false_type = ctx.arena.alloc_union(false_members);
    (
        NarrowState::from_single(symbol_id, true_type),
        NarrowState::from_single(symbol_id, false_type),
    )
}
