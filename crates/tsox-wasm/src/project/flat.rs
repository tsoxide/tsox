// The cold engine: the whole project is read, built and checked once, as one batch, the way the
// CLI's `--fast` checks it. Nothing is kept between calls except the file map; a change makes the
// next `diagnostics` call rebuild everything. It is the reference the incremental engine agrees
// with, and it is what `fast: true` selects in `TsoxProject`.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use tsox::{
    EmbeddedLibraries, FileOutcome, Host, LineIndex, MemoryHost, ModuleGraph, ModuleResolver,
    ProjectConfig, StandardLibrarySet, check_project, project_needs_dom_libraries,
};

use super::{Counting, Stats, absolute};
use crate::WasmDiagnostic;

struct Built {
    graph: ModuleGraph,
    report: tsox::ProjectReport,
}

pub struct Flat {
    files: Arc<MemoryHost>,
    counting: Arc<Counting>,
    host: Arc<dyn Host>,
    root: PathBuf,
    tsconfig: PathBuf,
    pending: BTreeMap<PathBuf, Option<String>>,
    // Every file of the map, so a build can start from all of them.
    known: BTreeSet<PathBuf>,
    entries: Vec<PathBuf>,
    built: Option<Built>,
    builds: usize,
    checks: usize,
    applied: usize,
}

impl Flat {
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
        let mut known = BTreeSet::new();
        for (path, text) in files {
            let path = absolute(&root, &path);
            memory.set(&path, text);
            known.insert(path);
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
            known,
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
                Some(text) => {
                    self.files.set(&path, text);
                    self.known.insert(path);
                }
                None => {
                    self.files.remove(&path);
                    self.known.remove(&path);
                    self.entries.retain(|entry| entry != &path);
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
            // One build covers every source file of the project, so the next file asked for is a
            // lookup, not another build of the whole graph.
            let sources: Vec<PathBuf> = self
                .known
                .iter()
                .filter(|p| is_source(p))
                .cloned()
                .collect();
            for entry in sources.into_iter().chain(std::iter::once(path.clone())) {
                if !self.entries.contains(&entry) {
                    self.entries.push(entry);
                }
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
// A file the checker checks as a source (declaration files included, as tsc checks them).
fn is_source(path: &Path) -> bool {
    path.extension()
        .is_some_and(|ext| matches!(ext.to_str(), Some("ts" | "tsx" | "mts" | "cts")))
}
