//! Template literal types and string mapping types (`Uppercase<T>` and friends).
use super::*;

pub fn apply_string_case(case: crate::types::StringCase, text: &str) -> String {
    use crate::types::StringCase::*;
    match case {
        Upper => text.to_uppercase(),
        Lower => text.to_lowercase(),
        Capitalize | Uncapitalize => {
            let mut chars = text.chars();
            match chars.next() {
                Some(first) => {
                    let head: String = if case == Capitalize {
                        first.to_uppercase().collect()
                    } else {
                        first.to_lowercase().collect()
                    };
                    head + chars.as_str()
                }
                None => String::new(),
            }
        }
    }
}

/// `Uppercase<S>` and friends: applied to every literal of `operand`, kept symbolic for
/// anything else.
pub fn reduce_string_mapping(
    arena: &mut TypeArena,
    case: crate::types::StringCase,
    operand: TypeId,
) -> TypeId {
    match arena.get(operand).clone() {
        Type::StringLiteral(text) => {
            arena.alloc(Type::StringLiteral(apply_string_case(case, &text)))
        }
        Type::Union(members) => {
            let mapped: Vec<TypeId> = members
                .into_iter()
                .map(|member| reduce_string_mapping(arena, case, member))
                .collect();
            arena.alloc_union(mapped)
        }
        Type::Never | Type::Any => operand,
        _ => arena.alloc(Type::StringMapping(case, operand)),
    }
}

pub(super) fn literal_texts(arena: &TypeArena, id: TypeId, out: &mut Vec<String>) -> Option<()> {
    match arena.get(id) {
        Type::StringLiteral(text) => out.push(text.clone()),
        Type::NumberLiteral(value) => out.push(if value.fract() == 0.0 && value.abs() < 1e15 {
            format!("{}", *value as i64)
        } else {
            format!("{value}")
        }),
        Type::BooleanLiteral(value) => out.push(value.to_string()),
        Type::Null => out.push("null".into()),
        Type::Undefined => out.push("undefined".into()),
        Type::Union(members) => {
            for &member in members {
                literal_texts(arena, member, out)?;
            }
        }
        _ => return None,
    }
    Some(())
}

/// `` `a${X}b` ``: every placeholder a literal (or union of literals) gives the union of the
/// strings; any other placeholder keeps the type as a pattern.
pub fn reduce_template(arena: &mut TypeArena, texts: Vec<String>, types: Vec<TypeId>) -> TypeId {
    let mut options: Vec<Vec<String>> = Vec::with_capacity(types.len());
    let mut all_literal = true;
    for &part in &types {
        if matches!(arena.get(part), Type::Never) {
            return arena.never();
        }
        let mut list = Vec::new();
        if literal_texts(arena, part, &mut list).is_none() {
            all_literal = false;
            break;
        }
        options.push(list);
    }
    let total: usize = options.iter().map(Vec::len).product();
    if all_literal && total <= 10_000 {
        let mut results = vec![texts[0].clone()];
        for (index, list) in options.iter().enumerate() {
            let mut next = Vec::with_capacity(results.len() * list.len());
            for prefix in &results {
                for item in list {
                    next.push(format!("{prefix}{item}{}", texts[index + 1]));
                }
            }
            results = next;
        }
        let members: Vec<TypeId> = results
            .into_iter()
            .map(|text| arena.alloc(Type::StringLiteral(text)))
            .collect();
        return arena.alloc_union(members);
    }
    arena.alloc(Type::Template(crate::types::TemplateType { texts, types }))
}

/// The text each placeholder of `template` covers when `text` matches it, shortest
/// match first for every placeholder but the last.
pub fn match_template(
    arena: &TypeArena,
    template: &crate::types::TemplateType,
    text: &str,
) -> Option<Vec<String>> {
    let first = &template.texts[0];
    let mut rest = text.strip_prefix(first.as_str())?;
    let mut captures = Vec::with_capacity(template.types.len());
    for (index, &part) in template.types.iter().enumerate() {
        let next = &template.texts[index + 1];
        let last = index + 1 == template.types.len();
        let capture = if last {
            let body = rest.strip_suffix(next.as_str())?;
            rest = "";
            body
        } else if next.is_empty() {
            // Nothing separates this placeholder from the next: it takes one character.
            let width = rest.chars().next().map_or(0, char::len_utf8);
            let body = &rest[..width];
            rest = &rest[width..];
            body
        } else {
            let at = rest.find(next.as_str())?;
            let body = &rest[..at];
            rest = &rest[at + next.len()..];
            body
        };
        if !placeholder_accepts(arena, part, capture) {
            return None;
        }
        captures.push(capture.to_string());
    }
    rest.is_empty().then_some(captures)
}

