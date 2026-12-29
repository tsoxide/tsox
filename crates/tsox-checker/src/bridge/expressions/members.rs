use oxc_ast::ast::Expression;
use oxc_semantic::Scoping;
use oxc_span::{GetSpan, Span};

use crate::arena::{TypeArena, TypeId};
use crate::types::Type;

use super::super::context::CheckContext;
use super::super::narrow::narrow_to_non_nullish;
use super::binary::{entity_name, nullish_members};
use super::infer_expression_type;

// Member access is modelled on Type::Object, on a union of types that all have the
// property, and on `.length` for strings and arrays. `.length` is the only
// String/Array member, deliberately: every other String.prototype and
// Array.prototype method (`.map`, `.slice`, `.indexOf`, ...) would need a whole
// method signature modelled, and the array ones take a callback whose parameter
// types have to be inferred from the element type, which is a feature in its own
// right. `.length` is a fixed property returning `number` on both, so it needs
// neither.
//
// A union is looked through, not rejected: as in tsc, a property is readable on a
// union when every member has it, and its type is the union of the members'
// property types. Without this, `shape.kind` on an un-narrowed discriminated union
// would be reported as missing, so the very read that a `kind` check narrows on
// would be a false error before narrowing ever ran. A member that lacks the
// property makes the whole access an error, reported once on the union rather than
// once per member.
pub fn infer_member_access_type(
    object_type: TypeId,
    property_name: &str,
    span: Span,
    ctx: &mut CheckContext<'_, '_>,
) -> TypeId {
    // A constrained generic parameter (`T extends HasLength`) exposes its
    // constraint's members inside the function body, the same way tsc treats
    // `T`'s accessible shape as its constraint's shape. An unconstrained `T`
    // has no known members, so the lookup finds nothing and reports it.
    let effective_type = match ctx.arena.get(object_type) {
        Type::GenericParameter(_, _, Some(constraint)) => *constraint,
        _ => object_type,
    };

    // A readonly array has no method that changes it.
    let mutator = ctx.arena.is_readonly_array(effective_type)
        && matches!(
            property_name,
            "push"
                | "pop"
                | "shift"
                | "unshift"
                | "splice"
                | "sort"
                | "reverse"
                | "fill"
                | "copyWithin"
        );
    let found = if mutator {
        None
    } else {
        lookup_with_augmentation(ctx, effective_type, property_name)
    };
    match found {
        Some(found) => {
            if ctx.option(crate::check_options::OptionField::NoPropertyAccessFromIndexSignature)
                && !ctx.bracket_access
                && read_through_index_only(ctx, effective_type, property_name)
            {
                ctx.error(
                    crate::diagnostic_messages::messages::property_from_index_signature(
                        property_name,
                    ),
                    span,
                );
            }
            super::super::accessibility::check_member_accessibility(
                ctx,
                effective_type,
                property_name,
                span,
            );
            found
        }
        None => {
            // If the object type is or contains tsox's internal `error` sentinel
            // (a resolution failure), the lookup is incomplete: tsc resolved the
            // type and does not report here, so a "property does not exist" fired
            // on a half-resolved `error | {}` (or `error | <partial>`) is a false
            // positive. Suppress it and return the error sentinel, the same way
            // `check_callable` suppresses `Any | Error`.
            if type_is_or_contains_error(&ctx.arena, effective_type) {
                return ctx.arena.error();
            }
            // tsc looks for a newer `lib` before it offers a spelling: a member that a later
            // library declares is TS2550, not "did you mean".
            if let Some(lib) = global_type_name(&ctx.arena, effective_type).and_then(|name| {
                crate::bridge::lib_declarations::newer_lib_declaring(&name, property_name)
            }) {
                let message = crate::diagnostic_messages::messages::property_needs_newer_lib(
                    &ctx.arena,
                    property_name,
                    effective_type,
                    &lib,
                );
                ctx.error(message, span);
                return ctx.arena.error();
            }
            let names = super::spelling::member_names(ctx, effective_type);
            let suggestion =
                super::spelling::suggest(property_name, names.iter().map(String::as_str));
            let message = match suggestion {
                Some(suggestion) => {
                    crate::diagnostic_messages::messages::property_does_not_exist_suggestion(
                        &ctx.arena,
                        property_name,
                        effective_type,
                        &suggestion,
                    )
                }
                None => crate::diagnostic_messages::messages::property_does_not_exist(
                    &ctx.arena,
                    property_name,
                    effective_type,
                ),
            };
            ctx.error(message, span);
            ctx.arena.error()
        }
    }
}

