// Problem: to know what an edit can affect, an item (a function, a class, a variable, a type) needs a
// name that survives edits elsewhere in the file, and two hashes: one for what other code can see of
// it (its signature) and one for what only it can see (its body).
// Picked: a pure function of the parsed program, with no arena and no check. An item is named by
// the path of names down to it plus the count of earlier items with the same path (overloads,
// merged declarations), never by an offset. Each hash is taken over the code an AST node prints
// as, which has no comments and no spans, so a comment, a blank line or an edit above the item
// changes neither hash.
// Cost: a printed form is hashed, not the AST itself, so two programs that print alike are the
// same item. That is the point; it also means a change the printer does not show (a pure
// parenthesis) is not seen.

use oxc_ast::ast::{
    BindingPattern, Class, ClassElement, Declaration, Function, Program, PropertyKey, Statement,
    VariableDeclaration,
};
use oxc_ast_visit::Visit;
use oxc_codegen::{Codegen, Context, Gen};
use std::collections::{BTreeSet, HashMap};

use super::model::{FNV_BASIS, fnv_name};

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum ItemKind {
    Function,
    Class,
    Method,
    Property,
    Variable,
    Interface,
    TypeAlias,
    Enum,
    Namespace,
    /// A top-level expression, such as an assignment: it is checked, and can report, like a body.
    Statement,
}

/// One item of a file, named without an offset.
#[derive(Clone, Debug)]
pub struct Item {
    /// The names from the file down to the item.
    pub path: Vec<Box<str>>,
    /// The number of earlier items with this path, so overloads and merged declarations differ.
    pub ordinal: u32,
    /// The declaration's stable identity, as the project keys its declarations: the module, the
    /// kind, the name and the ordinal. An interface and a function with one name differ here.
    pub id: tsox_base::keys::DeclKey,
    pub kind: ItemKind,
    /// Written with `export`, so other files can read it.
    pub exported: bool,
    /// Where the item is in the source, as byte offsets. A position, so it is not part of the
    /// item's identity: two items that differ only here are equal.
    pub span: (u32, u32),
    /// What other code can see: parameters and return type of a function, the annotation of a
    /// variable (or its initializer when it has none), the whole of a type.
    pub signature: u64,
    /// What only the item sees: a function's body, an annotated variable's initializer.
    pub body: u64,
    /// The names of other top-level items the signature mentions (a type, a class, a constant).
    pub signature_refs: Vec<Box<str>>,
    /// The names of other top-level items the body mentions.
    pub body_refs: Vec<Box<str>>,
}

impl PartialEq for Item {
    fn eq(&self, other: &Self) -> bool {
        self.path == other.path
            && self.ordinal == other.ordinal
            && self.kind == other.kind
            && self.exported == other.exported
            && self.signature == other.signature
            && self.body == other.body
            && self.signature_refs == other.signature_refs
            && self.body_refs == other.body_refs
    }
}
impl Eq for Item {}

impl Item {
    /// `f`, `C.m`, and `f#1` for the second declaration of `f`.
    pub fn label(&self) -> String {
        let name = self.path.join(".");
        if self.ordinal == 0 {
            name
        } else {
            format!("{name}#{}", self.ordinal)
        }
    }
}

/// Every item of the program in source order, members after their class.
pub fn build(program: &Program<'_>) -> Vec<Item> {
    build_in(program, "")
}

/// The items of `program`, keyed under the module `file_name`.
pub fn build_in(program: &Program<'_>, file_name: &str) -> Vec<Item> {
    let mut tree = Tree {
        module: Some(tsox_base::keys::ModuleKey::project(file_name)),
        resolver: Some(Resolver::new(program)),
        ..Tree::default()
    };
    for statement in &program.body {
        tree.statement(statement, &[]);
    }
    // Only a name that is a top-level item or an import is an edge; a local or a global is not.
    // An import's edge leads out of the file: `impact` follows it.
    let mut top: BTreeSet<Box<str>> = tree
        .items
        .iter()
        .filter_map(|item| item.path.first().cloned())
        .collect();
    top.extend(imports(program).into_iter().map(|import| import.local));
    for item in &mut tree.items {
        let own = item.path.first().cloned();
        for refs in [&mut item.signature_refs, &mut item.body_refs] {
            refs.retain(|name| top.contains(name) && Some(name) != own.as_ref());
        }
    }
    tree.items
}

/// One name an import statement binds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Import {
    /// The name in this file.
    pub local: Box<str>,
    /// The name the other file exports it as: `default` for a default import, `*` for a
    /// namespace import.
    pub imported: Box<str>,
    /// The module text, as written.
    pub specifier: Box<str>,
}

fn imports(program: &Program<'_>) -> Vec<Import> {
    use oxc_ast::ast::ImportDeclarationSpecifier as Specifier;
    let mut found = Vec::new();
    for statement in &program.body {
        let Statement::ImportDeclaration(declaration) = statement else {
            continue;
        };
        let specifier: Box<str> = declaration.source.value.as_str().into();
        for each in declaration.specifiers.iter().flatten() {
            let (local, imported) = match each {
                Specifier::ImportSpecifier(it) => {
                    (it.local.name.as_str(), it.imported.name().as_str())
                }
                Specifier::ImportDefaultSpecifier(it) => (it.local.name.as_str(), "default"),
                Specifier::ImportNamespaceSpecifier(it) => (it.local.name.as_str(), "*"),
            };
            found.push(Import {
                local: local.into(),
                imported: imported.into(),
                specifier: specifier.clone(),
            });
        }
    }
    found
}

