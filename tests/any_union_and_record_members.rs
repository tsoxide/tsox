#![cfg(feature = "module-resolution")]

mod common;

use tsox::Severity;

// Two diagnostics that fired where tsc is silent, found in parts 05 and 06 of the
// TypeScript corpus:
//   TS2488  `const [, a] = x || []` with `x: any`: the union is `never[] | any`, which is `any`
//   TS2349  `rec.hasOwnProperty(k)` on a Record: the method, not the Record's value type

// The codes of the errors in `source`, checked in a project with the standard library.
fn tsc_codes(source: &str) -> Vec<u32> {
    // One directory per source: the tests run in parallel, so they cannot share one.
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    std::hash::Hash::hash(source, &mut hasher);
    let test = format!("records-{:x}", std::hash::Hasher::finish(&hasher));
    common::project_diagnostics(&test, source)
        .into_iter()
        .filter(|(severity, _)| *severity == Severity::Error)
        .filter_map(|(_, code)| code)
        .collect()
}

// ---- TS2488 ----

#[test]
fn destructuring_an_any_or_empty_array_is_not_reported() {
    let found = tsc_codes("declare const x: any;\nconst [, a] = x || [];\n");
    assert!(!found.contains(&2488), "{found:?}");
}

#[test]
fn destructuring_with_a_default_over_an_any_or_empty_array_is_not_reported() {
    let found = tsc_codes("declare const x: any;\nconst [, a = \"\"] = x || [];\n");
    assert!(!found.contains(&2488), "{found:?}");
}

#[test]
fn a_union_without_any_is_still_reported() {
    let found = tsc_codes("declare const y: number | undefined;\nconst [p] = y || [];\n");
    assert!(found.contains(&2488), "{found:?}");
}

#[test]
fn a_plain_non_array_is_still_reported() {
    let found = tsc_codes("declare const n: number;\nconst [a] = n;\n");
    assert_eq!(found, vec![2488]);
}

// ---- TS2349 ----

#[test]
fn has_own_property_on_a_record_is_the_method() {
    let found = tsc_codes(
        "declare const o: Record<string, string>;\n\
         if (o.hasOwnProperty(\"k\")) { }\n",
    );
    assert!(found.is_empty(), "{found:?}");
}

#[test]
fn has_own_property_on_a_record_returns_boolean_not_the_value_type() {
    let found = tsc_codes(
        "declare const o: Record<string, string>;\n\
         const n: number = o.hasOwnProperty(\"k\");\n",
    );
    assert_eq!(found, vec![2322]);
}

#[test]
fn other_keys_of_a_record_are_still_the_value_type() {
    let found = tsc_codes(
        "declare const o: Record<string, string>;\n\
         const n: number = o.other;\n",
    );
    // TS4111 (a dot access of an index signature) needs `noPropertyAccessFromIndexSignature`,
    // which this project does not set: tsc reports the assignment alone.
    assert_eq!(found, vec![2322]);
}

#[test]
fn to_string_on_a_record_is_the_method() {
    let found = tsc_codes(
        "declare const o: Record<string, number>;\n\
         const s: string = o.toString();\n",
    );
    assert!(found.is_empty(), "{found:?}");
}
