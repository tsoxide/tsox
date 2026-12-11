use oxc_ast::ast::{
    BindingPattern, Expression, FormalParameters, Statement, TSSignature, TSTupleElement, TSType,
    TSTypeName,
};
use oxc_semantic::Scoping;
use oxc_span::{GetSpan, Span};

use crate::namespace::TypeNamespace;

use super::super::context::CheckContext;
use super::super::unresolved_names::is_unresolved_type_name;

pub(super) fn push_unsupported(stmt: &Statement, ctx: &mut CheckContext<'_, '_>) {
    let kind = stmt_kind_name(stmt);
    tracing::trace!(kind, "unsupported statement kind");
    ctx.warning(
        crate::diagnostic_messages::messages::unimplemented_statement_kind(kind),
        stmt.span(),
    );
}

fn stmt_kind_name(stmt: &Statement) -> &'static str {
    match stmt {
        Statement::ImportDeclaration(_) => "ImportDeclaration",
        _ => "Other",
    }
}

// Used by control_flow.rs to decide whether an if branch's narrowing should
// survive past the whole if statement. `if (x === null) return; ... x.prop`
// depends on this: since the consequent branch always exits, only the else
// branch's narrowing (x is non-null) can reach code after the if, and that
// narrowing should carry forward rather than be discarded at the closing brace.
pub fn statement_always_exits(stmt: &Statement) -> bool {
    match stmt {
        Statement::ReturnStatement(_) | Statement::ThrowStatement(_) => true,
        Statement::BlockStatement(block) => block.body.last().is_some_and(statement_always_exits),
        Statement::IfStatement(if_stmt) => match &if_stmt.alternate {
            Some(alternate) => {
                statement_always_exits(&if_stmt.consequent) && statement_always_exits(alternate)
            }
            None => false,
        },
        _ => false,
    }
}

// Whether nothing after `stmt` in the same statement list can run, because it returns,
// throws, breaks or continues. statement_always_exits above answers the same question
// for the unreachable-code report and is left as it was; this one also counts `break`
// and `continue` and sees through `try`, which is what narrowing needs: a branch that
// ends in `break` hands its state to the loop's exit, and contributes nothing to the
// statement after the `if`.
pub fn statement_leaves_flow(stmt: &Statement) -> bool {
    match stmt {
        Statement::ReturnStatement(_)
        | Statement::ThrowStatement(_)
        | Statement::BreakStatement(_)
        | Statement::ContinueStatement(_) => true,
        Statement::BlockStatement(block) => block.body.last().is_some_and(statement_leaves_flow),
        Statement::IfStatement(if_stmt) => match &if_stmt.alternate {
            Some(alternate) => {
                statement_leaves_flow(&if_stmt.consequent) && statement_leaves_flow(alternate)
            }
            None => false,
        },
        Statement::TryStatement(try_stmt) => {
            let finalizer_leaves = try_stmt
                .finalizer
                .as_ref()
                .is_some_and(|finalizer| finalizer.body.last().is_some_and(statement_leaves_flow));
            let block_leaves = try_stmt
                .block
                .body
                .last()
                .is_some_and(statement_leaves_flow);
            let handler_leaves = try_stmt
                .handler
                .as_ref()
                .is_none_or(|handler| handler.body.body.last().is_some_and(statement_leaves_flow));
            finalizer_leaves || (block_leaves && handler_leaves)
        }
        _ => false,
    }
}

// The same question as `statement_leaves_flow`, but also recognizes a bare call to a function
// declared `: never` as ending the flow. `if (x === undefined) fail(); x.length` depends on this:
// `fail()` never returns, so the consequent leaves the flow, and narrowing then drops the
// `undefined` arm of `x` on the fall-through. The syntactic `statement_leaves_flow` cannot see
// this (an `ExpressionStatement` is not a return/throw), so the ctx-aware form is used wherever a
// `CheckContext` is in scope. `never_functions` is the symbol set `reachability::never_functions`
// collected for this file; a call's callee is resolved through `scoping` to its symbol.
pub fn statement_leaves_flow_with(
    scoping: &Scoping,
    ctx: &CheckContext<'_, '_>,
    stmt: &Statement,
) -> bool {
    if statement_leaves_flow(stmt) {
        return true;
    }
    let stmt = match stmt {
        Statement::LabeledStatement(labeled) => &labeled.body,
        other => other,
    };
    let Statement::ExpressionStatement(expr_stmt) = stmt else {
        return false;
    };
    is_never_call(scoping, ctx, &expr_stmt.expression)
}