/// True when `type_id` is tsox's internal `error` sentinel, or is a union that
/// has `error` as a constituent. Such a type means resolution failed partway:
/// tsc has the real type, so any property-access diagnostic fired on it is a
/// false positive.
fn type_is_or_contains_error(arena: &TypeArena, type_id: TypeId) -> bool {
    match arena.get(type_id) {
        Type::Error => true,
        Type::Union(members) => members.iter().any(|&m| type_is_or_contains_error(arena, m)),
        _ => false,
    }
}

// The members of a value: what the value declares itself, then what the library interface of its
// kind adds (`Array`, `String`, `Number`, `Object`, ...), read from the library the program loads.
// A program that declares the same interface again (`interface Array<T> {...}`) adds to it, so its
// own copy is looked up first, and then the library's copy under its hidden name. What is left is
// read from an index signature, after the members every object has.
fn lookup_with_augmentation(
    ctx: &mut CheckContext<'_, '_>,
    type_id: TypeId,
    property_name: &str,
) -> Option<TypeId> {
    if crate::stack_guard::exhausted() {
        crate::stack_guard::note_cut(crate::stack_guard::CutReason::StackExhausted);
        return None;
    }
    // A `Promise<T>` reads as its empty built-in body, so a file's own `interface Promise<T>`
    // (a `done`, or a `then` with a third callback) is looked up first: tsc merges it with the
    // library's, and what the file wrote is what its calls are written against.
    if let Some(value) = ctx.arena.promise_value_type(type_id)
        && let Some(found) =
            ctx.namespace
                .augmentation_member("Promise", property_name, &[value], &mut ctx.arena)
    {
        return Some(found);
    }
    if let Some(found) = own_member(&mut ctx.arena, type_id, property_name) {
        return Some(found);
    }
    let (interface, args): (&str, Vec<TypeId>) = match ctx.arena.get(type_id) {
        Type::Union(members) => {
            let members = members.clone();
            // A union of arrays and tuples is one array of the union of their elements, so its
            // methods are the array's (`(A[] | B[]).filter` is `(A | B)[]`'s `filter`), not a union
            // of overloaded functions that no call can pick from.
            if let Some(element) = array_like_union_element(ctx, &members) {
                let readonly = members.iter().any(|&m| ctx.arena.is_readonly_array(m));
                let array = if readonly {
                    ctx.arena.alloc_readonly_array(element)
                } else {
                    ctx.arena.alloc(Type::Array(element))
                };
                return lookup_with_augmentation(ctx, array, property_name);
            }
            let mut found = Vec::with_capacity(members.len());
            for member in members {
                found.push(lookup_with_augmentation(ctx, member, property_name)?);
            }
            return Some(ctx.arena.alloc_union(found));
        }
        // The opposite of a union: a value of `A & B` is an `A` and a `B`, so the members that
        // have the property all contribute, and its type is the intersection of what they give
        // (LLD 1.13). One whose members disagree about a discriminant is `never`.
        Type::Intersection(members) => {
            if ctx.arena.intersection_reduces_to_never(type_id) {
                return None;
            }
            let members = members.clone();
            let mut found = Vec::with_capacity(members.len());
            for member in members {
                if let Some(property_type) = lookup_with_augmentation(ctx, member, property_name) {
                    found.push(property_type);
                }
            }
            return match found.len() {
                0 => None,
                1 => Some(found[0]),
                _ => Some(
                    ctx.arena
                        .alloc_intersection(found)
                        .unwrap_or_else(|_| ctx.arena.error()),
                ),
            };
        }
        // A constrained type parameter reads its constraint's members. An unconstrained one has
        // none that tsc reports.
        Type::GenericParameter(_, _, Some(constraint)) => {
            let constraint = *constraint;
            return lookup_with_augmentation(ctx, constraint, property_name);
        }
        // `Readonly<T>` with `T extends C` has the members of `C`: the mapped type only copies
        // them, with the same optionality.
        Type::Mapped(mapped)
            if mapped.name_type.is_none()
                && matches!(mapped.optional, crate::types::MappedModifier::Keep)
                && matches!(
                    mapped.source.map(|s| ctx.arena.get(s)),
                    Some(Type::GenericParameter(_, _, Some(_)))
                ) =>
        {
            let Some(Type::GenericParameter(_, _, Some(constraint))) =
                mapped.source.map(|s| ctx.arena.get(s).clone())
            else {
                return None;
            };
            return lookup_with_augmentation(ctx, constraint, property_name);
        }
        Type::Array(element) => ("Array", vec![*element]),
        // A tuple has the members of an array of its elements, past its own length.
        Type::Tuple(elements) => {
            let elements = elements.clone();
            let element = tuple_element_union(&mut ctx.arena, &elements, false);
            ("Array", vec![element])
        }
        Type::String | Type::StringLiteral(_) => ("String", Vec::new()),
        Type::Number | Type::NumberLiteral(_) => ("Number", Vec::new()),
        Type::Boolean | Type::BooleanLiteral(_) => ("Boolean", Vec::new()),
        Type::BigInt => ("BigInt", Vec::new()),
        Type::Function(_) => ("Function", Vec::new()),
        Type::Object(_) | Type::NonPrimitive => ("Object", Vec::new()),
        _ => return None,
    };
    // A program that declares the interface itself keeps the library's copy under a hidden name;
    // its members are still the interface's.
    let first = ctx
        .namespace
        .augmentation_member_on(
            interface,
            property_name,
            &args,
            Some(type_id),
            &mut ctx.arena,
        )
        .or_else(|| {
            let hidden = crate::namespace::Parked::Global.name(interface);
            ctx.namespace.augmentation_member_on(
                &hidden,
                property_name,
                &args,
                Some(type_id),
                &mut ctx.arena,
            )
        });
    if let Some(found) = first {
        return Some(found);
    }
    if let Some(found) = lookup_through_bases(ctx, type_id, property_name, 0) {
        return Some(found);
    }
    // Everything but `any` is also an `Object`.
    if interface != "Object"
        && let Some(found) =
            ctx.namespace
                .augmentation_member("Object", property_name, &[], &mut ctx.arena)
    {
        return Some(found);
    }
    let found = index_fallback(&mut ctx.arena, type_id, property_name)?;
    // A name that only an index signature supplies may be absent at run time.
    if ctx.option(crate::check_options::OptionField::NoUncheckedIndexedAccess)
        && read_through_index_only(ctx, type_id, property_name)
    {
        let undefined = ctx.arena.undefined();
        return Some(ctx.arena.alloc_union(vec![found, undefined]));
    }
    Some(found)
}

