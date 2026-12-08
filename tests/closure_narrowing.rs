use tsox::{CheckOptions, FileId, Severity, UnitContext, Worker};

// A function expression, an arrow function and a method of an object literal keep what is known of
// a `const`, or of a variable not written again after them; a function declaration does not. A
// `++` or `+=` narrows to the number it computes.
// Every expectation is from tsc 6.0.3.

fn found(source: &str) -> Vec<(usize, u32)> {
    let options = CheckOptions {
        strict: true,
        no_implicit_any: true,
        ..CheckOptions::default()
    };
    let mut worker = Worker::new();
    let ctx = UnitContext::new(FileId::ROOT, "t.ts", source).with_options(options);
    let result = worker.check_unit(&ctx).expect("the unit checks");
    let mut out: Vec<(usize, u32)> = result
        .diagnostics
        .iter()
        .filter(|d| d.severity == Severity::Error)
        .filter_map(|d| {
            let code = d.code.tsc_code()?;
            matches!(code, 2322 | 2367 | 18047 | 18048)
                .then(|| (source[..d.start as usize].matches('\n').count() + 1, code))
        })
        .collect();
    out.sort_unstable();
    out
}

#[test]
fn a_closure_keeps_a_narrowing_when_the_variable_is_not_written_again() {
    let source = "export function a(x: string | undefined) {\n  if (x === undefined) return;\n  const g = () => { const s: string = x; return s; };\n  const o = { m() { const s: string = x; return s; } };\n  return [g, o];\n}\n";
    assert_eq!(found(source), vec![]);
}

#[test]
fn a_closure_loses_a_narrowing_when_the_variable_is_written_after_it() {
    let source = "export function b(x: string | undefined) {\n  if (x === undefined) return;\n  const g = () => { const s: string = x; return s; };\n  x = undefined;\n  return g;\n}\n";
    assert_eq!(found(source), vec![(3, 2322)]);
}

#[test]
fn a_function_declaration_does_not_keep_a_narrowing() {
    let source = "export function c(x: string | undefined) {\n  if (x === undefined) return;\n  function g() { const s: string = x; return s; }\n  return g;\n}\n";
    assert_eq!(found(source), vec![(3, 2322)]);
}

#[test]
fn an_update_narrows_to_the_number_it_computes() {
    let source =
        "export function d(n: number | string) { n = 1; n++; const s: string = n; return s; }\n";
    assert_eq!(found(source), vec![(1, 2322)]);
}
