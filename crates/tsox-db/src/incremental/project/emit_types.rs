// Problem: a declaration file has to write the checker's inferred types as source, and a type
// that names a declaration must name it in a way that means the same thing from that file.
// Picked: find the file a declaration key belongs to, then name it bare when that file is the
// one being printed, imports the name from there, or declares it globally, and as
// `import("...").Name` when another module exports it, as `tsc` does.
// Cost: whatever cannot be named that way is refused, and the file gets no declarations.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Component, Path};

use tsox_base::stable_hash::Prim;
use tsox_emit::{ModuleFacts, module_facts};

use super::Bundle;
use crate::incremental::IncrementalDb;
use crate::keys::{DeclKey, DeclKind};
use crate::portable::{PNode, PortableDecl};
use crate::types::FileId;

const STANDARD: &[&str] = &[
    "Array",
    "Date",
    "Error",
    "Map",
    "Promise",
    "ReadonlyArray",
    "ReadonlyMap",
    "ReadonlySet",
    "RegExp",
    "Set",
    "WeakMap",
    "WeakSet",
];

pub(super) struct Printer<'a> {
    pub db: &'a dyn IncrementalDb,
    pub bundle: &'a Bundle,
    pub file: FileId,
    /// `node16` and `nodenext` need the extension in a relative specifier.
    pub extensions: bool,
    /// An enum is in scope, so a plain `number` or `string` may stand for one.
    pub enums: bool,
    pub facts: RefCell<HashMap<FileId, std::rc::Rc<ModuleFacts>>>,
}

