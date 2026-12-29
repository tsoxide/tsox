use oxc_ast::ast::{
    BindingPattern, FormalParameters, PropertyKey, TSConditionalType, TSInferType,
    TSMethodSignature, TSMethodSignatureKind, TSSignature, TSTupleElement, TSTupleType, TSType,
    TSTypeAnnotation, TSTypeName, TSTypeOperatorOperator, TSTypeQueryExprName,
};
use oxc_ast_visit::{Visit, walk};
use oxc_span::GetSpan;

use crate::arena::{TypeArena, TypeId};
use crate::namespace::{Resolution, TypeNamespace};
use crate::types::{
    ConditionalType, FunctionType, FunctionTypeParam, ObjectType, Param, PropertyEntry,
    TupleElement, Type, TypeParameterId,
};

pub fn resolve_type_annotation(
    annotation: &TSTypeAnnotation,
    namespace: &mut TypeNamespace,
    arena: &mut TypeArena,
) -> Option<TypeId> {
    resolve_ts_type(&annotation.type_annotation, namespace, arena)
}

/// Resolve the explicit type-parameter list owned by a function or method signature.
/// The caller must have pushed this declaration's type-parameter scope already, so
/// constraints/defaults resolve to the same stable GenericParameter nodes as the
/// parameter and return annotations.
pub fn resolve_function_type_params(
    declared: Option<&oxc_ast::ast::TSTypeParameterDeclaration<'_>>,
    namespace: &mut TypeNamespace,
    arena: &mut TypeArena,
) -> Vec<FunctionTypeParam> {
    let Some(declared) = declared else {
        return Vec::new();
    };
    let file_id = namespace.file_id();
    declared
        .params
        .iter()
        .enumerate()
        .map(|(index, param)| {
            let id = TypeParameterId::with_file(file_id, param.span().start, index as u32);
            let constraint = namespace.type_param_constraint(arena, id);
            let default = if param.default.is_some() {
                namespace.resolve_type_param_default(arena, declared, index)
            } else {
                None
            };
            FunctionTypeParam {
                id,
                name: param.name.name.to_string(),
                constraint,
                default,
            }
        })
        .collect()
}

// `[A, B?, ...C[]]`. A form this checker does not model (a rest element that is not an
// array or a tuple, such as the variadic `...T`, or a rest element that is not last) gives
// None, the same answer a tuple annotation got before tuples existed, so it stays as
// permissive as it was. A spread of a tuple (`[A, ...[B, C]]`) is spliced in place.
fn resolve_tuple_type(
    tuple: &TSTupleType,
    namespace: &mut TypeNamespace,
    arena: &mut TypeArena,
) -> Option<TypeId> {
    let mut elements: Vec<TupleElement> = Vec::with_capacity(tuple.element_types.len());
    let mut generic: Vec<usize> = Vec::new();
    for written in &tuple.element_types {
        resolve_tuple_element(
            written,
            false,
            namespace,
            arena,
            &mut elements,
            &mut generic,
        )?;
    }
    // A spread of something still generic (`[...A, ...B]`): every rest element is then an
    // operand, a tuple or array type spliced in once it is known, and reduction decides.
    if !generic.is_empty() {
        for (index, element) in elements.iter_mut().enumerate() {
            if element.rest && !generic.contains(&index) {
                element.type_id = arena.alloc(Type::Array(element.type_id));
            }
        }
        return Some(crate::semantic::generics::reduce_variadic(arena, elements));
    }

    // One rest element, last; nothing required after an optional one.
    let rest_count = elements.iter().filter(|e| e.rest).count();
    if rest_count > 1 || (rest_count == 1 && !elements.last().is_some_and(|e| e.rest)) {
        return None;
    }
    let mut seen_optional = false;
    for element in &elements {
        if element.optional {
            seen_optional = true;
        } else if seen_optional && !element.rest {
            return None;
        }
    }
    Some(arena.alloc_tuple(elements))
}

fn resolve_tuple_element(
    written: &TSTupleElement,
    labeled_optional: bool,
    namespace: &mut TypeNamespace,
    arena: &mut TypeArena,
    out: &mut Vec<TupleElement>,
    generic: &mut Vec<usize>,
) -> Option<()> {
    match written {
        TSTupleElement::TSOptionalType(optional) => {
            let type_id = resolve_ts_type(&optional.type_annotation, namespace, arena)?;
            out.push(TupleElement {
                type_id,
                optional: true,
                rest: false,
            });
        }
        TSTupleElement::TSRestType(rest) => {
            let annotation = match &rest.type_annotation {
                TSType::TSNamedTupleMember(member) => member.element_type.as_ts_type()?,
                other => other,
            };
            let spread = resolve_ts_type(annotation, namespace, arena)?;
            match arena.raw(spread).clone() {
                Type::Array(element) => out.push(TupleElement {
                    type_id: element,
                    optional: false,
                    rest: true,
                }),
                Type::Tuple(inner) => out.extend(inner),
                Type::GenericParameter(..)
                | Type::Variadic(_)
                | Type::IndexedAccess(..)
                | Type::Conditional(_)
                | Type::Ref(_)
                | Type::App(..)
                | Type::Named(..) => {
                    generic.push(out.len());
                    out.push(TupleElement {
                        type_id: spread,
                        optional: false,
                        rest: true,
                    });
                }
                _ => return None,
            }
        }
        other => match other.as_ts_type()? {
            // `[name: string]` and `[name?: string]`: the label only changes how the
            // tuple prints in tsc, so it is dropped.
            TSType::TSNamedTupleMember(member) => {
                return resolve_tuple_element(
                    &member.element_type,
                    labeled_optional || member.optional,
                    namespace,
                    arena,
                    out,
                    generic,
                );
            }
            ty => {
                let type_id = resolve_ts_type(ty, namespace, arena)?;
                out.push(TupleElement {
                    type_id,
                    optional: labeled_optional,
                    rest: false,
                });
            }
        },
    }
    Some(())
}

