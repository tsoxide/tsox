#![cfg(all(feature = "incremental", feature = "insight-effects"))]

//! `IncrementalProject::function_records`: the effect record of each named function, as the
//! project's last check computed it, with the records of the files the function imports.

use std::fs;
use std::path::{Path, PathBuf};

use tsox::{EffectCode, EffectVerdict, IncrementalProject};

fn project(name: &str, files: &[(&str, &str)]) -> PathBuf {
    let root = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("function-records-{name}"));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).unwrap();
    let root = fs::canonicalize(&root).unwrap();
    fs::write(
        root.join("tsconfig.json"),
        r#"{"compilerOptions":{"strict":true,"types":[]},"files":["a.ts","b.ts"]}"#,
    )
    .unwrap();
    for (file, text) in files {
        fs::write(root.join(file), text).unwrap();
    }
    root
}

#[test]
fn a_function_takes_the_record_of_the_imported_function_it_calls() {
    let root = project(
        "chain",
        &[
            (
                "a.ts",
                "import { writeFileSync } from \"node:fs\";\nexport function save(path: string): void {\n  writeFileSync(path, \"x\");\n}\n",
            ),
            (
                "b.ts",
                "import { save } from \"./a\";\nexport function run(): void {\n  save(\"/tmp/x\");\n}\n",
            ),
        ],
    );
    // SAFETY: this test binary sets the variable once, before any check starts.
    unsafe { std::env::set_var("TSOX_EFFECTS", "1") };
    let mut project = IncrementalProject::open(&root.join("tsconfig.json")).unwrap();
    project.check().unwrap();
    let records = project
        .function_records(&root.join("b.ts"))
        .expect("b.ts has records once it is checked");
    let (_, run) = records
        .iter()
        .find(|(name, _)| name == "run")
        .expect("run has a record");
    assert_eq!(run.verdict, EffectVerdict::Effectful);
    assert!(run.effects.contains(&EffectCode::FileWrite), "{run:?}");
    assert_eq!(run.unknown_calls, 0, "{run:?}");
}
