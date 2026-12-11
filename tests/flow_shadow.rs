// The backward flow resolver (F2), run beside the forward narrowing overlay.
//
// Problem: the overlay threads narrowing forward through the statements and has no second opinion;
// the flow graph can answer "what is the type of this read" by walking back from the read.
// Picked: the resolver runs in shadow mode (off by default, `TSOX_FLOW_SHADOW`), reuses the
// overlay's own narrowing rules for one test or one assignment, and compares its answer with the
// overlay's at every read, reporting each difference as a warning.
// Now: these tests pin that it is off by default, that it agrees with the overlay on the
// constructs both understand, and that a difference it is known to find is still found, so fixing
// the cause means updating that test on purpose.

use tsox::{CheckOptions, DiagnosticCode, FileId, UnitContext, Worker};
use tsox_checker::bridge::flow_shadow::{
    enable_for_current_thread, report_every_read_for_current_thread,
};

fn run(source: &str, shadow: bool) -> (usize, usize) {
    enable_for_current_thread(shadow);
    report_every_read_for_current_thread(shadow);
    let options = CheckOptions {
        strict: true,
        strict_null_checks: true,
        ..CheckOptions::default()
    };
    let mut worker = Worker::new();
    let ctx = UnitContext::new(FileId::ROOT, "t.ts", source).with_options(options);
    let outcome = worker.check_unit(&ctx).expect("the unit checks");
    let count = |code| {
        outcome
            .diagnostics
            .iter()
            .filter(|d| d.code == code)
            .count()
    };
    (
        count(DiagnosticCode::FlowShadowRead),
        count(DiagnosticCode::FlowShadowDisagreement),
    )
}

#[test]
fn it_is_off_unless_asked_for() {
    let (agreed, disagreed) = run(
        "function f(u: string | number) { if (typeof u === \"string\") { u; } }",
        false,
    );
    assert_eq!((agreed, disagreed), (0, 0));
}

#[test]
fn it_agrees_with_the_overlay_on_tests_assignments_loops_and_switches() {
    let source = r#"
function tests(u: string | number | null) {
  if (typeof u === "string") { u; } else { u; }
  if (u === null) { u; } else { u; }
  if (!u) { u; } else { u; }
  u;
}
function assigned(u: string | number) {
  u = "a";
  u;
  if (typeof u === "number") { u; }
}
function loops(u: string | number) {
  while (typeof u === "string") { u = 1; }
  u;
  for (let i = 0; i < 3; i++) {
    if (typeof u === "string") { u = 1; }
    u;
  }
  u;
}
function switches(k: "a" | "b" | "c") {
  switch (k) {
    case "a": k; break;
    case "b":
    case "c": k; break;
  }
  k;
}
export {};
"#;
    let (agreed, disagreed) = run(source, true);
    assert_eq!(disagreed, 0, "the two differ on code they both understand");
    assert!(agreed > 20, "the walk answered only {agreed} reads");
}

// The flow graph enters a `catch` from the start of its `try` and from after every assignment in
// it, as tsc does, so the walk and the overlay agree on a read in the `catch`.
#[test]
fn the_walk_and_the_overlay_agree_on_a_catch_entry() {
    let (agreed, disagreed) = run(
        "function f(u: string | number | undefined) { try { u = 1; } catch { u; } }",
        true,
    );
    assert_eq!(disagreed, 0);
    assert!(agreed > 0);
}

// A clause entered by falling through from the one above it holds what that clause carried in
// as well as its own labels: in `case "number"` after `case "string"` the variable is
// `string | number`, as the walk, and tsc, say.
#[test]
fn the_walk_and_the_overlay_agree_on_a_fallthrough() {
    let (agreed, disagreed) = run(
        "function f(u: string | number) { switch (typeof u) { case \"string\": u; case \"number\": u; } }",
        true,
    );
    assert_eq!(disagreed, 0);
    assert!(agreed > 0);
}

// `a ?? b` reaches `b` only when `a` is nullish, and the whole is `a` when it is not; `a ??= b`
// leaves `a` as it was when it is not nullish. The walk answers both itself.
#[test]
fn the_walk_and_the_overlay_agree_on_nullish_coalescing() {
    let (agreed, disagreed) = run(
        "function f(a: string | undefined | null, b: number | undefined) { const r = a ?? (b ?? 1); return [r, a]; }",
        true,
    );
    assert_eq!(disagreed, 0);
    assert!(agreed > 0);
}
