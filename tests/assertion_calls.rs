use tsox::{CheckOptions, FileId, Severity, UnitContext, Worker};

// A call used as a statement narrows what an `asserts` callee is given, and a call to a function
// declared `: never` ends the path.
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

const DECLS: &str = "declare function assertString(v: unknown): asserts v is string;\ndeclare function assertDefined<T>(v: T): asserts v is NonNullable<T>;\ndeclare function assertTruthy(v: unknown): asserts v;\ndeclare function fail(msg: string): never;\n";

fn with_decls(code: &str) -> String {
    format!("{DECLS}{code}")
}

#[test]
fn an_asserts_call_narrows_from_the_statement_on() {
    let source = with_decls(
        "export function a(x: string | number) { assertString(x); const s: string = x; return s; }\n\
         export function b(x: string | undefined) { assertDefined(x); const s: string = x; return s; }\n\
         export function c(x: string | undefined) { assertTruthy(x); const s: string = x; return s; }\n",
    );
    assert_eq!(found(&source), vec![]);
}

#[test]
fn a_call_to_a_never_function_ends_the_path() {
    let source = with_decls(
        "export function d(x: string | undefined) { if (x === undefined) fail(\"no\"); const s: string = x; return s; }\n\
         export function e(x: string | undefined) { if (x === undefined) { fail(\"no\"); } return x.length; }\n",
    );
    assert_eq!(found(&source), vec![]);
}

#[test]
fn an_assertion_in_one_branch_does_not_reach_the_join() {
    let source = with_decls(
        "export function g(x: string | undefined, y: boolean) { if (y) { assertDefined(x); } const s: string = x; return s; }\n",
    );
    assert_eq!(found(&source), vec![(5, 2322)]);
}

#[test]
fn an_assertion_in_a_try_does_not_reach_the_catch() {
    let source = with_decls(
        "export function h(x: string | undefined) { try { assertDefined(x); } catch { const s: string = x; } }\n",
    );
    assert_eq!(found(&source), vec![(5, 2322)]);
}
