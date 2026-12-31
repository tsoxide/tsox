// "Did you mean" for a property that does not exist (TS2551): the closest name among the
// type's own members, found the way tsc finds it (`getSpellingSuggestion`): a weighted edit
// distance in which a deletion or insertion costs 1, a substitution 2 and a change of case
// 0.1, accepted when it is under 40% of the name's length.

use crate::arena::TypeArena;
use crate::arena::TypeId;
use crate::namespace::Resolution;
use crate::types::Type;

fn levenshtein_with_max(left: &[char], right: &[char], max: f64) -> Option<f64> {
    let big = max + 0.01;
    let mut previous: Vec<f64> = (0..=right.len()).map(|n| n as f64).collect();
    let mut current = vec![0.0; right.len() + 1];
    for i in 1..=left.len() {
        let c1 = left[i - 1];
        current[0] = i as f64;
        let mut column_min = i as f64;
        for j in 1..=right.len() {
            let c2 = right[j - 1];
            let substitution = if c1.to_lowercase().eq(c2.to_lowercase()) {
                previous[j - 1] + 0.1
            } else {
                previous[j - 1] + 2.0
            };
            let distance = if c1 == c2 {
                previous[j - 1]
            } else {
                (previous[j] + 1.0)
                    .min(current[j - 1] + 1.0)
                    .min(substitution)
            };
            current[j] = distance;
            column_min = column_min.min(distance);
        }
        if column_min > max {
            return None;
        }
        std::mem::swap(&mut previous, &mut current);
        let _ = big;
    }
    let result = previous[right.len()];
    (result <= max).then_some(result)
}

pub fn suggest<'a>(name: &str, candidates: impl IntoIterator<Item = &'a str>) -> Option<String> {
    let name_chars: Vec<char> = name.chars().collect();
    let maximum_length_difference = 2.max((name_chars.len() as f64 * 0.34) as usize);
    let mut best_distance = (name_chars.len() as f64 * 0.4).floor() + 1.0;
    let mut best: Option<String> = None;
    for candidate in candidates {
        let candidate_chars: Vec<char> = candidate.chars().collect();
        if candidate_chars.len().abs_diff(name_chars.len()) > maximum_length_difference
            || candidate == name
        {
            continue;
        }
        if candidate_chars.len() < 3 && candidate.to_lowercase() != name.to_lowercase() {
            continue;
        }
        if let Some(distance) =
            levenshtein_with_max(&name_chars, &candidate_chars, best_distance - 0.1)
        {
            best_distance = distance;
            best = Some(candidate.to_string());
        }
    }
    best
}

/// The member names of a library interface, as the program's library declares them. Empty when
/// the library does not declare the interface (a unit checked without one).
pub(in crate::bridge) fn interface_member_names(
    ctx: &mut super::super::context::CheckContext<'_, '_>,
    interface: &str,
) -> Vec<String> {
    let Resolution::Resolved(type_id) = ctx.namespace.resolve(interface, &mut ctx.arena) else {
        return Vec::new();
    };
    let body = ctx
        .arena
        .decl_parts(type_id)
        .map_or(type_id, |(_, body)| body);
    properties_of(&ctx.arena, body)
}

fn properties_of(arena: &TypeArena, type_id: TypeId) -> Vec<String> {
    match arena.get(type_id) {
        Type::Object(object) => object
            .properties
            .iter()
            .map(|p| p.name.to_string())
            .collect(),
        Type::Intersection(members) => members
            .iter()
            .flat_map(|&member| properties_of(arena, member))
            .collect(),
        _ => Vec::new(),
    }
}

/// The names a property of `type_id` could have been meant to be, or none when the type's
/// members are not all known here.
pub fn member_names(
    ctx: &mut super::super::context::CheckContext<'_, '_>,
    type_id: TypeId,
) -> Vec<String> {
    let interface = match ctx.arena.get(type_id) {
        Type::String | Type::StringLiteral(_) => "String",
        Type::Number | Type::NumberLiteral(_) => "Number",
        Type::Array(_) | Type::Tuple(_) => "Array",
        Type::Object(_) => "Object",
        _ => return Vec::new(),
    };
    let mut names = match ctx.arena.get(type_id) {
        Type::Object(_) => properties_of(&ctx.arena, type_id),
        _ => Vec::new(),
    };
    names.extend(interface_member_names(ctx, interface));
    names.extend(interface_member_names(ctx, "Object"));
    names
}

/// TS2304, or TS2552 when a name in reach is close to the one written: a binding of the right
/// meaning in this scope or an enclosing one, or, for a type, a library global type.
pub fn cannot_find_name(
    ident: &oxc_ast::ast::IdentifierReference,
    scoping: &oxc_semantic::Scoping,
    wants_type: bool,
    library_names: bool,
    value_globals: &[String],
    sites: &mut std::collections::HashSet<u32>,
) -> crate::diagnostic_messages::DiagnosticMessage {
    use crate::diagnostic_messages::messages;
    let name = ident.name.as_str();
    if !sites.contains(&ident.span.start) {
        if sites.len() >= 10 {
            return messages::unresolved_identifier(name);
        }
        sites.insert(ident.span.start);
    }
    // A name a newer library declares is not a misspelling: `Float16Array` is not
    // `Float64Array`.
    if tsox_base::standard_lib::is_later_es_global(name) {
        return messages::unresolved_identifier(name);
    }
    let mut candidates: Vec<&str> = Vec::new();
    if let Some(reference) = ident.reference_id.get() {
        let scope = scoping.get_reference(reference).scope_id();
        for scope in scoping.scope_ancestors(scope) {
            let start = candidates.len();
            for (binding, &symbol) in scoping.get_bindings(scope) {
                let flags = scoping.symbol_flags(symbol);
                let fits = if wants_type {
                    flags.can_be_referenced_by_type()
                } else {
                    flags.can_be_referenced_by_value()
                };
                if fits {
                    candidates.push(binding.as_str());
                }
            }
            candidates[start..].sort_unstable();
        }
    }
    if !wants_type {
        candidates.extend(value_globals.iter().map(String::as_str));
    }
    if wants_type && library_names {
        // The DOM's names are not what tsc suggests here: only the ES library's are.
        candidates.extend(
            crate::lib_global_types::lib_global_type_names()
                .iter()
                .copied()
                .filter(|name| !tsox_base::standard_lib::is_dom_only_global(name)),
        );
    }
    match suggest(name, candidates) {
        Some(found) => messages::unresolved_identifier_suggestion(name, &found),
        None => messages::unresolved_identifier(name),
    }
}

/// The global value names the checker resolves without a declaration in the file: the values
/// a configured project loaded, and, for a standalone check, the legacy ambient list. A name
/// the checker would accept is one a suggestion may point at.
pub fn value_global_names(ctx: &crate::bridge::context::CheckContext<'_, '_>) -> Vec<String> {
    let mut names: Vec<String> = ctx.global_values.keys().cloned().collect();
    if let Some(source) = ctx.imports {
        let project = ctx
            .project_value_names
            .get_or_init(|| source.global_value_names());
        names.extend(project.iter().cloned());
    }
    let legacy = ctx
        .imports
        .is_none_or(|source| !source.requires_registered_global_values());
    if legacy {
        names.extend(
            tsox_base::standard_lib::default_lib_value_names()
                .iter()
                .map(|n| n.to_string()),
        );
    }
    names
}
