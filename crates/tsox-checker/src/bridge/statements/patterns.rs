use oxc_ast::ast::{ArrayPattern, BindingPattern, ObjectPattern, PropertyKey};
use oxc_semantic::Scoping;
use oxc_span::GetSpan;

use crate::arena::TypeId;
use crate::types::{Param, TupleElement, Type};

use super::super::context::CheckContext;
use super::super::expressions::{infer_expression_type, infer_member_access_type};
use super::super::narrow::narrow_to_non_nullish;

pub fn bind_params(
    params: &oxc_ast::ast::FormalParameters<'_>,
    param_types: &[Param],
    scoping: &Scoping,
    ctx: &mut CheckContext<'_, '_>,
) {
    for (param, declared) in params.items.iter().zip(param_types) {
        check_param_default(param, declared.type_id, scoping, ctx);
        let outer = std::mem::replace(
            &mut ctx.check_pattern_defaults,
            param.type_annotation.is_some(),
        );
        bind_pattern(&param.pattern, declared.type_id, scoping, ctx);
        ctx.check_pattern_defaults = outer;
    }

    if let Some(rest) = &params.rest {
        if let Some(rest_param) = param_types.last().filter(|p| p.rest) {
            // oxc wraps a rest parameter's own binding one level deeper than an
            // ordinary parameter's, hence rest.rest.argument rather than
            // rest.argument, to make room for the rest parameter's own type
            // annotation alongside its binding pattern.
            bind_pattern(&rest.rest.argument, rest_param.type_id, scoping, ctx);
        }
    }
}

// `(a: number = "s")`: a parameter's own default is checked against what it was declared as
// (TS2322). Only a written annotation is a type the program asked for.
fn check_param_default(
    param: &oxc_ast::ast::FormalParameter<'_>,
    declared: TypeId,
    scoping: &Scoping,
    ctx: &mut CheckContext<'_, '_>,
) {
    let (Some(_), Some(default)) = (&param.type_annotation, &param.initializer) else {
        return;
    };
    if [ctx.arena.any(), ctx.arena.unknown(), ctx.arena.error()].contains(&declared) {
        return;
    }
    // The default replaces `undefined`, so an optional parameter's added one is not asked for.
    let target = match ctx.arena.get(declared) {
        Type::Union(members) => {
            let undefined = ctx.arena.undefined();
            let kept = members
                .iter()
                .copied()
                .filter(|&m| m != undefined)
                .collect();
            ctx.arena.alloc_union(kept)
        }
        _ => declared,
    };
    ctx.contextual = Some(target);
    let actual = infer_expression_type(default, scoping, ctx);
    // `x: string | undefined = undefined` asks for no more than the annotation allows.
    if ctx.is_assignable_instantiating(actual, declared) {
        return;
    }
    if !ctx.is_assignable_instantiating(actual, target) {
        let message = crate::diagnostic_messages::messages::declared_type_mismatch(
            &ctx.arena, actual, target,
        );
        ctx.error_once(message, param.pattern.span());
    }
}

// Recursively binds every identifier a pattern introduces to its corresponding
// type, shared by function parameters (bind_params above) and variable
// declarators (variables.rs), since `function f({x}: T)` and `const {x} = y`
// destructure the same way once a source type is known.
pub fn bind_pattern(
    pattern: &BindingPattern,
    type_id: TypeId,
    scoping: &Scoping,
    ctx: &mut CheckContext<'_, '_>,
) {
    bind_pattern_in(pattern, type_id, false, scoping, ctx);
}

