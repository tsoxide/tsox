use tsox::{CheckOptions, FileId, Severity, UnitContext, Worker};

// `a ?? b` reaches `b` only when `a` is nullish, and `a ??= b` leaves `a` alone when it is not.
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
fn a_name_assigned_with_a_nullish_assignment_is_not_nullish_after_it() {
    let source = "declare const x: string | undefined;\nlet g: string | undefined;\ng ??= x ?? \"x\";\ng.length;\n";
    assert_eq!(found(source), vec![]);
}

#[test]
fn a_nullish_assignment_keeps_a_value_that_is_not_nullish() {
    let source = "let x: 0 | 1 | 2 | 3 = 0 as any;\nx ??= 1;\nif (x === 0) { x; }\n";
    assert_eq!(found(source), vec![]);
}

#[test]
fn the_right_of_a_nullish_coalescing_sees_the_left_as_nullish() {
    let source = "export function a(x: string | undefined | null) {\n  return x ?? (x satisfies undefined | null);\n}\nexport function b(x: string | undefined) {\n  const s: string = x ?? \"k\";\n  return s;\n}\n";
    assert_eq!(found(source), vec![]);
}
