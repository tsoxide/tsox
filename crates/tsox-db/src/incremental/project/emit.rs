// Problem: emit is a second consumer of a checked project. Run beside the query layer it would
// read the files itself and could print a version of them the check never saw.
// Picked: one query per file, on the same inputs as the check, and a driver that asks it for
// each source of the graph. The check's report is read only for a file that declares a
// `const enum`, so every other file's output depends on its own text alone.
// Cost: a declaration file is printed only when every export's type is written or can be named
// exactly; there are no declaration maps.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use tsox_emit::{
    Declarations, EmitOptions, EmitOutput, Jsx, ModuleFormat, emit_dts, emit_js, module_facts,
    relocate_map,
};
use tsox_model::SemanticModel;

use super::{Bundle, FileRef, IncrementalProject, ProjectInput, SccKey, check_scc, file_report};
use crate::incremental::IncrementalDb;
use crate::keys::ModuleKey;
use crate::module_resolution::{Json, package_json_type_is_module};
use crate::types::FileId;
use tsox_base::host::Host;

#[path = "emit_types.rs"]
mod types_text;
use types_text::Printer;

/// The options that change what a file prints to.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct EmitSettings {
    pub source_map: bool,
    pub declaration_map: bool,
    pub jsx: Jsx,
    pub format: ModuleFormat,
    pub target: Option<String>,
    pub legacy_decorators: bool,
    pub decorator_metadata: bool,
    pub assign_class_fields: bool,
    pub js_extensions: bool,
}

#[salsa::interned(debug)]
struct EmitKey<'db> {
    #[returns(ref)]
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
        format: settings.format,
        target: settings.target.clone(),
        legacy_decorators: settings.legacy_decorators,
        decorator_metadata: settings.decorator_metadata,
        assign_class_fields: settings.assign_class_fields,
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

// The declarations of one file. The check is read only when the source alone is not enough.
#[salsa::tracked(returns(clone), lru = 256)]
fn emit_declarations<'db>(
    db: &'db dyn IncrementalDb,
    project: ProjectInput,
    file: FileRef<'db>,
    key: EmitKey<'db>,
) -> Option<Arc<Result<Declarations, String>>> {
    let _timer = db.metrics().time("emit_declarations");
    db.note("emit_declarations");
    let bundle = Arc::clone(project.bundle(db));
    let (id, path, text) = bundle.source_of(db, file.key(db))?;
    let name = path.to_string_lossy();
    let maps = key.settings(db).declaration_map;
    let mut printed = emit_dts(&text, &name, &HashMap::new(), maps);
    if printed.is_err() {
        let unit = *bundle.file_scc.get(id.index() as usize)?;
        let scc = SccKey::new(db, bundle.sccs[unit].key, file.env(db));
        let output = check_scc(db, project, scc);
        // An enum member's type reads as its value here, so check whether the enum is in scope.
        let enums = bundle.sccs[unit]
            .dependencies
            .iter()
            .chain([&unit])
            .flat_map(|&u| bundle.graph.sccs()[u].iter().copied())
            .filter(|&member| !bundle.graph.is_dependency_declaration(member))
            .filter_map(|member| bundle.text(db, member))
            .any(|source| source.contains("enum "));
        let printer = Printer {
            db,
            bundle: &bundle,
            file: id,
            extensions: key.settings(db).js_extensions,
            enums,
            facts: RefCell::default(),
        };
        let inferred: HashMap<String, String> = output
            .shared
            .iter()
            .filter(|(owner, _)| *owner == id)
            .flat_map(|(_, exports)| exports.decls.iter())
            .filter_map(|decl| Some((decl.name.to_string(), printer.inferred(decl)?)))
            .collect();
        let mut inferred = inferred;
        if let Some(view) = file_report(db, project, file) {
            let here = module_facts(&text, &name);
            for (binding, ty) in &view.report.enum_typed {
                // Only what the file itself can name. An enum imported from elsewhere reads
                // as its values' type here, so that one is not repeated either.
                let lost = enums && !here.imports.is_empty() && !here.declared.contains(ty);
                if !lost && writable(ty, &here.declared) {
                    inferred
                        .entry(binding.clone())
                        .or_insert_with(|| ty.clone());
                }
            }
        }
        printed = emit_dts(&text, &name, &inferred, maps);
    }
    Some(Arc::new(printed.map_err(|error| error.to_string())))
}

