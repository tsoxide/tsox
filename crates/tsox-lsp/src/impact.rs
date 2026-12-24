//! The files a function's change reaches, through the project's module graph.
//!
//! A function reaches the files that import it by name. Each of those files re-checks the names it
//! exports that are affected, and the files that import those are reached in turn. The graph gives
//! the importers and the specifiers that resolve to each file, so no path is compared as text.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::{Path, PathBuf};

use tsox::{ModuleGraph, ProjectConfig};

/// A project's module graph, built once and asked about every function in it.
pub struct Project {
    graph: ModuleGraph,
}

impl Project {
    pub fn load(config_file: &Path) -> Result<Self, String> {
        let config_path = std::fs::canonicalize(config_file).map_err(|e| e.to_string())?;
        let config = ProjectConfig::load(&config_path).map_err(|e| e.to_string())?;
        let entries = config.entry_files();
        let resolver = tsox::ModuleResolver::with_tsconfig(config.config_file());
        let graph = ModuleGraph::build(&entries, &resolver)
            .map_err(|e| e.to_string())?
            .with_root(config.root().to_path_buf())
            .with_config(&config);
        Ok(Self { graph })
    }

    /// The files a change to the top-level function `name` in `file` reaches, each with the names
    /// it must check again. Empty when `file` is not part of the project.
    pub fn reach(&self, file: &Path, name: &str) -> Vec<(PathBuf, Vec<String>)> {
        let Ok(file) = std::fs::canonicalize(file) else {
            return Vec::new();
        };
        let files = self.graph.files();
        let Some(start) = files.id(&file) else {
            return Vec::new();
        };
        let mut reached: BTreeMap<PathBuf, BTreeSet<String>> = BTreeMap::new();
        let mut seen = BTreeSet::from([start]);
        let mut queue = VecDeque::from([(start, vec![name.to_string()])]);
        while let Some((id, changed)) = queue.pop_front() {
            for &dependent in self.graph.dependents(id) {
                if seen.contains(&dependent) {
                    continue;
                }
                let Some(path) = files.path(dependent) else {
                    continue;
                };
                let Ok(source) = std::fs::read_to_string(path) else {
                    continue;
                };
                let shown = path.display().to_string();
                let (Ok(imports), Ok(items)) = (
                    tsox::inspect::imports_of_source(&source, &shown),
                    tsox::inspect::items_of_source(&source, &shown),
                ) else {
                    continue;
                };
                let edges: BTreeSet<&str> = self
                    .graph
                    .edges(dependent)
                    .iter()
                    .filter(|edge| edge.target == Some(id))
                    .map(|edge| edge.specifier.as_str())
                    .collect();
                let affected = tsox::inspect::impacted(&items, &imports, &changed, |specifier| {
                    edges.contains(specifier)
                });
                if affected.is_empty() {
                    continue;
                }
                seen.insert(dependent);
                reached
                    .entry(path.to_path_buf())
                    .or_default()
                    .extend(affected.iter().cloned());
                let next: Vec<String> = items
                    .iter()
                    .filter(|item| item.exported && affected.contains(&item.label()))
                    .map(|item| item.label())
                    .collect();
                if !next.is_empty() {
                    queue.push_back((dependent, next));
                }
            }
        }
        reached
            .into_iter()
            .map(|(path, names)| (path, names.into_iter().collect()))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_change_reaches_the_importers_and_the_importers_of_those() {
        let root = std::env::temp_dir().join(format!("tsox-impact-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(
            root.join("a.ts"),
            "export function f(x: number): number {\n  return x;\n}\n",
        )
        .unwrap();
        std::fs::write(
            root.join("b.ts"),
            "import { f } from \"./a\";\nexport function g(x: number): number {\n  return f(x);\n}\n",
        )
        .unwrap();
        std::fs::write(
            root.join("c.ts"),
            "import { g } from \"./b\";\nexport const h = g(1);\n",
        )
        .unwrap();
        let config = root.join("tsconfig.json");
        std::fs::write(
            &config,
            r#"{"compilerOptions":{"strict":true,"types":[]},"files":["a.ts","b.ts","c.ts"]}"#,
        )
        .unwrap();
        let project = Project::load(&config).unwrap();
        let reached = project.reach(&root.join("a.ts"), "f");
        let names: Vec<(String, Vec<String>)> = reached
            .iter()
            .map(|(path, names)| {
                (
                    path.file_name().unwrap().display().to_string(),
                    names.clone(),
                )
            })
            .collect();
        assert_eq!(
            names,
            vec![
                ("b.ts".to_string(), vec!["g".to_string()]),
                ("c.ts".to_string(), vec!["h".to_string()]),
            ]
        );
        let _ = std::fs::remove_dir_all(&root);
    }
}
