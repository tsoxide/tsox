#![cfg(all(feature = "module-resolution", feature = "incremental"))]

use std::fs;
use std::path::PathBuf;
use std::process::Command;

// The default run goes through the query layer, and its answer is the batch driver's: this
// compares the diagnostics of a default run, `--incremental`, `--no-incremental` and `--fast` on a
// project whose files import each other and report errors in two of them.

fn diagnostics(project: &PathBuf, extra: &[&str]) -> Vec<String> {
    let output = Command::new(env!("CARGO_BIN_EXE_tsox"))
        .arg("--project")
        .arg(project)
        .arg("--no-lib-cache")
        .args(extra)
        .output()
        .unwrap();
    let mut lines: Vec<String> = String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter(|line| line.contains(": error: "))
        .map(str::to_owned)
        .collect();
    lines.sort();
    lines
}

#[test]
fn the_default_engine_gives_the_batch_answer() {
    let dir: PathBuf = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("default-engine");
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join("a.ts"),
        "export const n: number = 'x';\nexport function f() { return 1; }\n",
    )
    .unwrap();
    fs::write(
        dir.join("b.ts"),
        "import { f } from './a';\nexport const s: string = f();\nconst m = new Map<string, number>();\nm.set(1, 2);\n",
    )
    .unwrap();
    fs::write(
        dir.join("tsconfig.json"),
        r#"{"compilerOptions":{"strict":true,"target":"es2020","module":"esnext","moduleResolution":"bundler"},"files":["a.ts","b.ts"]}"#,
    )
    .unwrap();
    let project = dir.join("tsconfig.json");
    let default = diagnostics(&project, &[]);
    assert!(default.len() >= 3, "{default:#?}");
    assert_eq!(default, diagnostics(&project, &["--incremental"]));
    assert_eq!(default, diagnostics(&project, &["--no-incremental"]));
    assert_eq!(default, diagnostics(&project, &["--fast"]));
    assert_eq!(default, diagnostics(&project, &["--cold"]));
    // The batch driver stays as the reference until the corpus agrees.
    assert_eq!(default, diagnostics(&project, &["--no-incremental"]));
}

#[test]
fn timings_are_printed_for_the_query_layer_and_leave_the_answer_alone() {
    let dir: PathBuf = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("timings");
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("a.ts"), "export const n: number = 'x';\n").unwrap();
    fs::write(dir.join("tsconfig.json"), r#"{"files":["a.ts"]}"#).unwrap();
    let project = dir.join("tsconfig.json");

    let output = Command::new(env!("CARGO_BIN_EXE_tsox"))
        .arg("--project")
        .arg(&project)
        .args(["--no-lib-cache", "--timings"])
        .output()
        .unwrap();
    let errors = String::from_utf8_lossy(&output.stderr);
    assert!(errors.contains("timing: check_scc"), "{errors}");
    assert_eq!(
        diagnostics(&project, &[]),
        diagnostics(&project, &["--timings"])
    );
}
