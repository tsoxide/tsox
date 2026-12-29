// Step 6b: binding the names an `import` declaration brings in.
//
// Runs at the start of the declare pass, before the file's own declarations, so every
// later phase sees an imported name as it sees a local one: a type name resolves in the
// namespace, a value name has a type under its symbol. A specifier the project does not
// know, or a name the module does not export, binds nothing and the name stays unknown.
//
// Problem: that silence also hid a typo. `import { Usr } from "./a"` bound nothing and
// reported nothing, so a broken import looked clean.
// Picked: report only what is certain. A relative specifier no file answers is TS2307.
// A name missing from a module whose export list is complete is TS2305 (TS1192 for a
// default). Against a list that left something out (a class, `export *`, an inferred
// value) the name may be one we dropped, so nothing is reported.
// A package specifier ("react") is reported only when the source says it is certainly
// missing (the project driver does, when no configuration could be hiding it), and a name
// missing from a partial module is still silent.

use crate::namespace::Parked;
use oxc_semantic::Scoping;
use oxc_span::{GetSpan, Span};

use crate::diagnostic_messages::messages;
use oxc_ast::ast::{
    Declaration, ImportDeclaration, ImportDeclarationSpecifier, ImportExpression,
    ImportOrExportKind, ModuleExportName, Program, Statement, TSImportType, TSModuleReference,
    TSTypeQuery, TSTypeQueryExprName,
};
use oxc_ast_visit::{Visit, walk};

use crate::keys::{DeclKey, DeclKind};
use crate::portable::{DeclProvider, GlobalNamespace, ImportSource, ModuleExports};
use crate::types::{ObjectType, PropertyEntry, Type};

use super::context::CheckContext;

pub(super) fn bind_imports<'ast>(
    program: &'ast Program<'ast>,
    scoping: &Scoping,
    ctx: &mut CheckContext<'ast, '_>,
) {
    let Some(source) = ctx.imports else {
        report_standalone_imports(program, ctx);
        // A standalone check has no project graph, so no `JSX.IntrinsicElements` is in
        // scope unless the file itself declares one. tsc, checking the same file alone,
        // reports TS7026 on intrinsic tags in that situation, so mirror it: set the flag
        // the JSX element check reads, unless the file's own declarations provide it.
        // `bind_project_globals` does this for the project path; standalone never reached
        // it, so the flag stayed false and TS7026 was never emitted (1143 gap lines).
        ctx.jsx_intrinsics_absent = !source_declares_jsx_intrinsics(program);
        return;
    };
    report_reference_directives(program.source_text, source, ctx);
    bind_project_globals(program, scoping, ctx, source);
    bind_import_types(program, ctx, source);
    // UMD aliases are global names for script consumers. An external module is isolated
    // unless the compiler option allowUmdGlobalAccess is enabled (not modelled here), so
    // do not inject those globals into files that already have import/export syntax.
    let is_external_module = program.body.iter().any(|statement| {
        matches!(
            statement,
            Statement::ImportDeclaration(_)
                | Statement::ExportDeclaration(_)
                | Statement::ExportNamedDeclaration(_)
                | Statement::ExportDefaultDeclaration(_)
                | Statement::ExportAllDeclaration(_)
                | Statement::ExportFromDeclaration(_)
                | Statement::TSExportAssignment(_)
                | Statement::TSNamespaceExportDeclaration(_)
                | Statement::TSImportEqualsDeclaration(_)
        )
    });
    if !is_external_module
        && !(ctx.option(crate::check_options::OptionField::ModuleDetectionForce)
            && !program.source_type.is_typescript_definition())
    {
        for global in source.global_namespaces() {
            bind_global_namespace(ctx, source, &global);
        }
    }
    for stmt in &program.body {
        match stmt {
            Statement::ImportDeclaration(decl) => {
                report_missing_module(
                    source,
                    decl.source.value.as_str(),
                    decl.source.span,
                    decl.specifiers.is_none(),
                    ctx,
                );
                bind_declaration(decl, source, ctx);
            }
            Statement::ExportFromDeclaration(from) => {
                let specifier = from.source.value.as_str();
                report_missing_module(source, specifier, from.source.span, false, ctx);
                for spec in &from.specifiers {
                    let name = module_export_name(&spec.local);
                    report_missing_name(source, specifier, &name, spec.local.span(), ctx);
                }
            }
            Statement::ExportAllDeclaration(all) => {
                report_missing_module(
                    source,
                    all.source.value.as_str(),
                    all.source.span,
                    false,
                    ctx,
                );
            }
            // `import x = require(\"./a\")` is `import * as x` for a module with named
            // exports; for one that uses `export =` the list is partial and `x` stays
            // unbound.
            Statement::TSImportEqualsDeclaration(decl) => {
                if let TSModuleReference::ExternalModuleReference(reference) =
                    &decl.module_reference
                {
                    let specifier = reference.expression.value.as_str();
                    report_missing_module(source, specifier, reference.expression.span, false, ctx);
                    // A module that says `export = x` is that one thing; any other is the
                    // object of its named exports.
                    let whole = source.export_keys(specifier, "export=");
                    if !whole.is_empty() {
                        for key in whole {
                            bind_key(
                                ctx,
                                source,
                                key,
                                &decl.id,
                                decl.import_kind == ImportOrExportKind::Type,
                            );
                        }
                    } else if decl.import_kind != ImportOrExportKind::Type {
                        bind_namespace_object(ctx, source, specifier, &decl.id);
                    }
                }
            }
            // `export import x = require("m")`.
            Statement::ExportDeclaration(export) => {
                if let Declaration::TSImportEqualsDeclaration(decl) = &export.declaration
                    && let TSModuleReference::ExternalModuleReference(reference) =
                        &decl.module_reference
                {
                    let specifier = reference.expression.value.as_str();
                    report_missing_module(source, specifier, reference.expression.span, false, ctx);
                }
            }
            _ => {}
        }
    }
}

// Problem: a type, function or variable that one file declares globally (an interface in a
// script file, or a member of `declare global { }`) is visible to every other file of the
// project, but a file only knew what it declared or imported, so each use was reported as
// "Cannot find name".
// Picked: bind a project global only when the file uses a name nothing in it declares,
// which oxc lists as the root scope's unresolved references. Importing every global into
// every file would cost the number of globals times the number of files; this costs the
// names a file actually leaves unresolved. The names are taken in sorted order, so what is
// bound does not depend on hash order.
// Cost: a name declared several times (an interface in two files) is merged by the same
// code that merges a module augmentation, so it inherits that code's limits (a generic
// interface with a different arity keeps the first declaration).
fn bind_project_globals<'ast>(
    program: &'ast Program<'ast>,
    scoping: &Scoping,
    ctx: &mut CheckContext<'ast, '_>,
    source: &dyn ImportSource,
) {
    ctx.jsx_intrinsics_absent = source
        .global_members("JSX")
        .iter()
        .all(|member| member != "JSX.IntrinsicElements")
        && source.global_decls("JSX.IntrinsicElements").is_empty();
    bind_redeclared_library_vars(ctx, source, program);
    let own = super::declare::own_global_block_names(program);
    let own_interfaces = super::declare::own_global_interface_names(program);
    ctx.namespace.set_own_global_interfaces(&own_interfaces);
    // The names the file leaves unresolved, in sorted order so what is bound does not depend on
    // hash order. Member lookup reads some interfaces without the program naming them: `string[]`
    // and `"a".length` reference no `Array` or `String` identifier, and `import("./a")` makes a
    // `Promise` without writing one, so they are bound here too, and so is every interface the
    // file itself extends.
    let unresolved: std::collections::BTreeSet<String> = scoping
        .root_unresolved_references()
        .keys()
        .map(|name| name.to_string())
        .collect();
    let names: std::collections::BTreeSet<String> = unresolved
        .iter()
        .cloned()
        .chain(
            [
                "Array", "String", "Number", "Boolean", "BigInt", "Object", "Function", "Promise",
            ]
            .map(String::from),
        )
        .chain(own_interfaces.iter().cloned())
        .collect();
    for name in names {
        if source.global_name_is_const(&name) {
            ctx.namespace.mark_const_global(&name);
        }
        let extends_own = own_interfaces.contains(&name);
        // A name this file declares in its own top-level scope is not a global to bind: oxc
        // leaves a value-position read of a type-only symbol (a local alias or interface, an
        // `import type`) unresolved, and binding the project's copy on top of the local one
        // would collide with it.
        let local = !extends_own
            && (own.contains(&name) || scoping.get_root_binding(name.as_str().into()).is_some());
        // Without a configured project library set, keep the historical built-in fallback used
        // by standalone and comparison-harness checks. With a tsconfig attached, the selected
        // .d.ts providers are authoritative: their real portable declarations are bound, which
        // also makes `lib: []` and `noLib` meaningful.
        let builtin = !source.requires_registered_global_types()
            && crate::lib_global_types::is_lib_global_type(&name);
        if local || builtin {
            let why = if builtin {
                "built-in name"
            } else {
                "declared in this file"
            };
            tracing::debug!(target: "tsox::globals", %name, "not bound: {why}");
            continue;
        }
        let keys = source.global_decls(&name);
        if extends_own {
            bind_extended_interface(ctx, source, &name, &keys);
        } else {
            bind_project_global(ctx, source, &name, &keys);
        }
    }
    // A name written inside `namespace N { }` that the file does not declare itself reaches the root
    // unresolved, and may be a member other files declare in `N` (`Intl`'s interfaces are spread
    // over the lib files). It is bound as `N.name`, where the namespace's own scope looks first.
    for (namespace, members) in super::declare::own_namespace_members(program) {
        for name in unresolved.iter().filter(|name| !members.contains(*name)) {
            let qualified = format!("{namespace}.{name}");
            let keys = source.global_decls(&qualified);
            if !keys.is_empty() {
                bind_project_global(ctx, source, &qualified, &keys);
            }
        }
    }
}

