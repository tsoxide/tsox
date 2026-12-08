// The module graph read through a host must be the module graph read from the disk. The
// first test builds one small project both ways, the memory copy at a path that does not
// exist on disk, so any read that bypasses the host fails. The second runs the same
// comparison on a real project the caller names, and is ignored unless it is named:
//
//   TSOX_PARITY_ROOT=/path/to/project TSOX_PARITY_ENTRIES=source \
//     cargo test -p tsox-project --test host_parity -- --ignored --nocapture

use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use tsox_base::file_id::FileId;
use tsox_base::host::{Host, HostStat, MemoryHost};
use tsox_project::module_resolution::{FileOutcome, ModuleGraph, ModuleResolver, check_project};

// A host that counts the reads of each path and passes everything else to the memory host.
struct Counting {
    inner: Arc<MemoryHost>,
    reads: Mutex<BTreeMap<PathBuf, usize>>,
}

impl Host for Counting {
    fn read_to_string(&self, path: &Path) -> io::Result<String> {
        *self
            .reads
            .lock()
            .unwrap()
            .entry(path.to_path_buf())
            .or_default() += 1;
        self.inner.read_to_string(path)
    }
    fn read(&self, path: &Path) -> io::Result<Vec<u8>> {
        *self
            .reads
            .lock()
            .unwrap()
            .entry(path.to_path_buf())
            .or_default() += 1;
        self.inner.read(path)
    }
    fn stat(&self, path: &Path) -> io::Result<HostStat> {
        self.inner.stat(path)
    }
    fn is_file(&self, path: &Path) -> bool {
        self.inner.is_file(path)
    }
    fn is_dir(&self, path: &Path) -> bool {
        self.inner.is_dir(path)
    }
    fn read_dir(&self, path: &Path) -> io::Result<Vec<PathBuf>> {
        self.inner.read_dir(path)
    }
}

type Checked = (
    BTreeMap<PathBuf, Vec<String>>,
    BTreeMap<PathBuf, Vec<String>>,
);
type Summary = Vec<(PathBuf, Vec<(String, Option<PathBuf>, bool, bool, String)>)>;

// Every file of the graph with its edges, as paths relative to `root`, in path order.
fn summarize(graph: &ModuleGraph, root: &Path) -> Summary {
    let rel = |path: &Path| path.strip_prefix(root).unwrap_or(path).to_path_buf();
    let mut out: Summary = (0..graph.len())
        .map(|index| {
            let id = FileId::new(index as u32);
            let path = rel(graph.files().path(id).unwrap());
            let mut edges: Vec<_> = graph
                .edges(id)
                .iter()
                .map(|edge| {
                    (
                        edge.specifier.clone(),
                        edge.target
                            .map(|target| rel(graph.files().path(target).unwrap())),
                        edge.is_type,
                        edge.is_import,
                        format!("{:?}", edge.kind),
                    )
                })
                .collect();
            edges.sort();
            (path, edges)
        })
        .collect();
    out.sort();
    out
}

// The diagnostics of a checked project, per file, with the project root written as `<root>` so
// a project checked at two different roots can be compared.
fn diagnostics(graph: &ModuleGraph, root: &Path) -> BTreeMap<PathBuf, Vec<String>> {
    let report = check_project(graph);
    let root_text = root.display().to_string();
    let mut out = BTreeMap::new();
    for file in &report.files {
        let path = graph.files().path(file.file_id).unwrap();
        let path = path.strip_prefix(root).unwrap_or(path).to_path_buf();
        let lines = match &file.outcome {
            FileOutcome::Checked(list) => list
                .iter()
                .map(|d| {
                    format!(
                        "{:?} {:?} {}..{} {}",
                        d.severity,
                        d.code,
                        d.start,
                        d.end,
                        d.message.replace(&root_text, "<root>")
                    )
                })
                .collect(),
            FileOutcome::ReadFailed(reason) => vec![format!("read failed: {reason}")],
            FileOutcome::CheckFailed(error) => vec![format!("check failed: {error:?}")],
        };
        out.insert(path, lines);
    }
    out
}

