// Project checking for the wasm front end, on a file map the caller supplies.
//
// The engine is the incremental checker (`tsox::IncrementalProject`, the same query layer the CLI
// uses by default), opened over an in-memory host. A change (`set_file`, `remove_file`) is only
// recorded; the next `diagnostics` call applies the batch, refreshes the project and checks it.
// Only the units a change reaches are checked again; a file with an unchanged result is a lookup.
// The engine is plain Rust (no JavaScript types) so it runs under `cargo test`; `TsoxProject` in
// `lib.rs` is the thin JavaScript wrapper.

use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use tsox::{
    EmbeddedLibraries, FileOutcome, Host, HostStat, IncrementalProject, LineIndex, MemoryHost,
};

mod fast;
pub use fast::Fast;

use crate::WasmDiagnostic;

// The project's files as the checker sees them, counting how many times one is read.
pub(crate) struct Counting {
    pub(crate) inner: Arc<MemoryHost>,
    pub(crate) reads: AtomicUsize,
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
    /// Times the module graph was built: once when the project opens, and again whenever a
    /// change touched the graph (an import, a file added or removed, the config).
    pub builds: usize,
    /// Units the checker ran for (a unit answered from its memo is not counted).
    pub checks: usize,
    /// Recorded changes applied to the file map.
    pub applied: usize,
    /// Recorded changes not yet applied.
    pub pending: usize,
    /// Files in the current graph, libraries included; zero before the first check.
    pub files_in_graph: usize,
}

pub struct Incremental {
    files: Arc<MemoryHost>,
    counting: Arc<Counting>,
    host: Arc<dyn Host>,
    root: PathBuf,
    tsconfig: PathBuf,
    pending: BTreeMap<PathBuf, Option<String>>,
    project: Option<IncrementalProject>,
    // A file was added or removed since the project last rebuilt its graph. The database
    // does not see a new file on an in-memory host, so the graph is rebuilt for it.
    topology: bool,
    // Whether the last check covers the files as they are now.
    checked: bool,
    applied: usize,
    builds: usize,
    checks: usize,
}

impl Incremental {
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
            memory.set(&absolute(&root, &path), text);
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
            project: None,
            topology: false,
            checked: false,
            applied: 0,
            builds: 0,
            checks: 0,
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
            files_in_graph: self
                .project
                .as_ref()
                .map_or(0, |project| project.graph().module_graph().len()),
        }
    }

    // Writes the recorded changes into the file map. Any change makes the last check stale.
    fn apply_pending(&mut self) {
        if self.pending.is_empty() {
            return;
        }
        for (path, change) in std::mem::take(&mut self.pending) {
            let existed = self.files.is_file(&path);
            match change {
                Some(text) => {
                    if !existed {
                        self.topology = true;
                    }
                    self.files.set(&path, text);
                }
                None => {
                    if existed {
                        self.topology = true;
                    }
                    self.files.remove(&path);
                }
            }
            self.applied += 1;
        }
        self.checked = false;
    }

    // Opens the project on first use, then refreshes and checks it when a change is pending.
    // Unchanged files are looked up in the last result; only what a change reaches is checked.
    fn sync(&mut self) -> Result<(), String> {
        if self.checked {
            return Ok(());
        }
        let first = self.project.is_none();
        if first {
            let project = IncrementalProject::open_with_host(self.host.clone(), &self.tsconfig)?;
            self.project = Some(project);
            self.builds += 1;
        }
        let project = self.project.as_mut().expect("the project was just opened");
        if self.topology && !first {
            project.rebuild()?;
            self.builds += 1;
        }
        self.topology = false;
        project.refresh()?;
        project.check()?;
        let stats = project.stats();
        self.checks += stats.units_checked;
        // The first check after opening is part of the build that opened it.
        if stats.rebuilt && !first {
            self.builds += 1;
        }
        self.checked = true;
        Ok(())
    }

    /// The diagnostics of one file. Checks the project first if a change is pending.
    pub fn diagnostics(&mut self, path: &str) -> Result<Vec<WasmDiagnostic>, String> {
        let path = absolute(&self.root, path);
        self.apply_pending();
        if !self.host.is_file(&path) {
            return Err(format!("no such file in the project: {}", path.display()));
        }
        self.sync()?;
        let project = self
            .project
            .as_ref()
            .expect("the project is open after a sync");
        let file = project
            .file_report(&path)
            .ok_or_else(|| format!("{} is not in the project", path.display()))?;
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
}

