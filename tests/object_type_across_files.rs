#![cfg(feature = "module-resolution")]

use std::fs;
use std::path::{Path, PathBuf};

use tsox::{Diagnostic, FileOutcome, ModuleGraph, ModuleResolver, Severity, check_project};

struct Checked {
    graph: ModuleGraph,
    report: tsox::ProjectReport,
}

fn run(test: &str, files: &[(&str, &str)]) -> Checked {
    let root = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("object-type-{test}"));
    let _ = fs::remove_dir_all(&root);
    let mut paths: Vec<PathBuf> = Vec::new();
    for (name, source) in files {
        let path = root.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, source).unwrap();
        paths.push(path);
    }
    let graph = ModuleGraph::build(&paths, &ModuleResolver::new())
        .expect("the project builds")
        .with_root(root);
    let report = check_project(&graph);
    Checked { graph, report }
}

impl Checked {
    fn errors(&self, file: &str) -> Vec<&Diagnostic> {
        for report in &self.report.files {
            let path = self.graph.files().path(report.file_id).unwrap();
            if path.file_name().unwrap().to_string_lossy() == file {
                return match &report.outcome {
                    FileOutcome::Checked(d) => {
                        d.iter().filter(|d| d.severity == Severity::Error).collect()
                    }
                    other => panic!("{file} was not checked: {other:?}"),
                };
            }
        }
        panic!("{file} is not in the report");
    }

    fn codes(&self, file: &str) -> Vec<Option<u32>> {
        self.errors(file)
            .iter()
            .map(|d| d.code.tsc_code())
            .collect()
    }
}

// `object` is a type of its own. It used to have no encoding for crossing a file boundary, so an
// exported predicate `v is object` (or any export that mentions `object`) lost its type, and the
// importer saw `object | undefined` stay as it was. Every expectation is from tsc 6.0.3.
const IS: &str = "export const isObject = (value: unknown): value is object => value !== null && typeof value === 'object';
export function isObj2(value: unknown): value is object { return typeof value === 'object'; }
export const o: object = {};
";

#[test]
fn an_imported_predicate_claiming_object_narrows() {
    let c = run(
        "narrow",
        &[
            ("is.ts", IS),
            (
                "a.ts",
                "import { isObject, isObj2, o } from './is.js';
export const g = (v: object | undefined) => { if (!isObject(v)) { throw new Error(); } return v.toString(); };
export const h = (v: object | undefined) => { if (isObj2(v)) { return v.toString(); } return 1; };
export const k = o.toString();
",
            ),
        ],
    );
    assert_eq!(c.codes("a.ts"), vec![]);
}

#[test]
fn a_member_every_value_has_is_read_off_object() {
    let c = run(
        "members",
        &[(
            "a.ts",
            "declare const o: object;\nexport const s = o.toString();\n",
        )],
    );
    assert_eq!(c.codes("a.ts"), vec![]);
}
