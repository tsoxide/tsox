//! `--emit` writes what the query layer checked.
#![cfg(feature = "emit")]

use std::fs;
use std::path::Path;
use std::process::Command;

fn run(name: &str, options: &str, source: &str) -> (i32, std::path::PathBuf) {
    let root = std::env::temp_dir().join(format!("tsox-emit-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(root.join("src")).unwrap();
    let config = format!(r#"{{"compilerOptions":{{{options}}},"include":["src"]}}"#);
    fs::write(root.join("tsconfig.json"), config).unwrap();
    fs::write(root.join("src/a.ts"), source).unwrap();
    let status = Command::new(env!("CARGO_BIN_EXE_tsox"))
        .args(["--project"])
        .arg(root.join("tsconfig.json"))
        .args(["--emit", "--no-lib-cache"])
        .output()
        .unwrap()
        .status;
    (status.code().unwrap_or(-1), root)
}

fn read(root: &Path, file: &str) -> Option<String> {
    fs::read_to_string(root.join(file)).ok()
}

#[test]
fn types_are_stripped_into_out_dir_under_root_dir() {
    let (code, root) = run(
        "strip",
        r#""outDir":"out","rootDir":"src""#,
        "const enum E { A = 4 }\nexport const v: number = E.A;\n",
    );
    assert_eq!(code, 0);
    let js = read(&root, "out/a.js").expect("out/a.js");
    assert!(js.contains("v = 4"), "{js}");
    let _ = fs::remove_dir_all(root);
}

#[test]
fn no_emit_on_error_writes_nothing() {
    let (code, root) = run(
        "error",
        r#""outDir":"out","rootDir":"src","noEmitOnError":true"#,
        "export const v: number = \"x\";\n",
    );
    assert_eq!(code, 1);
    assert!(read(&root, "out/a.js").is_none());
    let _ = fs::remove_dir_all(root);
}

#[test]
fn common_js_exports_are_read_through_exports() {
    let (code, root) = run(
        "cjs",
        r#""module":"commonjs","outDir":"out","rootDir":"src""#,
        "export const v = 1;\nexport default function () { return v; }\n",
    );
    assert_eq!(code, 0);
    let js = read(&root, "out/a.js").expect("out/a.js");
    assert!(js.contains("\"use strict\""), "{js}");
    assert!(js.contains("Object.defineProperty(exports, \"v\""), "{js}");
    assert!(!js.contains("export "), "{js}");
    let _ = fs::remove_dir_all(root);
}

#[test]
fn an_older_target_carries_its_helpers() {
    let (code, root) = run(
        "down",
        r#""target":"es2015","outDir":"out","rootDir":"src""#,
        "export async function f() { await 1; }\n",
    );
    assert_eq!(code, 0);
    let js = read(&root, "out/a.js").expect("out/a.js");
    assert!(js.contains("babelHelpers.asyncToGenerator = "), "{js}");
    let _ = fs::remove_dir_all(root);
}

#[test]
fn declarations_take_inferred_types_from_the_check() {
    let (code, root) = run(
        "dts",
        r#""declaration":true,"outDir":"out","rootDir":"src""#,
        "const base = 2;\nexport function twice(n: number) { return n * base; }\n",
    );
    assert_eq!(code, 0);
    let dts = read(&root, "out/a.d.ts").expect("out/a.d.ts");
    assert!(dts.contains("twice(n: number): number"), "{dts}");
    let _ = fs::remove_dir_all(root);
}

#[test]
fn declarations_name_types_from_other_modules() {
    let (code, root) = run(
        "named",
        r#""declaration":true,"outDir":"out","rootDir":"src""#,
        "import { make } from \"./b\";\nexport function one() { return make(); }\n",
    );
    let _ = code;
    fs::write(
        root.join("src/b.ts"),
        "export interface U { n: number }\nexport function make(): U { return { n: 1 }; }\n",
    )
    .unwrap();
    let status = Command::new(env!("CARGO_BIN_EXE_tsox"))
        .arg("--project")
        .arg(root.join("tsconfig.json"))
        .args(["--emit", "--no-lib-cache"])
        .status()
        .unwrap();
    assert!(status.success());
    let dts = read(&root, "out/a.d.ts").expect("out/a.d.ts");
    assert!(dts.contains("one(): import(\"./b\").U"), "{dts}");
    let _ = fs::remove_dir_all(root);
}

#[test]
fn declarations_of_a_script_use_the_inferred_types() {
    let (code, root) = run(
        "inferred",
        r#""declaration":true,"outDir":"out","rootDir":"src""#,
        "function f() { return 1; }\nclass C { a = f(); m() { return \"s\"; } }\n\
         namespace N { export var y = f(); }\n",
    );
    assert_eq!(code, 0);
    let dts = read(&root, "out/a.d.ts").expect("out/a.d.ts");
    for part in ["f(): number", "a: number", "m(): string", "var y: number"] {
        assert!(dts.contains(part), "{dts}");
    }
    let _ = fs::remove_dir_all(root);
}

#[test]
fn deprecated_options_are_reported_until_silenced() {
    for (name, options, code_wanted) in [
        ("amd", r#""module":"amd","outDir":"out""#, 1),
        (
            "amd-ignored",
            r#""module":"amd","ignoreDeprecations":"6.0","outDir":"out""#,
            0,
        ),
    ] {
        let (code, root) = run(name, options, "export const v = 1;\n");
        assert_eq!(code, code_wanted, "{name}");
        let _ = fs::remove_dir_all(root);
    }
}

#[test]
fn standard_decorators_are_refused_rather_than_printed_as_they_stand() {
    let (code, root) = run(
        "decorators",
        r#""target":"es2022","outDir":"out""#,
        "declare const d: any;\n@d export class C {}\n",
    );
    assert_ne!(code, 0);
    assert!(read(&root, "out/a.js").is_none());
    let _ = fs::remove_dir_all(root);
}
