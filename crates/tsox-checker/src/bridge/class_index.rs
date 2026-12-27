//! TS2411 for a class: each instance member it writes must fit its own index signatures.

use oxc_ast::ast::{
    Class, ClassElement, Expression, MethodDefinitionKind, PropertyKey, Statement, TSType,
};
use oxc_span::{GetSpan, Span};

use super::*;
use crate::type_annotation::resolve_type_annotation;

pub(super) fn check_class_index_signatures<'ast>(
    class: &'ast Class<'ast>,
    source: &str,
    ctx: &mut CheckContext<'ast, '_>,
) {
    if class.type_parameters.is_some() {
        return;
    }
    let mut string_index = None;
    let mut number_index = None;
    for element in &class.body.body {
        let ClassElement::TSIndexSignature(signature) = element else {
            continue;
        };
        if signature.r#static {
            continue;
        }
        let slot = match &signature.parameter.type_annotation.type_annotation {
            TSType::TSStringKeyword(_) => &mut string_index,
            TSType::TSNumberKeyword(_) => &mut number_index,
            _ => continue,
        };
        *slot = resolve_type_annotation(
            &signature.type_annotation,
            &mut ctx.namespace,
            &mut ctx.arena,
        );
    }
    if string_index.is_none() && number_index.is_none() {
        return;
    }
    for element in &class.body.body {
        let (key, computed, own) = match element {
            ClassElement::PropertyDefinition(property)
                if !property.r#static && !property.optional =>
            {
                let own = property.type_annotation.as_ref().and_then(|annotation| {
                    resolve_type_annotation(annotation, &mut ctx.namespace, &mut ctx.arena)
                });
                (&property.key, property.computed, own)
            }
            ClassElement::MethodDefinition(method)
                if !method.r#static && method.kind == MethodDefinitionKind::Get =>
            {
                let own = match &method.value.return_type {
                    Some(annotation) => {
                        resolve_type_annotation(annotation, &mut ctx.namespace, &mut ctx.arena)
                    }
                    None => constructed_type(&method.value, ctx),
                };
                (&method.key, method.computed, own)
            }
            _ => continue,
        };
        let Some(own) = own else {
            continue;
        };
        let Some((name, numeric, span)) = member_name(key, computed, source) else {
            continue;
        };
        for (index, label) in [
            (string_index, "string"),
            (number_index.filter(|_| numeric), "number"),
        ] {
            let Some(index) = index else { continue };
            if !crate::subtyping::is_subtype(&ctx.arena, own, index) {
                ctx.error(
                    crate::diagnostic_messages::messages::property_not_assignable_to_index(
                        &ctx.arena, &name, own, label, index,
                    ),
                    span,
                );
            }
        }
    }
}

// The instance type of a getter whose whole body is `return new C(..)` for a plain class `C`.
fn constructed_type<'ast>(
    function: &'ast oxc_ast::ast::Function<'ast>,
    ctx: &mut CheckContext<'ast, '_>,
) -> Option<crate::arena::TypeId> {
    let [Statement::ReturnStatement(statement)] = function.body.as_ref()?.statements.as_slice()
    else {
        return None;
    };
    let Some(Expression::NewExpression(new)) = &statement.argument else {
        return None;
    };
    let Expression::Identifier(class) = &new.callee else {
        return None;
    };
    match ctx.namespace.resolve(&class.name, &mut ctx.arena) {
        crate::namespace::Resolution::Resolved(instance) => Some(instance),
        _ => None,
    }
}

// The name tsc prints for a member, whether a number index covers it, and where to report. A
// computed key is shown as written; a symbol or other key is left alone.
fn member_name(
    key: &PropertyKey<'_>,
    computed: bool,
    source: &str,
) -> Option<(String, bool, Span)> {
    if !computed {
        let name = key.static_name()?.into_owned();
        let numeric = name.parse::<f64>().is_ok();
        return Some((name, numeric, key.span()));
    }
    let numeric = match key {
        PropertyKey::StringLiteral(literal) => literal.value.parse::<f64>().is_ok(),
        PropertyKey::NumericLiteral(_) => true,
        PropertyKey::BinaryExpression(binary) => {
            matches!(binary.left, Expression::NumericLiteral(_))
                && matches!(binary.right, Expression::NumericLiteral(_))
        }
        _ => return None,
    };
    let inner = key.span();
    let start = source[..inner.start as usize].rfind('[')?;
    let end = inner.end as usize + source[inner.end as usize..].find(']')? + 1;
    let written = source[start..end].to_string();
    Some((written, numeric, Span::new(start as u32, end as u32)))
}
