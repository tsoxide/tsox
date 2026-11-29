use crate::arena::{PairStack, TypeArena, TypeId};
use crate::fxhash::FxHashMap;
use crate::subtyping;
use crate::types::Type;

/// Semantic operations exposed to AST-facing checker code.
///
/// The query layer is intentionally small. It gives bridge features a stable
/// place to ask semantic questions without making the bridge depend on the
/// implementation details of individual type-system algorithms.
///
/// Despite taking `&mut` (for the cache below), this still asks nothing of
/// the type system that a read-only view couldn't answer; it does not
/// allocate types or otherwise mutate the arena. The `&mut` is purely to let
/// repeated identical questions be answered from a cache instead of
/// re-walking the type structure.
// One cache serves every relation, with the relation in the key, so adding
// is_disjoint did not mean threading a second map through every place that already
// carries this one. Generic inference cannot hold a SemanticQueries across its arena
// mutations, so it carries the cache by hand and spells the type the same way the
// owner does.
//
// The cache is scoped to one arena generation. Finishing a recursive declaration
// (TypeArena::set) or starting a new file (TypeArena::clear) changes what an existing
// TypeId means, and an answer computed against the old meaning must not survive. The
// generation check makes that automatic: the next query through SemanticQueries::new
// drops every entry from an older generation, so no caller has to remember a rule.
#[derive(Default)]
pub struct RelationCache {
    generation: u64,
    values: FxHashMap<(Relation, TypeId, TypeId), bool>,
    hits: u64,
    misses: u64,
}

/// Cache counters for benchmarks and regression reports. Hits and misses are
/// cumulative over the cache's life, including across generation resets, so a report
/// shows total reuse and not just reuse since the last reset.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct QueryStats {
    pub relation_hits: u64,
    pub relation_misses: u64,
    pub relation_entries: usize,
}

impl RelationCache {
    fn prepare(&mut self, generation: u64) {
        if self.generation != generation {
            self.values.clear();
            self.generation = generation;
        }
    }

    fn get(&mut self, key: &(Relation, TypeId, TypeId)) -> Option<bool> {
        let found = self.values.get(key).copied();
        if found.is_some() {
            self.hits += 1;
        } else {
            self.misses += 1;
        }
        found
    }

    fn insert(&mut self, key: (Relation, TypeId, TypeId), value: bool) {
        self.values.insert(key, value);
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.values.len()
    }

    #[cfg(test)]
    pub fn is_empty(&self) -> bool {
        self.values.is_empty()
    }

