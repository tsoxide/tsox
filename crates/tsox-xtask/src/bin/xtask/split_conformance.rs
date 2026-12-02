//! `cargo xtask split-conformance SRC_ROOT DST_ROOT`
//!
//! Splits TypeScript conformance sources the way tsc's test runner does: a source with
//! `// @filename:` sections becomes a directory of those files, a source with none is copied
//! unchanged. Header directives before the first `@filename` belong to no file.

use std::collections::BTreeSet;
use std::path::Path;

use regex::Regex;

fn normalize(p: &str) -> String {
    p.replace('\\', "/")
        .trim_start_matches('/')
        .split('/')
        .filter(|s| !matches!(*s, "" | "." | ".."))
        .collect::<Vec<_>>()
        .join("/")
}

fn sorted_entries(dir: &Path) -> Vec<std::path::PathBuf> {
    let mut v: Vec<_> = std::fs::read_dir(dir)
        .map(|rd| rd.filter_map(|e| e.ok().map(|e| e.path())).collect())
        .unwrap_or_default();
    v.sort();
    v
}

fn split(src: &Path, dst: &Path, filename: &Regex) -> std::io::Result<usize> {
    std::fs::create_dir_all(dst)?;
    let mut n = 0;
    for path in sorted_entries(src) {
        let Some(name) = path
            .file_name()
            .and_then(|n| n.to_str())
            .map(str::to_string)
        else {
            continue;
        };
        if !(name.ends_with(".ts") || name.ends_with(".tsx")) || !path.is_file() {
            continue;
        }
        let text = String::from_utf8_lossy(&std::fs::read(&path)?).into_owned();
        let lines: Vec<&str> = text.split('\n').collect();
        let starts: Vec<usize> = (0..lines.len())
            .filter(|&i| filename.is_match(lines[i]))
            .collect();
        if starts.is_empty() {
            std::fs::copy(&path, dst.join(&name))?;
            continue;
        }
        let stem = name
            .strip_suffix(".tsx")
            .or_else(|| name.strip_suffix(".ts"))
            .unwrap_or(&name);
        let base = dst.join(stem);
        let mut used = BTreeSet::new();
        for (k, &i) in starts.iter().enumerate() {
            let end = starts.get(k + 1).copied().unwrap_or(lines.len());
            let rel = normalize(
                &filename
                    .captures(lines[i])
                    .map_or("", |c| c.get(1).map_or("", |m| m.as_str()))
                    .to_string(),
            );
            if rel.is_empty() || !used.insert(rel.clone()) {
                continue;
            }
            let out = base.join(&rel);
            if let Some(parent) = out.parent() {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::write(out, format!("{}\n", lines[i + 1..end].join("\n")))?;
        }
        n += 1;
    }
    Ok(n)
}

pub fn run(args: &[String]) -> u8 {
    let (Some(src_root), Some(dst_root)) = (args.first(), args.get(1)) else {
        eprintln!("usage: cargo xtask split-conformance SRC_ROOT DST_ROOT");
        return 2;
    };
    let filename = Regex::new(r"(?i)^\s*//\s*@filename\s*:\s*(.+?)\s*$").unwrap();
    for part in sorted_entries(Path::new(src_root)) {
        let Some(name) = part.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let dst = Path::new(dst_root).join(name);
        if dst.is_dir() {
            let _ = std::fs::remove_dir_all(&dst);
        }
        match split(&part, &dst, &filename) {
            Ok(n) => println!("{name} {n}"),
            Err(e) => {
                eprintln!("{name}: {e}");
                return 1;
            }
        }
    }
    0
}