/// The names `source` imports, and from which module text.
pub fn imports_of_source(
    source: &str,
    file_name: &str,
) -> Result<Vec<Import>, crate::error::CheckerError> {
    let allocator = oxc_allocator::Allocator::default();
    let parsed = super::parse::parse_with_syntax_errors(&allocator, source, file_name)?;
    Ok(imports(&parsed.program))
}

/// Parses `source` and lists its items. The one entry point a front end needs.
/// The first twelve hex digits of a declaration's key: the id a reader sees for an item.
pub fn short_id(id: tsox_base::keys::DeclKey) -> String {
    format!("{:032x}", id.as_u128())[..12].to_string()
}

/// The declaration kind an item is keyed under, the same one the project uses.
fn decl_kind(kind: ItemKind) -> tsox_base::keys::DeclKind {
    use tsox_base::keys::DeclKind;
    match kind {
        ItemKind::Function => DeclKind::Function,
        ItemKind::Class => DeclKind::Class,
        ItemKind::Variable | ItemKind::Statement => DeclKind::Var,
        ItemKind::Interface => DeclKind::Interface,
        ItemKind::TypeAlias => DeclKind::Alias,
        ItemKind::Enum => DeclKind::Enum,
        ItemKind::Namespace => DeclKind::Namespace,
        ItemKind::Method => DeclKind::Function,
        ItemKind::Property => DeclKind::Var,
    }
}

pub fn items_of_source(
    source: &str,
    file_name: &str,
) -> Result<Vec<Item>, crate::error::CheckerError> {
    let allocator = oxc_allocator::Allocator::default();
    let parsed = super::parse::parse_with_syntax_errors(&allocator, source, file_name)?;
    let mut items = build_in(&parsed.program, file_name);
    // A repaired copy was parsed: its offsets go back to those of the source.
    if let Some(map) = &parsed.offsets {
        for item in &mut items {
            item.span = (
                map.to_original(item.span.0, false),
                map.to_original(item.span.1, true),
            );
        }
    }
    Ok(items)
}

// The identifier names a piece of the AST mentions, values and types alike.
#[derive(Default)]
/// The checker's view of the file's top-level bindings. A reference names a top-level item only
/// when it resolves to that binding, so a parameter that shadows an item, or a global, is not an edge.
struct Resolver {
    scoping: oxc_semantic::Scoping,
    top: std::collections::HashMap<oxc_semantic::SymbolId, Box<str>>,
}

impl Resolver {
    fn new(program: &Program<'_>) -> Self {
        let scoping = oxc_semantic::SemanticBuilder::new()
            .build(program)
            .semantic
            .into_scoping();
        let root = scoping.root_scope_id();
        // Every symbol declared at the top: a name declared twice (an interface and a function, for
        // example) has two symbols, and a reference to either must resolve to the item's name.
        let top = scoping
            .symbol_ids()
            .filter(|symbol| scoping.symbol_scope_id(*symbol) == root)
            .map(|symbol| (symbol, scoping.symbol_name(symbol).into()))
            .collect();
        Self { scoping, top }
    }

    fn top_name(&self, reference: &oxc_ast::ast::IdentifierReference<'_>) -> Option<Box<str>> {
        let id = reference.reference_id.get()?;
        let symbol = self.scoping.get_reference(id).symbol_id()?;
        self.top.get(&symbol).cloned()
    }
}

struct Names<'r> {
    set: BTreeSet<Box<str>>,
    resolver: &'r Resolver,
}

impl<'a> Visit<'a> for Names<'_> {
    fn visit_identifier_reference(&mut self, it: &oxc_ast::ast::IdentifierReference<'a>) {
        if let Some(name) = self.resolver.top_name(it) {
            self.set.insert(name);
        }
    }
}

fn merge(parts: Vec<Vec<Box<str>>>) -> Vec<Box<str>> {
    let all: BTreeSet<Box<str>> = parts.into_iter().flatten().collect();
    all.into_iter().collect()
}

#[derive(Default)]
struct Tree {
    resolver: Option<Resolver>,
    module: Option<tsox_base::keys::ModuleKey>,
    items: Vec<Item>,
    /// How many items each path has so far, for the ordinal of the next one.
    seen: HashMap<Vec<Box<str>>, u32>,
}

fn hash_of(print: impl FnOnce(&mut Codegen)) -> u64 {
    let mut codegen = Codegen::new();
    print(&mut codegen);
    fnv_name(FNV_BASIS, &codegen.into_source_text())
}

fn combine(parts: &[u64]) -> u64 {
    parts.iter().fold(FNV_BASIS, |hash, part| {
        part.to_le_bytes().iter().fold(hash, |h, byte| {
            (h ^ u64::from(*byte)).wrapping_mul(0x100_0000_01b3)
        })
    })
}