// `from_array_element` is true when `type_id` is the element type of an array this checker
// built from a literal (see bind_array_pattern): its union may then be an artifact of there
// being no tuple type, not something the program wrote.
fn bind_pattern_in(
    pattern: &BindingPattern,
    type_id: TypeId,
    from_array_element: bool,
    scoping: &Scoping,
    ctx: &mut CheckContext<'_, '_>,
) {
    match pattern {
        BindingPattern::BindingIdentifier(id) => {
            if let Some(symbol_id) = id.symbol_id.get() {
                ctx.symbols.declare(symbol_id, type_id);
            }
        }
        BindingPattern::ObjectPattern(object) => bind_object_pattern(object, type_id, scoping, ctx),
        BindingPattern::ArrayPattern(array) => {
            bind_array_pattern(array, type_id, from_array_element, scoping, ctx)
        }
        // `{x = 1} = y` or `function f(x = 1)`: the default only ever substitutes
        // for undefined at runtime, so the effective bound type is the source
        // type with undefined (and, as an over-approximation, null too) removed,
        // unioned with the default expression's own widened type.
        BindingPattern::AssignmentPattern(assignment) => {
            // The default is checked against the type of the name it supplies (TS2322:
            // `function f(a: number = "s")`, `{ d = "z" }: { d: number }`). A target that
            // is `undefined` alone (a property the source lacks, where the default is what
            // makes the name exist), `any`, `unknown`, an error type, or an element type
            // this checker built from an array literal is not a type the program wrote, so
            // it is left unchecked. `undefined` itself is dropped from the target, since
            // the default is what replaces it.
            let target = if from_array_element
                || !ctx.check_pattern_defaults
                || [
                    ctx.arena.any(),
                    ctx.arena.unknown(),
                    ctx.arena.error(),
                    ctx.arena.undefined(),
                    ctx.arena.never(),
                ]
                .contains(&type_id)
            {
                None
            } else {
                let members = match ctx.arena.get(type_id) {
                    Type::Union(members) => Some(members.iter().copied().collect::<Vec<_>>()),
                    _ => None,
                };
                let target = match members {
                    Some(members) => {
                        let undefined = ctx.arena.undefined();
                        let kept = members.into_iter().filter(|&m| m != undefined).collect();
                        ctx.arena.alloc_union(kept)
                    }
                    None => type_id,
                };
                (target != ctx.arena.never()).then_some(target)
            };
            ctx.contextual = target;
            let default_type = infer_expression_type(&assignment.right, scoping, ctx);
            if let Some(target) = target
                && default_type != ctx.arena.undefined()
                && !ctx.is_assignable_instantiating(default_type, target)
            {
                let message = crate::diagnostic_messages::messages::declared_type_mismatch(
                    &ctx.arena,
                    default_type,
                    target,
                );
                ctx.error(message, assignment.left.span());
            }
            let default_type = crate::types::widen(&ctx.arena, default_type);

            let non_nullish = narrow_to_non_nullish(&mut ctx.arena, type_id);
            let effective = ctx.arena.alloc_union(vec![non_nullish, default_type]);
            bind_pattern_in(
                &assignment.left,
                effective,
                from_array_element,
                scoping,
                ctx,
            );
        }
    }
}

