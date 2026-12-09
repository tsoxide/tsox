use tsox::{CheckOptions, FileId, Severity, UnitContext, Worker};

// `<T>x` and `x as T` are the same assertion. Both are checked for a conversion tsc rejects
// (TS2352), and both give the type they assert. Every expectation is from tsc 6.0.3.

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
            matches!(code, 2322 | 2352)
                .then(|| (source[..d.start as usize].matches('\n').count() + 1, code))
        })
        .collect();
    out.sort_unstable();
    out
}

#[test]
fn an_angle_bracket_assertion_to_an_unrelated_type_is_a_conversion_error() {
    let source = "const a = <number>\"s\";\nconst b = \"s\" as number;\n";
    assert_eq!(found(source), vec![(1, 2352), (2, 2352)]);
}

#[test]
fn an_angle_bracket_assertion_gives_the_asserted_type() {
    let source = "const c: string = <string>\"ok\";\nconst d: number = <string>\"ok\";\n";
    assert_eq!(found(source), vec![(2, 2322)]);
}
