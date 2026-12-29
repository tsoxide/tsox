use oxc_ast::ast::{Class, Program, Statement};
use oxc_span::GetSpan;

use crate::namespace::Resolution;

use super::class_index::check_class_index_signatures;
use super::context::CheckContext;

// `class C implements I`: the instance type of C must be assignable to I (TS2420). Only a
// class and an interface that both resolve completely are compared, so a shape this checker
// cannot see never produces a report; the cost is that such a class goes unchecked.
pub fn check_class_implements<'ast>(
    program: &'ast Program<'ast>,
    ctx: &mut CheckContext<'ast, '_>,
) {
    for statement in &program.body {
        let class = match statement {
            Statement::ClassDeclaration(class) => Some(class),
            Statement::ExportDeclaration(export) => match &export.declaration {
                oxc_ast::ast::Declaration::ClassDeclaration(class) => Some(class),
                _ => None,
            },
            _ => None,
        };
        if let Some(class) = class
            && let Some(id) = class.id.as_ref()
        {
            let names = class
                .body
                .body
                .iter()
                .filter_map(|element| match element {
                    oxc_ast::ast::ClassElement::PropertyDefinition(p)
                        if p.r#type
                            == oxc_ast::ast::PropertyDefinitionType::TSAbstractPropertyDefinition => {
                        p.key.static_name().map(|n| n.to_string())
                    }
                    oxc_ast::ast::ClassElement::MethodDefinition(m)
                        if m.r#type
                            == oxc_ast::ast::MethodDefinitionType::TSAbstractMethodDefinition =>
                    {
                        m.key.static_name().map(|n| n.to_string())
                    }
                    _ => None,
                })
                .collect();
            ctx.abstract_members.insert(id.name.to_string(), names);
            let mut statics: std::collections::HashSet<String> = class
                .heritage
                .as_ref()
                .and_then(|h| match &h.expression {
                    oxc_ast::ast::Expression::Identifier(base) => {
                        ctx.static_members.get(base.name.as_str())
                    }
                    _ => None,
                })
                .cloned()
                .unwrap_or_default();
            for element in &class.body.body {
                let (key, is_static) = match element {
                    oxc_ast::ast::ClassElement::PropertyDefinition(p) => (&p.key, p.r#static),
                    oxc_ast::ast::ClassElement::MethodDefinition(m) => (&m.key, m.r#static),
                    _ => continue,
                };
                if is_static && let Some(name) = key.static_name() {
                    statics.insert(name.to_string());
                }
            }
            ctx.static_members.insert(id.name.to_string(), statics);
        }
    }
    for statement in &program.body {
        match statement {
            Statement::ClassDeclaration(class) => {
                check_class_index_signatures(class, program.source_text, ctx);
                check_class(class, ctx);
            }
            Statement::TSInterfaceDeclaration(interface) => check_interface(interface, ctx),
            Statement::ExportDeclaration(export) => match &export.declaration {
                oxc_ast::ast::Declaration::ClassDeclaration(class) => {
                    check_class_index_signatures(class, program.source_text, ctx);
                    check_class(class, ctx);
                }
                oxc_ast::ast::Declaration::TSInterfaceDeclaration(interface) => {
                    check_interface(interface, ctx)
                }
                _ => {}
            },
            _ => {}
        }
    }
}

fn check_class<'ast>(class: &Class<'ast>, ctx: &mut CheckContext<'ast, '_>) {
    let Some(id) = class.id.as_ref() else {
        return;
    };
    if class.implements.is_empty() && class.heritage.is_none() {
        return;
    }
    let Resolution::Resolved(instance) = ctx.namespace.resolve(&id.name, &mut ctx.arena) else {
        return;
    };
    let shown = match &class.type_parameters {
        Some(list) => {
            let names: Vec<&str> = list.params.iter().map(|p| p.name.name.as_str()).collect();
            format!("{}<{}>", id.name, names.join(", "))
        }
        None => id.name.to_string(),
    };
    check_extends(class, id, &shown, instance, ctx);
    for implemented in &class.implements {
        let Some(name) = crate::type_annotation::dotted_type_name(&implemented.expression) else {
            continue;
        };
        let Some(interface) = crate::type_annotation::resolve_named_reference(
            &name,
            implemented.type_arguments.as_deref(),
            implemented.span(),
            &mut ctx.namespace,
            &mut ctx.arena,
        ) else {
            continue;
        };
        if crate::subtyping::is_subtype(&ctx.arena, instance, interface) {
            continue;
        }
        // Every property both sides have with disagreeing types is reported at the class
        // member (TS2416), as tsc does; with none of those, a missing member is reported once
        // at the class (TS2420).
        let conflicts = conflicting_properties(ctx, instance, interface);
        if conflicts.is_empty() {
            ctx.error(
                crate::diagnostic_messages::messages::class_incorrectly_implements(
                    &ctx.arena, &shown, instance, interface,
                ),
                implemented.span(),
            );
        }
        for property in conflicts {
            let span = member_span(class, &property).unwrap_or_else(|| implemented.span());
            let (own, inherited) = property_types(ctx, instance, interface, &property);
            ctx.error(
                crate::diagnostic_messages::messages::class_property_incompatible(
                    &ctx.arena, &property, &shown, own, inherited, interface,
                ),
                span,
            );
        }
    }
}

fn conflicting_properties(
    ctx: &CheckContext<'_, '_>,
    instance: crate::arena::TypeId,
    interface: crate::arena::TypeId,
) -> Vec<String> {
    use crate::types::Type;
    let (Type::Object(have), Type::Object(want)) =
        (ctx.arena.get(instance), ctx.arena.get(interface))
    else {
        return Vec::new();
    };
    want.properties
        .iter()
        .filter(|property| {
            have.properties.iter().any(|own| {
                own.name == property.name
                    && !crate::subtyping::is_subtype(&ctx.arena, own.type_id, property.type_id)
            })
        })
        .map(|property| property.name.to_string())
        .collect()
}

fn first_incompatible_property(
    ctx: &CheckContext<'_, '_>,
    instance: crate::arena::TypeId,
    interface: crate::arena::TypeId,
) -> Option<(String, bool)> {
    use crate::types::Type;
    if let Type::Intersection(parts) = ctx.arena.get(interface) {
        // Parts can lead back to the intersection, so each type is looked at once.
        let mut pending = parts.clone();
        let mut seen = vec![interface];
        while let Some(part) = pending.pop() {
            if seen.contains(&part) {
                continue;
            }
            seen.push(part);
            if let Type::Intersection(nested) = ctx.arena.get(part) {
                pending.extend(nested.iter().copied());
            } else if let Some(found) = first_incompatible_property(ctx, instance, part) {
                return Some(found);
            }
        }
        return None;
    }
    let (Type::Object(have), Type::Object(want)) =
        (ctx.arena.get(instance), ctx.arena.get(interface))
    else {
        return None;
    };
    for property in want.properties.iter() {
        match have.properties.iter().find(|p| p.name == property.name) {
            None if !property.optional => return Some((property.name.to_string(), false)),
            None => {}
            Some(own) => {
                if !crate::subtyping::is_subtype(&ctx.arena, own.type_id, property.type_id)
                    && !overloaded_methods_compatible(ctx, own, property)
                {
                    return Some((property.name.to_string(), true));
                }
            }
        }
    }
    None
}

// tsc relates methods (unlike function-typed properties) with bivariant parameters, so a
// derived overload set whose signatures are narrower than the base method's (`(x: 'a')` and
// `(x: 'b')` against `(x: string)`) still extends it. When either side is an overload set of
// methods, the pair is taken as compatible if the relation holds in either direction.
fn overloaded_methods_compatible(
    ctx: &CheckContext<'_, '_>,
    own: &crate::types::PropertyEntry,
    want: &crate::types::PropertyEntry,
) -> bool {
    use crate::types::Type;
    let is_overload_set = |id| matches!(ctx.arena.get(id), Type::Intersection(_));
    own.is_method
        && want.is_method
        && (is_overload_set(own.type_id) || is_overload_set(want.type_id))
        && crate::subtyping::is_subtype(&ctx.arena, want.type_id, own.type_id)
}

// The types a derived and a base type give property `name`.
fn property_types(
    ctx: &CheckContext<'_, '_>,
    derived: crate::arena::TypeId,
    base: crate::arena::TypeId,
    name: &str,
) -> (crate::arena::TypeId, crate::arena::TypeId) {
    use crate::types::Type;
    let find = |ty: crate::arena::TypeId| match ctx.arena.get(ty) {
        Type::Object(object) => object
            .properties
            .iter()
            .find(|p| &*p.name == name)
            .map(|p| p.type_id),
        _ => None,
    };
    (find(derived).unwrap_or(derived), find(base).unwrap_or(base))
}

fn member_span(class: &Class<'_>, name: &str) -> Option<oxc_span::Span> {
    use oxc_ast::ast::ClassElement;
    class.body.body.iter().find_map(|element| match element {
        ClassElement::PropertyDefinition(p) if p.key.static_name().as_deref() == Some(name) => {
            Some(p.key.span())
        }
        ClassElement::MethodDefinition(m) if m.key.static_name().as_deref() == Some(name) => {
            Some(m.key.span())
        }
        _ => None,
    })
}

// A `#name` member belongs to the class that declares it, so a subclass may declare its own
// `#name` with another type (or none) without conflicting with the base. The relation between
// a class and its base is judged on the remaining members. An instance with no `#` member is
// returned as it is.
fn without_private_names(
    ctx: &mut CheckContext<'_, '_>,
    id: crate::arena::TypeId,
) -> crate::arena::TypeId {
    without_private_names_within(ctx, id, 0)
}

// An intersection can reach itself through a named slot (`class C<T> extends T` where a global
// `interface T` is declared in two files), so the walk is bounded: past a few levels the type is
// returned as it is, which only means a `#` member deeper down is not set aside.
fn without_private_names_within(
    ctx: &mut CheckContext<'_, '_>,
    id: crate::arena::TypeId,
    depth: u32,
) -> crate::arena::TypeId {
    use crate::types::{ObjectType, Type};
    if depth > 32 {
        return id;
    }
    match ctx.arena.get(id).clone() {
        Type::Object(object) if object.properties.iter().any(|p| p.name.starts_with('#')) => {
            let kept = object
                .properties
                .iter()
                .filter(|p| !p.name.starts_with('#'))
                .cloned()
                .collect::<Vec<_>>();
            ctx.arena.alloc(Type::Object(ObjectType::new(kept)))
        }
        Type::Intersection(members) => {
            let stripped = members
                .iter()
                .map(|&m| without_private_names_within(ctx, m, depth + 1))
                .collect::<Vec<_>>();
            if stripped == members {
                id
            } else {
                ctx.arena.alloc_intersection(stripped).unwrap_or(id)
            }
        }
        _ => id,
    }
}

// `class D extends B`: D's instance must be assignable to B's. A property both declare with
// conflicting types is reported at D's own member (TS2416); any other mismatch at the class
// name (TS2415).
fn check_extends<'ast>(
    class: &Class<'ast>,
    id: &oxc_ast::ast::BindingIdentifier<'ast>,
    shown: &str,
    instance: crate::arena::TypeId,
    ctx: &mut CheckContext<'ast, '_>,
) {
    let Some(heritage) = &class.heritage else {
        return;
    };
    let oxc_ast::ast::Expression::Identifier(base_name) = &heritage.expression else {
        return;
    };
    let Some(base) = crate::type_annotation::resolve_named_reference(
        &base_name.name,
        heritage.type_arguments.as_deref(),
        base_name.span,
        &mut ctx.namespace,
        &mut ctx.arena,
    ) else {
        return;
    };
    if ctx.option(crate::check_options::OptionField::NoImplicitOverride) {
        report_missing_overrides(class, &base_name.name, base, ctx);
    }
    let (instance, base_for_check) = (
        without_private_names(ctx, instance),
        without_private_names(ctx, base),
    );
    if crate::subtyping::is_subtype(&ctx.arena, instance, base_for_check) {
        return;
    }
    // Only a property both sides declare with conflicting types is reported; a base the
    // namespace models only partly must not turn into an invented mismatch.
    let Some((property, true)) = first_incompatible_property(ctx, instance, base_for_check) else {
        return;
    };
    match member_span(class, &property) {
        Some(span) => {
            let (own, inherited) = property_types(ctx, instance, base, &property);
            ctx.error(
                crate::diagnostic_messages::messages::class_property_incompatible(
                    &ctx.arena, &property, shown, own, inherited, base,
                ),
                span,
            )
        }
        None => ctx.error(
            crate::diagnostic_messages::messages::class_incorrectly_extends(
                &ctx.arena, shown, instance, base,
            ),
            id.span,
        ),
    }
}