fn bind_object_pattern(
    object: &ObjectPattern,
    type_id: TypeId,
    scoping: &Scoping,
    ctx: &mut CheckContext<'_, '_>,
) {
    register_destructured_group(object, type_id, scoping, ctx);
    for property in &object.properties {
        let PropertyKey::StaticIdentifier(key) = &property.key else {
            // `let { [k]: v } = obj` with a `string` or `number` key reads an index of `obj`. Without a
            // matching index signature tsc reports TS2537 at the key, and `v` is then an error type.
            if report_missing_index_signature(property, type_id, scoping, ctx) {
                bind_pattern(&property.value, ctx.arena.error(), scoping, ctx);
                continue;
            }
            ctx.warning(
                crate::diagnostic_messages::messages::unimplemented_destructuring_key(),
                property.span(),
            );
            continue;
        };
        // A property with a default (`{ e = 1 } = {}`) may be absent from the source: the default
        // supplies it, so a lookup that fails reports nothing and reads as `undefined`.
        let has_default = matches!(property.value, BindingPattern::AssignmentPattern(_));
        let diagnostics_before = ctx.diagnostics.len();
        // A destructured name is not a dot access: `noPropertyAccessFromIndexSignature`
        // asks for brackets only where the program writes `.name`.
        let outer = std::mem::replace(&mut ctx.bracket_access, true);
        let mut property_type = infer_member_access_type(type_id, &key.name, property.span(), ctx);
        ctx.bracket_access = outer;
        if has_default && ctx.diagnostics.len() > diagnostics_before {
            ctx.diagnostics.truncate(diagnostics_before);
            property_type = ctx.arena.undefined();
        }
        bind_pattern(&property.value, property_type, scoping, ctx);
    }

    if let Some(rest) = &object.rest {
        // The rest of a plain object source is the source minus the properties already
        // destructured, and minus the members a spread drops (class methods and accessors,
        // private and protected members). A source this does not read as a plain object keeps
        // the older behaviour: bound to Error, with a warning, so the binding does not cascade.
        let taken: Vec<String> = object
            .properties
            .iter()
            .filter_map(|property| match &property.key {
                PropertyKey::StaticIdentifier(key) => Some(key.name.to_string()),
                _ => None,
            })
            .collect();
        if let Some(rest_type) = object_rest_type(type_id, &taken, ctx) {
            bind_pattern(&rest.argument, rest_type, scoping, ctx);
            return;
        }
        // Unlike array rest below, object rest has no precise type here: the real
        // type would be the source object minus whatever properties were already
        // destructured, which this checker does not compute. Bound to Error
        // rather than left undeclared, so using the rest binding afterward does
        // not cascade into an unrelated "cannot find name" error on top of this
        // warning.
        ctx.warning(
            crate::diagnostic_messages::messages::unimplemented_rest_destructuring(),
            rest.span(),
        );
        bind_pattern(&rest.argument, ctx.arena.error(), scoping, ctx);
    }
}

// `const { kind, payload } = action` and `function f({ kind, payload }: Action)` with a union
// source: the bindings depend on each other, so narrowing one (`kind === "A"`) narrows the others
// (see `propagate_destructured`). Only bindings that are never assigned again take part, as in tsc.
fn register_destructured_group(
    object: &ObjectPattern,
    type_id: TypeId,
    scoping: &Scoping,
    ctx: &mut CheckContext<'_, '_>,
) {
    // `<T extends Action>({ kind, payload }: T)`: the bindings are tied through the constraint.
    let type_id = match ctx.arena.get(type_id) {
        Type::GenericParameter(_, _, Some(bound)) => *bound,
        _ => type_id,
    };
    let is_union = matches!(ctx.arena.get(type_id), Type::Union(members) if members.len() > 1);
    if !is_union {
        return;
    }
    let mut members = Vec::new();
    for property in &object.properties {
        let PropertyKey::StaticIdentifier(key) = &property.key else {
            continue;
        };
        let BindingPattern::BindingIdentifier(id) = &property.value else {
            continue;
        };
        let Some(symbol_id) = id.symbol_id.get() else {
            continue;
        };
        // A `let` is not followed even when nothing assigns it; a `const` and a parameter are.
        let flags = scoping.symbol_flags(symbol_id);
        let reassignable = flags.is_block_scoped() && !flags.is_const_variable();
        // A `const` declaration is registered by variables.rs; this covers parameters.
        if !reassignable && !flags.is_const_variable() && !scoping.symbol_is_mutated(symbol_id) {
            members.push((symbol_id, key.name.to_string()));
        }
    }
    if members.len() < 2 {
        return;
    }
    let group = ctx.destructured_groups.len();
    for (symbol_id, name) in &members {
        ctx.destructured_index
            .insert(*symbol_id, (group, name.clone()));
    }
    ctx.destructured_groups
        .push(crate::bridge::context::DestructuredGroup {
            source: type_id,
            members,
            root: None,
        });
}