// A path as the engine keys it: absolute, joined to the root when it is relative.
pub(crate) fn absolute(root: &Path, path: &str) -> PathBuf {
    let path = Path::new(path);
    if tsox::is_absolute_path(path) {
        path.to_path_buf()
    } else {
        root.join(path)
    }
}

/// The engine `TsoxProject` uses: the incremental checker, or with `fast` the cold batch check.
pub enum Engine {
    Incremental(Incremental),
    Fast(Fast),
}

impl Engine {
    pub fn new(
        files: BTreeMap<String, String>,
        root: &str,
        tsconfig: Option<&str>,
        compiler_options_json: &str,
        fast: bool,
    ) -> Result<Self, String> {
        Ok(if fast {
            Engine::Fast(Fast::new(files, root, tsconfig, compiler_options_json)?)
        } else {
            Engine::Incremental(Incremental::new(
                files,
                root,
                tsconfig,
                compiler_options_json,
            )?)
        })
    }

    pub fn set_file(&mut self, path: &str, text: String) {
        match self {
            Engine::Incremental(engine) => engine.set_file(path, text),
            Engine::Fast(engine) => engine.set_file(path, text),
        }
    }

    pub fn remove_file(&mut self, path: &str) {
        match self {
            Engine::Incremental(engine) => engine.remove_file(path),
            Engine::Fast(engine) => engine.remove_file(path),
        }
    }

    pub fn stats(&self) -> Stats {
        match self {
            Engine::Incremental(engine) => engine.stats(),
            Engine::Fast(engine) => engine.stats(),
        }
    }

    pub fn diagnostics(&mut self, path: &str) -> Result<Vec<WasmDiagnostic>, String> {
        match self {
            Engine::Incremental(engine) => engine.diagnostics(path),
            Engine::Fast(engine) => engine.diagnostics(path),
        }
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

    fn engine(extra_unrelated: usize) -> Incremental {
        Incremental::new(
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
        assert_eq!(after.builds, before.builds, "a body edit rebuilds nothing");
        assert!(after.checks > before.checks, "b is checked again");
    }

    #[test]
    fn a_new_file_can_satisfy_an_import_that_was_missing() {
        let mut map = files(0);
        map.remove("/project/src/b.ts");
        let mut engine = Incremental::new(map, "/project", None, r#"{"strict": true}"#).unwrap();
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
        let error = Incremental::new(BTreeMap::new(), "project", None, "{}")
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

        let mut engine = Incremental::new(files, "/project", None, &options).unwrap();
        let mut text = String::new();
        for target in &targets {
            let list = engine.diagnostics(target).unwrap();
            let rows: Vec<String> = list.iter().map(|d| d.json_row()).collect();
            writeln!(text, "{{\"f\":{target:?},\"d\":[{}]}}", rows.join(",")).unwrap();
        }
        std::fs::write(out, text).unwrap();
        println!("{} files, stats {:?}", targets.len(), engine.stats());
    }

    // The cold and the incremental engines must agree: `fast` is a reference, not a second
    // opinion. The sample uses a DOM global (so the DOM libraries are loaded) and a plain file
    // (so they are not needed for it), across an import.
    #[test]
    fn fast_and_incremental_agree() {
        let files: BTreeMap<String, String> = [
            (
                "/project/a.ts",
                "export const a: number = 'x';\nexport const d = document.title;\n",
            ),
            (
                "/project/b.ts",
                "import { a } from './a';\nexport const b: string = a;\n",
            ),
            (
                "/project/c.ts",
                "export const c: number = [1, 2].map((n) => n * 2)[0];\n",
            ),
        ]
        .into_iter()
        .map(|(path, text)| (path.to_string(), text.to_string()))
        .collect();
        let options = "{\"strict\": true}";
        let mut incremental = Engine::new(files.clone(), "/project", None, options, false).unwrap();
        let mut fast = Engine::new(files, "/project", None, options, true).unwrap();
        for path in ["/project/a.ts", "/project/b.ts", "/project/c.ts"] {
            let left = format!("{:?}", incremental.diagnostics(path).unwrap());
            let right = format!("{:?}", fast.diagnostics(path).unwrap());
            assert_eq!(left, right, "{path}");
        }
        assert!(!incremental.diagnostics("/project/a.ts").unwrap().is_empty());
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