// `interface I extends B`: I as a whole (inherited members overridden by its own) must be
// assignable to B (TS2430). Index signatures are checked against the properties declared in
// the same body (TS2411) and a second index signature of one key type is a duplicate (TS2374).
fn check_interface<'ast>(
    interface: &oxc_ast::ast::TSInterfaceDeclaration<'ast>,
    ctx: &mut CheckContext<'ast, '_>,
) {
    let derived = match ctx.namespace.resolve(&interface.id.name, &mut ctx.arena) {
        Resolution::Resolved(derived) => Some(derived),
        _ => None,
    };
    // Duplicate index declarations are syntax/shape errors even if another part of
    // the interface failed to resolve, so keep that pass independent of resolution.
    // One interface, one report: tsc anchors the number-versus-string index error on the first
    // declaration that writes the number signature, else the first that writes the string
    // one, else the interface name, so only that declaration part reports.
    let parts = ctx.namespace.interface_parts(&interface.id.name);
    let writes = |part: &oxc_ast::ast::TSInterfaceDeclaration<'_>, number: bool| {
        part.body.body.iter().any(|member| match member {
            oxc_ast::ast::TSSignature::TSIndexSignature(signature) => matches!(
                (&signature.parameter.type_annotation.type_annotation, number),
                (oxc_ast::ast::TSType::TSNumberKeyword(_), true)
                    | (oxc_ast::ast::TSType::TSStringKeyword(_), false)
            ),
            _ => false,
        })
    };
    let anchor = parts
        .iter()
        .find(|part| writes(part, true))
        .or_else(|| parts.iter().find(|part| writes(part, false)))
        .or_else(|| parts.first())
        .copied();
    let is_anchor = anchor.is_none_or(|part| std::ptr::eq(part, interface));
    let bases: Vec<crate::arena::TypeId> = interface
        .extends
        .iter()
        .filter_map(|heritage| {
            crate::type_annotation::resolve_interface_base(
                heritage,
                &mut ctx.namespace,
                &mut ctx.arena,
            )
        })
        .collect();
    check_index_signatures(
        &interface.body.body,
        derived,
        interface.id.span,
        is_anchor,
        &bases,
        ctx,
    );
    let Some(derived) = derived else {
        return;
    };
    if interface.extends.is_empty() {
        return;
    }
    for heritage in &interface.extends {
        let Some(base) = crate::type_annotation::resolve_interface_base(
            heritage,
            &mut ctx.namespace,
            &mut ctx.arena,
        ) else {
            continue;
        };
        // A base whose type arguments failed to resolve (`Collection<error, error>`) is not
        // judged: what a member would be against it is unknown, and that was reported already.
        if ctx.arena.app_parts(base).is_some_and(|(_, arguments)| {
            arguments
                .iter()
                .any(|&argument| matches!(ctx.arena.get(argument), crate::types::Type::Error))
        }) {
            continue;
        }
        if let Some((name, private)) = redeclared_hidden_member(interface, base, ctx) {
            ctx.error(
                crate::diagnostic_messages::messages::interface_redeclares_hidden(
                    &ctx.arena, &name, private, derived, base,
                ),
                interface.id.span,
            );
            continue;
        }
        // Only a property both sides declare with conflicting types is reported. A base the
        // namespace models only partly (a class, say) can leave the derived shape without
        // members it really has, which must not read as a mismatch.
        if !crate::subtyping::is_subtype(&ctx.arena, derived, base)
            && matches!(
                first_incompatible_property(ctx, derived, base),
                Some((_, true))
            )
        {
            ctx.error(
                crate::diagnostic_messages::messages::interface_incorrectly_extends(
                    &ctx.arena,
                    &interface.id.name,
                    derived,
                    base,
                ),
                interface.id.span,
            );
            continue;
        }
        // tsc also reports TS2430 when the derived interface's string or number index
        // signature is not a subtype of the base's, even when every named property agrees
        // (`interface G extends E, F` where the two bases' index signatures disagree). The
        // whole-object `is_subtype` check above does not fire here because tsox's index
        // signatures are not part of the property walk `first_incompatible_property` runs.
        if let Some(kind) = first_incompatible_index(ctx, derived, base) {
            ctx.error(
                crate::diagnostic_messages::messages::interface_incorrectly_extends(
                    &ctx.arena,
                    &interface.id.name,
                    derived,
                    base,
                ),
                interface.id.span,
            );
            let _ = kind; // reported via the same message as a property mismatch
        }
    }
}