impl Printer<'_> {
    /// What an annotation on the declaration would say: the variable's type, or what the
    /// function returns.
    pub(super) fn inferred(&self, decl: &PortableDecl) -> Option<String> {
        let nodes = &decl.body.nodes;
        match nodes.get(decl.body.root as usize)? {
            PNode::Function {
                ret,
                is_untyped: false,
                construct: false,
                ..
            } if decl.kind == DeclKind::Function => self.print(nodes, *ret, 0),
            _ if decl.kind == DeclKind::Var => self.print(nodes, decl.body.root, 0),
            _ => None,
        }
    }

    // `None` for anything that cannot be written exactly, including `any`: the checker writes
    // `any` where it gave up, and a declaration file must not copy that.
    fn print(&self, nodes: &[PNode], at: u32, depth: u32) -> Option<String> {
        if depth > 8 {
            return None;
        }
        let inner = |at: u32| self.print(nodes, at, depth + 1);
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
            // An enum's value reads as its literal in the exported form.
            PNode::StrLit(_) | PNode::NumLit(_) if self.enums => return None,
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
            PNode::Union(members, written) => {
                let mut texts = members
                    .iter()
                    .map(|m| inner(*m))
                    .collect::<Option<Vec<_>>>()?;
                // As the source wrote them, where that was recorded.
                if written.0.len() == texts.len() {
                    let ordered: Option<Vec<_>> = written
                        .0
                        .iter()
                        .map(|&at| texts.get(at as usize).cloned())
                        .collect();
                    texts = ordered.unwrap_or(texts);
                }
                texts.join(" | ")
            }
            PNode::Object { props, flags: 0 } => {
                let mut written: Vec<_> = props.iter().collect();
                written.sort_by_key(|prop| prop.order.0);
                let mut out = String::from("{ ");
                for prop in written {
                    if prop.is_method || prop.modifiers != Default::default() {
                        return None;
                    }
                    let name = &*prop.name;
                    let plain = name
                        .starts_with(|c: char| c.is_alphabetic() || c == '_' || c == '$')
                        && name
                            .chars()
                            .all(|c| c.is_alphanumeric() || c == '_' || c == '$');
                    let name = if plain {
                        name.to_owned()
                    } else {
                        format!("{name:?}")
                    };
                    let optional = if prop.optional { "?" } else { "" };
                    out.push_str(&format!("{name}{optional}: {}; ", inner(prop.ty)?));
                }
                out.push('}');
                out
            }
            PNode::DeclRef { key, name } => self.name(*key, name)?,
            PNode::App {
                key, name, args, ..
            } => {
                let head = self.name(*key, name)?;
                let args = args.iter().map(|a| inner(*a)).collect::<Option<Vec<_>>>()?;
                format!("{head}<{}>", args.join(", "))
            }
            _ => return None,
        })
    }

    // The files that declare `name` as a type under `key`.
    fn owner(&self, key: DeclKey, name: &str) -> Option<FileId> {
        let graph = &self.bundle.graph;
        let kinds = [
            DeclKind::Interface,
            DeclKind::Class,
            DeclKind::Alias,
            DeclKind::Enum,
        ];
        (0..graph.len())
            .map(|index| FileId::new(index as u32))
            .find(|id| {
                graph.module_key(*id).is_some_and(|module| {
                    kinds
                        .iter()
                        .any(|kind| DeclKey::new(module, name, *kind, 0) == key)
                })
            })
    }

    fn facts_of(&self, id: FileId) -> Option<std::rc::Rc<ModuleFacts>> {
        if let Some(found) = self.facts.borrow().get(&id) {
            return Some(found.clone());
        }
        let path = self.bundle.graph.files().path(id)?.to_string_lossy();
        let text = self.bundle.text(self.db, id)?;
        let facts = std::rc::Rc::new(module_facts(&text, &path));
        self.facts.borrow_mut().insert(id, facts.clone());
        Some(facts)
    }

    // A standard library type whose key is the library's own: bare, unless anything in the
    // project declares the same name.
    fn standard_global(&self, name: &str) -> Option<String> {
        if !STANDARD.contains(&name) {
            return None;
        }
        let graph = &self.bundle.graph;
        let taken = (0..graph.len())
            .map(|index| FileId::new(index as u32))
            .filter(|id| !graph.is_dependency_declaration(*id))
            .filter_map(|id| self.facts_of(id))
            .any(|facts| facts.declared.contains(name));
        (!taken).then(|| name.to_owned())
    }

    fn name(&self, key: DeclKey, name: &str) -> Option<String> {
        // The standard library's own types are global unless the file hides one.
        if key == DeclKey::builtin(name) {
            let hidden = self.facts_of(self.file)?.declared.contains(name);
            return (!hidden).then(|| name.to_owned());
        }
        let Some(owner) = self.owner(key, name) else {
            return self.standard_global(name);
        };
        if owner == self.file {
            return Some(name.to_owned());
        }
        let here = self.facts_of(self.file)?;
        if let Some(specifier) = here.imports.get(name) {
            let imports_it = self
                .bundle
                .graph
                .edges(self.file)
                .iter()
                .any(|e| e.specifier == *specifier && e.target == Some(owner));
            if imports_it {
                return Some(name.to_owned());
            }
        }
        let there = self.facts_of(owner)?;
        if !there.is_module {
            return (!here.declared.contains(name)).then(|| name.to_owned());
        }
        if !there.exported.contains(name) {
            return None;
        }
        let files = self.bundle.graph.files();
        let specifier = relative(files.path(self.file)?, files.path(owner)?, self.extensions)?;
        Some(format!("import({specifier:?}).{name}"))
    }
}

// The specifier that reaches `to` from `from`. `None` for a package's file, whose name is
// the package's business.
fn relative(from: &Path, to: &Path, extensions: bool) -> Option<String> {
    let installed = |p: &Path| {
        p.components()
            .any(|c| c == Component::Normal("node_modules".as_ref()))
    };
    if installed(to) {
        return None;
    }
    let from: Vec<_> = from.parent()?.components().collect();
    let target: Vec<_> = to.parent()?.components().collect();
    let shared = from.iter().zip(&target).take_while(|(a, b)| a == b).count();
    let mut parts: Vec<String> = vec!["..".to_owned(); from.len() - shared];
    if parts.is_empty() {
        parts.push(".".to_owned());
    }
    for part in &target[shared..] {
        parts.push(part.as_os_str().to_str()?.to_owned());
    }
    let file = to.file_name()?.to_str()?;
    let (stem, js) = [
        (".d.ts", ".js"),
        (".d.mts", ".mjs"),
        (".d.cts", ".cjs"),
        (".tsx", ".js"),
        (".ts", ".js"),
        (".mts", ".mjs"),
        (".cts", ".cjs"),
    ]
    .iter()
    .find_map(|(end, js)| Some((file.strip_suffix(end)?, *js)))?;
    // `.mjs` and `.cjs` cannot be left off.
    if extensions || js != ".js" {
        parts.push(format!("{stem}{js}"));
    } else {
        parts.push(stem.to_owned());
    }
    Some(parts.join("/"))
}