    pub fn stats(&self) -> QueryStats {
        QueryStats {
            relation_hits: self.hits,
            relation_misses: self.misses,
            relation_entries: self.values.len(),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Relation {
    Subtype,
    Disjoint,
    Comparable,
}

pub struct SemanticQueries<'a> {
    arena: &'a TypeArena,

    // Memoizes relation answers by relation and TypeId pair. See the doc comment
    // on CheckContext::relation_cache, which owns this map for the lifetime of
    // one file's check, for what this does and does not cover.
    cache: &'a mut RelationCache,
}

impl<'a> SemanticQueries<'a> {
    pub fn new(arena: &'a TypeArena, cache: &'a mut RelationCache) -> Self {
        cache.prepare(arena.generation());
        Self { arena, cache }
    }

    /// Whether a value of type `source` can be used where `target` is
    /// expected. Currently identical to `is_subtype`: TypeScript's real
    /// assignability rules diverge from plain subtyping in cases tsox does
    /// not model in this method. Excess property checks are not among
    /// them; they run on the literal after this passes (see
    /// expressions/excess.rs). `is_assignable` is kept as its own method so
    /// bridge code calls the concept it actually means, and so that a
    /// divergence can be added here without touching any call site.
    pub fn is_assignable(&mut self, source: TypeId, target: TypeId) -> bool {
        // Two different enums are related by name and members, not as unions of their literals:
        // `enum Nope { a, b, c }` is not an `E { a, b, c }`.
        if source != target
            && let Some(related) = self.arena.enum_related(source, target)
        {
            return related;
        }
        if self.is_subtype(source, target) {
            return true;
        }
        // A `number` is assignable to a numeric enum: any numeric value, not only the members.
        // (A literal that is not a member is not: that is `subtype`'s answer too.)
        matches!(self.arena.get(source), Type::Number) && self.arena.accepts_number_as_enum(target)
    }

    // Every result gets cached unconditionally, including a single point lookup
    // that would never be asked again: checking for reuse potential first
    // would cost more than the memoization ever saves. This is a leaf method:
    // it is the only thing in the checker allowed to call subtyping::is_subtype
    // directly, precisely so "did this go through the cache" has one place to
    // check rather than needing an audit of every call site. The one deliberate
    // exception is type_annotation::check_type_argument_constraint: it runs while
    // a declaration is still being resolved, when its Ref reads as an empty object, and
    // a result cached against that empty object would outlive it. Generic
    // inference is not an exception: it runs after every declaration is complete
    // and goes through here.
    pub fn is_subtype(&mut self, source: TypeId, target: TypeId) -> bool {
        // Answered before the map is touched. Recomputing these costs a couple of
        // integer compares, less than hashing a (TypeId, TypeId) key, and storing
        // them would only grow the map with entries that can never save any work.
        // Error and Any operands are the common case once one diagnostic has been
        // reported, since Error then flows through every expression built on it,
        // so this is where a broken file would otherwise flood the cache.
        if subtyping::is_trivial_subtype(self.arena, source, target) {
            return true;
        }

        let key = (Relation::Subtype, source, target);
        if let Some(cached) = self.cache.get(&key) {
            return cached;
        }

        let result = subtyping::is_subtype(self.arena, source, target);
        self.cache.insert(key, result);
        result
    }

    /// Whether two types can be compared under TypeScript's comparison relation.
    ///
    /// This is not mathematical set intersection. It mirrors TypeScript's
    /// `areTypesComparable`: either directional comparable relation may establish
    /// compatibility, and a union remains comparable when any constituent pair is
    /// comparable. Two distinct unconstrained type parameters are not comparable.
    #[cfg(test)]
    fn cache_len(&self) -> usize {
        self.cache.len()
    }

    pub fn is_comparable(&mut self, a: TypeId, b: TypeId) -> bool {
        self.is_comparable_inner(a, b, &mut PairStack::new())
    }

    fn comparable_direction(&mut self, source: TypeId, target: TypeId) -> bool {
        // The structured relation starts with the same directional property and
        // signature checks as assignability. Comparability is symmetric at the
        // public boundary, so the reverse direction is checked by the caller.
        self.is_assignable(source, target)
    }

    fn array_tuple_types_may_overlap(
        &mut self,
        a: TypeId,
        b: TypeId,
        active: &mut PairStack,
    ) -> bool {
        let left = self.arena.get(a).clone();
        let right = self.arena.get(b).clone();
        match (left, right) {
            (Type::Array(left), Type::Array(right)) => {
                self.is_comparable_inner(left, right, active)
            }
            (Type::Array(element), Type::Tuple(elements))
            | (Type::Tuple(elements), Type::Array(element)) => elements
                .iter()
                .all(|item| self.is_comparable_inner(element, item.type_id, active)),
            (Type::Tuple(left), Type::Tuple(right)) => {
                left.len() == right.len()
                    && left.iter().zip(&right).all(|(left, right)| {
                        self.is_comparable_inner(left.type_id, right.type_id, active)
                    })
            }
            _ => false,
        }
    }

    // Two plain object types, compared property by property under the comparable relation: one
    // side must have every property the other requires, and each shared property's types must
    // themselves be comparable (`{ a: 1; b: string }` and `{ a: number; b: "a" }` are, as each
    // pair of members is). Either direction is enough.
    fn objects_comparable(&mut self, a: TypeId, b: TypeId, active: &mut PairStack) -> bool {
        let (Type::Object(left), Type::Object(right)) =
            (self.arena.get(a).clone(), self.arena.get(b).clone())
        else {
            return false;
        };
        // An index signature is a member too: both sides write it and the value types are
        // comparable, or neither does. A side without the signature does not meet one that has it.
        for (l, r) in [
            (left.string_index.as_ref(), right.string_index.as_ref()),
            (left.number_index.as_ref(), right.number_index.as_ref()),
        ] {
            match (l, r) {
                (Some(l), Some(r)) => {
                    if !self.is_comparable_inner(l.value, r.value, active) {
                        return false;
                    }
                }
                (None, None) => {}
                _ => return false,
            }
        }
        let covers = |this: &mut Self,
                      source: &crate::types::ObjectType,
                      target: &crate::types::ObjectType,
                      active: &mut PairStack| {
            target.properties.iter().all(|wanted| {
                match source
                    .properties
                    .iter()
                    .find(|have| have.name == wanted.name)
                {
                    Some(have) => this.is_comparable_inner(have.type_id, wanted.type_id, active),
                    None => wanted.optional,
                }
            })
        };
        covers(self, &left, &right, active) || covers(self, &right, &left, active)
    }

    fn is_comparable_inner(&mut self, a: TypeId, b: TypeId, active: &mut PairStack) -> bool {
        let (first, second) = if a.index() <= b.index() {
            (a, b)
        } else {
            (b, a)
        };
        let key = (Relation::Comparable, first, second);
        if let Some(cached) = self.cache.get(&key) {
            return cached;
        }
        if active.contains(&(first, second)) {
            // Recursive constraints and recursive unions are treated conservatively:
            // revisiting a pair is not evidence that the types are disjoint.
            return true;
        }
        if a == b {
            self.cache.insert(key, true);
            return true;
        }
        // Enum identity is stricter than the literal union behind an enum. Two
        // different enums with the same underlying values are still unrelated.
        if let Some(related) = self.arena.enum_related(a, b) {
            self.cache.insert(key, related);
            return related;
        }

        active.push((first, second));
        // TypeScript decomposes unions before applying the type-parameter rules.
        // This order matters for `(T | number)` compared with `U`: even if both
        // parameters have the same concrete constraint, neither union member is
        // necessarily comparable to the other parameter.
        let result = if let Type::Union(members) = self.arena.get(a) {
            let members = members.clone();
            members
                .into_iter()
                .any(|member| self.is_comparable_inner(member, b, active))
        } else if let Type::Union(members) = self.arena.get(b) {
            let members = members.clone();
            members
                .into_iter()
                .any(|member| self.is_comparable_inner(a, member, active))
        } else {
            let left_parameter = match self.arena.get(a) {
                Type::GenericParameter(id, _, bound) => Some((*id, *bound)),
                _ => None,
            };
            let right_parameter = match self.arena.get(b) {
                Type::GenericParameter(id, _, bound) => Some((*id, *bound)),
                _ => None,
            };

            match (left_parameter, right_parameter) {
                // TypeScript's comparable relation deliberately does not compare two
                // independent type parameters merely because their constraints happen
                // to be the same. It only relates them when one parameter's constraint
                // chain actually names the other parameter (T extends U).
                (Some((left_id, left_bound)), Some((right_id, right_bound))) => {
                    left_bound.is_some_and(|bound| {
                        constraint_mentions_parameter(self.arena, bound, right_id, &mut Vec::new())
                    }) || right_bound.is_some_and(|bound| {
                        constraint_mentions_parameter(self.arena, bound, left_id, &mut Vec::new())
                    })
                }
                // A single type parameter is compared through its constraint. An
                // unconstrained parameter has the implicit `unknown` constraint, which
                // can overlap a concrete type; this is why T vs number is not the same
                // case as two unrelated parameters T vs U.
                (Some((_, Some(bound))), None) => self.is_comparable_inner(bound, b, active),
                (None, Some((_, Some(bound)))) => self.is_comparable_inner(a, bound, active),
                (Some((_, None)), None) | (None, Some((_, None))) => true,
                (None, None) => {
                    if self.comparable_direction(a, b) || self.comparable_direction(b, a) {
                        true
                    } else if distinct_literal_values(self.arena, a, b)
                        || definitely_unrelated_comparison_types(self.arena, a, b)
                    {
                        false
                    } else if matches!(self.arena.get(a), Type::Array(_) | Type::Tuple(_))
                        && matches!(self.arena.get(b), Type::Array(_) | Type::Tuple(_))
                    {
                        self.array_tuple_types_may_overlap(a, b, active)
                    } else if comparison_object_like(self.arena, a)
                        && comparison_object_like(self.arena, b)
                    {
                        // Structured object-like types must establish a real
                        // structural relation. A shared property name alone does
                        // not imply overlap.
                        signatures_leniently_comparable(self.arena, a, b)
                            || self.objects_comparable(a, b, active)
                    } else {
                        true
                    }
                }
            }
        };
        active.pop();
        self.cache.insert(key, result);
        result
    }

    /// Whether no value can belong to both types. True only when that is certain; see
    /// subtyping::is_disjoint for why an undecidable pair answers false.
    ///
    /// Symmetric, so the key stores the two ids in a fixed order and (a, b) shares
    /// its entry with (b, a). Nothing calls this yet outside tests; it is the
    /// relation switch/if narrowing will use next to drop union members that
    /// cannot equal a literal, so the allow keeps the build quiet until then.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn is_disjoint(&mut self, a: TypeId, b: TypeId) -> bool {
        let (first, second) = if a.index() <= b.index() {
            (a, b)
        } else {
            (b, a)
        };
        let key = (Relation::Disjoint, first, second);
        if let Some(cached) = self.cache.get(&key) {
            return cached;
        }

        let result = subtyping::is_disjoint(self.arena, a, b);
        self.cache.insert(key, result);
        result
    }
}

// True when a type-parameter constraint reaches another type parameter through
// parameter constraints and union/intersection composition. The comparable relation
// uses this narrow rule for T vs U: equal concrete bounds are not enough, but
// `T extends U` (including a chain of parameter constraints) is related.
fn constraint_mentions_parameter(
    arena: &TypeArena,
    constraint: TypeId,
    target: crate::types::TypeParameterId,
    active: &mut Vec<TypeId>,
) -> bool {
    if active.contains(&constraint) {
        return false;
    }
    active.push(constraint);
    let result = match arena.get(constraint) {
        Type::GenericParameter(id, _, bound) => {
            *id == target
                || bound.is_some_and(|bound| {
                    constraint_mentions_parameter(arena, bound, target, active)
                })
        }
        Type::Union(members) | Type::Intersection(members) => members
            .iter()
            .any(|&member| constraint_mentions_parameter(arena, member, target, active)),
        _ => false,
    };
    active.pop();
    result
}

// Equality comparison has its own relation. Do not change `is_disjoint`: that
// query answers a stricter mathematical question and is used by flow narrowing.
//
// `Object` (capital O) is the global wrapper type and remains comparable with
// primitives. An alias of it is followed to the original declaration so aliases
// do not accidentally acquire the stricter `object` keyword semantics.
fn comparison_global_object(arena: &TypeArena, id: TypeId) -> bool {
    let mut current = id;
    // Aliases and applications are transparent here, but a malformed recursive
    // alias must not turn a semantic query into unbounded recursion.
    for _ in 0..8 {
        if arena.display_name(current) == Some("Object") {
            return true;
        }
        match arena.raw(current) {
            Type::Named(_, inner) | Type::App(_, _, inner) if *inner != current => {
                current = *inner;
            }
            _ => return false,
        }
    }
    false
}

// Signatures tsc instantiates or reads loosely when relating by comparability: a generic
// signature (its type parameters take whatever the other side needs) and an optional
// parameter (which also admits `undefined`, so two unrelated parameter types still overlap
// there). Only the pairs of function types, or objects sharing a method name, are asked.
fn signatures_leniently_comparable(arena: &TypeArena, a: TypeId, b: TypeId) -> bool {
    let lenient = |f: &crate::types::FunctionType, g: &crate::types::FunctionType| {
        !f.type_params.is_empty()
            || !g.type_params.is_empty()
            || f.params.iter().any(|p| p.optional)
            || g.params.iter().any(|p| p.optional)
    };
    match (arena.get(a), arena.get(b)) {
        (Type::Function(f), Type::Function(g)) => lenient(f, g),
        (Type::Object(left), Type::Object(right)) => left.properties.iter().any(|l| {
            right.properties.iter().any(|r| {
                l.name == r.name
                    && matches!(
                        (arena.get(l.type_id), arena.get(r.type_id)),
                        (Type::Function(f), Type::Function(g)) if lenient(f, g)
                    )
            })
        }),
        _ => false,
    }
}

fn comparison_object_like(arena: &TypeArena, id: TypeId) -> bool {
    if comparison_global_object(arena, id) {
        return false;
    }
    match arena.get(id) {
        Type::Object(_)
        | Type::Function(_)
        | Type::Array(_)
        | Type::Tuple(_)
        | Type::NonPrimitive => true,
        Type::Intersection(members) => {
            members
                .iter()
                .any(|&member| comparison_object_like(arena, member))
                && comparison_domain(arena, id).is_none()
        }
        _ => false,
    }
}

fn comparison_domain(arena: &TypeArena, id: TypeId) -> Option<subtyping::PrimitiveDomain> {
    // `void` behaves like undefined for this check, but `null` and `undefined`
    // are kept conservative because their comparability depends on strictNullChecks,
    // which is not part of this option-independent semantic query.
    match arena.get(id) {
        Type::Void => Some(subtyping::PrimitiveDomain::Undefined),
        ty @ (Type::String
        | Type::Number
        | Type::Boolean
        | Type::StringLiteral(_)
        | Type::NumberLiteral(_)
        | Type::BooleanLiteral(_)
        | Type::BigInt) => subtyping::primitive_domain(ty),
        Type::Intersection(members) => {
            let mut domain = None;
            for &member in members {
                if let Some(next) = comparison_domain(arena, member) {
                    if domain.is_some_and(|current| current != next) {
                        return None;
                    }
                    domain = Some(next);
                }
            }
            domain
        }
        _ => None,
    }
}

fn distinct_literal_values(arena: &TypeArena, a: TypeId, b: TypeId) -> bool {
    match (arena.get(a), arena.get(b)) {
        (Type::StringLiteral(left), Type::StringLiteral(right)) => left != right,
        (Type::NumberLiteral(left), Type::NumberLiteral(right)) => left != right,
        (Type::BooleanLiteral(left), Type::BooleanLiteral(right)) => left != right,
        _ => false,
    }
}

fn definitely_unrelated_comparison_types(arena: &TypeArena, a: TypeId, b: TypeId) -> bool {
    if let (Some(left), Some(right)) = (comparison_domain(arena, a), comparison_domain(arena, b))
        && left != right
    {
        return true;
    }

    // A weak object (nothing required) reads like a primitive's apparent type, so `string` is
    // comparable to `{ toLowerCase?(): string }`; against another object it still counts.
    let strict_object = |id: TypeId| {
        comparison_object_like(arena, id)
            && !matches!(
                arena.get(id),
                Type::Object(object)
                    if object.properties.iter().all(|p| p.optional)
                        && object.string_index.is_none()
                        && object.number_index.is_none()
            )
    };
    (strict_object(a) && comparison_domain(arena, b).is_some())
        || (strict_object(b) && comparison_domain(arena, a).is_some())
}

#[cfg(test)]
mod tests {
    use super::{RelationCache, SemanticQueries};
    use crate::arena::TypeArena;
    use crate::subtyping;

