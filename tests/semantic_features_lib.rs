#![cfg(feature = "module-resolution")]

//! Fixtures like `semantic_features.rs`, for features that need the standard library: the
//! typed arrays have no declaration in a file checked on its own, so each fixture runs as a
//! project with `lib: ["es2020"]`. A line that ends in `// error TS<code>` must report exactly
//! those tsc codes on that line; a fixture with no such comment must check clean.

use std::fs;
use std::path::{Path, PathBuf};

use tsox::{FileOutcome, ModuleGraph, ModuleResolver, ProjectConfig, Severity, check_project};

fn expected(source: &str) -> Vec<(usize, u32)> {
    let mut out = Vec::new();
    for (index, line) in source.lines().enumerate() {
        if let Some(rest) = line.split("// error TS").nth(1) {
            let code: u32 = rest.trim().parse().expect("error code after `// error TS`");
            out.push((index + 1, code));
        }
    }
    out.sort_unstable();
    out.dedup();
    out
}

fn actual(name: &str, source: &str) -> Vec<(usize, u32)> {
    let root = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("semantic-lib-{name}"));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).unwrap();
    fs::write(
        root.join("tsconfig.json"),
        r#"{"compilerOptions":{"strict":true,"target":"es2020","lib":["es2020"],"moduleResolution":"bundler","module":"esnext"},"files":["a.ts"]}"#,
    )
    .unwrap();
    fs::write(root.join("a.ts"), source).unwrap();
    let config = ProjectConfig::load(root.join("tsconfig.json")).unwrap();
    let resolver = ModuleResolver::with_tsconfig(config.config_file());
    let entries: Vec<_> = config
        .project_entries_with_standard_libraries(&resolver)
        .unwrap()
        .into_iter()
        .map(|path| fs::canonicalize(path).unwrap())
        .collect();
    let graph = ModuleGraph::build(&entries, &resolver)
        .unwrap()
        .with_root(&root)
        .with_config(&config);
    let report = check_project(&graph);
    let mut found = Vec::new();
    for file in &report.files {
        let is_fixture = graph
            .files()
            .path(file.file_id)
            .and_then(|path| path.file_name())
            .is_some_and(|file_name| file_name == "a.ts");
        if !is_fixture {
            continue;
        }
        if let FileOutcome::Checked(diagnostics) = &file.outcome {
            for d in diagnostics.iter().filter(|d| d.severity == Severity::Error) {
                let line = source[..d.start as usize].matches('\n').count() + 1;
                found.push((line, d.code.tsc_code().unwrap_or(0)));
            }
        }
    }
    found.sort_unstable();
    found.dedup();
    found
}

#[test]
fn library_semantic_feature_fixtures_report_what_tsc_reports() {
    let root =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/semantic-features-lib");
    let mut failures = Vec::new();
    for kind in ["pass", "fail"] {
        let mut files: Vec<_> = fs::read_dir(root.join(kind))
            .expect("fixture directory")
            .flatten()
            .map(|e| e.path())
            .collect();
        files.sort();
        for path in files {
            let source = fs::read_to_string(&path).expect("fixture source");
            let name = path.file_stem().unwrap().to_string_lossy().into_owned();
            let want = expected(&source);
            let got = actual(&format!("{kind}-{name}"), &source);
            if want != got {
                failures.push(format!("{kind}/{name}: expected {want:?}, got {got:?}"));
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}