// A script's top-level `var` merges with the library's `var` of the same name, whose type the
// file's declaration has to repeat.
fn bind_redeclared_library_vars(
    ctx: &mut CheckContext<'_, '_>,
    source: &dyn ImportSource,
    program: &oxc_ast::ast::Program<'_>,
) {
    let forced = ctx.option(crate::check_options::OptionField::ModuleDetectionForce);
    if super::exports::is_module_file(program, forced) {
        return;
    }
    for stmt in &program.body {
        let oxc_ast::ast::Statement::VariableDeclaration(declaration) = stmt else {
            continue;
        };
        if declaration.kind != oxc_ast::ast::VariableDeclarationKind::Var {
            continue;
        }
        for declarator in &declaration.declarations {
            let Some(name) = declarator.id.get_identifier_name() else {
                continue;
            };
            if let Some(key) = source.lib_var_decl(&name)
                && let Some(library) = ctx.importer.import_decl(&mut ctx.arena, source, key)
            {
                ctx.lib_var_types.insert(name.to_string(), library);
            }
        }
    }
}

// A name the file extends with an `interface` of its own: the project's copies wait under a
// hidden name until the local declaration exists, and merge_own_global_interfaces joins them.
// One key is this file's own declaration: nothing to join, and nothing to read.
fn bind_extended_interface(
    ctx: &mut CheckContext<'_, '_>,
    source: &dyn ImportSource,
    name: &str,
    keys: &[DeclKey],
) {
    if keys.len() < 2 {
        return;
    }
    let hidden = Parked::Global.name(name);
    for key in interface_parts(source, keys) {
        bind_key_as(ctx, source, key, &hidden, None, true);
    }
    // The program declares only the type side, so the library's value (`var Array`, the
    // constructor) is still the name's value.
    bind_global_value_name(ctx, source, name, keys);
}

// One project global the file uses and does not declare.
fn bind_project_global(
    ctx: &mut CheckContext<'_, '_>,
    source: &dyn ImportSource,
    name: &str,
    keys: &[DeclKey],
) {
    // What a global namespace holds is read under its qualified names (`NS.I`), which a use of
    // `NS` in a type position (`let x: NS.I`) names without ever writing `NS.I` as a name of its
    // own.
    for member in source.global_members(name) {
        bind_global_name(ctx, source, &member, &source.global_decls(&member), false);
    }
    let unmodelled = source.global_name_unmodelled(name);
    // A name the table lists is not bound from the parts that survive when one was dropped.
    if keys.is_empty() || (unmodelled && tsox_base::library_table::unmodelled_when_partial(name)) {
        tracing::debug!(
            target: "tsox::globals", %name, declarations = keys.len(), lost = unmodelled,
            "not bound: {}",
            if keys.is_empty() { "no declaration" } else { "a part was left out and the table lists the name" },
        );
        if unmodelled {
            mark_unmodelled(ctx, source, name, true);
        }
        return;
    }
    tracing::debug!(
        target: "tsox::globals", %name, declarations = keys.len(), lost = unmodelled,
        members = source.global_members(name).len(), "bound",
    );
    bind_global_name(
        ctx,
        source,
        name,
        keys,
        crate::lib_global_types::is_lib_global_type(name),
    );
    if !unmodelled {
        return;
    }
    // A namespace some of whose blocks were dropped is only partly known: an object of the blocks
    // that did bind would report a member of a dropped block as missing (`Intl` without es5's
    // constructors once es2016.intl is in the program). It reads as unknown.
    if !source.global_members(name).is_empty()
        && ctx.global_values.get(name).is_some_and(|&value| {
            matches!(
                ctx.arena.get(value),
                Type::Object(object) if object.string_index.is_none()
                    && object.number_index.is_none()
            )
        })
    {
        ctx.global_values.remove(name);
    }
    // Part of the name was dropped. If it was the runtime side (`declare var Error:
    // ErrorConstructor`), the value exists but its type is not known, so a use reads as unknown
    // instead of as a type used as a value. A value that did bind is found first.
    mark_unmodelled(ctx, source, name, false);
}

// Records that the project declares `name` but part of it was left out of the library table.
fn mark_unmodelled(
    ctx: &mut CheckContext<'_, '_>,
    source: &dyn ImportSource,
    name: &str,
    with_generics: bool,
) {
    let Some(mut lost) = source.global_lost(name) else {
        return;
    };
    if !with_generics {
        lost.generics = None;
    }
    ctx.namespace.mark_lost_global(name, lost);
}

/// The name under which every library part of the global interface `name` is bound together, for
/// finding a member an interface's base gained in another file. None when the program has no
/// providers or none declares the interface.
pub(in crate::bridge) fn bind_base_global(
    ctx: &mut CheckContext<'_, '_>,
    name: &str,
) -> Option<String> {
    let source = ctx.imports?;
    let hidden = Parked::Base.name(name);
    if parked_value(ctx, &hidden).is_some() {
        return Some(hidden);
    }
    let provider: &dyn DeclProvider = source;
    let parts = interface_parts(provider, &source.global_decls(name));
    if parts.is_empty() {
        return None;
    }
    bind_parts_as(ctx, source, &parts, &hidden).map(|_| hidden)
}

/// Binds every part under the parked name, so they read as one interface, and reads it.
fn bind_parts_as(
    ctx: &mut CheckContext<'_, '_>,
    source: &dyn ImportSource,
    parts: &[DeclKey],
    hidden: &str,
) -> Option<crate::arena::TypeId> {
    for &key in parts {
        bind_key_as(ctx, source, key, hidden, None, true);
    }
    parked_value(ctx, hidden)
}

fn parked_value(ctx: &mut CheckContext<'_, '_>, hidden: &str) -> Option<crate::arena::TypeId> {
    match ctx.namespace.resolve(hidden, &mut ctx.arena) {
        crate::namespace::Resolution::Resolved(value) => Some(value),
        _ => None,
    }
}

// Problem: `interface G` declared in two script files (or in a `declare global` block) is one
// interface in TypeScript, but a file that declares it itself never looked at the other
// files' parts, so each file saw only its own members and reported the other's as unknown.
// Picked: bind_project_globals parks the project's copies under a hidden name; once the file's
// own declarations exist, this joins them into the name. A duplicate member keeps the local
// one, and the local declaration's own copy in the project table adds nothing.
// Cost: only non-generic interfaces; a generic one keeps just this file's declaration.
pub(super) fn merge_own_global_interfaces<'ast>(
    program: &'ast Program<'ast>,
    ctx: &mut CheckContext<'ast, '_>,
) {
    use crate::namespace::Resolution;
    if ctx.imports.is_none() {
        return;
    }
    for name in super::declare::own_global_interface_names(program) {
        let hidden = Parked::Global.name(&name);
        if ctx
            .namespace
            .declared_type_param_arity(&name)
            .is_some_and(|(_, total)| total > 0)
            || ctx.namespace.imported_generic(&hidden).is_some()
        {
            continue;
        }
        let Resolution::Resolved(imported) = ctx.namespace.resolve(&hidden, &mut ctx.arena) else {
            continue;
        };
        let Resolution::Resolved(local) = ctx.namespace.resolve(&name, &mut ctx.arena) else {
            continue;
        };
        if let Some(merged) = merge_imported_object_shapes(&mut ctx.arena, local, imported) {
            // The joined shape is still `String` (or whatever the name is) in a message.
            let slot = ctx.arena.alloc_name(&name);
            let merged = ctx.arena.alloc_named(slot, merged);
            ctx.namespace.insert_resolved(&name, merged);
        }
    }
}

