use oxc_ast::ast::IdentifierReference;
use oxc_semantic::Scoping;
use oxc_span::GetSpan;

use crate::arena::TypeId;

use super::super::context::CheckContext;
use super::super::narrow::resolve_symbol_id;

// The narrowing state is checked before the symbol's own declared type, since a
// variable narrowed in the current branch, for example by an earlier if
// (typeof x === "string"), should read as that narrowed type here, not the wider
// type it was originally declared with.
pub fn resolve_identifier_type(
    ident: &IdentifierReference,
    scoping: &Scoping,
    ctx: &mut CheckContext<'_, '_>,
) -> TypeId {
    let Some(symbol_id) = resolve_symbol_id(ident, scoping) else {
        // `undefined` is a real value in JS, not a keyword, but it is also not a
        // declared binding anywhere: oxc's scope analysis correctly reports it as
        // unresolved, the same as it would for any other undeclared global. A
        // local named `undefined` (`let undefined = 1;`) shadows this, since that
        // case resolves to a real symbol above and never reaches here.
        if ident.name == "undefined" {
            return ctx.arena.undefined();
        }
        // `arguments` is the implicit object of every non-arrow function; it is not declared
        // by any library file. Typed `any` rather than IArguments: indexing and `.length` work.
        if ident.name == "arguments" {
            return ctx.arena.any();
        }
        // Oxc leaves a value read of an `import type` name without a symbol. The name is
        // declared and has a value side, but the import erased it: TS1361, not 2304/2693.
        if ctx.type_only_value_names.contains(ident.name.as_str()) {
            ctx.error(
                crate::diagnostic_messages::messages::import_type_only_value(&ident.name),
                ident.span(),
            );
            return ctx.arena.error();
        }
        if let Some(&global_type) = ctx.global_values.get(ident.name.as_str()) {
            return global_type;
        }
        // Standalone checks have no project library providers, so retain the historical
        // ambient-global fallback below for compatibility. Configured projects instead
        // obtain these names from the selected standard-library declarations.
        // Keep the legacy `any` fallback for standalone checks, which have no project
        // library provider. In a configured project, selected .d.ts declarations are the
        // source of truth: an unselected global such as `document` under `lib: ["ES5"]`
        // must stay unresolved instead of silently becoming `any`.
        let use_legacy_ambient_fallback = ctx
            .imports
            .is_none_or(|source| !source.requires_registered_global_values());
        if use_legacy_ambient_fallback && is_ambient_global(&ident.name) {
            return ctx.arena.any();
        }
        // `globalThis` is intrinsic in tsc: no library file declares it, so a configured
        // project never finds it among the global values. Its members are the globals, which
        // are not modelled as one object here, so it reads as `any` (an error is lost, none
        // invented).
        if ident.name == "globalThis" {
            return ctx.arena.any();
        }
        // A project global whose declaration could not be carried over: it exists, but its
        // type is not known.
        if ctx.namespace.is_unmodelled_global(&ident.name)
            && !ctx.namespace.is_unmodelled_type_only(&ident.name)
        {
            return ctx.arena.any();
        }
        // Problem: `namespace A.B { export function f() {} }` then `namespace A { function g() {
        // B.f(); } }`: oxc keeps one scope per block, so `B` (declared in the other block of
        // `A`) has no symbol here, and tsc finds it as a member of the merged namespace.
        // Picked: inside a namespace block, a name that some declaration in the file binds is
        // read as `any`. Only a name declared directly in a namespace block counts: an enum
        // member or a type parameter of the same spelling is not in reach from another block.
        // Cost: the member's real type is not known here, so nothing is checked through it.
        if !ctx.namespace.scope_prefixes().is_empty()
            && scoping.symbol_ids().any(|symbol| {
                scoping.symbol_name(symbol) == ident.name.as_str()
                    && scoping
                        .scope_flags(scoping.symbol_scope_id(symbol))
                        .contains(oxc_semantic::ScopeFlags::TsModuleBlock)
            })
        {
            return ctx.arena.any();
        }
        // Problem: `Iterator` or a user's own `interface I {}` used as a value read as "Cannot
        // find name", where tsc says the name only refers to a type (TS2693).
        // Picked: a name this checker knows as a type, or one of the library types that have
        // no value, gets TS2693.
        let message = if ctx.namespace.contains(&ident.name)
            || ctx.namespace.is_unmodelled_type_only(&ident.name)
            || is_library_type_only(&ident.name)
        {
            crate::diagnostic_messages::messages::type_used_as_value(&ident.name)
        } else {
            crate::diagnostic_messages::messages::unresolved_identifier_hint(&ident.name)
                .unwrap_or_else(|| {
                    super::spelling::cannot_find_name(ident, scoping, false, false, &mut ctx.unresolved_name_sites)
                })
        };
        ctx.error(message, ident.span());
        return ctx.arena.error();
    };

    // Declarations occupy separate type and value spaces. An interface/alias has
    // no value-space side (TS2693); a class/enum/function/variable imported with
    // `import type` has a value side in its module but no local runtime binding
    // (TS1361). Resolve that distinction by SymbolId, not by spelling.
    if let Some(spaces) = ctx.symbol_capabilities.get(&symbol_id).copied() {
        if spaces.has_value && !spaces.value_available {
            ctx.error(
                crate::diagnostic_messages::messages::import_type_only_value(&ident.name),
                ident.span(),
            );
            return ctx.arena.error();
        }
        // A name that is also declared as a value (`type X` beside `declare function X`) has a
        // value side the capability table does not record.
        if spaces.has_type && !spaces.has_value && ctx.symbols.get(symbol_id).is_none() {
            // A program's own `interface Array<T>` has no value, but the library's value of the
            // same name is what a value read means. That value is not bound, so it reads as
            // unknown, as a library name with no binding does.
            if let Some(&global_value) = ctx.global_values.get(ident.name.as_str()) {
                return global_value;
            }
            if crate::lib_global_types::is_lib_global_type(&ident.name) {
                return ctx.arena.any();
            }
            ctx.error(
                crate::diagnostic_messages::messages::type_used_as_value(&ident.name),
                ident.span(),
            );
            return ctx.arena.error();
        }
    }

    // A destructured binding reads its root's property: a narrowing of `root.prop` holds for it
    // too, as tsc treats a destructured name as a read of its parent's property.
    let root_property = ctx
        .destructured_index
        .get(&symbol_id)
        .and_then(|(group, property)| {
            let root = ctx.destructured_groups.get(*group)?.root?;
            Some((root, property.clone()))
        });
    let root_narrowed = root_property.and_then(|(root, property)| {
        let node = ident.node_id.get().index() as u32;
        match ctx.flow_walk.take() {
            Some(mut flow) => {
                let mark = ctx.diagnostics.len();
                let declared = ctx.symbols.get(root).map(|object| {
                    super::infer_member_access_type(object, &property, ident.span, ctx)
                });
                ctx.diagnostics.truncate(mark);
                let walked = declared.and_then(|declared| {
                    let path = std::slice::from_ref(&property);
                    flow.on_path_read(ctx, scoping, node, root, symbol_id, path, declared)
                        .filter(|&walked| walked != declared)
                });
                ctx.flow_walk = Some(flow);
                walked
            }
            flow_walk => {
                ctx.flow_walk = flow_walk;
                ctx.narrow.get_path(root, std::slice::from_ref(&property))
            }
        }
    });
    // A plain write (`[x] = v`, `for (x of v)`) is not a read: tsc gives it the declared type.
    if let Some(reference) = ident.reference_id.get() {
        let flags = scoping.get_reference(reference).flags();
        if flags.is_write() && !flags.is_read() {
            if let Some(declared) = ctx.symbols.get(symbol_id) {
                return declared;
            }
        }
    }
    let result = match ctx.narrow.get(symbol_id) {
        Some(narrowed) => Some(match root_narrowed {
            Some(root) => narrow_to_root(ctx, narrowed, root),
            None => narrowed,
        }),
        None => root_narrowed.or_else(|| {
            ctx.symbols
                .get(symbol_id)
                // A top-level variable the walk has not reached yet is typed on demand.
                .or_else(|| super::super::lazy::resolve(symbol_id, scoping, ctx))
        }),
    };
    let result = result.map(|r| super::super::expando::apply(symbol_id, r, ctx));
    if let Some(result) = result {
        // The backward flow walk answers the read. The narrowing state only supplies the
        // working type of a condition being evaluated, not a read's flow type.
        let walk = ctx.flow_walk.take();
        if let Some(mut flow) = walk {
            let walked = flow.on_read(ctx, scoping, ident.node_id.get().index() as u32, symbol_id);
            // A read the walk cannot answer has its declared type.
            let walked = walked.or_else(|| ctx.symbols.get(symbol_id));
            ctx.flow_walk = Some(flow);
            // A read reported as used before assigned (TS2454) has its declared type, as in
            // tsc: a guard does not narrow a variable that may hold nothing yet.
            let walked = if ctx.used_before_assigned(symbol_id, ident.span) {
                ctx.symbols.get(symbol_id).or(walked)
            } else {
                walked
            };
            if let Some(walked) = walked {
                // The walk follows the name. The narrowing of its root's property is then
                // applied to the walk's answer.
                let walked = match root_narrowed {
                    Some(root) => narrow_to_root(ctx, walked, root),
                    None => walked,
                };
                let walked = super::super::expando::apply(symbol_id, walked, ctx);
                ctx.flow_reads.push((ident.name.as_str().into(), walked));
                return walked;
            }
        }
        return result;
    }

    match ctx.symbols.get(symbol_id) {
        Some(type_id) => type_id,
        // oxc's own scope analysis resolved this identifier to a real binding, so
        // this only happens if declare_top_level left that binding's type
        // unregistered, an unresolvable annotation, for instance. Warned rather
        // than silently defaulted, since it points at a gap in this checker
        // rather than a mistake in the source being checked.
        None => {
            tracing::warn!(
                name = %ident.name,
                "resolved symbol has no registered type, falling back to the error sentinel"
            );
            ctx.arena.error()
        }
    }
}