pub fn resolve_ts_type(
    ty: &TSType,
    namespace: &mut TypeNamespace,
    arena: &mut TypeArena,
) -> Option<TypeId> {
    // A type written as `number[][][]...` nests as deep as the file lets it, and each level
    // is a call here. Past the stack budget the type is unknown and the file says so once.
    if crate::stack_guard::exhausted() {
        namespace.note_depth_cut();
        return Some(arena.error());
    }
    match ty {
        TSType::TSNumberKeyword(_) => Some(arena.number()),
        TSType::TSStringKeyword(_) => Some(arena.string()),
        TSType::TSBooleanKeyword(_) => Some(arena.boolean()),
        TSType::TSBigIntKeyword(_) => Some(arena.bigint()),
        TSType::TSNullKeyword(_) => Some(arena.null()),
        TSType::TSUndefinedKeyword(_) => Some(arena.undefined()),
        TSType::TSAnyKeyword(_) => Some(arena.any()),
        TSType::TSUnknownKeyword(_) => Some(arena.unknown()),
        TSType::TSObjectKeyword(_) => Some(arena.alloc(Type::NonPrimitive)),
        TSType::TSNeverKeyword(_) => Some(arena.never()),
        TSType::TSVoidKeyword(_) => Some(arena.void()),
        // `x is T` is a boolean to every caller; `asserts x is T` returns nothing. What the
        // predicate says about the argument is recorded separately (see TypePredicate).
        TSType::TSTypePredicate(predicate) => Some(if predicate.asserts {
            arena.void()
        } else {
            arena.boolean()
        }),

        TSType::TSArrayType(array) => {
            let element = resolve_ts_type(&array.element_type, namespace, arena)?;
            Some(arena.alloc(Type::Array(element)))
        }

        TSType::TSTupleType(tuple) => resolve_tuple_type(tuple, namespace, arena),

        TSType::TSUnionType(union) => {
            let mut members = Vec::with_capacity(union.types.len());
            for member in &union.types {
                members.push(resolve_ts_type(member, namespace, arena)?);
            }
            Some(arena.alloc_union(members))
        }

        // `A & B`. alloc_intersection does the work (LLD 1.13): flattening, the
        // primitive rules, distribution over unions. One that would distribute into too
        // many members is TS2590 in tsc. It reads as the error type, which suppresses what
        // would follow from it, and its span is noted on the namespace for the checker to
        // report, since resolving an annotation has no diagnostics of its own to write to.
        TSType::TSIntersectionType(intersection) => {
            let mut members = Vec::with_capacity(intersection.types.len());
            for member in &intersection.types {
                members.push(resolve_ts_type(member, namespace, arena)?);
            }
            match arena.alloc_intersection(members) {
                Ok(id) => Some(id),
                Err(_) => {
                    namespace.note_too_complex(intersection.span);
                    Some(arena.error())
                }
            }
        }

        // `{ [K in C as N]: V }`, with the `?` and `-?` modifiers. K is bound in N and V only.
        TSType::TSMappedType(mapped) => resolve_mapped_arm(mapped, namespace, arena),

        TSType::TSConditionalType(conditional) => {
            resolve_conditional_arm(conditional, namespace, arena)
        }

        TSType::TSTypeLiteral(literal) => {
            // resolve_object_members takes references to signatures rather than
            // owned ones so the interface-merging call site in namespace.rs can
            // pass members gathered from more than one declaration; a plain type
            // literal only ever has the one Vec of its own, so this collects a
            // Vec of references to it just to match that shared shape.
            let members: Vec<&TSSignature> = literal.members.iter().collect();
            resolve_object_members(&members, namespace, arena)
        }

        // Problem: `new (...args: any[]) => T` was unresolvable, so every generic taking a
        // class constructor (`make<T>(c: Ctor<T>)`) went unchecked.
        // Picked: a constructor type is the same signature as a function type. A class value
        // is already declared as a function returning its instance (declare_class_constructor),
        // so inference and assignment through it work without a second kind of type.
        // Cost: a plain function is accepted where a constructor is wanted, and a constructor
        // type can be called without `new`; both can only miss an error.
        TSType::TSConstructorType(ctor) => {
            let scope = namespace.push_decl_type_params(arena, ctor.type_parameters.as_deref());
            namespace.note_implicit_any_params(&ctor.params);
            let params = resolve_params_with_any_fallback(&ctor.params, namespace, arena);
            let return_type = resolve_type_annotation(&ctor.return_type, namespace, arena);
            let type_params =
                resolve_function_type_params(ctor.type_parameters.as_deref(), namespace, arena);
            namespace.pop_type_params(scope);
            Some(arena.alloc(Type::Function(crate::types::FunctionType {
                params,
                return_type: return_type?,
                type_params,
                is_untyped: false,
                construct: true,
            })))
        }

        TSType::TSFunctionType(func_type) => {
            let scope =
                namespace.push_decl_type_params(arena, func_type.type_parameters.as_deref());
            namespace.note_implicit_any_params(&func_type.params);
            let params = resolve_params_with_any_fallback(&func_type.params, namespace, arena);
            let return_type = resolve_type_annotation(&func_type.return_type, namespace, arena);
            let type_params = resolve_function_type_params(
                func_type.type_parameters.as_deref(),
                namespace,
                arena,
            );
            namespace.pop_type_params(scope);
            Some(arena.alloc(Type::Function(crate::types::FunctionType {
                params,
                return_type: return_type?,
                type_params,
                is_untyped: false,
                construct: false,
            })))
        }

        // Problem: `(string | null)[]` was unresolvable, because oxc keeps the parentheses
        // as their own node and nothing here looked through it. Any function with such a
        // parameter was left undeclared and its body went unchecked.
        // Picked: a parenthesized type is the type inside it.
        TSType::TSParenthesizedType(inner) => {
            resolve_ts_type(&inner.type_annotation, namespace, arena)
        }

        TSType::TSLiteralType(literal) => resolve_literal_type(&literal.literal, arena),

        // `import("x").Name` and `typeof import("x")`: the import pass bound each one under
        // a name made from the specifier, so reading it is a lookup. A qualifier that is a
        // dotted path is looked up whole; type arguments and import options are not read.
        TSType::TSImportType(import) => {
            if import.options.is_some() {
                return None;
            }
            let name = import_type_name(&import.source.value, import.qualifier.as_ref()?)?;
            if import.type_arguments.is_some() {
                return resolve_named_reference(
                    &name,
                    import.type_arguments.as_deref(),
                    import.span,
                    namespace,
                    arena,
                );
            }
            match namespace.resolve(&name, arena) {
                Resolution::Resolved(type_id) => Some(type_id),
                Resolution::Circular | Resolution::NotFound => None,
            }
        }
        TSType::TSTypeQuery(query) => resolve_query_arm(query, namespace, arena),
        TSType::TSTypeReference(reference) => {
            // `N.I` is looked up under its dotted name, which is how a declaration inside
            // `namespace N` is registered. Anything deeper than a plain dotted path of
            // identifiers (`this.x`) is not a type name this resolves.
            let dotted = dotted_type_name(&reference.type_name)?;
            let id = DottedName {
                name: dotted.as_str(),
            };

            // A handful of TypeScript's own built-in generics aren't declared
            // anywhere in user source, so the namespace would never find them.
            // Only consulted when the namespace doesn't already claim the name,
            // so an unusual user-defined `interface Array { ... }` is never
            // shadowed by this.
            let intrinsic = match id.name {
                "Uppercase" => Some(crate::types::StringCase::Upper),
                "Lowercase" => Some(crate::types::StringCase::Lower),
                "Capitalize" => Some(crate::types::StringCase::Capitalize),
                "Uncapitalize" => Some(crate::types::StringCase::Uncapitalize),
                _ => None,
            };
            if let Some(case) = intrinsic
                && !namespace.contains(id.name)
                && let Some(arguments) = reference.type_arguments.as_deref()
                && arguments.params.len() == 1
            {
                let operand = resolve_ts_type(&arguments.params[0], namespace, arena)?;
                return Some(crate::semantic::generics::reduce_string_mapping(
                    arena, case, operand,
                ));
            }
            // `ReadonlyArray<T>` is the same array type as `readonly T[]`; the library's
            // interface of that name would otherwise make it an unrelated object.
            if id.name == "ReadonlyArray"
                && let Some(arguments) = reference.type_arguments.as_deref()
                && arguments.params.len() == 1
            {
                let element = resolve_ts_type(&arguments.params[0], namespace, arena)?;
                return Some(arena.alloc_readonly_array(element));
            }
            // `Array<T>` is `T[]`. Left to the library's interface it was an application
            // whose members the member lookup did not find (`xs.forEach` was TS2339).
            if id.name == "Array"
                && let Some(arguments) = reference.type_arguments.as_deref()
                && arguments.params.len() == 1
            {
                let element = resolve_ts_type(&arguments.params[0], namespace, arena)?;
                return Some(arena.alloc(Type::Array(element)));
            }
            if id.name == "Awaited"
                && let Some(alias) = crate::prelude::alias(id.name)
            {
                namespace.override_with_prelude_alias(id.name, alias.body, alias.type_parameters);
            }
            if !namespace.contains(id.name)
                && let Some(alias) = crate::prelude::alias(id.name)
            {
                namespace.insert_type_alias(id.name, alias.body, alias.type_parameters, alias.span);
            }
            if !namespace.contains(id.name) {
                // A standard-library generic whose body could not be carried over has no
                // type to read, but its parameter list is known: `Array` or `Map<string>`
                // is still the wrong number of type arguments.
                if let Some((required, total)) = namespace.unmodelled_generic_arity(id.name) {
                    let given = reference
                        .type_arguments
                        .as_deref()
                        .map_or(0, |arguments| arguments.params.len());
                    if given < required || given > total {
                        namespace.note_type_argument_issue(
                            id.name,
                            required,
                            total,
                            given,
                            reference.span,
                        );
                    }
                }
                if let Some(builtin) = resolve_builtin_generic(id.name, reference, namespace, arena)
                {
                    return Some(builtin);
                }
            }

            // `TypeScript.NodeType` where `namespace TypeScript` is written here but has no
            // such member: the name is wrong, which tsc reports and then reads as an error
            // type. Left unresolved, the one annotation made the whole class or function
            // that holds it unmodelled, which hid every other error around it.
            if let Some((left, _)) = id.name.rsplit_once('.')
                && !namespace.contains(id.name)
                && namespace.declares_members_under(left)
            {
                return Some(arena.error());
            }

            resolve_named_reference(
                id.name,
                reference.type_arguments.as_deref(),
                reference.span,
                namespace,
                arena,
            )
        }
        TSType::TSInferType(infer) => {
            match namespace.resolve(&infer.type_parameter.name.name, arena) {
                Resolution::Resolved(type_id) => Some(type_id),
                Resolution::Circular | Resolution::NotFound => None,
            }
        }

        // `` `on${K}` ``: a union of strings when every placeholder is a literal, a pattern
        // otherwise.
        TSType::TSTemplateLiteralType(template) => resolve_template_arm(template, namespace, arena),

        // `T[K]` when both sides are concrete: a property name, a union of names,
        // `keyof T`, a number index into an array, or a position in a tuple. Anything
        // still generic, or a key the object does not have, stays unresolved as before.
        TSType::TSIndexedAccessType(access) => {
            let object = resolve_ts_type(&access.object_type, namespace, arena)?;
            let index = resolve_ts_type(&access.index_type, namespace, arena)?;
            if matches!(arena.get(index), Type::Never) {
                return Some(arena.never());
            }
            // A generic Record retains enough information to reduce its own key
            // projection before either argument becomes concrete: `Record<K, V>[K]`
            // is V, while a wider key such as `string` must remain unresolved.
            if let (Some(key_domain), Some(value_type)) = (
                arena.record_key_type(object),
                arena.record_value_type(object),
            ) && crate::subtyping::is_subtype(arena, index, key_domain)
            {
                return Some(value_type);
            }
            // `T[K]` with a parameter on either side stays a symbolic node until
            // substitution makes both concrete.
            if crate::semantic::generics::contains_type_param(arena, object)
                || crate::semantic::generics::contains_type_param(arena, index)
            {
                return Some(arena.alloc(Type::IndexedAccess(object, index)));
            }
            if let Type::Tuple(elements) = arena.get(object).clone()
                && let Type::NumberLiteral(position) = arena.get(index).clone()
                && position >= 0.0
                && position.fract() == 0.0
                && !elements.iter().any(|element| element.rest)
                && position as usize >= elements.len()
            {
                let message = format!(
                    "Tuple type '{}' of length '{}' has no element at index '{}'.",
                    crate::type_display::display_type(arena, object),
                    elements.len(),
                    position as usize
                );
                namespace.note_tuple_index_issue(access.span, message);
                return Some(arena.error());
            }
            indexed_access(arena, object, index)
        }

        // `keyof T` for a type whose property names are all known. A type that is
        // still generic (`keyof T` with T a parameter), or has index signatures,
        // is not reduced here and stays unresolved as before.
        // `readonly T[]` and `readonly [A, B]` are the array or tuple itself: this checker
        // has no readonly arrays, only the same shape.
        TSType::TSTypeOperatorType(operator)
            if operator.operator == TSTypeOperatorOperator::Readonly
                && matches!(operator.type_annotation, TSType::TSArrayType(_)) =>
        {
            // A readonly tuple is left unresolved: reading one as a plain tuple would
            // check `const` type parameters (`lit<const T>(...)`), which are not modelled.
            let plain = resolve_ts_type(&operator.type_annotation, namespace, arena)?;
            match arena.get(plain).clone() {
                Type::Array(element) => Some(arena.alloc_readonly_array(element)),
                _ => Some(plain),
            }
        }
        TSType::TSTypeOperatorType(operator)
            if operator.operator == TSTypeOperatorOperator::Keyof =>
        {
            let operand = resolve_ts_type(&operator.type_annotation, namespace, arena)?;
            // The keys of Record<K, V> are exactly K, even when K is still generic.
            // Its structural body is intentionally opaque and appears empty through get().
            if let Some(keys) = arena.record_key_type(operand) {
                return Some(keys);
            }
            // `{ [P in C]: V }` without an `as` clause has exactly the keys C, whether or not
            // C is generic: the library's Record<K, V> is this shape, so keyof it is K.
            if let Type::Mapped(mapped) = arena.get(operand).clone()
                && mapped.name_type.is_none()
            {
                return Some(mapped.constraint);
            }
            if crate::semantic::generics::contains_type_param(arena, operand) {
                return Some(arena.alloc(Type::Keyof(operand)));
            }
            // An index signature makes the key set open (`string | number`), which
            // reduce_keyof builds; a plain object has a fixed list of names.
            if matches!(arena.get(operand), Type::Object(o) if o.string_index.is_some() || o.number_index.is_some())
            {
                return Some(crate::semantic::generics::reduce_keyof(arena, operand));
            }
            // Every key a value can have; there is no symbol type to include.
            if matches!(arena.get(operand), Type::Any) {
                let (string, number) = (arena.alloc(Type::String), arena.alloc(Type::Number));
                return Some(arena.alloc_union(vec![string, number]));
            }
            let keys = concrete_keys(arena, operand)?;
            let members: Vec<TypeId> = keys
                .iter()
                .map(|key| arena.alloc(Type::StringLiteral(key.to_string())))
                .collect();
            Some(match members.len() {
                0 => arena.never(),
                1 => members[0],
                _ => arena.alloc_union(members),
            })
        }

        // A polymorphic `this` (`Map.set(...): this`, `Array.fill(...): this`, a typed array's
        // `array: this`) reads as `any` inside a standard-library interface, so that interface
        // stays representable and keeps its other members; left unresolved, the whole part was
        // dropped and every member of it read as missing. An error is lost, none invented. A
        // program's own interface is left alone: modelling its `this` makes a recursive
        // collection like `complexRecursiveCollections` exponential.
        // It is kept as a parameter of its own, which the member lookup binds to the receiver
        // (`xs.sort()` is the array it sorted); a path that does not bind it reads it as `any`.
        TSType::TSThisType(_) if namespace.this_reads_as_any() => Some(arena.alloc(
            Type::GenericParameter(crate::types::polymorphic_this_id(), "this".into(), None),
        )),

        _ => None,
    }
}