impl Tree {
    fn names_of(&self, visit: impl FnOnce(&mut Names<'_>)) -> Vec<Box<str>> {
        let resolver = self
            .resolver
            .as_ref()
            .expect("the tree is built with its resolver");
        let mut names = Names {
            set: BTreeSet::new(),
            resolver,
        };
        visit(&mut names);
        names.set.into_iter().collect()
    }

    fn push(
        &mut self,
        path: Vec<Box<str>>,
        kind: ItemKind,
        span: oxc_span::Span,
        hashes: (u64, u64),
        refs: (Vec<Box<str>>, Vec<Box<str>>),
    ) {
        let count = self.seen.entry(path.clone()).or_insert(0);
        let ordinal = *count;
        *count += 1;
        let module = self
            .module
            .unwrap_or_else(|| tsox_base::keys::ModuleKey::project(""));
        let id = tsox_base::keys::DeclKey::new(module, &path.join("."), decl_kind(kind), ordinal);
        self.items.push(Item {
            path,
            ordinal,
            id,
            kind,
            exported: false,
            span: (span.start, span.end),
            signature: hashes.0,
            body: hashes.1,
            signature_refs: refs.0,
            body_refs: refs.1,
        });
    }

    fn statement(&mut self, statement: &Statement<'_>, parent: &[Box<str>]) {
        match statement {
            Statement::ExportDeclaration(export) => {
                let before = self.items.len();
                self.declaration(&export.declaration, parent);
                for item in &mut self.items[before..] {
                    item.exported = true;
                }
            }
            Statement::ExpressionStatement(it) => {
                let path = join(parent, "<statement>");
                let hash = hash_of(|p| it.print(p, Context::empty()));
                let refs = self.names_of(|v| v.visit_expression_statement(it));
                self.push(
                    path,
                    ItemKind::Statement,
                    it.span,
                    (0, hash),
                    (Vec::new(), refs),
                );
            }
            other => {
                if let Some(declaration) = other.as_declaration() {
                    self.declaration(declaration, parent);
                }
            }
        }
    }

    fn declaration(&mut self, declaration: &Declaration<'_>, parent: &[Box<str>]) {
        match declaration {
            Declaration::FunctionDeclaration(function) => self.function(function, parent),
            Declaration::ClassDeclaration(class) => self.class(class, parent),
            Declaration::VariableDeclaration(declaration) => self.variables(declaration, parent),
            Declaration::TSInterfaceDeclaration(it) => {
                let path = join(parent, it.id.name.as_str());
                let hash = hash_of(|p| it.print(p, Context::empty()));
                let refs = self.names_of(|v| v.visit_ts_interface_declaration(it));
                self.push(
                    path,
                    ItemKind::Interface,
                    it.span,
                    (hash, 0),
                    (refs, Vec::new()),
                );
            }
            Declaration::TSTypeAliasDeclaration(it) => {
                let path = join(parent, it.id.name.as_str());
                let hash = hash_of(|p| it.print(p, Context::empty()));
                let refs = self.names_of(|v| v.visit_ts_type_alias_declaration(it));
                self.push(
                    path,
                    ItemKind::TypeAlias,
                    it.span,
                    (hash, 0),
                    (refs, Vec::new()),
                );
            }
            Declaration::TSEnumDeclaration(it) => {
                let path = join(parent, it.id.name.as_str());
                let hash = hash_of(|p| it.print(p, Context::empty()));
                let refs = self.names_of(|v| v.visit_ts_enum_declaration(it));
                self.push(path, ItemKind::Enum, it.span, (hash, 0), (refs, Vec::new()));
            }
            Declaration::TSNamespaceDeclaration(it) => {
                let path = join(parent, it.id.name.as_str());
                let hash = hash_of(|p| it.print(p, Context::empty()));
                let refs = self.names_of(|v| v.visit_ts_namespace_declaration(it));
                self.push(
                    path,
                    ItemKind::Namespace,
                    it.span,
                    (hash, 0),
                    (refs, Vec::new()),
                );
            }
            _ => {}
        }
    }

    fn function(&mut self, function: &Function<'_>, parent: &[Box<str>]) {
        let Some(id) = &function.id else { return };
        let path = join(parent, id.name.as_str());
        // The signature is what a caller sees: type parameters, parameters, return type and the
        // modifiers. A function without a return annotation folds its body in: its return type
        // is inferred from the body and nothing else records it, so a body edit has to reach
        // the readers too. This over-approximates, since a body edit that leaves the inferred
        // type alone reaches them as well.
        let body = function
            .body
            .as_ref()
            .map_or(0, |it| hash_of(|p| it.print(p, Context::empty())));
        let signature = combine(&[
            function.r#async as u64,
            function.generator as u64,
            function
                .type_parameters
                .as_ref()
                .map_or(0, |it| hash_of(|p| it.print(p, Context::empty()))),
            hash_of(|p| function.params.print(p, Context::empty())),
            function
                .return_type
                .as_ref()
                .map_or(0, |it| hash_of(|p| it.print(p, Context::empty()))),
            if function.return_type.is_none() {
                body
            } else {
                0
            },
        ]);
        let signature_refs = self.names_of(|v| {
            if let Some(it) = &function.type_parameters {
                v.visit_ts_type_parameter_declaration(it);
            }
            v.visit_formal_parameters(&function.params);
            if let Some(it) = &function.return_type {
                v.visit_ts_type_annotation(it);
            }
        });
        let body_refs = self.names_of(|v| {
            if let Some(it) = &function.body {
                v.visit_function_body(it);
            }
        });
        self.push(
            path,
            ItemKind::Function,
            function.span,
            (signature, body),
            (signature_refs, body_refs),
        );
    }

    fn class(&mut self, class: &Class<'_>, parent: &[Box<str>]) {
        let Some(id) = &class.id else { return };
        let path = join(parent, id.name.as_str());
        let heritage = combine(&[
            class
                .type_parameters
                .as_ref()
                .map_or(0, |it| hash_of(|p| it.print(p, Context::empty()))),
            class.heritage.as_ref().map_or(0, |it| {
                combine(&[
                    hash_of(|p| p.print_expression(&it.expression)),
                    it.type_arguments
                        .as_ref()
                        .map_or(0, |args| hash_of(|p| args.print(p, Context::empty()))),
                ])
            }),
            class.implements.iter().fold(0, |acc, it| {
                combine(&[acc, hash_of(|p| it.print(p, Context::empty()))])
            }),
        ]);
        let class_refs = self.names_of(|v| {
            if let Some(it) = &class.type_parameters {
                v.visit_ts_type_parameter_declaration(it);
            }
            if let Some(it) = &class.heritage {
                v.visit_expression(&it.expression);
                if let Some(args) = &it.type_arguments {
                    v.visit_ts_type_parameter_instantiation(args);
                }
            }
            for it in &class.implements {
                v.visit_ts_class_implements(it);
            }
        });
        self.push(
            path.clone(),
            ItemKind::Class,
            class.span,
            (heritage, 0),
            (class_refs, Vec::new()),
        );
        let class_at = self.items.len() - 1;
        for element in &class.body.body {
            match element {
                ClassElement::MethodDefinition(method) => {
                    let Some(name) = key_name(&method.key) else {
                        self.fold_uncovered(class_at, element);
                        continue;
                    };
                    let member = join(&path, &name);
                    let function = &method.value;
                    // As for a function: without a return annotation the body is part of the
                    // signature, because the inferred return is read from it.
                    let body = function
                        .body
                        .as_ref()
                        .map_or(0, |it| hash_of(|p| it.print(p, Context::empty())));
                    let signature = combine(&[
                        method.r#static as u64,
                        method.kind as u64,
                        method.accessibility.map_or(0, |a| a as u64 + 1),
                        function
                            .type_parameters
                            .as_ref()
                            .map_or(0, |it| hash_of(|p| it.print(p, Context::empty()))),
                        hash_of(|p| function.params.print(p, Context::empty())),
                        function
                            .return_type
                            .as_ref()
                            .map_or(0, |it| hash_of(|p| it.print(p, Context::empty()))),
                        if function.return_type.is_none() {
                            body
                        } else {
                            0
                        },
                    ]);
                    let signature_refs = self.names_of(|v| {
                        if let Some(it) = &function.type_parameters {
                            v.visit_ts_type_parameter_declaration(it);
                        }
                        v.visit_formal_parameters(&function.params);
                        if let Some(it) = &function.return_type {
                            v.visit_ts_type_annotation(it);
                        }
                    });
                    let body_refs = self.names_of(|v| {
                        if let Some(it) = &function.body {
                            v.visit_function_body(it);
                        }
                    });
                    self.push(
                        member,
                        ItemKind::Method,
                        method.span,
                        (signature, body),
                        (signature_refs, body_refs),
                    );
                }
                ClassElement::PropertyDefinition(property) => {
                    let Some(name) = key_name(&property.key) else {
                        self.fold_uncovered(class_at, element);
                        continue;
                    };
                    let member = join(&path, &name);
                    let annotation = property
                        .type_annotation
                        .as_ref()
                        .map(|it| hash_of(|p| it.print(p, Context::empty())));
                    let init = property
                        .value
                        .as_ref()
                        .map_or(0, |it| hash_of(|p| p.print_expression(it)));
                    let base = combine(&[
                        property.r#static as u64,
                        property.readonly as u64,
                        property.accessibility.map_or(0, |a| a as u64 + 1),
                    ]);
                    // Without an annotation the type comes from the initializer, so it is part of
                    // what other code sees.
                    let (signature, body) = match annotation {
                        Some(hash) => (combine(&[base, hash]), init),
                        None => (combine(&[base, init]), 0),
                    };
                    let annotation_refs = self.names_of(|v| {
                        if let Some(it) = &property.type_annotation {
                            v.visit_ts_type_annotation(it);
                        }
                    });
                    let init_refs = self.names_of(|v| {
                        if let Some(it) = &property.value {
                            v.visit_expression(it);
                        }
                    });
                    let refs = if property.type_annotation.is_some() {
                        (annotation_refs, init_refs)
                    } else {
                        (merge(vec![annotation_refs, init_refs]), Vec::new())
                    };
                    self.push(
                        member,
                        ItemKind::Property,
                        property.span,
                        (signature, body),
                        refs,
                    );
                }
                other => self.fold_uncovered(class_at, other),
            }
        }
    }

    // A member with no static name (a private name, a computed key), an auto-accessor, a static
    // block or an index signature is not an item of its own. Dropping it would let an edit to it
    // change no hash, so it is folded into the class's signature and body, which over-approximates
    // and never misses.
    fn fold_uncovered(&mut self, class_at: usize, element: &ClassElement<'_>) {
        let hash = hash_of(|p| element.print(p, Context::empty()));
        let refs = self.names_of(|v| v.visit_class_element(element));
        let class = &mut self.items[class_at];
        class.signature = combine(&[class.signature, hash]);
        class.body = combine(&[class.body, hash]);
        let signature_refs = std::mem::take(&mut class.signature_refs);
        class.signature_refs = merge(vec![signature_refs, refs.clone()]);
        let body_refs = std::mem::take(&mut class.body_refs);
        class.body_refs = merge(vec![body_refs, refs]);
    }

    fn variables(&mut self, declaration: &VariableDeclaration<'_>, parent: &[Box<str>]) {
        for declarator in &declaration.declarations {
            let BindingPattern::BindingIdentifier(id) = &declarator.id else {
                continue;
            };
            let path = join(parent, id.name.as_str());
            let annotation = declarator
                .type_annotation
                .as_ref()
                .map(|it| hash_of(|p| it.print(p, Context::empty())));
            let init = declarator
                .init
                .as_ref()
                .map_or(0, |it| hash_of(|p| p.print_expression(it)));
            let kind = declaration.kind as u64;
            let (signature, body) = match annotation {
                Some(hash) => (combine(&[kind, hash]), init),
                None => (combine(&[kind, init]), 0),
            };
            let annotation_refs = self.names_of(|v| {
                if let Some(it) = &declarator.type_annotation {
                    v.visit_ts_type_annotation(it);
                }
            });
            let init_refs = self.names_of(|v| {
                if let Some(it) = &declarator.init {
                    v.visit_expression(it);
                }
            });
            let refs = if declarator.type_annotation.is_some() {
                (annotation_refs, init_refs)
            } else {
                (merge(vec![annotation_refs, init_refs]), Vec::new())
            };
            self.push(
                path,
                ItemKind::Variable,
                declarator.span,
                (signature, body),
                refs,
            );
        }
    }
}

fn join(parent: &[Box<str>], name: &str) -> Vec<Box<str>> {
    let mut path = parent.to_vec();
    path.push(name.into());
    path
}

fn key_name(key: &PropertyKey<'_>) -> Option<String> {
    key.static_name().map(|name| name.to_string())
}

/// What an edit does to the items of one file.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Plan {
    /// New items.
    pub added: Vec<String>,
    /// Items that are gone.
    pub removed: Vec<String>,
    /// Items whose signature changed.
    pub signature_changed: Vec<String>,
    /// Items whose body changed and whose signature did not.
    pub body_changed: Vec<String>,
    /// Items that must be checked again: every changed item, and every item that reads a
    /// changed signature, and so on to a fixpoint (a changed body reaches no reader).
    pub recheck: Vec<String>,
}

