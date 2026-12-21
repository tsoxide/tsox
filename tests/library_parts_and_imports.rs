#![cfg(feature = "module-resolution")]

mod common;

use tsox::Severity;

// Problems this file keeps fixed, each a false error tsc does not report:
// - a library interface part with a `this` return (`Map.set`, `Set.add`) was dropped whole, so
//   `map.set(..)` and `set.add(..)` were reported as missing;
// - `import(spec)` made a `Promise` the file never names, which was not bound, so `.then` was
//   reported as missing;
// - `x instanceof Promise` with a parameter named `Promise` narrowed by the global's type;
// - `new Set<number>()` was `any`, so assigning it narrowed nothing and `s.add(42)` hit the
//   union's `never` parameter.

fn errors(test: &str, source: &str) -> Vec<Option<u32>> {
    common::project_diagnostics(test, source)
        .into_iter()
        .filter(|(severity, _)| *severity == Severity::Error)
        .map(|(_, code)| code)
        .collect()
}

#[test]
fn map_and_set_members_with_a_this_return_are_found() {
    let found = errors(
        "parts-map-set",
        "const map = new Map<string, number>();\n\
         map.set(\"a\", 1).set(\"b\", 2);\n\
         const n: number = map.get(\"a\")!;\n\
         const s = new Set<number>();\n\
         s.add(1).add(2);\n\
         export { n };\n",
    );
    assert!(found.is_empty(), "{found:?}");
}

#[test]
fn the_promise_of_a_dynamic_import_has_then() {
    let found = errors(
        "parts-import-then",
        "declare const spec: string;\n\
         export const p = import(spec).then((x) => x);\n",
    );
    assert!(found.is_empty(), "{found:?}");
}

#[test]
fn instanceof_a_parameter_named_like_a_library_class_narrows_nothing() {
    let found = errors(
        "parts-instanceof-shadow",
        "export function bar(target: any, Promise: any) {\n\
             if (target instanceof Promise) { target.__then(); }\n\
         }\n",
    );
    assert!(found.is_empty(), "{found:?}");
}

#[test]
fn assigning_a_new_set_narrows_a_union_of_sets() {
    let found = errors(
        "parts-set-union",
        "export function f(s: Set<string> | Set<number>) {\n\
             s = new Set<number>();\n\
             s.add(42);\n\
         }\n",
    );
    assert!(found.is_empty(), "{found:?}");
}

#[test]
fn a_method_returning_this_gives_the_receiver_type() {
    // `sort` returns the array it sorted, so assigning it to another element type is an error.
    let found = errors(
        "parts-this-receiver",
        "interface A { a: number }\ninterface B { b: number }\n\
         declare const xs: A[];\ndeclare let ys: B[];\n\
         ys = xs.sort();\nexport { ys };\n",
    );
    assert_eq!(found, vec![Some(2322)]);
}

#[test]
fn an_array_literal_is_typed_by_an_array_like_context() {
    // `concat(...items: ConcatArray<[number, number]>[])` types `[3, 4]` as a pair.
    let found = errors(
        "parts-concat-tuples",
        "let ijs: [number, number][] = [[1, 2]];\nijs = ijs.concat([[3, 4], [5, 6]]);\nexport { ijs };\n",
    );
    assert!(found.is_empty(), "{found:?}");
}

#[test]
fn a_library_interface_the_program_extends_keeps_its_name_in_messages() {
    let found = common::project_diagnostics(
        "parts-merged-name",
        "interface String { doStuff(): string }\ndeclare var a: String;\ndeclare var x: number;\nx = a;\nexport { x };\n",
    );
    let message = format!("{found:?}");
    assert!(!message.contains("@@iterator"), "{message}");
}
