//! The names a file declares, imports and exports at its top level, which is what naming a
//! type in a declaration file depends on.

use std::collections::{HashMap, HashSet};

use oxc_allocator::Allocator;
use oxc_ast::ast::*;
use oxc_parser::Parser;
use oxc_span::SourceType;

#[derive(Debug, Default)]
pub struct ModuleFacts {
    /// The file has `import` or `export`, so its declarations are not global.
    pub is_module: bool,
    /// Every name the top level binds, imports included.
    pub declared: HashSet<String>,
    /// Declarations another module can name as `import("...").X`.
    pub exported: HashSet<String>,
    /// Imports that keep their name, with the specifier each comes from.
    pub imports: HashMap<String, String>,
}

pub fn module_facts(source: &str, file_name: &str) -> ModuleFacts {
    let allocator = Allocator::default();
    let source_type = SourceType::from_path(file_name)
        .unwrap_or_else(|_| SourceType::default().with_typescript(true));
    let program = Parser::new(&allocator, source, source_type).parse().program;
    let mut facts = ModuleFacts::default();
    for statement in &program.body {
        facts.is_module |= statement.as_module_declaration().is_some();
        match statement {
            Statement::ExportDeclaration(export) => {
                if let Some(name) = name_of(&export.declaration) {
                    facts.declared.insert(name.clone());
                    facts.exported.insert(name);
                }
            }
            Statement::ExportNamedDeclaration(export) => {
                for s in &export.specifiers {
                    if s.local.name() == s.exported.name() {
                        facts.exported.insert(s.local.name().to_string());
                    }
                }
            }
            Statement::ImportDeclaration(import) => {
                for s in import.specifiers.iter().flatten() {
                    let local = s.local().name.to_string();
                    if let ImportDeclarationSpecifier::ImportSpecifier(named) = s {
                        if named.imported.name() == local.as_str() {
                            facts
                                .imports
                                .insert(local.clone(), import.source.value.to_string());
                        }
                    }
                    facts.declared.insert(local);
                }
            }
            other => {
                if let Some(name) = other.as_declaration().and_then(name_of) {
                    facts.declared.insert(name);
                }
            }
        }
    }
    facts
}

fn name_of(declaration: &Declaration<'_>) -> Option<String> {
    match declaration {
        Declaration::ClassDeclaration(c) => c.id.as_ref().map(|id| id.name.to_string()),
        Declaration::TSInterfaceDeclaration(i) => Some(i.id.name.to_string()),
        Declaration::TSTypeAliasDeclaration(a) => Some(a.id.name.to_string()),
        Declaration::TSEnumDeclaration(e) => Some(e.id.name.to_string()),
        _ => None,
    }
}
