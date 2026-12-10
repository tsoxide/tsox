// Project checking for the wasm front end, on a file map the caller supplies.
//
// The engine is demand-driven. Nothing is read, parsed or checked until `diagnostics` asks for a
// file, and then only that file's imports are followed (the graph is built from the file, not
// from the whole project). A change (`set_file`, `remove_file`) is only recorded; it reaches the
// file map, and the cached result is dropped, when the next `diagnostics` call comes, so a batch
// of edits costs one rebuild. The engine is plain Rust (no JavaScript types) so it runs under
// `cargo test`; `TsoxProject` in `lib.rs` is the thin JavaScript wrapper.

use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use tsox::{
    EmbeddedLibraries, FileOutcome, Host, HostStat, LineIndex, MemoryHost, ModuleGraph,
    ModuleResolver, ProjectConfig, StandardLibrarySet, check_project, project_needs_dom_libraries,
};

use crate::WasmDiagnostic;

// The project's files as the checker sees them, counting how many times one is read.
struct Counting {
    inner: Arc<MemoryHost>,
    reads: AtomicUsize,
}

impl Host for Counting {
    fn read_to_string(&self, path: &Path) -> io::Result<String> {
        self.reads.fetch_add(1, Ordering::Relaxed);
        self.inner.read_to_string(path)
    }
    fn read(&self, path: &Path) -> io::Result<Vec<u8>> {
        self.reads.fetch_add(1, Ordering::Relaxed);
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

/// What the engine has done, so a caller (and a test) can see the demand behavior.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize)]
pub struct Stats {
    /// Reads of the project's own files (not the embedded libraries).
    pub reads: usize,
    /// Times a module graph was built.
    pub builds: usize,
    /// Times the checker ran over a graph.
    pub checks: usize,
    /// Recorded changes applied to the file map.
    pub applied: usize,
    /// Recorded changes not yet applied.
    pub pending: usize,
    /// Files in the current graph, libraries included; zero before the first check.
    pub files_in_graph: usize,
}

struct Built {
    graph: ModuleGraph,
    report: tsox::ProjectReport,
}

pub struct Engine {
    files: Arc<MemoryHost>,
    counting: Arc<Counting>,
    host: Arc<dyn Host>,
    root: PathBuf,
    tsconfig: PathBuf,
    pending: BTreeMap<PathBuf, Option<String>>,
    entries: Vec<PathBuf>,
    built: Option<Built>,
    builds: usize,
    checks: usize,
    applied: usize,
}

impl Engine {
    /// `files` maps absolute paths to text. `tsconfig` is the path of a config file inside
    /// `files`; with none, a `tsconfig.json` is made from `compiler_options_json` (the text of a
    /// `compilerOptions` object, `{}` for none) at `<root>/tsconfig.json`.
    pub fn new(
        files: BTreeMap<String, String>,
        root: &str,
        tsconfig: Option<&str>,
        compiler_options_json: &str,
    ) -> Result<Self, String> {
        let root = PathBuf::from(root);
        if !tsox::is_absolute_path(&root) {
            return Err(format!(
                "the project root must be an absolute path, got `{}`",
                root.display()
            ));
        }
        let memory = Arc::new(MemoryHost::default());
        for (path, text) in files {
            memory.set(absolute(&root, &path), text);
        }
        let tsconfig = match tsconfig {
            Some(path) => absolute(&root, path),
            None => {
                let path = root.join("tsconfig.json");
                memory.set(
                    &path,
                    format!("{{\"compilerOptions\": {compiler_options_json}}}"),
                );
                path
            }
        };
        let counting = Arc::new(Counting {
            inner: memory.clone(),
            reads: AtomicUsize::new(0),
        });
        let host: Arc<dyn Host> = Arc::new(EmbeddedLibraries::new(counting.clone()));
        Ok(Self {
            files: memory,
            counting,
            host,
            root,
            tsconfig,
            pending: BTreeMap::new(),
            entries: Vec::new(),
            built: None,
            builds: 0,
            checks: 0,
            applied: 0,
        })
    }

    /// Records a new text for `path`. Nothing is read or checked.
    pub fn set_file(&mut self, path: &str, text: String) {
        self.pending.insert(absolute(&self.root, path), Some(text));
    }

    /// Records that `path` is gone. Nothing is read or checked.
    pub fn remove_file(&mut self, path: &str) {
        self.pending.insert(absolute(&self.root, path), None);
    }

    pub fn stats(&self) -> Stats {
        Stats {
            reads: self.counting.reads.load(Ordering::Relaxed),
            builds: self.builds,
            checks: self.checks,
            applied: self.applied,
            pending: self.pending.len(),
            files_in_graph: self.built.as_ref().map_or(0, |built| built.graph.len()),
        }
    }

    // Applies the recorded changes. Any change drops the cached result: a new file can change
    // what an import resolves to, so a change to a file outside the graph is not safe to skip.
    fn apply_pending(&mut self) {
        if self.pending.is_empty() {
            return;
        }
        for (path, change) in std::mem::take(&mut self.pending) {
            match change {
                Some(text) => self.files.set(path, text),
                None => {
                    self.files.remove(&path);
                }
            }
            self.applied += 1;
        }
        self.built = None;
    }

    /// The diagnostics of one file, checking it (and the files it imports) when there is no
    /// current result that covers it.
    pub fn diagnostics(&mut self, path: &str) -> Result<Vec<WasmDiagnostic>, String> {
        let path = absolute(&self.root, path);
        self.apply_pending();
        if !self.host.is_file(&path) {
            return Err(format!("no such file in the project: {}", path.display()));
        }
        let covered = self
            .built
            .as_ref()
            .is_some_and(|built| built.graph.files().id(&path).is_some());
        if !covered {
            if !self.entries.contains(&path) {
                self.entries.push(path.clone());
            }
            self.built = Some(self.build()?);
        }
        let built = self.built.as_ref().expect("a result was just built");
        let id = built
            .graph
            .files()
            .id(&path)
            .ok_or_else(|| format!("{} is not in the module graph", path.display()))?;
        let file = built
            .report
            .files
            .iter()
            .find(|file| file.file_id == id)
            .ok_or_else(|| format!("{} was not checked", path.display()))?;
        match &file.outcome {
            FileOutcome::Checked(list) => {
                let source = self
                    .host
                    .read_to_string(&path)
                    .map_err(|error| error.to_string())?;
                let line_index = LineIndex::new(&source);
                Ok(list
                    .iter()
                    .map(|d| WasmDiagnostic::from_diagnostic(d, &line_index, &source))
                    .collect())
            }
            FileOutcome::ReadFailed(reason) => Err(format!("could not read the file: {reason}")),
            FileOutcome::CheckFailed(error) => Err(format!("the check failed: {error}")),
        }
    }

    // The module graph from the libraries the options select and the files asked for, the same
    // steps as `tsox --project`, but starting from those files rather than the config's
    // `include`. DOM libraries are left out until a file in the graph needs a DOM global.
    fn build(&mut self) -> Result<Built, String> {
        let config = ProjectConfig::load_with_host(&*self.host, &self.tsconfig)
            .map_err(|error| error.to_string())?;
        let resolver =
            ModuleResolver::with_tsconfig(config.config_file()).with_host(self.host.clone());
        let libraries = StandardLibrarySet::for_options(&config.effective_compiler_options())
            .map_err(|error| error.to_string())?;
        let entries_for = |with_dom: bool| -> Vec<PathBuf> {
            let set = if with_dom {
                libraries.clone()
            } else {
                libraries.without_dom_family()
            };
            set.paths()
                .into_iter()
                .chain(self.entries.iter().cloned())
                .collect()
        };
        let defer_dom = libraries.has_dom_family();
        // Each graph built is counted, including the lean one that a DOM-needing project then
        // discards for the full one.
        let mut graphs_built = 0;
        let mut build = |entries: &[PathBuf]| -> Result<ModuleGraph, String> {
            graphs_built += 1;
            ModuleGraph::build(entries, &resolver).map_err(|error| error.to_string())
        };
        let graph = if defer_dom {
            let lean = build(&entries_for(false))?;
            if project_needs_dom_libraries(&lean) {
                build(&entries_for(true))?
            } else {
                lean
            }
        } else {
            build(&entries_for(true))?
        };
        self.builds += graphs_built;
        let graph = graph
            .with_root(config.root().to_path_buf())
            .with_config(&config)
            .with_host(self.host.clone());
        let report = check_project(&graph);
        self.checks += 1;
        Ok(Built { graph, report })
    }
}

// A path as the engine keys it: absolute, joined to the root when it is relative.
fn absolute(root: &Path, path: &str) -> PathBuf {
    let path = Path::new(path);
    if tsox::is_absolute_path(path) {
        path.to_path_buf()
    } else {
        root.join(path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn files(extra_unrelated: usize) -> BTreeMap<String, String> {
        let mut map = BTreeMap::new();
        map.insert(
            "/project/src/a.ts".to_string(),
            "import { b } from './b';\nconst n: number = b;\nexport const a = n;\n".to_string(),
        );
        map.insert(
            "/project/src/b.ts".to_string(),
            "export const b: string = 'x';\nlet bad: number = 'no';\n".to_string(),
        );
        for index in 0..extra_unrelated {
            map.insert(
                format!("/project/src/unrelated{index}.ts"),
                format!("export const u{index}: number = {index};\n"),
            );
        }
        map
    }

    fn engine(extra_unrelated: usize) -> Engine {
        Engine::new(
            files(extra_unrelated),
            "/project",
            None,
            r#"{"strict": true}"#,
        )
        .unwrap()
    }

    fn messages(list: &[WasmDiagnostic]) -> Vec<String> {
        list.iter().map(|d| d.message().to_string()).collect()
    }

    #[test]
    fn a_file_is_checked_with_the_files_it_imports() {
        let mut engine = engine(0);
        let a = engine.diagnostics("/project/src/a.ts").unwrap();
        assert!(
            messages(&a)
                .iter()
                .any(|m| m.contains("'string'") && m.contains("'number'")),
            "{a:?}",
            a = messages(&a)
        );
        // The error inside b.ts is b's, and it comes from the same check, with no second build.
        let before = engine.stats();
        let b = engine.diagnostics("/project/src/b.ts").unwrap();
        assert!(
            messages(&b).iter().any(|m| m.contains("'string'")),
            "{:?}",
            messages(&b)
        );
        assert_eq!(engine.stats().builds, before.builds);
        assert_eq!(engine.stats().checks, before.checks);
    }

    #[test]
    fn unrelated_files_are_never_read() {
        let mut small = engine(0);
        small.diagnostics("/project/src/a.ts").unwrap();
        let mut large = engine(200);
        large.diagnostics("/project/src/a.ts").unwrap();
        assert_eq!(
            small.stats().reads,
            large.stats().reads,
            "200 more files in the map cost no more reads"
        );
        assert_eq!(small.stats().files_in_graph, large.stats().files_in_graph);
    }

    #[test]
    fn a_change_is_deferred_until_the_next_request() {
        let mut engine = engine(0);
        engine.diagnostics("/project/src/a.ts").unwrap();
        let before = engine.stats();

        engine.set_file(
            "/project/src/b.ts",
            "export const b: number = 1;\n".to_string(),
        );
        engine.set_file(
            "/project/src/b.ts",
            "export const b: number = 2;\n".to_string(),
        );
        let recorded = engine.stats();
        assert_eq!(recorded.pending, 1, "two edits of one file are one change");
        assert_eq!(
            recorded.reads, before.reads,
            "recording a change reads nothing"
        );
        assert_eq!(recorded.builds, before.builds);

        let a = engine.diagnostics("/project/src/a.ts").unwrap();
        assert!(a.is_empty(), "b is a number now: {:?}", messages(&a));
        let after = engine.stats();
        assert_eq!((after.pending, after.applied), (0, 1));
        assert_eq!(after.builds, before.builds + 1);
    }

    #[test]
    fn a_new_file_can_satisfy_an_import_that_was_missing() {
        let mut map = files(0);
        map.remove("/project/src/b.ts");
        let mut engine = Engine::new(map, "/project", None, r#"{"strict": true}"#).unwrap();
        let missing = engine.diagnostics("/project/src/a.ts").unwrap();
        assert!(
            messages(&missing)
                .iter()
                .any(|m| m.contains("Cannot find module"))
        );

        engine.set_file(
            "/project/src/b.ts",
            "export const b: number = 1;\n".to_string(),
        );
        let found = engine.diagnostics("/project/src/a.ts").unwrap();
        assert!(found.is_empty(), "{:?}", messages(&found));
    }

    #[test]
    fn a_file_that_is_not_in_the_project_is_an_error_not_an_empty_list() {
        let mut engine = engine(0);
        let error = engine.diagnostics("/project/src/none.ts").unwrap_err();
        assert!(error.contains("no such file"), "{error}");
    }

    #[test]
    fn a_relative_root_is_refused() {
        let error = Engine::new(BTreeMap::new(), "project", None, "{}")
            .err()
            .unwrap();
        assert!(error.contains("absolute"), "{error}");
    }

    // Writes the diagnostics of the first TSOX_WASM_DUMP_LIMIT `.ts` files of a real project, one
    // JSON line per file, so the same project run through the wasm module can be compared line
    // by line (see the Node script that does it). Ignored unless the project is named:
    //
    //   TSOX_WASM_DUMP_ROOT=/path/to/dir TSOX_WASM_DUMP_OUT=/tmp/native.jsonl \
    //     cargo test -p tsox-wasm --lib -- --ignored --nocapture dump_a_real_project
    #[test]
    #[ignore = "names a real project through TSOX_WASM_DUMP_ROOT"]
    fn dump_a_real_project() {
        use std::fmt::Write as _;
        let root = std::env::var("TSOX_WASM_DUMP_ROOT").expect("TSOX_WASM_DUMP_ROOT");
        let out = std::env::var("TSOX_WASM_DUMP_OUT").expect("TSOX_WASM_DUMP_OUT");
        let limit: usize = std::env::var("TSOX_WASM_DUMP_LIMIT")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(usize::MAX);
        let options = std::env::var("TSOX_WASM_DUMP_OPTIONS").unwrap_or_else(|_| "{}".into());
        let root = std::fs::canonicalize(root).unwrap();

        let mut all = Vec::new();
        fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
            for entry in std::fs::read_dir(dir).unwrap().flatten() {
                let path = entry.path();
                if path.is_dir() {
                    if path.file_name().is_some_and(|n| n == "node_modules") {
                        continue;
                    }
                    walk(&path, out);
                } else if std::fs::read_to_string(&path).is_ok() {
                    out.push(path);
                }
            }
        }
        walk(&root, &mut all);
        all.sort();
        let mut files = BTreeMap::new();
        for path in &all {
            let key = format!("/project/{}", path.strip_prefix(&root).unwrap().display());
            files.insert(key, std::fs::read_to_string(path).unwrap());
        }
        let targets: Vec<String> = files
            .keys()
            .filter(|k| k.ends_with(".ts") && !k.ends_with(".d.ts"))
            .take(limit)
            .cloned()
            .collect();

        let mut engine = Engine::new(files, "/project", None, &options).unwrap();
        let mut text = String::new();
        for target in &targets {
            let list = engine.diagnostics(target).unwrap();
            let rows: Vec<String> = list.iter().map(|d| d.json_row()).collect();
            writeln!(text, "{{\"f\":{target:?},\"d\":[{}]}}", rows.join(",")).unwrap();
        }
        std::fs::write(out, text).unwrap();
        println!("{} files, stats {:?}", targets.len(), engine.stats());
    }
}