fn is_naked_conditional_parameter(ty: &TSType) -> bool {
    match ty {
        // Parentheses do not change the identity of a naked checked parameter.
        TSType::TSParenthesizedType(parenthesized) => {
            is_naked_conditional_parameter(&parenthesized.type_annotation)
        }
        TSType::TSTypeReference(reference) => {
            reference.type_arguments.is_none()
                && matches!(&reference.type_name, TSTypeName::IdentifierReference(_))
        }
        _ => false,
    }
}

// The `infer` names of one extends pattern as `(name, span start)`, owned: the visitor gets
// each node only for the length of its call, so it cannot hand the node back.
struct InferTypeCollector {
    params: Vec<(String, u32)>,
}

impl<'ast> Visit<'ast> for InferTypeCollector {
    fn visit_ts_infer_type(&mut self, infer: &TSInferType<'ast>) {
        // Repeated `infer U` names in one pattern refer to the same binding.
        // Keep its first declaration so the namespace doesn't shadow itself.
        let name = infer.type_parameter.name.name.as_str();
        if !self.params.iter().any(|(existing, _)| existing == name) {
            self.params
                .push((name.to_string(), infer.type_parameter.span().start));
        }
        walk::walk_ts_infer_type(self, infer);
    }

    fn visit_ts_conditional_type(&mut self, _conditional: &TSConditionalType<'ast>) {
        // A nested conditional type owns its own infer variables. They must not
        // become binders of the surrounding conditional's extends pattern.
    }
}

// Second pass over the same pattern: resolve the constraint of each first-declared `infer`
// name now that all of them are in scope.
struct InferConstraintResolver<'n, 'a> {
    namespace: &'n mut TypeNamespace<'a>,
    arena: &'n mut TypeArena,
    declared: &'n [(String, u32)],
    done: Vec<u32>,
    // Inside the placeholders of a template literal, where an `infer` is a string.
    in_template: bool,
}

impl<'ast> Visit<'ast> for InferConstraintResolver<'_, '_> {
    fn visit_ts_infer_type(&mut self, infer: &TSInferType<'ast>) {
        let start = infer.type_parameter.span().start;
        if let Some(index) = self.declared.iter().position(|(_, s)| *s == start)
            && !self.done.contains(&start)
        {
            self.done.push(start);
            let constraint = match infer.type_parameter.constraint.as_ref() {
                Some(ty) => resolve_ts_type(ty, self.namespace, self.arena),
                None if self.in_template => Some(self.arena.string()),
                None => None,
            };
            if let Some(constraint) = constraint {
                let id = TypeParameterId::with_file(self.namespace.file_id(), start, index as u32);
                let name = self.declared[index].0.clone();
                self.namespace
                    .constrain_infer_type_param(self.arena, id, &name, constraint);
            }
        }
        walk::walk_ts_infer_type(self, infer);
    }

    fn visit_ts_conditional_type(&mut self, _conditional: &TSConditionalType<'ast>) {
        // A nested conditional type owns its own infer variables.
    }

    fn visit_ts_template_literal_type(
        &mut self,
        template: &oxc_ast::ast::TSTemplateLiteralType<'ast>,
    ) {
        let before = std::mem::replace(&mut self.in_template, true);
        walk::walk_ts_template_literal_type(self, template);
        self.in_template = before;
    }
}

// The type an interface extends: `extends Base`, `extends Base<T>`, `extends ns.Base`. The
// base is read like a type reference to its (dotted) name. None when the expression is not a plain
// name, or when nothing declared answers to it.
pub fn resolve_interface_base(
    heritage: &oxc_ast::ast::TSInterfaceHeritage<'_>,
    namespace: &mut TypeNamespace,
    arena: &mut TypeArena,
) -> Option<TypeId> {
    let name = dotted_type_name(&heritage.type_name)?;
    // `interface M extends Array<string>`: arrays are not declared types in the namespace.
    if name == "Array" || name == "ReadonlyArray" {
        let argument = heritage.type_arguments.as_ref()?.params.first()?;
        let element = resolve_ts_type(argument, namespace, arena)?;
        return Some(arena.alloc(Type::Array(element)));
    }
    resolve_named_reference(
        &name,
        heritage.type_arguments.as_deref(),
        heritage.span,
        namespace,
        arena,
    )
}