/// The four passes of the incremental plan, over one file: direct edits, then propagation of
/// signature changes to the items that mention them. A removed item counts as a signature
/// change for whoever read it. Backdating (a rerun that gives the same result stops the
/// propagation) needs the checker's result digests and is not done here, so the plan is
/// an over-approximation: it may recheck an item that would not have changed.
pub fn plan(old: &[Item], new: &[Item]) -> Plan {
    // An item is identified by its path and ordinal; one lookup table per side makes the
    // comparison linear in the number of items.
    fn table(items: &[Item]) -> HashMap<(&[Box<str>], u32), usize> {
        items
            .iter()
            .enumerate()
            .map(|(at, item)| ((item.path.as_slice(), item.ordinal), at))
            .collect()
    }
    let (in_old, in_new) = (table(old), table(new));
    let mut result = Plan::default();
    let mut dirty: BTreeSet<String> = BTreeSet::new();
    // A name whose signature is no longer what readers saw.
    let mut moved: BTreeSet<Box<str>> = BTreeSet::new();
    for item in new {
        match in_old
            .get(&(item.path.as_slice(), item.ordinal))
            .map(|&at| &old[at])
        {
            None => {
                result.added.push(item.label());
                dirty.insert(item.label());
                moved.insert(item.path[0].clone());
            }
            Some(before) => {
                if before.signature != item.signature
                    || before.signature_refs != item.signature_refs
                {
                    result.signature_changed.push(item.label());
                    dirty.insert(item.label());
                    moved.insert(item.path[0].clone());
                } else if before.body != item.body || before.body_refs != item.body_refs {
                    result.body_changed.push(item.label());
                    dirty.insert(item.label());
                }
            }
        }
    }
    for item in old {
        if !in_new.contains_key(&(item.path.as_slice(), item.ordinal)) {
            result.removed.push(item.label());
            moved.insert(item.path[0].clone());
        }
    }
    // Readers of a moved name, to a fixpoint, by a worklist over the reverse reference table:
    // each name is taken once and visits only the items that mention it. A changed signature
    // also moves its own item's name for every reader of it, which is what the first pass put
    // in `moved`.
    let mut readers: HashMap<&str, Vec<usize>> = HashMap::new();
    for (at, item) in new.iter().enumerate() {
        for name in item.signature_refs.iter().chain(&item.body_refs) {
            readers.entry(name).or_default().push(at);
        }
    }
    let mut queue: Vec<Box<str>> = moved.iter().cloned().collect();
    while let Some(name) = queue.pop() {
        for &at in readers.get(&*name).into_iter().flatten() {
            let item = &new[at];
            dirty.insert(item.label());
            // An item whose own signature mentions a moved name has itself a different
            // signature for its readers.
            if item.signature_refs.iter().any(|n| *n == name) && moved.insert(item.path[0].clone())
            {
                queue.push(item.path[0].clone());
            }
        }
    }
    result.recheck = dirty.into_iter().collect();
    result
}