    #[test]
    fn assignability_delegates_to_the_central_type_relation() {
        let arena = TypeArena::new();
        let mut cache = RelationCache::default();
        let mut queries = SemanticQueries::new(&arena, &mut cache);

        assert!(queries.is_assignable(arena.string(), arena.unknown()));
        assert!(!queries.is_assignable(arena.number(), arena.string()));
    }

    #[test]
    fn comparison_relation_preserves_distinct_enum_identity() {
        use crate::types::Type;

        let mut arena = TypeArena::new();
        let one = arena.alloc(Type::NumberLiteral(1.0));
        let (first, _) = arena.build_enum("First", vec![("A".into(), one)]);
        let (second, _) = arena.build_enum("Second", vec![("A".into(), one)]);
        let mut cache = RelationCache::default();
        let mut queries = SemanticQueries::new(&arena, &mut cache);

        assert!(!queries.is_comparable(first, second));
        assert!(queries.is_comparable(first, arena.number()));
    }

    #[test]
    fn comparison_relation_is_symmetric_and_shares_one_cache_entry() {
        let arena = TypeArena::new();
        let mut cache = RelationCache::default();
        let mut queries = SemanticQueries::new(&arena, &mut cache);

        assert!(!queries.is_comparable(arena.string(), arena.number()));
        let after_first = queries.cache_len();
        assert!(!queries.is_comparable(arena.number(), arena.string()));
        // The reverse order is the same question: it adds nothing.
        assert_eq!(queries.cache_len(), after_first);
    }