// A reference to a declared type by `name`, with the type arguments the source gave it:
// shared by `Box<T>` and `import("x").Box<T>`, which differ only in how the name is found.
pub fn resolve_named_reference(
    name: &str,
    type_arguments: Option<&oxc_ast::ast::TSTypeParameterInstantiation<'_>>,
    span: oxc_span::Span,
    namespace: &mut TypeNamespace,
    arena: &mut TypeArena,
) -> Option<TypeId> {
    let base = match namespace.resolve(name, arena) {
        Resolution::Resolved(type_id) => type_id,
        Resolution::Circular => {
            tracing::debug!(target: "tsox::members", %name, "type name is being resolved already (a cycle)");
            return None;
        }
        Resolution::NotFound => {
            tracing::debug!(target: "tsox::members", %name, "type name is not bound or its declaration was unreadable");
            return None;
        }
    };

    // A reference whose type argument count disagrees with its
    // declaration is recorded, not rejected here: resolution carries on
    // leniently below, and the mismatch is reported afterward (see
    // bridge::check_program). Parameters with a default may be omitted,
    // so the valid range is required..=total, as in tsc.
    let given = type_arguments.map_or(0, |arguments| arguments.params.len());
    let arity = namespace.declared_type_param_arity(name);
    if let Some((required, total)) = arity {
        if given < required || given > total {
            namespace.note_type_argument_issue(name, required, total, given, span);
        }
    }

    // Not generic, or a declaration this checker does not model (a
    // class): nothing to substitute.
    // A generic imported from another file has no AST: its parameters come
    // from the import record instead (see TypeNamespace::insert_imported), and
    // everything after the bindings is shared with a local declaration.
    let imported = namespace.imported_generic(name);
    let decl = namespace.declared_type_param_decl(name);
    if imported.is_none() && decl.is_none() {
        return Some(base);
    }

    // A bare `Box` for `interface Box<T>` was reported above. As in tsc
    // the reference is then the error type, which is compatible with
    // everything, so the missing arguments cannot cascade into a second,
    // unrelated diagnostic and no bare placeholder leaks out.
    if given == 0 && arity.is_some_and(|(required, _)| required > 0) {
        return Some(arena.error());
    }

    // base is the declaration's own cached generic shape, still holding
    // bare GenericParameter placeholders. One binding per *declared*
    // parameter, in declaration order, keyed by the same TypeParameterId
    // push_decl_type_params uses, so positions cannot drift: a parameter
    // the body never mentions still owns its slot, and an argument that
    // cannot be resolved becomes the error type in place instead of
    // being dropped and shifting every later argument left. Each
    // explicit argument is resolved in the *caller's* namespace, exactly
    // like a generic call's explicit type arguments in expressions/calls/.
    // Arguments beyond the declared count are ignored; an omitted one
    // takes its declared default, or the error type if it has none.
    let mut bindings: Vec<(TypeParameterId, TypeId)> = Vec::new();
    if let Some(imported) = &imported {
        for (index, param) in imported.params.iter().enumerate() {
            let bound = match type_arguments.and_then(|arguments| arguments.params.get(index)) {
                Some(argument) => {
                    let resolved = resolve_ts_type(argument, namespace, arena)
                        .unwrap_or_else(|| arena.error());
                    check_type_argument_constraint(
                        namespace,
                        arena,
                        (param.id, param.name.as_str()),
                        resolved,
                        &bindings,
                        argument.span(),
                    );
                    resolved
                }
                // The default was resolved in the declaring file; it may name
                // an earlier parameter, which the arguments bound so far fill.
                None => param
                    .default
                    .map(|default| {
                        crate::semantic::substitute_type_params(arena, default, &bindings)
                    })
                    .unwrap_or_else(|| arena.error()),
            };
            bindings.push((param.id, bound));
        }
    }
    if let Some(decl) = decl {
        for (index, param) in decl.params.iter().enumerate() {
            let parameter_id =
                TypeParameterId::with_file(namespace.file_id(), param.span().start, index as u32);
            let bound = match type_arguments.and_then(|arguments| arguments.params.get(index)) {
                Some(argument) => {
                    let resolved = resolve_ts_type(argument, namespace, arena)
                        .unwrap_or_else(|| arena.error());
                    check_type_argument_constraint(
                        namespace,
                        arena,
                        (parameter_id, param.name.name.as_str()),
                        resolved,
                        &bindings,
                        argument.span(),
                    );
                    resolved
                }
                None => namespace
                    .resolve_type_param_default(arena, decl, index)
                    .map(|default| {
                        crate::semantic::substitute_type_params(arena, default, &bindings)
                    })
                    .unwrap_or_else(|| arena.error()),
            };
            bindings.push((parameter_id, bound));
        }
    }

    // A same-parameter recursive reference (`Node<T>` inside `Node<T>`) can
    // keep pointing at the declaration placeholder and will be specialized when
    // its outer reference is substituted. A changed-argument reference cannot:
    // while the declaration is still resolving, substituting its placeholder sees
    // only an empty object and loses the arguments. Allocate a distinct pending
    // App/Ref pair and finish it when the generic declaration's body is available.
    // The library's `Promise<T>` reads as the built-in Promise: the library body carries over
    // only `finally`, so it would make every `Promise<X>` one type, and `await`, `Awaited` and
    // inference find a promise by the built-in node.
    if name == "Promise"
        && let [(_, argument)] = bindings.as_slice()
    {
        return Some(arena.alloc_promise(*argument));
    }

    arena.set_decl_params(
        base,
        bindings.iter().map(|(parameter, _)| *parameter).collect(),
    );
    arena.set_decl_name(base, name);
    let changes_parameters = bindings.iter().any(|(parameter, argument)| {
        !matches!(arena.get(*argument), Type::GenericParameter(argument_id, _, _) if argument_id == parameter)
    });
    if changes_parameters && arena.is_resolving_ref(base) {
        return Some(namespace.defer_recursive_instantiation(arena, name, base, bindings));
    }

    // Everything above is per reference and stays per reference: the arity
    // and constraint checks report at this site's own span. Only the work
    // below, which depends on nothing but the declaration and its resolved
    // arguments, is reused.
    //
    // A hit is the stored application itself. It carries no name that a caller
    // could change (`type Alias = Box<number>` wraps it, it does not rename it),
    // and it prints from its arguments when it is displayed, so there is
    // nothing a later reference could find out of date.
    if let Some(application) = namespace.cached_instantiation(base, &bindings) {
        return Some(application);
    }

    // Only the declaration's own parameters are bound here, so a parameter
    // a member declares for itself (`map<U>(...)`) is kept for inference
    // at the call site instead of becoming unknown.
    let result = crate::semantic::substitute_bound_type_params(arena, base, &bindings);

    // Prints as `Box<number>`, not Box's full member list, in a message.
    // Skipped when substitution left `result` identical to `base`: that
    // happens when none of Box's declared parameters actually appear in
    // its body, in which case every instantiation of Box shares this one
    // TypeId, and there is no application of it worth telling apart.
    // A declaration with no members leaves nothing to substitute and still prints with its
    // arguments (`A<number>`). It is not cached: an unfinished one reads the same way.
    // An alias of `Promise<X>` is the promise itself. `await` reads through it, and
    // messages name `Promise` rather than the alias.
    if let Some(("Promise", [value])) = arena.app_parts(base) {
        let value = *value;
        let value = crate::semantic::substitute_bound_type_params(arena, value, &bindings);
        let slot = arena.builtin_slot("Promise");
        return Some(arena.alloc_app(slot, vec![value], result));
    }
    let memberless = result == base
        && changes_parameters
        && !arena.is_resolving_ref(base)
        && matches!(arena.get(base), Type::Object(object) if object.properties.is_empty());
    if result != base || memberless {
        // The application is its own node: the declaration's name, the
        // arguments, and `result` as what it is. Substitution allocates through
        // alloc(), so `result` may be the id every identical anonymous shape
        // shares (a Box<number> and a Pair<number> with the same members, or a
        // plain `{ value: number }`); that id is not renamed, it is wrapped.
        // Each argument prints in its own current spelling when the
        // application is displayed, so `Box<Dog>` says `Box<Dog>` whether Dog
        // had its name yet when this was built or not.
        let slot = arena.alloc_name(name);
        arena.set_app_base(slot, base);
        if let Type::Conditional(conditional) = arena.get(base) {
            let distributive = conditional.distributive_param.is_some();
            arena.set_app_conditional(slot, distributive);
        }
        let arguments = bindings.iter().map(|&(_, bound)| bound).collect();
        let application = arena.alloc_app(slot, arguments, result);
        // Stored only here, inside `result != base`: an unchanged result
        // means `base` was still an unresolved Ref (a reference from inside
        // its own declaration), and remembering that would return the empty
        // shape for every later reference, after it is resolved.
        if !memberless {
            namespace.cache_instantiation(base, bindings, application);
        }
        return Some(application);
    }

    Some(result)
}

// Checks one explicit type argument against the `extends` bound of the parameter
// it was given to, the way tsc does (TS2344), and records a violation for
// bridge::check_program to report. The bound may mention earlier parameters
// (`<T, U extends T>`), so it is substituted with the arguments bound so far.
//
// Skipped when the bound itself still mentions a type parameter that has no
// binding yet (a bound written in terms of a parameter that was not supplied):
// there is nothing concrete to compare against. An argument that is a type
// parameter of the enclosing declaration is compared normally, through its own
// bound (see the GenericParameter arm in subtyping.rs), so
// `function f<T extends string>(b: Box<T>)` passes for `Box<U extends string>`
// while an unconstrained T does not, as in tsc. An argument that failed to
// resolve is the error type, which is compatible with everything.
// Whether `argument` is (an array of) a type parameter that has a bound. Only an unconstrained
// parameter is judged: it stands for any type, so it satisfies nothing. A bounded one would be
// compared through a bound this checker may have read short (`PropertyKey` without `symbol`,
// `keyof` of a type it models partly), which invents errors, so it is left unjudged.
fn parameter_bound_is_opaque(
    namespace: &TypeNamespace,
    arena: &TypeArena,
    argument: TypeId,
) -> bool {
    // An alias that names itself through arrays (`type T<X> = T<X>[]`) makes a cycle with no
    // parameter at its end. Each step is followed once; a repeat ends the walk as not opaque.
    let mut visited: Vec<TypeId> = Vec::new();
    let mut current = argument;
    loop {
        if visited.contains(&current) {
            return false;
        }
        visited.push(current);
        match arena.get(current) {
            Type::Array(element) => current = *element,
            Type::GenericParameter(id, _, _) => {
                return namespace.has_declared_bound(*id)
                    || namespace.type_param_constraint(arena, *id).is_some();
            }
            _ => return false,
        }
    }
}

fn check_type_argument_constraint(
    namespace: &mut TypeNamespace,
    arena: &mut TypeArena,
    parameter: (TypeParameterId, &str),
    argument: TypeId,
    bindings: &[(TypeParameterId, TypeId)],
    span: oxc_span::Span,
) {
    // Problem: this substitutes into the bound for every reference, and over the DOM library's
    // one large cyclic graph that is most of the time the unit takes (it did not finish).
    // Picked: a library unit does not check its own references; nobody reads its diagnostics.
    if !namespace.signatures_enabled {
        return;
    }
    let (parameter_id, parameter_name) = parameter;
    let Some(constraint) = namespace.type_param_constraint(arena, parameter_id) else {
        return;
    };
    // The bound may name the parameter itself (`T extends Cmp<T>`), which stands for the argument.
    let mut with_own: Vec<(TypeParameterId, TypeId)> = bindings.to_vec();
    with_own.push((parameter_id, argument));
    let constraint = crate::semantic::substitute_type_params(arena, constraint, &with_own);
    // `keyof typeof Class`: a class's static side carries no static index signature here, so
    // its keys are a subset of what tsc computes. Unchecked rather than invented.
    if let Type::Keyof(source) = arena.get(constraint) {
        if matches!(arena.get(*source), Type::Function(_)) {
            return;
        }
    }
    if crate::semantic::contains_type_param(arena, constraint) {
        return;
    }
    // A type parameter with a bound of its own is not judged (see the function above).
    if parameter_bound_is_opaque(namespace, arena, argument) {
        return;
    }
    // In the true branch of `argument extends X ? ...`, the argument is also an X. Under several
    // enclosing conditionals it is all of their X at once, and a check written on a wrapper
    // (`[T] extends [X]`) narrows `T` too; neither is combined here, so such an argument is
    // taken as satisfied.
    let narrowed = namespace.narrowed_loosely(arena, argument)
        || namespace
            .narrowed_to(arena, argument)
            .into_iter()
            .any(|extends| crate::subtyping::is_subtype(arena, extends, constraint));
    if narrowed {
        // The same type reference may be resolved again outside the conditional; that pass
        // must not report what this one found satisfied.
        namespace.note_satisfied_by_conditional(span);
    }
    if !narrowed && !crate::subtyping::is_subtype(arena, argument, constraint) {
        namespace.note_constraint_violation(parameter_name, argument, constraint, span);
    }
}

