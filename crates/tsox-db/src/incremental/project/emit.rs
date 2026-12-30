// Problem: emit is a second consumer of a checked project. Run beside the query layer it would
// read the files itself and could print a version of them the check never saw.
// Picked: one query per file, on the same inputs as the check, and a driver that asks it for
// each source of the graph. The check's report is read only for a file that declares a
// `const enum`, so every other file's output depends on its own text alone.
// Cost: the output is a strip of the types: no downlevel to an older `target`, no CommonJS
// from `import`, and no declaration files.

use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use tsox_emit::{EmitOptions, EmitOutput, Jsx, emit_js};
use tsox_model::SemanticModel;

use super::{Bundle, FileRef, IncrementalProject, ProjectInput, file_report};
use crate::incremental::IncrementalDb;
use crate::keys::ModuleKey;
use crate::module_resolution::Json;
use crate::types::FileId;

/// The options that change what a file prints to.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub struct EmitSettings {
    pub source_map: bool,
    pub jsx: Jsx,
}

#[salsa::interned(debug)]
struct EmitKey<'db> {
    #[returns(copy)]
    settings: EmitSettings,
}

#[salsa::tracked(returns(clone), lru = 256)]
fn emit_file<'db>(
    db: &'db dyn IncrementalDb,
    project: ProjectInput,
    file: FileRef<'db>,
    key: EmitKey<'db>,
) -> Option<Arc<Result<EmitOutput, String>>> {
    let _timer = db.metrics().time("emit_file");
    db.note("emit_file");
    let bundle = Arc::clone(project.bundle(db));
    let (id, path, text) = bundle.source_of(db, file.key(db))?;
    let settings = key.settings(db);
    let mut options = EmitOptions {
        source_map: settings.source_map,
        jsx: settings.jsx,
        module: None,
    };
    let mut model = None;
    if text.contains("const enum") {
        if let Some(view) = file_report(db, project, file) {
            options.module = bundle.module_of(id);
            let mut facts = SemanticModel::default();
            facts.const_values = view.report.const_values.iter().cloned().collect();
            model = Some(facts);
        }
    }
    let name = path.to_string_lossy();
    Some(Arc::new(
        emit_js(&text, &name, &options, model.as_ref()).map_err(|error| error.to_string()),
    ))
}

/// One output file, to be written.
#[derive(Debug)]
pub struct Emitted {
    pub source: PathBuf,
    pub path: PathBuf,
    pub code: String,
    pub map: Option<String>,
}

#[derive(Debug, Default)]
pub struct EmitResult {
    pub files: Vec<Emitted>,
    /// Sources that could not be printed, with why.
    pub failed: Vec<(PathBuf, String)>,
}

impl IncrementalProject {
    /// The JavaScript of every source of the project, as the last `check` saw it. Call `check`
    /// first. Whether to write anything (`noEmit`, `noEmitOnError`) is the caller's decision.
    pub fn emit(&mut self) -> EmitResult {
        let config = self.config.as_ref();
        let option = |name: &str| config.and_then(|c| c.compiler_option(name));
        let jsx = match option("jsx") {
            Some(Json::String(v)) if v == "react" => Jsx::Classic,
            Some(Json::String(v)) if v == "react-jsx" => Jsx::Automatic { development: false },
            Some(Json::String(v)) if v == "react-jsxdev" => Jsx::Automatic { development: true },
            _ => Jsx::Preserve,
        };
        let settings = EmitSettings {
            source_map: matches!(option("sourceMap"), Some(Json::Bool(true))),
            jsx,
        };
        let out_dir = config.and_then(|c| c.out_dir()).map(Path::to_path_buf);
        let root_dir = config.map(|c| c.root_dir().unwrap_or(c.root()).to_path_buf());
        let bundle = self.graph();
        let mut result = EmitResult::default();
        for index in 0..bundle.module_graph().len() {
            let id = FileId::new(index as u32);
            let Some(source) = bundle.module_graph().files().path(id) else {
                continue;
            };
            if bundle.module_graph().is_dependency_declaration(id) {
                continue;
            }
            let Some(extension) = output_extension(source, jsx) else {
                continue;
            };
            let db: &dyn IncrementalDb = &self.db;
            let file = FileRef::new(db, bundle.file_key[index], self.env);
            let key = EmitKey::new(db, settings);
            let Some(output) = emit_file(db, self.project, file, key) else {
                continue;
            };
            let target = match (&out_dir, &root_dir) {
                (Some(out), Some(root)) => match source.strip_prefix(root) {
                    Ok(inside) => out.join(inside),
                    Err(_) => {
                        result.failed.push((
                            source.to_path_buf(),
                            "the file is not under rootDir".to_owned(),
                        ));
                        continue;
                    }
                },
                _ => source.to_path_buf(),
            }
            .with_extension(extension);
            match output.as_ref() {
                Ok(output) => {
                    let mut code = output.code.clone();
                    if output.map.is_some() {
                        let name = target.file_name().unwrap_or_default().to_string_lossy();
                        code.push_str(&format!("//# sourceMappingURL={name}.map\n"));
                    }
                    result.files.push(Emitted {
                        source: source.to_path_buf(),
                        path: target,
                        code,
                        map: output.map.clone(),
                    });
                }
                Err(why) => result.failed.push((source.to_path_buf(), why.clone())),
            }
        }
        result
    }
}

// `None` for a file that has no output: a declaration file, or a JavaScript file.
fn output_extension(source: &Path, jsx: Jsx) -> Option<&'static str> {
    let name = source.file_name()?.to_str()?;
    if name.ends_with(".d.ts") || name.ends_with(".d.mts") || name.ends_with(".d.cts") {
        return None;
    }
    // `a.d.css.ts` declares the types of `a.css`.
    if name.ends_with(".ts") && name.contains(".d.") {
        return None;
    }
    if source
        .components()
        .any(|c| c == Component::Normal("node_modules".as_ref()))
    {
        return None;
    }
    match source.extension()?.to_str()? {
        "ts" => Some("js"),
        "tsx" if jsx == Jsx::Preserve => Some("jsx"),
        "tsx" => Some("js"),
        "mts" => Some("mjs"),
        "cts" => Some("cjs"),
        _ => None,
    }
}

impl Bundle {
    fn source_of(&self, db: &dyn IncrementalDb, key: u64) -> Option<(FileId, PathBuf, Arc<str>)> {
        let id = FileId::new(*self.file_by_key.get(&key)?);
        let path = self.graph.files().path(id)?.to_path_buf();
        Some((id, path, self.text(db, id)?))
    }

    fn module_of(&self, id: FileId) -> Option<ModuleKey> {
        self.graph.module_key(id)
    }
}