// Binds the declarations of one global name: its types go into the type namespace, its value
// (a variable, a function and its overloads, an enum) into `global_values`. A standard-library
// name is bound `type_only`: its declaration file may also declare a runtime value of the same
// spelling (`Date`, `Promise`), and an interface must not become an expression binding by
// accident, so only the value declarations make the value.
// An interface written in several lib files is one interface. When any part cannot be
// imported, binding the rest alone gives a partial shape (`Set<T>` with only
// `[Symbol.toStringTag]`) that reports the missing parts' members as unknown, so the types are
// left unresolved, which reads leniently, and only the value side is bound.
fn bind_global_name<'ast>(
    ctx: &mut CheckContext<'ast, '_>,
    source: &dyn ImportSource,
    name: &str,
    keys: &[DeclKey],
    type_only: bool,
) {
    let provider: &dyn DeclProvider = source;
    if !has_unimportable_part(ctx, provider, &interface_parts(provider, keys)) {
        for &key in keys {
            if provider.decl(key).is_some_and(|d| {
                d.kind
                    .symbol_spaces()
                    .contains(crate::keys::SymbolSpaces::TYPE)
            }) {
                bind_key_as(ctx, source, key, name, None, type_only);
            }
        }
    }
    bind_global_value_name(ctx, source, name, keys);
}

// The interface declarations among `keys`: the parts of one merged interface.
fn interface_parts(provider: &dyn DeclProvider, keys: &[DeclKey]) -> Vec<DeclKey> {
    keys.iter()
        .copied()
        .filter(|&key| {
            provider
                .decl(key)
                .is_some_and(|d| d.kind == DeclKind::Interface)
        })
        .collect()
}

// Whether the parts are several and one of them cannot be imported.
fn has_unimportable_part(
    ctx: &mut CheckContext<'_, '_>,
    provider: &dyn DeclProvider,
    parts: &[DeclKey],
) -> bool {
    parts.len() > 1
        && parts.iter().any(|&key| {
            ctx.importer
                .import_decl(&mut ctx.arena, provider, key)
                .is_none()
        })
}

// Binds only the runtime/value side of a global name. Keeping this separate from the type
// side matters for merged declarations: an interface is visible in annotations but is not
// by itself a JavaScript value; a class, enum, constructor variable, function or namespace
// contributes a value only through its corresponding portable value declaration.
fn bind_global_value_name(
    ctx: &mut CheckContext<'_, '_>,
    source: &dyn ImportSource,
    name: &str,
    keys: &[DeclKey],
) {
    let provider: &dyn DeclProvider = source;
    let mut value: Option<crate::arena::TypeId> = None;
    let mut functions: Vec<crate::arena::TypeId> = Vec::new();
    // The value of each later block of a namespace written in several files, which the
    // standard library does for `Intl` (es5 has the constructors, es2016.intl a function).
    let mut blocks: Vec<crate::arena::TypeId> = Vec::new();
    for &key in keys {
        let Some(decl) = provider.decl(key) else {
            continue;
        };
        if !decl
            .kind
            .symbol_spaces()
            .contains(crate::keys::SymbolSpaces::VALUE)
        {
            continue;
        }
        match decl.kind {
            DeclKind::Var => {
                if value.is_none() {
                    value = ctx.importer.import_decl(&mut ctx.arena, provider, key);
                } else if let Some(more) = ctx.importer.import_decl(&mut ctx.arena, provider, key) {
                    blocks.push(more);
                }
            }
            DeclKind::Enum => {
                if value.is_none()
                    && let Some((_, enum_value)) =
                        ctx.importer.import_enum(&mut ctx.arena, provider, key)
                {
                    value = Some(enum_value);
                }
            }
            DeclKind::Function => {
                if let Some(function) = ctx.importer.import_decl(&mut ctx.arena, provider, key) {
                    functions.push(function);
                }
            }
            DeclKind::Interface | DeclKind::Class | DeclKind::Alias | DeclKind::Namespace => {}
        }
    }
    if let Some(first) = value
        && !blocks.is_empty()
    {
        value = Some(merge_namespace_blocks(&mut ctx.arena, first, &blocks));
    }
    if let Some(first) = value {
        value = Some(whole_interface_value(ctx, source, name, first));
    }
    let value = match (value, functions.len()) {
        (Some(value), _) => Some(value),
        (None, 0) => None,
        (None, 1) => functions.pop(),
        (None, _) => {
            let first = functions[0];
            Some(ctx.arena.alloc_intersection(functions).unwrap_or(first))
        }
    };
    if let Some(value) = value {
        let value = any_for_multipart_members(ctx, source, name, value);
        ctx.global_values.insert(name.to_string(), value);
    }
}

// A variable typed by an interface that other files extend (`var Object: ObjectConstructor` with
// es2015's `assign` in a second `interface ObjectConstructor`) has the interface of its own file as
// its type, and the program never names the interface to bind the other parts. The value is the one
// interface the parts make together; when a part cannot be bound, the value is left out and the
// name reads as unknown, not as a shape missing members.
fn whole_interface_value(
    ctx: &mut CheckContext<'_, '_>,
    source: &dyn ImportSource,
    name: &str,
    first: crate::arena::TypeId,
) -> crate::arena::TypeId {
    let provider: &dyn DeclProvider = source;
    let Some(type_name) = ctx.arena.display_name(first).map(str::to_string) else {
        return first;
    };
    if type_name == name {
        return first;
    }
    let parts = interface_parts(provider, &source.global_decls(&type_name));
    // A part that was left out of the library table (`unmodelled`) leaves the interface with the
    // members of the parts that were kept, which is a shape that reports the others as missing.
    // A program that extends the interface itself (`interface ErrorConstructor { ... }`) has a
    // part of its own that is not among the library's, so the library's shape alone would be a
    // different type from the one the program names.
    let lost_part = source.global_name_unmodelled(&type_name)
        || ctx.namespace.has_own_global_interface(&type_name);
    if !lost_part && parts.len() <= 1 {
        return first;
    }
    let hidden = Parked::Merged.name(&type_name);
    if !lost_part && all_importable(ctx, provider, &parts) {
        if let Some(merged) = bind_parts_as(ctx, source, &parts, &hidden) {
            tracing::debug!(
                target: "tsox::globals", %name, %type_name, parts = parts.len(),
                "value is the merged interface",
            );
            return merged;
        }
    }
    tracing::debug!(
        target: "tsox::globals", %name, %type_name, parts = parts.len(), lost_part,
        "value reads as unknown: a part is lost, own, or cannot be imported",
    );
    ctx.arena.any()
}

fn all_importable(
    ctx: &mut CheckContext<'_, '_>,
    provider: &dyn DeclProvider,
    parts: &[DeclKey],
) -> bool {
    parts.iter().all(|&key| {
        ctx.importer
            .import_decl(&mut ctx.arena, provider, key)
            .is_some()
    })
}

// Problem: the value of a namespace written over several files (`Intl`) holds a variable per
// file (`NumberFormat: NumberFormatConstructor`) typed by the interface of that file alone, so
// the overloads other files add (es2020's `Locale` argument) are reported as errors.
// Picked: a member whose type is an interface that the namespace writes in more than one part
// reads as unknown, the way the top-level constructor variables do.
// Cost: those constructors carry no type until their parts are merged inside the namespace.
fn any_for_multipart_members(
    ctx: &mut CheckContext<'_, '_>,
    source: &dyn ImportSource,
    name: &str,
    value: crate::arena::TypeId,
) -> crate::arena::TypeId {
    if source.global_members(name).is_empty() {
        return value;
    }
    let provider: &dyn DeclProvider = source;
    let Type::Object(object) = ctx.arena.get(value) else {
        return value;
    };
    if object.string_index.is_some() || object.number_index.is_some() {
        return value;
    }
    let mut properties = object.properties.to_vec();
    let mut changed = false;
    for property in &mut properties {
        let Some(display) = ctx.arena.display_name(property.type_id).map(str::to_string) else {
            continue;
        };
        let qualified = if display.contains('.') {
            display
        } else {
            format!("{name}.{display}")
        };
        let several = interface_parts(provider, &source.global_decls(&qualified)).len() > 1;
        if source.global_name_unmodelled(&qualified) {
            tracing::debug!(
                target: "tsox::globals", namespace = %name, member = %property.name,
                interface = %qualified, several,
                "member reads as unknown: its interface has several parts or a lost one",
            );
            property.type_id = ctx.arena.any();
            changed = true;
        }
    }
    if !changed {
        return value;
    }
    ctx.arena.alloc(Type::Object(ObjectType::new(properties)))
}

// Problem: a namespace written in several files was bound as the value of one file's block, so
// a member written in another file was reported missing (`Intl.NumberFormat` once the program
// also held es2016.intl's `Intl.getCanonicalLocales`). The keys come in no order that follows
// the files, so which block won was arbitrary.
// Picked: join the plain-object values of all the blocks into one object; where two list a
// member the first one seen wins, which is the old behaviour for that member.
// Cost: only plain objects are joined; a repeated `declare var` of another shape keeps the first
// value, as before. Two real variables of one name are an error in tsc and are merged here too.
fn merge_namespace_blocks(
    arena: &mut crate::arena::TypeArena,
    first: crate::arena::TypeId,
    others: &[crate::arena::TypeId],
) -> crate::arena::TypeId {
    let plain = |arena: &crate::arena::TypeArena, id| match arena.get(id) {
        Type::Object(object) if object.string_index.is_none() && object.number_index.is_none() => {
            Some(object.properties.to_vec())
        }
        _ => None,
    };
    let Some(mut properties) = plain(arena, first) else {
        return first;
    };
    let mut joined = false;
    for &other in others {
        let Some(more) = plain(arena, other) else {
            continue;
        };
        for property in more {
            if !properties.iter().any(|known| known.name == property.name) {
                properties.push(property);
                joined = true;
            }
        }
    }
    if !joined {
        return first;
    }
    arena.alloc(Type::Object(ObjectType::new(properties)))
}

