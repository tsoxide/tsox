use tsox::{CheckOptions, FileId, Severity, UnitContext, Worker};

// A variable read before the walk reaches its declaration is typed on demand, and a cycle through
// such variables is reported for every symbol on it. Every expectation is from tsc 6.0.3.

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
            matches!(code, 2322 | 7022 | 7023)
                .then(|| (source[..d.start as usize].matches('\n').count() + 1, code))
        })
        .collect();
    out.sort_unstable();
    out
}

#[test]
fn a_function_returning_a_later_const_has_its_type() {
    let source =
        "function f() { return later; }\nconst later = { a: 1 };\nexport const r: string = f();\n";
    assert_eq!(found(source), vec![(3, 2322)]);
}

#[test]
fn an_arrow_returning_a_later_const_has_its_type() {
    let source = "const g = () => c;\nconst c = \"x\";\nexport const r: number = g();\n";
    assert_eq!(found(source), vec![(3, 2322)]);
}

#[test]
fn two_arrows_that_call_each_other_are_both_reported() {
    let source = "const p = () => q();\nconst q = () => p();\nexport const r = p();\n";
    assert_eq!(found(source), vec![(1, 7023), (2, 7023)]);
}

#[test]
fn two_variables_initialized_from_each_other_are_both_reported() {
    let source = "const a = b;\nconst b = a;\n";
    assert_eq!(found(source), vec![(1, 7022), (2, 7022)]);
}

#[test]
fn a_forward_read_that_is_not_a_cycle_reports_nothing() {
    let source = "const a = () => b;\nconst b = 1;\nexport const r: number = a();\n";
    assert_eq!(found(source), vec![]);
}

#[test]
fn a_function_chain_that_reaches_a_later_variable_has_its_type() {
    let source = "function h() { return h2(); }\nfunction h2() { return k; }\nlet k = [1];\nexport const r: string = h();\n";
    assert_eq!(found(source), vec![(4, 2322)]);
}

#[test]
fn two_functions_that_call_each_other_are_both_reported_once() {
    let source =
        "function m() { return n(); }\nfunction n() { return m(); }\nexport const r = m();\n";
    assert_eq!(found(source), vec![(1, 7023), (2, 7023)]);
}