    #[test]
    fn comparison_relation_detects_unrelated_object_shapes() {
        use crate::types::{ObjectType, PropModifiers, PropertyEntry, Type};

        let mut arena = TypeArena::new();
        let string = arena.string();
        let number = arena.number();
        let left = arena.alloc(Type::Object(ObjectType::new(vec![PropertyEntry {
            order: Default::default(),
            name: "value".into(),
            type_id: string,
            optional: false,
            is_method: false,
            modifiers: PropModifiers::default(),
        }])));
        let conflicting = arena.alloc(Type::Object(ObjectType::new(vec![PropertyEntry {
            order: Default::default(),
            name: "value".into(),
            type_id: number,
            optional: false,
            is_method: false,
            modifiers: PropModifiers::default(),
        }])));
        let unrelated = arena.alloc(Type::Object(ObjectType::new(vec![PropertyEntry {
            order: Default::default(),
            name: "other".into(),
            type_id: number,
            optional: false,
            is_method: false,
            modifiers: PropModifiers::default(),
        }])));
        let mut cache = RelationCache::default();
        let mut queries = SemanticQueries::new(&arena, &mut cache);

        assert!(!queries.is_comparable(left, conflicting));
        assert!(!queries.is_comparable(left, unrelated));
        assert!(queries.is_comparable(left, left));
    }