/// Who reads whom among the top-level items of one file, built once so that every question
/// about it is a lookup and not a scan of all items.
pub struct Readers<'a> {
    items: &'a [Item],
    /// For each top-level name, the top-level names whose items mention it, sorted.
    read_by: HashMap<&'a str, BTreeSet<&'a str>>,
}

impl<'a> Readers<'a> {
    pub fn new(items: &'a [Item]) -> Self {
        let mut read_by: HashMap<&str, BTreeSet<&str>> = HashMap::new();
        for item in items {
            let first = item.path[0].as_ref();
            for name in item.signature_refs.iter().chain(&item.body_refs) {
                if name.as_ref() != first {
                    read_by.entry(name).or_default().insert(first);
                }
            }
        }
        Self { items, read_by }
    }

    /// The top-level items `name` reads, and the items that read it, directly.
    pub fn neighbours(&self, name: &str) -> (Vec<String>, Vec<String>) {
        let mut reads = BTreeSet::new();
        for item in self.items.iter().filter(|i| i.path[0].as_ref() == name) {
            for n in item.signature_refs.iter().chain(&item.body_refs) {
                reads.insert(n.to_string());
            }
        }
        let read_by = self
            .read_by
            .get(name)
            .into_iter()
            .flatten()
            .map(|n| n.to_string())
            .collect();
        (reads.into_iter().collect(), read_by)
    }

