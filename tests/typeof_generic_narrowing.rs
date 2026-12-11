use tsox::{DiagnosticCode, Severity, TypeChecker};

// A type parameter is narrowed by its constraint in a `typeof` test, as tsc does. An array literal
// for a union of tuples is typed as a tuple. Expectations are tsc's; the fixtures use no lib types.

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
fn a_constrained_parameter_keeps_the_branches_its_constraint_can_be() {
    let source = "type F = (n: number) => string;\ntype R = { y: number };\nfunction call<X extends F, Y extends R>(xy: X | Y): string | number {\n    if (typeof xy === 'function') { return xy(1); }\n    return xy.y;\n}\n";
    let found = errors(source);
    assert!(found.is_empty(), "{found:?}");
}

#[test]
fn a_union_of_tuples_types_an_array_literal_as_a_tuple() {
    let source = "function f(): [number, string] | [string, number] {\n    return [1, 'a'];\n}\nfunction g(): [number, string] | [string, number] {\n    return [true, 'a'];\n}\n";
    let found = errors(source);
    assert!(found.iter().all(|(line, _)| *line != 2), "{found:?}");
    assert!(found.iter().any(|(line, _)| *line == 5), "{found:?}");
}

// A `default` clause narrows by every sibling label, template labels included, and a clause
// entered by falling through from `default` holds the state that fell into it as well as its own.
#[test]
fn a_fallthrough_into_a_later_clause_keeps_what_the_default_left() {
    let source = "declare function assertObject(x: object): void;\ndeclare function assertBooleanOrObject(x: boolean | object): void;\nfunction f(x: string | number | boolean | object) {\n    switch (typeof x) {\n        case `number`:\n        case `string`:\n            break;\n        default:\n            assertObject(x);\n        case `number`:\n        case `boolean`:\n            assertBooleanOrObject(x);\n            break;\n    }\n}\n";
    let found = errors(source);
    assert!(found.is_empty(), "{found:?}");
}

// A switch over a constrained type parameter that its cases cover is exhaustive: no missing
// return, since the constraint's members are each covered by a case.
#[test]
fn a_switch_covering_a_constrained_parameter_is_exhaustive() {
    let source = "type F = (n: number) => string;\nfunction m<X extends F | number>(xy: X): string {\n    switch (typeof xy) {\n        case 'function': return 'f';\n        case 'number': return 'n';\n    }\n}\n";
    let found = errors(source);
    assert!(
        found
            .iter()
            .all(|(_, code)| *code != DiagnosticCode::LacksEndingReturn),
        "{found:?}"
    );
}

// Parameters that take the elements of a rest-tuple union are narrowed together: a check on the
// first narrows the second, as tsc does for dependent parameters.
#[test]
fn a_check_on_a_rest_tuple_parameter_narrows_its_sibling() {
    let source = "type Args = ['A', number] | ['B', string];\ndeclare function f50(cb: (...args: Args) => void): void;\nf50((kind, data) => {\n    if (kind === 'A') { data.toFixed(); }\n    if (kind === 'B') { data.toUpperCase(); }\n});\n";
    let found = errors(source);
    assert!(found.is_empty(), "{found:?}");
}

// A destructured name reads its root's property, so a truthiness check on `root.prop` holds for
// the name too, as tsc treats it.
#[test]
fn a_truthiness_check_on_a_property_holds_for_a_name_destructured_from_its_root() {
    let source = "type Action = { kind: 'A', payload: number | undefined } | { kind: 'B', payload: string | undefined };\nfunction f(action: Action) {\n    if (action.payload) {\n        const { kind, payload } = action;\n        payload.valueOf();\n    }\n}\n";
    let found = errors(source);
    assert!(found.is_empty(), "{found:?}");
}

// A destructuring default runs only when the value is undefined, so a default that throws does not
// make the code after the pattern unreachable.
#[test]
fn a_throwing_destructuring_default_does_not_make_the_code_after_it_unreachable() {
    let source = "const data = { param: 'value' };\nconst { param = (() => { throw new Error('x'); })() } = data;\nconsole.log(param);\n";
    let found = errors(source);
    assert!(found.is_empty(), "{found:?}");
}