    #[test]
    fn comparison_relation_rejects_objects_that_only_share_one_of_two_required_members() {
        use crate::types::{ObjectType, PropModifiers, PropertyEntry, Type};

        let mut arena = TypeArena::new();
        let string = arena.string();
        let number = arena.number();
        let boolean = arena.boolean();
        let left = arena.alloc(Type::Object(ObjectType::new(vec![
            PropertyEntry {
                order: Default::default(),
                name: "shared".into(),
                type_id: string,
                optional: false,
                is_method: false,
                modifiers: PropModifiers::default(),
            },
            PropertyEntry {
                order: Default::default(),
                name: "leftOnly".into(),
                type_id: number,
                optional: false,
                is_method: false,
                modifiers: PropModifiers::default(),
            },
        ])));
        let right = arena.alloc(Type::Object(ObjectType::new(vec![
            PropertyEntry {
                order: Default::default(),
                name: "shared".into(),
                type_id: string,
                optional: false,
                is_method: false,
                modifiers: PropModifiers::default(),
            },
            PropertyEntry {
                order: Default::default(),
                name: "rightOnly".into(),
                type_id: boolean,
                optional: false,
                is_method: false,
                modifiers: PropModifiers::default(),
            },
        ])));
        let mut cache = RelationCache::default();
        let mut queries = SemanticQueries::new(&arena, &mut cache);

        // A common property is not sufficient when the other required members
        // are missing in both directions.
        assert!(!queries.is_comparable(left, right));
    }

    #[test]
    fn comparison_relation_does_not_apply_weak_target_common_property_checks() {
        use crate::types::{ObjectType, PropModifiers, PropertyEntry, Type};

        let mut arena = TypeArena::new();
        let string = arena.string();
        let source = arena.alloc(Type::Object(ObjectType::new(vec![PropertyEntry {
            order: Default::default(),
            name: "sourceOnly".into(),
            type_id: string,
            optional: false,
            is_method: false,
            modifiers: PropModifiers::default(),
        }])));
        let weak_target = arena.alloc(Type::Object(ObjectType::new(vec![PropertyEntry {
            order: Default::default(),
            name: "targetOnly".into(),
            type_id: string,
            optional: true,
            is_method: false,
            modifiers: PropModifiers::default(),
        }])));
        let mut cache = RelationCache::default();
        let mut queries = SemanticQueries::new(&arena, &mut cache);

        // TS6 only applies the common-property check to unit sources. This is an
        // ordinary object source, so the weak optional target remains comparable.
        assert!(queries.is_comparable(source, weak_target));
    }