// Whether a type as the checker prints it can stand in this file: every name in it is a
// keyword, a standard type, the file's own declaration or the name of a property or parameter.
// `any` marks where the checker gave up, and `...` marks where the text was cut short.
fn writable(ty: &str, declared: &HashSet<String>) -> bool {
    const KNOWN: &[&str] = &[
        "number",
        "string",
        "boolean",
        "bigint",
        "symbol",
        "object",
        "void",
        "null",
        "undefined",
        "never",
        "true",
        "false",
        "readonly",
        "new",
        "typeof",
        "Array",
        "ReadonlyArray",
        "Promise",
        "Date",
        "RegExp",
        "Error",
        "Map",
        "Set",
    ];
    let mut chars = ty.char_indices().peekable();
    while let Some((at, c)) = chars.next() {
        if c == '"' || c == '\'' {
            let mut escaped = false;
            for (_, next) in chars.by_ref() {
                if next == c && !escaped {
                    break;
                }
                escaped = next == '\\' && !escaped;
            }
        } else if c == '<' && ty[at..].starts_with("<error") {
            return false;
        } else if c.is_alphabetic() || c == '_' || c == '$' {
            let mut end = at + c.len_utf8();
            while let Some(&(next_at, next)) = chars.peek() {
                if !(next.is_alphanumeric() || next == '_' || next == '$') {
                    break;
                }
                end = next_at + next.len_utf8();
                chars.next();
            }
            let word = &ty[at..end];
            let rest = ty[end..].trim_start();
            let member = rest.starts_with(':') || rest.starts_with("?:");
            if !member && !KNOWN.contains(&word) && !declared.contains(word) {
                return false;
            }
        }
    }
    !ty.contains("{}") && (!ty.contains("...") || ty.contains("...args"))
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
    /// Set when the configuration asks for something emit cannot do; there are then no files.
    pub refused: Option<String>,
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
        let flag = |name: &str| match option(name) {
            Some(Json::Bool(value)) => Some(*value),
            _ => None,
        };
        let text = |name: &str| match option(name) {
            Some(Json::String(value)) => Some(value.to_ascii_lowercase()),
            _ => None,
        };
        let text_raw = |name: &str| match option(name) {
            Some(Json::String(value)) => Some(value.clone()),
            _ => None,
        };
        let module = text("module").unwrap_or_default();
        if module == "system" {
            return EmitResult {
                refused: Some("\"module\": \"system\" is deprecated and not supported".to_owned()),
                ..EmitResult::default()
            };
        }
        let target = text("target");
        if matches!(target.as_deref(), Some("es3" | "es5")) {
            return EmitResult {
                refused: Some("\"target\": \"es5\" is deprecated and not supported".to_owned()),
                ..EmitResult::default()
            };
        }
        // Class fields are defined, as the language does, from ES2022 on.
        let old_target = matches!(
            target.as_deref(),
            Some(
                "es3"
                    | "es5"
                    | "es6"
                    | "es2015"
                    | "es2016"
                    | "es2017"
                    | "es2018"
                    | "es2019"
                    | "es2020"
                    | "es2021"
            )
        );
        let settings = EmitSettings {
            source_map: flag("sourceMap") == Some(true),
            declaration_map: flag("declarationMap") == Some(true),
            jsx,
            format: ModuleFormat::Esm,
            legacy_decorators: flag("experimentalDecorators") == Some(true),
            decorator_metadata: flag("emitDecoratorMetadata") == Some(true),
            assign_class_fields: !flag("useDefineForClassFields").unwrap_or(!old_target),
            target,
            js_extensions: matches!(module.as_str(), "node16" | "node18" | "node20" | "nodenext"),
        };
        let out_dir = config.and_then(|c| c.out_dir()).map(Path::to_path_buf);
        let declarations = flag("declaration") == Some(true) || flag("composite") == Some(true);
        let only_declarations = declarations && flag("emitDeclarationOnly") == Some(true);
        let declaration_dir = text_raw("declarationDir")
            .zip(config.map(|c| c.root()))
            .map(|(dir, root)| root.join(dir))
            .or_else(|| out_dir.clone());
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
            if declarations {
                let suffix = match source.extension().and_then(|e| e.to_str()) {
                    Some("mts") => "d.mts",
                    Some("cts") => "d.cts",
                    _ => "d.ts",
                };
                let key = EmitKey::new(db, settings.clone());
                match emit_declarations(db, self.project, file, key).as_deref() {
                    Some(Ok(output)) => match placed(source, &declaration_dir, &root_dir) {
                        Some(path) => {
                            let path = path.with_extension(suffix);
                            let mut code = output.code.clone();
                            if output.map.is_some() {
                                let name = path.file_name().unwrap_or_default().to_string_lossy();
                                code.push_str(&format!(
                                    "//# sourceMappingURL={name}.map
"
                                ));
                            }
                            let path_of_map = path.clone();
                            result.files.push(Emitted {
                                source: source.to_path_buf(),
                                path,
                                code,
                                map: relocated(output.map.as_deref(), source, &path_of_map),
                            });
                        }
                        None => result.failed.push(outside_root(source)),
                    },
                    Some(Err(why)) => result.failed.push((source.to_path_buf(), why.clone())),
                    None => {}
                }
            }
            if only_declarations {
                continue;
            }
            let key = EmitKey::new(
                db,
                EmitSettings {
                    format: module_format(&*self.host, &module, source),
                    ..settings.clone()
                },
            );
            let Some(output) = emit_file(db, self.project, file, key) else {
                continue;
            };
            let Some(target) = placed(source, &out_dir, &root_dir) else {
                result.failed.push(outside_root(source));
                continue;
            };
            let target = target.with_extension(extension);
            match output.as_ref() {
                Ok(output) => {
                    let mut code = output.code.clone();
                    if output.map.is_some() {
                        let name = target.file_name().unwrap_or_default().to_string_lossy();
                        code.push_str(&format!("//# sourceMappingURL={name}.map\n"));
                    }
                    result.files.push(Emitted {
                        source: source.to_path_buf(),
                        map: relocated(output.map.as_deref(), source, &target),
                        path: target,
                        code,
                    });
                }
                Err(why) => result.failed.push((source.to_path_buf(), why.clone())),
            }
        }
        result
    }
}