// What a value declares itself: an object's own properties, a tuple's length and the error type.
// Every other member comes from the library interface (`lookup_with_augmentation`).
fn own_member(arena: &mut TypeArena, type_id: TypeId, property_name: &str) -> Option<TypeId> {
    match arena.get(type_id) {
        Type::Any | Type::Error => Some(arena.error()),
        Type::Object(object) => object
            .properties
            .iter()
            .find(|p| *p.name == *property_name)
            .map(|p| p.type_id),
        Type::Tuple(elements) if property_name == "length" => {
            let elements = elements.clone();
            Some(tuple_length_type(arena, &elements))
        }
        _ => None,
    }
}

// The index signature of an object (its string index for any name, its number index for a number
// name), or for a `Record` the value type when the name is a member of its key type.
fn index_fallback(arena: &mut TypeArena, type_id: TypeId, property_name: &str) -> Option<TypeId> {
    if let Type::Object(object) = arena.get(type_id)
        && let Some(found) = index_member(object, property_name)
    {
        return Some(found);
    }
    let (key_domain, value_type) = arena
        .record_key_type(type_id)
        .zip(arena.record_value_type(type_id))?;
    let property_key = arena.alloc(Type::StringLiteral(property_name.into()));
    crate::subtyping::is_subtype(arena, property_key, key_domain).then_some(value_type)
}

// The type of `property_name` on `type_id`, or None when it is not there. It reports
// nothing itself, so a union can ask every member and let the caller report once.
// `any` and the error type answer with the error type: they are compatible with
// everything, which stops one failure from cascading into more diagnostics.
// What an index signature of the object gives for a name it does not list: the string
// index for any name, the number index for a name that reads as a number.
fn index_member(object: &crate::types::ObjectType, name: &str) -> Option<TypeId> {
    let numeric = !name.is_empty()
        && name.chars().all(|c| c.is_ascii_digit())
        && (name == "0" || !name.starts_with('0'));
    if numeric && let Some(index) = &object.number_index {
        return Some(index.value);
    }
    object.string_index.as_ref().map(|index| index.value)
}

