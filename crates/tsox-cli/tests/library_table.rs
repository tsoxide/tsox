#![cfg(feature = "module-resolution")]

use std::collections::BTreeSet;
use std::fs;
use std::path::PathBuf;
use std::process::Command;

// Problem: a library interface written in several files binds from the parts that were carried
// over, and a part that was dropped is silent. Which names are partial, and which of them are
// better left unmodelled, was an accident of the export path.
// Picked: `TSOX_DUMP_GLOBALS` makes the project print every global with its number of bound
// parts and whether a part was dropped. This test pins the set of partially bound names
// (fixtures/library-partial-names.txt) and `tsox_base::library_table`'s own test
// requires every name it lists to be one of them. A new library version
// that makes another name partial fails here until the name is added to the fixture, which is
// the moment to decide whether it belongs in the table.
// Cost: the fixture changes with the bundled library; regenerate it from the dump.

#[test]
fn the_partially_bound_library_names_are_the_listed_ones() {
    let dir: PathBuf = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("library-table");
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("a.ts"), "export const a = 1;\n").unwrap();
    fs::write(
        dir.join("tsconfig.json"),
        r#"{"compilerOptions":{"target":"esnext","strict":true}}"#,
    )
    .unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_tsox"))
        .arg("--project")
        .arg(dir.join("tsconfig.json"))
        .arg("--no-lib-cache")
        // The listed names are what the batch driver binds on demand; the query layer binds every
        // selected library eagerly and lists more.
        .arg("--no-incremental")
        .env("TSOX_DUMP_GLOBALS", "1")
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    let mut partial = BTreeSet::new();
    for line in stderr.lines() {
        let Some(rest) = line.strip_prefix("GLOBAL ") else {
            continue;
        };
        let mut words = rest.split(' ');
        let (Some(name), Some(parts), Some(dropped)) = (words.next(), words.next(), words.next())
        else {
            continue;
        };
        if dropped == "dropped=true" && parts != "parts=0" {
            partial.insert(format!("{name} {parts}"));
        }
    }
    let expected: BTreeSet<String> = include_str!("fixtures/library-partial-names.txt")
        .lines()
        .map(str::to_owned)
        .collect();
    let added: Vec<_> = partial.difference(&expected).collect();
    let removed: Vec<_> = expected.difference(&partial).collect();
    assert!(
        added.is_empty() && removed.is_empty(),
        "partial library names changed; classify them in tsox_base::library_table.\nnew: {added:?}\ngone: {removed:?}"
    );
}
