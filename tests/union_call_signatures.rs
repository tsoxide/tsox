use tsox::{DiagnosticCode, Severity, TypeChecker};

// A union whose members have the same overloads, ignoring return types, is called through those
// overloads, and the result is the union of the members' returns for the overload chosen (tsc's
// rule). Expectations are tsc 6.0.3's. Fixtures are checked through the same entry point as the
// other integration tests.

fn errors(source: &str) -> Vec<(usize, DiagnosticCode)> {
    let result = TypeChecker::new().check_source(source, "t.ts");
    result
        .map(|checked| checked.diagnostics)
        .unwrap_or_default()
        .into_iter()
        .filter(|diagnostic| diagnostic.severity == Severity::Error)
        .map(|diagnostic| {
            let line = source[..diagnostic.start as usize].matches('\n').count() + 1;
            (line, diagnostic.code)
        })
        .collect()
}

#[test]
fn a_union_with_identical_overloads_is_called_with_unioned_returns() {
    let source = "declare var u: { (a: number): number; (a: string): string } | { (a: number): boolean; (a: string): boolean };\nconst r: number | boolean = u(1);\nconst s: string | boolean = u(\"x\");\nu(true);\n";
    let found = errors(source);
    assert!(
        found.iter().all(|(line, _)| *line != 2 && *line != 3),
        "{found:?}"
    );
    assert!(found.iter().any(|(line, _)| *line == 4), "{found:?}");
}

// Members with one signature each are combined: the combined list takes the longest fixed
// parameter list, and needs the largest required count. A rest parameter survives only on a
// member with the longest fixed list, so `(a, ...b)` against `(a, b)` takes exactly two arguments,
// while `(a, ...b)` against `(a)` takes any number of extra ones.
#[test]
fn union_members_with_different_parameter_lists_take_the_combined_arity() {
    let source = "declare var two: { (a: string, ...b: number[]): string } | { (a: string, b: number): number };\ntwo(\"hello\", 10);\ntwo(\"hello\");\ntwo(\"hello\", 10, 11);\ndeclare var rest: { (a: string, ...b: number[]): string } | { (a: string): number };\nrest(\"hello\", 10, 11);\n";
    let found = errors(source);
    assert!(found.iter().all(|(line, _)| *line != 2), "{found:?}");
    assert!(found.iter().any(|(line, _)| *line == 3), "{found:?}");
    assert!(found.iter().any(|(line, _)| *line == 4), "{found:?}");
    assert!(found.iter().all(|(line, _)| *line != 6), "{found:?}");
}