fn read_through_index_only(ctx: &CheckContext<'_, '_>, type_id: TypeId, name: &str) -> bool {
    // The members every value has (`toString`, `hasOwnProperty`...) come from `Object`, not the
    // index signature, so they are never possibly-undefined.
    if matches!(
        name,
        "toString"
            | "toLocaleString"
            | "valueOf"
            | "hasOwnProperty"
            | "isPrototypeOf"
            | "propertyIsEnumerable"
    ) {
        return false;
    }
    matches!(
        ctx.arena.get(type_id),
        Type::Object(o) if (o.string_index.is_some() || o.number_index.is_some())
            && !o.properties.iter().any(|p| *p.name == *name)
    )
}

// Problem: reading a property of `string | null` reported "Property 'length' does not
// exist on type 'string | null'", but tsc reports the cause, not the symptom:
// "'x' is possibly 'null'." (TS18047, 18048 for undefined, 18049 for both), and names the
// object the way it is written (`x`, `user.address`). Without a name (a call result, an
// index) tsc says "Object is possibly 'null'." (TS2531, 2532, 2533).
// Picked: report that once on the object, then look the property up on what is left
// once null and undefined are taken away, so a property that really is missing is still
// reported and one that is present is not. A type that is only null or undefined has
// nothing left, and tsc stops there, so the access is silently an error type.
//
// An optional chain is the one place that is not a mistake. `a?.b.c` is one chain: the
// undefined that `a?.b` gains from short-circuiting is not something `.c` has to
// guard against, and `a?.b` itself is the guard for `a`. Inside a chain the nullish
// members are taken away without a report, and the second value returned says so, so
// the caller can put `undefined` back on the result, as the chain would at runtime.
// Cost: inside a chain a member that is genuinely `T | null` is not reported either,
// since its type cannot be told apart from one the chain made nullish. That can only
// miss an error, never invent one.
pub(super) fn strip_nullish_object(
    object: &Expression,
    object_type: TypeId,
    optional: bool,
    ctx: &mut CheckContext<'_, '_>,
) -> (TypeId, bool) {
    let (has_null, has_undefined) = nullish_members(ctx, object_type);
    if !has_null && !has_undefined {
        return (object_type, false);
    }
    let rest = narrow_to_non_nullish(&mut ctx.arena, object_type);
    if optional {
        // `a?.b`: this link is the guard, and `with_optional` handles its own undefined.
        return (object_type, false);
    }
    if chain_has_optional(object) {
        return (rest, true);
    }
    // A literal `null` or `undefined` used as the object is not "possibly" anything: nothing is
    // left once it is taken away, and tsc names the value itself (TS18050), not the cause.
    let mut bare = object;
    while let Expression::ParenthesizedExpression(inner) = bare {
        bare = &inner.expression;
    }
    let literal = match bare {
        Expression::NullLiteral(_) => Some("null"),
        Expression::Identifier(ident) if ident.name.as_str() == "undefined" => Some("undefined"),
        _ => None,
    };
    if let Some(value) = literal
        && rest == ctx.arena.never()
        && ctx.option(crate::check_options::OptionField::StrictNullChecks)
    {
        ctx.error(
            crate::diagnostic_messages::messages::value_cannot_be_used_here(value),
            object.span(),
        );
        return (ctx.arena.error(), false);
    }
    if ctx.option(crate::check_options::OptionField::StrictNullChecks) {
        ctx.error(
            crate::diagnostic_messages::messages::possibly_nullish(
                entity_name(object).as_deref(),
                has_null,
                has_undefined,
            ),
            object.span(),
        );
    }
    if rest == ctx.arena.never() {
        return (ctx.arena.error(), false);
    }
    (rest, false)
}

// The result of a link inside an optional chain gains `undefined`: if an earlier `?.`
// short-circuited, the whole chain is undefined.
pub(super) fn with_chain_undefined(
    result: TypeId,
    short_circuits: bool,
    ctx: &mut CheckContext<'_, '_>,
) -> TypeId {
    if !short_circuits {
        return result;
    }
    let undefined = ctx.arena.undefined();
    ctx.arena.alloc_union(vec![result, undefined])
}