fn is_never_call(
    scoping: &Scoping,
    ctx: &CheckContext<'_, '_>,
    expression: &Expression<'_>,
) -> bool {
    if ctx.never_functions.is_empty() {
        return false;
    }
    let Expression::CallExpression(call) = skip_parens(expression) else {
        return false;
    };
    if call.optional {
        return false;
    }
    let Expression::Identifier(callee) = skip_parens(&call.callee) else {
        return false;
    };
    callee
        .reference_id
        .get()
        .and_then(|reference| scoping.get_reference(reference).symbol_id())
        .is_some_and(|symbol| ctx.never_functions.contains(&symbol))
}

fn skip_parens<'e, 'a>(mut expression: &'e Expression<'a>) -> &'e Expression<'a> {
    while let Expression::ParenthesizedExpression(parens) = expression {
        expression = &parens.expression;
    }
    expression
}

// Reports every parameter with no type annotation and no default value as an
// implicit `any`, the same condition tsc reports under noImplicitAny. Callers
// decide *where* this applies: it is only called for parameter lists that can
// never receive a contextual type (function declarations, class constructors
// and methods, and arrow or function expressions used as the initializer of an
// unannotated variable). An arrow passed as a call argument is deliberately not
// reported, since tsc would type its parameters from the callee's signature and
// this checker does not do contextual typing yet.
//
// A destructured parameter, a parameter with a default (`x = 1`), and a rest
// parameter are skipped: tsc infers from the default, and reports the other two
// under different diagnostics.
pub(in crate::bridge) fn report_implicit_any_params(
    params: &FormalParameters,
    ctx: &mut CheckContext<'_, '_>,
) {
    if !ctx.option(crate::check_options::OptionField::NoImplicitAny) {
        return;
    }
    for param in &params.items {
        // Problem: the comment above promised that a default skips the report, but only the
        // annotation was tested, so `y = false` and `foo = {}` read as implicit any, though
        // tsc types them from the default.
        if param.type_annotation.is_some() || param.initializer.is_some() {
            continue;
        }
        let BindingPattern::BindingIdentifier(id) = &param.pattern else {
            let mut found = Vec::new();
            implicit_any_bindings(&param.pattern, &mut found);
            for (name, span) in found {
                ctx.error(
                    crate::diagnostic_messages::messages::binding_element_implicitly_any(&name),
                    span,
                );
            }
            continue;
        };
        ctx.error_once(
            crate::diagnostic_messages::messages::parameter_implicitly_any(&id.name),
            id.span,
        );
    }
    // A rest parameter with no type is the same code (TS7006) with tsc's rest wording,
    // which the items loop above does not reach. A destructured rest (`...[a, b]`)
    // reports its binding elements instead (TS7031), as a destructured parameter does.
    if let Some(rest) = &params.rest {
        if rest.type_annotation.is_some() {
            return;
        }
        match &rest.rest.argument {
            BindingPattern::BindingIdentifier(id) => {
                // tsc reports the rest parameter as a whole, starting at its `...`.
                ctx.error(
                    crate::diagnostic_messages::messages::rest_parameter_implicitly_any(&id.name),
                    rest.span,
                );
            }
            pattern => {
                let mut found = Vec::new();
                implicit_any_bindings(pattern, &mut found);
                for (name, span) in found {
                    ctx.error(
                        crate::diagnostic_messages::messages::binding_element_implicitly_any(&name),
                        span,
                    );
                }
            }
        }
    }
}