// A member written in the interface's own body that the base keeps private or protected, and
// whether it is private.
fn redeclared_hidden_member(
    interface: &oxc_ast::ast::TSInterfaceDeclaration<'_>,
    base: crate::arena::TypeId,
    ctx: &CheckContext<'_, '_>,
) -> Option<(String, bool)> {
    use crate::types::{Access, Type};
    use oxc_ast::ast::TSSignature;
    let Type::Object(object) = ctx.arena.get(base) else {
        return None;
    };
    interface.body.body.iter().find_map(|member| {
        let key = match member {
            TSSignature::TSPropertySignature(property) => &property.key,
            TSSignature::TSMethodSignature(method) => &method.key,
            _ => return None,
        };
        let name = key.static_name()?;
        let inherited = object.properties.iter().find(|p| *p.name == *name)?;
        match inherited.modifiers.access {
            Access::Public => None,
            access => Some((name.into_owned(), access == Access::Private)),
        }
    })
}

// The first index signature (string or number) the derived interface declares or inherits that
// is not a subtype of the base's corresponding index signature, as tsc's TS2430 check sees it.
// Returns `"string"` or `"number"` so a caller can name the key kind in a future, more
// specific message; today both kinds share the generic `interface_incorrectly_extends` message.
fn first_incompatible_index(
    ctx: &CheckContext<'_, '_>,
    derived: crate::arena::TypeId,
    base: crate::arena::TypeId,
) -> Option<&'static str> {
    use crate::types::Type;
    let (Type::Object(derived_obj), Type::Object(base_obj)) =
        (ctx.arena.get(derived), ctx.arena.get(base))
    else {
        return None;
    };
    for (derived_idx, base_idx, label) in [
        (
            derived_obj.string_index.as_ref(),
            base_obj.string_index.as_ref(),
            "string",
        ),
        (
            derived_obj.number_index.as_ref(),
            base_obj.number_index.as_ref(),
            "number",
        ),
    ] {
        let (Some(derived_idx), Some(base_idx)) = (derived_idx, base_idx) else {
            continue;
        };
        if !crate::subtyping::is_subtype(&ctx.arena, derived_idx.value, base_idx.value) {
            return Some(label);
        }
    }
    None
}