fn collect(dir: &Path, skip_node_modules: bool, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            if skip_node_modules && path.file_name().is_some_and(|n| n == "node_modules") {
                continue;
            }
            collect(&path, skip_node_modules, out);
        } else {
            out.push(path);
        }
    }
}

// Copies every UTF-8 file under `root` into a memory host at `virtual_root`.
fn memory_copy(
    root: &Path,
    virtual_root: &Path,
    skip_node_modules: bool,
    libraries: bool,
) -> Arc<MemoryHost> {
    let host = Arc::new(MemoryHost::default());
    if libraries {
        // The standard-library declarations live at one absolute path. A browser serves that
        // path from a table it carries; here the files are copied to the same path.
        let lib_root = tsox_base::standard_lib::library_directory();
        let mut lib_files = Vec::new();
        collect(&lib_root, false, &mut lib_files);
        for file in lib_files {
            if let Ok(text) = std::fs::read_to_string(&file) {
                host.set(file, text);
            }
        }
    }
    let mut files = Vec::new();
    collect(root, skip_node_modules, &mut files);
    for file in files {
        if let Ok(text) = std::fs::read_to_string(&file) {
            host.set(virtual_root.join(file.strip_prefix(root).unwrap()), text);
        }
    }
    host
}

// Builds the graph from the disk and from memory, and returns both, plus the memory host's
// read counts.
fn both(
    root: &Path,
    entries: &[PathBuf],
    skip_node_modules: bool,
    libraries: bool,
) -> (Summary, Summary, BTreeMap<PathBuf, usize>, Checked) {
    let disk = ModuleGraph::build(entries, &ModuleResolver::new()).expect("disk graph");

    // A diagnostic experiment: TSOX_PARITY_SAME_ROOT=1 puts the memory copy at the same path as
    // the project, so the two graphs differ only in where their files are read from. The
    // default is a path that is not on disk, which proves no read bypasses the host.
    let virtual_root = if std::env::var("TSOX_PARITY_SAME_ROOT").is_ok() {
        root.to_path_buf()
    } else {
        PathBuf::from("/virtual/project")
    };
    let memory = memory_copy(root, &virtual_root, skip_node_modules, libraries);
    let counting = Arc::new(Counting {
        inner: memory,
        reads: Mutex::new(BTreeMap::new()),
    });
    let virtual_entries: Vec<PathBuf> = entries
        .iter()
        .map(|entry| virtual_root.join(entry.strip_prefix(root).unwrap()))
        .collect();
    let resolver = ModuleResolver::new().with_host(counting.clone());
    let from_memory = ModuleGraph::build(&virtual_entries, &resolver)
        .expect("memory graph")
        .with_host(counting.clone());

    let reads = counting.reads.lock().unwrap().clone();
    let checked = (
        diagnostics(&disk, root),
        diagnostics(&from_memory, &virtual_root),
    );
    // Two checks of the same disk graph and of the same memory graph: if either differs from
    // itself, a difference between the two is not about the host.
    println!(
        "disk graph checked twice is the same: {}; memory graph checked twice is the same: {}",
        diagnostics(&disk, root) == checked.0,
        diagnostics(&from_memory, &virtual_root) == checked.1
    );
    (
        summarize(&disk, root),
        summarize(&from_memory, &virtual_root),
        reads,
        checked,
    )
}

