//! What leaves a unit's check is owned data (ADR-002). A type's arena is cleared when its unit
//! ends, so an arena handle kept in a result would name some other type, or none. This walks the
//! definitions reachable from the two results a unit hands on, and fails on a handle or a borrow.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

const ROOTS: &[&str] = &["UnitResult", "UnitExports"];
const HANDLES: &[&str] = &["TypeId", "DeclSlot", "TypeArena", "SymbolId", "NodeId"];

#[test]
fn no_arena_handle_is_reachable_from_a_unit_result() {
    let mut definitions = BTreeMap::new();
    for entry in std::fs::read_dir(Path::new(env!("CARGO_MANIFEST_DIR")).join("crates")).unwrap() {
        read(&entry.unwrap().path().join("src"), &mut definitions);
    }

    let mut pending: Vec<(String, String)> = ROOTS
        .iter()
        .map(|root| (root.to_string(), root.to_string()))
        .collect();
    let mut seen = BTreeSet::new();
    while let Some((name, route)) = pending.pop() {
        if !seen.insert(name.clone()) {
            continue;
        }
        let Some(bodies) = definitions.get(&name) else {
            assert!(!ROOTS.contains(&name.as_str()), "{name} was not found");
            continue;
        };
        for body in bodies {
            assert!(
                !body.replace("&'static", "").contains("&'"),
                "{route} borrows"
            );
            for word in body.split(|c: char| !c.is_alphanumeric() && c != '_') {
                assert!(!HANDLES.contains(&word), "{route} holds a {word}");
                if definitions.contains_key(word) {
                    pending.push((word.to_string(), format!("{route} -> {word}")));
                }
            }
        }
    }
    assert!(
        seen.contains("PortableDecl"),
        "the walk stopped short: {seen:?}"
    );
}

// The body of every struct and enum, by name, without its comments.
fn read(directory: &Path, definitions: &mut BTreeMap<String, Vec<String>>) {
    let Ok(entries) = std::fs::read_dir(directory) else {
        return;
    };
    for entry in entries {
        let path = entry.unwrap().path();
        if path.is_dir() {
            read(&path, definitions);
            continue;
        }
        if path.extension().is_none_or(|e| e != "rs") {
            continue;
        }
        let code: String = std::fs::read_to_string(&path)
            .unwrap()
            .lines()
            .filter(|line| !line.trim_start().starts_with("//"))
            .map(|line| format!("{}\n", line.split(" //").next().unwrap_or_default()))
            .collect();
        // Public ones: what crosses a crate is public, and a private type may share a name.
        for keyword in ["pub struct ", "pub enum "] {
            for (at, _) in code.match_indices(keyword) {
                let rest = &code[at + keyword.len()..];
                let name: String = rest
                    .chars()
                    .take_while(|c| c.is_alphanumeric() || *c == '_')
                    .collect();
                if name.is_empty() {
                    continue;
                }
                definitions
                    .entry(name.clone())
                    .or_default()
                    .push(body(&rest[name.len()..]));
            }
        }
    }
}

// From after the name to the closing brace, or to the `;` of a tuple or unit struct.
fn body(text: &str) -> String {
    let mut depth = 0i32;
    for (at, c) in text.char_indices() {
        match c {
            '{' | '(' | '[' => depth += 1,
            '}' | ')' | ']' => {
                depth -= 1;
                if depth == 0 && c == '}' {
                    return text[..=at].to_string();
                }
            }
            ';' if depth == 0 => return text[..at].to_string(),
            _ => {}
        }
    }
    text.to_string()
}
