//! The effects layer across files, through the real binary: a call into another file takes the
//! record of the declaration it calls, cold and from the cache, and the default build reports
//! nothing.

#![cfg(feature = "experimental")]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

fn write_project(root: &Path) {
    fs::create_dir_all(root).unwrap();
    fs::write(
        root.join("a.ts"),
        "import { writeFileSync } from \"node:fs\";\nexport function save(path: string): void {\n  writeFileSync(path, \"x\");\n}\n",
    )
    .unwrap();
    fs::write(
        root.join("b.ts"),
        "import { save } from \"./a\";\nexport function run(): void {\n  save(\"/tmp/x\");\n}\n",
    )
    .unwrap();
    fs::write(
        root.join("tsconfig.json"),
        r#"{"compilerOptions":{"strict":true,"types":[]},"files":["a.ts","b.ts"]}"#,
    )
    .unwrap();
}

fn run_tsox(root: &Path, cache: &Path, layer: bool) -> String {
    let mut command = Command::new(env!("CARGO_BIN_EXE_tsox"));
    command
        .arg("--project")
        .arg(root.join("tsconfig.json"))
        .arg("--lib-cache")
        .arg(cache);
    if layer {
        command.env("TSOX_EFFECTS", "1");
    } else {
        command.env_remove("TSOX_EFFECTS");
    }
    let output = command.output().expect("runs tsox");
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn scratch(name: &str) -> PathBuf {
    let root = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(name);
    let _ = fs::remove_dir_all(&root);
    root
}

fn run_is_effectful(output: &str) -> bool {
    output.lines().any(|line| {
        line.contains("TSR9301")
            && line.contains("'run' is effectful")
            && line.contains("FileWrite")
    })
}

#[test]
fn a_call_into_another_file_takes_the_callee_record_cold_and_from_the_cache() {
    let root = scratch("cross-file-cold-warm");
    write_project(&root);
    let cache = root.join("cache");
    let cold = run_tsox(&root, &cache, true);
    assert!(run_is_effectful(&cold), "cold run: {cold}");
    let warm = run_tsox(&root, &cache, true);
    assert!(run_is_effectful(&warm), "warm run: {warm}");
}

#[test]
fn a_name_that_is_both_a_type_and_a_function_takes_the_function_record() {
    let root = scratch("cross-file-type-and-value");
    fs::create_dir_all(&root).unwrap();
    fs::write(
        root.join("a.ts"),
        "import { writeFileSync } from \"node:fs\";\nexport interface Save {\n  path: string;\n}\nexport function Save(path: string): void {\n  writeFileSync(path, \"x\");\n}\n",
    )
    .unwrap();
    fs::write(
        root.join("b.ts"),
        "import { Save } from \"./a\";\nexport function run(): void {\n  Save(\"/tmp/x\");\n}\n",
    )
    .unwrap();
    fs::write(
        root.join("tsconfig.json"),
        r#"{"compilerOptions":{"strict":true,"types":[]},"files":["a.ts","b.ts"]}"#,
    )
    .unwrap();
    let output = run_tsox(&root, &root.join("cache"), true);
    assert!(run_is_effectful(&output), "{output}");
}

#[test]
fn the_default_build_reports_no_effects_for_the_same_project() {
    let root = scratch("cross-file-default");
    write_project(&root);
    let output = run_tsox(&root, &root.join("cache"), false);
    assert!(!output.contains("TSR9301"), "{output}");
}