    /// Everything that depends on `name`, directly or through other items.
    pub fn dependents(&self, name: &str) -> Vec<String> {
        let mut found: BTreeSet<&str> = BTreeSet::new();
        let mut queue = vec![name];
        while let Some(next) = queue.pop() {
            for &dependent in self.read_by.get(next).into_iter().flatten() {
                if found.insert(dependent) {
                    queue.push(dependent);
                }
            }
        }
        found.remove(name);
        found.into_iter().map(str::to_string).collect()
    }
}

/// The top-level items `name` reads, and the items that read it, directly.
pub fn neighbours(items: &[Item], name: &str) -> (Vec<String>, Vec<String>) {
    Readers::new(items).neighbours(name)
}

/// Everything that depends on `name`, directly or through other items.
pub fn dependents(items: &[Item], name: &str) -> Vec<String> {
    Readers::new(items).dependents(name)
}

/// The exports of an edited file that other files can notice: items whose signature changed,
/// that appeared, or that went, and that are exported before or after.
pub fn changed_exports(old: &[Item], new: &[Item], plan: &Plan) -> Vec<String> {
    let exported = |items: &[Item], name: &str| {
        items
            .iter()
            .any(|item| item.exported && item.path.first().map(|p| &**p) == Some(name))
    };
    let mut changed: Vec<String> = Vec::new();
    for label in plan
        .signature_changed
        .iter()
        .chain(&plan.removed)
        .chain(&plan.added)
    {
        let name = label.split(['.', '#']).next().unwrap_or(label).to_string();
        if (exported(new, &name) || exported(old, &name)) && !changed.contains(&name) {
            changed.push(name);
        }
    }
    changed
}

/// The exported top-level names among `names`: what a file hands on when those items changed,
/// so that the files importing it are impacted in turn.
pub fn exported_among(items: &[Item], names: &[String]) -> Vec<String> {
    let exported: BTreeSet<&str> = items
        .iter()
        .filter(|item| item.exported)
        .map(|item| item.path[0].as_ref())
        .collect();
    names
        .iter()
        .filter(|name| exported.contains(name.as_str()))
        .cloned()
        .collect()
}

/// The items of another file that must be checked again after an edit that changed `changed`
/// exports of the file it imports from. `imports_edited` says whether an import's module text
/// names the edited file (resolving the text is the caller's business). A namespace import reads
/// any export, so it is an over-approximation; a default import reads `default`.
pub fn impacted(
    items: &[Item],
    imports: &[Import],
    changed: &[String],
    imports_edited: impl Fn(&str) -> bool,
) -> Vec<String> {
    let readers = Readers::new(items);
    let mut seen: BTreeSet<String> = BTreeSet::new();
    let mut affected: Vec<String> = Vec::new();
    for import in imports
        .iter()
        .filter(|import| imports_edited(&import.specifier))
    {
        let hit = match &*import.imported {
            "*" => !changed.is_empty(),
            name => changed.iter().any(|c| c == name),
        };
        if !hit {
            continue;
        }
        for reader in readers.neighbours(&import.local).1 {
            for name in std::iter::once(reader.clone()).chain(readers.dependents(&reader)) {
                if seen.insert(name.clone()) {
                    affected.push(name);
                }
            }
        }
    }
    affected
}

#[cfg(test)]
mod tests {
    use super::*;
    use oxc_allocator::Allocator;

    fn imports_of(source: &str) -> Vec<Import> {
        let allocator = Allocator::default();
        let program = super::super::parse::parse(&allocator, source, "t.ts").unwrap();
        imports(&program)
    }

    #[test]
    fn an_edit_reaches_the_readers_of_a_changed_export_in_other_files() {
        // `g` is annotated: its body is not part of its signature, so a body edit to it reaches
        // no importer. (Unannotated, its inferred return would make the body part of it.)
        let old = items(
            "export function f(x: number): number { return x; }\nexport function g(x: number): number { return x; }\n",
        );
        let new = items(
            "export function f(x: string): number { return 1; }\nexport function g(x: number): number { return x + 1; }\n",
        );
        let plan = plan(&old, &new);
        let changed = changed_exports(&old, &new, &plan);
        // `f` changed its signature; `g` only its body.
        assert_eq!(changed, vec!["f".to_string()]);

        let other = "import { f, g } from './a';\nconst one = f('s');\nfunction two() { return one; }\nfunction three() { return g(1); }\nconst other = 5;\n";
        let impacted = impacted(&items(other), &imports_of(other), &changed, |s| s == "./a");
        assert_eq!(impacted, vec!["one".to_string(), "two".to_string()]);
        // Another module's names are not this edit's business.
        assert!(
            super::impacted(&items(other), &imports_of(other), &changed, |s| s == "./b").is_empty()
        );
    }

