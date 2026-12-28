//! TS2394: an overload signature its implementation signature does not fit.
//!
//! Only what two written annotations show is compared, and nothing generic, so an overload tsc
//! accepts is never reported: a parameter or return left unannotated or unresolved passes.

use oxc_ast::ast::{Class, ClassElement, Declaration, Function, Program, Statement};
use oxc_span::{GetSpan, Span};

use super::*;
use crate::type_annotation::resolve_type_annotation;

pub(super) fn report_incompatible_overloads<'ast>(
    program: &'ast Program<'ast>,
    ctx: &mut CheckContext<'ast, '_>,
) {
    let mut overloads: Vec<(&str, &Function<'_>)> = Vec::new();
    for statement in &program.body {
        let (function, class) = match statement {
            Statement::FunctionDeclaration(function) => (Some(&**function), None),
            Statement::ClassDeclaration(class) => (None, Some(&**class)),
            Statement::ExportDeclaration(export) => match &export.declaration {
                Declaration::FunctionDeclaration(function) => (Some(&**function), None),
                Declaration::ClassDeclaration(class) => (None, Some(&**class)),
                _ => (None, None),
            },
            _ => (None, None),
        };
        if let Some(class) = class {
            check_class(class, ctx);
        }
        let Some((function, name)) = function.and_then(|f| Some((f, f.id.as_ref()?))) else {
            overloads.clear();
            continue;
        };
        overloads.retain(|(other, _)| *other == name.name.as_str());
        if function.body.is_none() {
            overloads.push((name.name.as_str(), function));
            continue;
        }
        for (_, overload) in std::mem::take(&mut overloads) {
            if let Some(id) = &overload.id
                && !fits(overload, function, ctx)
            {
                report(id.span, ctx);
                break;
            }
        }
    }
}

fn check_class<'ast>(class: &'ast Class<'ast>, ctx: &mut CheckContext<'ast, '_>) {
    if class.type_parameters.is_some() {
        return;
    }
    let mut overloads: Vec<(String, bool, Span, &Function<'_>)> = Vec::new();
    for element in &class.body.body {
        let ClassElement::MethodDefinition(method) = element else {
            overloads.clear();
            continue;
        };
        // A getter and setter of one name are a pair, not overloads.
        if method.kind.is_accessor() {
            overloads.clear();
            continue;
        }
        let Some(name) = method.key.static_name() else {
            overloads.clear();
            continue;
        };
        overloads.retain(|(other, is_static, ..)| *other == name && *is_static == method.r#static);
        if method.value.body.is_none() {
            overloads.push((
                name.to_string(),
                method.r#static,
                method.key.span(),
                &method.value,
            ));
            continue;
        }
        for (.., span, overload) in std::mem::take(&mut overloads) {
            if !fits(overload, &method.value, ctx) {
                report(span, ctx);
                break;
            }
        }
    }
}

fn report(span: Span, ctx: &mut CheckContext<'_, '_>) {
    ctx.error(
        crate::diagnostic_messages::messages::overload_not_compatible(),
        span,
    );
}

fn fits<'ast>(
    overload: &'ast Function<'ast>,
    implementation: &'ast Function<'ast>,
    ctx: &mut CheckContext<'ast, '_>,
) -> bool {
    if overload.type_parameters.is_some() || implementation.type_parameters.is_some() {
        return true;
    }
    let required = implementation
        .params
        .items
        .iter()
        .take_while(|param| !param.optional && param.initializer.is_none())
        .count();
    if overload.params.rest.is_none() && required > overload.params.items.len() {
        return false;
    }
    let params = overload
        .params
        .items
        .iter()
        .zip(&implementation.params.items);
    for (ours, theirs) in params {
        if let (Some(ours), Some(theirs)) = (&ours.type_annotation, &theirs.type_annotation)
            && !related(ours, theirs, false, ctx)
        {
            return false;
        }
    }
    match (&overload.return_type, &implementation.return_type) {
        (Some(ours), Some(theirs)) => related(ours, theirs, true, ctx),
        _ => true,
    }
}

// Whether either written type is assignable to the other. An overload returning `void` takes
// any implementation return.
fn related<'ast>(
    overload: &'ast oxc_ast::ast::TSTypeAnnotation<'ast>,
    implementation: &'ast oxc_ast::ast::TSTypeAnnotation<'ast>,
    is_return: bool,
    ctx: &mut CheckContext<'ast, '_>,
) -> bool {
    if is_return
        && matches!(
            overload.type_annotation,
            oxc_ast::ast::TSType::TSVoidKeyword(_)
        )
    {
        return true;
    }
    let ours = resolve_type_annotation(overload, &mut ctx.namespace, &mut ctx.arena);
    let theirs = resolve_type_annotation(implementation, &mut ctx.namespace, &mut ctx.arena);
    let (Some(ours), Some(theirs)) = (ours, theirs) else {
        return true;
    };
    ctx.is_assignable_instantiating(ours, theirs) || ctx.is_assignable_instantiating(theirs, ours)
}