fn bind_global_namespace<'ast>(
    ctx: &mut CheckContext<'ast, '_>,
    source: &dyn ImportSource,
    global: &GlobalNamespace,
) {
    let provider: &dyn DeclProvider = source;
    let prefix = format!("{}.", global.name);
    let mut properties = Vec::new();
    let mut seen_values = std::collections::HashSet::new();

    for (name, key) in &global.members {
        let Some(decl) = provider.decl(*key) else {
            continue;
        };
        let spaces = decl.kind.symbol_spaces();
        if spaces.contains(crate::keys::SymbolSpaces::TYPE) {
            let qualified = format!("{prefix}{name}");
            bind_key_as(ctx, source, *key, &qualified, None, true);
        }
        if spaces.contains(crate::keys::SymbolSpaces::VALUE) {
            let value_type = match decl.kind {
                DeclKind::Function | DeclKind::Var => {
                    if seen_values.insert(name.clone()) {
                        ctx.importer.import_decl(&mut ctx.arena, provider, *key)
                    } else {
                        None
                    }
                }
                DeclKind::Enum => {
                    if seen_values.insert(name.clone()) {
                        ctx.importer
                            .import_enum(&mut ctx.arena, provider, *key)
                            .map(|(_, value)| value)
                    } else {
                        None
                    }
                }
                // Class values are exported as a companion `Var` declaration, so a
                // `Class` declaration contributes only the instance-side shape here.
                DeclKind::Class | DeclKind::Interface | DeclKind::Alias | DeclKind::Namespace => {
                    None
                }
            };
            if let Some(type_id) = value_type {
                properties.push(PropertyEntry {
                    order: Default::default(),
                    name: name.as_str().into(),
                    type_id,
                    optional: false,
                    is_method: false,
                    modifiers: Default::default(),
                });
            }
        }
    }

    let namespace_shape = ctx.arena.alloc(Type::Object(ObjectType::new(properties)));
    let assignment_value = global
        .export_assignment
        .and_then(|key| ctx.importer.import_decl(&mut ctx.arena, provider, key));
    let empty_namespace = matches!(
        ctx.arena.get(namespace_shape),
        Type::Object(object) if object.properties.is_empty()
    );
    let value = match assignment_value {
        Some(assigned)
            if empty_namespace || ctx.arena.structurally_equal(assigned, namespace_shape) =>
        {
            assigned
        }
        Some(assigned) => ctx
            .arena
            .alloc_intersection(vec![assigned, namespace_shape])
            .unwrap_or(assigned),
        None => namespace_shape,
    };
    ctx.global_values.insert(global.name.clone(), value);
}

fn module_export_name(name: &ModuleExportName<'_>) -> String {
    match name {
        ModuleExportName::IdentifierName(n) => n.name.to_string(),
        ModuleExportName::IdentifierReference(n) => n.name.to_string(),
        ModuleExportName::StringLiteral(s) => s.value.to_string(),
    }
}

// TS2688 for a `/// <reference types="x" />` and TS6053 for a `/// <reference path="x" />`
// that names nothing. Judged like an import: only when the graph is sure the name is missing.
fn report_reference_directives<'ast>(
    text: &str,
    source: &dyn ImportSource,
    ctx: &mut CheckContext<'ast, '_>,
) {
    use crate::reference_directives::{DirectiveKind, scan};
    for directive in scan(text) {
        if source.module_exports(&directive.specifier) != ModuleExports::Unresolved {
            continue;
        }
        let span = Span::new(directive.start as u32, directive.end as u32);
        let message = match directive.kind {
            DirectiveKind::Types => messages::type_definition_not_found(&directive.written),
            DirectiveKind::Path => messages::referenced_file_not_found(&referenced_path(
                &ctx.file_name,
                &directive.written,
            )),
            // Library references are resolved by project module discovery against the bundled
            // TypeScript library directory. Their invalid-name diagnostic is added with the
            // project/configuration diagnostics in a later semantic phase.
            DirectiveKind::Lib => continue,
        };
        ctx.error(message, span);
    }
}

// Whether the file itself brings a `JSX.IntrinsicElements` into scope, by declaring an
// interface of that name either at the top level of a script or inside a `namespace JSX`.
// A standalone file with such a declaration does not get TS7026 (the namespace is present),
// matching tsc; without it, intrinsic tags are implicitly `any`. Walked structurally so a
// mention in a comment or string does not suppress the diagnostic.
fn source_declares_jsx_intrinsics(program: &Program<'_>) -> bool {
    use super::declare::{TopLevelItem, namespace_members};
    use oxc_ast::ast::Statement;

    fn namespace_has_intrinsics(ns: &oxc_ast::ast::TSNamespaceDeclaration<'_>, depth: u8) -> bool {
        if depth > 8 {
            return false;
        }
        for (item, _) in namespace_members(ns) {
            match item {
                TopLevelItem::Interface(d) if d.id.name == "IntrinsicElements" => return true,
                TopLevelItem::Namespace(inner) => {
                    if namespace_has_intrinsics(inner, depth + 1) {
                        return true;
                    }
                }
                _ => {}
            }
        }
        false
    }

    for stmt in &program.body {
        match stmt {
            // `namespace JSX { interface IntrinsicElements { ... } }`
            Statement::TSNamespaceDeclaration(ns) if ns.id.name == "JSX" => {
                if namespace_has_intrinsics(ns, 0) {
                    return true;
                }
            }
            // A script file's own global `interface IntrinsicElements` (rare, but possible).
            Statement::TSInterfaceDeclaration(d) if d.id.name == "IntrinsicElements" => {
                return true;
            }
            _ => {}
        }
    }
    false
}

// A file checked on its own (no project) has no other file to import from, so every
// specifier it names is missing unless the file itself declares that module with
// `declare module "x"` (a trailing or inner `*` makes it a pattern). That is what tsc says
// of a single-file program, which is how its test suite runs each case.
fn report_standalone_imports<'ast>(program: &'ast Program<'ast>, ctx: &mut CheckContext<'ast, '_>) {
    let mut ambient: Vec<String> = Vec::new();
    for stmt in &program.body {
        if let Statement::TSExternalModuleDeclaration(module) = stmt {
            ambient.push(module.id.value.to_string());
        }
    }
    let declared = |specifier: &str| {
        ambient.iter().any(|pattern| match pattern.split_once('*') {
            Some((prefix, suffix)) => {
                specifier.len() >= prefix.len() + suffix.len()
                    && specifier.starts_with(prefix)
                    && specifier.ends_with(suffix)
            }
            None => pattern == specifier,
        })
    };
    let mut report = |specifier: &str, span: Span, side_effect: bool| {
        if !declared(specifier) {
            let classic = ctx.option(crate::check_options::OptionField::ClassicModuleResolution);
            ctx.error(
                if side_effect {
                    messages::side_effect_import_not_found(specifier)
                } else if classic {
                    messages::module_not_found_classic_hint(specifier)
                } else {
                    messages::module_not_found(specifier)
                },
                span,
            );
        }
    };
    for stmt in &program.body {
        match stmt {
            Statement::ImportDeclaration(decl) => report(
                decl.source.value.as_str(),
                decl.source.span,
                decl.specifiers.is_none(),
            ),
            Statement::ExportFromDeclaration(from) => {
                report(from.source.value.as_str(), from.source.span, false)
            }
            Statement::ExportAllDeclaration(all) => {
                report(all.source.value.as_str(), all.source.span, false)
            }
            Statement::TSImportEqualsDeclaration(decl) => {
                if let TSModuleReference::ExternalModuleReference(reference) =
                    &decl.module_reference
                {
                    report(
                        reference.expression.value.as_str(),
                        reference.expression.span,
                        false,
                    )
                }
            }
            _ => {}
        }
    }
}

// The modules Node provides itself, for which tsc asks for its types instead.
fn is_node_module(specifier: &str) -> bool {
    const NAMES: &[&str] = &[
        "assert",
        "async_hooks",
        "buffer",
        "child_process",
        "cluster",
        "console",
        "constants",
        "crypto",
        "dgram",
        "dns",
        "domain",
        "events",
        "fs",
        "http",
        "http2",
        "https",
        "inspector",
        "module",
        "net",
        "os",
        "path",
        "perf_hooks",
        "process",
        "punycode",
        "querystring",
        "readline",
        "repl",
        "stream",
        "string_decoder",
        "timers",
        "tls",
        "trace_events",
        "tty",
        "url",
        "util",
        "v8",
        "vm",
        "wasi",
        "worker_threads",
        "zlib",
    ];
    let bare = specifier.strip_prefix("node:").unwrap_or(specifier);
    NAMES.contains(&bare.split('/').next().unwrap_or(bare))
}

