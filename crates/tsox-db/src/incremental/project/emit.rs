// Problem: emit is a second consumer of a checked project. Run beside the query layer it would
// read the files itself and could print a version of them the check never saw.
// Picked: one query per file, on the same inputs as the check, and a driver that asks it for
// each source of the graph. The check's report is read only for a file that declares a
// `const enum`, so every other file's output depends on its own text alone.
// Cost: the output is a strip of the types: no downlevel to an older `target`, no CommonJS
// from `import`, and no declaration files.

use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use tsox_emit::{EmitOptions, EmitOutput, Jsx, ModuleFormat, emit_dts, emit_js};
use tsox_model::SemanticModel;

use super::{Bundle, FileRef, IncrementalProject, ProjectInput, SccKey, check_scc, file_report};
use crate::incremental::IncrementalDb;
use crate::keys::DeclKind;
use crate::keys::ModuleKey;
use crate::module_resolution::{Json, package_json_type_is_module};
use crate::portable::{PNode, PortableDecl};
use crate::types::FileId;
use tsox_base::host::Host;
use tsox_base::stable_hash::Prim;

/// The options that change what a file prints to.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct EmitSettings {
    pub source_map: bool,
    pub jsx: Jsx,
    pub format: ModuleFormat,
    pub target: Option<String>,
    pub legacy_decorators: bool,
    pub decorator_metadata: bool,
    pub assign_class_fields: bool,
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
) -> Option<Arc<Result<String, String>>> {
    let _timer = db.metrics().time("emit_declarations");
    db.note("emit_declarations");
    let bundle = Arc::clone(project.bundle(db));
    let (id, path, text) = bundle.source_of(db, file.key(db))?;
    let name = path.to_string_lossy();
    let mut printed = emit_dts(&text, &name, &HashMap::new());
    if printed.is_err() {
        let unit = *bundle.file_scc.get(id.index() as usize)?;
        let key = SccKey::new(db, bundle.sccs[unit].key, file.env(db));
        let output = check_scc(db, project, key);
        let inferred: HashMap<String, String> = output
            .shared
            .iter()
            .filter(|(owner, _)| *owner == id)
            .flat_map(|(_, exports)| exports.decls.iter())
            .filter_map(|decl| Some((decl.name.to_string(), inferred_type(decl)?)))
            .collect();
        printed = emit_dts(&text, &name, &inferred);
    }
    Some(Arc::new(printed.map_err(|error| error.to_string())))
}

// What an annotation on the declaration would say: the variable's type, or what the function
// returns.
fn inferred_type(decl: &PortableDecl) -> Option<String> {
    let nodes = &decl.body.nodes;
    let root = nodes.get(decl.body.root as usize)?;
    match root {
        PNode::Function {
            ret,
            is_untyped: false,
            construct: false,
            ..
        } if decl.kind == DeclKind::Function => print_type(nodes, *ret, 0),
        _ if decl.kind == DeclKind::Var => print_type(nodes, decl.body.root, 0),
        _ => None,
    }
}

// A type that names nothing, as source text. `None` for anything else, including `any`: the
// checker says `any` where it gave up, and a declaration file must not copy that.
fn print_type(nodes: &[PNode], at: u32, depth: u32) -> Option<String> {
    if depth > 8 {
        return None;
    }
    let inner = |at: u32| print_type(nodes, at, depth + 1);
    Some(match nodes.get(at as usize)? {
        PNode::Prim(prim) => match prim {
            Prim::Number => "number",
            Prim::String => "string",
            Prim::Boolean => "boolean",
            Prim::Null => "null",
            Prim::Undefined => "undefined",
            Prim::Unknown => "unknown",
            Prim::Never => "never",
            Prim::Void => "void",
            Prim::BigInt => "bigint",
            Prim::NonPrimitive => "object",
            Prim::Any | Prim::Error => return None,
        }
        .to_owned(),
        PNode::StrLit(value) => format!("{value:?}"),
        PNode::NumLit(bits) => {
            let value = f64::from_bits(*bits);
            if !value.is_finite() {
                return None;
            }
            value.to_string()
        }
        PNode::BoolLit(value) => value.to_string(),
        PNode::Array(element) => {
            let element_type = inner(*element)?;
            match nodes.get(*element as usize)? {
                PNode::Union(..) => format!("({element_type})[]"),
                _ => format!("{element_type}[]"),
            }
        }
        PNode::Union(members, _) => members
            .iter()
            .map(|m| inner(*m))
            .collect::<Option<Vec<_>>>()?
            .join(" | "),
        PNode::Object { props, flags: 0 } => {
            let mut out = String::from("{ ");
            let mut written: Vec<_> = props.iter().collect();
            written.sort_by_key(|prop| prop.order.0);
            for prop in written {
                if prop.is_method || prop.modifiers != Default::default() {
                    return None;
                }
                let optional = if prop.optional { "?" } else { "" };
                let name = &*prop.name;
                let plain = name.starts_with(|c: char| c.is_alphabetic() || c == '_' || c == '$')
                    && name
                        .chars()
                        .all(|c| c.is_alphanumeric() || c == '_' || c == '$');
                let name = if plain {
                    name.to_owned()
                } else {
                    format!("{name:?}")
                };
                out.push_str(&format!("{name}{optional}: {}; ", inner(prop.ty)?));
            }
            out.push('}');
            out
        }
        _ => return None,
    })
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
                refused: Some("\"module\": \"system\" is not supported".to_owned()),
                ..EmitResult::default()
            };
        }
        let target = text("target");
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
            jsx,
            format: ModuleFormat::Esm,
            legacy_decorators: flag("experimentalDecorators") == Some(true),
            decorator_metadata: flag("emitDecoratorMetadata") == Some(true),
            assign_class_fields: !flag("useDefineForClassFields").unwrap_or(!old_target),
            target,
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
                match emit_declarations(db, self.project, file).as_deref() {
                    Some(Ok(code)) => match placed(source, &declaration_dir, &root_dir) {
                        Some(path) => result.files.push(Emitted {
                            source: source.to_path_buf(),
                            path: path.with_extension(suffix),
                            code: code.clone(),
                            map: None,
                        }),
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
