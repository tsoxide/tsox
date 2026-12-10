use tsox::{CheckOptions, FileId, UnitContext, Worker};

// The backward flow walk used to re-explore every read it could not answer once per path, so
// sequential `if`s and nested loops over narrowed variables took exponential time (a 311-line
// function ran for minutes). The fixture is such a function. The test counts the walk's work
// instead of timing it: a wall clock fails on a loaded machine and passes a walk that answers
// nothing, and a step count does neither.

// Measured at 2,787 calls when this was written. The bound leaves seven times that for the fixture
// and the walk to change, and is a long way below what the exponential version needed.
const MAX_CALLS: u64 = 20_000;

#[test]
fn nested_narrowing_over_many_paths_stays_cheap() {
    let source = include_str!("fixtures/flow-walk/nested_narrowing_blowup.ts").to_string();
    let options = CheckOptions {
        strict: true,
        strict_null_checks: true,
        ..CheckOptions::default()
    };
    let mut worker = Worker::new();
    let ctx = UnitContext::new(FileId::ROOT, "t.ts", &source).with_options(options);
    assert!(worker.check_unit(&ctx).is_ok());
    let (calls, computed) = tsox::walk_steps_for_current_thread();
    eprintln!("flow walk: {calls} calls, {computed} nodes computed");
    assert!(calls > 0, "the walk did not run at all");
    assert!(
        calls <= MAX_CALLS,
        "the flow walk's memoization regressed: {calls} calls (limit {MAX_CALLS})"
    );
}