fn without_extension(path: &str) -> &str {
    [".d.ts", ".d.mts", ".d.cts", ".ts", ".tsx", ".mts", ".cts"]
        .iter()
        .find_map(|extension| path.strip_suffix(extension))
        .unwrap_or(path)
}

// A `/// <reference path>` is relative to the file that writes it, and tsc names the joined path.
fn referenced_path(from: &str, written: &str) -> String {
    let written = written.replace('\\', "/");
    let joined = std::path::Path::new(from)
        .parent()
        .map_or_else(|| written.clone().into(), |dir| dir.join(&written));
    let mut parts: Vec<std::path::Component> = Vec::new();
    for part in joined.components() {
        match part {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir if !parts.is_empty() => {
                parts.pop();
            }
            part => parts.push(part),
        }
    }
    let path: std::path::PathBuf = parts.into_iter().collect();
    path.to_string_lossy().into_owned()
}

// Reports TS2307, or TS2882 for a side-effect import, when no file of the project provides the specifier.
fn report_missing_module<'ast>(
    source: &dyn ImportSource,
    specifier: &str,
    span: Span,
    side_effect: bool,
    ctx: &mut CheckContext<'ast, '_>,
) {
    if source.module_exports(specifier) == ModuleExports::Unresolved {
        let classic = ctx.option(crate::check_options::OptionField::ClassicModuleResolution);
        ctx.error(
            if side_effect {
                messages::side_effect_import_not_found(specifier)
            } else if is_node_module(specifier) {
                messages::node_module_not_found(specifier)
            } else if classic {
                messages::module_not_found_classic_hint(specifier)
            } else {
                messages::module_not_found(specifier)
            },
            span,
        );
    } else if !side_effect
        && ctx.option(crate::check_options::OptionField::NoImplicitAny)
        && !matches!(
            source.module_exports(specifier),
            ModuleExports::Known { .. }
        )
        && let Some(path) = source.resolved_path(specifier)
        && [".js", ".jsx"]
            .iter()
            .any(|extension| path.ends_with(extension))
    {
        ctx.error(messages::untyped_module(specifier, &path), span);
    }
}

// TS2305 (TS1192 for `default`), for a name a complete module does not export.
fn report_missing_name<'ast>(
    source: &dyn ImportSource,
    specifier: &str,
    name: &str,
    span: Span,
    ctx: &mut CheckContext<'ast, '_>,
) {
    let ModuleExports::Known { complete: true } = source.module_exports(specifier) else {
        return;
    };
    if !source.export_keys(specifier, name).is_empty() {
        return;
    }
    let message = if name == "default" {
        // tsc names a file module by its path without the extension.
        let named = source.resolved_path(specifier);
        // A declaration file may describe a CommonJS module, whose whole export object a
        // default import reads.
        if named.as_deref().is_some_and(|path| {
            [".d.ts", ".d.mts", ".d.cts"]
                .iter()
                .any(|extension| path.ends_with(extension))
        }) {
            return;
        }
        messages::no_default_export(named.as_deref().map_or(specifier, without_extension))
    } else {
        messages::no_exported_member(specifier, name)
    };
    ctx.error(message, span);
}

fn bind_declaration<'ast>(
    decl: &ImportDeclaration<'_>,
    source: &dyn ImportSource,
    ctx: &mut CheckContext<'ast, '_>,
) {
    let specifier = decl.source.value.as_str();
    let whole_declaration_is_type = decl.import_kind == ImportOrExportKind::Type;
    for item in decl.specifiers.iter().flatten() {
        match item {
            ImportDeclarationSpecifier::ImportSpecifier(spec) => {
                let imported = match &spec.imported {
                    ModuleExportName::IdentifierName(n) => n.name.as_str(),
                    ModuleExportName::IdentifierReference(n) => n.name.as_str(),
                    ModuleExportName::StringLiteral(s) => s.value.as_str(),
                };
                let type_only =
                    whole_declaration_is_type || spec.import_kind == ImportOrExportKind::Type;
                report_missing_name(source, specifier, imported, spec.imported.span(), ctx);
                bind_name(ctx, source, specifier, imported, &spec.local, type_only);
            }
            ImportDeclarationSpecifier::ImportDefaultSpecifier(spec) => {
                // A module with no default that says `export = x` is what a default
                // import gets (the interop every bundler and `esModuleInterop` give).
                let imported = if source.export_keys(specifier, "default").is_empty()
                    && !source.export_keys(specifier, "export=").is_empty()
                {
                    "export="
                } else {
                    "default"
                };
                report_missing_name(source, specifier, imported, spec.local.span, ctx);
                bind_name(
                    ctx,
                    source,
                    specifier,
                    imported,
                    &spec.local,
                    whole_declaration_is_type,
                );
            }
            ImportDeclarationSpecifier::ImportNamespaceSpecifier(spec) => {
                if !whole_declaration_is_type {
                    bind_namespace_object(ctx, source, specifier, &spec.local);
                } else {
                    bind_namespace_type_names(ctx, source, specifier, &spec.local);
                }
            }
        }
    }
}

// `import type * as ns` has a type-side namespace surface (`ns.Foo`) but deliberately
// has no runtime object binding. Bind the qualified type exports and remember the local
// symbol so a value-space read of `ns` reports TS1361.
fn bind_namespace_type_names<'ast>(
    ctx: &mut CheckContext<'ast, '_>,
    source: &dyn ImportSource,
    specifier: &str,
    local: &oxc_ast::ast::BindingIdentifier<'_>,
) {
    let provider: &dyn DeclProvider = source;
    for (name, key) in source.export_all(specifier) {
        let Some(decl) = provider.decl(key) else {
            continue;
        };
        if decl
            .kind
            .symbol_spaces()
            .contains(crate::keys::SymbolSpaces::TYPE)
        {
            let qualified = format!("{}.{name}", local.name);
            bind_key_as(ctx, source, key, &qualified, None, true);
        }
    }
    ctx.type_only_value_names.insert(local.name.to_string());
    if let Some(symbol_id) = local.symbol_id.get() {
        let spaces = ctx.symbol_capabilities.entry(symbol_id).or_default();
        spaces.has_value = true;
    }
}

// `import * as ns`: `ns` is an object whose properties are the module's value exports (a
// function, a variable, an enum, a class constructor). A type the module exports is not a
// property, and `ns.Name` in a type position is not read yet, so that annotation stays
// unresolved and says nothing.
//
// Problem: a property missing from the object would be reported as not existing, so the
// object is only built from a module whose export list is complete. Against a partial one
// `ns` stays unbound, which loses an error and never invents one.
fn bind_namespace_object<'ast>(
    ctx: &mut CheckContext<'ast, '_>,
    source: &dyn ImportSource,
    specifier: &str,
    local: &oxc_ast::ast::BindingIdentifier<'_>,
) {
    let provider: &dyn DeclProvider = source;
    // The types the module exports are named `ns.Type`. A type that is there is right
    // whether or not the list is whole, so this does not wait for the module to be complete.
    for (name, key) in source.export_all(specifier) {
        let Some(decl) = provider.decl(key) else {
            continue;
        };
        if decl
            .kind
            .symbol_spaces()
            .contains(crate::keys::SymbolSpaces::TYPE)
        {
            let qualified = format!("{}.{name}", local.name);
            bind_key_as(ctx, source, key, &qualified, None, false);
        }
    }
    let Some(object) = module_object(ctx, source, specifier) else {
        return;
    };
    let Some(symbol_id) = local.symbol_id.get() else {
        return;
    };
    ctx.symbols.declare(symbol_id, object);
}

// The object `import * as ns` and `typeof import("x")` stand for: its properties are the
// module's value exports. None unless the module's export list is known in full.
fn module_object<'ast>(
    ctx: &mut CheckContext<'ast, '_>,
    source: &dyn ImportSource,
    specifier: &str,
) -> Option<crate::arena::TypeId> {
    let provider: &dyn DeclProvider = source;
    if source.module_exports(specifier) != (ModuleExports::Known { complete: true }) {
        return None;
    }
    // `default` is not among `export_all`'s names, so a module that has one is not described by
    // them: the object would report `ns.default` as missing.
    if !source.export_keys(specifier, "default").is_empty() {
        return None;
    }
    let mut properties: Vec<PropertyEntry> = Vec::new();
    for (name, key) in source.export_all(specifier) {
        // A value export this object cannot carry (`export default "x"`, a class, a namespace)
        // leaves the object untyped: an object without it would report a property that exists.
        let Some(decl) = provider.decl(key) else {
            return None;
        };
        if !decl
            .kind
            .symbol_spaces()
            .contains(crate::keys::SymbolSpaces::VALUE)
        {
            continue;
        }
        let type_id = match decl.kind {
            DeclKind::Function | DeclKind::Var => {
                ctx.importer.import_decl(&mut ctx.arena, provider, key)
            }
            DeclKind::Enum => ctx
                .importer
                .import_enum(&mut ctx.arena, provider, key)
                .map(|(_, value)| value),
            _ => None,
        };
        let Some(type_id) = type_id else {
            return None;
        };
        if properties.iter().any(|p| &*p.name == name.as_str()) {
            continue;
        }
        properties.push(PropertyEntry {
            order: Default::default(),
            name: name.into(),
            type_id,
            optional: false,
            is_method: false,
            modifiers: Default::default(),
        });
    }
    Some(ctx.arena.alloc(Type::Object(ObjectType::new(properties))))
}

