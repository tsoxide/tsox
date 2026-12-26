// Owns: narrowing that flows through destructured groups.

use super::*;

// `const { kind, a } = x` with `x: { kind: "a", a: A } | { kind: "b", a: B }`: `kind` and `a`
// stay tied to each other, so once `kind` is "a" the binding `a` is an `A`. Only a `const`
// pattern of plain names over a union of object types is recorded.
pub fn register_destructured_group(
    object: &oxc_ast::ast::ObjectPattern,
    source: TypeId,
    root: Option<oxc_semantic::SymbolId>,
    ctx: &mut CheckContext<'_, '_>,
) {
    let source = match ctx.arena.get(source) {
        Type::GenericParameter(_, _, Some(bound)) => *bound,
        _ => source,
    };
    if union_members(&ctx.arena, source).is_none() {
        return;
    }
    let mut members = Vec::new();
    for property in &object.properties {
        let oxc_ast::ast::PropertyKey::StaticIdentifier(key) = &property.key else {
            continue;
        };
        let oxc_ast::ast::BindingPattern::BindingIdentifier(id) = &property.value else {
            continue;
        };
        if let Some(symbol) = id.symbol_id.get() {
            members.push((symbol, key.name.to_string()));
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
            root,
        });
}

// What a sibling binding holds once the binding named `property` is narrowed to `narrowed`: the
// members of the source that can still hold that type say what `name` can be. `current` is what
// the sibling is already narrowed to (`if (payload) { if (kind === "A") ... }`); only the parts
// that fit it are kept. `None` when the source has no members to read or one lacks the name.
// Shared by the working state (`propagate_destructured`) and the flow walk, so both say the same.
pub(crate) fn sibling_view(
    arena: &mut TypeArena,
    source: TypeId,
    property: &str,
    narrowed: TypeId,
    name: &str,
    current: Option<TypeId>,
) -> Option<TypeId> {
    let members = union_members(arena, source)?;
    let property_of = |arena: &TypeArena, member: TypeId, name: &str| match arena.get(member) {
        Type::Object(object) => object
            .properties
            .iter()
            .find(|entry| &*entry.name == name)
            .map(|entry| entry.type_id),
        // A tuple member is read by position: the name is the index.
        Type::Tuple(elements) => name
            .parse::<usize>()
            .ok()
            .and_then(|index| elements.get(index))
            .filter(|element| !element.rest && !element.optional)
            .map(|element| element.type_id),
        _ => None,
    };
    let mut kept = Vec::new();
    for member in members {
        let Some(discriminant) = property_of(arena, member, property) else {
            kept.push(member);
            continue;
        };
        let parts = union_members(arena, discriminant).unwrap_or_else(|| vec![discriminant]);
        let overlaps = parts
            .iter()
            .any(|&part| crate::subtyping::is_subtype(arena, part, narrowed));
        if overlaps {
            kept.push(member);
        }
    }
    let mut parts = Vec::new();
    for &member in &kept {
        parts.push(property_of(arena, member, name)?);
    }
    if let Some(current) = current {
        let current_parts = union_members(arena, current).unwrap_or_else(|| vec![current]);
        let all: Vec<TypeId> = parts
            .iter()
            .flat_map(|&p| union_members(arena, p).unwrap_or_else(|| vec![p]))
            .collect();
        parts = all
            .into_iter()
            .filter(|&part| {
                current_parts
                    .iter()
                    .any(|&c| crate::subtyping::is_subtype(arena, part, c))
            })
            .collect();
    }
    Some(if parts.is_empty() {
        arena.never()
    } else {
        arena.alloc_union(parts)
    })
}

// For each narrowed binding that came out of a registered destructuring, narrows its
// siblings to what the members of the source that can still hold the new type say.
pub(super) fn propagate_destructured(
    ctx: &mut CheckContext<'_, '_>,
    state: NarrowState,
) -> NarrowState {
    if ctx.destructured_index.is_empty() {
        return state;
    }
    let mut out = state.clone();
    for &(symbol, narrowed) in &state.0 {
        let Some((group_index, property)) = ctx.destructured_index.get(&symbol).cloned() else {
            continue;
        };
        let source = ctx.destructured_groups[group_index].source;
        let siblings = ctx.destructured_groups[group_index].members.clone();
        for (other, name) in siblings {
            if other == symbol {
                continue;
            }
            let current = ctx.narrow.get(other);
            if let Some(view) =
                sibling_view(&mut ctx.arena, source, &property, narrowed, &name, current)
            {
                out.insert(other, view);
            }
        }
    }
    out
}