    #[test]
    fn comparison_relation_does_not_overlap_arrays_with_disjoint_element_types() {
        use crate::types::Type;

        let mut arena = TypeArena::new();
        let number = arena.number();
        let string = arena.string();
        let numbers = arena.alloc(Type::Array(number));
        let strings = arena.alloc(Type::Array(string));
        let mut cache = RelationCache::default();
        let mut queries = SemanticQueries::new(&arena, &mut cache);

        assert!(!queries.is_comparable(numbers, strings));
    }

    #[test]
    fn comparison_relation_detects_call_construct_and_index_signature_mismatches() {
        use crate::types::{FunctionType, IndexSignature, ObjectType, Param, Type};

        let mut arena = TypeArena::new();
        let string = arena.string();
        let number = arena.number();
        let call = arena.alloc(Type::Function(FunctionType {
            params: Vec::new(),
            return_type: string,
            type_params: Vec::new(),
            is_untyped: false,
            construct: false,
        }));
        let construct = arena.alloc(Type::Function(FunctionType {
            params: Vec::new(),
            return_type: string,
            type_params: Vec::new(),
            is_untyped: false,
            construct: true,
        }));
        let string_call = arena.alloc(Type::Function(FunctionType {
            params: vec![Param::required(string)],
            return_type: string,
            type_params: Vec::new(),
            is_untyped: false,
            construct: false,
        }));
        let number_call = arena.alloc(Type::Function(FunctionType {
            params: vec![Param::required(number)],
            return_type: number,
            type_params: Vec::new(),
            is_untyped: false,
            construct: false,
        }));
        let string_index = arena.alloc(Type::Object(ObjectType::new(Vec::new()).with_indexes(
            Some(IndexSignature {
                key_name: "key".into(),
                value: string,
                readonly: false,
            }),
            None,
        )));
        let number_index = arena.alloc(Type::Object(ObjectType::new(Vec::new()).with_indexes(
            Some(IndexSignature {
                key_name: "key".into(),
                value: number,
                readonly: false,
            }),
            None,
        )));
        let mut cache = RelationCache::default();
        let mut queries = SemanticQueries::new(&arena, &mut cache);

        assert!(!queries.is_comparable(call, construct));
        assert!(!queries.is_comparable(string_call, number_call));
        assert!(!queries.is_comparable(string_index, number_index));
    }

    #[test]
    fn comparison_relation_checks_union_members_instead_of_the_union_as_one_primitive() {
        let mut arena = TypeArena::new();
        let string = arena.string();
        let number = arena.number();
        let boolean = arena.boolean();
        let string_or_number = arena.alloc_union(vec![string, number]);
        let string_or_boolean = arena.alloc_union(vec![string, boolean]);
        let mut cache = RelationCache::default();
        let mut queries = SemanticQueries::new(&arena, &mut cache);

        assert!(queries.is_comparable(string_or_number, string));
        assert!(!queries.is_comparable(string_or_number, boolean));
        assert!(queries.is_comparable(string_or_number, string_or_boolean));
    }

    #[test]
    fn comparison_relation_checks_distinct_literals_inside_mixed_unions() {
        use crate::types::Type;

        let mut arena = TypeArena::new();
        let a = arena.alloc(Type::StringLiteral("a".into()));
        let b = arena.alloc(Type::StringLiteral("b".into()));
        let number = arena.number();
        let boolean = arena.boolean();
        let left = arena.alloc_union(vec![a, number]);
        let right = arena.alloc_union(vec![b, boolean]);
        let mut cache = RelationCache::default();
        let mut queries = SemanticQueries::new(&arena, &mut cache);

        assert!(!queries.is_comparable(left, right));
    }

    #[test]
    fn comparison_relation_uses_generic_constraints() {
        use crate::types::{FileId, Type, TypeParameterId};

        let mut arena = TypeArena::new();
        let string = arena.string();
        let number = arena.number();
        let bounded = arena.alloc(Type::GenericParameter(
            TypeParameterId::with_file(FileId::ROOT, 30, 0),
            "T".into(),
            Some(string),
        ));
        let mut cache = RelationCache::default();
        let mut queries = SemanticQueries::new(&arena, &mut cache);

        assert!(queries.is_comparable(bounded, string));
        assert!(!queries.is_comparable(bounded, number));
    }

