// Project checking for the wasm front end, on a file map the caller supplies.
//
// The engine is the query layer the CLI and the language server use (`tsox::IncrementalProject`),
// opened over an in-memory host that stands in for the file system. `set_file` and `remove_file`
// write that map and do no checking. The next `diagnostics` call refreshes the project from the
// map: the layer reads what changed, rechecks only the units the change reaches, and answers the
// rest from its memos. A file added or removed rebuilds the module graph, since a new file can
// satisfy an import that was missing. The engine is plain Rust (no JavaScript types) so it runs
// under `cargo test`; `TsoxProject` in `lib.rs` is the thin JavaScript wrapper.

use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use tsox::{
    EmbeddedLibraries, FileOutcome, Host, HostStat, IncrementalProject, LineIndex, MemoryHost,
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

/// What the engine has done, so a caller (and a test) can see the incremental behavior.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize)]
pub struct Stats {
    /// Reads of the project's own files (not the embedded libraries).
    pub reads: usize,
    /// Module graphs built: once when the project opens, and again whenever the graph changed (a
    /// file added or removed, an import, the config).
    pub builds: usize,
    /// Units the checker ran for (a unit answered from its memo is not counted).
    pub checks: usize,
    /// Files in the current graph, libraries included; zero before the first check.
    pub files_in_graph: usize,
    /// Estimated bytes the results hold, and the budget for them.
    pub result_bytes: u64,
    pub budget_bytes: u64,
}

/// The compiler options a project has when the caller gives none: tsc's own.
pub const DEFAULT_COMPILER_OPTIONS: &str = "{}";

pub struct Engine {
    files: Arc<MemoryHost>,
    counting: Arc<Counting>,
    host: Arc<dyn Host>,
    root: PathBuf,
    tsconfig: PathBuf,
    // Opened on the first use, and dropped by every change when `cold`.
    project: Option<IncrementalProject>,
    cold: bool,
    available_memory: Option<u64>,
    // A file was added or removed since the graph was last built. The layer notices changed text
    // on its own; a new or missing file needs the graph rebuilt, which the CLI's watcher does the
    // same way.
    rescan: bool,
    // The file map changed since the last successful check. The map is the only input here (there
    // is no disk to change underneath it), so a request with nothing dirty needs no refresh and no
    // check: its answer is in the project.
    dirty: bool,
    builds: usize,
    checks: usize,
}

impl Engine {
    /// `files` maps absolute paths to text. `tsconfig` is the path of a config file inside
    /// `files`; with none, a `tsconfig.json` is made from `compiler_options_json` (the text of a
    /// `compilerOptions` object) at `<root>/tsconfig.json`.
    pub fn new(
        files: BTreeMap<String, String>,
        root: &str,
        tsconfig: Option<&str>,
        compiler_options_json: &str,
        cold: bool,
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
            project: None,
            cold,
            available_memory: None,
            rescan: false,
            dirty: true,
            builds: 0,
            checks: 0,
        })
    }

    /// Writes `text` as the file at `path`. Nothing is read or checked.
    pub fn set_file(&mut self, path: &str, text: String) {
        let path = absolute(&self.root, path);
        if !self.files.is_file(&path) {
            self.rescan = true;
        }
        self.files.set(&path, text);
        self.dirty = true;
        self.forget_if_cold();
    }

    /// Removes the file at `path`, if there is one. Nothing is read or checked.
    pub fn remove_file(&mut self, path: &str) {
        let path = absolute(&self.root, path);
        if self.files.remove(&path) {
            self.rescan = true;
        }
        self.dirty = true;
        self.forget_if_cold();
    }

    /// What the embedder can still give out, in bytes. It lowers the budget's ceiling.
    pub fn set_available_memory(&mut self, bytes: u64) {
        self.available_memory = Some(bytes);
    }

    /// The query layer's own counters since the last call: runs and time per query, where the
    /// clock is available (natively; on wasm the time reads zero and only the runs count).
    #[cfg(test)]
    pub fn take_query_metrics(&self) -> Vec<tsox::QueryMetric> {
        self.project
            .as_ref()
            .map_or_else(Vec::new, IncrementalProject::take_query_metrics)
    }

    pub fn stats(&self) -> Stats {
        let memory = self.project.as_ref().map(IncrementalProject::memory);
        Stats {
            reads: self.counting.reads.load(Ordering::Relaxed),
            builds: self.builds,
            checks: self.checks,
            files_in_graph: self
                .project
                .as_ref()
                .map_or(0, |project| project.graph().module_graph().len()),
            result_bytes: memory.as_ref().map_or(0, |m| m.result_bytes()),
            budget_bytes: memory.map_or(0, |m| m.budget(self.available_memory)),
        }
    }

    // A cold project keeps nothing from one check to the next: the next call opens it again.
    fn forget_if_cold(&mut self) {
        if self.cold {
            self.project = None;
        }
    }

    // Opens the project on first use, rebuilds it when a file came or went, then refreshes and
    // checks it. `check` reads the files that changed on its own, so a change that keeps the
    // graph costs only the units it reaches.
    fn sync(&mut self) -> Result<(), String> {
        if self.project.is_some() && !self.dirty {
            return Ok(());
        }
        let opened = self.project.is_none();
        if opened {
            let mut project =
                IncrementalProject::open_with_host(self.host.clone(), &self.tsconfig)?;
            if let Some(bytes) = self.available_memory {
                project.set_host_memory(Some(bytes));
            }
            self.project = Some(project);
            // Opening reads every file once, so there is nothing left to rescan.
            self.rescan = false;
            self.builds += 1;
        }
        let project = self.project.as_mut().expect("the project was just opened");
        if self.rescan {
            project.rebuild()?;
            self.rescan = false;
        }
        project.check()?;
        let stats = project.stats();
        self.checks += stats.units_checked;
        // A rebuild made by the check itself, or by the rescan above, is one build. The first
        // check after opening is part of the build that opened the project.
        if stats.rebuilt && !opened {
            self.builds += 1;
        }
        self.dirty = false;
        Ok(())
    }

    /// The diagnostics of one file. Brings the project up to date first if a change is pending.
    pub fn diagnostics(&mut self, path: &str) -> Result<Vec<WasmDiagnostic>, String> {
        let path = absolute(&self.root, path);
        if !self.files.is_file(&path) {
            return Err(format!("no such file in the project: {}", path.display()));
        }
        // Arms the checker's recursion guard: a wasm build has no thread to arm it, and an
        // unguarded walk of a deep expression traps instead of reporting.
        tsox::with_deep_stack(|| self.sync())?;
        let project = self
            .project
            .as_ref()
            .expect("the project is open after a sync");
        let file = project
            .file_report(&path)
            .ok_or_else(|| format!("{} is not in the project", path.display()))?;
        match &file.outcome {
            FileOutcome::Checked(list) => {
                // Read from the map, not the host: the reads counted are the checker's, not this.
                let source = self
                    .files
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
            false,
        )
        .unwrap()
    }

    fn messages(list: &[WasmDiagnostic]) -> Vec<String> {
        list.iter().map(|d| d.message().to_string()).collect()
    }

    #[test]
    fn a_project_of_one_file_sees_the_standard_library() {
        let one = |source: &str| {
            Engine::new(
                BTreeMap::from([("/project/a.ts".to_string(), source.to_string())]),
                "/project",
                None,
                r#"{"strict": true}"#,
                false,
            )
            .unwrap()
            .diagnostics("/project/a.ts")
            .unwrap()
        };
        let ok = "const n: string = 'a'.toUpperCase(); [1].map((x) => x);";
        assert!(messages(&one(ok)).is_empty());
        let bad = one("let y: string = 1;");
        assert_eq!(bad.len(), 1);
        assert!(bad[0].json_row().contains("not assignable"));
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
    fn one_build_covers_the_whole_project() {
        let mut engine = engine(200);
        engine.diagnostics("/project/src/a.ts").unwrap();
        let after_first = engine.stats();
        assert!(after_first.builds >= 1, "{after_first:?}");
        assert!(after_first.checks >= 1, "{after_first:?}");
        assert!(after_first.files_in_graph > 200, "{after_first:?}");

        // Every other file of the project is a lookup in that result: no build, no check.
        engine.diagnostics("/project/src/unrelated7.ts").unwrap();
        engine.diagnostics("/project/src/b.ts").unwrap();
        let later = engine.stats();
        assert_eq!(later.builds, after_first.builds);
        assert_eq!(later.checks, after_first.checks);
    }

    #[test]
    fn a_change_is_seen_by_the_next_request() {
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
        assert_eq!(
            recorded.reads, before.reads,
            "recording a change reads nothing"
        );
        assert_eq!(recorded.builds, before.builds);
        assert_eq!(
            recorded.checks, before.checks,
            "recording a change checks nothing"
        );

        let a = engine.diagnostics("/project/src/a.ts").unwrap();
        assert!(a.is_empty(), "b is a number now: {:?}", messages(&a));
        let after = engine.stats();
        assert_eq!(after.builds, before.builds, "a body edit rebuilds nothing");
        assert!(after.checks > before.checks, "b is checked again");
    }

    #[test]
    fn a_new_file_can_satisfy_an_import_that_was_missing() {
        let mut map = files(0);
        map.remove("/project/src/b.ts");
        let mut engine = Engine::new(map, "/project", None, r#"{"strict": true}"#, false).unwrap();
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
    fn a_removed_file_that_is_imported_is_reported_missing() {
        let mut engine = engine(0);
        assert!(!engine.diagnostics("/project/src/a.ts").unwrap().is_empty());
        engine.remove_file("/project/src/b.ts");
        let after = engine.diagnostics("/project/src/a.ts").unwrap();
        assert!(
            messages(&after)
                .iter()
                .any(|m| m.contains("Cannot find module")),
            "{:?}",
            messages(&after)
        );
    }

    #[test]
    fn a_request_with_nothing_changed_reads_and_checks_nothing() {
        let mut engine = engine(0);
        engine.diagnostics("/project/src/a.ts").unwrap();
        let settled = engine.stats();
        for file in [
            "/project/src/a.ts",
            "/project/src/b.ts",
            "/project/src/a.ts",
        ] {
            engine.diagnostics(file).unwrap();
        }
        let after = engine.stats();
        assert_eq!(after.checks, settled.checks, "nothing was checked again");
        assert_eq!(after.builds, settled.builds, "nothing was built again");
        assert_eq!(after.reads, settled.reads, "nothing was read again");
    }

    #[test]
    fn a_file_that_is_not_in_the_project_is_an_error_not_an_empty_list() {
        let mut engine = engine(0);
        let error = engine.diagnostics("/project/src/none.ts").unwrap_err();
        assert!(error.contains("no such file"), "{error}");
    }

    // Times the phases of one project over a real directory and prints the query layer's counters
    // for each phase. Natively the clock is real, so this shows where the time goes. Ignored unless
    // the project is named:
    //
    //   TSOX_WASM_DUMP_ROOT=/path/to/src TSOX_WASM_DUMP_OPTIONS='{"strict":true}' \
    //     cargo test -p tsox-wasm --lib -- --ignored --nocapture profile_a_real_project
    #[test]
    #[ignore = "names a real project through TSOX_WASM_DUMP_ROOT"]
    fn profile_a_real_project() {
        use std::time::Instant;
        let root = std::env::var("TSOX_WASM_DUMP_ROOT").expect("TSOX_WASM_DUMP_ROOT");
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
            .cloned()
            .collect();
        let print_metrics = |label: &str, engine: &Engine| {
            println!("-- {label}");
            for row in engine.take_query_metrics() {
                println!(
                    "   {:<24} {:>8} runs {:>12.1} ms",
                    row.name,
                    row.runs,
                    row.time.as_secs_f64() * 1000.0
                );
            }
        };

        let mut engine = Engine::new(files.clone(), "/project", None, &options, false).unwrap();
        let t = Instant::now();
        for target in &targets {
            engine.diagnostics(target).unwrap();
        }
        println!("first pass over {} files: {:?}", targets.len(), t.elapsed());
        print_metrics("first pass", &engine);

        let t = Instant::now();
        for target in &targets {
            engine.diagnostics(target).unwrap();
        }
        println!("second pass, nothing changed: {:?}", t.elapsed());
        print_metrics("second pass", &engine);

        let edited = &targets[0];
        let text = format!("{}\n// edit\n", files[edited]);
        let t = Instant::now();
        engine.set_file(edited, text);
        for target in &targets {
            engine.diagnostics(target).unwrap();
        }
        println!("one edit then all files: {:?}", t.elapsed());
        print_metrics("one edit", &engine);
        println!("{:?}", engine.stats());
    }

    // Phases of one project over a real directory: the graph build, the first check, and the
    // diagnostics, each with its time, the query layer's counters, and the live heap it adds and
    // the peak it reaches (the counting allocator, so this is what the phase keeps, not what the
    // wasm memory reserved). Run alone (`--exact`, one thread): the counters are process-wide.
    //
    //   TSOX_WASM_DUMP_ROOT=/path/to/package TSOX_WASM_DUMP_OPTIONS='{...}' \
    //   TSOX_WASM_PROFILE_SRC=1 cargo test -p tsox-wasm --lib -- --ignored --exact --nocapture \
    //     --test-threads=1 profile_phases_of_a_real_project
    #[test]
    #[ignore = "names a real project through TSOX_WASM_DUMP_ROOT"]
    fn profile_phases_of_a_real_project() {
        use crate::counting_alloc::{self, LIVE, PEAK};
        use std::sync::atomic::Ordering::Relaxed;
        use std::time::Instant;
        let root = std::env::var("TSOX_WASM_DUMP_ROOT").expect("TSOX_WASM_DUMP_ROOT");
        let options = std::env::var("TSOX_WASM_DUMP_OPTIONS").unwrap_or_else(|_| "{}".into());
        let src_only = std::env::var("TSOX_WASM_PROFILE_SRC").is_ok();
        let root = std::fs::canonicalize(root).unwrap();
        let mut all = Vec::new();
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
                } else if std::fs::read_to_string(&path).is_ok() {
                    out.push(path);
                }
            }
        }
        walk(&root, &mut all);
        all.sort();
        let mut files = BTreeMap::new();
        for path in &all {
            let rel = path.strip_prefix(&root).unwrap().display().to_string();
            let name = path.file_name().unwrap().to_string_lossy().to_string();
            if src_only && (!rel.starts_with("src/") || name.contains(".test.")) {
                continue;
            }
            files.insert(
                format!("/project/{rel}"),
                std::fs::read_to_string(path).unwrap(),
            );
        }
        let targets: Vec<String> = files
            .keys()
            .filter(|k| k.ends_with(".ts") || k.ends_with(".tsx"))
            .filter(|k| !k.ends_with(".d.ts"))
            .cloned()
            .collect();

        let base = counting_alloc::begin();
        let mut engine = Engine::new(files, "/project", None, &options, false).unwrap();
        println!(
            "inputs: {} targets, live {:.1} MB",
            targets.len(),
            (LIVE.load(Relaxed) - base) as f64 / 1e6
        );
        let phase = |label: &str, engine: &Engine, started: Instant, base: usize| {
            println!(
                "-- {label}: {:?}, live +{:.1} MB, peak +{:.1} MB",
                started.elapsed(),
                (LIVE.load(Relaxed) as f64 - base as f64) / 1e6,
                (PEAK.load(Relaxed) as f64 - base as f64) / 1e6,
            );
            for row in engine.take_query_metrics() {
                println!(
                    "   {:<24} {:>8} runs {:>12.1} ms",
                    row.name,
                    row.runs,
                    row.time.as_secs_f64() * 1000.0
                );
            }
        };

        // Graph build: open the layer over the same host and tsconfig, with nothing checked yet.
        let base = counting_alloc::begin();
        let started = Instant::now();
        let project =
            IncrementalProject::open_with_host(engine.host.clone(), &engine.tsconfig).unwrap();
        engine.project = Some(project);
        phase("graph build", &engine, started, base);

        // First check: the library providers, the library rounds, and every unit.
        let base = counting_alloc::begin();
        let started = Instant::now();
        engine.project.as_mut().unwrap().check().unwrap();
        phase("first check", &engine, started, base);

        // Diagnostics: the file reports and the diagnostic values for every target.
        let base = counting_alloc::begin();
        let started = Instant::now();
        let mut total = 0;
        for target in &targets {
            total += engine.diagnostics(target).unwrap().len();
        }
        phase("diagnostics", &engine, started, base);
        println!("diagnostics: {total}; stats {:?}", engine.stats());
    }

    #[test]
    fn a_relative_root_is_refused() {
        let error = Engine::new(BTreeMap::new(), "project", None, "{}", false)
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

        let mut engine = Engine::new(files, "/project", None, &options, false).unwrap();
        let mut text = String::new();
        for target in &targets {
            // A file the engine cannot check is recorded, not a panic: parity covers errors too.
            match engine.diagnostics(target) {
                Ok(list) => {
                    let rows: Vec<String> = list.iter().map(|d| d.json_row()).collect();
                    writeln!(text, "{{\"f\":{target:?},\"d\":[{}]}}", rows.join(",")).unwrap();
                }
                Err(error) => {
                    writeln!(text, "{{\"f\":{target:?},\"error\":{error:?}}}").unwrap();
                }
            }
        }
        std::fs::write(out, text).unwrap();
        println!("{} files, stats {:?}", targets.len(), engine.stats());
    }

    // A cold check is the reference: the same answers, before and after an edit, with nothing
    // kept from the check before.
    #[test]
    fn cold_and_incremental_agree() {
        let mut incremental = engine(0);
        let mut cold =
            Engine::new(files(0), "/project", None, r#"{"strict": true}"#, true).unwrap();
        for text in [None, Some("export const b: number = document.title;\n")] {
            if let Some(text) = text {
                incremental.set_file("/project/src/b.ts", text.to_string());
                cold.set_file("/project/src/b.ts", text.to_string());
            }
            for path in ["/project/src/a.ts", "/project/src/b.ts"] {
                let left = format!("{:?}", incremental.diagnostics(path).unwrap());
                let right = format!("{:?}", cold.diagnostics(path).unwrap());
                assert_eq!(left, right, "{path}");
            }
        }
        assert_eq!(
            cold.stats().builds,
            2,
            "each cold check opens the project again"
        );
    }

    // A project that starts without the DOM libraries must load them when an edit first uses
    // one of their globals.
    #[test]
    fn an_edit_that_first_uses_the_dom_loads_it() {
        let mut engine = engine(0);
        engine.diagnostics("/project/src/a.ts").unwrap();
        engine.set_file(
            "/project/src/b.ts",
            "export const b: number = 1;\nexport const t: string = document.title;\n".to_string(),
        );
        let found = engine.diagnostics("/project/src/b.ts").unwrap();
        assert!(found.is_empty(), "{:?}", messages(&found));
    }
}
