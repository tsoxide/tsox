//! `tsox inspect impact <old> <new> --project <tsconfig>` names the files that import the edited
//! file through the project the incremental layer checks, and only those.

#![cfg(feature = "experimental")]

use std::fs;
use std::path::PathBuf;
use std::process::Command;

#[test]
fn impact_names_the_importers_of_the_edited_file_through_the_project() {
    let root = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("inspect-impact-project");
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).unwrap();
    fs::write(root.join("old.ts"), "export function save(): void {}\n").unwrap();
    fs::write(
        root.join("a.ts"),
        "export function save(x: number): void {}\n",
    )
    .unwrap();
    fs::write(
        root.join("b.ts"),
        "import { save } from \"./a\";\nexport const run = save;\n",
    )
    .unwrap();
    fs::write(root.join("c.ts"), "export const unrelated = 1;\n").unwrap();
    fs::write(
        root.join("tsconfig.json"),
        r#"{"compilerOptions":{"strict":true,"types":[]},"files":["a.ts","b.ts","c.ts"]}"#,
    )
    .unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_tsox"))
        .current_dir(&root)
        .args([
            "inspect",
            "impact",
            "old.ts",
            "a.ts",
            "--project",
            "tsconfig.json",
        ])
        .output()
        .expect("runs tsox");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        stdout.contains("b.ts"),
        "importer b.ts is missing: {stdout}"
    );
    assert!(
        !stdout.contains("c.ts"),
        "unrelated c.ts is listed: {stdout}"
    );
}