// True when `expr` is, or hangs off, an optional link (`a?.b`, `a?.[0]`, `a?.()`).
// Parentheses end the chain, as they do in tsc: `(a?.b).c` is checked like any access.
fn chain_has_optional(expr: &Expression) -> bool {
    match expr {
        Expression::StaticMemberExpression(member) => {
            member.optional || chain_has_optional(&member.object)
        }
        Expression::ComputedMemberExpression(member) => {
            member.optional || chain_has_optional(&member.object)
        }
        Expression::CallExpression(call) => call.optional || chain_has_optional(&call.callee),
        _ => false,
    }
}

pub(super) fn infer_member_access_type_with_optional(
    object_type: TypeId,
    property_name: &str,
    optional: bool,
    span: Span,
    ctx: &mut CheckContext<'_, '_>,
) -> TypeId {
    // tsc's report for `a.b` on `unknown` is TS18046, never a missing property. Here it is
    // mostly an inference that found nothing. (Destructuring `unknown` is reported.)
    if object_type == ctx.arena.unknown() {
        return ctx.arena.error();
    }
    if !optional {
        return infer_member_access_type(object_type, property_name, span, ctx);
    }

    // a?.b short-circuits to undefined at runtime when a is null or undefined, so
    // the property is looked up on the non-nullish narrowing of the object type,
    // and undefined is added back into the result to reflect that short-circuit.
    let non_nullish = narrow_to_non_nullish(&mut ctx.arena, object_type);
    let property_type = infer_member_access_type(non_nullish, property_name, span, ctx);
    ctx.arena
        .alloc_union(vec![property_type, ctx.arena.undefined()])
}

// `length` of a tuple: the one length a fixed tuple has, the lengths between the required
// count and the full count when elements are optional, and plain `number` with a rest element.
fn tuple_length_type(arena: &mut TypeArena, elements: &[crate::types::TupleElement]) -> TypeId {
    if elements.iter().any(|e| e.rest) {
        return arena.number();
    }
    let required = elements.iter().filter(|e| !e.optional).count();
    let lengths: Vec<TypeId> = (required..=elements.len())
        .map(|length| arena.alloc(Type::NumberLiteral(length as f64)))
        .collect();
    arena.alloc_union(lengths)
}

// What any element of the tuple can be, the type an array of them would have. An optional
// element can be missing, so `with_missing` adds `undefined` for it (an index read does,
// a method receiver does not). The empty tuple has no element: `never`.
/// The element type of a union whose every member is an array or a tuple, or `None` when some
/// member is not array-like.
fn array_like_union_element(ctx: &mut CheckContext<'_, '_>, members: &[TypeId]) -> Option<TypeId> {
    let mut elements = Vec::with_capacity(members.len());
    for &member in members {
        let element = match ctx.arena.get(member).clone() {
            Type::Array(element) => element,
            Type::Tuple(tuple) => tuple_element_union(&mut ctx.arena, &tuple, false),
            _ => return None,
        };
        elements.push(element);
    }
    Some(ctx.arena.alloc_union(elements))
}

pub fn tuple_element_union(
    arena: &mut TypeArena,
    elements: &[crate::types::TupleElement],
    with_missing: bool,
) -> TypeId {
    let mut members = Vec::with_capacity(elements.len() + 1);
    for element in elements {
        if !members.contains(&element.type_id) {
            members.push(element.type_id);
        }
        if with_missing && element.optional {
            let undefined = arena.undefined();
            if !members.contains(&undefined) {
                members.push(undefined);
            }
        }
    }
    match members.len() {
        0 => arena.never(),
        1 => members[0],
        _ => arena.alloc_union(members),
    }
}

fn contains_bigint_index_key(arena: &crate::arena::TypeArena, type_id: TypeId) -> bool {
    match arena.get(type_id) {
        Type::BigInt => true,
        Type::Union(members) => members
            .iter()
            .any(|member| contains_bigint_index_key(arena, *member)),
        Type::GenericParameter(_, _, Some(bound)) => contains_bigint_index_key(arena, *bound),
        _ => false,
    }
}

