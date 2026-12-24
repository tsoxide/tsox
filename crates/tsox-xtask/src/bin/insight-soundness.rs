//! Soundness of the incremental plan (`tsox inspect diff`) against the checker itself.
//!
//! For files of the corpus: make one edit to one item (its signature, or its body), check the file
//! before and after, and require that every diagnostic that appears or disappears lies in an item
//! the plan says to check again. A diagnostic outside the plan is a missed dependency: the plan
//! would have left stale output. A diagnostic outside every item is counted apart.
//!
//!   cargo run --release -p tsox-xtask --features inspect-analysis --bin insight-soundness -- \
//!       [--files N] [--seed S] [--corpus DIR]
//!
//! Everything runs in process, through the same entry points the CLI uses.

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::{env, fs, process};

#[path = "common/mutate.rs"]
mod mutate;
use mutate::{Kind, Rng, line_range, mutate, top};
use tsox::inspect as insight;
use tsox::{LineIndex, TypeChecker};

const WORKERS: usize = 8;
const STACK: usize = 512 * 1024 * 1024;
const EDITS_PER_KIND: usize = 6;

struct Edit {
    file: String,
    kind: Kind,
    item: String,
    planned: usize,
    items: usize,
    changed: usize,
    outside: usize,
    missed: Vec<(usize, String, String)>,
}

fn main() {
    let mut files = 400usize;
    let mut seed = "1".to_string();
    let mut corpus = PathBuf::from(".corpus/typescript-6.0.3");
    let mut args = env::args().skip(1);
    while let Some(flag) = args.next() {
        let value = args.next().unwrap_or_default();
        match flag.as_str() {
            "--files" => files = value.parse().unwrap_or(files),
            "--seed" => seed = value,
            "--corpus" => corpus = PathBuf::from(value),
            other => {
                eprintln!("unknown flag {other}");
                process::exit(2);
            }
        }
    }
    let mut candidates = corpus_files(&corpus);
    Rng::seeded(&seed, "files").shuffle(&mut candidates);
    candidates.truncate(files);

    let next = AtomicUsize::new(0);
    let done: Mutex<Vec<Edit>> = Mutex::new(Vec::new());
    std::thread::scope(|scope| {
        for _ in 0..WORKERS {
            std::thread::Builder::new()
                .stack_size(STACK)
                .spawn_scoped(scope, || {
                    loop {
                        let i = next.fetch_add(1, Ordering::Relaxed);
                        let Some(path) = candidates.get(i) else { break };
                        let edits = edit_file(path, &seed);
                        done.lock().unwrap().extend(edits);
                    }
                })
                .expect("spawn");
        }
    });
    let done = done.into_inner().unwrap();
    report(candidates.len(), &done);
}

/// Single-file tests of the corpus: no `@filename`, under 20 KB, not a declaration file.
fn corpus_files(corpus: &PathBuf) -> Vec<PathBuf> {
    let mut parts: Vec<PathBuf> = fs::read_dir(corpus)
        .map(|dir| dir.flatten().map(|e| e.path()).collect())
        .unwrap_or_default();
    parts.sort();
    let mut found = Vec::new();
    for part in parts.iter().filter(|p| p.is_dir()) {
        let mut names: Vec<PathBuf> = fs::read_dir(part)
            .map(|dir| dir.flatten().map(|e| e.path()).collect())
            .unwrap_or_default();
        names.sort();
        for path in names {
            let name = path.to_string_lossy();
            if !name.ends_with(".ts") || name.ends_with(".d.ts") {
                continue;
            }
            let Ok(text) = fs::read_to_string(&path) else {
                continue;
            };
            if text.len() < 20_000 && !text.to_lowercase().contains("@filename") {
                found.push(fs::canonicalize(&path).unwrap_or(path));
            }
        }
    }
    found
}