    #[test]
    fn import_forms_name_what_they_bind() {
        let found = imports_of("import d, { a as b } from './m';\nimport * as n from './m';\n");
        let pairs: Vec<(&str, &str)> = found.iter().map(|i| (&*i.local, &*i.imported)).collect();
        assert_eq!(pairs, vec![("d", "default"), ("b", "a"), ("n", "*")]);
    }

    fn items(source: &str) -> Vec<Item> {
        let allocator = Allocator::default();
        let program = super::super::parse::parse(&allocator, source, "t.ts").unwrap();
        build(&program)
    }

    const BASE: &str = "export function f(a: number): number { return a + 1; }\n\
        export const k = 1;\n\
        const typed: string = 'x';\n\
        class C { m(x: string) { return x; } p = 1; }\n\
        interface I { a: number }\n";

    #[test]
    fn a_comment_a_blank_line_and_an_edit_above_change_no_hash() {
        let base = items(BASE);
        let shifted = items(&format!(
            "// new first line\n\n/* more */\nlet above = 1;\n{BASE}"
        ));
        // The extra `above` item is the only difference.
        let without: Vec<&Item> = shifted
            .iter()
            .filter(|item| item.path[0].as_ref() != "above")
            .collect();
        assert_eq!(base.iter().collect::<Vec<_>>(), without);
    }

    #[test]
    fn a_body_edit_changes_the_body_hash_and_leaves_the_signature() {
        let before = items("function f(a: number): number { return a + 1; }");
        let after = items("function f(a: number): number { return a + 2; }");
        assert_eq!(before[0].signature, after[0].signature);
        assert_ne!(before[0].body, after[0].body);
    }

    #[test]
    fn a_parameter_or_return_edit_changes_the_signature() {
        let before = items("function f(a: number): number { return a; }");
        let params = items("function f(a: string): number { return a; }");
        let ret = items("function f(a: number): string { return a; }");
        assert_ne!(before[0].signature, params[0].signature);
        assert_ne!(before[0].signature, ret[0].signature);
    }

    #[test]
    fn an_unannotated_variable_has_its_initializer_in_the_signature() {
        let before = items("const k = 1;");
        let after = items("const k = 'one';");
        assert_ne!(before[0].signature, after[0].signature);
        let annotated_before = items("const k: number = 1;");
        let annotated_after = items("const k: number = 2;");
        assert_eq!(annotated_before[0].signature, annotated_after[0].signature);
        assert_ne!(annotated_before[0].body, annotated_after[0].body);
    }

    #[test]
    fn overloads_are_told_apart_by_ordinal_and_members_by_path() {
        let found = items(
            "function f(a: string): void;\nfunction f(a: number): void;\nfunction f(a: any) {}\nclass C { m() {} }",
        );
        let f: Vec<u32> = found
            .iter()
            .filter(|item| item.path == [Box::<str>::from("f")])
            .map(|item| item.ordinal)
            .collect();
        assert_eq!(f, vec![0, 1, 2]);
        assert!(found.iter().any(|item| item.kind == ItemKind::Method
            && item.path == [Box::<str>::from("C"), Box::<str>::from("m")]));
    }

    #[test]
    fn items_know_which_other_items_they_read() {
        let found = items(
            "type T = { a: number };\nconst k = 1;\nfunction f(x: T): number { return k; }\nfunction g() { return f({ a: 1 }); }",
        );
        let f = found.iter().find(|i| i.label() == "f").unwrap();
        assert_eq!(f.signature_refs, vec![Box::<str>::from("T")]);
        assert_eq!(f.body_refs, vec![Box::<str>::from("k")]);
        let (reads, read_by) = neighbours(&found, "f");
        assert_eq!(reads, vec!["T", "k"]);
        assert_eq!(read_by, vec!["g"]);
        assert_eq!(dependents(&found, "T"), vec!["f", "g"]);
    }

    #[test]
    fn a_body_edit_changes_the_signature_when_the_return_is_inferred() {
        let before = items("function f(x: number) { return x; }");
        let after = items("function f(x: number) { return 'a'; }");
        assert_ne!(before[0].signature, after[0].signature);
        let annotated_before = items("function f(x: number): number { return x; }");
        let annotated_after = items("function f(x: number): number { return x + 1; }");
        assert_eq!(annotated_before[0].signature, annotated_after[0].signature);
    }

    #[test]
    fn a_method_body_edit_changes_the_signature_when_its_return_is_inferred() {
        let before = items("class C { m(x: number) { return x; } }");
        let after = items("class C { m(x: number) { return 'a'; } }");
        let member = |found: &[Item]| {
            found
                .iter()
                .find(|i| i.label() == "C.m")
                .map(|i| i.signature)
                .unwrap()
        };
        assert_ne!(member(&before), member(&after));
    }

    #[test]
    fn a_body_edit_that_changes_an_inferred_return_reaches_its_readers() {
        let old = items("function f(x: number) { return x; }\nfunction g() { return f(1); }");
        let new = items("function f(x: number) { return 'a'; }\nfunction g() { return f(1); }");
        let p = plan(&old, &new);
        assert_eq!(p.signature_changed, vec!["f"]);
        assert_eq!(p.recheck, vec!["f", "g"]);
    }