// TypeScript's own built-in generics that this checker gives at least a
// partial, honest representation rather than leaving totally unresolvable --
// which, before Void got the same treatment, could take an entire enclosing
// interface or function down with it through a single `?`.
//
// `Array<T>`/`ReadonlyArray<T>` map onto this checker's existing array type
// directly, the same as `T[]`, including propagating a failure to resolve
// their own argument the same way `T[]` does. tsc actually requires the
// argument here (TS2314) rather than defaulting a bare `Array` to
// `Array<any>`, so a missing argument is treated the same as an unresolvable
// one -- this checker doesn't raise its own arity diagnostic for a built-in
// (only for a user's own generic), but it won't silently invent `any` either.
//
// `Promise<T>` has no await/`.then()` modeling at all yet, so it resolves to
// an opaque, empty, named object: honest about what isn't checked (member
// access on it correctly reports "does not exist") without blocking
// everything around it. Unlike Array, a bad argument doesn't fail the whole
// type here -- nothing structurally depends on it being right, since nothing
// looks inside a Promise anyway, so it's treated the same lenient way an
// unresolvable explicit argument is treated for a user-defined generic
// elsewhere in this file.
//
// `Record<K, V>` gets the same opaque-object treatment as Promise, while retaining
// both arguments on its application. `record_key_type` and `record_value_type` expose
// the mapped key domain and value type to indexed access, `keyof`, and object-literal
// checking without pretending the key domain is an unrestricted index signature.
// `Partial` and other mapped types need broader mapped-type support and are deliberately
// left alone; a plain `Partial<T>` still resolves to nothing.
fn resolve_builtin_generic(
    name: &str,
    reference: &oxc_ast::ast::TSTypeReference,
    namespace: &mut TypeNamespace,
    arena: &mut TypeArena,
) -> Option<TypeId> {
    let first_type_argument = |namespace: &mut TypeNamespace, arena: &mut TypeArena| {
        reference
            .type_arguments
            .as_ref()
            .and_then(|arguments| arguments.params.first())
            .map(|argument| resolve_ts_type(argument, namespace, arena))
    };

    match name {
        "Array" | "ReadonlyArray" => {
            let element = first_type_argument(namespace, arena)??;
            Some(arena.alloc(Type::Array(element)))
        }
        "Promise" => {
            let argument = match first_type_argument(namespace, arena) {
                Some(resolved) => resolved.unwrap_or_else(|| arena.error()),
                None => arena.void(),
            };
            // Every Promise<T> has the same empty body and is told apart by its argument,
            // which the application keeps: Promise<number> and Promise<string> are two
            // ids, and two mentions of Promise<number> are one.
            let body = arena.alloc(Type::Object(ObjectType::new(Vec::new())));
            let slot = arena.builtin_slot("Promise");
            Some(arena.alloc_app(slot, vec![argument], body))
        }
        "Record" => {
            let key_argument = first_type_argument(namespace, arena)
                .map(|resolved| resolved.unwrap_or_else(|| arena.error()));
            let value_argument = reference
                .type_arguments
                .as_ref()
                .and_then(|arguments| arguments.params.get(1))
                .map(|argument| {
                    resolve_ts_type(argument, namespace, arena).unwrap_or_else(|| arena.error())
                });
            let (Some(key), Some(value)) = (key_argument, value_argument) else {
                // Fewer than two arguments: not a well-formed Record. Left
                // unresolvable rather than guessing at a key or value type
                // that was never given.
                return None;
            };
            // Same shape as Promise above. The value type is not stored anywhere else:
            // TypeArena::record_value_type reads it back from the application's second
            // argument, so Record<string, number> and Record<string, string> each
            // carry their own.
            if !crate::semantic::generics::contains_type_param(arena, key)
                && let Some(record) = crate::semantic::generics::reduce_record(arena, key, value)
            {
                return Some(record);
            }
            let body = arena.alloc(Type::Object(ObjectType::new(Vec::new())));
            let slot = arena.builtin_slot("Record");
            Some(arena.alloc_app(slot, vec![key, value], body))
        }
        "Partial" | "Required" | "Readonly" | "Pick" | "Omit" => {
            let target = first_type_argument(namespace, arena)??;
            let selected = if matches!(name, "Pick" | "Omit") {
                let argument = reference.type_arguments.as_ref()?.params.get(1)?;
                let keys_type = resolve_ts_type(argument, namespace, arena)?;
                Some(string_literal_keys(arena, keys_type)?)
            } else {
                None
            };
            // A homomorphic mapped type over a primitive is that primitive: `Partial<bigint>` is
            // `bigint`, as in tsc.
            if matches!(name, "Partial" | "Required" | "Readonly")
                && matches!(
                    arena.get(target),
                    Type::Number
                        | Type::String
                        | Type::Boolean
                        | Type::BigInt
                        | Type::Null
                        | Type::Undefined
                        | Type::StringLiteral(_)
                        | Type::NumberLiteral(_)
                        | Type::BooleanLiteral(_)
                )
            {
                return Some(target);
            }
            let Type::Object(object) = arena.get(target) else {
                return None;
            };
            let properties = object
                .properties
                .iter()
                .filter_map(|entry| {
                    let keep = match (&selected, name) {
                        (Some(keys), "Pick") => keys.iter().any(|key| key == entry.name.as_ref()),
                        (Some(keys), "Omit") => !keys.iter().any(|key| key == entry.name.as_ref()),
                        _ => true,
                    };
                    if !keep {
                        return None;
                    }
                    let mut property = entry.clone();
                    if name == "Partial" {
                        property.optional = true;
                    }
                    if name == "Readonly" {
                        property.modifiers.readonly = true;
                    }
                    if name == "Required" {
                        property.optional = false;
                    }
                    Some(property)
                })
                .collect();
            Some(arena.alloc(Type::Object(object.with_properties(properties))))
        }
        _ => None,
    }
}

/// The property names `keyof` of this type is made of, or `None` when they cannot
/// all be named (a type parameter, an index signature, anything not an object shape).
/// `keyof (A & B)` is the keys of either side, and `keyof (A | B)` is only the keys
/// every member has.
pub(crate) fn concrete_keys(arena: &TypeArena, id: TypeId) -> Option<Vec<std::rc::Rc<str>>> {
    match arena.get(id) {
        Type::Object(object) if object.string_index.is_some() || object.number_index.is_some() => {
            None
        }
        Type::Object(object) => Some(object.properties.iter().map(|p| p.name.clone()).collect()),
        Type::Intersection(members) => {
            let mut keys: Vec<std::rc::Rc<str>> = Vec::new();
            for member in members.clone() {
                for key in concrete_keys(arena, member)? {
                    if !keys.contains(&key) {
                        keys.push(key);
                    }
                }
            }
            Some(keys)
        }
        Type::Union(members) => {
            let mut shared: Option<Vec<std::rc::Rc<str>>> = None;
            for member in members.clone() {
                let member_keys = concrete_keys(arena, member)?;
                shared = Some(match shared {
                    None => member_keys,
                    Some(mut so_far) => {
                        so_far.retain(|key| member_keys.contains(key));
                        so_far
                    }
                });
            }
            shared
        }
        _ => None,
    }
}

/// `object[index]` for concrete types, or `None` when it cannot be worked out here.
/// A union of keys, or a union as the object, gives the union of each member's result;
/// an optional property or tuple element also admits `undefined`.
pub(crate) fn indexed_access(
    arena: &mut TypeArena,
    object: TypeId,
    index: TypeId,
) -> Option<TypeId> {
    if let Type::Union(members) = arena.get(index).clone() {
        let mut parts = Vec::with_capacity(members.len());
        for member in members {
            parts.push(indexed_access(arena, object, member)?);
        }
        return Some(arena.alloc_union(parts));
    }
    if let Type::Union(members) = arena.get(object).clone() {
        let mut parts = Vec::with_capacity(members.len());
        for member in members {
            parts.push(indexed_access(arena, member, index)?);
        }
        return Some(arena.alloc_union(parts));
    }
    let with_undefined = |arena: &mut TypeArena, id: TypeId, optional: bool| {
        if optional {
            let undefined = arena.undefined();
            arena.alloc_union(vec![id, undefined])
        } else {
            id
        }
    };
    match (arena.get(object).clone(), arena.get(index).clone()) {
        (_, Type::Never) => Some(arena.never()),
        (Type::Object(object), Type::StringLiteral(name)) => {
            match object.properties.iter().find(|p| p.name.as_ref() == name) {
                Some(property) => Some(with_undefined(arena, property.type_id, property.optional)),
                None => object.string_index.as_ref().map(|i| i.value),
            }
        }
        (Type::Object(object), Type::String) => object.string_index.as_ref().map(|i| i.value),
        (Type::Object(object), Type::Number | Type::NumberLiteral(_)) => object
            .number_index
            .as_ref()
            .or(object.string_index.as_ref())
            .map(|i| i.value),
        (Type::Array(element), Type::Number | Type::NumberLiteral(_)) => Some(element),
        (Type::Tuple(elements), Type::NumberLiteral(position)) => {
            if position.fract() != 0.0 || position < 0.0 {
                return None;
            }
            let element = *elements.get(position as usize)?;
            Some(with_undefined(arena, element.type_id, element.optional))
        }
        (Type::Tuple(elements), Type::Number) => {
            let parts: Vec<TypeId> = elements
                .iter()
                .map(|element| with_undefined(arena, element.type_id, element.optional))
                .collect();
            Some(if parts.is_empty() {
                arena.never()
            } else {
                arena.alloc_union(parts)
            })
        }
        _ => None,
    }
}

fn string_literal_keys(arena: &TypeArena, id: TypeId) -> Option<Vec<String>> {
    fn collect(arena: &TypeArena, id: TypeId, keys: &mut Vec<String>) -> Option<()> {
        match arena.get(id) {
            Type::StringLiteral(value) => keys.push(value.clone()),
            Type::Union(members) => {
                for member in members {
                    collect(arena, *member, keys)?;
                }
            }
            Type::Never => {}
            _ => return None,
        }
        Some(())
    }
    let mut keys = Vec::new();
    collect(arena, id, &mut keys)?;
    Some(keys)
}

fn resolve_literal_type(
    literal: &oxc_ast::ast::TSLiteral,
    arena: &mut TypeArena,
) -> Option<TypeId> {
    use oxc_ast::ast::TSLiteral;
    match literal {
        TSLiteral::StringLiteral(s) => Some(arena.alloc(Type::StringLiteral(s.value.to_string()))),
        TSLiteral::NumericLiteral(n) => Some(arena.alloc(Type::NumberLiteral(n.value))),
        TSLiteral::BooleanLiteral(b) => Some(arena.alloc(Type::BooleanLiteral(b.value))),

        _ => None,
    }
}

