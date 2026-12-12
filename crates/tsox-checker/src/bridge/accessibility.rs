// Who may reach a class member (TS2341, TS2445) and which members may not be written (TS2540).

use oxc_ast::ast::{ClassElement, MethodDefinitionKind, Statement, TSAccessibility};
use oxc_span::Span;

use super::context::CheckContext;
use crate::arena::TypeId;
use crate::diagnostic_messages::messages;
use crate::types::Access;

// A read or write of `object.name`, where `object` is `object_type`. A `private` member is
// reachable only inside the body of the class that declared it; a `protected` one also inside a
// class that inherited it (its instance type still names the same declaring class).
pub(super) fn check_member_accessibility(
    ctx: &mut CheckContext<'_, '_>,
    object_type: TypeId,
    name: &str,
    span: Span,
) {
    let Some(modifiers) = ctx.arena.property_modifiers(object_type, name) else {
        return;
    };
    if modifiers.access == Access::Public {
        return;
    }
    let Some((declaring, class_name)) = &modifiers.declaring_class else {
        return;
    };
    if ctx.current_class_ids.contains(declaring) {
        return;
    }
    if modifiers.access == Access::Protected {
        let inherited = ctx.current_class_instance.is_some_and(|instance| {
            ctx.arena
                .property_modifiers(instance, name)
                .and_then(|own| own.declaring_class)
                .is_some_and(|(id, _)| id == *declaring)
        });
        if inherited {
            return;
        }
        ctx.error(messages::protected_property_access(name, class_name), span);
    } else {
        ctx.error(messages::private_property_access(name, class_name), span);
    }
}

// TS2540: a write to a `readonly` property. Inside a constructor, `this.x = ...` is how a
// `readonly` field gets its value.
pub(super) fn check_readonly_write(
    ctx: &mut CheckContext<'_, '_>,
    object_type: TypeId,
    object_is_this: bool,
    name: &str,
    span: Span,
) -> bool {
    let Some(modifiers) = ctx.arena.property_modifiers(object_type, name) else {
        return false;
    };
    if modifiers.readonly && !(object_is_this && ctx.in_constructor) {
        ctx.error(messages::readonly_property_assignment(name), span);
        return true;
    }
    false
}

// A top-level class whose constructor is `private` or `protected` (TS2673, TS2674). Its span is
// what decides whether a `new` is inside the class.
#[derive(Clone)]
pub(super) struct ConstructorAccess {
    pub(super) class: String,
    pub(super) span: Span,
    pub(super) access: Access,
}

// Records every top-level class with a restricted constructor, before anything is checked, so a
// `new` written above its class is still judged.
pub(super) fn record_constructor_access(
    body: &[Statement<'_>],
    ctx: &mut CheckContext<'_, '_>,
) {
    for statement in body {
        let Statement::ClassDeclaration(class) = statement else {
            continue;
        };
        let Some(id) = &class.id else {
            continue;
        };
        for element in &class.body.body {
            let ClassElement::MethodDefinition(method) = element else {
                continue;
            };
            if method.kind != MethodDefinitionKind::Constructor {
                continue;
            }
            let access = match method.accessibility {
                Some(TSAccessibility::Private) => Access::Private,
                Some(TSAccessibility::Protected) => Access::Protected,
                _ => continue,
            };
            ctx.constructor_access.push(ConstructorAccess {
                class: id.name.to_string(),
                span: class.span,
                access,
            });
            break;
        }
    }
}

// TS2673 and TS2674: `new C(...)` where `C`'s constructor is private, or protected, written outside
// the class that declares it. Returns true when the error was reported, so the call is not also
// checked against the constructor's overloads.
pub(super) fn check_constructor_access(
    ctx: &mut CheckContext<'_, '_>,
    class_name: &str,
    new_span: Span,
) -> bool {
    let Some(entry) = ctx
        .constructor_access
        .iter()
        .find(|entry| entry.class == class_name)
        .cloned()
    else {
        return false;
    };
    let inside = entry.span.start <= new_span.start && new_span.end <= entry.span.end;
    if inside {
        return false;
    }
    match entry.access {
        Access::Private => {
            ctx.error(messages::private_constructor_access(class_name), new_span);
            true
        }
        // A protected constructor may be called from inside any class; the only outside call
        // this reports is one that is not within a class at all.
        Access::Protected => {
            let inside_any_class = ctx
                .constructor_access
                .iter()
                .any(|entry| entry.span.start <= new_span.start && new_span.end <= entry.span.end)
                || !ctx.current_class_ids.is_empty();
            if inside_any_class {
                return false;
            }
            ctx.error(messages::protected_constructor_access(class_name), new_span);
            true
        }
        Access::Public => false,
    }
}
