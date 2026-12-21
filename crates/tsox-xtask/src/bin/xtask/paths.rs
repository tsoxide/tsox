//! Where the tooling finds things on this machine, read from one place.
//!
//! The file `.tsox-paths` at the repository root holds one `KEY=VALUE` per line (`#` starts a
//! comment). A key can also be set in the environment, which wins over the file. A relative value
//! is relative to the repository root, so a checkout moved to another disk keeps working.
//!
//! | key          | what                                         | default                    |
//! |--------------|----------------------------------------------|----------------------------|
//! | `TSOX_ROOT`  | the repository                               | where this crate lives     |
//! | `TSOX_BIN`   | the tsox binary the corpus and probes run    | `target/release/tsox`      |
//! | `TSOX_CORPUS_DIR`| where the corpus is fetched and split     | `.corpus`                  |
//! | `TSOX_REPORTS`| where the corpus reports are written        | `<TSOX_CORPUS_DIR>/reports`|
//!
//! `cargo xtask harness` and the benchmarks read the same file: `TSOX_BIN` is the binary the
//! harness measures, `TSOX_CORPUS_DIR` the corpus the benchmarks take files from.

#![allow(dead_code)] // the harness binary shares this file and uses only part of it

use std::path::{Path, PathBuf};

/// The value of `key`: the environment first, then `.tsox-paths`.
fn setting(key: &str) -> Option<String> {
    if let Ok(value) = std::env::var(key)
        && !value.trim().is_empty()
    {
        return Some(value);
    }
    let text = std::fs::read_to_string(default_root().join(".tsox-paths")).ok()?;
    text.lines().find_map(|line| {
        let line = line.trim();
        if line.starts_with('#') {
            return None;
        }
        let (name, value) = line.split_once('=')?;
        let value = value.trim().trim_matches('"');
        (name.trim() == key && !value.is_empty()).then(|| value.to_string())
    })
}

fn default_root() -> PathBuf {
    let here = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    // The environment's own root is what the file is looked up under, so it is not read from
    // the file it would have to find.
    match std::env::var("TSOX_ROOT") {
        Ok(root) if !root.trim().is_empty() => PathBuf::from(root),
        _ => here,
    }
}

fn resolve(root: &Path, value: String) -> PathBuf {
    let path = PathBuf::from(value);
    if path.is_absolute() {
        path
    } else {
        root.join(path)
    }
}

pub fn root() -> PathBuf {
    default_root()
        .canonicalize()
        .expect("repository root (TSOX_ROOT)")
}

pub fn tsox_bin() -> PathBuf {
    let root = root();
    setting("TSOX_BIN").map_or_else(|| root.join("target/release/tsox"), |v| resolve(&root, v))
}

/// The binary when one was set, for a caller that otherwise looks in several build folders.
pub fn tsox_bin_override() -> Option<PathBuf> {
    setting("TSOX_BIN").map(|v| resolve(&root(), v))
}

pub fn corpus_dir() -> PathBuf {
    let root = root();
    setting("TSOX_CORPUS_DIR")
        .or_else(|| setting("TSOX_CORPUS"))
        .map_or_else(|| root.join(".corpus"), |v| resolve(&root, v))
}

pub fn reports_dir() -> Option<PathBuf> {
    let root = root();
    setting("TSOX_REPORTS").map(|v| resolve(&root, v))
}