// What the file writes as `typeof import("x")`, `import("x").Name` and `import("x")`.
#[derive(Default)]
struct ImportTypeUses {
    // Specifiers whose module object is needed.
    modules: std::collections::BTreeSet<String>,
    // (specifier, dotted qualifier) of an `import("x").A.B` type.
    names: std::collections::BTreeSet<(String, String)>,
    // (specifier, export name) of a `typeof import("x").y` query.
    values: std::collections::BTreeSet<(String, String)>,
    // Every place a specifier is written, for TS2307.
    written: Vec<(String, Span)>,
}

impl<'a> Visit<'a> for ImportTypeUses {
    fn visit_ts_type_query(&mut self, query: &TSTypeQuery<'a>) {
        if let TSTypeQueryExprName::TSImportType(import) = &query.expr_name {
            match &import.qualifier {
                None => {
                    self.modules.insert(import.source.value.to_string());
                }
                Some(oxc_ast::ast::TSImportTypeQualifier::Identifier(name)) => {
                    self.values
                        .insert((import.source.value.to_string(), name.name.to_string()));
                }
                Some(_) => {}
            }
        }
        walk::walk_ts_type_query(self, query);
    }

    fn visit_ts_import_type(&mut self, import: &TSImportType<'a>) {
        self.written
            .push((import.source.value.to_string(), import.source.span));
        if let Some(qualifier) = &import.qualifier
            && let Some(text) = crate::type_annotation::import_qualifier_text(qualifier)
        {
            self.names.insert((import.source.value.to_string(), text));
        }
        walk::walk_ts_import_type(self, import);
    }

    fn visit_import_expression(&mut self, import: &ImportExpression<'a>) {
        if let Some(specifier) = super::expressions::import_specifier_text(&import.source) {
            self.written.push((specifier.clone(), import.source.span()));
            self.modules.insert(specifier);
        }
        walk::walk_import_expression(self, import);
    }
}

// Problem: `typeof import("x")`, `import("x").Name` and `import("x")` were not read, so the
// annotations stayed unresolved and a dynamic import was an unchecked expression.
// Picked: bind each one before the body is checked, under a name made from the specifier
// (see type_annotation::typeof_import_name), so the annotation reader only looks it up. Only
// what the file writes is bound, so a file with no import types pays nothing.
// Cost: a module object is built only from a module whose exports are known in full, as for
// `import * as ns`; a type argument on an import type is not read.
fn bind_import_types<'ast>(
    program: &'ast Program<'ast>,
    ctx: &mut CheckContext<'ast, '_>,
    source: &dyn ImportSource,
) {
    let mut uses = ImportTypeUses::default();
    uses.visit_program(program);
    // An argument that is not a string has no specifier, and its own error.
    for (specifier, span) in uses.written.iter().filter(|(s, _)| !s.is_empty()) {
        report_missing_module(source, specifier, *span, false, ctx);
    }
    for specifier in &uses.modules {
        if let Some(object) = module_object(ctx, source, specifier) {
            let name = crate::type_annotation::typeof_import_name(specifier);
            ctx.namespace.insert_imported(&name, object, Vec::new());
        }
    }
    for (specifier, export) in &uses.values {
        let Some(object) = module_object(ctx, source, specifier) else {
            continue;
        };
        let crate::types::Type::Object(object) = ctx.arena.get(object).clone() else {
            continue;
        };
        if let Some(property) = object
            .properties
            .iter()
            .find(|p| &*p.name == export.as_str())
        {
            let name = crate::type_annotation::typeof_import_value_name(specifier, export);
            ctx.namespace
                .insert_imported(&name, property.type_id, Vec::new());
        }
    }
    for (specifier, qualifier) in &uses.names {
        let head = qualifier.split('.').next().unwrap_or(qualifier);
        let prefix = format!("{head}.");
        for key in source.export_keys(specifier, head) {
            let name = format!("import({specifier:?}).{head}");
            bind_key_as(ctx, source, key, &name, None, true);
        }
        // Types written inside `namespace head { ... }`, for `import("x").head.Inner`.
        for (name, key) in source.export_prefixed(specifier, &prefix) {
            if let Some(rest) = name.strip_prefix(&prefix) {
                let qualified = format!("import({specifier:?}).{head}.{rest}");
                bind_key_as(ctx, source, key, &qualified, None, true);
            }
        }
    }
}

// Binds `local` to every declaration the module exports under `imported`. A name that
// is both a type and a value (`interface Foo` and `const Foo`) is bound as both, as it
// is in the file that declares it.
fn bind_name<'ast>(
    ctx: &mut CheckContext<'ast, '_>,
    source: &dyn ImportSource,
    specifier: &str,
    imported: &str,
    local: &oxc_ast::ast::BindingIdentifier<'_>,
    type_only: bool,
) {
    let keys = source.export_keys(specifier, imported);
    #[cfg(feature = "insight-effects")]
    if !type_only {
        ctx.import_origins.push((local.span.start, keys.clone()));
    }
    for key in keys {
        bind_key(ctx, source, key, local, type_only);
    }
    if !type_only && let Some(symbol) = local.symbol_id.get() {
        bind_imported_predicate(ctx, source, specifier, imported, symbol);
    }
    // `import { N }` also brings the types written inside `namespace N`, so `N.I` resolves.
    let prefix = format!("{imported}.");
    for (name, key) in source.export_prefixed(specifier, &prefix) {
        if let Some(rest) = name.strip_prefix(&prefix) {
            let qualified = format!("{}.{rest}", local.name);
            bind_key_as(ctx, source, key, &qualified, None, type_only);
        }
    }
}

fn bind_key<'ast>(
    ctx: &mut CheckContext<'ast, '_>,
    source: &dyn ImportSource,
    key: DeclKey,
    local: &oxc_ast::ast::BindingIdentifier<'_>,
    type_only: bool,
) {
    bind_key_as(
        ctx,
        source,
        key,
        &local.name,
        local.symbol_id.get(),
        type_only,
    );
}

// Problem: an imported class is its instance type and its constructor, bound separately, and
// an interface that merges into the class (a module augmentation) changed only the type, so
// `new C()` still produced the class without the added members.
// Picked: when the type bound to a name differs from what its imported constructor returns,
// the constructor is given the bound type, whichever of the two was bound last.
// Cost: only a constructor that returns the imported instance type itself is rewritten.
fn rewire_class_constructor<'ast>(
    ctx: &mut CheckContext<'ast, '_>,
    symbol: Option<oxc_semantic::SymbolId>,
    name: &str,
) {
    let Some(symbol_id) = symbol else {
        return;
    };
    let Some(value) = ctx.symbols.get(symbol_id) else {
        return;
    };
    let crate::types::Type::Function(function) = ctx.arena.get(value).clone() else {
        return;
    };
    if !ctx.class_instances.contains(&function.return_type) {
        return;
    }
    let crate::namespace::Resolution::Resolved(current) =
        ctx.namespace.resolve(name, &mut ctx.arena)
    else {
        return;
    };
    if current == function.return_type {
        return;
    }
    let mut rewired = function;
    rewired.return_type = current;
    let rewired = ctx.arena.alloc(crate::types::Type::Function(rewired));
    ctx.symbols.declare(symbol_id, rewired);
}

// Merge two imported interface/class object shapes. A module augmentation contributes
// properties that the original declaration did not have; the original declaration wins
// for a duplicate non-method member (which is separately an invalid declaration merge),
// while duplicate methods are represented as overload alternatives.
fn merge_imported_object_shapes(
    arena: &mut crate::arena::TypeArena,
    original: crate::arena::TypeId,
    addition: crate::arena::TypeId,
) -> Option<crate::arena::TypeId> {
    // An interface with an array base is `Array<E>` beside its object: the objects merge and the
    // array is kept, once (two parts that extend `Array<string>` name the same array).
    let (mut array_bases, original) = split_array_bases(arena, original);
    let (added_arrays, addition) = split_array_bases(arena, addition);
    for array in added_arrays {
        if !array_bases.contains(&array) {
            array_bases.push(array);
        }
    }
    let merged = merge_object_parts(arena, original, addition)?;
    if array_bases.is_empty() {
        return Some(merged);
    }
    array_bases.push(merged);
    arena.alloc_intersection(array_bases).ok().or(Some(merged))
}