    #[test]
    fn comparison_relation_handles_open_type_parameters_and_void() {
        use crate::types::{FileId, Type, TypeParameterId};

        let mut arena = TypeArena::new();
        let t = arena.alloc(Type::GenericParameter(
            TypeParameterId::with_file(FileId::ROOT, 10, 0),
            "T".into(),
            None,
        ));
        let u = arena.alloc(Type::GenericParameter(
            TypeParameterId::with_file(FileId::ROOT, 20, 0),
            "U".into(),
            None,
        ));
        let number = arena.number();
        let void = arena.void();
        let null = arena.null();
        let mut cache = RelationCache::default();
        let mut queries = SemanticQueries::new(&arena, &mut cache);

        assert!(!queries.is_comparable(t, u));
        assert!(queries.is_comparable(t, number));
        assert!(!queries.is_comparable(number, void));
        // The option-dependent nullish cases remain conservative at this layer.
        assert!(queries.is_comparable(number, null));
    }

    #[test]
    fn comparison_relation_decomposes_a_union_before_comparing_to_a_parameter() {
        use crate::types::{FileId, Type, TypeParameterId};

        let mut arena = TypeArena::new();
        let string = arena.string();
        let number = arena.number();
        let t = arena.alloc(Type::GenericParameter(
            TypeParameterId::with_file(FileId::ROOT, 60, 0),
            "T".into(),
            Some(string),
        ));
        let u = arena.alloc(Type::GenericParameter(
            TypeParameterId::with_file(FileId::ROOT, 61, 0),
            "U".into(),
            Some(string),
        ));
        let union = arena.alloc_union(vec![t, number]);
        let mut cache = RelationCache::default();
        let mut queries = SemanticQueries::new(&arena, &mut cache);

        assert!(!queries.is_comparable(union, u));
    }

    #[test]
    fn comparison_relation_does_not_equate_distinct_parameters_with_the_same_bound() {
        use crate::types::{FileId, Type, TypeParameterId};

        let mut arena = TypeArena::new();
        let string = arena.string();
        let t = arena.alloc(Type::GenericParameter(
            TypeParameterId::with_file(FileId::ROOT, 40, 0),
            "T".into(),
            Some(string),
        ));
        let u = arena.alloc(Type::GenericParameter(
            TypeParameterId::with_file(FileId::ROOT, 41, 0),
            "U".into(),
            Some(string),
        ));
        let mut cache = RelationCache::default();
        let mut queries = SemanticQueries::new(&arena, &mut cache);

        assert!(!queries.is_comparable(t, u));
    }

    #[test]
    fn comparison_relation_recognizes_a_parameter_that_extends_another_parameter() {
        use crate::types::{FileId, Type, TypeParameterId};

        let mut arena = TypeArena::new();
        let u = arena.alloc(Type::GenericParameter(
            TypeParameterId::with_file(FileId::ROOT, 50, 0),
            "U".into(),
            None,
        ));
        let t = arena.alloc(Type::GenericParameter(
            TypeParameterId::with_file(FileId::ROOT, 51, 0),
            "T".into(),
            Some(u),
        ));
        let mut cache = RelationCache::default();
        let mut queries = SemanticQueries::new(&arena, &mut cache);

        assert!(queries.is_comparable(t, u));
    }

    #[test]
    fn disjointness_is_symmetric_and_shares_one_cache_entry() {
        let arena = TypeArena::new();
        let mut cache = RelationCache::default();
        let mut queries = SemanticQueries::new(&arena, &mut cache);

        assert!(queries.is_disjoint(arena.string(), arena.number()));
        assert!(queries.is_disjoint(arena.number(), arena.string()));

        assert_eq!(cache.len(), 1);
    }

    #[test]
    fn disjointness_and_subtyping_do_not_share_answers() {
        let arena = TypeArena::new();
        let mut cache = RelationCache::default();
        let mut queries = SemanticQueries::new(&arena, &mut cache);

        assert!(!queries.is_subtype(arena.number(), arena.string()));
        assert!(queries.is_disjoint(arena.number(), arena.string()));
        assert!(!queries.is_subtype(arena.number(), arena.string()));

        assert_eq!(cache.len(), 2);
    }

    #[test]
    fn cached_result_matches_the_uncached_answer() {
        let arena = TypeArena::new();
        let mut cache = RelationCache::default();
        let mut queries = SemanticQueries::new(&arena, &mut cache);

        // First call computes and caches; second call must hit the cache and
        // still return the same answer, not a stale or default value.
        assert!(queries.is_subtype(arena.number(), arena.unknown()));
        assert!(queries.is_subtype(arena.number(), arena.unknown()));

        assert!(!queries.is_subtype(arena.boolean(), arena.string()));
        assert!(!queries.is_subtype(arena.boolean(), arena.string()));
    }

    #[test]
    fn trivial_pairs_are_answered_without_a_cache_entry() {
        // Guards the reason the fast path exists: if these ever start landing in the
        // map again, the bypass has silently stopped doing its job, and nothing else
        // would notice because the answers stay correct either way.
        let arena = TypeArena::new();
        let mut cache = RelationCache::default();
        let mut queries = SemanticQueries::new(&arena, &mut cache);

        assert!(queries.is_subtype(arena.number(), arena.number()));
        assert!(queries.is_subtype(arena.error(), arena.string()));
        assert!(queries.is_subtype(arena.string(), arena.any()));
        assert!(cache.is_empty(), "trivial pairs must not be memoized");
    }