pub fn resolve_function_params(
    params: &FormalParameters,
    namespace: &mut TypeNamespace,
    arena: &mut TypeArena,
) -> Option<Vec<Param>> {
    let mut resolved = Vec::with_capacity(params.items.len() + 1);
    for (param, optional) in params.items.iter().zip(optional_flags(params)) {
        let annotation = param.type_annotation.as_ref()?;
        let type_id = resolve_type_annotation(annotation, namespace, arena)?;
        resolved.push(Param {
            type_id,
            optional,
            rest: false,
            name: binding_name(&param.pattern),
        });
    }

    if let Some(rest) = &params.rest {
        let annotation = rest.type_annotation.as_ref()?;
        let type_id = resolve_type_annotation(annotation, namespace, arena)?;
        resolved.push(Param {
            type_id,
            optional: false,
            rest: true,
            name: binding_name(&rest.rest.argument),
        });
    }

    Some(resolved)
}

// Whether each parameter can be left out of a call. `x?: T` always can. A default
// value (`x: T = v`) can too, but only when no required parameter follows it: in
// `(a = 1, b: number)` a caller has to supply `a` to reach `b`, so tsc counts both
// as required. Walking from the end is what turns "a required parameter follows"
// into one running flag.
//
// A default lives in FormalParameter::initializer. oxc only wraps a pattern in
// BindingPattern::AssignmentPattern for a default nested inside a destructuring
// pattern, so looking at the pattern alone missed every ordinary default and left
// `(name: string, greeting: string = "hi")` demanding both arguments. Both forms
// are honored here.
fn optional_flags(params: &FormalParameters) -> Vec<bool> {
    let mut required_follows = false;
    let mut flags: Vec<bool> = params
        .items
        .iter()
        .rev()
        .map(|param| {
            let has_default = param.initializer.is_some()
                || matches!(param.pattern, BindingPattern::AssignmentPattern(_));
            let optional = param.optional || (has_default && !required_follows);
            if !optional {
                required_follows = true;
            }
            optional
        })
        .collect();
    flags.reverse();
    flags
}

// None for a destructured pattern, which has no single name -- treated as
// unnamed rather than guessed.
pub fn binding_name(pattern: &BindingPattern) -> Option<std::rc::Rc<str>> {
    match pattern {
        BindingPattern::BindingIdentifier(id) => Some(id.name.as_str().into()),
        BindingPattern::AssignmentPattern(assignment) => binding_name(&assignment.left),
        BindingPattern::ObjectPattern(_) | BindingPattern::ArrayPattern(_) => None,
    }
}

pub fn resolve_params_with_any_fallback(
    params: &FormalParameters,
    namespace: &mut TypeNamespace,
    arena: &mut TypeArena,
) -> Vec<Param> {
    let mut resolved: Vec<Param> = params
        .items
        .iter()
        .zip(optional_flags(params))
        .map(|(param, optional)| {
            let type_id = param
                .type_annotation
                .as_ref()
                .and_then(|annotation| resolve_type_annotation(annotation, namespace, arena))
                .unwrap_or_else(|| arena.any());
            Param {
                type_id,
                optional,
                rest: false,
                name: binding_name(&param.pattern),
            }
        })
        .collect();

    if let Some(rest) = &params.rest {
        let type_id = rest
            .type_annotation
            .as_ref()
            .and_then(|annotation| resolve_type_annotation(annotation, namespace, arena))
            .unwrap_or_else(|| {
                let any = arena.any();
                arena.alloc(Type::Array(any))
            });
        resolved.push(Param {
            type_id,
            optional: false,
            rest: true,
            name: binding_name(&rest.rest.argument),
        });
    }

    resolved
}

pub fn resolve_object_members(
    // References rather than owned signatures: interface declaration merging
    // (see merged_interface_parts in namespace.rs) needs to resolve members
    // gathered from more than one TSInterfaceDeclaration's own Vec together as
    // one shape, so this takes a caller-built slice of references rather than
    // borrowing one Vec's storage directly. TSSignature has no plain Clone
    // (only oxc's arena-allocating CloneIn), so collecting owned copies instead
    // was not an option; a plain type literal, which only ever has the one Vec,
    // pays the small cost of collecting a Vec of references to its own members
    // just to match this shared shape.
    members: &[&TSSignature],
    namespace: &mut TypeNamespace,
    arena: &mut TypeArena,
) -> Option<TypeId> {
    resolve_object_members_with(members, namespace, arena, false)
}

/// The name a member of an interface is stored under, when the checker models it.
fn signature_member_name(member: &TSSignature) -> Option<std::rc::Rc<str>> {
    let (key, computed) = match member {
        TSSignature::TSPropertySignature(property) => (&property.key, property.computed),
        TSSignature::TSMethodSignature(method) => (&method.key, method.computed),
        _ => return None,
    };
    match key {
        PropertyKey::StaticIdentifier(key) if !computed => Some(key.name.to_string().into()),
        other => well_known_symbol_key(other).map(Into::into),
    }
}

/// Resolves a library interface whose members the checker cannot all represent (`Array`'s
/// `sort(): this`, `flat` over conditional types, `[Symbol.unscopables]`) without losing the
/// rest. A member that resolves is kept as it is; one that does not is an `any` member under its
/// name, so a use of it is checked as an unknown member rather than reported as missing.
pub fn resolve_object_members_lenient(
    members: &[&TSSignature],
    namespace: &mut TypeNamespace,
    arena: &mut TypeArena,
    numeric_names: bool,
) -> Option<TypeId> {
    let mut kept: Vec<&TSSignature> = Vec::with_capacity(members.len());
    let mut kept_names: Vec<std::rc::Rc<str>> = Vec::new();
    let mut unresolved: Vec<std::rc::Rc<str>> = Vec::new();
    for member in members {
        if resolve_object_members_with(&[*member], namespace, arena, numeric_names).is_some() {
            kept.push(*member);
            kept_names.extend(signature_member_name(member));
        } else {
            unresolved.extend(signature_member_name(member));
        }
    }
    let base = resolve_object_members_with(&kept, namespace, arena, numeric_names)?;
    unresolved.retain(|name| !kept_names.contains(name));
    unresolved.sort();
    unresolved.dedup();
    if unresolved.is_empty() {
        return Some(base);
    }
    let any = arena.any();
    let Type::Object(object) = arena.get(base) else {
        return Some(base);
    };
    let mut properties: Vec<PropertyEntry> = object.properties.to_vec();
    let indexes = Box::new([object.string_index.clone(), object.number_index.clone()]);
    for name in unresolved {
        properties.push(PropertyEntry {
            order: Default::default(),
            name,
            type_id: any,
            optional: false,
            is_method: false,
            modifiers: Default::default(),
        });
    }
    Some(finish_object(arena, properties, indexes))
}

// Says, under `TSOX_LOG=tsox::members=debug`, which member leaves an interface or type literal
// unreadable and why, then returns from the function with None.
macro_rules! unread {
    ($member:expr, $why:expr) => {{
        tracing::debug!(target: "tsox::members", member = %signature_label($member), "unreadable: {}", $why);
        return None;
    }};
}

fn signature_label(member: &TSSignature) -> String {
    match member {
        TSSignature::TSPropertySignature(p) => match &p.key {
            PropertyKey::StaticIdentifier(key) => key.name.to_string(),
            _ => "[computed]".to_string(),
        },
        TSSignature::TSMethodSignature(m) => match &m.key {
            PropertyKey::StaticIdentifier(key) => format!("{}()", key.name),
            _ => "[computed]()".to_string(),
        },
        TSSignature::TSIndexSignature(_) => "[index signature]".to_string(),
        TSSignature::TSCallSignatureDeclaration(_) => "(call signature)".to_string(),
        TSSignature::TSConstructSignatureDeclaration(_) => "(construct signature)".to_string(),
    }
}

