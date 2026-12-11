use tsox::{DiagnosticCode, Severity, TypeChecker};

// Expectations are tsc's. Syntax cases may fail to produce a tree, which counts as no errors.

fn errors(source: &str) -> Vec<(usize, DiagnosticCode)> {
    TypeChecker::new()
        .check_source(source, "t.ts")
        .map(|checked| checked.diagnostics)
        .unwrap_or_default()
        .into_iter()
        .filter(|d| d.severity == Severity::Error)
        .map(|d| (source[..d.start as usize].matches('\n').count() + 1, d.code))
        .collect()
}

#[test]
fn a_literal_operand_of_decrement_is_a_type_error_not_a_lost_file() {
    let found = errors("var a = --{};\nvar b = 1;\n");
    assert!(
        found
            .iter()
            .any(|(l, c)| *l == 1 && *c == DiagnosticCode::IncrementOperandNotNumeric),
        "{found:?}"
    );
}

#[test]
fn a_static_member_named_prototype_conflicts_with_the_constructor() {
    let found = errors("class C {\n    static prototype = 1;\n}\n");
    assert!(
        found
            .iter()
            .any(|(l, c)| *l == 2 && *c == DiagnosticCode::StaticPropertyBuiltinConflict),
        "{found:?}"
    );
    assert!(errors("class D {\n    prototype = 1;\n}\n").is_empty());
}

#[test]
fn a_class_computed_name_must_be_string_number_symbol_or_any() {
    let found = errors("class C {\n    [true]() {}\n    ['a']() {}\n    [1]: number = 1;\n}\n");
    assert!(
        found
            .iter()
            .any(|(l, c)| *l == 2 && *c == DiagnosticCode::ComputedPropertyNameTypeInvalid),
        "{found:?}"
    );
    assert!(found.iter().all(|(l, _)| *l == 2), "{found:?}");
}

#[test]
fn the_left_of_a_logical_operator_can_be_always_truthy() {
    let found = errors(
        "var a = 5 || {};\nvar b = [[]] || [];\nvar c = 1 || 2;\nvar d = (class {}) && null;\nvar e = true && 1;\n",
    );
    let lines: Vec<usize> = found
        .iter()
        .filter(|(_, c)| *c == DiagnosticCode::AlwaysTruthyExpression)
        .map(|(l, _)| *l)
        .collect();
    assert_eq!(lines, vec![1, 2, 4], "{found:?}");
}