pub(super) fn infer_computed_member_access_type(
    object_type: TypeId,
    key_expr: &Expression,
    optional: bool,
    span: Span,
    scoping: &Scoping,
    ctx: &mut CheckContext<'_, '_>,
) -> TypeId {
    let mut well_known_symbol = false;
    // `x[Symbol.toStringTag]`: a well-known symbol names the member stored as `@@toStringTag`.
    // Where the object has it, that is its type; where it does not, the access is left to the
    // general path below, which reads it as unchecked.
    if let Expression::StaticMemberExpression(member) = key_expr
        && let Expression::Identifier(symbol) = &member.object
        && symbol.name == "Symbol"
        && symbol
            .reference_id
            .get()
            .is_none_or(|id| scoping.get_reference(id).symbol_id().is_none())
    {
        well_known_symbol = true;
        let name = format!("@@{}", member.property.name);
        let effective = match ctx.arena.get(object_type) {
            Type::GenericParameter(_, _, Some(constraint)) => *constraint,
            _ => object_type,
        };
        if let Some(found) = lookup_with_augmentation(ctx, effective, &name) {
            return found;
        }
    }
    let key_type = infer_expression_type(key_expr, scoping, ctx);
    // A symbol whose own type is not known here names no member to report as missing.
    if well_known_symbol && matches!(ctx.arena.get(key_type), Type::Any) {
        return key_type;
    }

    // JavaScript property keys are string, number or symbol. bigint is deliberately not
    // coerced to a string for bracket access: `obj[1n]` is TS2538 even though an object
    // literal's runtime property names are strings. Keep this check before Record, tuple,
    // array and object index-signature paths so no shape accidentally accepts bigint.
    if contains_bigint_index_key(&ctx.arena, key_type) {
        ctx.error(
            crate::diagnostic_messages::messages::bigint_index_type_invalid(&ctx.arena, key_type),
            key_expr.span(),
        );
        return ctx.arena.error();
    }

    // Record<K, V> is an opaque application while K is generic, but the key domain
    // remains semantically relevant. A computed lookup is valid only when the entire
    // expression key type is assignable to K; only then does it yield V. In particular,
    // a plain `string` cannot index `Record<K, V>` when K is an unknown subtype of string.
    let effective_object_type = match ctx.arena.get(object_type) {
        Type::GenericParameter(_, _, Some(constraint)) => *constraint,
        _ => object_type,
    };
    if let (Some(key_domain), Some(value_type)) = (
        ctx.arena.record_key_type(effective_object_type),
        ctx.arena.record_value_type(effective_object_type),
    ) {
        if crate::subtyping::is_subtype(&ctx.arena, key_type, key_domain) {
            return value_type;
        }
        ctx.error(
            crate::diagnostic_messages::messages::element_implicitly_any(
                &ctx.arena,
                key_type,
                effective_object_type,
            ),
            span,
        );
        return ctx.arena.error();
    }

    // A tuple knows its elements, so a literal index names one of them: `t[0]` on
    // `[string, number]` is `string`, with no `undefined` added, and an index past the end
    // is an error, as in tsc. Any other number-typed index can be any element.
    if let Type::Tuple(elements) = ctx.arena.get(object_type).clone() {
        let rest = elements.last().filter(|e| e.rest).map(|e| e.type_id);
        let fixed = elements.len() - usize::from(rest.is_some());
        match ctx.arena.get(key_type) {
            &Type::NumberLiteral(value) if value >= 0.0 && value.fract() == 0.0 => {
                let index = value as usize;
                if index < fixed {
                    let element = elements[index];
                    return if element.optional {
                        ctx.arena
                            .alloc_union(vec![element.type_id, ctx.arena.undefined()])
                    } else {
                        element.type_id
                    };
                }
                return match rest {
                    // Past the fixed elements a rest element answers, as an array does.
                    Some(rest) => ctx.arena.alloc_union(vec![rest, ctx.arena.undefined()]),
                    // tsc reports the index (TS2493 at the number, not at the whole access)
                    // and then reads it as `undefined`, so `const n: number = t[2]` is a
                    // second error there too.
                    None => {
                        ctx.error(
                            crate::diagnostic_messages::messages::tuple_index_out_of_bounds(
                                &ctx.arena,
                                object_type,
                                elements.len(),
                                index,
                            ),
                            key_expr.span(),
                        );
                        ctx.arena.undefined()
                    }
                };
            }
            // `t[-1]`: TS2514 at the index, and the read is `undefined`. A tuple with a rest
            // element is left to the paths below, as tsc does.
            &Type::NumberLiteral(value)
                if value < 0.0 && value.fract() == 0.0 && rest.is_none() =>
            {
                ctx.error(
                    crate::diagnostic_messages::messages::tuple_negative_index(),
                    key_expr.span(),
                );
                return ctx.arena.undefined();
            }
            Type::Number | Type::Any => {
                let union = tuple_element_union(&mut ctx.arena, &elements, true);
                return if rest.is_some() {
                    ctx.arena.alloc_union(vec![union, ctx.arena.undefined()])
                } else {
                    union
                };
            }
            _ => {}
        }
    }

    if let &Type::Array(element_type) = ctx.arena.get(object_type) {
        // Every access to an array element, whether the index is a literal or
        // not, includes undefined: a literal index being in range is no more
        // provable at compile time than a variable one is, since this checker
        // (like tsc under noUncheckedIndexedAccess) does not track array
        // lengths. `arr[0]` and `arr[i]` are both indexing past the end of a
        // real array at runtime if the array turns out to be empty.
        // `any`, `unknown` and an error type absorb `undefined` in a union, so an element of
        // one of those stays as it is: `comments[i].x` on a `Missing[]` is not "possibly
        // undefined".
        let absorbs_undefined =
            [ctx.arena.any(), ctx.arena.unknown(), ctx.arena.error()].contains(&element_type);
        if absorbs_undefined
            || !ctx.option(crate::check_options::OptionField::NoUncheckedIndexedAccess)
        {
            return element_type;
        }
        return ctx
            .arena
            .alloc_union(vec![element_type, ctx.arena.undefined()]);
    }

    if let Type::Object(object) = ctx.arena.get(object_type) {
        let by_key = match ctx.arena.get(key_type) {
            // A string literal that names no property of the object reads the string index, as
            // tsc does (`c['']` on a class with `[x: string]: string`).
            Type::String | Type::StringLiteral(_) => object.string_index.as_ref().map(|i| i.value),
            Type::Number | Type::NumberLiteral(_) => object
                .number_index
                .as_ref()
                .or(object.string_index.as_ref())
                .map(|i| i.value),
            // A key typed `any` names whatever the object indexes by: its string index, else its
            // number index, as tsc reads it.
            Type::Any => object
                .string_index
                .as_ref()
                .or(object.number_index.as_ref())
                .map(|i| i.value),
            _ => None,
        };
        if let Some(value) = by_key {
            if ctx.option(crate::check_options::OptionField::NoUncheckedIndexedAccess) {
                let undefined = ctx.arena.undefined();
                return ctx.arena.alloc_union(vec![value, undefined]);
            }
            return value;
        }
    }

    let Expression::StringLiteral(key) = key_expr else {
        // A key typed plain `string`, `number` or `any` cannot name any particular
        // property, and a plain object type has no index signature to fall back
        // on, so tsc rejects the access under noImplicitAny. Any other key (a
        // literal type, a union of literals, a generic parameter) may well be
        // valid, and is a shape this checker cannot evaluate yet, so it is still
        // reported as unsupported rather than guessed at.
        let plain_object = matches!(ctx.arena.get(object_type), Type::Object(_));
        let plain_key = matches!(
            ctx.arena.get(key_type),
            Type::String | Type::Number | Type::Any
        );
        if plain_object && plain_key {
            if !ctx.option(crate::check_options::OptionField::NoImplicitAny) {
                return ctx.arena.any();
            }
            ctx.error(
                crate::diagnostic_messages::messages::element_implicitly_any(
                    &ctx.arena,
                    key_type,
                    object_type,
                ),
                span,
            );
        } else {
            ctx.warning(
                crate::diagnostic_messages::messages::unimplemented_computed_member_key(),
                span,
            );
        }
        return ctx.arena.error();
    };

    // On a plain object type a missing property named by a string literal is not
    // "property does not exist" (TS2339): tsc, indexing with brackets under
    // noImplicitAny, reports the implicit-any element access (TS7053).
    if matches!(ctx.arena.get(object_type), Type::Object(_))
        && lookup_with_augmentation(ctx, object_type, &key.value).is_none()
        && !ctx.arena.is_promise(object_type)
    {
        // Without noImplicitAny the access is `any`, with no report.
        if !ctx.option(crate::check_options::OptionField::NoImplicitAny) {
            return ctx.arena.any();
        }
        ctx.error(
            crate::diagnostic_messages::messages::element_implicitly_any(
                &ctx.arena,
                key_type,
                object_type,
            ),
            span,
        );
        return ctx.arena.error();
    }

    ctx.bracket_access = true;
    let result =
        infer_member_access_type_with_optional(object_type, &key.value, optional, span, ctx);
    ctx.bracket_access = false;
    result
}