// Destructuring a tuple. A hole (`const [, b] = t`) still takes up a position. An element
// that is optional, or read from the rest element, may be missing, so it gets `undefined`
// as well. A position past a closed tuple's end is an error unless the binding has a
// default (`const [a, b = 1] = t`), which is what it is for.
fn bind_tuple_pattern(
    array: &ArrayPattern,
    tuple: TypeId,
    elements: &[TupleElement],
    scoping: &Scoping,
    ctx: &mut CheckContext<'_, '_>,
) {
    let rest = elements.last().filter(|e| e.rest).copied();
    let fixed = elements.len() - usize::from(rest.is_some());

    for (position, slot) in array.elements.iter().enumerate() {
        let Some(element_pattern) = slot else {
            continue;
        };
        let bound = if position < fixed {
            let element = elements[position];
            if element.optional {
                ctx.arena
                    .alloc_union(vec![element.type_id, ctx.arena.undefined()])
            } else {
                element.type_id
            }
        } else if let Some(rest) = rest {
            ctx.arena
                .alloc_union(vec![rest.type_id, ctx.arena.undefined()])
        } else {
            if !matches!(element_pattern, BindingPattern::AssignmentPattern(_)) {
                ctx.error(
                    crate::diagnostic_messages::messages::tuple_index_out_of_bounds(
                        &ctx.arena,
                        tuple,
                        elements.len(),
                        position,
                    ),
                    element_pattern.span(),
                );
            }
            ctx.arena.error()
        };
        bind_pattern_in(element_pattern, bound, false, scoping, ctx);
    }

    if let Some(rest_pattern) = &array.rest {
        let remaining: Vec<TupleElement> = elements
            .iter()
            .skip(array.elements.len())
            .copied()
            .collect();
        let rest_type = ctx.arena.alloc_tuple(remaining);
        bind_pattern(&rest_pattern.argument, rest_type, scoping, ctx);
    }
}

// Destructuring a union of tuples. Nothing is reported for a short member: tsc reads the missing
// position as `undefined`. A rest element reads as `any`, as the members' leftovers differ.
fn bind_tuple_union_pattern(
    array: &ArrayPattern,
    members: &[TypeId],
    scoping: &Scoping,
    ctx: &mut CheckContext<'_, '_>,
) {
    for (position, slot) in array.elements.iter().enumerate() {
        let Some(element_pattern) = slot else {
            continue;
        };
        let mut parts = Vec::with_capacity(members.len());
        for &member in members {
            let Type::Tuple(elements) = ctx.arena.get(member).clone() else {
                continue;
            };
            let rest = elements.last().filter(|e| e.rest).copied();
            let fixed = elements.len() - usize::from(rest.is_some());
            if position < fixed {
                let element = elements[position];
                parts.push(element.type_id);
                if element.optional {
                    parts.push(ctx.arena.undefined());
                }
            } else {
                if let Some(rest) = rest {
                    parts.push(rest.type_id);
                }
                parts.push(ctx.arena.undefined());
            }
        }
        let bound = ctx.arena.alloc_union(parts);
        bind_pattern_in(element_pattern, bound, false, scoping, ctx);
    }
    if let Some(rest_pattern) = &array.rest {
        let any = ctx.arena.any();
        bind_pattern(&rest_pattern.argument, any, scoping, ctx);
    }
}

// `const [kind, payload] = args` and `function f([kind, payload]: Args)` over a union of tuples:
// like an object group, the names stay tied by position (see `propagate_destructured`).
fn register_tuple_group(
    array: &ArrayPattern,
    source: TypeId,
    scoping: &Scoping,
    ctx: &mut CheckContext<'_, '_>,
) {
    let mut members = Vec::new();
    for (position, slot) in array.elements.iter().enumerate() {
        let Some(BindingPattern::BindingIdentifier(id)) = slot else {
            continue;
        };
        let Some(symbol_id) = id.symbol_id.get() else {
            continue;
        };
        if !scoping.symbol_is_mutated(symbol_id) {
            members.push((symbol_id, position.to_string()));
        }
    }
    if members.len() < 2 {
        return;
    }
    let group = ctx.destructured_groups.len();
    for (symbol, property) in &members {
        ctx.destructured_index
            .insert(*symbol, (group, property.clone()));
    }
    ctx.destructured_groups
        .push(crate::bridge::context::DestructuredGroup {
            source,
            members,
            root: None,
        });
}

