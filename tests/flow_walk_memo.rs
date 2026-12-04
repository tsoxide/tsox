use std::sync::mpsc;
use std::time::Duration;

use tsox::{CheckOptions, FileId, UnitContext, Worker};

// The backward flow walk used to re-explore every read it could not answer once per path, so
// sequential `if`s and nested loops over narrowed variables took exponential time (a 311-line
// function ran for minutes). The fixture is such a function; the check must finish quickly.

#[test]
fn nested_narrowing_over_many_paths_finishes() {
    let source = include_str!("fixtures/flow-walk/nested_narrowing_blowup.ts").to_string();
    let (sender, receiver) = mpsc::channel();
    std::thread::spawn(move || {
        let options = CheckOptions {
            strict: true,
            strict_null_checks: true,
            ..CheckOptions::default()
        };
        let mut worker = Worker::new();
        let ctx = UnitContext::new(FileId::ROOT, "t.ts", &source).with_options(options);
        let _ = sender.send(worker.check_unit(&ctx).is_ok());
    });
    let finished = receiver
        .recv_timeout(Duration::from_secs(20))
        .expect("the flow walk did not finish: its memoization regressed");
    assert!(finished);
}
