//! The cross-file plan against the project checker: after a signature edit in one file, every
//! diagnostic that appears or disappears in another file lies in an item `impacted` names.
#![cfg(all(feature = "module-resolution", feature = "inspect-analysis"))]

use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

use tsox::inspect as insight;
use tsox::{FileOutcome, LineIndex, ModuleGraph, ModuleResolver, ProjectConfig, check_project};

const A_OLD: &str = "export function f(x: number): number { return x; }\nexport function g(x: number): number { return x; }\n";
const A_NEW: &str = "export function f(x: string): number { return 1; }\nexport function g(x: number): number { return x + 1; }\n";
const B: &str = "import { f, g } from \"./a\";\nconst one = f(1);\nfunction two() { return one; }\nfunction three() { return g(1); }\nconst unrelated: number = 5;\n";

fn diagnostics(test: &str, a: &str, b: &str) -> BTreeSet<(String, usize)> {
    let root = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("insight-impact-{test}"));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).unwrap();
    fs::write(root.join("a.ts"), a).unwrap();
    fs::write(root.join("b.ts"), b).unwrap();
    fs::write(
        root.join("tsconfig.json"),
        r#"{"compilerOptions":{"strict":true},"files":["a.ts","b.ts"]}"#,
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
    let mut found = BTreeSet::new();
    for file in &report.files {
        let FileOutcome::Checked(list) = &file.outcome else {
            continue;
        };
        for d in list {
            let name = Path::new(&d.file_name)
                .file_name()
                .unwrap()
                .to_string_lossy()
                .to_string();
            let source = if name == "a.ts" { a } else { b };
            let line = LineIndex::new(source).line_col_utf8(d.start, source).0 as usize;
            found.insert((name, line));
        }
    }
    found
}

#[test]
fn a_diagnostic_that_changes_in_another_file_is_in_an_impacted_item() {
    let old = insight::items_of_source(A_OLD, "a.ts").unwrap();
    let new = insight::items_of_source(A_NEW, "a.ts").unwrap();
    let plan = insight::plan(&old, &new);
    let changed = insight::changed_exports(&old, &new, &plan);
    let b_items = insight::items_of_source(B, "b.ts").unwrap();
    let b_imports = insight::imports_of_source(B, "b.ts").unwrap();
    let impacted = insight::impacted(&b_items, &b_imports, &changed, |s| s == "./a");

    let before = diagnostics("before", A_OLD, B);
    let after = diagnostics("after", A_NEW, B);
    let index = LineIndex::new(B);
    let moved: Vec<usize> = before
        .symmetric_difference(&after)
        .filter(|(file, _)| file == "b.ts")
        .map(|(_, line)| *line)
        .collect();
    assert!(!moved.is_empty(), "the edit must change something in b.ts");
    for line in moved {
        let owner = b_items.iter().find(|item| {
            let first = index.line_col_utf8(item.span.0, B).0 as usize;
            let last = index.line_col_utf8(item.span.1.saturating_sub(1), B).0 as usize;
            first <= line && line <= last
        });
        let owner = owner.expect("a diagnostic outside every item");
        let name = owner.path[0].to_string();
        assert!(
            impacted.contains(&name),
            "line {line} is in {name}, plan: {impacted:?}"
        );
    }
}

// A body-only edit: `f` keeps its signature text, but its return type is inferred from the
// body, so the importer's `const y: number = f(1)` changes from clean to an error.
const A_BODY_OLD: &str = "export function f(x: number) { return x; }\n";
const A_BODY_NEW: &str = "export function f(x: number) { return \"s\" + x; }\n";
const B_INFERRED: &str = "import { f } from \"./a\";\nconst y: number = f(1);\n";

#[test]
fn a_body_edit_that_changes_an_inferred_return_reaches_the_importer() {
    let old = insight::items_of_source(A_BODY_OLD, "a.ts").unwrap();
    let new = insight::items_of_source(A_BODY_NEW, "a.ts").unwrap();
    let plan = insight::plan(&old, &new);
    let changed = insight::changed_exports(&old, &new, &plan);
    assert_eq!(
        changed,
        vec!["f".to_string()],
        "the edit must reach f's readers"
    );
    let b_items = insight::items_of_source(B_INFERRED, "b.ts").unwrap();
    let b_imports = insight::imports_of_source(B_INFERRED, "b.ts").unwrap();
    let impacted = insight::impacted(&b_items, &b_imports, &changed, |s| s == "./a");

    let before = diagnostics("body-before", A_BODY_OLD, B_INFERRED);
    let after = diagnostics("body-after", A_BODY_NEW, B_INFERRED);
    let index = LineIndex::new(B_INFERRED);
    let moved: Vec<usize> = before
        .symmetric_difference(&after)
        .filter(|(file, _)| file == "b.ts")
        .map(|(_, line)| *line)
        .collect();
    assert!(
        !moved.is_empty(),
        "the body edit must change a diagnostic in b.ts"
    );
    for line in moved {
        let owner = b_items
            .iter()
            .find(|item| {
                let first = index.line_col_utf8(item.span.0, B_INFERRED).0 as usize;
                let last = index
                    .line_col_utf8(item.span.1.saturating_sub(1), B_INFERRED)
                    .0 as usize;
                first <= line && line <= last
            })
            .expect("a diagnostic outside every item");
        let name = owner.path[0].to_string();
        assert!(
            impacted.contains(&name),
            "line {line} is in {name}, plan: {impacted:?}"
        );
    }
}