fn bind_array_pattern(
    array: &ArrayPattern,
    type_id: TypeId,
    from_array_element: bool,
    scoping: &Scoping,
    ctx: &mut CheckContext<'_, '_>,
) {
    // A tuple is read by position: `const [a, b] = pair` gives `a` the first element and
    // `b` the second, and `...rest` the tuple of what is left.
    if let Type::Tuple(elements) = ctx.arena.get(type_id).clone() {
        bind_tuple_pattern(array, type_id, &elements, scoping, ctx);
        return;
    }

    // A union of tuples (`[1, 2] | [3, 4] | [5]`) is read by position in every member: a position
    // holds the union of what each member has there, and `undefined` where a member is too short.
    if let Type::Union(members) = ctx.arena.get(type_id).clone()
        && !members.is_empty()
        && members
            .iter()
            .all(|member| matches!(ctx.arena.get(*member), Type::Tuple(_)))
    {
        register_tuple_group(array, type_id, scoping, ctx);
        bind_tuple_union_pattern(array, &members, scoping, ctx);
        return;
    }

    // Whether `type_id` was an honest `T[]`, distinct from the Any/Error/
    // not-an-array fallbacks below, all of which also set `element_type` but
    // must not get the "| undefined" treatment applied further down: adding
    // undefined to an already-Error element type produces a second, cascading
    // diagnostic (e.g. "undefined | error does not match declared return type
    // number") on top of the real array_destructuring_requires_array error
    // already reported for the bad source, the same cascade
    // bind_object_pattern's rest-destructuring case avoids by binding
    // straight to Error instead of wrapping it further.
    let (element_type, is_real_array) = match ctx.arena.get(type_id) {
        Type::Array(element) => (*element, true),
        Type::Any | Type::Error => (type_id, false),
        // A tuple with a generic spread (`[string, ...T]`) is iterable; its elements past the
        // fixed ones are `T[number]`, which this checker does not model, so they read as `any`.
        Type::Variadic(_) => (ctx.arena.any(), false),
        // An object with a `[Symbol.iterator]` member is iterable; what it yields is not read
        // from the member's return type here, so its elements are `any`.
        Type::Object(object) if object.properties.iter().any(|p| &*p.name == "@@iterator") => {
            (ctx.arena.any(), false)
        }
        // Problem: `const [, a] = x || []` with `x: any` reported TS2488 on `never[] | any`.
        // tsc folds any union that has an `any` member into `any`, and destructuring it is
        // fine; this checker keeps the members apart.
        // Picked: read such a union as `any` here, rather than change how unions are built
        // for every other use.
        Type::Union(members)
            if members
                .iter()
                .any(|member| matches!(ctx.arena.get(*member), Type::Any)) =>
        {
            (ctx.arena.any(), false)
        }
        // A union of arrays and tuples is iterable (`options || []`), and so is a type
        // parameter whose constraint is one. Their elements are not worked out here.
        Type::Union(members)
            if members.iter().all(|&m| is_array_like(&ctx.arena, m)) =>
        {
            (ctx.arena.any(), false)
        }
        Type::GenericParameter(_, _, Some(bound)) if is_array_like(&ctx.arena, *bound) => {
            (ctx.arena.any(), false)
        }
        // Problem: `var [a, [b]] = [1, ["x"]]` reported TS2488 on the inner pattern. With no
        // tuple type, the literal is `(number | string[])[]`, so the inner pattern's source
        // is a union with `number` in it; tsc has `[number, string[]]` and sees the array.
        // Picked: for an element of such an array, take the array members of the union and
        // drop the rest as the literal's own widening. A union that has no array member is
        // still reported, and so is any source that is not an element of an array.
        Type::Union(members) if from_array_element => {
            let elements: Vec<TypeId> = members
                .iter()
                .filter_map(|member| match ctx.arena.get(*member) {
                    Type::Array(element) => Some(*element),
                    _ => None,
                })
                .collect();
            if elements.is_empty() {
                ctx.error(
                    crate::diagnostic_messages::messages::array_destructuring_requires_array(
                        &ctx.arena, type_id,
                    ),
                    array.span(),
                );
                (ctx.arena.error(), false)
            } else {
                (ctx.arena.alloc_union(elements), true)
            }
        }
        _ => {
            ctx.error(
                crate::diagnostic_messages::messages::array_destructuring_requires_array(
                    &ctx.arena, type_id,
                ),
                array.span(),
            );
            (ctx.arena.error(), false)
        }
    };

    for element_pattern in array.elements.iter().flatten() {
        // Same reasoning as computed array access (see
        // infer_computed_member_access_type): destructuring past the end of a
        // real array yields undefined at runtime, and this checker cannot
        // prove the array is long enough to cover every position destructured,
        // so each bound element includes undefined regardless of its position,
        // but only when there is a real array element type to union it
        // with in the first place. Any/Error stay as-is, so a bad source
        // (or an already-Any/Error one) doesn't cascade into a second,
        // unrelated diagnostic on every use of the destructured bindings.
        let bound_type = if is_real_array {
            ctx.arena
                .alloc_union(vec![element_type, ctx.arena.undefined()])
        } else {
            element_type
        };
        bind_pattern_in(element_pattern, bound_type, is_real_array, scoping, ctx);
    }

    // Array rest does have a precise type, unlike object rest above: whatever is
    // left over from destructuring an array is still an array of the same
    // element type, regardless of how many elements were taken from the front.
    if let Some(rest) = &array.rest {
        let rest_type = ctx.arena.alloc(Type::Array(element_type));
        bind_pattern(&rest.argument, rest_type, scoping, ctx);
    }
}

