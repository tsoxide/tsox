use tsox::{CheckOptions, FileId, Severity, UnitContext, Worker};

// Block-scoped names read before their declaration (TS2448, TS2450) and a variable that reads
// itself in its own initializer (TS7022). Every expectation was taken from tsc 6.0.3.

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
            matches!(code, 2448 | 2450 | 7022)
                .then(|| (source[..d.start as usize].matches('\n').count() + 1, code))
        })
        .collect();
    out.sort_unstable();
    out
}

#[test]
fn a_let_or_const_read_before_it_is_declared_in_code_that_runs_at_once() {
    let source = "let a = b + 1;\nlet b = 2;\nconst c = d;\nconst d = 1;\n";
    assert_eq!(found(source), vec![(1, 2448), (3, 2448)]);
}

#[test]
fn a_read_inside_a_function_is_deferred() {
    let source = "function f() { return x; }\nconst g = () => y;\nconst x = 1;\nlet y = 2;\n";
    assert_eq!(found(source), vec![]);
}

#[test]
fn a_function_that_is_called_at_once_is_not_deferred() {
    let source = "(() => z)();\nconst z = 1;\n";
    assert_eq!(found(source), vec![(1, 2448)]);
}

#[test]
fn a_declaration_inside_a_function_is_judged_inside_that_function() {
    let source = "function f() {\n  q;\n  let q = 1;\n  return () => r;\n  let r = 2;\n}\n";
    assert_eq!(found(source), vec![(2, 2448)]);
}

#[test]
fn an_enum_read_before_its_declaration() {
    let source = "function f() {\n  E.A;\n  enum E { A }\n}\n";
    assert_eq!(found(source), vec![(2, 2450)]);
}

#[test]
fn a_const_enum_member_is_not_a_use() {
    let source = "const x = K.A;\nconst enum K { A = 1 }\n";
    assert_eq!(found(source), vec![]);
}

#[test]
fn a_type_position_reads_nothing() {
    let source = "let v: typeof w;\nconst w = 1;\n";
    assert_eq!(found(source), vec![]);
}

#[test]
fn a_variable_in_its_own_initializer_is_any() {
    let source = "var n = n + 1;\nlet s = s;\nconst t = t;\n";
    assert_eq!(
        found(source),
        vec![(1, 7022), (2, 2448), (2, 7022), (3, 2448), (3, 7022)]
    );
}

#[test]
fn a_function_in_the_initializer_gives_its_return_type_lazily() {
    let source =
        "let f = () => f;\nlet g = function () { return g; };\nlet o = { m() { return o; } };\n";
    assert_eq!(found(source), vec![]);
}

#[test]
fn an_annotation_breaks_the_cycle() {
    let source = "var n: number = n + 1;\n";
    assert_eq!(found(source), vec![]);
}
