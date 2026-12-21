#![cfg(feature = "module-resolution")]

use std::fs;
use std::path::PathBuf;
use std::process::Command;

// Problem: the resolver read `NODE_PATH`, so a package held only by a global folder resolved and
// no TS2307 was reported, while tsc reports it. The answer depended on the machine.
// Picked: the resolver never reads `NODE_PATH`; this test sets it to a folder that holds the
// package and expects the missing-module error anyway.
// Cost: a project that relied on `NODE_PATH` now sees the error tsc gives it.

#[test]
fn a_package_only_node_path_holds_is_still_a_missing_module() {
    let dir: PathBuf = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("node-path");
    let _ = fs::remove_dir_all(&dir);
    let global = dir.join("global").join("somepkg");
    fs::create_dir_all(&global).unwrap();
    fs::write(
        global.join("package.json"),
        r#"{"name":"somepkg","types":"index.d.ts"}"#,
    )
    .unwrap();
    fs::write(
        global.join("index.d.ts"),
        "export declare const value: number;\n",
    )
    .unwrap();
    let project = dir.join("project");
    fs::create_dir_all(&project).unwrap();
    fs::write(
        project.join("a.ts"),
        "import { value } from \"somepkg\";\nexport const x = value;\n",
    )
    .unwrap();
    fs::write(
        project.join("tsconfig.json"),
        r#"{"compilerOptions":{"strict":true,"target":"es2020","module":"esnext","moduleResolution":"bundler"},"files":["a.ts"]}"#,
    )
    .unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_tsox"))
        .arg("--project")
        .arg(project.join("tsconfig.json"))
        .arg("--no-lib-cache")
        .env("NODE_PATH", dir.join("global"))
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("Cannot find module 'somepkg'"),
        "NODE_PATH must not answer a package:\n{stdout}"
    );
}