// Values the runtime provides in every script. A name is only here if a program can use
// it with no import and no declaration; anything else is a real unresolved name.
// Library names that are only types: using one as a value is TS2693, not an unknown name.
pub(in crate::bridge) fn is_library_type_only(name: &str) -> bool {
    matches!(
        name,
        // The type keywords are not values, so `new number[]` is TS2693, not an unknown name.
        "string"
            | "number"
            | "boolean"
            | "symbol"
            | "bigint"
            | "object"
            | "any"
            | "unknown"
            | "never"
            | "Iterator"
            | "Iterable"
            | "IterableIterator"
            | "AsyncIterator"
            | "AsyncIterable"
            | "ArrayLike"
            | "PromiseLike"
            | "Partial"
            | "Required"
            | "Readonly"
            | "Record"
            | "Pick"
            | "Omit"
            | "Exclude"
            | "Extract"
            | "NonNullable"
            | "ReturnType"
            | "Parameters"
            | "InstanceType"
    )
}

// Legacy fallback for standalone checks, which have no project library providers. A
// configured project must resolve these names from the selected `.d.ts` declarations or
// report them as unresolved; otherwise an unselected DOM/runtime global would silently be
// accepted as `any`.
pub(in crate::bridge) fn is_ambient_global(name: &str) -> bool {
    matches!(
        name,
        "Error"
            | "TypeError"
            | "RangeError"
            | "SyntaxError"
            | "ReferenceError"
            | "EvalError"
            | "URIError"
            | "AggregateError"
            | "console"
            | "Math"
            | "JSON"
            | "Object"
            | "Array"
            | "Promise"
            | "Date"
            | "Map"
            | "Set"
            | "WeakMap"
            | "WeakSet"
            | "RegExp"
            | "Number"
            | "String"
            | "Boolean"
            | "Symbol"
            | "BigInt"
            | "Reflect"
            | "Proxy"
            | "globalThis"
            | "Intl"
            | "Atomics"
            | "WebAssembly"
            | "arguments"
            | "Int8Array"
            | "Uint8Array"
            | "Uint8ClampedArray"
            | "Int16Array"
            | "Uint16Array"
            | "Int32Array"
            | "Uint32Array"
            | "Float32Array"
            | "Float64Array"
            | "BigInt64Array"
            | "BigUint64Array"
            | "ArrayBuffer"
            | "SharedArrayBuffer"
            | "DataView"
            | "WeakRef"
            | "FinalizationRegistry"
            | "Function"
            | "encodeURIComponent"
            | "decodeURIComponent"
            | "encodeURI"
            | "decodeURI"
            | "escape"
            | "unescape"
            | "eval"
            | "queueMicrotask"
            | "structuredClone"
            | "atob"
            | "btoa"
            | "URL"
            | "URLSearchParams"
            | "TextEncoder"
            | "TextDecoder"
            | "AbortController"
            | "AbortSignal"
            | "Event"
            | "EventTarget"
            | "Blob"
            | "FormData"
            | "Headers"
            | "Request"
            | "Response"
            | "fetch"
            | "performance"
            | "window"
            | "document"
            | "navigator"
            | "location"
            | "localStorage"
            | "sessionStorage"
            | "NaN"
            | "Infinity"
            | "parseInt"
            | "parseFloat"
            | "isNaN"
            | "isFinite"
            | "setTimeout"
            | "clearTimeout"
            | "setInterval"
            | "clearInterval"
    )
}

// A destructured binding's own narrowing, kept to the members the root's property narrowing also
// allows: the members of `narrowed` that are subtypes of `root`, or `root` itself when none of
// them is (the value is then whatever the root's property is).
fn narrow_to_root(ctx: &mut CheckContext<'_, '_>, narrowed: TypeId, root: TypeId) -> TypeId {
    if crate::subtyping::is_subtype(&ctx.arena, narrowed, root) {
        return narrowed;
    }
    let members = match ctx.arena.get(narrowed).clone() {
        crate::types::Type::Union(members) => members,
        _ => return root,
    };
    let kept: Vec<TypeId> = members
        .into_iter()
        .filter(|&member| crate::subtyping::is_subtype(&ctx.arena, member, root))
        .collect();
    if kept.is_empty() {
        return root;
    }
    ctx.arena.alloc_union(kept)
}