fn check_index_signatures<'ast>(
    members: &[oxc_ast::ast::TSSignature<'ast>],
    resolved: Option<crate::arena::TypeId>,
    declaration_span: oxc_span::Span,
    is_anchor: bool,
    bases: &[crate::arena::TypeId],
    ctx: &mut CheckContext<'ast, '_>,
) {
    use oxc_ast::ast::{TSSignature, TSType};
    let mut string_index: Option<crate::arena::TypeId> = None;
    let mut number_index: Option<crate::arena::TypeId> = None;
    let mut seen_string: Option<oxc_span::Span> = None;
    let mut seen_number: Option<oxc_span::Span> = None;
    for member in members {
        let TSSignature::TSIndexSignature(signature) = member else {
            continue;
        };
        let (seen, slot, label) = match &signature.parameter.type_annotation.type_annotation {
            TSType::TSStringKeyword(_) => (&mut seen_string, &mut string_index, "string"),
            TSType::TSNumberKeyword(_) => (&mut seen_number, &mut number_index, "number"),
            _ => continue,
        };
        if let Some(first) = *seen {
            // tsc reports every declaration of the clashing signature, the first too.
            for span in [first, signature.parameter.span] {
                ctx.error(
                    crate::diagnostic_messages::messages::duplicate_index_signature(label),
                    span,
                );
            }
            continue;
        }
        *seen = Some(signature.parameter.span);
        *slot = crate::type_annotation::resolve_type_annotation(
            &signature.type_annotation,
            &mut ctx.namespace,
            &mut ctx.arena,
        );
    }

    // A numeric property key is also observable as a string key in JavaScript.
    // Therefore every value admitted by a number index signature must also fit
    // the string index signature. Read the effective indexes from the resolved
    // interface so inherited and merged declarations participate in the same
    // relation; retain the locally resolved values as a fallback for partially
    // resolved declarations.
    let resolved_object = match resolved.map(|id| ctx.arena.get(id)) {
        Some(crate::types::Type::Object(object)) => Some(object.clone()),
        _ => None,
    };
    let effective_string_index = resolved_object
        .as_ref()
        .and_then(|object| object.string_index.as_ref().map(|index| index.value))
        .or(string_index);
    let effective_number_index = resolved_object
        .as_ref()
        .and_then(|object| object.number_index.as_ref().map(|index| index.value))
        .or(number_index);
    // A primitive is read through its apparent type by tsc (`string` has a `length`), which the
    // relation here does not model: leave a primitive against an object type alone.
    let primitive_vs_object = |ctx: &CheckContext<'ast, '_>,
                               number: crate::arena::TypeId,
                               string: crate::arena::TypeId| {
        matches!(
            ctx.arena.get(number),
            crate::types::Type::String
                | crate::types::Type::Number
                | crate::types::Type::Boolean
                | crate::types::Type::StringLiteral(_)
                | crate::types::Type::NumberLiteral(_)
                | crate::types::Type::BooleanLiteral(_)
        ) && matches!(ctx.arena.get(string), crate::types::Type::Object(_))
    };
    if is_anchor
        && let (Some(number), Some(string)) = (effective_number_index, effective_string_index)
        && !primitive_vs_object(ctx, number, string)
        && !crate::subtyping::is_subtype(&ctx.arena, number, string)
    {
        let span = members
            .iter()
            .find_map(|member| match member {
                TSSignature::TSIndexSignature(signature)
                    if matches!(
                        &signature.parameter.type_annotation.type_annotation,
                        TSType::TSNumberKeyword(_)
                    ) =>
                {
                    Some(signature.parameter.span)
                }
                _ => None,
            })
            .or_else(|| {
                members.iter().find_map(|member| match member {
                    TSSignature::TSIndexSignature(signature) => Some(signature.parameter.span),
                    _ => None,
                })
            })
            .unwrap_or(declaration_span);
        ctx.error(
            crate::diagnostic_messages::messages::number_index_not_assignable_to_string_index(
                &ctx.arena, number, string,
            ),
            span,
        );
    }

    for member in members {
        let TSSignature::TSPropertySignature(property) = member else {
            continue;
        };
        let Some(name) = property.key.static_name() else {
            continue;
        };
        let Some(annotation) = &property.type_annotation else {
            continue;
        };
        let Some(own) = crate::type_annotation::resolve_type_annotation(
            annotation,
            &mut ctx.namespace,
            &mut ctx.arena,
        ) else {
            continue;
        };
        // Only a numeric literal, or a key that prints back unchanged, counts as numeric.
        // `reads_as_number` says which keys print back unchanged.
        let numeric = matches!(property.key, oxc_ast::ast::PropertyKey::NumericLiteral(_))
            || super::class_index::reads_as_number(&name);
        let span = property.key.span();
        let written = ctx.source_text[span.start as usize..span.end as usize].to_string();
        for (index, label) in [
            (string_index, "string"),
            (number_index.filter(|_| numeric), "number"),
        ] {
            let Some(index) = index else { continue };
            if !crate::subtyping::is_subtype(&ctx.arena, own, index) {
                ctx.error(
                    crate::diagnostic_messages::messages::property_not_assignable_to_index(
                        &ctx.arena, &written, own, label, index,
                    ),
                    property.key.span(),
                );
            }
        }
    }

    // A property inherited from a base interface is checked against this declaration's index
    // signatures as well. tsc reports it at the index signature, not at the inherited member.
    if let Some(resolved) = resolved
        && let crate::types::Type::Object(inherited) = ctx.arena.get(resolved).clone()
    {
        let declared: std::collections::HashSet<String> = members
            .iter()
            .filter_map(|member| match member {
                TSSignature::TSPropertySignature(property) => {
                    property.key.static_name().map(|name| name.to_string())
                }
                TSSignature::TSMethodSignature(method) => {
                    method.key.static_name().map(|name| name.to_string())
                }
                _ => None,
            })
            .collect();
        for property in inherited.properties.iter() {
            // A symbol-named member is not covered by a string or number index.
            if declared.contains(&*property.name) || property.name.starts_with("@@") {
                continue;
            }
            let numeric = property.name.parse::<f64>().is_ok();
            for (index, label, number) in [
                (effective_string_index, "string", false),
                (effective_number_index.filter(|_| numeric), "number", true),
            ] {
                let Some(index) = index else { continue };
                if !crate::subtyping::is_subtype(&ctx.arena, property.type_id, index) {
                    // tsc blames the declaration for an inherited member only when no single base
                    // has both the member and the index (then the base already carries the error).
                    let own_index = members.iter().any(|member| {
                        matches!(member, TSSignature::TSIndexSignature(signature)
                            if matches!(
                                &signature.parameter.type_annotation.type_annotation,
                                TSType::TSNumberKeyword(_)
                            ) == number)
                    });
                    let carried_by_a_base = !own_index
                        && bases.iter().any(|base| {
                            matches!(ctx.arena.get(*base), crate::types::Type::Object(base)
                            if base.properties.iter().any(|p| p.name == property.name)
                                && if number {
                                    base.number_index.is_some()
                                } else {
                                    base.string_index.is_some()
                                })
                        });
                    if carried_by_a_base {
                        continue;
                    }
                    let span = members
                        .iter()
                        .find_map(|member| match member {
                            TSSignature::TSIndexSignature(signature)
                                if matches!(
                                    &signature.parameter.type_annotation.type_annotation,
                                    TSType::TSNumberKeyword(_)
                                ) == number =>
                            {
                                Some(signature.span)
                            }
                            _ => None,
                        })
                        .unwrap_or(declaration_span);
                    ctx.error(
                        crate::diagnostic_messages::messages::property_not_assignable_to_index(
                            &ctx.arena,
                            &property.name,
                            property.type_id,
                            label,
                            index,
                        ),
                        span,
                    );
                }
            }
        }
    }

    // Method signatures are named properties too. The namespace resolver builds
    // their function type (including overloads), so use the resolved property
    // rather than trying to reconstruct a function type from the method AST.
    let Some(resolved) = resolved else {
        return;
    };
    let crate::types::Type::Object(object) = ctx.arena.get(resolved).clone() else {
        return;
    };
    let mut checked_methods = std::collections::HashSet::new();
    for member in members {
        let TSSignature::TSMethodSignature(method) = member else {
            continue;
        };
        let Some(name) = method.key.static_name() else {
            continue;
        };
        if !checked_methods.insert(name.to_string()) {
            continue;
        }
        let Some(property) = object
            .properties
            .iter()
            .find(|property| *property.name == *name)
        else {
            continue;
        };
        let numeric = name.parse::<f64>().is_ok();
        for (index, label) in [
            (string_index, "string"),
            (number_index.filter(|_| numeric), "number"),
        ] {
            let Some(index) = index else { continue };
            if !crate::subtyping::is_subtype(&ctx.arena, property.type_id, index) {
                ctx.error(
                    crate::diagnostic_messages::messages::property_not_assignable_to_index(
                        &ctx.arena,
                        &name,
                        property.type_id,
                        label,
                        index,
                    ),
                    method.key.span(),
                );
            }
        }
    }
}