// The type of `...rest` in `{ a, ...rest } = source`, for a source that is a plain object
// (no index signature). Members a spread does not copy are left out: those named in the pattern,
// the methods and accessors a class declares, and its private and protected members.
fn object_rest_type(
    source: TypeId,
    taken: &[String],
    ctx: &mut CheckContext<'_, '_>,
) -> Option<TypeId> {
    let Type::Object(object) = ctx.arena.get(source).clone() else {
        return None;
    };
    if object.string_index.is_some() || object.number_index.is_some() {
        return None;
    }
    let kept: Vec<crate::types::PropertyEntry> = object
        .properties
        .iter()
        .filter(|property| {
            !taken
                .iter()
                .any(|name| name.as_str() == property.name.as_ref())
        })
        .filter(|property| {
            !(property.modifiers.class_member
                && (property.is_method || property.modifiers.accessor))
        })
        .filter(|property| property.modifiers.access == crate::types::Access::Public)
        .cloned()
        .collect();
    Some(
        ctx.arena
            .alloc(Type::Object(crate::types::ObjectType::new(kept))),
    )
}

// TS2537 for a computed destructuring key that is a plain `string` or `number` (not a literal) read
// from an object type with no index signature that covers it. A number key is covered by a string
// index too. Reports and returns true only for that case, so other computed keys keep the warning.
fn report_missing_index_signature(
    property: &oxc_ast::ast::BindingProperty,
    object_type: TypeId,
    scoping: &Scoping,
    ctx: &mut CheckContext<'_, '_>,
) -> bool {
    if !property.computed {
        return false;
    }
    let Some(key_expression) = property.key.as_expression() else {
        return false;
    };
    let Type::Object(object) = ctx.arena.get(object_type).clone() else {
        return false;
    };
    let index_type = infer_expression_type(key_expression, scoping, ctx);
    let (index_name, covered) = match ctx.arena.get(index_type) {
        Type::String => ("string", object.string_index.is_some()),
        Type::Number => (
            "number",
            object.number_index.is_some() || object.string_index.is_some(),
        ),
        _ => return false,
    };
    if covered {
        return false;
    }
    let object_name = crate::type_display::display_type(&ctx.arena, object_type);
    ctx.error(
        crate::diagnostic_messages::messages::no_matching_index_signature(&object_name, index_name),
        key_expression.span(),
    );
    true
}

fn is_array_like(arena: &crate::arena::TypeArena, id: TypeId) -> bool {
    match arena.get(id) {
        Type::Array(_) | Type::Tuple(_) | Type::Variadic(_) | Type::Never => true,
        Type::Union(members) => members.iter().all(|&m| is_array_like(arena, m)),
        _ => false,
    }
}