// The array members of an intersection, apart from the rest of it.
fn split_array_bases(
    arena: &mut crate::arena::TypeArena,
    shape: crate::arena::TypeId,
) -> (Vec<crate::arena::TypeId>, crate::arena::TypeId) {
    let crate::types::Type::Intersection(members) = arena.get(shape).clone() else {
        return (Vec::new(), shape);
    };
    let (arrays, rest): (Vec<_>, Vec<_>) = members
        .iter()
        .copied()
        .partition(|&m| matches!(arena.get(m), crate::types::Type::Array(_)));
    if arrays.is_empty() {
        return (arrays, shape);
    }
    let rest = match rest.len() {
        0 => arena.alloc(crate::types::Type::Object(crate::types::ObjectType::new(
            Vec::new(),
        ))),
        1 => rest[0],
        _ => arena.alloc_intersection(rest.clone()).unwrap_or(rest[0]),
    };
    (arrays, rest)
}

fn merge_object_parts(
    arena: &mut crate::arena::TypeArena,
    original: crate::arena::TypeId,
    addition: crate::arena::TypeId,
) -> Option<crate::arena::TypeId> {
    // A shape with call or construct signatures is those functions beside its object (see
    // `split_signatures`): the objects merge as before and the signatures are kept.
    let (mut signatures, original) = crate::namespace::split_signatures(arena, original);
    let (added_signatures, addition) = crate::namespace::split_signatures(arena, addition);
    for signature in added_signatures {
        if !signatures
            .iter()
            .any(|&existing| arena.structurally_equal(existing, signature))
        {
            signatures.push(signature);
        }
    }
    let crate::types::Type::Object(original) = arena.get(original).clone() else {
        return None;
    };
    let crate::types::Type::Object(addition) = arena.get(addition).clone() else {
        return None;
    };
    let mut properties = original.properties.to_vec();
    for added in addition.properties.iter() {
        if let Some(existing) = properties
            .iter_mut()
            .find(|property| property.name == added.name)
        {
            if existing.is_method
                && added.is_method
                && !arena.structurally_equal(existing.type_id, added.type_id)
            {
                existing.type_id = arena
                    .alloc_intersection(vec![existing.type_id, added.type_id])
                    .unwrap_or(existing.type_id);
            }
            continue;
        }
        properties.push(added.clone());
    }
    let object = arena.alloc(crate::types::Type::Object(
        crate::types::ObjectType::new(properties).with_indexes(
            original
                .string_index
                .clone()
                .or(addition.string_index.clone()),
            original
                .number_index
                .clone()
                .or(addition.number_index.clone()),
        ),
    ));
    if signatures.is_empty() {
        return Some(object);
    }
    let bare = matches!(arena.get(object), crate::types::Type::Object(o)
        if o.properties.is_empty() && o.string_index.is_none() && o.number_index.is_none());
    if !bare {
        signatures.push(object);
    }
    match signatures.len() {
        1 => Some(signatures[0]),
        _ => arena.alloc_intersection(signatures).ok(),
    }
}

// Binds the declaration under `key` to `name`, with `symbol` as the value's symbol when it
// has one (a qualified name like `ns.User` has a type and no symbol).
fn bind_key_as<'ast>(
    ctx: &mut CheckContext<'ast, '_>,
    source: &dyn ImportSource,
    key: DeclKey,
    name: &str,
    symbol: Option<oxc_semantic::SymbolId>,
    type_only: bool,
) {
    let provider: &dyn DeclProvider = source;
    let previous_keys = ctx.imported_names.get(name).cloned().unwrap_or_default();
    let Some(decl) = provider.decl(key) else {
        return;
    };
    if decl.kind == DeclKind::Function
        && !type_only
        && let Some(symbol_id) = symbol
    {
        let keys = ctx.imported_function_symbols.entry(symbol_id).or_default();
        if !keys.contains(&key) {
            keys.push(key);
        }
    }
    // Remembered before the kind is looked at, so that a name this file only passes on
    // (`import { X } from "./a"; export { X }`) still finds the declaration.
    let spaces = decl.kind.symbol_spaces();
    let has_type_space = spaces.contains(crate::keys::SymbolSpaces::TYPE);
    let has_value_space = spaces.contains(crate::keys::SymbolSpaces::VALUE);
    if has_type_space || (!type_only && has_value_space) {
        ctx.imported_names
            .entry(name.to_string())
            .or_default()
            .push(key);
    }

    // Record each imported declaration's two namespaces by lexical SymbolId. A type-only
    // import can retain its type side while deliberately making its value side unavailable;
    // ordinary interface imports have a type side but no value side at all.
    if symbol.is_some() && type_only && has_value_space {
        ctx.type_only_value_names.insert(name.to_string());
    }
    if let Some(symbol_id) = symbol {
        let imported = ctx.symbol_capabilities.entry(symbol_id).or_default();
        imported.has_type |= has_type_space;
        imported.has_value |= has_value_space;
        imported.value_available |= has_value_space && !type_only;
    }
    match decl.kind {
        DeclKind::Interface | DeclKind::Class | DeclKind::Alias => {
            let Some(type_id) = ctx.importer.import_decl(&mut ctx.arena, provider, key) else {
                return;
            };
            // A generic one carries its parameters, so `Box<number>` in this file can
            // be instantiated without the declaration's AST.
            let params = ctx
                .importer
                .generic_params(&mut ctx.arena, provider, key)
                .unwrap_or_default();

            if decl.kind == DeclKind::Class {
                ctx.class_instances.insert(type_id);
            }
            let mergeable = matches!(decl.kind, DeclKind::Interface | DeclKind::Class)
                && previous_keys.iter().any(|previous| {
                    provider.decl(*previous).is_some_and(|previous_decl| {
                        matches!(previous_decl.kind, DeclKind::Interface | DeclKind::Class)
                    })
                });
            let incoming_is_generic = !params.is_empty();
            // Merged declarations are one interface, and a default written on any part holds
            // for it, whichever part is bound first (the library writes it on one part only).
            let incoming_defaults: Vec<_> = params.iter().map(|param| param.default).collect();
            let mut binding_type = type_id;
            let mut binding_params = params;
            if mergeable {
                let previous_generic = ctx.namespace.imported_generic(name);
                let previous_resolution = ctx.namespace.resolve(name, &mut ctx.arena);
                if let crate::namespace::Resolution::Resolved(previous_type) = previous_resolution {
                    let merge_input = match (&previous_generic, &binding_params[..]) {
                        (Some(previous), current)
                            if previous.params.len() == current.len() && !current.is_empty() =>
                        {
                            // The declarations live in different modules, so their type
                            // parameters have different identities. Align parameters by
                            // position before merging the additional properties. Keep
                            // unbound method-level parameters intact.
                            let substitutions = current
                                .iter()
                                .zip(&previous.params)
                                .map(|(incoming, existing)| (incoming.id, existing.node))
                                .collect::<Vec<_>>();
                            crate::semantic::substitute_bound_type_params(
                                &mut ctx.arena,
                                type_id,
                                &substitutions,
                            )
                        }
                        (None, current) if current.is_empty() => type_id,
                        // A mismatched generic arity cannot be merged soundly. Preserve
                        // the first declaration instead of silently replacing its shape.
                        _ => previous_type,
                    };
                    if let Some(merged) =
                        merge_imported_object_shapes(&mut ctx.arena, previous_type, merge_input)
                    {
                        binding_type = merged;
                        // An application of a generic interface is made from this shape; it
                        // finds the interface again through the first part's slot.
                        if (previous_generic.is_some() || incoming_is_generic)
                            && let Some(first) = previous_keys.first()
                            && let Some(reference) =
                                ctx.importer.import_decl(&mut ctx.arena, provider, *first)
                            && let Some(slot) = ctx.arena.slot_of(reference)
                        {
                            ctx.arena.set_body_origin(merged, slot);
                        }
                        // A variable typed by one part (`declare var Array: ArrayConstructor`)
                        // holds that part's own Ref, so every part's Ref is pointed at the
                        // merged shape; otherwise the members the other parts add are not
                        // seen through it.
                        if previous_generic.is_none()
                            && !incoming_is_generic
                            && ctx.arena.slot_of(merged).is_none()
                        {
                            for part in previous_keys.iter().chain(std::iter::once(&key)) {
                                if let Some(reference) =
                                    ctx.importer.import_decl(&mut ctx.arena, provider, *part)
                                    && ctx.arena.slot_of(reference).is_some()
                                {
                                    ctx.arena.resolve_ref(reference, merged);
                                }
                            }
                            // The merged interface keeps the name of its first part in messages
                            // (`RegExpMatchArray`, not the members of every part).
                            if let Some(first) = previous_keys.first()
                                && let Some(reference) =
                                    ctx.importer.import_decl(&mut ctx.arena, provider, *first)
                                && let Some(slot) = ctx.arena.slot_of(reference)
                            {
                                binding_type = ctx.arena.alloc_named(slot, merged);
                            }
                        }
                        if let Some(previous) = &previous_generic {
                            ctx.importer.set_merged_generic(
                                previous_keys.iter().copied().chain(std::iter::once(key)),
                                merged,
                                previous.params.iter().map(|param| param.id).collect(),
                            );
                        }
                        if let Some(previous) = previous_generic {
                            binding_params = previous.params.clone();
                            // The parts of one interface declared in several files may not
                            // all repeat the default (the library writes it on the first
                            // part only, and a part's default can be unreadable here), so
                            // that parameter counts as optional (`Array<T>` is a real count
                            // error and stays one): a bare use is never reported, and the
                            // argument reads as `any`.
                            let any = ctx.arena.any();
                            for (index, param) in binding_params.iter_mut().enumerate() {
                                // The library's own case: `TArrayBuffer extends ArrayBufferLike =
                                // ArrayBufferLike` on the typed arrays and `ArrayBuffer`-likes,
                                // whose default sits on the one part that is not read here.
                                let library_default = param.name == "TArrayBuffer";
                                if param.default.is_none() && library_default {
                                    param.default = incoming_defaults
                                        .get(index)
                                        .copied()
                                        .flatten()
                                        .or(Some(any));
                                }
                            }
                        } else if incoming_is_generic {
                            // This branch is only reached when there was no prior generic
                            // shape. Do not replace the existing declaration on mismatch.
                            binding_type = previous_type;
                            binding_params = Vec::new();
                        }
                    } else {
                        binding_type = previous_type;
                        binding_params = previous_generic
                            .map(|previous| previous.params.clone())
                            .unwrap_or_default();
                    }
                }
            }
            ctx.namespace
                .insert_imported(name, binding_type, binding_params);
            rewire_class_constructor(ctx, symbol, name);
        }
        // `import type { f }` brings in no value, only the right to name types.
        DeclKind::Function | DeclKind::Var if !type_only => {
            let Some(type_id) = ctx.importer.import_decl(&mut ctx.arena, provider, key) else {
                return;
            };
            // A function and a namespace of one name (`function assert(); namespace assert {}`,
            // exported together by `export = assert`) are one value: callable, with the
            // namespace's members. They arrive as two keys; whichever comes second is joined to
            // the first instead of replacing it.
            let paired = symbol.and_then(|symbol_id| {
                let existing = ctx.symbols.get(symbol_id)?;
                let other_kind = previous_keys.iter().any(|previous| {
                    provider.decl(*previous).is_some_and(|previous_decl| {
                        matches!(previous_decl.kind, DeclKind::Function | DeclKind::Var)
                            && previous_decl.kind != decl.kind
                    })
                });
                (other_kind && existing != type_id).then_some((symbol_id, existing))
            });
            if let Some((symbol_id, existing)) = paired {
                let combined = ctx
                    .arena
                    .alloc_intersection(vec![existing, type_id])
                    .unwrap_or(type_id);
                ctx.symbols.declare(symbol_id, combined);
            } else if let Some(symbol_id) = symbol {
                if decl.kind == DeclKind::Function
                    && let Some(existing) = ctx.symbols.get(symbol_id)
                    && matches!(
                        ctx.arena.get(existing),
                        crate::types::Type::Function(_) | crate::types::Type::Intersection(_)
                    )
                    && matches!(ctx.arena.get(type_id), crate::types::Type::Function(_))
                {
                    let combined = ctx
                        .arena
                        .alloc_intersection(vec![existing, type_id])
                        .unwrap_or(type_id);
                    ctx.symbols.declare(symbol_id, combined);
                } else {
                    // Two namespace blocks (one of them a module augmentation) are one
                    // object; an earlier key of this name is what makes the current type
                    // the first block's and not something this file declared.
                    let earlier_var = previous_keys.iter().any(|previous| {
                        provider
                            .decl(*previous)
                            .is_some_and(|previous_decl| previous_decl.kind == DeclKind::Var)
                    });
                    let combined = match ctx.symbols.get(symbol_id) {
                        Some(existing)
                            if earlier_var && decl.kind == DeclKind::Var && existing != type_id =>
                        {
                            merge_imported_object_shapes(&mut ctx.arena, existing, type_id)
                        }
                        _ => None,
                    };
                    ctx.symbols.declare(symbol_id, combined.unwrap_or(type_id));
                }
            }
            if decl.kind == DeclKind::Var {
                rewire_class_constructor(ctx, symbol, name);
            }
        }
        // An enum is a type and a value under one name; `import type` brings in the type.
        DeclKind::Enum => {
            let Some((type_position, value_type)) =
                ctx.importer.import_enum(&mut ctx.arena, provider, key)
            else {
                return;
            };
            // An enum another declaration of the same name adds members to (a module
            // augmentation) is one enum: its type is the union of the parts and its value
            // has the members of all of them.
            let earlier_enum = previous_keys.iter().any(|previous| {
                provider
                    .decl(*previous)
                    .is_some_and(|previous_decl| previous_decl.kind == DeclKind::Enum)
            });
            let (type_position, value_type) = if earlier_enum {
                let previous_type = match ctx.namespace.resolve(name, &mut ctx.arena) {
                    crate::namespace::Resolution::Resolved(previous) => Some(previous),
                    _ => None,
                };
                let previous_value = symbol.and_then(|symbol_id| ctx.symbols.get(symbol_id));
                let joined = match previous_type {
                    Some(previous) if previous != type_position => {
                        ctx.arena.alloc_union(vec![previous, type_position])
                    }
                    _ => type_position,
                };
                let joined_value = previous_value
                    .and_then(|previous| {
                        merge_imported_object_shapes(&mut ctx.arena, previous, value_type)
                    })
                    .unwrap_or(value_type);
                (joined, joined_value)
            } else {
                (type_position, value_type)
            };
            ctx.namespace
                .insert_imported(name, type_position, Vec::new());
            if !type_only {
                if let Some(symbol_id) = symbol {
                    ctx.symbols.declare(symbol_id, value_type);
                }
            }
        }
        _ => {}
    }
}

