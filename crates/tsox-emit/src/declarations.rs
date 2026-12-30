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
use oxc_codegen::{Codegen, CodegenOptions};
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
    source_map: bool,
) -> Result<Declarations, EmitError> {
    let mut printed = declarations_of(source, file_name, source_map);
    if printed.is_err() {
        printed = declarations_of(
            &annotated(source, file_name, inferred),
            file_name,
            source_map,
        );
    }
    printed.map(|mut out| {
        out.code = repaired(&out.code, source);
        out
    })
}

fn source_type(file_name: &str) -> SourceType {
    SourceType::from_path(file_name).unwrap_or_else(|_| SourceType::default().with_typescript(true))
}

/// A declaration file and, when asked for, its source map. Columns after an annotation the
/// checker supplied are those of the annotated line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Declarations {
    pub code: String,
    pub map: Option<String>,
}

fn declarations_of(
    source: &str,
    file_name: &str,
    source_map: bool,
) -> Result<Declarations, EmitError> {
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
    let printed = Codegen::new()
        .with_options(CodegenOptions {
            source_map_path: source_map.then(|| file_name.into()),
            ..crate::layout()
        })
        .build(&built.program);
    Ok(Declarations {
        code: printed.code,
        map: printed.map.map(|map| map.to_json_string()),
    })
}

// Where Oxc prints other than tsc does: an `export {}` as all a namespace holds, a
// declaration left over from an empty binding pattern, and the `export` of `export import`.
fn repaired(code: &str, source: &str) -> String {
    let mut lines: Vec<String> = Vec::new();
    let mut dropped = false;
    let mut all = code.lines().peekable();
    while let Some(line) = all.next() {
        let text = line.trim();
        if matches!(text, "export declare const;" | "declare const;") {
            dropped = true;
            continue;
        }
        if text == "export {};"
            && lines.last().is_some_and(|last| last.ends_with('{'))
            && all.peek().is_some_and(|next| next.trim() == "}")
        {
            let close = all.next().unwrap_or("}").trim();
            if let Some(last) = lines.last_mut() {
                last.push_str(close);
            }
            continue;
        }
        let exported = text.strip_prefix("import ").is_some_and(|rest| {
            rest.split_once(" =")
                .is_some_and(|(name, _)| source.contains(&format!("export import {name} =")))
        });
        if exported {
            lines.push(line.replacen("import ", "export import ", 1));
        } else {
            lines.push(line.to_owned());
        }
    }
    // Without the declaration that exported nothing, the file must remain a module.
    if dropped && !lines.iter().any(|line| line.starts_with("export ")) {
        lines.push("export {};".to_owned());
    }
    let mut out = lines.join("\n");
    out.push('\n');
    out
}

fn annotated(source: &str, file_name: &str, inferred: &HashMap<String, String>) -> String {
    let allocator = Allocator::default();
    let program = Parser::new(&allocator, source, source_type(file_name))
        .parse()
        .program;
    let mut insertions: Vec<(usize, String)> = Vec::new();
    annotate(&program.body, source, inferred, true, &mut insertions);
    insertions.sort_by_key(|(at, _)| std::cmp::Reverse(*at));
    let mut out = source.to_owned();
    for (at, text) in insertions {
        out.insert_str(at, &text);
    }
    out
}