pub fn resolve_object_members_with(
    members: &[&TSSignature],
    namespace: &mut TypeNamespace,
    arena: &mut TypeArena,
    numeric_names: bool,
) -> Option<TypeId> {
    let mut properties: Vec<PropertyEntry> = Vec::with_capacity(members.len());
    let mut indexes: Box<[Option<crate::types::IndexSignature>; 2]> = Box::new([None, None]);
    // Call and construct signatures (`(x: number): string`, `new (): T`). A signature is a
    // function type, so an object that has them is that function (or the overload set, an
    // intersection of functions) together with whatever else the object lists.
    let mut signatures: Vec<TypeId> = Vec::new();

    for member in members {
        // As with class members in namespace.rs, one member this checker cannot
        // represent, such as a call signature or an index signature inside an
        // interface, makes the whole interface unresolvable rather than silently
        // dropping just that member.
        let entry = match *member {
            TSSignature::TSPropertySignature(property) => {
                let name: std::rc::Rc<str> = match &property.key {
                    PropertyKey::StaticIdentifier(key) => key.name.to_string().into(),
                    // `0: string` in an interface that extends an array: kept under its decimal
                    // name for the caller, which drops it when it only repeats the array's
                    // element type and leaves the interface unresolved when it says more.
                    // Any integer key (`1: Z`) is a member under its decimal name, as tsc reads it.
                    // Other numeric keys are not modelled and leave the type unresolvable.
                    PropertyKey::NumericLiteral(key)
                        if numeric_names
                            && key.value >= 0.0
                            && key.value.fract() == 0.0
                            && key.value < 1e15 =>
                    {
                        format!("{}", key.value as u64).into()
                    }
                    other => match well_known_symbol_key(other) {
                        Some(name) => name.into(),
                        None if !namespace.signatures_enabled => {
                            // No property name reaches it, so leaving it out can only hide a
                            // member nobody can read by name.
                            tracing::debug!(target: "tsox::members", member = %signature_label(member), "skipped: a key that is not a name or a well-known symbol");
                            continue;
                        }
                        None => unread!(member, "a key that is not a name or a well-known symbol"),
                    },
                };
                // The library's plain `readonly [Symbol.toStringTag]: string` (on `Set`, `Map`,
                // `Promise`, ...) is on the part of an interface whose other parts hold the real
                // members. Read alone it would bind a toStringTag-only shape and every member of
                // the other parts would be reported missing, so such a part stays unrepresentable
                // as before. A literal tag (the typed arrays') distinguishes types and is kept.
                if &*name == "@@toStringTag"
                    && members.len() == 1
                    && property.type_annotation.as_ref().is_some_and(|annotation| {
                        matches!(annotation.type_annotation, TSType::TSStringKeyword(_))
                    })
                {
                    unread!(
                        member,
                        "a part that only holds [Symbol.toStringTag]: string"
                    );
                }
                // A member written without a type (`x;`) is `any`, as in tsc, which reports the
                // implicit any (TS7008) at the member and goes on with the rest of the type.
                let type_id = match property.type_annotation.as_ref() {
                    Some(annotation) => {
                        match resolve_type_annotation(annotation, namespace, arena) {
                            Some(type_id) => type_id,
                            // Problem: one member that names a type nobody could read made the whole
                            // interface unreadable, and in the DOM library that spread from
                            // `CSSNumberish` to `Document` and took `document` with it.
                            // Picked: in a library unit such a member reads as `any`: present
                            // under its name, so nothing reports it missing, and no type to
                            // report against.
                            None if !namespace.signatures_enabled => {
                                tracing::debug!(target: "tsox::members", member = %signature_label(member), "reads as any: its type names something unresolvable");
                                arena.any()
                            }
                            None => unread!(member, "its type names something unresolvable"),
                        }
                    }
                    None => arena.any(),
                };
                PropertyEntry {
                    order: Default::default(),
                    name,
                    type_id,
                    optional: property.optional,
                    is_method: false,
                    modifiers: crate::types::PropModifiers {
                        readonly: property.readonly,
                        ..Default::default()
                    },
                }
            }
            TSSignature::TSMethodSignature(method) => {
                match resolve_method_signature(method, namespace, arena) {
                    Some(entry) => entry,
                    None if !namespace.signatures_enabled => {
                        let name: Option<std::rc::Rc<str>> = match &method.key {
                            PropertyKey::StaticIdentifier(key) => Some(key.name.to_string().into()),
                            other => well_known_symbol_key(other).map(Into::into),
                        };
                        match name {
                            Some(name) => {
                                tracing::debug!(target: "tsox::members", member = %signature_label(member), "reads as any: its signature is generic or names something unresolvable");
                                PropertyEntry {
                                    order: Default::default(),
                                    name,
                                    type_id: arena.any(),
                                    optional: method.optional,
                                    is_method: true,
                                    modifiers: Default::default(),
                                }
                            }
                            None => {
                                tracing::debug!(target: "tsox::members", member = %signature_label(member), "skipped: a method under a key that is not a name or a well-known symbol");
                                continue;
                            }
                        }
                    }
                    None => unread!(
                        member,
                        "its signature is generic or names something unresolvable"
                    ),
                }
            }
            // `[key: string]: V` or `[key: number]: V`. Another key type (a symbol, a
            // template literal) is not modelled, and a second signature of one kind
            // is an error tsc reports, so those leave the type unresolvable.
            TSSignature::TSIndexSignature(signature) => {
                if !read_index_signature(signature, namespace, arena, &mut indexes) {
                    unread!(
                        member,
                        "its key type is not string or number, or it repeats"
                    );
                }
                continue;
            }
            TSSignature::TSCallSignatureDeclaration(call) => {
                // A library unit reads the signatures that have no type parameters: they are
                // plain function types. Inferring a type argument through a library signature
                // is not modelled, so a generic one leaves the type unresolvable there.
                let scope = namespace.push_decl_type_params(arena, call.type_parameters.as_deref());
                namespace.note_implicit_any_params(&call.params);
                let params = resolve_params_with_any_fallback(&call.params, namespace, arena);
                let return_type = match call.return_type.as_ref() {
                    Some(annotation) => signature_return(annotation, namespace, arena),
                    None => Some(arena.any()),
                };
                let type_params =
                    resolve_function_type_params(call.type_parameters.as_deref(), namespace, arena);
                namespace.pop_type_params(scope);
                let Some(return_type) = return_type else {
                    unread!(member, "its return type names something unresolvable");
                };
                signatures.push(arena.alloc(Type::Function(crate::types::FunctionType {
                    params,
                    return_type,
                    type_params,
                    is_untyped: false,
                    construct: false,
                })));
                continue;
            }
            TSSignature::TSConstructSignatureDeclaration(construct) => {
                let scope =
                    namespace.push_decl_type_params(arena, construct.type_parameters.as_deref());
                namespace.note_implicit_any_params(&construct.params);
                let params = resolve_params_with_any_fallback(&construct.params, namespace, arena);
                let return_type = match construct.return_type.as_ref() {
                    Some(annotation) => signature_return(annotation, namespace, arena),
                    None => Some(arena.any()),
                };
                let type_params = resolve_function_type_params(
                    construct.type_parameters.as_deref(),
                    namespace,
                    arena,
                );
                namespace.pop_type_params(scope);
                let Some(return_type) = return_type else {
                    unread!(member, "its return type names something unresolvable");
                };
                signatures.push(arena.alloc(Type::Function(crate::types::FunctionType {
                    params,
                    return_type,
                    type_params,
                    is_untyped: false,
                    construct: true,
                })));
                continue;
            }
        };

        // ObjectType's merge-join over sorted property lists gives wrong answers when a name
        // appears twice, so a repeated name must be folded into one entry. Two method
        // signatures with one name are an overload set, held as the intersection of their
        // function types, as class methods and merged interfaces already do (the standard
        // library's `JSON.stringify`, `Object.defineProperty` and most constructors have
        // them). Any other repeat is not modelled, so the declaration stays unresolvable.
        if let Some(existing) = properties
            .iter_mut()
            .find(|existing| existing.name == entry.name)
        {
            if existing.is_method && entry.is_method && existing.optional == entry.optional {
                let overload = arena
                    .alloc_intersection(vec![existing.type_id, entry.type_id])
                    .ok()?;
                existing.type_id = overload;
                continue;
            }
            unread!(
                member,
                "a second member of the same name that is not an overload"
            );
        }
        properties.push(entry);
    }

    if signatures.is_empty() {
        return Some(finish_object(arena, properties, indexes));
    }
    let bare = properties.is_empty() && indexes.iter().all(Option::is_none);
    if !bare {
        signatures.push(finish_object(arena, properties, indexes));
    }
    match signatures.len() {
        1 => Some(signatures[0]),
        _ => arena.alloc_intersection(signatures).ok(),
    }
}

#[inline(never)]
fn finish_object(
    arena: &mut TypeArena,
    properties: Vec<PropertyEntry>,
    indexes: Box<[Option<crate::types::IndexSignature>; 2]>,
) -> TypeId {
    let [string_index, number_index] = *indexes;
    arena.alloc(Type::Object(
        ObjectType::new(properties).with_indexes(string_index, number_index),
    ))
}

#[inline(never)]
pub(crate) fn read_index_signature(
    signature: &oxc_ast::ast::TSIndexSignature<'_>,
    namespace: &mut TypeNamespace,
    arena: &mut TypeArena,
    indexes: &mut [Option<crate::types::IndexSignature>; 2],
) -> bool {
    let [string_index, number_index] = indexes;
    let key = match &signature.parameter.type_annotation.type_annotation {
        TSType::TSStringKeyword(_) => string_index,
        TSType::TSNumberKeyword(_) => number_index,
        _ => return false,
    };
    if key.is_some() {
        return false;
    }
    let Some(value) = resolve_type_annotation(&signature.type_annotation, namespace, arena) else {
        return false;
    };
    *key = Some(crate::types::IndexSignature {
        key_name: signature.parameter.name.as_str().into(),
        value,
        readonly: signature.readonly,
    });
    true
}

// A method signature (`get(name: string): T`, `map<U>(f: (x: T) => U): U[]`) is
// a property whose type is a function, flagged as declared with method syntax so
// its parameters are compared bivariantly (see subtyping::property_is_subtype).
//
// Left unresolvable, exactly like a class method, when any part cannot be
// modelled: an accessor (`get x(): T`), a computed or non-identifier key, an
// explicit `this` parameter, or no return type annotation. Parameters without an
// annotation are not one of those: they become `any` and are reported as implicit
// any, the way a function type's parameters are.
//
// The method's own type parameters are in scope only while its signature is
// resolved, so `U` never leaks into the enclosing interface.
fn resolve_method_signature(
    method: &TSMethodSignature,
    namespace: &mut TypeNamespace,
    arena: &mut TypeArena,
) -> Option<PropertyEntry> {
    if !matches!(method.kind, TSMethodSignatureKind::Method) {
        return None;
    }
    let name: std::rc::Rc<str> = match &method.key {
        PropertyKey::StaticIdentifier(key) if !method.computed => key.name.to_string().into(),
        other => well_known_symbol_key(other)?.into(),
    };
    let scope = namespace.push_decl_type_params(arena, method.type_parameters.as_deref());
    namespace.note_implicit_any_params(&method.params);
    let params = resolve_params_with_any_fallback(&method.params, namespace, arena);
    // A method that writes no return type returns `any`.
    let return_type = match &method.return_type {
        Some(annotation) => resolve_type_annotation(annotation, namespace, arena),
        None => Some(arena.any()),
    };
    let type_params =
        resolve_function_type_params(method.type_parameters.as_deref(), namespace, arena);
    namespace.pop_type_params(scope);

    let function = arena.alloc(Type::Function(FunctionType {
        params,
        return_type: return_type?,
        type_params,
        is_untyped: false,
        construct: false,
    }));
    Some(PropertyEntry {
        order: Default::default(),
        name,
        type_id: function,
        optional: method.optional,
        is_method: true,
        modifiers: Default::default(),
    })
}

/// The name a member written `[Symbol.iterator]` or `[Symbol.toStringTag]` is stored under
/// (`@@iterator`, `@@toStringTag`). An identifier cannot start with `@`, so these never meet a
/// property of that name written in source. Only explicitly modelled well-known symbols are read.
pub fn well_known_symbol_key(key: &PropertyKey) -> Option<String> {
    let PropertyKey::StaticMemberExpression(member) = key else {
        return None;
    };
    let oxc_ast::ast::Expression::Identifier(object) = &member.object else {
        return None;
    };
    // Include the iteration keys and toStringTag. The latter is structurally significant for
    // typed arrays: without it, every numeric typed-array interface has the same visible shape
    // and unrelated typed arrays become assignable to one another. `species` is the static on the
    // built-in constructors (`readonly [Symbol.species]: ArrayConstructor`). Without it that member
    // makes its whole merged interface unresolvable, and `Array` and `Map` then read as unknown.
    (object.name == "Symbol"
        && matches!(
            &*member.property.name,
            "iterator" | "asyncIterator" | "toStringTag" | "species"
        ))
    .then(|| format!("@@{}", member.property.name))
}

