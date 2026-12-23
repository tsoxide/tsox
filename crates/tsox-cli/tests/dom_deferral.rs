//! The query layer leaves the DOM libraries out until a file can observe them.

#![cfg(all(feature = "module-resolution", feature = "incremental"))]

use std::fs;
use std::path::PathBuf;

use tsox::IncrementalProject;

#[test]
fn an_edit_that_starts_using_the_dom_loads_it_and_matches_a_fresh_check() {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("dom-deferral");
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let file = dir.join("a.ts");
    fs::write(&file, "export const n: number = 1;\n").unwrap();
    let config = dir.join("tsconfig.json");
    fs::write(
        &config,
        r#"{"compilerOptions":{"strict":true},"files":["a.ts"]}"#,
    )
    .unwrap();
    let file = fs::canonicalize(file).unwrap();

    let mut project = IncrementalProject::open(&config).unwrap();
    project.check().unwrap();
    let without = project.graph().module_graph().len();
    assert!(!project.entries_changed());

    fs::write(&file, "export const n: number = document.title;\n").unwrap();
    let edited = format!("{:?}", project.check().unwrap());
    assert!(project.graph().module_graph().len() > without);
    assert!(edited.contains("not assignable"), "{edited}");

    let mut fresh = IncrementalProject::open(&config).unwrap();
    assert_eq!(edited, format!("{:?}", fresh.check().unwrap()));
}