// The names bound by a destructuring parameter that has neither a type nor a default: each
// is a binding element with no type (TS7031). A default on an element or on a nested pattern
// gives its names a type, so those are skipped.
pub(in crate::bridge) fn implicit_any_bindings(
    pattern: &BindingPattern,
    out: &mut Vec<(String, oxc_span::Span)>,
) {
    match pattern {
        BindingPattern::BindingIdentifier(id) => out.push((id.name.to_string(), id.span)),
        BindingPattern::ObjectPattern(object) => {
            for property in &object.properties {
                implicit_any_bindings(&property.value, out);
            }
            // An object rest (`{ a, ...rest }`) is not reported: tsc gives it no implicit any.
        }
        BindingPattern::ArrayPattern(array) => {
            for element in array.elements.iter().flatten() {
                implicit_any_bindings(element, out);
            }
            if let Some(rest) = &array.rest {
                implicit_any_bindings(&rest.argument, out);
            }
        }
        BindingPattern::AssignmentPattern(_) => {}
    }
}

// The type written inside a tuple element: `A`, `A?`, `...A[]` and `name: A` all hold one.
fn tuple_element_type<'b, 'a>(element: &'b TSTupleElement<'a>) -> Option<&'b TSType<'a>> {
    match element {
        TSTupleElement::TSOptionalType(optional) => Some(&optional.type_annotation),
        TSTupleElement::TSRestType(rest) => Some(&rest.type_annotation),
        other => match other.as_ts_type()? {
            TSType::TSNamedTupleMember(member) => tuple_element_type(&member.element_type),
            ty => Some(ty),
        },
    }
}

// Finds the first type name in an annotation that genuinely does not exist, as
// opposed to one that exists but this checker cannot represent. A name counts as
// missing only if oxc's own scope analysis resolved it to no declaration at all
// (which also correctly covers imports, exported declarations and type
// parameters that have gone out of scope), it is not in this checker's own
// namespace, and (outside configured projects) it is not a lib.d.ts global.
// Anything else that fails to resolve is an unsupported construct, and stays a warning.
pub(super) fn find_unresolved_type_name(
    ty: &TSType,
    scoping: &Scoping,
    namespace: &TypeNamespace,
    allow_legacy_library_fallback: bool,
) -> Option<(String, Span)> {
    match ty {
        TSType::TSTypeReference(reference) => {
            let TSTypeName::IdentifierReference(id) = &reference.type_name else {
                return None;
            };
            let is_missing =
                is_unresolved_type_name(id, scoping, namespace, allow_legacy_library_fallback);
            is_missing.then(|| (id.name.to_string(), id.span))
        }
        TSType::TSArrayType(array) => find_unresolved_type_name(
            &array.element_type,
            scoping,
            namespace,
            allow_legacy_library_fallback,
        ),
        TSType::TSTupleType(tuple) => tuple.element_types.iter().find_map(|element| {
            let ty = tuple_element_type(element)?;
            find_unresolved_type_name(ty, scoping, namespace, allow_legacy_library_fallback)
        }),
        TSType::TSUnionType(union) => union.types.iter().find_map(|member| {
            find_unresolved_type_name(member, scoping, namespace, allow_legacy_library_fallback)
        }),
        TSType::TSIntersectionType(intersection) => intersection.types.iter().find_map(|member| {
            find_unresolved_type_name(member, scoping, namespace, allow_legacy_library_fallback)
        }),
        TSType::TSTypeLiteral(literal) => literal.members.iter().find_map(|member| {
            let TSSignature::TSPropertySignature(property) = member else {
                return None;
            };
            let annotation = property.type_annotation.as_ref()?;
            find_unresolved_type_name(
                &annotation.type_annotation,
                scoping,
                namespace,
                allow_legacy_library_fallback,
            )
        }),
        TSType::TSFunctionType(func) => func
            .params
            .items
            .iter()
            .find_map(|param| {
                let annotation = param.type_annotation.as_ref()?;
                find_unresolved_type_name(
                    &annotation.type_annotation,
                    scoping,
                    namespace,
                    allow_legacy_library_fallback,
                )
            })
            .or_else(|| {
                find_unresolved_type_name(
                    &func.return_type.type_annotation,
                    scoping,
                    namespace,
                    allow_legacy_library_fallback,
                )
            }),
        _ => None,
    }
}

// JavaScript files are not judged for implicit any here: their types can come from JSDoc, which
// this checker does not read.
pub(in crate::bridge) fn is_javascript_file_name(file_name: &str) -> bool {
    crate::bridge::declare::is_javascript_file(file_name)
}