// The annotations one statement list lacks. A top-level name is looked up by name; anything
// inside a namespace or a class by where it starts.
fn annotate(
    statements: &[Statement<'_>],
    source: &str,
    inferred: &HashMap<String, String>,
    top: bool,
    insertions: &mut Vec<(usize, String)>,
) {
    // An overloaded function's implementation signature is not part of its type.
    let mut seen = HashSet::new();
    let mut overloaded = HashSet::new();
    for statement in statements {
        if let Some(Declaration::FunctionDeclaration(f)) = declaration_of(statement) {
            if let Some(id) = &f.id {
                if !seen.insert(id.name.as_str()) {
                    overloaded.insert(id.name.as_str());
                }
            }
        }
    }
    let look = |name: &str, at: u32| {
        if top {
            inferred.get(name)
        } else {
            inferred.get(&format!("@{at}"))
        }
    };
    for statement in statements {
        match declaration_of(statement) {
            Some(Declaration::FunctionDeclaration(f)) => {
                let Some(id) = &f.id else { continue };
                if overloaded.contains(id.name.as_str()) {
                    continue;
                }
                let found = if top {
                    inferred.get(id.name.as_str())
                } else {
                    None
                };
                annotate_return(f, found, inferred, insertions);
            }
            Some(Declaration::ClassDeclaration(class)) => {
                for element in &class.body.body {
                    if let ClassElement::PropertyDefinition(prop) = element {
                        annotate_property(prop, source, inferred, insertions);
                    }
                    let ClassElement::MethodDefinition(method) = element else {
                        continue;
                    };
                    if matches!(
                        method.kind,
                        MethodDefinitionKind::Method | MethodDefinitionKind::Get
                    ) {
                        annotate_return(&method.value, None, inferred, insertions);
                    }
                }
            }
            Some(Declaration::TSNamespaceDeclaration(namespace)) => {
                let mut body = &namespace.body;
                while let TSNamespaceDeclarationBody::TSNamespaceDeclaration(inner) = body {
                    body = &inner.body;
                }
                if let TSNamespaceDeclarationBody::TSModuleBlock(block) = body {
                    annotate(&block.body, source, inferred, false, insertions);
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
                    // A variable declared with nothing to go by is `any`, as tsc writes it.
                    if d.init.is_none() {
                        if !v.declare {
                            insertions.push((id.span().end as usize, ": any".to_owned()));
                        }
                        continue;
                    }
                    if let Some(ty) = look(id.name.as_str(), id.span.start) {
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
}

fn annotate_property(
    prop: &PropertyDefinition<'_>,
    source: &str,
    inferred: &HashMap<String, String>,
    insertions: &mut Vec<(usize, String)>,
) {
    if prop.type_annotation.is_some() || prop.value.as_ref().is_none_or(Expression::is_literal) {
        return;
    }
    let Some(ty) = inferred.get(&format!("@{}", prop.span.start)) else {
        return;
    };
    // After the name, and after `?` or `!` where there is one.
    let mut at = prop.key.span().end as usize;
    if prop.computed {
        return;
    }
    if source[at..].starts_with(['?', '!']) {
        at += 1;
    }
    insertions.push((at, format!(": {ty}")));
}

// A parameter of a declaration with no annotation and no default is `any`.
fn annotate_parameters(params: &FormalParameters<'_>, insertions: &mut Vec<(usize, String)>) {
    for param in &params.items {
        let BindingPattern::BindingIdentifier(id) = &param.pattern else {
            continue;
        };
        if param.type_annotation.is_some() || param.initializer.is_some() {
            continue;
        }
        let at = id.span.end as usize + usize::from(param.optional);
        insertions.push((at, ": any".to_owned()));
    }
    if let Some(rest) = &params.rest
        && rest.type_annotation.is_none()
        && let BindingPattern::BindingIdentifier(id) = &rest.rest.argument
    {
        insertions.push((id.span.end as usize, ": any[]".to_owned()));
    }
}

// `named` is what the export pass says the function returns; the body pass answers otherwise.
fn annotate_return(
    f: &Function<'_>,
    named: Option<&String>,
    inferred: &HashMap<String, String>,
    insertions: &mut Vec<(usize, String)>,
) {
    annotate_parameters(&f.params, insertions);
    if f.return_type.is_some() || f.generator || f.body.is_none() {
        return;
    }
    let ty = match named {
        Some(ty) if !f.r#async || ty.starts_with("Promise<") => ty.clone(),
        _ => {
            let Some(ty) = inferred.get(&format!("@{}", f.span.start)) else {
                return;
            };
            if f.r#async && !ty.starts_with("Promise<") {
                format!("Promise<{ty}>")
            } else {
                ty.clone()
            }
        }
    };
    insertions.push((f.params.span.end as usize, format!(": {ty}")));
}

fn declaration_of<'a, 'b>(statement: &'b Statement<'a>) -> Option<&'b Declaration<'a>> {
    match statement {
        Statement::ExportDeclaration(export) => Some(&export.declaration),
        other => other.as_declaration(),
    }
}