// The map with its source named relative to the output it sits beside.
fn relocated(map: Option<&str>, source: &Path, output: &Path) -> Option<String> {
    let map = map?;
    let from: Vec<_> = output.parent()?.components().collect();
    let to: Vec<_> = source.components().collect();
    let shared = from.iter().zip(&to).take_while(|(a, b)| a == b).count();
    let mut parts = vec!["..".to_owned(); from.len() - shared];
    parts.extend(
        to[shared..]
            .iter()
            .map(|part| part.as_os_str().to_string_lossy().into_owned()),
    );
    relocate_map(map, &parts.join("/"))
}

// Where a source's output goes before its extension changes: beside it, or at the same place
// under `dir`.
fn placed(source: &Path, dir: &Option<PathBuf>, root: &Option<PathBuf>) -> Option<PathBuf> {
    match (dir, root) {
        (Some(dir), Some(root)) => Some(dir.join(source.strip_prefix(root).ok()?)),
        _ => Some(source.to_path_buf()),
    }
}

fn outside_root(source: &Path) -> (PathBuf, String) {
    (
        source.to_path_buf(),
        "the file is not under rootDir".to_owned(),
    )
}

// The format one file is printed in. Under `node16` and `nodenext` it follows the extension,
// and for `.ts` the nearest `package.json`, as Node does when it loads the output.
fn module_format(host: &dyn Host, module: &str, source: &Path) -> ModuleFormat {
    match source.extension().and_then(|e| e.to_str()) {
        Some("cts") => return ModuleFormat::CommonJs,
        Some("mts") => return ModuleFormat::Esm,
        _ => {}
    }
    match module {
        "commonjs" => ModuleFormat::CommonJs,
        "amd" => ModuleFormat::Amd,
        "umd" => ModuleFormat::Umd,
        "node16" | "node18" | "node20" | "nodenext" => {
            let manifest = source
                .ancestors()
                .skip(1)
                .find_map(|dir| host.read_to_string(&dir.join("package.json")).ok());
            if manifest.is_some_and(|text| package_json_type_is_module(&text)) {
                ModuleFormat::Esm
            } else {
                ModuleFormat::CommonJs
            }
        }
        _ => ModuleFormat::Esm,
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