pub(super) fn placeholder_accepts(arena: &TypeArena, part: TypeId, capture: &str) -> bool {
    match arena.get(part) {
        Type::Number => is_number_template_capture(capture),
        Type::BigInt => is_bigint_template_capture(capture),
        Type::Boolean => capture == "true" || capture == "false",
        Type::StringLiteral(text) => text == capture,
        Type::StringMapping(case, _) => apply_string_case(*case, capture) == capture,
        _ => true,
    }
}

// TypeScript's `${number}` accepts JavaScript numeric literal spellings, not every string
// Rust's floating parser happens to accept (`NaN`, `Infinity`, whitespace and separators are
// not number-literal spellings). Keep this scanner allocation-free on the common decimal path.
fn is_number_template_capture(text: &str) -> bool {
    if text.is_empty() || text.trim() != text {
        return false;
    }
    let unsigned = text
        .strip_prefix('+')
        .or_else(|| text.strip_prefix('-'))
        .unwrap_or(text);
    if unsigned.is_empty() {
        return false;
    }
    if unsigned.len() > 2 && unsigned.as_bytes()[0] == b'0' {
        let radix = match unsigned.as_bytes()[1] {
            b'x' | b'X' => Some(16),
            b'b' | b'B' => Some(2),
            b'o' | b'O' => Some(8),
            _ => None,
        };
        if let Some(radix) = radix {
            // A sign is not allowed on a non-decimal JavaScript numeric literal.
            if unsigned.len() != text.len() {
                return false;
            }
            return unsigned[2..].chars().all(|c| c.to_digit(radix).is_some())
                && unsigned.len() > 2;
        }
    }
    let bytes = text.as_bytes();
    let mut i = usize::from(matches!(bytes.first(), Some(b'+' | b'-')));
    let mut digits_before = 0usize;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        digits_before += 1;
        i += 1;
    }
    let mut digits_after = 0usize;
    if i < bytes.len() && bytes[i] == b'.' {
        i += 1;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            digits_after += 1;
            i += 1;
        }
    }
    if digits_before + digits_after == 0 {
        return false;
    }
    if i < bytes.len() && matches!(bytes[i], b'e' | b'E') {
        i += 1;
        if i < bytes.len() && matches!(bytes[i], b'+' | b'-') {
            i += 1;
        }
        let exponent_start = i;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            i += 1;
        }
        if i == exponent_start {
            return false;
        }
    }
    i == bytes.len() && text.parse::<f64>().is_ok()
}

// `${bigint}` is an integer-only placeholder. It accepts decimal and radix-prefixed integer
// spellings, but not decimal points, exponent notation, separators, whitespace or the source
// literal suffix `n` (template interpolation stringifies `1n` as `1`).
fn is_bigint_template_capture(text: &str) -> bool {
    if text.is_empty() || text.trim() != text {
        return false;
    }
    let unsigned = text.strip_prefix('-').unwrap_or(text);
    if unsigned.is_empty() || unsigned.starts_with('+') {
        return false;
    }
    if unsigned.len() > 2 && unsigned.as_bytes()[0] == b'0' {
        let radix = match unsigned.as_bytes()[1] {
            b'x' | b'X' => Some(16),
            b'b' | b'B' => Some(2),
            b'o' | b'O' => Some(8),
            _ => None,
        };
        if let Some(radix) = radix {
            return unsigned[2..].chars().all(|c| c.to_digit(radix).is_some())
                && unsigned.len() > 2;
        }
    }
    if unsigned == "0" {
        return true;
    }
    // BigInt's decimal spelling is canonical: a leading zero is not accepted except for
    // the single digit zero. This differs from `${number}`, where legacy decimal forms
    // such as `"01"` still match.
    unsigned
        .as_bytes()
        .first()
        .is_some_and(|first| matches!(first, b'1'..=b'9'))
        && unsigned.bytes().all(|byte| byte.is_ascii_digit())
}