// `noImplicitOverride`: an instance member that redeclares one of the base class's needs the
// `override` modifier (TS4114).
fn report_missing_overrides<'ast>(
    class: &Class<'ast>,
    base_name: &str,
    base: crate::arena::TypeId,
    ctx: &mut CheckContext<'ast, '_>,
) {
    use oxc_ast::ast::{ClassElement, MethodDefinitionKind};
    // An ambient class only describes members; nothing in it overrides.
    if class.declare {
        return;
    }
    let crate::types::Type::Object(base_object) = ctx.arena.get(base) else {
        return;
    };
    let base_members: Vec<std::rc::Rc<str>> = base_object
        .properties
        .iter()
        .map(|p| p.name.clone())
        .collect();
    // tsc names the base as written with its arguments (`C3<U>`), not the bare class name.
    let base_shown = crate::type_display::display_type(&ctx.arena, base);
    for element in &class.body.body {
        let (key, is_static, has_override, skip) = match element {
            ClassElement::PropertyDefinition(p) => {
                (&p.key, p.r#static, p.r#override, p.declare)
            }
            ClassElement::MethodDefinition(m) => (
                &m.key,
                m.r#static,
                m.r#override,
                m.kind == MethodDefinitionKind::Constructor,
            ),
            _ => continue,
        };
        if has_override || skip {
            continue;
        }
        let Some(name) = key.static_name() else {
            continue;
        };
        if is_static {
            if ctx
                .static_members
                .get(base_name)
                .is_some_and(|set| set.contains(name.as_ref()))
            {
                ctx.error(
                    crate::diagnostic_messages::messages::missing_override_modifier(base_name),
                    key.span(),
                );
            }
            continue;
        }
        let is_abstract = ctx
            .abstract_members
            .get(base_name)
            .is_some_and(|set| set.contains(name.as_ref()));
        if !is_abstract && base_members.iter().any(|m| m.as_ref() == name.as_ref()) {
            ctx.error(
                crate::diagnostic_messages::messages::missing_override_modifier(&base_shown),
                key.span(),
            );
        }
    }
}