    #[test]
    fn resolving_a_declaration_discards_answers_computed_against_the_empty_one() {
        use crate::types::{ObjectType, PropertyEntry, Type};

        let mut arena = TypeArena::new();
        let declaration = arena.alloc_ref();
        let shape = |arena: &TypeArena| {
            Type::Object(ObjectType::new(vec![PropertyEntry {
                order: Default::default(),
                name: "value".into(),
                type_id: arena.number(),
                optional: false,
                is_method: false,
                modifiers: Default::default(),
            }]))
        };
        let target = {
            let ty = shape(&arena);
            arena.alloc(ty)
        };
        let mut cache = RelationCache::default();

        {
            let mut queries = SemanticQueries::new(&arena, &mut cache);
            assert!(!queries.is_subtype(declaration, target));
        }
        assert_eq!(cache.len(), 1);

        let filled = shape(&arena);
        let body = arena.alloc(filled);
        arena.resolve_ref(declaration, body);

        let mut queries = SemanticQueries::new(&arena, &mut cache);
        assert!(
            queries.is_subtype(declaration, target),
            "the answer from the empty declaration must not survive resolve_ref()"
        );
        assert_eq!(cache.len(), 1, "the old generation's entry was dropped");
    }

    #[test]
    fn stats_count_hits_and_misses_across_a_generation_reset() {
        let mut arena = TypeArena::new();
        let mut cache = RelationCache::default();
        let number = arena.number();
        let string = arena.string();

        {
            let mut queries = SemanticQueries::new(&arena, &mut cache);
            assert!(!queries.is_subtype(number, string));
            assert!(!queries.is_subtype(number, string));
        }
        let before = cache.stats();
        assert_eq!((before.relation_misses, before.relation_hits), (1, 1));

        arena.clear();
        let mut queries = SemanticQueries::new(&arena, &mut cache);
        assert!(!queries.is_subtype(number, string));
        let after = cache.stats();
        assert_eq!(after.relation_misses, 2, "counters keep accumulating");
        assert_eq!(after.relation_entries, 1);
    }

    #[test]
    fn non_trivial_pairs_still_populate_the_cache() {
        // The other half of the guard above: the bypass must stay narrow, otherwise
        // the cache would quietly stop caching the questions it exists for.
        let arena = TypeArena::new();
        let mut cache = RelationCache::default();
        let mut queries = SemanticQueries::new(&arena, &mut cache);

        assert!(!queries.is_subtype(arena.number(), arena.string()));
        assert_eq!(cache.len(), 1);
    }

    #[test]
    fn cache_does_not_populate_the_reverse_pair() {
        // Subtyping is not symmetric (see subtyping.rs: literal -> primitive
        // widening only goes one way). A cache keyed without direction would
        // silently make is_subtype(b, a) return whatever is_subtype(a, b)
        // returned. This must not happen.
        let mut arena = TypeArena::new();
        let mut cache = RelationCache::default();

        let five = arena.alloc(crate::types::Type::NumberLiteral(5.0));
        let number = arena.number();

        let mut queries = SemanticQueries::new(&arena, &mut cache);

        assert!(queries.is_subtype(five, number), "5 is a subtype of number");
        assert!(
            !queries.is_subtype(number, five),
            "number is not a subtype of the literal 5, even after caching the reverse pair"
        );
    }

    #[test]
    fn repeated_calls_across_many_pairs_stay_correct() {
        // Stress the cache with many distinct pairs, interleaved with repeats
        // of earlier pairs, checking every answer against a direct
        // (uncached) call every time. This is the property a cache must
        // never violate: memoizing must never change an answer, no matter
        // how many other entries have been inserted since, or in what order
        // pairs are revisited.
        let mut arena = TypeArena::new();
        let mut cache = RelationCache::default();

        let mut ids = vec![
            arena.number(),
            arena.string(),
            arena.boolean(),
            arena.unknown(),
            arena.any(),
            arena.never(),
        ];
        for i in 0..20 {
            ids.push(arena.alloc(crate::types::Type::NumberLiteral(i as f64)));
        }
        for i in 0..20 {
            ids.push(arena.alloc(crate::types::Type::StringLiteral(format!("s{i}"))));
        }

        let mut queries = SemanticQueries::new(&arena, &mut cache);

        // Round 1: every ordered pair, populating the cache.
        for &a in &ids {
            for &b in &ids {
                let cached = queries.is_subtype(a, b);
                let direct = subtyping::is_subtype(&arena, a, b);
                assert_eq!(cached, direct, "mismatch on first visit to ({a:?}, {b:?})");
            }
        }

        // Round 2: same pairs again, so every one is a cache hit.
        for &a in &ids {
            for &b in &ids {
                let cached = queries.is_subtype(a, b);
                let direct = subtyping::is_subtype(&arena, a, b);
                assert_eq!(
                    cached, direct,
                    "mismatch on cached revisit to ({a:?}, {b:?})"
                );
            }
        }
    }
}
