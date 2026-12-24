//! Cross-file soundness of the incremental plan against the project checker.
//!
//! For a real project: check it, change one exported signature in one file, check it again, and
//! require that every diagnostic that appears or disappears in another file lies in an item the
//! plan (`changed_exports` of the edited file, then `impacted` of the importer) names. Importers
//! are found through the module graph, so `.js` specifiers, index files and tsconfig paths
//! resolve as the checker resolves them. A file that only re-exports is followed: its exports
//! changed when the names it forwards did.
//!
//!   cargo run --release -p tsox-xtask --features inspect-project --bin insight-impact-soundness -- \
//!       --project DIR [--edits N] [--seed S] [--edit signature|return]
//!
//! The project is copied to a scratch directory (node_modules is linked, not copied).
//!
//! With `--features inspect-driver` the same edits are also run through the incremental driver
//! (`IncrementalProject`, one buffer edit and one `check`), and the report adds how many units
//! the driver re-ran against how many files the plan names, per edit and in total.

#[path = "common/mutate.rs"]
mod mutate;

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::{env, fs, process};

use mutate::{Kind, Rng, line_range, mutate, top};
use tsox::inspect as insight;
use tsox::{
    FileId, FileOutcome, LineIndex, ModuleGraph, ModuleResolver, ProjectConfig, check_project,
};

type Found = BTreeSet<(PathBuf, usize, String)>;

fn copy_tree(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for entry in fs::read_dir(from).unwrap().flatten() {
        let name = entry.file_name();
        let (src, dst) = (entry.path(), to.join(&name));
        if name == "node_modules" {
            #[cfg(unix)]
            let _ = std::os::unix::fs::symlink(&src, &dst);
        } else if name == ".git" {
            continue;
        } else if src.is_dir() {
            copy_tree(&src, &dst);
        } else {
            let _ = fs::copy(&src, &dst);
        }
    }
}

struct Run {
    found: Found,
    graph_files: BTreeMap<PathBuf, FileId>,
    path_of: BTreeMap<FileId, PathBuf>,
    dependents: BTreeMap<FileId, Vec<(FileId, Vec<String>)>>,
}

fn check(root: &Path) -> Option<Run> {
    let config = ProjectConfig::load(root.join("tsconfig.json")).ok()?;
    let entries = config.entry_files();
    let resolver = ModuleResolver::with_tsconfig(config.config_file());
    let graph = ModuleGraph::build(&entries, &resolver)
        .ok()?
        .with_root(config.root().to_path_buf())
        .with_config(&config);
    let report = check_project(&graph);
    let mut found = Found::new();
    let mut texts: BTreeMap<PathBuf, LineIndex> = BTreeMap::new();
    for file in &report.files {
        let FileOutcome::Checked(list) = &file.outcome else {
            continue;
        };
        for d in list {
            let path = PathBuf::from(&d.file_name);
            let Some(source) = graph.source(file.file_id) else {
                continue;
            };
            let index = texts
                .entry(path.clone())
                .or_insert_with(|| LineIndex::new(source));
            let line = index.line_col_utf8(d.start, source).0 as usize;
            found.insert((path, line, d.code.as_str().to_owned()));
        }
    }
    let mut graph_files = BTreeMap::new();
    let mut path_of = BTreeMap::new();
    let mut dependents: BTreeMap<FileId, Vec<(FileId, Vec<String>)>> = BTreeMap::new();
    for i in 0..report.files.len() {
        let id = report.files[i].file_id;
        if let Some(path) = graph.files().path(id) {
            graph_files.insert(path.to_path_buf(), id);
            path_of.insert(id, path.to_path_buf());
        }
        for edge in graph.edges(id) {
            if let Some(target) = edge.target {
                let list = dependents.entry(target).or_default();
                match list.iter_mut().find(|(who, _)| *who == id) {
                    Some((_, specs)) => specs.push(edge.specifier.clone()),
                    None => list.push((id, vec![edge.specifier.clone()])),
                }
            }
        }
    }
    // The graph borrows the scratch directory only while it lives; keep what we need.
    let _ = &graph;
    Some(Run {
        found,
        graph_files,
        path_of,
        dependents,
    })
}

