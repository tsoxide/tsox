// Problem: a declaration file needs the type of every export, and Oxc's isolated declarations
// prints one only where the source says it or a literal shows it.
// Picked: run it on the source as written. Where that fails, write the inferred types into the
// source first and run it again. The caller passes only types it can print without naming
// anything the file may not have in scope.
// Cost: an export whose inferred type names another declaration needs an annotation,
// and the file then gets no declarations instead of wrong ones.

use std::collections::{HashMap, HashSet};

use oxc_allocator::Allocator;
use oxc_ast::ast::*;
use oxc_codegen::Codegen;
use oxc_isolated_declarations::{IsolatedDeclarations, IsolatedDeclarationsOptions};
use oxc_parser::Parser;
use oxc_span::{GetSpan, SourceType};

use crate::EmitError;

/// The `.d.ts` of one file. `inferred` maps a top-level variable or function (by name) to the
/// printed type of the variable, or of what the function returns.
pub fn emit_dts(
    source: &str,
    file_name: &str,
    inferred: &HashMap<String, String>,
) -> Result<String, EmitError> {
    let first = declarations_of(source, file_name);
    if first.is_ok() || inferred.is_empty() {
        return first;
    }
    declarations_of(&annotated(source, file_name, inferred), file_name)
}

fn source_type(file_name: &str) -> SourceType {
    SourceType::from_path(file_name).unwrap_or_else(|_| SourceType::default().with_typescript(true))
}

fn declarations_of(source: &str, file_name: &str) -> Result<String, EmitError> {
    let allocator = Allocator::default();
    let parsed = Parser::new(&allocator, source, source_type(file_name)).parse();
    if parsed.diagnostics.has_errors() {
        return Err(EmitError::Parse("the file does not parse".into()));
    }
    let built = IsolatedDeclarations::new(&allocator, IsolatedDeclarationsOptions::default())
        .build(&parsed.program);
    if built.diagnostics.has_errors() {
        let mut messages: Vec<String> = built
            .diagnostics
            .errors()
            .map(ToString::to_string)
            .collect();
        messages.dedup();
        return Err(EmitError::Declaration(messages.join("; ")));
    }
    Ok(Codegen::new().build(&built.program).code)
}

fn annotated(source: &str, file_name: &str, inferred: &HashMap<String, String>) -> String {
    let allocator = Allocator::default();
    let program = Parser::new(&allocator, source, source_type(file_name))
        .parse()
        .program;
    let declarations: Vec<&Statement<'_>> = program.body.iter().collect();
    // An overloaded function's implementation signature is not part of its type.
    let mut seen = HashSet::new();
    let mut overloaded = HashSet::new();
    for statement in &declarations {
        if let Some(Declaration::FunctionDeclaration(f)) = declaration_of(statement) {
            if let Some(id) = &f.id {
                if !seen.insert(id.name.as_str()) {
                    overloaded.insert(id.name.as_str());
                }
            }
        }
    }
    let mut insertions: Vec<(usize, String)> = Vec::new();
    for statement in &declarations {
        match declaration_of(statement) {
            Some(Declaration::FunctionDeclaration(f)) => {
                let Some(id) = &f.id else { continue };
                if f.return_type.is_some() || f.generator || overloaded.contains(id.name.as_str()) {
                    continue;
                }
                let fits = |ty: &&String| !f.r#async || ty.starts_with("Promise<");
                if let Some(ty) = inferred.get(id.name.as_str()).filter(fits) {
                    insertions.push((f.params.span.end as usize, format!(": {ty}")));
                }
            }
            Some(Declaration::VariableDeclaration(v)) => {
                for d in &v.declarations {
                    let BindingPattern::BindingIdentifier(id) = &d.id else {
                        continue;
                    };
                    let literal = d.init.as_ref().is_some_and(Expression::is_literal);
                    if d.type_annotation.is_some() || literal {
                        continue;
                    }
                    if let Some(ty) = inferred.get(id.name.as_str()) {
                        // `const v = E.A` is the member's own type, not the whole enum's.
                        let member = d
                            .init
                            .as_ref()
                            .filter(|_| v.kind.is_const())
                            .map(|init| {
                                &source[init.span().start as usize..init.span().end as usize]
                            })
                            .filter(|text| {
                                text.strip_prefix(ty.as_str())
                                    .and_then(|rest| rest.strip_prefix('.'))
                                    .is_some_and(|m| {
                                        m.chars().all(|c| c.is_alphanumeric() || c == '_')
                                    })
                            });
                        let ty = member.unwrap_or(ty);
                        insertions.push((id.span().end as usize, format!(": {ty}")));
                    }
                }
            }
            _ => {}
        }
    }
    insertions.sort_by_key(|(at, _)| std::cmp::Reverse(*at));
    let mut out = source.to_owned();
    for (at, text) in insertions {
        out.insert_str(at, &text);
    }
    out
}

fn declaration_of<'a, 'b>(statement: &'b Statement<'a>) -> Option<&'b Declaration<'a>> {
    match statement {
        Statement::ExportDeclaration(export) => Some(&export.declaration),
        other => other.as_declaration(),
    }
}