fn diagnostics(source: &str, name: &str) -> Option<BTreeSet<(usize, String)>> {
    let result = TypeChecker::new().check_source(source, name).ok()?;
    let index = LineIndex::new(source);
    Some(
        result
            .diagnostics
            .iter()
            .map(|d| {
                (
                    index.line_col_utf8(d.start, source).0 as usize,
                    d.code.as_str().to_owned(),
                )
            })
            .collect(),
    )
}

fn edit_file(path: &PathBuf, seed: &str) -> Vec<Edit> {
    let name = path.to_string_lossy().to_string();
    let Ok(source) = fs::read_to_string(path) else {
        return Vec::new();
    };
    let Ok(old) = insight::items_of_source(&source, &name) else {
        return Vec::new();
    };
    if old.is_empty() {
        return Vec::new();
    }
    let Some(before) = diagnostics(&source, &name) else {
        return Vec::new();
    };
    let mut rng = Rng::seeded(seed, &name);
    let mut results = Vec::new();
    for kind in [Kind::Signature, Kind::Body, Kind::Return] {
        let mut order: Vec<usize> = (0..old.len()).collect();
        rng.shuffle(&mut order);
        for &i in order.iter().take(EDITS_PER_KIND) {
            let Some(edited) = mutate(&source, &old[i], kind) else {
                continue;
            };
            if edited.lines().count() != source.lines().count() {
                break;
            }
            let Ok(new) = insight::items_of_source(&edited, &name) else {
                break;
            };
            let Some(after) = diagnostics(&edited, &name) else {
                break;
            };
            let plan = insight::plan(&old, &new);
            let planned: BTreeSet<String> = plan
                .recheck
                .iter()
                .map(|label| label.split(['.', '#']).next().unwrap_or(label).to_string())
                .collect();
            let index = LineIndex::new(&edited);
            let ranges: Vec<(usize, usize, String)> = new
                .iter()
                .map(|item| {
                    let (a, b) = line_range(&edited, &index, item);
                    (a, b, top(item))
                })
                .collect();
            let (mut missed, mut outside, mut changed) = (Vec::new(), 0, 0);
            for (line, code) in before.symmetric_difference(&after) {
                changed += 1;
                let owners: Vec<&(usize, usize, String)> = ranges
                    .iter()
                    .filter(|(a, b, _)| a <= line && line <= b)
                    .collect();
                if owners.is_empty() {
                    outside += 1;
                } else if !owners.iter().any(|(_, _, name)| planned.contains(name)) {
                    // Spans can overlap in a file with a syntax error (the parser recovers),
                    // so a line may have several owners; any of them in the plan covers it.
                    missed.push((*line, code.clone(), owners[0].2.clone()));
                }
            }
            results.push(Edit {
                file: name.clone(),
                kind,
                item: top(&old[i]),
                planned: planned.len(),
                items: new.iter().map(top).collect::<BTreeSet<_>>().len(),
                changed,
                outside,
                missed,
            });
            break;
        }
    }
    results
}

fn report(files: usize, done: &[Edit]) {
    let changed = done.iter().filter(|e| e.changed > 0).count();
    let outside: usize = done.iter().map(|e| e.outside).sum();
    let missed: usize = done.iter().map(|e| e.missed.len()).sum();
    let bad: Vec<&Edit> = done.iter().filter(|e| !e.missed.is_empty()).collect();
    println!(
        "files {files}  edits {}  edits that changed a diagnostic {changed}",
        done.len()
    );
    println!("diagnostics outside every item (not covered by the plan): {outside}");
    println!("missed: {missed} diagnostics in {} edits", bad.len());
    println!(
        "plan size / items: {} / {}",
        done.iter().map(|e| e.planned).sum::<usize>(),
        done.iter().map(|e| e.items).sum::<usize>()
    );
    for e in bad.iter().take(15) {
        let kind = match e.kind {
            Kind::Signature => "sig",
            Kind::Body => "body",
            Kind::Return => "return",
        };
        println!(
            "MISS {} {kind} edited {} -> {:?}",
            e.file,
            e.item,
            &e.missed[..e.missed.len().min(3)]
        );
    }
    if !bad.is_empty() {
        process::exit(1);
    }
}