fn main() {
    let (mut project, mut edits, mut seed, mut edit) = (
        PathBuf::new(),
        40usize,
        "1".to_string(),
        "signature".to_string(),
    );
    // `signature` (the default) changes an exported annotation; `return` changes the value an
    // exported function returns, which moves its inferred return type when it has no annotation.
    let mut args = env::args().skip(1);
    while let Some(flag) = args.next() {
        let value = args.next().unwrap_or_default();
        match flag.as_str() {
            "--project" => project = PathBuf::from(value),
            "--edits" => edits = value.parse().unwrap_or(edits),
            "--seed" => seed = value,
            "--edit" => edit = value,
            other => {
                eprintln!("unknown flag {other}");
                process::exit(2);
            }
        }
    }
    let scratch = env::temp_dir().join(format!("insight-impact-{}", process::id()));
    let _ = fs::remove_dir_all(&scratch);
    copy_tree(&project, &scratch);
    let scratch = fs::canonicalize(&scratch).unwrap();
    let Some(base) = check(&scratch) else {
        eprintln!("cannot check {}", project.display());
        process::exit(2);
    };
    let mut files: Vec<PathBuf> = base.graph_files.keys().cloned().collect();
    files.retain(|p| p.starts_with(&scratch) && !p.to_string_lossy().ends_with(".d.ts"));
    Rng::seeded(&seed, "files").shuffle(&mut files);

    let (mut done, mut changed_edits, mut missed, mut indirect, mut outside) = (0, 0, 0, 0, 0);
    let mut planned_files = 0usize;
    let mut importer_files = 0usize;
    #[cfg(feature = "inspect-driver")]
    let mut driver = {
        let mut project = tsox::IncrementalProject::open(&scratch.join("tsconfig.json"))
            .expect("the incremental driver opens the project");
        project.check().expect("the baseline check runs");
        DriverTotals {
            project,
            last: None,
            edits: 0,
            units: 0,
            files_planned: 0,
            driver_fewer: 0,
            plan_fewer: 0,
            same: 0,
        }
    };
    for path in files {
        if done >= edits {
            break;
        }
        let name = path.to_string_lossy().to_string();
        let Ok(source) = fs::read_to_string(&path) else {
            continue;
        };
        let Ok(old) = insight::items_of_source(&source, &name) else {
            continue;
        };
        let mut order: Vec<usize> = (0..old.len()).filter(|&i| old[i].exported).collect();
        Rng::seeded(
            &seed,
            &path
                .strip_prefix(&scratch)
                .unwrap_or(&path)
                .to_string_lossy(),
        )
        .shuffle(&mut order);
        let Some((i, edited)) = order.iter().find_map(|&i| {
            let edited = if edit == "return" {
                mutate(&source, &old[i], Kind::Return)?
            } else {
                mutate(&source, &old[i], Kind::Signature).or_else(|| widen(&source, &old[i]))?
            };
            Some((i, edited))
        }) else {
            continue;
        };
        let Ok(new) = insight::items_of_source(&edited, &name) else {
            continue;
        };
        let plan = insight::plan(&old, &new);
        let exports = insight::changed_exports(&old, &new, &plan);
        #[cfg(feature = "inspect-driver")]
        driver.edit(&path, &edited, &source);
        fs::write(&path, &edited).unwrap();
        let after = check(&scratch);
        fs::write(&path, &source).unwrap();
        let Some(after) = after else { continue };
        done += 1;
        let moved: Vec<&(PathBuf, usize, String)> = base
            .found
            .symmetric_difference(&after.found)
            .filter(|(file, _, _)| *file != path)
            .collect();
        if !moved.is_empty() {
            changed_edits += 1;
        }
        // The plan, followed across files: a file's impacted items that it exports are changed
        // exports for the files that import it.
        let mut impacted_by_file: BTreeMap<PathBuf, (Vec<insight::Item>, BTreeSet<String>)> =
            BTreeMap::new();
        let mut handed: BTreeMap<PathBuf, BTreeSet<String>> = BTreeMap::new();
        let mut queue: Vec<(PathBuf, Vec<String>)> = vec![(path.clone(), exports.clone())];
        while let Some((from, names)) = queue.pop() {
            let Some(&from_id) = base.graph_files.get(&from) else {
                continue;
            };
            for (who, specs) in base.dependents.get(&from_id).into_iter().flatten() {
                let Some(file) = base.path_of.get(who) else {
                    continue;
                };
                let Ok(text) = fs::read_to_string(file) else {
                    continue;
                };
                let fname = file.to_string_lossy().to_string();
                let entry = impacted_by_file.entry(file.clone()).or_insert_with(|| {
                    let items = insight::items_of_source(&text, &fname).unwrap_or_default();
                    (items, BTreeSet::new())
                });
                let Ok(imports) = insight::imports_of_source(&text, &fname) else {
                    continue;
                };
                let hit =
                    insight::impacted(&entry.0, &imports, &names, |s| specs.iter().any(|x| x == s));
                entry.1.extend(hit.iter().cloned());
                let out = insight::exported_among(&entry.0, &hit);
                let seen = handed.entry(file.clone()).or_default();
                let fresh: Vec<String> =
                    out.into_iter().filter(|n| seen.insert(n.clone())).collect();
                if !fresh.is_empty() {
                    queue.push((file.clone(), fresh));
                }
            }
        }
        #[cfg(feature = "inspect-driver")]
        driver.compare(
            1 + impacted_by_file
                .values()
                .filter(|(_, hit)| !hit.is_empty())
                .count(),
            !moved.is_empty(),
        );
        importer_files += impacted_by_file.len();
        planned_files += impacted_by_file
            .values()
            .filter(|(_, hit)| !hit.is_empty())
            .count();
        for (file, line, code) in moved {
            let Some((items, hit)) = impacted_by_file.get(file) else {
                indirect += 1;
                println!(
                    "INDIRECT {} sig edited {} -> {} line {line} {code}",
                    path.display(),
                    top(&old[i]),
                    file.display()
                );
                continue;
            };
            let text = fs::read_to_string(file).unwrap_or_default();
            let index = LineIndex::new(&text);
            let owner = items.iter().find(|item| {
                let (a, b) = line_range(&text, &index, item);
                a <= *line && *line <= b
            });
            match owner {
                None => outside += 1,
                Some(item) if hit.contains(&top(item)) => {}
                Some(item) => {
                    missed += 1;
                    eprintln!(
                        "  exports {exports:?} impacted {hit:?} plan sig {:?}",
                        plan.signature_changed
                    );
                    println!(
                        "MISS {} edited {} -> {} {} line {line} {code}",
                        path.display(),
                        top(&old[i]),
                        file.display(),
                        top(item)
                    );
                }
            }
        }
    }
    let _ = fs::remove_dir_all(&scratch);
    #[cfg(feature = "inspect-driver")]
    driver.print();
    println!(
        "edits {done}  changed another file {changed_edits}  importers planned/total {planned_files}/{importer_files}"
    );
    println!(
        "diagnostics outside every item {outside}  indirect (not a direct importer) {indirect}  missed {missed}"
    );
    if missed + indirect > 0 {
        process::exit(1);
    }
}