struct DottedName<'n> {
    name: &'n str,
}

// `A.B.C` as one string, or None for a name that is not a plain dotted path.
pub fn dotted_type_name(name: &TSTypeName) -> Option<String> {
    match name {
        TSTypeName::IdentifierReference(id) => Some(id.name.to_string()),
        TSTypeName::QualifiedName(qualified) => Some(format!(
            "{}.{}",
            dotted_type_name(&qualified.left)?,
            qualified.right.name
        )),
        _ => None,
    }
}

/// The name `typeof value` is bound under in the namespace, for a value declared in the
/// file.
pub fn typeof_value_name(value: &str) -> String {
    format!("typeof {value}")
}

/// The name `typeof import("specifier")` is bound under in the namespace.
pub fn typeof_import_name(specifier: &str) -> String {
    format!("typeof import({specifier:?})")
}

/// The name `typeof import("specifier").value` is bound under in the namespace.
pub fn typeof_import_value_name(specifier: &str, value: &str) -> String {
    format!("typeof import({specifier:?}).{value}")
}

/// The name `import("specifier").A.B` is bound under in the namespace, or None for a
/// qualifier this does not read.
pub fn import_type_name(
    specifier: &str,
    qualifier: &oxc_ast::ast::TSImportTypeQualifier<'_>,
) -> Option<String> {
    Some(format!(
        "import({specifier:?}).{}",
        import_qualifier_text(qualifier)?
    ))
}

/// `A` or `A.B` for an import type's qualifier.
pub fn import_qualifier_text(
    qualifier: &oxc_ast::ast::TSImportTypeQualifier<'_>,
) -> Option<String> {
    match qualifier {
        oxc_ast::ast::TSImportTypeQualifier::Identifier(name) => Some(name.name.to_string()),
        oxc_ast::ast::TSImportTypeQualifier::QualifiedName(qualified) => Some(format!(
            "{}.{}",
            import_qualifier_text(&qualified.left)?,
            qualified.right.name
        )),
    }
}

#[inline(never)]
fn resolve_mapped_arm(
    mapped: &oxc_ast::ast::TSMappedType<'_>,
    namespace: &mut TypeNamespace,
    arena: &mut TypeArena,
) -> Option<TypeId> {
    use oxc_ast::ast::TSMappedTypeModifierOperator as Modifier;
    let constraint = resolve_ts_type(&mapped.constraint, namespace, arena)?;
    // `[K in keyof T]` is homomorphic in T: the result copies T's optionality and,
    // for a tuple or an array, its shape.
    let source = match &mapped.constraint {
        TSType::TSTypeOperatorType(operator)
            if operator.operator == TSTypeOperatorOperator::Keyof =>
        {
            resolve_ts_type(&operator.type_annotation, namespace, arena)
        }
        _ => None,
    };
    let key_name = mapped.key.name.to_string();
    let key_start = mapped.key.span.start;
    let key = crate::types::TypeParameterId::with_file(namespace.file_id(), key_start, 0);
    let scope = namespace.declare_infer_type_params(arena, &[(key_name, key_start)]);
    let resolved = (|| {
        let name_type = match &mapped.name_type {
            Some(name_type) => Some(resolve_ts_type(name_type, namespace, arena)?),
            None => None,
        };
        let value = match &mapped.type_annotation {
            Some(value) => resolve_ts_type(value, namespace, arena)?,
            None => arena.alloc(Type::Any),
        };
        Some((name_type, value))
    })();
    namespace.pop_type_params(scope);
    let (name_type, value) = resolved?;
    let optional = match mapped.optional {
        None => crate::types::MappedModifier::Keep,
        Some(Modifier::Minus) => crate::types::MappedModifier::Remove,
        Some(_) => crate::types::MappedModifier::Add,
    };
    let readonly = match mapped.readonly {
        None => crate::types::MappedModifier::Keep,
        Some(Modifier::Minus) => crate::types::MappedModifier::Remove,
        Some(_) => crate::types::MappedModifier::Add,
    };
    arena.register_mapped_key(key);
    Some(crate::semantic::generics::reduce_mapped(
        arena,
        crate::types::MappedType {
            key,
            constraint,
            source,
            name_type,
            value,
            optional,
            readonly,
        },
    ))
}

#[inline(never)]
fn resolve_conditional_arm(
    conditional: &oxc_ast::ast::TSConditionalType<'_>,
    namespace: &mut TypeNamespace,
    arena: &mut TypeArena,
) -> Option<TypeId> {
    // Infer parameters are declared by the extends pattern and are visible
    // while resolving both that pattern and the true branch. They are binders
    // of this conditional, never parameters of the enclosing alias.
    let check_type = resolve_ts_type(&conditional.check_type, namespace, arena)?;
    let mut collector = InferTypeCollector { params: Vec::new() };
    collector.visit_ts_type(&conditional.extends_type);
    let infer_params = collector.params;
    let infer_ids: Vec<TypeParameterId> = infer_params
        .iter()
        .enumerate()
        .map(|(index, (_, start))| {
            TypeParameterId::with_file(namespace.file_id(), *start, index as u32)
        })
        .collect();
    let scope = namespace.declare_infer_type_params(arena, &infer_params);
    // Constraints are read only after every name is in scope, so one may name another.
    let mut constrainer = InferConstraintResolver {
        namespace: &mut *namespace,
        arena: &mut *arena,
        declared: &infer_params,
        done: Vec::new(),
        in_template: false,
    };
    constrainer.visit_ts_type(&conditional.extends_type);
    let resolved = (|| {
        let extends_type = resolve_ts_type(&conditional.extends_type, namespace, arena)?;
        namespace.enter_conditional_true(check_type, extends_type);
        let true_type = resolve_ts_type(&conditional.true_type, namespace, arena);
        namespace.leave_conditional_true();
        Some((extends_type, true_type?))
    })();
    namespace.pop_type_params(scope);
    let (extends_type, true_type) = resolved?;
    // `infer` bindings are visible in the true branch only, not in the false
    // branch. Resolve it after restoring any outer declaration with the same name.
    let false_type = resolve_ts_type(&conditional.false_type, namespace, arena)?;

    // Distribution applies only when the original check side was a naked
    // type parameter. `Box<T> extends U` and `[T] extends U` are not
    // distributive, even if their resolved shape happens to contain T.
    let is_naked_parameter = is_naked_conditional_parameter(&conditional.check_type);
    let distributive_param = if is_naked_parameter {
        match arena.get(check_type) {
            Type::GenericParameter(id, _, _) => Some(*id),
            _ => None,
        }
    } else {
        None
    };

    Some(crate::semantic::resolve_conditional_type(
        arena,
        ConditionalType {
            check_type,
            extends_type,
            true_type,
            false_type,
            infer_params: infer_ids,
            distributive_param,
        },
    ))
}

#[inline(never)]
fn resolve_template_arm(
    template: &oxc_ast::ast::TSTemplateLiteralType<'_>,
    namespace: &mut TypeNamespace,
    arena: &mut TypeArena,
) -> Option<TypeId> {
    let texts: Vec<String> = template
        .quasis
        .iter()
        .map(|quasi| {
            quasi
                .value
                .cooked
                .as_ref()
                .map_or_else(|| quasi.value.raw.to_string(), |c| c.to_string())
        })
        .collect();
    let mut types = Vec::with_capacity(template.types.len());
    for part in &template.types {
        types.push(resolve_ts_type(part, namespace, arena)?);
    }
    Some(crate::semantic::generics::reduce_template(
        arena, texts, types,
    ))
}

#[inline(never)]
fn resolve_query_arm(
    query: &oxc_ast::ast::TSTypeQuery<'_>,
    namespace: &mut TypeNamespace,
    arena: &mut TypeArena,
) -> Option<TypeId> {
    // `typeof name`: the declared type of a value of this file, bound under
    // typeof_value_name when the value was declared.
    if let TSTypeQueryExprName::IdentifierReference(identifier) = &query.expr_name {
        if query.type_arguments.is_some() {
            return None;
        }
        // `typeof globalThis` is every global at once, which no one object here holds; it
        // reads as `any`, as the value `globalThis` does.
        if identifier.name == "globalThis" {
            return Some(arena.any());
        }
        return match namespace.resolve(&typeof_value_name(&identifier.name), arena) {
            Resolution::Resolved(type_id) => Some(type_id),
            Resolution::Circular | Resolution::NotFound => None,
        };
    }
    let TSTypeQueryExprName::TSImportType(import) = &query.expr_name else {
        return None;
    };
    if import.type_arguments.is_some() || import.options.is_some() || query.type_arguments.is_some()
    {
        return None;
    }
    let name = match &import.qualifier {
        None => typeof_import_name(&import.source.value),
        Some(oxc_ast::ast::TSImportTypeQualifier::Identifier(id)) => {
            typeof_import_value_name(&import.source.value, &id.name)
        }
        Some(_) => return None,
    };
    match namespace.resolve(&name, arena) {
        Resolution::Resolved(type_id) => Some(type_id),
        Resolution::Circular | Resolution::NotFound => None,
    }
}

// A library signature that returns `symbol` (`SymbolConstructor`'s call signature) would be left
// unread, and the declaration with it, because there is no symbol type. It returns `any` there:
// errors are lost, none invented. A `symbol` annotation elsewhere stays as it was.
fn signature_return(
    annotation: &TSTypeAnnotation,
    namespace: &mut TypeNamespace,
    arena: &mut TypeArena,
) -> Option<TypeId> {
    match annotation.type_annotation {
        TSType::TSSymbolKeyword(_) => Some(arena.any()),
        _ => resolve_type_annotation(annotation, namespace, arena),
    }
}
