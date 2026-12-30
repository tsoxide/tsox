// Heap profile of one project's graph build and first check, with dhat. Each allocation site has
// the bytes it holds at the peak (`mb`) and at the end (`eb`), so the split between what the check
// keeps and what it frees is read per site. Public API only: the same layer the wasm build uses.
//
//   TSOX_HEAP_ROOT=/path/to/package TSOX_HEAP_OPTIONS='{...}' \
//     cargo run --profile test -p tsox-wasm --example monorepo_heap
//
// Writes dhat-heap.json in the working directory (view it with dh_view.html from the dhat crate).
// TSOX_HEAP_SRC=1 keeps only `src/` and drops tests.
#[global_allocator]
static ALLOC: dhat::Alloc = dhat::Alloc;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use tsox::{EmbeddedLibraries, Host, IncrementalProject, MemoryHost};

fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap().flatten() {
        let path = entry.path();
        if path.is_dir() {
            if path
                .file_name()
                .is_some_and(|n| n == "node_modules" || n == "__tests__")
            {
                continue;
            }
            walk(&path, out);
        } else if path.extension().is_some_and(|e| e == "ts" || e == "tsx") {
            out.push(path);
        }
    }
}

fn phase(label: &str) {
    let stats = dhat::HeapStats::get();
    println!(
        "{label:<16} live {:>8.1} MB   peak so far {:>8.1} MB",
        stats.curr_bytes as f64 / 1e6,
        stats.max_bytes as f64 / 1e6
    );
}

fn main() {
    let _profiler = dhat::Profiler::new_heap();
    let root =
        std::fs::canonicalize(std::env::var("TSOX_HEAP_ROOT").expect("TSOX_HEAP_ROOT")).unwrap();
    let options = std::env::var("TSOX_HEAP_OPTIONS").unwrap_or_else(|_| "{}".into());
    let src_only = std::env::var("TSOX_HEAP_SRC").is_ok();
    let memory = Arc::new(MemoryHost::default());
    let mut paths = Vec::new();
    walk(&root, &mut paths);
    paths.sort();
    let mut targets = Vec::new();
    for path in &paths {
        let rel = path.strip_prefix(&root).unwrap().display().to_string();
        let name = path.file_name().unwrap().to_string_lossy().to_string();
        if src_only
            && (!rel.starts_with("src/") || name.contains(".test.") || name.ends_with(".d.ts"))
        {
            continue;
        }
        let key = PathBuf::from(format!("/project/{rel}"));
        memory.set(&key, std::fs::read_to_string(path).unwrap());
        if name.ends_with(".ts") || name.ends_with(".tsx") {
            if !name.ends_with(".d.ts") {
                targets.push(key);
            }
        }
    }
    memory.set(
        Path::new("/project/tsconfig.json"),
        format!("{{\"compilerOptions\": {options}}}"),
    );
    phase("inputs");

    let host: Arc<dyn Host> = Arc::new(EmbeddedLibraries::new(memory.clone()));
    let mut project =
        IncrementalProject::open_with_host(host, Path::new("/project/tsconfig.json")).unwrap();
    phase("graph build");

    project.check().unwrap();
    phase("first check");

    let mut diagnostics = 0;
    for target in &targets {
        if let Some(report) = project.file_report(target) {
            if let tsox::FileOutcome::Checked(list) = &report.outcome {
                diagnostics += list.len();
            }
        }
    }
    phase("diagnostics");
    println!("files {}, diagnostics {}", targets.len(), diagnostics);
    // Keep the project alive until the profiler reports: the end snapshot then holds exactly what
    // the check kept (the retained part), instead of an empty heap.
    std::mem::forget(project);
}