// A function exported with a type predicate (`x is T`, `asserts x is T`) carries it as a hidden
// sibling export (see `exports::PREDICATE_PREFIX`). Reads it and records it for the local
// symbol, so a call of the imported function narrows as one of a local function does.
fn bind_imported_predicate<'ast>(
    ctx: &mut CheckContext<'ast, '_>,
    source: &dyn ImportSource,
    specifier: &str,
    imported: &str,
    symbol: oxc_semantic::SymbolId,
) {
    let hidden = format!("{}{imported}", super::exports::PREDICATE_PREFIX);
    let provider: &dyn DeclProvider = source;
    for key in source.export_keys(specifier, &hidden) {
        let Some(decl) = provider.decl(key) else {
            continue;
        };
        let Some(body) = ctx.importer.import_decl(&mut ctx.arena, provider, key) else {
            continue;
        };
        let crate::types::Type::Tuple(elements) = ctx.arena.get(body).clone() else {
            continue;
        };
        let _ = decl;
        let [marker, claimed] = elements.as_slice() else {
            continue;
        };
        let crate::types::Type::StringLiteral(marker) = ctx.arena.get(marker.type_id).clone()
        else {
            continue;
        };
        let mut parts = marker.split(':');
        let (Some(index), Some(asserts), Some(typed)) = (
            parts.next().and_then(|p| p.parse::<usize>().ok()),
            parts.next(),
            parts.next(),
        ) else {
            continue;
        };
        ctx.type_predicates.insert(
            symbol,
            super::context::TypePredicate {
                param_index: index,
                type_id: (typed == "1").then_some(claimed.type_id),
                asserts: asserts == "1",
            },
        );
    }
}

#[cfg(all(test, feature = "insight-effects"))]
mod origin_tests {
    use crate::bridge::{FileEnv, check_file};
    use crate::keys::DeclKey;
    use crate::portable::{DeclProvider, ImportSource, PortableDecl};
    use crate::types::FileId;
    use std::sync::Arc;

    struct Source {
        key: DeclKey,
    }

    impl DeclProvider for Source {
        fn decl(&self, _key: DeclKey) -> Option<Arc<PortableDecl>> {
            None
        }
    }

    impl ImportSource for Source {
        fn export_keys(&self, specifier: &str, name: &str) -> Vec<DeclKey> {
            if specifier == "./a" && name == "f" {
                vec![self.key]
            } else {
                Vec::new()
            }
        }
    }

    #[test]
    fn a_named_value_import_records_the_declaration_it_resolves_to() {
        let source = Source {
            key: DeclKey::builtin("f"),
        };
        let mut arena = crate::arena::TypeArena::new();
        let env = FileEnv {
            imports: Some(&source),
            ..FileEnv::default()
        };
        let checked = check_file(
            "import { f } from \"./a\";\nexport const g = f;\n",
            "t.ts",
            FileId::ROOT,
            &mut arena,
            env,
        )
        .expect("checks")
        .expect("checked");
        let origins = &checked.1.import_origins;
        assert_eq!(origins.len(), 1, "{origins:?}");
        assert_eq!(origins[0].1, vec![source.key]);
    }
}
