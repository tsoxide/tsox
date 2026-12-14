//! A `Map` in a project is typed from the library files on disk, so a call to one of its methods
//! is not reported as a missing property.

#![cfg(feature = "module-resolution")]

use std::fs;
use std::path::Path;

use tsox::{FileOutcome, ModuleGraph, ModuleResolver, ProjectConfig, check_project};

#[test]
fn a_map_method_resolves_from_the_library_in_a_project() {
    let root = Path::new(env!("CARGO_TARGET_TMPDIR")).join("map-resolution");
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).unwrap();
    fs::write(
        root.join("m.ts"),
        "export function read(m: Map<string, number>): number | undefined {\n  return m.get(\"a\");\n}\n",
    )
    .unwrap();
    fs::write(
        root.join("tsconfig.json"),
        r#"{"compilerOptions":{"strict":true,"types":[],"lib":["es2015"]},"files":["m.ts"]}"#,
    )
    .unwrap();
    let config = ProjectConfig::load(root.join("tsconfig.json")).unwrap();
    let entries = config.entry_files();
    let resolver = ModuleResolver::with_tsconfig(config.config_file());
    let graph = ModuleGraph::build(&entries, &resolver)
        .unwrap()
        .with_root(config.root().to_path_buf())
        .with_config(&config);
    let report = check_project(&graph);
    let mut messages = Vec::new();
    for file in &report.files {
        if let FileOutcome::Checked(list) = &file.outcome {
            messages.extend(list.iter().map(|d| d.message.clone()));
        }
    }
    assert!(
        !messages.iter().any(|m| m.contains("'get' does not exist")),
        "Map.get must resolve from the library: {messages:?}"
    );
}