    #[test]
    fn a_body_edit_rechecks_only_that_item_and_a_signature_edit_reaches_its_readers() {
        let old = items(
            "function f(x: number): number { return x; }\nfunction g() { return f(1); }\nfunction h() { return 1; }",
        );
        let body = items(
            "function f(x: number): number { return x + 1; }\nfunction g() { return f(1); }\nfunction h() { return 1; }",
        );
        let plan_body = plan(&old, &body);
        assert_eq!(plan_body.body_changed, vec!["f"]);
        assert_eq!(plan_body.recheck, vec!["f"]);

        let signature = items(
            "function f(x: string): number { return 1; }\nfunction g() { return f(1); }\nfunction h() { return 1; }",
        );
        let plan_signature = plan(&old, &signature);
        assert_eq!(plan_signature.signature_changed, vec!["f"]);
        assert_eq!(plan_signature.recheck, vec!["f", "g"]);
    }

    #[test]
    fn a_removed_item_dirties_its_readers_and_a_comment_dirties_nothing() {
        let old = items("const k = 1;\nfunction f() { return k; }\nfunction g() { return 2; }");
        let removed = items("function f() { return k; }\nfunction g() { return 2; }");
        let p = plan(&old, &removed);
        assert_eq!(p.removed, vec!["k"]);
        assert!(p.recheck.contains(&"f".to_string()));
        assert!(!p.recheck.contains(&"g".to_string()));

        let commented = items(
            "// hello\nconst k = 1;\n\nfunction f() { return k; }\nfunction g() { return 2; }",
        );
        assert_eq!(plan(&old, &commented), Plan::default());
    }

    #[test]
    fn exported_items_are_found_and_marked() {
        let found = items("export function f() {}\nexport const k = 1;\nfunction g() {}");
        let flags: Vec<(String, bool)> = found.iter().map(|i| (i.label(), i.exported)).collect();
        assert_eq!(
            flags,
            vec![("f".into(), true), ("k".into(), true), ("g".into(), false)]
        );
    }

    #[test]
    fn a_member_without_a_static_name_is_part_of_its_class() {
        let before = items("class C { #n = 1; [k] = 2; static { } m() {} }");
        let private = items("class C { #n = 2; [k] = 2; static { } m() {} }");
        let computed = items("class C { #n = 1; [k] = 3; static { } m() {} }");
        let class = |items: &[Item]| items.iter().find(|i| i.label() == "C").cloned().unwrap();
        assert_ne!(class(&before).body, class(&private).body);
        assert_ne!(class(&before).body, class(&computed).body);
        // The named method is still its own item and is not touched.
        let method = |items: &[Item]| items.iter().find(|i| i.label() == "C.m").cloned().unwrap();
        assert_eq!(method(&before), method(&private));
    }

    /// `cargo test -p tsox-checker --features inspect-analysis --release item_tree::tests::scaling -- --ignored --nocapture`
    #[test]
    #[ignore = "timing, not a check"]
    fn scaling() {
        for n in [2_000usize, 8_000, 32_000] {
            let mut old = String::new();
            let mut new = String::new();
            for i in 0..n {
                let call = if i == 0 {
                    "0".to_string()
                } else {
                    format!("f{}(1)", i - 1)
                };
                old.push_str(&format!(
                    "export function f{i}(x: number): number {{ return {call}; }}\n"
                ));
                let ty = if i == 0 { "string" } else { "number" };
                new.push_str(&format!(
                    "export function f{i}(x: {ty}): number {{ return {call}; }}\n"
                ));
            }
            let t = std::time::Instant::now();
            let (a, b) = (items(&old), items(&new));
            let built = t.elapsed();
            let t = std::time::Instant::now();
            let p = plan(&a, &b);
            let planned = t.elapsed();
            let t = std::time::Instant::now();
            let changed = changed_exports(&a, &b, &p);
            let exports = t.elapsed();
            let other = format!(
                "import {{ f0 }} from './a';\n{}",
                (0..n)
                    .map(|i| format!("export const c{i} = f0({i});\n"))
                    .collect::<String>()
            );
            let (oi, oimp) = (items(&other), {
                let allocator = Allocator::default();
                let program = super::super::parse::parse(&allocator, &other, "t.ts").unwrap();
                imports(&program)
            });
            let t = std::time::Instant::now();
            let hit = impacted(&oi, &oimp, &changed, |_| true);
            let imp = t.elapsed();
            println!(
                "n={n}: build {built:?}  plan {planned:?} ({} rechecks)  changed_exports {exports:?}  impacted {imp:?} ({} hit)",
                p.recheck.len(),
                hit.len()
            );
        }
    }

    #[test]
    fn a_reference_is_an_edge_only_when_it_resolves_to_a_top_level_item() {
        let items = items_of_source(
            "const k = 1;\nfunction f(console: number) {\n  return console + k + Math.max(1, 2);\n}\n",
            "t.ts",
        )
        .unwrap();
        let f = items
            .iter()
            .find(|item| item.path[0].as_ref() == "f")
            .unwrap();
        assert_eq!(f.body_refs, vec![Box::<str>::from("k")]);
    }

    #[test]
    fn an_interface_and_a_function_with_one_name_have_different_ids() {
        let items = items_of_source(
            "export interface Session {\n  user: string;\n}\nexport function Session(user: string): void {}\n",
            "api.ts",
        )
        .unwrap();
        assert_eq!(items.len(), 2);
        assert_ne!(items[0].id, items[1].id);
    }

    #[test]
    fn an_id_does_not_change_when_only_the_body_changes() {
        let old = items_of_source("export function f(x: number) { return x; }\n", "a.ts").unwrap();
        let new =
            items_of_source("export function f(x: number) { return x + 1; }\n", "a.ts").unwrap();
        assert_eq!(old[0].id, new[0].id);
    }
}