/// A second signature edit for items `mutate` finds nothing to change in: the first annotated
/// type before the body becomes `never`, which breaks nearly every reader.
fn widen(source: &str, item: &insight::Item) -> Option<String> {
    let (a, b) = (item.span.0 as usize, item.span.1 as usize);
    let text = source.get(a..b)?;
    let head_end = text
        .find(") {")
        .or_else(|| text.find("=> {"))
        .unwrap_or(text.len());
    let re = regex::Regex::new(r"\w\??:\s*([A-Za-z_][\w.]*(?:<[^<>;{}]*>)?(?:\[\])*)").unwrap();
    let m = re.captures(&text[..head_end])?.get(1)?;
    if m.as_str() == "never" {
        return None;
    }
    let mut out = String::with_capacity(source.len() + 8);
    out.push_str(&source[..a + m.start()]);
    out.push_str("never");
    out.push_str(&source[a + m.end()..]);
    Some(out)
}

#[cfg(feature = "inspect-driver")]
struct DriverTotals {
    project: tsox::IncrementalProject,
    last: Option<tsox::CheckStats>,
    edits: usize,
    units: usize,
    files_planned: usize,
    driver_fewer: usize,
    plan_fewer: usize,
    same: usize,
}

#[cfg(feature = "inspect-driver")]
impl DriverTotals {
    /// One edit through the driver as an editor does it: a buffer, then a check. The original
    /// text goes back afterwards, and its check is not counted.
    fn edit(&mut self, path: &Path, edited: &str, original: &str) {
        self.project.set_buffer(path, edited);
        self.last = self.project.check().ok().map(|_| self.project.stats());
        self.project.set_buffer(path, original);
        let _ = self.project.check();
    }

    fn compare(&mut self, planned_files: usize, _changed_elsewhere: bool) {
        let Some(stats) = self.last.take() else {
            return;
        };
        self.edits += 1;
        self.units += stats.units_checked;
        self.files_planned += planned_files;
        match stats.units_checked.cmp(&planned_files) {
            std::cmp::Ordering::Less => self.driver_fewer += 1,
            std::cmp::Ordering::Greater => self.plan_fewer += 1,
            std::cmp::Ordering::Equal => self.same += 1,
        }
    }

    fn print(&self) {
        println!(
            "driver: {} edits, units re-run {} (of the project's units), files the plan names {}; \
             driver re-ran fewer than the plan names in {}, the same in {}, more in {}",
            self.edits,
            self.units,
            self.files_planned,
            self.driver_fewer,
            self.same,
            self.plan_fewer
        );
    }
}