#[test]
fn a_graph_read_through_a_host_matches_the_graph_read_from_disk() {
    let root = std::env::temp_dir().join(format!("tsox-host-parity-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let write = |path: &str, text: &str| {
        let full = root.join(path);
        std::fs::create_dir_all(full.parent().unwrap()).unwrap();
        std::fs::write(full, text).unwrap();
    };
    write(
        "src/a.ts",
        "import {b} from './b';\nimport './types';\nimport {c} from './dir';\nimport 'pkg';\nexport const a = b + c;\n",
    );
    write("src/b.ts", "export const b = 1;\n");
    write("src/types.d.ts", "export type T = number;\n");
    write("src/dir/index.ts", "export const c = 2;\n");
    write(
        "node_modules/pkg/package.json",
        r#"{"name":"pkg","types":"index.d.ts"}"#,
    );
    write(
        "node_modules/pkg/index.d.ts",
        "export declare const p: number;\n",
    );
    let root = std::fs::canonicalize(&root).unwrap();
    let entries = vec![root.join("src/a.ts")];

    let (disk, memory, reads, checked) = both(&root, &entries, false, false);
    assert_eq!(disk, memory);
    assert_eq!(checked.0, checked.1, "the same diagnostics");
    assert!(disk.len() >= 5, "the graph reached the imports: {disk:?}");

    // Each source file is read once, not once per importer.
    for (path, count) in &reads {
        if path.extension().is_some_and(|e| e == "ts") {
            assert_eq!(*count, 1, "{} was read {count} times", path.display());
        }
    }
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
#[ignore = "names a real project through TSOX_PARITY_ROOT"]
fn a_real_project_has_the_same_graph_from_memory_as_from_disk() {
    let Ok(root) = std::env::var("TSOX_PARITY_ROOT") else {
        panic!("set TSOX_PARITY_ROOT to a project directory");
    };
    let root = std::fs::canonicalize(root).unwrap();
    let entries_dir = root.join(std::env::var("TSOX_PARITY_ENTRIES").unwrap_or_default());
    let mut files = Vec::new();
    collect(&entries_dir, true, &mut files);
    let mut entries: Vec<PathBuf> = files
        .into_iter()
        .filter(|f| f.extension().is_some_and(|e| e == "ts" || e == "tsx"))
        .collect();
    entries.sort();

    // Without the library files in the host, the graph misses exactly the files the disk graph
    // reaches under the library directory, and nothing else.
    let lib_root = tsox_base::standard_lib::library_directory();
    let names = |s: &Summary| -> Vec<PathBuf> { s.iter().map(|(p, _)| p.clone()).collect() };
    let (disk, memory, _, _) = both(&root, &entries, false, false);
    let (d, m) = (names(&disk), names(&memory));
    let missing: Vec<_> = d.iter().filter(|p| !m.contains(p)).collect();
    println!(
        "without libraries in the host: {} files only on disk, {} of them under the library directory",
        missing.len(),
        missing.iter().filter(|p| p.starts_with(&lib_root)).count()
    );
    assert!(
        missing.iter().all(|p| p.starts_with(&lib_root)),
        "a file outside the library directory was missed: {missing:?}"
    );

    // With the library files served by the host, the two graphs are the same.
    let (disk, memory, reads, checked) = both(&root, &entries, false, true);
    let edges: usize = disk.iter().map(|(_, e)| e.len()).sum();
    println!(
        "{} entries, {} files in the graph, {} edges, {} paths read through the host",
        entries.len(),
        disk.len(),
        edges,
        reads.len()
    );
    let (d, m) = (names(&disk), names(&memory));
    let only_disk: Vec<_> = d.iter().filter(|p| !m.contains(p)).collect();
    let only_memory: Vec<_> = m.iter().filter(|p| !d.contains(p)).collect();
    println!("only on disk: {only_disk:?}\nonly in memory: {only_memory:?}");
    assert_eq!(disk.len(), memory.len(), "the same files were reached");
    assert_eq!(disk, memory, "the same edges");
    let diagnostic_count: usize = checked.0.values().map(Vec::len).sum();
    println!(
        "{} files checked, {} diagnostics from disk, {} from memory",
        checked.0.len(),
        diagnostic_count,
        checked.1.values().map(Vec::len).sum::<usize>()
    );
    for (path, left) in &checked.0 {
        let right = checked.1.get(path);
        if right != Some(left) {
            let right = right.cloned().unwrap_or_default();
            let only_disk: Vec<_> = left.iter().filter(|l| !right.contains(l)).collect();
            let only_memory: Vec<_> = right.iter().filter(|r| !left.contains(r)).collect();
            println!(
                "DIFFERS {}\n  only disk: {only_disk:?}\n  only memory: {only_memory:?}",
                path.display()
            );
        }
    }
    assert_eq!(checked.0, checked.1, "the same diagnostics, file by file");
    let rereads: Vec<_> = reads
        .iter()
        .filter(|(p, c)| **c > 1 && p.extension().is_some_and(|e| e == "ts"))
        .collect();
    assert!(
        rereads.is_empty(),
        "source files read more than once: {rereads:?}"
    );
}
