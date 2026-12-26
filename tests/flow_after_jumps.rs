use tsox::{FileId, Severity, UnitContext, Worker};

// Narrowing through `try` and a `switch` that falls through, both followed exactly by the
// flow walk: every `never` probe below is an error, and nothing is reported as approximated.

fn severities(source: &str) -> (usize, usize) {
    let ctx = UnitContext::new(FileId::ROOT, "a.ts", source);
    let diagnostics = Worker::new().check_unit(&ctx).unwrap().diagnostics;
    let count = |severity| {
        diagnostics
            .iter()
            .filter(|d| d.severity == severity)
            .count()
    };
    (count(Severity::Error), count(Severity::Warning))
}

#[test]
fn a_catch_and_a_finally_see_what_the_try_may_have_assigned() {
    let source = "declare var x: string | number | boolean;
if (typeof x === \"string\") {
  try { x = 1; } catch (e) { const a: string | number = x; }
  finally { const b: string | number = x; }
}";
    assert_eq!(severities(source), (0, 0));
}

#[test]
fn a_case_entered_from_the_one_above_holds_both_labels() {
    let source = "export function f(y: \"a\" | \"b\" | \"c\") {
  switch (y) {
    case \"a\":
    case \"c\": const a: \"a\" | \"c\" = y;
    case \"b\": const b: \"a\" | \"b\" | \"c\" = y; break;
  }
}";
    assert_eq!(severities(source), (0, 0));
}