pub(super) fn infer_chain_element_type(
    element: &oxc_ast::ast::ChainElement,
    scoping: &Scoping,
    ctx: &mut CheckContext<'_, '_>,
) -> TypeId {
    use oxc_ast::ast::ChainElement;

    match element {
        // The last link of a chain. `a?.b.c` ends here, on `.c`, whose object `a?.b` is
        // `Inner | undefined`: the undefined is the chain's short-circuit, so it is taken
        // away for the lookup and put back on the result (see strip_nullish_object).
        ChainElement::StaticMemberExpression(member) => {
            let object_type = infer_expression_type(&member.object, scoping, ctx);
            let (object_type, short_circuits) =
                strip_nullish_object(&member.object, object_type, member.optional, ctx);
            let property_type = infer_member_access_type_with_optional(
                object_type,
                &member.property.name,
                member.optional,
                member.span(),
                ctx,
            );
            with_chain_undefined(property_type, short_circuits, ctx)
        }
        ChainElement::ComputedMemberExpression(member) => {
            let object_type = infer_expression_type(&member.object, scoping, ctx);
            let (object_type, short_circuits) =
                strip_nullish_object(&member.object, object_type, member.optional, ctx);
            let element_type = infer_computed_member_access_type(
                object_type,
                &member.expression,
                member.optional,
                member.span(),
                scoping,
                ctx,
            );
            with_chain_undefined(element_type, short_circuits, ctx)
        }
        _ => {
            ctx.warning(
                crate::diagnostic_messages::messages::unimplemented_optional_chain_link(),
                element.span(),
            );
            ctx.arena.error()
        }
    }
}

// The name of the global type a value's members come from, as tsc's `getApparentType(..).symbol`
// names it: `Array` for `number[]`, `Map` for `Map<string, number>`, `SymbolConstructor` for the
// `Symbol` value, `Intl` for the namespace. A union or an anonymous type has none.
fn global_type_name(arena: &crate::arena::TypeArena, type_id: TypeId) -> Option<String> {
    let shown = crate::type_display::display_type(arena, type_id);
    if shown.contains(" | ") || shown.contains(" & ") || shown.starts_with('{') {
        return None;
    }
    if shown.ends_with("[]") {
        return Some("Array".to_string());
    }
    if shown.starts_with('"') {
        return Some("String".to_string());
    }
    let shown = shown.strip_prefix("typeof ").unwrap_or(&shown);
    let name = shown.split('<').next().unwrap_or(shown);
    if name.is_empty() || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
        return None;
    }
    Some(match name {
        "string" => "String".to_string(),
        "number" => "Number".to_string(),
        "boolean" => "Boolean".to_string(),
        "bigint" => "BigInt".to_string(),
        "symbol" => "Symbol".to_string(),
        _ => name.to_string(),
    })
}

// The interface behind `type_id` copies the members of each base it extends as its declaring
// unit saw them. A member the base gained in another file (`IteratorObject`'s helpers, added by a
// `declare global` part) is not among them, so it is asked of the base's merged global parts, with
// the arguments the interface gave the base.
fn lookup_through_bases(
    ctx: &mut CheckContext<'_, '_>,
    type_id: TypeId,
    property_name: &str,
    depth: u32,
) -> Option<TypeId> {
    if depth > 6 {
        return None;
    }
    let (slot, bindings) = if let Some(base) = ctx.arena.app_base_of(type_id) {
        let (slot, _) = ctx.arena.decl_parts(base)?;
        let parameters = ctx
            .arena
            .decl_params(base)
            .map(<[_]>::to_vec)
            .unwrap_or_default();
        let arguments = ctx
            .arena
            .app_parts(type_id)
            .map(|(_, a)| a.to_vec())
            .unwrap_or_default();
        if parameters.len() != arguments.len() {
            return None;
        }
        (
            slot,
            parameters.into_iter().zip(arguments).collect::<Vec<_>>(),
        )
    } else {
        (ctx.arena.slot_of(type_id)?, Vec::new())
    };
    let bases = ctx.arena.decl_bases(slot).to_vec();
    for (name, base_arguments) in bases {
        let base_arguments: Vec<TypeId> = base_arguments
            .into_iter()
            .map(|argument| {
                crate::semantic::substitute_bound_type_params(&mut ctx.arena, argument, &bindings)
            })
            .collect();
        let Some(hidden) = crate::bridge::imports::bind_base_global(ctx, &name) else {
            continue;
        };
        if let Some(found) = ctx.namespace.augmentation_member_on(
            &hidden,
            property_name,
            &base_arguments,
            None,
            &mut ctx.arena,
        ) {
            return Some(found);
        }
    }
    None
}
