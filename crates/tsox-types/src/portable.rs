// Portable declarations (LLD 3.4, 3.5): a declaration's exported shape as owned data with
// no arena in it, and the walk that rebuilds one in another arena.
//
// Export: `export_decl` walks the declaration's body once, in a canonical order, and emits
// a node vector in which every node refers only to lower indices (children first). Equal
// types therefore serialize identically, so derived `Eq` on `PortableType` means
// something, and shared substructure appears once (a DAG, keyed by content hash).
//
// Import: `Importer` makes one pass over that vector, bottom up, with no recursion. A
// `DeclRef` becomes a `Ref` to a slot made for that key, not expanded in place, so a
// cycle ends where it closes. The importer fetches the declarations a body names until
// none is left pending, which is eager over what is reachable (LLD 3.5 sketched lazy
// expansion; `TypeArena::get` takes `&self` and cannot fetch).
//
// Amendments to LLD 3.4, recorded in 3.2.1: an `App` also carries its instantiated body,
// because rebuilding it would need substitution over a declaration that has no AST
// here; and names travel (a declaration's, a parameter's, a type parameter's) because
// messages print them, while the identity hash leaves parameter names out.

use std::rc::Rc;
use std::sync::Arc;

use crate::arena::{DeclSlot, TypeArena, TypeId};
use crate::fxhash::{FxHashMap, FxHashSet};
use crate::keys::{DeclKey, DeclKind, NodeHash, SigHash, StreamWriter, TypeParamKey};
use crate::stable_hash::Prim;
use crate::stable_walk::InferBinder;
use crate::stable_walk::{KeyResolver, StableHasher};
use crate::types::{
    ConditionalType, FileId, FunctionType, ObjectType, Param, PropertyEntry, Type, TypeParameterId,
};

/// For each member of an exported union (which is listed in canonical, hash order), where it
/// stood in the union as written. Equal and unhashed, like `DeclOrder`: it is for printing the
/// members the way the source did, and never part of what the union is.
#[cfg_attr(feature = "snapshot", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Debug, Default)]
pub struct WrittenOrder(pub Box<[u32]>);

impl PartialEq for WrittenOrder {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}
impl Eq for WrittenOrder {}
impl std::hash::Hash for WrittenOrder {
    fn hash<H: std::hash::Hasher>(&self, _: &mut H) {}
}

#[cfg_attr(feature = "snapshot", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub struct PProp {
    pub name: Box<str>,
    pub optional: bool,
    pub is_method: bool,
    pub modifiers: crate::types::PropModifiers,
    pub ty: u32,
    /// Where the member was written. Not part of the type's identity (equal and unhashed), so
    /// the export stays sorted by name; it is carried so the importer can list members the way
    /// the declaration did.
    pub order: crate::types::DeclOrder,
}

#[cfg_attr(feature = "snapshot", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub struct PTupleElement {
    pub optional: bool,
    pub rest: bool,
    pub ty: u32,
}

#[cfg_attr(feature = "snapshot", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub struct PParam {
    pub name: Option<Box<str>>,
    pub optional: bool,
    pub rest: bool,
    pub ty: u32,
}

// A node names its children by index into the same vector, always a lower index, so an
// importer rebuilds the type in one bottom-up pass with no recursion (see the header). A
// declaration appears by key (`DeclRef`, `App`), never by body; an `App` also carries its
// instantiated body, which is the amendment to LLD 3.4 the header records.
#[cfg_attr(feature = "snapshot", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub struct PFunctionTypeParam {
    pub key: TypeParamKey,
    pub name: Box<str>,
    pub constraint: Option<u32>,
    pub default: Option<u32>,
}

/// One `infer` binder of a conditional type: the key that names it everywhere the type is
/// used, its name, and its constraint (`infer U extends string`) as a node index.
#[cfg_attr(feature = "snapshot", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub struct PInferParam {
    pub key: TypeParamKey,
    pub name: Box<str>,
    pub constraint: Option<u32>,
}

#[cfg_attr(feature = "snapshot", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub enum PNode {
    Prim(Prim),
    StrLit(Box<str>),
    NumLit(u64),
    BoolLit(bool),
    Array(u32),
    Union(Box<[u32]>, WrittenOrder),
    Intersection(Box<[u32]>),
    Conditional {
        check: u32,
        extends: u32,
        true_type: u32,
        false_type: u32,
        distributive: bool,
        /// The binders the `extends` type declares with `infer`, in order. They are
        /// scoped to the pattern and the true branch; their references are `TypeParam`
        /// nodes carrying the same key.
        infer: Box<[PInferParam]>,
    },
    /// Elements in source order: position is the meaning of a tuple, so nothing is sorted.
    Tuple(Box<[PTupleElement]>),
    Object {
        props: Box<[PProp]>,
        flags: u8,
    },
    Function {
        params: Box<[PParam]>,
        ret: u32,
        is_untyped: bool,
        construct: bool,
        type_params: Box<[PFunctionTypeParam]>,
    },
    DeclRef {
        key: DeclKey,
        name: Box<str>,
    },
    App {
        key: DeclKey,
        name: Box<str>,
        args: Box<[u32]>,
        body: u32,
    },
    TypeParam {
        key: DeclKey,
        index: u32,
        name: Box<str>,
        bound: Option<u32>,
    },
    Keyof(u32),
    IndexedAccess(u32, u32),
    Template {
        texts: Box<[Box<str>]>,
        types: Box<[u32]>,
    },
    StringMapping(u8, u32),
    /// `{ [K in constraint as name_type]: value }`. The binder is named like an `infer`
    /// one: by a key scoped to this node, which its `TypeParam` references carry too.
    Mapped {
        key: TypeParamKey,
        name: Box<str>,
        constraint: u32,
        source: Option<u32>,
        name_type: Option<u32>,
        value: u32,
        optional: u8,
        readonly: u8,
    },
}

#[cfg_attr(feature = "snapshot", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub struct PortableType {
    pub nodes: Box<[PNode]>,
    pub root: u32,
}

#[cfg_attr(feature = "snapshot", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub struct PTypeParam {
    pub name: Box<str>,
    /// Index into the declaration's `body.nodes`.
    pub bound: Option<u32>,
    /// The `= Default` of the parameter, as an index into `body.nodes`. It travels with
    /// the declaration because an importer has no AST to read it from: without it a bare
    /// `Box` for `interface Box<T = string>` could not be told from a missing argument,
    /// and the number of required arguments would be unknown.
    pub default: Option<u32>,
}

#[cfg_attr(feature = "snapshot", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub struct PortableDecl {
    pub key: DeclKey,
    pub sig: SigHash,
    pub kind: DeclKind,
    pub name: Box<str>,
    pub type_params: Box<[PTypeParam]>,
    /// For an interface, the bases it was declared to extend. The body already holds their
    /// members as the declaring unit saw them; this is how a member a base gains in another
    /// unit is found through the interface.
    pub bases: Box<[PBase]>,
    pub body: PortableType,
}

/// One `extends Name<args>` of an interface.
#[cfg_attr(feature = "snapshot", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub struct PBase {
    pub name: Box<str>,
    /// The type arguments, as indices into the declaration's `body.nodes`.
    pub args: Box<[u32]>,
}

// -- export ---------------------------------------------------------------------------

pub struct TypeParamInput {
    pub id: TypeParameterId,
    pub name: String,
    pub bound: Option<TypeId>,
    pub default: Option<TypeId>,
}

pub struct DeclInput<'a> {
    pub key: DeclKey,
    pub name: &'a str,
    pub kind: DeclKind,
    pub body: TypeId,
    pub type_params: &'a [TypeParamInput],
    pub bases: &'a [(String, Vec<TypeId>)],
}

fn string_case_of(tag: u8) -> crate::types::StringCase {
    use crate::types::StringCase::*;
    match tag {
        0 => Upper,
        1 => Lower,
        2 => Capitalize,
        _ => Uncapitalize,
    }
}

fn mapped_modifier_of(tag: u8) -> crate::types::MappedModifier {
    use crate::types::MappedModifier::*;
    match tag {
        0 => Keep,
        1 => Add,
        _ => Remove,
    }
}

fn prim_of(ty: &Type) -> Option<Prim> {
    Some(match ty {
        Type::Number => Prim::Number,
        Type::String => Prim::String,
        Type::Boolean => Prim::Boolean,
        Type::BigInt => Prim::BigInt,
        Type::Null => Prim::Null,
        Type::Undefined => Prim::Undefined,
        Type::Any => Prim::Any,
        Type::Unknown => Prim::Unknown,
        Type::Never => Prim::Never,
        Type::Void => Prim::Void,
        Type::NonPrimitive => Prim::NonPrimitive,
        Type::Error => Prim::Error,
        _ => return None,
    })
}

struct Exporter<'a, R: KeyResolver> {
    arena: &'a TypeArena,
    resolver: &'a R,
    // Orders unions: by identity hash, which parameter names do not touch.
    ident: StableHasher<'a, R>,
    // De-duplicates nodes: names included, so two functions that differ only in
    // parameter names stay two nodes.
    full: StableHasher<'a, R>,
    nodes: Vec<PNode>,
    memo: FxHashMap<u128, u32>,
    // The declaration being written out.
    own: Option<DeclKey>,
    // An interface keeps its other members when one cannot be written out: that member is
    // exported as `any`, as the resolver does. Dropping the whole interface would silence every
    // read of it (a library's `Promise` lost `then` and `catch` that way).
    any_members: bool,
}

impl<'a, R: KeyResolver> Exporter<'a, R> {
    fn all(&mut self, ids: &[TypeId]) -> Option<Box<[u32]>> {
        let mut out = Vec::with_capacity(ids.len());
        for &id in ids {
            out.push(self.emit(id)?);
        }
        Some(out.into())
    }

    // Recursion depth is the nesting of one declaration's body: Ref, App and generic
    // parameters stop the walk, so it does not follow a declaration into its members.
    fn emit(&mut self, id: TypeId) -> Option<u32> {
        if crate::stack_guard::exhausted() {
            crate::stack_guard::note_cut(crate::stack_guard::CutReason::StackExhausted);
            return None;
        }
        let ty = self.arena.raw(id).clone();
        // An alias is transparent for identity, so it is transparent here too; the
        // importer puts the name back from the declaration's kind.
        if let Type::Named(_, inner) = &ty {
            return self.emit(*inner);
        }
        let key = self.full.hash(id)?.as_u128();
        if let Some(&at) = self.memo.get(&key) {
            return Some(at);
        }
        let node = match &ty {
            Type::StringLiteral(s) => PNode::StrLit(s.as_str().into()),
            Type::NumberLiteral(n) => PNode::NumLit(n.to_bits()),
            Type::BooleanLiteral(b) => PNode::BoolLit(*b),
            Type::Array(el) => PNode::Array(self.emit(*el)?),
            Type::Union(members) => {
                let mut ordered: Vec<(u128, usize, TypeId)> = Vec::with_capacity(members.len());
                for (written, &m) in members.iter().enumerate() {
                    ordered.push((self.ident.hash(m)?.as_u128(), written, m));
                }
                ordered.sort_by_key(|(h, _, _)| *h);
                let written: Box<[u32]> = ordered.iter().map(|(_, at, _)| *at as u32).collect();
                let ids: Vec<TypeId> = ordered.into_iter().map(|(_, _, m)| m).collect();
                PNode::Union(self.all(&ids)?, WrittenOrder(written))
            }
            Type::Intersection(members) => PNode::Intersection(self.all(members)?),
            Type::Conditional(conditional) => {
                let mut infer = Vec::with_capacity(conditional.infer_params.len());
                for id in &conditional.infer_params {
                    // A binder with no key or no recorded name is one this export cannot
                    // describe: unsupported, which makes the unit incomplete and never wrong.
                    let key = self.resolver.type_param_key(*id)?;
                    let binder = self.resolver.infer_binder(*id)?;
                    let constraint = match binder.bound {
                        Some(bound) => Some(self.emit(bound)?),
                        None => None,
                    };
                    infer.push(PInferParam {
                        key,
                        name: binder.name.as_str().into(),
                        constraint,
                    });
                }
                PNode::Conditional {
                    check: self.emit(conditional.check_type)?,
                    extends: self.emit(conditional.extends_type)?,
                    true_type: self.emit(conditional.true_type)?,
                    false_type: self.emit(conditional.false_type)?,
                    distributive: conditional.distributive_param.is_some(),
                    infer: infer.into(),
                }
            }
            Type::Keyof(t) => PNode::Keyof(self.emit(*t)?),
            Type::IndexedAccess(object, index) => {
                PNode::IndexedAccess(self.emit(*object)?, self.emit(*index)?)
            }
            Type::Template(template) => PNode::Template {
                texts: template.texts.iter().map(|t| t.as_str().into()).collect(),
                types: self.all(&template.types)?,
            },
            Type::StringMapping(case, t) => PNode::StringMapping(*case as u8, self.emit(*t)?),
            Type::Mapped(m) => {
                let key = self.resolver.type_param_key(m.key)?;
                let binder = self.resolver.infer_binder(m.key)?;
                PNode::Mapped {
                    key,
                    name: binder.name.as_str().into(),
                    constraint: self.emit(m.constraint)?,
                    source: match m.source {
                        Some(t) => Some(self.emit(t)?),
                        None => None,
                    },
                    name_type: match m.name_type {
                        Some(t) => Some(self.emit(t)?),
                        None => None,
                    },
                    value: self.emit(m.value)?,
                    optional: m.optional as u8,
                    readonly: m.readonly as u8,
                }
            }
            Type::Tuple(elements) => {
                let mut out = Vec::with_capacity(elements.len());
                for e in elements {
                    out.push(PTupleElement {
                        optional: e.optional,
                        rest: e.rest,
                        ty: self.emit(e.type_id)?,
                    });
                }
                PNode::Tuple(out.into())
            }
            Type::Object(object) => {
                // Every field of an object is named here, so a field added to `ObjectType`
                // does not compile until this encoding says what it does with it (an index
                // signature was once dropped here without a word).
                let ObjectType {
                    properties: _,
                    string_index: _,
                    number_index: _,
                } = object;
                let mut props: Vec<PProp> = Vec::with_capacity(object.properties.len());
                for p in object.properties.iter() {
                    props.push(PProp {
                        name: (&*p.name).into(),
                        optional: p.optional,
                        is_method: p.is_method,
                        modifiers: p.modifiers.clone(),
                        ty: match self.emit(p.type_id) {
                            Some(ty) => ty,
                            None if self.any_members => self.emit(self.arena.any())?,
                            None => return None,
                        },
                        order: p.order,
                    });
                }
                // An index signature travels as a member named `[string]key` or `[number]key`, with
                // the signature's `readonly` in its modifiers: such a name cannot be written as a
                // plain identifier, and the rest of the encoding (sort, hash, children) already
                // covers members.
                for (kind, index) in [
                    ("string", &object.string_index),
                    ("number", &object.number_index),
                ] {
                    if let Some(index) = index {
                        props.push(PProp {
                            name: format!("[{kind}]{}", index.key_name).into(),
                            optional: false,
                            is_method: false,
                            modifiers: crate::types::PropModifiers {
                                readonly: index.readonly,
                                ..Default::default()
                            },
                            ty: self.emit(index.value)?,
                            order: Default::default(),
                        });
                    }
                }
                props.sort_by(|a, b| a.name.as_bytes().cmp(b.name.as_bytes()));
                PNode::Object {
                    props: props.into(),
                    flags: 0,
                }
            }
            Type::Function(f) => {
                let mut params = Vec::with_capacity(f.params.len());
                for p in &f.params {
                    params.push(PParam {
                        name: p.name.as_deref().map(Into::into),
                        optional: p.optional,
                        rest: p.rest,
                        ty: self.emit(p.type_id)?,
                    });
                }
                let ret = self.emit(f.return_type)?;
                let mut type_params = Vec::with_capacity(f.type_params.len());
                for parameter in &f.type_params {
                    let key = self.resolver.type_param_key(parameter.id)?;
                    let constraint = match parameter.constraint {
                        Some(id) => Some(self.emit(id)?),
                        None => None,
                    };
                    let default = match parameter.default {
                        Some(id) => Some(self.emit(id)?),
                        None => None,
                    };
                    type_params.push(PFunctionTypeParam {
                        key,
                        name: parameter.name.as_str().into(),
                        constraint,
                        default,
                    });
                }
                PNode::Function {
                    params: params.into(),
                    ret,
                    is_untyped: f.is_untyped,
                    construct: f.construct,
                    type_params: type_params.into(),
                }
            }
            Type::GenericParameter(param, name, bound) => {
                let k = self.resolver.type_param_key(*param)?;
                // An `infer` binder is held as several nodes that hash alike (the one made
                // before its constraint was read, and the constrained one), so the first
                // one exported stands for all of them: it must carry the constraint.
                let bound = match self.resolver.infer_binder(*param) {
                    Some(binder) => binder.bound,
                    None => *bound,
                };
                let bound = match bound {
                    Some(b) => Some(self.emit(b)?),
                    None => None,
                };
                PNode::TypeParam {
                    key: k.owner,
                    index: k.index,
                    name: name.as_str().into(),
                    bound,
                }
            }
            Type::Ref(slot)
                if self.resolver.decl_key(*slot).is_none()
                    && self.arena.prelude_alias_key(*slot).is_some()
                    && self.arena.resolved_slot_body(*slot).is_none() =>
            {
                PNode::Prim(Prim::Any)
            }
            Type::Ref(slot) if self.resolver.decl_key(*slot).is_none() => {
                // No key to name it by: write out what it stands for, ending a cycle at `any`.
                let body = self.arena.resolved_slot_body(*slot)?;
                if !self.full.unroll(*slot) {
                    PNode::Prim(Prim::Any)
                } else {
                    self.ident.unroll(*slot);
                    let at = self.emit(body);
                    self.ident.roll_back();
                    self.full.roll_back();
                    return at;
                }
            }
            Type::Ref(slot) => PNode::DeclRef {
                key: self.resolver.decl_key(*slot)?,
                name: self.resolver.decl_name(*slot)?.into(),
            },
            Type::App(slot, _, _)
                if self.resolver.decl_key(*slot).is_none()
                    && let Some(origin) = self.arena.recursive_app_origin(*slot)
                    && self.own.is_some()
                    && self.resolver.decl_key(origin) == self.own =>
            {
                PNode::DeclRef {
                    key: self.resolver.decl_key(origin)?,
                    name: self.resolver.decl_name(origin)?.into(),
                }
            }
            Type::App(slot, args, body) => {
                let (key, name) = match self.resolver.decl_key(*slot) {
                    Some(key) => (key, self.resolver.decl_name(*slot)?),
                    None => {
                        let (key, name) = self.arena.prelude_alias_key(*slot)?;
                        (key, name.to_string())
                    }
                };
                let args = self.all(args)?;
                // The body of an application made inside its own declaration is a reference
                // still waiting for that declaration's body: it has no key. It stands for
                // the declaration, which the reader applies the arguments to again.
                let body = match self.arena.raw(*body) {
                    Type::Ref(waiting)
                        if self.resolver.decl_key(*waiting).is_none()
                            && let Some(origin) = self
                                .arena
                                .app_origin(*slot)
                                .or_else(|| self.arena.recursive_app_origin(*slot)) =>
                    {
                        let node = PNode::DeclRef {
                            key: self.resolver.decl_key(origin)?,
                            name: self.resolver.decl_name(origin)?.into(),
                        };
                        let at = self.nodes.len() as u32;
                        self.nodes.push(node);
                        at
                    }
                    _ => self.emit(*body)?,
                };
                PNode::App {
                    key,
                    name: name.into(),
                    args,
                    body,
                }
            }
            other => match prim_of(other) {
                Some(prim) => PNode::Prim(prim),
                None => {
                    tracing::debug!(target: "tsox::export", "cannot write the type {}", format!("{other:?}").chars().take(100).collect::<String>());
                    return None;
                }
            },
        };
        let at = self.nodes.len() as u32;
        self.nodes.push(node);
        self.memo.insert(key, at);
        Some(at)
    }
}

/// The signature hash (LLD 3.3): the declaration's own shape, with every other
/// declaration appearing by key only. Type parameter bounds and defaults are part of it
/// (a default changes what a bare reference means, so a dependent must see the edit); a
/// name is not, because it is already in the `DeclKey`.
fn sig_hash(
    kind: DeclKind,
    bounds: &[Option<NodeHash>],
    defaults: &[Option<NodeHash>],
    body: NodeHash,
    bases: u128,
) -> SigHash {
    let mut w = StreamWriter::new();
    w.u8(0x5A).u8(kind as u8).u32(bounds.len() as u32);
    for b in bounds {
        match b {
            Some(h) => w.u8(1).raw128(h.as_u128()),
            None => w.u8(0),
        };
    }
    for d in defaults {
        match d {
            Some(h) => w.u8(1).raw128(h.as_u128()),
            None => w.u8(0),
        };
    }
    w.raw128(body.as_u128());
    w.raw128(bases);
    SigHash::from_u128(w.finish())
}

/// Binder keys live under a child of the declaration, apart from the children that generic
/// function types use (`DeclKey::child(0..)`), so the two cannot meet.
const INFER_SCOPE_BASE: u32 = 1 << 20;

struct ScannedBinder {
    key: TypeParamKey,
    binder: InferBinder,
}

/// Every `infer` binder reachable from `roots`, keyed by where it is declared: the
/// declaration, which conditional it belongs to (counted in the order the walk meets them,
/// which depends on the type's shape and never on the file's spans), and its position in
/// that conditional's list. Two scopes that both say `infer U` are two keys. The walk stops
/// at a declaration, like `emit` does.
fn scan_infer_binders(
    arena: &TypeArena,
    roots: &[TypeId],
    owner: DeclKey,
) -> FxHashMap<TypeParameterId, ScannedBinder> {
    // Pre-order, each node once, with a stack so nesting depth costs no recursion.
    let mut order: Vec<TypeId> = Vec::new();
    let mut seen: FxHashMap<TypeId, ()> = FxHashMap::default();
    let mut stack: Vec<TypeId> = roots.iter().rev().copied().collect();
    while let Some(id) = stack.pop() {
        if seen.insert(id, ()).is_some() {
            continue;
        }
        order.push(id);
        let mut children: Vec<TypeId> = Vec::new();
        match arena.raw(id) {
            Type::Array(element) => children.push(*element),
            Type::Union(members) | Type::Intersection(members) => children.extend(members),
            Type::Conditional(c) => {
                children.extend([c.check_type, c.extends_type, c.true_type, c.false_type])
            }
            Type::Tuple(elements) => children.extend(elements.iter().map(|e| e.type_id)),
            Type::Object(object) => {
                children.extend(object.properties.iter().map(|p| p.type_id));
                children.extend(object.string_index.iter().map(|i| i.value));
                children.extend(object.number_index.iter().map(|i| i.value));
            }
            Type::Function(f) => {
                children.extend(f.params.iter().map(|p| p.type_id));
                children.push(f.return_type);
                for parameter in &f.type_params {
                    children.extend(parameter.constraint);
                    children.extend(parameter.default);
                }
            }
            Type::GenericParameter(_, _, bound) => children.extend(*bound),
            Type::App(_, args, body) => {
                children.extend(args);
                children.push(*body);
            }
            Type::Named(_, inner) => children.push(*inner),
            Type::Keyof(t) | Type::StringMapping(_, t) => children.push(*t),
            Type::IndexedAccess(a, b) => children.extend([*a, *b]),
            Type::Template(t) => children.extend(&t.types),
            Type::Mapped(m) => {
                children.push(m.constraint);
                children.extend(m.source);
                children.extend(m.name_type);
                children.push(m.value);
            }
            _ => {}
        }
        stack.extend(children.into_iter().rev());
    }

    let mut found: FxHashMap<TypeParameterId, ScannedBinder> = FxHashMap::default();
    let mut ordinal = 0u32;
    for &id in &order {
        if let Type::Mapped(m) = arena.raw(id) {
            let scope = owner.child(INFER_SCOPE_BASE + ordinal);
            ordinal += 1;
            found.entry(m.key).or_insert_with(|| ScannedBinder {
                key: TypeParamKey {
                    owner: scope,
                    index: 0,
                },
                binder: InferBinder {
                    name: String::new(),
                    bound: None,
                },
            });
            continue;
        }
        if let Type::Conditional(c) = arena.raw(id) {
            if c.infer_params.is_empty() {
                continue;
            }
            let scope = owner.child(INFER_SCOPE_BASE + ordinal);
            ordinal += 1;
            for (index, binder) in c.infer_params.iter().enumerate() {
                found.entry(*binder).or_insert_with(|| ScannedBinder {
                    key: TypeParamKey {
                        owner: scope,
                        index: index as u32,
                    },
                    binder: InferBinder {
                        name: String::new(),
                        bound: None,
                    },
                });
            }
        }
    }
    if tracing::enabled!(target: "tsox::export", tracing::Level::DEBUG) {
        for &id in &order {
            if let Type::Conditional(c) = arena.raw(id) {
                tracing::debug!(target: "tsox::export", infer = ?c.infer_params, "scanned conditional");
            }
        }
    }
    // The name and the constraint come from the binder's own nodes; prefer one that has a
    // constraint, since the node made before the constraint was read does not.
    for &id in &order {
        if let Type::GenericParameter(binder, name, bound) = arena.raw(id)
            && let Some(entry) = found.get_mut(binder)
        {
            if entry.binder.name.is_empty() {
                entry.binder.name = name.clone();
            }
            if entry.binder.bound.is_none() {
                entry.binder.bound = *bound;
            }
        }
    }
    found
}

/// The resolver the export really uses: the unit's own, plus the keys of `infer` binders,
/// which the unit has no reason to know until a declaration is exported.
struct InferScoped<'r, R: KeyResolver> {
    arena: &'r TypeArena,
    inner: &'r R,
    binders: FxHashMap<TypeParameterId, ScannedBinder>,
}

impl<'r, R: KeyResolver> InferScoped<'r, R> {
    fn new(
        arena: &'r TypeArena,
        inner: &'r R,
        binders: FxHashMap<TypeParameterId, ScannedBinder>,
    ) -> Self {
        Self {
            arena,
            inner,
            binders,
        }
    }
}

impl<R: KeyResolver> InferScoped<'_, R> {
    fn origin_of(&self, slot: DeclSlot) -> Option<DeclSlot> {
        self.arena
            .app_origin(slot)
            .or_else(|| self.arena.recursive_app_origin(slot))
    }
}

impl<R: KeyResolver> KeyResolver for InferScoped<'_, R> {
    // An application has a slot of its own that no key is registered under; it is the
    // declaration it applies that has one, so ask for that.
    // A changed-argument reference made while its generic declaration was still being read
    // (`HTMLCollectionOf<Element>` inside `Element`) is an application of that declaration
    // too, and says so through `recursive_app_origin`.
    fn decl_key(&self, slot: DeclSlot) -> Option<DeclKey> {
        let origin = self.origin_of(slot);
        self.inner
            .decl_key(slot)
            .or_else(|| origin.and_then(|origin| self.inner.decl_key(origin)))
            .or_else(|| self.arena.imported_key(slot).map(|(key, _)| *key))
            .or_else(|| {
                origin
                    .and_then(|o| self.arena.imported_key(o))
                    .map(|(key, _)| *key)
            })
    }
    fn decl_name(&self, slot: DeclSlot) -> Option<String> {
        let origin = self.origin_of(slot);
        self.inner
            .decl_name(slot)
            .or_else(|| origin.and_then(|origin| self.inner.decl_name(origin)))
            .or_else(|| self.arena.imported_key(slot).map(|(_, name)| name.clone()))
            .or_else(|| {
                origin
                    .and_then(|o| self.arena.imported_key(o))
                    .map(|(_, name)| name.clone())
            })
    }
    fn type_param_key(&self, id: TypeParameterId) -> Option<TypeParamKey> {
        self.inner
            .type_param_key(id)
            .or_else(|| self.binders.get(&id).map(|b| b.key))
    }
    fn infer_binder(&self, id: TypeParameterId) -> Option<InferBinder> {
        self.binders.get(&id).map(|b| b.binder.clone())
    }
}

/// None when the body mentions something with no stable key yet. The caller reports the
/// export as unsupported, which makes the unit incomplete and never makes it wrong.
/// Runs `f` with the resolver `export_decl` hashes through (the unit's keys plus the keys of
/// the declaration's `infer` binders), so a diagnosis sees what the export saw.
pub fn with_export_scope<R: KeyResolver, T>(
    arena: &TypeArena,
    resolver: &R,
    input: &DeclInput<'_>,
    f: impl FnOnce(&dyn KeyResolver, Option<DeclKey>) -> T,
) -> T {
    let mut roots = vec![input.body];
    for tp in input.type_params {
        roots.extend(tp.bound);
        roots.extend(tp.default);
    }
    let scoped = InferScoped::new(
        arena,
        resolver,
        scan_infer_binders(arena, &roots, input.key),
    );
    let own =
        (is_typed_array(input.name) || input.kind == DeclKind::Interface).then_some(input.key);
    f(&scoped, own)
}

pub fn export_decl<R: KeyResolver>(
    arena: &TypeArena,
    resolver: &R,
    input: &DeclInput<'_>,
) -> Option<PortableDecl> {
    // Give every `infer` binder in the declaration a key before anything is hashed.
    let mut roots = vec![input.body];
    for tp in input.type_params {
        roots.extend(tp.bound);
        roots.extend(tp.default);
    }
    let scoped = InferScoped::new(
        arena,
        resolver,
        scan_infer_binders(arena, &roots, input.key),
    );
    let resolver = &scoped;
    // Only the library's typed arrays name themselves with other arguments inside their own
    // body (`slice(): Uint8Array<ArrayBuffer>`) and need the cut below; for any other
    // declaration such a part stays unrepresentable, as the other parts of its interface expect.
    let own =
        (is_typed_array(input.name) || input.kind == DeclKind::Interface).then_some(input.key);
    let mut ident = StableHasher::new(arena, resolver);
    if let Some(own) = own {
        ident = ident.for_declaration(own);
    }
    let body_hash = ident.hash(input.body)?;
    let mut bound_hashes = Vec::with_capacity(input.type_params.len());
    let mut default_hashes = Vec::with_capacity(input.type_params.len());
    for tp in input.type_params {
        bound_hashes.push(match tp.bound {
            Some(b) => Some(ident.hash(b)?),
            None => None,
        });
        default_hashes.push(match tp.default {
            Some(d) => Some(ident.hash(d)?),
            None => None,
        });
    }

    let mut ex = Exporter {
        arena,
        resolver,
        any_members: matches!(input.kind, DeclKind::Interface),
        ident,
        full: match own {
            Some(own) => StableHasher::with_names(arena, resolver).for_declaration(own),
            None => StableHasher::with_names(arena, resolver),
        },
        own,
        nodes: Vec::new(),
        memo: FxHashMap::default(),
    };
    let root = ex.emit(input.body)?;
    let mut type_params = Vec::with_capacity(input.type_params.len());
    for tp in input.type_params {
        let bound = match tp.bound {
            Some(b) => Some(ex.emit(b)?),
            None => None,
        };
        let default = match tp.default {
            Some(d) => Some(ex.emit(d)?),
            None => None,
        };
        type_params.push(PTypeParam {
            name: tp.name.as_str().into(),
            bound,
            default,
        });
    }
    // A base whose arguments cannot be written is left out: the body is complete without it.
    let mut bases: Vec<PBase> = Vec::new();
    let mut bases_hash = StreamWriter::new();
    for (name, arguments) in input.bases {
        let hashes: Option<Vec<NodeHash>> = arguments.iter().map(|&a| ex.ident.hash(a)).collect();
        let Some(hashes) = hashes else { continue };
        let args: Option<Vec<u32>> = arguments.iter().map(|&a| ex.emit(a)).collect();
        let Some(args) = args else { continue };
        bases_hash.str(name).u32(hashes.len() as u32);
        for hash in hashes {
            bases_hash.raw128(hash.as_u128());
        }
        bases.push(PBase {
            name: name.as_str().into(),
            args: args.into(),
        });
    }
    Some(PortableDecl {
        key: input.key,
        sig: sig_hash(
            input.kind,
            &bound_hashes,
            &default_hashes,
            body_hash,
            bases_hash.finish(),
        ),
        kind: input.kind,
        name: input.name.into(),
        type_params: type_params.into(),
        bases: bases.into(),
        body: PortableType {
            nodes: ex.nodes.into(),
            root,
        },
    })
}

// -- import ---------------------------------------------------------------------------

/// One type parameter of an imported generic declaration, in this arena's terms. An imported
/// generic has no AST to read its parameter list from, so arity, defaults, bound checks and
/// the `Pair<A, B>` display all read this one record instead of re-deriving it.
#[derive(Clone, Debug)]
pub struct ImportedParam {
    pub id: TypeParameterId,
    pub name: String,
    /// The GenericParameter node; its bound is the parameter's `extends`.
    pub node: TypeId,
    pub default: Option<TypeId>,
}

pub trait DeclProvider {
    /// The declaration for `key`. A real provider records a dependency edge here
    /// (LLD 6.2) so a unit depends on exactly the declarations it read.
    fn decl(&self, key: DeclKey) -> Option<Arc<PortableDecl>>;
}

/// What a unit may import from: the declarations of the files it depends on, and which
/// of them a module exports under a name. The driver implements it from the dependency
/// units' outputs (LLD 6.2); a test implements it over a few `UnitOutput`s.
/// The verdict a checked function is known to have, as another file sees it.
#[cfg_attr(feature = "snapshot", derive(serde::Serialize, serde::Deserialize))]
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum EffectVerdict {
    Effectful,
    Unknown,
    NoKnownEffects,
}

/// One known effect, by a stable name. The names are part of the cache format: a new effect gets
/// a new code, and an existing code keeps its meaning.
#[cfg_attr(feature = "snapshot", derive(serde::Serialize, serde::Deserialize))]
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum EffectCode {
    FileRead,
    FileWrite,
    ConsoleOutput,
    Network,
    MayThrow,
    AlwaysThrows,
    NeverReturns,
    AsyncExecution,
}

/// What a checked function is known to do, as another file sees it.
#[cfg_attr(feature = "snapshot", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExportEffects {
    pub verdict: EffectVerdict,
    pub effects: Vec<EffectCode>,
    pub unknown_calls: usize,
}

pub trait ImportSource: DeclProvider {
    /// The declarations the module that `specifier` names, as written in the importing
    /// file, exports under `name`. More than one when the name is both a type and a
    /// value. Empty when the specifier names no module of the project or the module has
    /// no such export, which leaves the imported name unknown rather than wrong.
    fn export_keys(&self, specifier: &str, name: &str) -> Vec<DeclKey>;

    /// What is known about the module a specifier names, so an import can tell a typo
    /// from an export this checker cannot read yet. The default knows nothing, which
    /// reports nothing.
    /// The file `specifier` resolves to, when one file answers it.
    fn resolved_path(&self, _specifier: &str) -> Option<String> {
        None
    }

    fn module_exports(&self, _specifier: &str) -> ModuleExports {
        ModuleExports::Unknown
    }

    /// What the declaration `key` is known to do. The default knows nothing, which leaves a
    /// call to it unclassified.
    fn export_effects(&self, _key: DeclKey) -> Option<ExportEffects> {
        None
    }

    /// Every name the module behind `specifier` exports, with the declaration under each,
    /// for `export * from`. `default` is not among them, since a star re-export never
    /// carries it. Empty when the module is unknown; `module_exports` says whether what
    /// is returned is the whole list.
    fn export_all(&self, _specifier: &str) -> Vec<(String, DeclKey)> {
        Vec::new()
    }

    /// The names of the module behind `specifier` that start with `prefix`, with the
    /// declaration under each, in the order `export_all` gives them. A reader that wants the
    /// members of one namespace asks for them here, so a driver can tell it did not read the
    /// rest of the list. The default filters `export_all`.
    fn export_prefixed(&self, specifier: &str, prefix: &str) -> Vec<(String, DeclKey)> {
        self.export_all(specifier)
            .into_iter()
            .filter(|(name, _)| name.starts_with(prefix))
            .collect()
    }

    /// Global UMD namespace aliases declared by the project's modules, together with
    /// their public members and (for `export =`) the module's whole exported value.
    /// Implementations return an owned snapshot so an importing unit never borrows project
    /// graph storage while it is mutating its own arena.
    fn global_namespaces(&self) -> Vec<GlobalNamespace> {
        Vec::new()
    }

    /// The project's global declarations of `name`: top-level declarations of script files
    /// and members of `declare global { }` blocks, in a fixed order that does not depend on
    /// which file was read first. Empty when no file declares the name. A name declared
    /// several times (an interface in two files) returns every declaration, for merging.
    fn global_decls(&self, _name: &str) -> Vec<DeclKey> {
        Vec::new()
    }

    /// Whether the importing project has an attached tsconfig whose standard-library
    /// selection is authoritative. When false, callers may retain the checker's historical
    /// built-in-name fallback for standalone and comparison-harness checks. When true,
    /// names such as `Array` and `Promise` must be backed by declarations actually selected
    /// into this project's graph (including an explicit empty `lib` list or `noLib`).
    fn requires_registered_global_types(&self) -> bool {
        false
    }

    /// Whether configured project library declarations are authoritative for global values.
    /// When true, the checker must not silently treat a runtime global as `any` merely
    /// because its spelling appears in the legacy ambient-global fallback list. The value
    /// must be provided by a declaration in the selected project library set.
    fn requires_registered_global_values(&self) -> bool {
        false
    }

    /// Whether the project declares `name` globally but its declaration could not be carried
    /// over (see `IncompleteReason::UnrepresentableDeclaration`). The name exists, so a use of
    /// it is not a missing name, but nothing is known about its type.
    /// Whether a script file should build portable declarations for its global names. A
    /// project that has not yet seen a use of any of them says no, and the script lists only
    /// its names; building a declaration for every top-level item of every script is the
    /// cost, and most scripts' names are never used by another file.
    fn collect_global_decls(&self) -> bool {
        true
    }

    /// What is known of the global `name` when the project declares it but part of it could not
    /// be carried over; `None` when nothing was lost. The name exists, so a use of it is not a
    /// missing name, but its type is not known.
    fn global_lost(&self, _name: &str) -> Option<LostGlobal> {
        None
    }

    /// Whether part of the global `name` could not be carried over (see `global_lost`).
    fn global_name_unmodelled(&self, name: &str) -> bool {
        self.global_lost(name).is_some()
    }

    /// The qualified names (`NS.I`) of what a global namespace `root` holds, sorted.
    fn global_members(&self, _root: &str) -> Vec<String> {
        Vec::new()
    }

    /// True when the configured libraries do not declare `Disposable`, which `using` needs.
    fn lacks_disposable_types(&self) -> bool {
        false
    }

    /// Every global that has a value, sorted: what a misspelled name may have meant.
    /// The standard library's `var` declaration of a global, if it has one.
    fn lib_var_decl(&self, _name: &str) -> Option<DeclKey> {
        None
    }
    fn global_value_names(&self) -> Vec<String> {
        Vec::new()
    }

    /// True when `name` is a global declared `const`, which an assignment cannot write to.
    fn global_name_is_const(&self, _name: &str) -> bool {
        false
    }
}

/// A global name the project declares but whose declaration could not be carried over.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct LostGlobal {
    /// Every lost declaration is a type (an interface or an alias), so the name has no runtime
    /// value and a use of it as a value is an error, not an unknown.
    pub type_only: bool,
    /// The type parameters (name, has a default) of a generic name, so a reference to it can
    /// still be checked for its number of type arguments.
    pub generics: Option<Vec<(String, bool)>>,
}

/// The UMD global binding contributed by one or more project exports.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GlobalNamespace {
    pub name: String,
    pub members: Vec<(String, DeclKey)>,
    /// The value assigned by `export =`, if present. This can be callable, not merely an
    /// object namespace (for example a CommonJS function exposed as a UMD global).
    pub export_assignment: Option<DeclKey>,
}

/// What an importing unit knows about the module behind a specifier.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModuleExports {
    /// The project's resolution found no file for the specifier.
    Unresolved,
    /// A file exists, but its exports were not read (not checked, failed, or no key).
    Unknown,
    /// A file was checked. `complete` says whether the export list is the whole list;
    /// a name missing from an incomplete list may be one that was left out.
    Known { complete: bool },
}

/// Rebuilds portable declarations in one arena. One per unit run: it remembers which slot
/// stands for which key, so two uses of an imported declaration share one id, and it is
/// the `KeyResolver` for anything imported, so a re-export can be exported again.
#[derive(Default)]
pub struct Importer {
    refs: FxHashMap<DeclKey, TypeId>,
    slot_keys: FxHashMap<DeclSlot, (DeclKey, String)>,
    name_slots: FxHashMap<DeclKey, DeclSlot>,
    owners: FxHashMap<DeclKey, u32>,
    tparams: FxHashMap<TypeParameterId, TypeParamKey>,
    tparam_ids: FxHashMap<TypeParamKey, TypeParameterId>,
    pending: Vec<(TypeId, Arc<PortableDecl>)>,
    // The parts of a generic interface declared in several files, once they are merged: the
    // merged shape and the parameters it is written in. An application of any part is
    // an application of the whole.
    merged_generics: FxHashMap<DeclKey, (TypeId, Vec<TypeParameterId>)>,
    // Aliases whose body is being read: one that applies itself is not read again from inside.
    importing: FxHashSet<DeclKey>,
}

impl KeyResolver for Importer {
    fn decl_key(&self, slot: DeclSlot) -> Option<DeclKey> {
        self.slot_keys.get(&slot).map(|(k, _)| *k)
    }
    fn decl_name(&self, slot: DeclSlot) -> Option<String> {
        self.slot_keys.get(&slot).map(|(_, n)| n.clone())
    }
    fn type_param_key(&self, id: TypeParameterId) -> Option<TypeParamKey> {
        self.tparams.get(&id).copied()
    }
}

impl Importer {
    /// Records that the declarations in `parts` are one generic interface, `merged`, written
    /// in `params`.
    pub fn set_merged_generic(
        &mut self,
        parts: impl IntoIterator<Item = DeclKey>,
        merged: TypeId,
        params: Vec<TypeParameterId>,
    ) {
        for part in parts {
            self.merged_generics.insert(part, (merged, params.clone()));
        }
    }

    pub fn new() -> Self {
        Self::default()
    }

    /// The local type of the declaration under `key`: a `Ref` for an interface or a
    /// class, the alias's body under its name for an alias, the body itself for a
    /// function or a variable. None for a kind that is not portable yet (a
    /// namespace; an enum has two types and comes through `import_enum`) or a key the provider does not have.
    pub fn import_decl(
        &mut self,
        arena: &mut TypeArena,
        provider: &dyn DeclProvider,
        key: DeclKey,
    ) -> Option<TypeId> {
        let decl = provider.decl(key)?;
        let ty = match decl.kind {
            DeclKind::Interface | DeclKind::Class => self.ref_for(arena, provider, key)?,
            DeclKind::Alias => {
                if !self.importing.insert(key) {
                    return None;
                }
                let body = self.body(arena, provider, &decl);
                self.importing.remove(&key);
                if decl.type_params.is_empty() {
                    let slot = self.name_slot(arena, key, &decl.name);
                    arena.alloc_named(slot, body)
                } else {
                    // A generic alias is left unnamed, as the checker leaves it
                    // (namespace::resolve): its body still holds bare type
                    // parameters, and each instantiation names itself. The body is
                    // registered against the declaration's slot, so an application of
                    // it can be traced back to this key when it is exported again.
                    let slot = self.name_slot(arena, key, &decl.name);
                    arena.set_body_origin(body, slot);
                    body
                }
            }
            DeclKind::Function | DeclKind::Var => self.body(arena, provider, &decl),
            DeclKind::Enum | DeclKind::Namespace => return None,
        };
        self.drain(arena, provider);
        Some(ty)
    }

    /// The type position and the value position of the enum under `key`, rebuilt from the
    /// member literals the declaration carries. None for any other kind, or a key the
    /// provider does not have.
    pub fn import_enum(
        &mut self,
        arena: &mut TypeArena,
        provider: &dyn DeclProvider,
        key: DeclKey,
    ) -> Option<(TypeId, TypeId)> {
        let decl = provider.decl(key)?;
        if decl.kind != DeclKind::Enum {
            return None;
        }
        let body = self.body(arena, provider, &decl);
        let Type::Object(object) = arena.get(body).clone() else {
            return None;
        };
        let members: Vec<(String, TypeId)> = object
            .properties
            .iter()
            .map(|p| (p.name.to_string(), p.type_id))
            .collect();
        self.drain(arena, provider);
        Some(arena.build_enum(&decl.name, members))
    }

    /// The type parameters of the generic declaration under `key`, as local types: what a
    /// namespace needs to instantiate it without an AST. The node is the very
    /// GenericParameter the imported body holds (allocation is interned, so asking again
    /// gives the same id), so substituting it into the base shape finds every use. None
    /// when the provider does not have the declaration.
    pub fn generic_params(
        &mut self,
        arena: &mut TypeArena,
        provider: &dyn DeclProvider,
        key: DeclKey,
    ) -> Option<Vec<ImportedParam>> {
        let decl = provider.decl(key)?;
        if decl.type_params.is_empty() {
            return Some(Vec::new());
        }
        let ids = self.body_ids(arena, provider, &decl);
        let mut params = Vec::with_capacity(decl.type_params.len());
        for (index, tp) in decl.type_params.iter().enumerate() {
            let id = self.tparam_id(key, index as u32);
            let bound = tp.bound.map(|b| ids[b as usize]);
            let node = arena.alloc(Type::GenericParameter(id, tp.name.to_string(), bound));
            params.push(ImportedParam {
                id,
                name: tp.name.to_string(),
                node,
                default: tp.default.map(|d| ids[d as usize]),
            });
        }
        self.drain(arena, provider);
        Some(params)
    }

    // Only an interface or a class gets a Ref slot here. The declaration is queued on
    // `pending` and its body is read later, so a declaration that names itself finds the
    // Ref already made and the cycle ends where it closes.
    fn ref_for(
        &mut self,
        arena: &mut TypeArena,
        provider: &dyn DeclProvider,
        key: DeclKey,
    ) -> Option<TypeId> {
        if let Some(&r) = self.refs.get(&key) {
            return Some(r);
        }
        let decl = provider.decl(key)?;
        if !matches!(decl.kind, DeclKind::Interface | DeclKind::Class) {
            return None;
        }
        let r = arena.alloc_ref();
        let slot = arena.slot_of(r)?;
        self.refs.insert(key, r);
        self.slot_keys.insert(slot, (key, decl.name.to_string()));
        arena.set_imported_key(slot, key, &decl.name);
        self.pending.push((r, decl));
        Some(r)
    }

    fn name_slot(&mut self, arena: &mut TypeArena, key: DeclKey, name: &str) -> DeclSlot {
        if let Some(&s) = self.name_slots.get(&key) {
            return s;
        }
        let s = arena.alloc_name(name);
        self.name_slots.insert(key, s);
        self.slot_keys.insert(s, (key, name.to_string()));
        arena.set_imported_key(s, key, name);
        s
    }

    fn tparam_id(&mut self, key: DeclKey, index: u32) -> TypeParameterId {
        let tk = TypeParamKey { owner: key, index };
        if let Some(&id) = self.tparam_ids.get(&tk) {
            return id;
        }
        let next = self.owners.len() as u32;
        let owner = *self.owners.entry(key).or_insert(next);
        // A run-local id: no file has this FileId, and the owner number is this
        // importer's own, so it cannot meet a parameter the checker declared.
        let id = TypeParameterId::with_file(FileId::new(u32::MAX), owner, index);
        self.tparam_ids.insert(tk, id);
        self.tparams.insert(id, tk);
        id
    }

    // Takes declarations off the pending list until none is left, so a cycle of
    // references ends: a key already in `refs` is never queued twice.
    fn drain(&mut self, arena: &mut TypeArena, provider: &dyn DeclProvider) {
        while let Some((reference, decl)) = self.pending.pop() {
            let ids = self.body_ids(arena, provider, &decl);
            let body = ids[decl.body.root as usize];
            arena.resolve_ref(reference, body);
            if !decl.bases.is_empty()
                && let Some(slot) = arena.slot_of(reference)
            {
                let bases = decl
                    .bases
                    .iter()
                    .map(|base| {
                        let args = base.args.iter().map(|&a| ids[a as usize]).collect();
                        (base.name.to_string(), args)
                    })
                    .collect();
                arena.set_decl_bases(slot, bases);
            }
            if decl.type_params.is_empty() {
                arena.name_ref(reference, &*decl.name);
            } else if let Some(slot) = arena.slot_of(reference) {
                // An application of a generic interface is made from its body, and finds the
                // declaration again through it.
                arena.set_body_origin(body, slot);
            }
        }
    }

    fn body(
        &mut self,
        arena: &mut TypeArena,
        provider: &dyn DeclProvider,
        decl: &PortableDecl,
    ) -> TypeId {
        let ids = self.body_ids(arena, provider, decl);
        ids[decl.body.root as usize]
    }

    // One forward pass: every node refers only to lower indices, so no recursion and no
    // depth limit. Returns the local id of every node, not just the root, because a type
    // parameter's bound and default are nodes of the same vector.
    fn body_ids(
        &mut self,
        arena: &mut TypeArena,
        provider: &dyn DeclProvider,
        decl: &PortableDecl,
    ) -> Vec<TypeId> {
        let mut ids: Vec<TypeId> = Vec::with_capacity(decl.body.nodes.len());
        for node in decl.body.nodes.iter() {
            let id = match node {
                PNode::Prim(p) => match p {
                    Prim::Number => arena.number(),
                    Prim::String => arena.string(),
                    Prim::Boolean => arena.boolean(),
                    Prim::BigInt => arena.bigint(),
                    Prim::Null => arena.null(),
                    Prim::Undefined => arena.undefined(),
                    Prim::Any => arena.any(),
                    Prim::Unknown => arena.unknown(),
                    Prim::Never => arena.never(),
                    Prim::Void => arena.void(),
                    Prim::NonPrimitive => arena.alloc(Type::NonPrimitive),
                    Prim::Error => arena.error(),
                },
                PNode::StrLit(s) => arena.alloc(Type::StringLiteral(s.to_string())),
                PNode::NumLit(bits) => arena.alloc(Type::NumberLiteral(f64::from_bits(*bits))),
                PNode::BoolLit(b) => arena.alloc(Type::BooleanLiteral(*b)),
                PNode::Array(e) => arena.alloc(Type::Array(ids[*e as usize])),
                PNode::Union(ms, written) => {
                    // The members come in canonical order; the union is built in the order
                    // its source wrote them, so it prints the way a local one does.
                    let mut members: Vec<(u32, TypeId)> = ms
                        .iter()
                        .enumerate()
                        .map(|(i, &m)| {
                            (
                                written.0.get(i).copied().unwrap_or(i as u32),
                                ids[m as usize],
                            )
                        })
                        .collect();
                    members.sort_by_key(|(at, _)| *at);
                    arena.alloc_union(members.into_iter().map(|(_, m)| m).collect())
                }
                PNode::Intersection(ms) => {
                    let members = ms.iter().map(|&m| ids[m as usize]).collect();
                    // Too complex to build: Error does not cascade into a mismatch.
                    arena
                        .alloc_intersection(members)
                        .unwrap_or_else(|_| arena.error())
                }
                PNode::Conditional {
                    check,
                    extends,
                    true_type,
                    false_type,
                    distributive,
                    infer,
                } => {
                    // The same keys the `TypeParam` nodes of the binders were rebuilt with,
                    // so a reference in the pattern or the true branch is this binder.
                    let infer_params: Vec<TypeParameterId> = infer
                        .iter()
                        .map(|p| self.tparam_id(p.key.owner, p.key.index))
                        .collect();
                    let check_type = ids[*check as usize];
                    let distributive_param = if *distributive {
                        match arena.get(check_type) {
                            Type::GenericParameter(id, _, _) => Some(*id),
                            _ => None,
                        }
                    } else {
                        None
                    };
                    arena.alloc(Type::Conditional(ConditionalType {
                        check_type,
                        extends_type: ids[*extends as usize],
                        true_type: ids[*true_type as usize],
                        false_type: ids[*false_type as usize],
                        infer_params,
                        distributive_param,
                    }))
                }
                PNode::Tuple(elements) => {
                    let elements = elements
                        .iter()
                        .map(|e| crate::types::TupleElement {
                            type_id: ids[e.ty as usize],
                            optional: e.optional,
                            rest: e.rest,
                        })
                        .collect();
                    arena.alloc_tuple(elements)
                }
                PNode::Object { props, .. } => {
                    // `ObjectType::new` numbers entries in the order it is given them, so give
                    // them in the order they were written.
                    let mut written: Vec<&PProp> = props.iter().collect();
                    written.sort_by_key(|p| p.order.0);
                    let mut indexes: [Option<crate::types::IndexSignature>; 2] = [None, None];
                    let mut members = Vec::new();
                    for p in written {
                        let slot = if p.name.starts_with("[string]") {
                            Some((0, "[string]".len()))
                        } else if p.name.starts_with("[number]") {
                            Some((1, "[number]".len()))
                        } else {
                            None
                        };
                        match slot {
                            Some((slot, prefix)) => {
                                indexes[slot] = Some(crate::types::IndexSignature {
                                    key_name: Rc::from(&p.name[prefix..]),
                                    value: ids[p.ty as usize],
                                    readonly: p.modifiers.readonly,
                                });
                            }
                            None => members.push(PropertyEntry {
                                order: Default::default(),
                                name: Rc::from(&*p.name),
                                type_id: ids[p.ty as usize],
                                optional: p.optional,
                                is_method: p.is_method,
                                modifiers: p.modifiers.clone(),
                            }),
                        }
                    }
                    let [string_index, number_index] = indexes;
                    arena.alloc(Type::Object(
                        ObjectType::new(members).with_indexes(string_index, number_index),
                    ))
                }
                PNode::Function {
                    params,
                    ret,
                    is_untyped,
                    construct,
                    type_params,
                } => {
                    let params = params
                        .iter()
                        .map(|p| Param {
                            type_id: ids[p.ty as usize],
                            optional: p.optional,
                            rest: p.rest,
                            name: p.name.as_deref().map(Rc::from),
                        })
                        .collect();
                    let mut local_type_params = Vec::with_capacity(type_params.len());
                    for parameter in type_params.iter() {
                        let id = self.tparam_id(parameter.key.owner, parameter.key.index);
                        let constraint = parameter.constraint.map(|at| ids[at as usize]);
                        let default = parameter.default.map(|at| ids[at as usize]);
                        // `<T>() => void` has no child TypeParam node to teach the
                        // importer about T, so the signature metadata registers it here.
                        self.tparams.insert(id, parameter.key);
                        arena.alloc(Type::GenericParameter(
                            id,
                            parameter.name.to_string(),
                            constraint,
                        ));
                        local_type_params.push(crate::types::FunctionTypeParam {
                            id,
                            name: parameter.name.to_string(),
                            constraint,
                            default,
                        });
                    }
                    arena.alloc(Type::Function(FunctionType {
                        params,
                        return_type: ids[*ret as usize],
                        type_params: local_type_params,
                        is_untyped: *is_untyped,
                        construct: *construct,
                    }))
                }
                PNode::DeclRef { key, .. } => {
                    // A declaration the provider does not have reads as Error, which
                    // does not cascade: a missed error, never a false one.
                    self.ref_for(arena, provider, *key)
                        .unwrap_or_else(|| arena.error())
                }
                PNode::App {
                    key,
                    name,
                    args,
                    body,
                } => {
                    let slot = if *key == DeclKey::builtin("Promise") {
                        arena.builtin_slot("Promise")
                    } else if *key == DeclKey::builtin("Record") {
                        arena.builtin_slot("Record")
                    } else {
                        // The checker gives every application its own name slot
                        // (type_annotation.rs), so this does too.
                        arena.alloc_name(&**name)
                    };
                    self.slot_keys.insert(slot, (*key, name.to_string()));
                    arena.set_imported_key(slot, *key, name);
                    // The declaration says whether this is an application of a conditional
                    // alias, which decides how it prints.
                    if let Some(origin) = provider.decl(*key)
                        && let Some(PNode::Conditional { distributive, .. }) =
                            origin.body.nodes.get(origin.body.root as usize)
                    {
                        arena.set_app_conditional(slot, *distributive);
                    }
                    let args: Vec<TypeId> = args.iter().map(|&a| ids[a as usize]).collect();
                    match self.merged_generics.get(key) {
                        Some((merged, params)) if params.len() == args.len() => {
                            let bindings: Vec<_> =
                                params.iter().copied().zip(args.iter().copied()).collect();
                            let body = crate::semantic::substitute_bound_type_params(
                                arena, *merged, &bindings,
                            );
                            arena.set_app_base(slot, *merged);
                            arena.alloc_app(slot, args, body)
                        }
                        _ => {
                            // An application re-made with other arguments (a signature's
                            // `Set<T>` read at `T = any`) is rebuilt from its declaration, not
                            // by substituting into the body written for the old arguments.
                            let mut template = None;
                            if let Some(declaration) = provider.decl(*key)
                                && declaration.type_params.len() == args.len()
                                && !args.is_empty()
                                && let Some(base) = self.import_decl(arena, provider, *key)
                            {
                                let params: Vec<_> = (0..args.len())
                                    .map(|index| self.tparam_id(*key, index as u32))
                                    .collect();
                                arena.set_decl_params(base, params.clone());
                                arena.set_app_base(slot, base);
                                template = Some((base, params));
                            }
                            // An application whose exported body is the declaration itself (it was
                            // still being read when the unit ended) is that declaration's own
                            // generic body: read it at these arguments.
                            let body_id = match &template {
                                Some((base, params))
                                    if ids[*body as usize] == *base
                                        && arena.decl_parts(*base).is_some()
                                        && !args.iter().any(|&a| {
                                            crate::semantic::generics::contains_type_param(arena, a)
                                        }) =>
                                {
                                    let bindings: Vec<_> =
                                        params.iter().copied().zip(args.iter().copied()).collect();
                                    crate::semantic::substitute_bound_type_params(
                                        arena, *base, &bindings,
                                    )
                                }
                                _ => ids[*body as usize],
                            };
                            let application = arena.alloc_app(slot, args, body_id);
                            // A later substitution into this application re-expands the
                            // declaration with the new arguments (`Omit<T, K>` inside a
                            // generic), as for an application written in the program.
                            // Only for an alias: an interface's body is its own object and
                            // re-expanding it changes nothing but its identity.
                            if let Some((base, params)) = template
                                && provider.decl(*key).is_some_and(|d| {
                                    !matches!(
                                        d.body.nodes.get(d.body.root as usize),
                                        Some(PNode::Object { .. }) | None
                                    )
                                })
                            {
                                arena.register_app_template(application, base, params);
                            }
                            application
                        }
                    }
                }
                PNode::Keyof(t) => arena.alloc(Type::Keyof(ids[*t as usize])),
                PNode::IndexedAccess(object, index) => arena.alloc(Type::IndexedAccess(
                    ids[*object as usize],
                    ids[*index as usize],
                )),
                PNode::Template { texts, types } => {
                    arena.alloc(Type::Template(crate::types::TemplateType {
                        texts: texts.iter().map(|t| t.to_string()).collect(),
                        types: types.iter().map(|&t| ids[t as usize]).collect(),
                    }))
                }
                PNode::StringMapping(case, t) => {
                    arena.alloc(Type::StringMapping(string_case_of(*case), ids[*t as usize]))
                }
                PNode::Mapped {
                    key,
                    constraint,
                    source,
                    name_type,
                    value,
                    optional,
                    readonly,
                    ..
                } => {
                    let key = self.tparam_id(key.owner, key.index);
                    arena.alloc(Type::Mapped(crate::types::MappedType {
                        key,
                        constraint: ids[*constraint as usize],
                        source: source.map(|s| ids[s as usize]),
                        name_type: name_type.map(|n| ids[n as usize]),
                        value: ids[*value as usize],
                        optional: mapped_modifier_of(*optional),
                        readonly: mapped_modifier_of(*readonly),
                    }))
                }
                PNode::TypeParam {
                    key,
                    index,
                    name,
                    bound,
                } => {
                    let id = self.tparam_id(*key, *index);
                    let bound = bound.map(|b| ids[b as usize]);
                    arena.alloc(Type::GenericParameter(id, name.to_string(), bound))
                }
            };
            ids.push(id);
        }
        ids
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keys::ModuleKey;
    use std::collections::HashMap;

    // The unit's side of the contract in miniature: which slot is which declaration, and
    // which type parameter belongs to which.
    #[derive(Default)]
    struct Keys {
        slots: Vec<(DeclSlot, DeclKey, String)>,
        tparams: Vec<(TypeParameterId, TypeParamKey)>,
    }

    impl KeyResolver for Keys {
        fn decl_key(&self, slot: DeclSlot) -> Option<DeclKey> {
            self.slots
                .iter()
                .find(|(s, ..)| *s == slot)
                .map(|(_, k, _)| *k)
        }
        fn decl_name(&self, slot: DeclSlot) -> Option<String> {
            self.slots
                .iter()
                .find(|(s, ..)| *s == slot)
                .map(|(.., n)| n.clone())
        }
        fn type_param_key(&self, id: TypeParameterId) -> Option<TypeParamKey> {
            self.tparams.iter().find(|(i, _)| *i == id).map(|(_, k)| *k)
        }
    }

    #[derive(Default)]
    struct Provider(HashMap<DeclKey, Arc<PortableDecl>>);

    impl DeclProvider for Provider {
        fn decl(&self, key: DeclKey) -> Option<Arc<PortableDecl>> {
            self.0.get(&key).cloned()
        }
    }

    fn key(name: &str, kind: DeclKind) -> DeclKey {
        DeclKey::new(ModuleKey::project("a.ts"), name, kind, 0)
    }

    fn prop(name: &str, type_id: TypeId) -> PropertyEntry {
        PropertyEntry {
            order: Default::default(),
            name: Rc::from(name),
            type_id,
            optional: false,
            is_method: false,
            modifiers: Default::default(),
        }
    }

    fn param(name: &str, type_id: TypeId) -> Param {
        Param {
            type_id,
            optional: false,
            rest: false,
            name: Some(Rc::from(name)),
        }
    }

    fn func(arena: &mut TypeArena, params: Vec<Param>, ret: TypeId) -> TypeId {
        arena.alloc(Type::Function(FunctionType {
            params,
            return_type: ret,
            type_params: Vec::new(),
            is_untyped: false,
            construct: false,
        }))
    }

    struct Built {
        reference: TypeId,
        body: TypeId,
        key: DeclKey,
    }

    // interface Node { value: number; next: Node | null }
    fn node_interface(arena: &mut TypeArena, keys: &mut Keys) -> Built {
        let k = key("Node", DeclKind::Interface);
        let r = arena.alloc_ref();
        let slot = arena.slot_of(r).unwrap();
        keys.slots.push((slot, k, "Node".into()));
        let null = arena.null();
        let next = arena.alloc_union(vec![r, null]);
        let value = arena.number();
        let body = arena.alloc(Type::Object(ObjectType::new(vec![
            prop("value", value),
            prop("next", next),
        ])));
        arena.resolve_ref(r, body);
        arena.name_ref(r, "Node");
        Built {
            reference: r,
            body,
            key: k,
        }
    }

    fn export(
        arena: &TypeArena,
        keys: &Keys,
        k: DeclKey,
        name: &str,
        kind: DeclKind,
        body: TypeId,
    ) -> PortableDecl {
        let input = DeclInput {
            key: k,
            name,
            kind,
            body,
            type_params: &[],
            bases: &[],
        };
        export_decl(arena, keys, &input).expect("exportable")
    }

    fn provider_of(decls: &[&PortableDecl]) -> Provider {
        Provider(
            decls
                .iter()
                .map(|d| (d.key, Arc::new((*d).clone())))
                .collect(),
        )
    }

    // function f(x: Node, n?: number): string, and the Node it names
    fn f_and_node(a: &mut TypeArena) -> (PortableDecl, PortableDecl) {
        let mut keys = Keys::default();
        let node = node_interface(a, &mut keys);
        let (num, st) = (a.number(), a.string());
        let f_body = func(
            a,
            vec![
                param("x", node.reference),
                Param {
                    optional: true,
                    ..param("n", num)
                },
            ],
            st,
        );
        let node_decl = export(a, &keys, node.key, "Node", DeclKind::Interface, node.body);
        let f_decl = export(
            a,
            &keys,
            key("f", DeclKind::Function),
            "f",
            DeclKind::Function,
            f_body,
        );
        (f_decl, node_decl)
    }

    #[test]
    fn export_import_export_round_trips() {
        let mut a = TypeArena::new();
        let (f, node) = f_and_node(&mut a);
        let provider = provider_of(&[&f, &node]);

        let mut b = TypeArena::new();
        let mut importer = Importer::new();
        let imported = importer
            .import_decl(&mut b, &provider, f.key)
            .expect("imports");

        let again = export_decl(
            &b,
            &importer,
            &DeclInput {
                key: f.key,
                name: "f",
                kind: DeclKind::Function,
                body: imported,
                type_params: &[],
                bases: &[],
            },
        )
        .expect("exports again");
        assert_eq!(again, f);
        assert_eq!(again.sig, f.sig);
    }

    // Problem: an index signature was dropped by the export, so across files `r["x"]` was
    // reported and a wrong assignment through the signature was not.
    // Now: an object with both signatures comes back from export and import with both.
    #[test]
    fn index_signatures_survive_export_and_import() {
        let mut a = TypeArena::new();
        let k = key("R", DeclKind::Interface);
        let (number, string) = (a.number(), a.string());
        let body = a.alloc(Type::Object(
            ObjectType::new(vec![prop("fixed", number)]).with_indexes(
                Some(crate::types::IndexSignature {
                    key_name: "k".into(),
                    value: number,
                    readonly: true,
                }),
                Some(crate::types::IndexSignature {
                    key_name: "i".into(),
                    value: string,
                    readonly: false,
                }),
            ),
        ));
        let keys = Keys::default();
        let exported = export(&a, &keys, k, "R", DeclKind::Interface, body);
        let provider = provider_of(&[&exported]);

        let mut b = TypeArena::new();
        let mut importer = Importer::new();
        let imported = importer.import_decl(&mut b, &provider, k).expect("imports");
        let Type::Object(object) = b.get(imported).clone() else {
            panic!("an object");
        };
        let string_index = object.string_index.expect("the string index");
        assert!(string_index.readonly);
        assert_eq!(&*string_index.key_name, "k");
        assert_eq!(b.get(string_index.value), &Type::Number);
        let number_index = object.number_index.expect("the number index");
        assert!(!number_index.readonly);
        assert_eq!(b.get(number_index.value), &Type::String);
        assert_eq!(object.properties.len(), 1);
    }

    #[test]
    fn two_uses_of_one_imported_declaration_share_one_id() {
        // function g(a: Node, b: Node): void
        let mut a = TypeArena::new();
        let mut keys = Keys::default();
        let node = node_interface(&mut a, &mut keys);
        let void = a.void();
        let g_body = func(
            &mut a,
            vec![param("a", node.reference), param("b", node.reference)],
            void,
        );
        let node_decl = export(&a, &keys, node.key, "Node", DeclKind::Interface, node.body);
        let g = export(
            &a,
            &keys,
            key("g", DeclKind::Function),
            "g",
            DeclKind::Function,
            g_body,
        );
        let provider = provider_of(&[&g, &node_decl]);

        let mut b = TypeArena::new();
        let mut importer = Importer::new();
        let ty = importer.import_decl(&mut b, &provider, g.key).unwrap();
        let Type::Function(f) = b.get(ty).clone() else {
            panic!("a function")
        };
        assert_eq!(f.params[0].type_id, f.params[1].type_id);
        assert_eq!(b.display_name(f.params[0].type_id), Some("Node"));
    }

    #[test]
    fn a_recursive_interface_is_imported_with_its_cycle_intact() {
        let mut a = TypeArena::new();
        let mut keys = Keys::default();
        let node = node_interface(&mut a, &mut keys);
        let decl = export(&a, &keys, node.key, "Node", DeclKind::Interface, node.body);
        let provider = provider_of(&[&decl]);

        let mut b = TypeArena::new();
        let mut importer = Importer::new();
        let r = importer.import_decl(&mut b, &provider, node.key).unwrap();
        let Type::Object(object) = b.get(r).clone() else {
            panic!("an object")
        };
        assert_eq!(object.properties.len(), 2);
        // `next` is `Node | null`, and that Node is this same declaration
        let next = object
            .properties
            .iter()
            .find(|p| &*p.name == "next")
            .unwrap();
        let Type::Union(members) = b.get(next.type_id).clone() else {
            panic!("a union")
        };
        assert!(members.contains(&r));
    }

    // An imported declaration lists its members and union branches the way it was written,
    // not by name or by hash, so a message about it reads like one about a local type.
    #[test]
    fn an_import_keeps_the_written_order_of_members_and_branches() {
        let mut a = TypeArena::new();
        let keys = Keys::default();
        let num = a.number();
        let object = a.alloc(Type::Object(ObjectType::new(vec![
            prop("b", num),
            prop("a", num),
            prop("c", num),
        ])));
        let (x, y, z) = (
            a.alloc(Type::StringLiteral("x".into())),
            a.alloc(Type::StringLiteral("y".into())),
            a.alloc(Type::StringLiteral("z".into())),
        );
        let union = a.alloc_union(vec![z, x, y]);
        let object_decl = export(
            &a,
            &keys,
            key("O", DeclKind::Interface),
            "O",
            DeclKind::Interface,
            object,
        );
        let union_decl = export(
            &a,
            &keys,
            key("U", DeclKind::Alias),
            "U",
            DeclKind::Alias,
            union,
        );
        let provider = provider_of(&[&object_decl, &union_decl]);

        let mut b = TypeArena::new();
        let mut importer = Importer::new();
        let imported = importer
            .import_decl(&mut b, &provider, object_decl.key)
            .unwrap();
        let Type::Object(object) = b.get(imported).clone() else {
            panic!("an object")
        };
        let mut written: Vec<(u32, &str)> = object
            .properties
            .iter()
            .map(|p| (p.order.0, &*p.name))
            .collect();
        written.sort();
        assert_eq!(
            written.iter().map(|(_, n)| *n).collect::<Vec<_>>(),
            ["b", "a", "c"]
        );

        let imported = importer
            .import_decl(&mut b, &provider, union_decl.key)
            .unwrap();
        let Type::Union(members) = b.get(imported).clone() else {
            panic!("a union")
        };
        let names: Vec<String> = members
            .iter()
            .map(|&m| match b.get(m) {
                Type::StringLiteral(s) => s.clone(),
                _ => String::new(),
            })
            .collect();
        assert_eq!(names, ["z", "x", "y"]);
    }

    #[test]
    fn export_does_not_depend_on_creation_order() {
        let build = |noise_first: bool| {
            let mut a = TypeArena::new();
            let mut keys = Keys::default();
            if noise_first {
                let s = a.string();
                let _ = a.alloc(Type::Array(s));
                let _ = a.alloc_union(vec![s, a.null()]);
            }
            let node = node_interface(&mut a, &mut keys);
            let (num, st) = (a.number(), a.string());
            let u = a.alloc_union(vec![st, num]);
            let body = func(&mut a, vec![param("x", node.reference), param("y", u)], st);
            export(
                &a,
                &keys,
                key("h", DeclKind::Function),
                "h",
                DeclKind::Function,
                body,
            )
        };
        assert_eq!(build(false), build(true));
    }

    #[test]
    fn union_member_order_does_not_change_the_export() {
        let one = |first_string: bool| {
            let mut a = TypeArena::new();
            let (num, st) = (a.number(), a.string());
            let u = if first_string {
                a.alloc_union(vec![st, num])
            } else {
                a.alloc_union(vec![num, st])
            };
            export(
                &a,
                &Keys::default(),
                key("v", DeclKind::Var),
                "v",
                DeclKind::Var,
                u,
            )
        };
        assert_eq!(one(true), one(false));
    }

    #[test]
    fn a_signature_edit_changes_the_sig_hash_and_nothing_else_does() {
        let sig = |ret_string: bool, param_name: &str| {
            let mut a = TypeArena::new();
            let (num, st) = (a.number(), a.string());
            let ret = if ret_string { st } else { num };
            let body = func(&mut a, vec![param(param_name, num)], ret);
            export(
                &a,
                &Keys::default(),
                key("f", DeclKind::Function),
                "f",
                DeclKind::Function,
                body,
            )
            .sig
        };
        assert_eq!(sig(true, "x"), sig(true, "x"));
        assert_ne!(sig(true, "x"), sig(false, "x"));
        // a parameter's name is display only, as it is for type equality
        assert_eq!(sig(true, "x"), sig(true, "y"));
    }

    #[test]
    fn parameter_names_travel_though_they_are_not_identity() {
        let one = |name: &str| {
            let mut a = TypeArena::new();
            let (num, st) = (a.number(), a.string());
            let body = func(&mut a, vec![param(name, num)], st);
            export(
                &a,
                &Keys::default(),
                key("f", DeclKind::Function),
                "f",
                DeclKind::Function,
                body,
            )
        };
        let (x, y) = (one("x"), one("y"));
        assert_eq!(x.sig, y.sig);
        assert_ne!(x, y);
        let PNode::Function { params, .. } = &x.body.nodes[x.body.root as usize] else {
            panic!()
        };
        assert_eq!(params[0].name.as_deref(), Some("x"));
    }

    #[test]
    fn a_type_parameter_bound_is_part_of_the_signature() {
        // function id<T extends string>(x: T): T   vs   <T extends number>
        let sig = |bound_string: bool| {
            let mut a = TypeArena::new();
            let bound = if bound_string { a.string() } else { a.number() };
            let owner = key("id", DeclKind::Function);
            let tp = TypeParameterId::with_file(FileId::ROOT, 7, 0);
            let t = a.alloc(Type::GenericParameter(tp, "T".into(), Some(bound)));
            let body = func(&mut a, vec![param("x", t)], t);
            let keys = Keys {
                slots: vec![],
                tparams: vec![(tp, TypeParamKey { owner, index: 0 })],
            };
            let tps = [TypeParamInput {
                id: tp,
                name: "T".into(),
                bound: Some(bound),
                default: None,
            }];
            let d = export_decl(
                &a,
                &keys,
                &DeclInput {
                    key: owner,
                    name: "id",
                    kind: DeclKind::Function,
                    body,
                    type_params: &tps,
                    bases: &[],
                },
            )
            .unwrap();
            (d.sig, d)
        };
        let (s1, d1) = sig(true);
        let (s2, _) = sig(false);
        assert_ne!(s1, s2);
        assert_eq!(&*d1.type_params[0].name, "T");
        assert!(d1.type_params[0].bound.is_some());
    }

    #[test]
    fn a_generic_application_keeps_its_arguments_and_its_name() {
        // interface Box<T> { value: T };  function use(b: Box<number>): void
        let mut a = TypeArena::new();
        let box_key = key("Box", DeclKind::Interface);
        let tp = TypeParameterId::with_file(FileId::ROOT, 3, 0);
        let t = a.alloc(Type::GenericParameter(tp, "T".into(), None));
        let num = a.number();
        let generic_body = a.alloc(Type::Object(ObjectType::new(vec![prop("value", t)])));
        let applied_body = a.alloc(Type::Object(ObjectType::new(vec![prop("value", num)])));
        let slot = a.alloc_name("Box");
        let app = a.alloc_app(slot, vec![num], applied_body);
        let void = a.void();
        let use_body = func(&mut a, vec![param("b", app)], void);

        let keys = Keys {
            slots: vec![(slot, box_key, "Box".into())],
            tparams: vec![(
                tp,
                TypeParamKey {
                    owner: box_key,
                    index: 0,
                },
            )],
        };
        let tps = [TypeParamInput {
            id: tp,
            name: "T".into(),
            bound: None,
            default: None,
        }];
        let box_decl = export_decl(
            &a,
            &keys,
            &DeclInput {
                key: box_key,
                name: "Box",
                kind: DeclKind::Interface,
                body: generic_body,
                type_params: &tps,
                bases: &[],
            },
        )
        .unwrap();
        let use_decl = export(
            &a,
            &keys,
            key("use", DeclKind::Function),
            "use",
            DeclKind::Function,
            use_body,
        );
        let provider = provider_of(&[&box_decl, &use_decl]);

        let mut b = TypeArena::new();
        let mut importer = Importer::new();
        let ty = importer
            .import_decl(&mut b, &provider, use_decl.key)
            .unwrap();
        let Type::Function(f) = b.get(ty).clone() else {
            panic!()
        };
        let (name, args) = b
            .app_parts(f.params[0].type_id)
            .expect("still an application");
        assert_eq!(name, "Box");
        assert_eq!(args.len(), 1);
        // and it exports again to the same thing
        let again = export_decl(
            &b,
            &importer,
            &DeclInput {
                key: use_decl.key,
                name: "use",
                kind: DeclKind::Function,
                body: ty,
                type_params: &[],
                bases: &[],
            },
        )
        .unwrap();
        assert_eq!(again, use_decl);
    }

    #[test]
    fn an_alias_is_imported_under_its_name() {
        // type Scores = number[]
        let mut a = TypeArena::new();
        let num = a.number();
        let arr = a.alloc(Type::Array(num));
        let slot = a.alloc_name("Scores");
        let named = a.alloc_named(slot, arr);
        let k = key("Scores", DeclKind::Alias);
        let keys = Keys {
            slots: vec![(slot, k, "Scores".into())],
            tparams: vec![],
        };
        let decl = export(&a, &keys, k, "Scores", DeclKind::Alias, named);
        // transparent in the portable form
        assert!(matches!(
            decl.body.nodes[decl.body.root as usize],
            PNode::Array(_)
        ));

        let provider = provider_of(&[&decl]);
        let mut b = TypeArena::new();
        let mut importer = Importer::new();
        let ty = importer.import_decl(&mut b, &provider, k).unwrap();
        assert_eq!(b.display_name(ty), Some("Scores"));
        assert!(matches!(b.get(ty), Type::Array(_)));
    }

    #[test]
    fn something_without_a_key_is_not_exported() {
        let mut a = TypeArena::new();
        let r = a.alloc_ref();
        let void = a.void();
        let body = func(&mut a, vec![param("x", r)], void);
        let input = DeclInput {
            key: key("f", DeclKind::Function),
            name: "f",
            kind: DeclKind::Function,
            body,
            type_params: &[],
            bases: &[],
        };
        assert!(export_decl(&a, &Keys::default(), &input).is_none());
    }

    #[test]
    fn a_missing_declaration_imports_as_error_and_not_as_a_wrong_type() {
        let mut a = TypeArena::new();
        let mut keys = Keys::default();
        let node = node_interface(&mut a, &mut keys);
        let void = a.void();
        let body = func(&mut a, vec![param("x", node.reference)], void);
        let f = export(
            &a,
            &keys,
            key("f", DeclKind::Function),
            "f",
            DeclKind::Function,
            body,
        );
        let provider = provider_of(&[&f]); // Node is not provided

        let mut b = TypeArena::new();
        let mut importer = Importer::new();
        let ty = importer.import_decl(&mut b, &provider, f.key).unwrap();
        let Type::Function(func) = b.get(ty).clone() else {
            panic!()
        };
        assert_eq!(func.params[0].type_id, b.error());
    }

    #[test]
    fn a_builtin_application_uses_the_shared_builtin_slot() {
        // function p(): Promise<number>
        let mut a = TypeArena::new();
        let slot = a.builtin_slot("Promise");
        let num = a.number();
        let body_of_app = a.alloc(Type::Object(ObjectType::new(vec![prop("value", num)])));
        let app = a.alloc_app(slot, vec![num], body_of_app);
        let body = func(&mut a, vec![], app);
        let keys = Keys {
            slots: vec![(slot, DeclKey::builtin("Promise"), "Promise".into())],
            tparams: vec![],
        };
        let p = export(
            &a,
            &keys,
            key("p", DeclKind::Function),
            "p",
            DeclKind::Function,
            body,
        );

        let mut b = TypeArena::new();
        let mut importer = Importer::new();
        let ty = importer
            .import_decl(&mut b, &provider_of(&[&p]), p.key)
            .unwrap();
        let Type::Function(f) = b.get(ty).clone() else {
            panic!()
        };
        assert_eq!(b.app_parts(f.return_type).map(|(n, _)| n), Some("Promise"));
        // the same slot the checker's own `Promise<...>` uses
        let again = b.builtin_slot("Promise");
        assert_eq!(importer.decl_key(again), Some(DeclKey::builtin("Promise")));
    }

    #[test]
    fn an_unused_generic_signature_parameter_and_default_round_trip() {
        // `<T = string>() => void`: T is absent from both the value parameter list and
        // return type, so only explicit signature metadata can preserve it.
        let mut arena = TypeArena::new();
        let owner = key("factory", DeclKind::Function);
        let id = TypeParameterId::with_file(FileId::ROOT, 17, 0);
        let string = arena.string();
        let void = arena.void();
        let body = arena.alloc(Type::Function(FunctionType {
            params: Vec::new(),
            return_type: void,
            type_params: vec![crate::types::FunctionTypeParam {
                id,
                name: "T".into(),
                constraint: None,
                default: Some(string),
            }],
            is_untyped: false,
            construct: false,
        }));
        let keys = Keys {
            slots: Vec::new(),
            tparams: vec![(id, TypeParamKey { owner, index: 0 })],
        };
        let declared = [TypeParamInput {
            id,
            name: "T".into(),
            bound: None,
            default: Some(string),
        }];
        let exported = export_decl(
            &arena,
            &keys,
            &DeclInput {
                key: owner,
                name: "factory",
                kind: DeclKind::Function,
                body,
                type_params: &declared,
                bases: &[],
            },
        )
        .expect("generic signature has stable parameter keys");

        let provider = provider_of(&[&exported]);
        let mut imported_arena = TypeArena::new();
        let mut importer = Importer::new();
        let imported = importer
            .import_decl(&mut imported_arena, &provider, owner)
            .expect("generic function imports");
        let Type::Function(function) = imported_arena.get(imported).clone() else {
            panic!("imported signature is not a function");
        };
        assert_eq!(function.type_params.len(), 1);
        assert_eq!(function.type_params[0].name, "T");
        assert_eq!(function.type_params[0].constraint, None);
        assert_eq!(
            function.type_params[0].default,
            Some(imported_arena.string())
        );
    }

    #[test]
    fn the_golden_export_does_not_change() {
        // If this fails the portable encoding or the hash changed: bump the snapshot format in `unit_snapshot.rs`.
        let mut a = TypeArena::new();
        let (f, _) = f_and_node(&mut a);
        assert_eq!(f.sig.as_u128(), GOLDEN_F_SIG, "{:032x}", f.sig.as_u128());
    }

    // Last changed by af89ff22, which put an interface's `extends` list into the signature hash
    // (and bumped the snapshot format to 10). The hash of every declaration changed with it.
    const GOLDEN_F_SIG: u128 = 0xbb0ebc93acd61e7e53b7df3bae74bb83;

    // -- infer binders (phase 11C) -------------------------------------------------------

    use crate::types::ConditionalType;

    struct Alias {
        key: DeclKey,
        t: TypeParameterId,
        t_node: TypeId,
    }

    fn alias_with_param(arena: &mut TypeArena, keys: &mut Keys, name: &str, span: u32) -> Alias {
        let k = key(name, DeclKind::Alias);
        let t = TypeParameterId::new(span, 0);
        keys.tparams.push((t, TypeParamKey { owner: k, index: 0 }));
        let t_node = arena.alloc(Type::GenericParameter(t, "T".into(), None));
        Alias { key: k, t, t_node }
    }

    fn export_alias(
        arena: &TypeArena,
        keys: &Keys,
        alias: &Alias,
        name: &str,
        body: TypeId,
    ) -> PortableDecl {
        let params = [TypeParamInput {
            id: alias.t,
            name: "T".into(),
            bound: None,
            default: None,
        }];
        export_decl(
            arena,
            keys,
            &DeclInput {
                key: alias.key,
                name,
                kind: DeclKind::Alias,
                body,
                type_params: &params,
                bases: &[],
            },
        )
        .expect("exportable")
    }

    fn conditional_nodes(decl: &PortableDecl) -> Vec<&PNode> {
        decl.body
            .nodes
            .iter()
            .filter(|n| matches!(n, PNode::Conditional { .. }))
            .collect()
    }

    // type ElementOf<T> = T extends (infer U)[] ? U : never
    fn element_of(
        arena: &mut TypeArena,
        keys: &mut Keys,
        name: &str,
        span: u32,
    ) -> (Alias, PortableDecl) {
        let alias = alias_with_param(arena, keys, name, span);
        let u = TypeParameterId::new(span + 20, 0);
        let u_node = arena.alloc(Type::GenericParameter(u, "U".into(), None));
        let extends = arena.alloc(Type::Array(u_node));
        let never = arena.never();
        let body = arena.alloc(Type::Conditional(ConditionalType {
            check_type: alias.t_node,
            extends_type: extends,
            true_type: u_node,
            false_type: never,
            infer_params: vec![u],
            distributive_param: Some(alias.t),
        }));
        let decl = export_alias(arena, keys, &alias, name, body);
        (alias, decl)
    }

    #[test]
    fn infer_binders_survive_export_and_import_and_still_substitute() {
        let mut a = TypeArena::new();
        let mut keys = Keys::default();
        let (alias, decl) = element_of(&mut a, &mut keys, "ElementOf", 1);

        let conditionals = conditional_nodes(&decl);
        assert_eq!(conditionals.len(), 1);
        let PNode::Conditional { infer, .. } = conditionals[0] else {
            unreachable!()
        };
        assert_eq!(infer.len(), 1);
        assert_eq!(&*infer[0].name, "U");
        assert!(infer[0].constraint.is_none());
        // The binder is keyed under the declaration, apart from its type parameter T.
        assert_ne!(infer[0].key.owner, alias.key);

        let provider = provider_of(&[&decl]);
        let mut b = TypeArena::new();
        let mut importer = Importer::new();
        let body = importer.import_decl(&mut b, &provider, alias.key).unwrap();
        let Type::Conditional(c) = b.get(body).clone() else {
            panic!("a conditional")
        };
        assert_eq!(c.infer_params.len(), 1);
        // The true branch is that binder, not a copy with another identity.
        assert!(
            matches!(b.get(c.true_type), Type::GenericParameter(id, _, _) if *id == c.infer_params[0])
        );

        // Instantiated in the importing file, it resolves: ElementOf<number[]> is number.
        let params = importer
            .generic_params(&mut b, &provider, alias.key)
            .unwrap();
        let number = b.number();
        let number_array = b.alloc(Type::Array(number));
        let result = crate::semantic::substitute_bound_type_params(
            &mut b,
            body,
            &[(params[0].id, number_array)],
        );
        assert!(
            matches!(b.get(result), Type::Number),
            "got {:?}",
            b.get(result)
        );
    }

    #[test]
    fn infer_constraints_survive_on_every_reference_to_the_binder() {
        // T extends { id: infer U extends string } ? U : never, where the reference in the
        // pattern is the node made before the constraint was read.
        let mut a = TypeArena::new();
        let mut keys = Keys::default();
        let alias = alias_with_param(&mut a, &mut keys, "HasId", 1);
        let u = TypeParameterId::new(30, 0);
        let string = a.string();
        let placeholder = a.alloc(Type::GenericParameter(u, "U".into(), None));
        let constrained = a.alloc(Type::GenericParameter(u, "U".into(), Some(string)));
        let pattern = a.alloc(Type::Object(ObjectType::new(vec![prop("id", placeholder)])));
        let never = a.never();
        let body = a.alloc(Type::Conditional(ConditionalType {
            check_type: alias.t_node,
            extends_type: pattern,
            true_type: constrained,
            false_type: never,
            infer_params: vec![u],
            distributive_param: Some(alias.t),
        }));
        let decl = export_alias(&a, &keys, &alias, "HasId", body);
        let PNode::Conditional { infer, .. } = conditional_nodes(&decl)[0] else {
            unreachable!()
        };
        assert!(infer[0].constraint.is_some(), "the constraint is carried");

        let provider = provider_of(&[&decl]);
        let mut b = TypeArena::new();
        let mut importer = Importer::new();
        let imported = importer.import_decl(&mut b, &provider, alias.key).unwrap();
        let Type::Conditional(c) = b.get(imported).clone() else {
            panic!("a conditional")
        };
        let Type::Object(pattern) = b.get(c.extends_type).clone() else {
            panic!("an object pattern")
        };
        for reference in [pattern.properties[0].type_id, c.true_type] {
            let Type::GenericParameter(id, _, bound) = b.get(reference) else {
                panic!("a binder reference")
            };
            assert_eq!(*id, c.infer_params[0]);
            assert!(
                matches!(bound.map(|x| b.get(x)), Some(Type::String)),
                "{:?}",
                bound
            );
        }
    }

    #[test]
    fn same_named_binders_in_separate_scopes_do_not_collide() {
        let mut a = TypeArena::new();
        let mut keys = Keys::default();
        // Two declarations that both say `infer U`.
        let (_, first) = element_of(&mut a, &mut keys, "First", 1);
        let (_, second) = element_of(&mut a, &mut keys, "Second", 100);
        let key_of = |decl: &PortableDecl| {
            let PNode::Conditional { infer, .. } = conditional_nodes(decl)[0] else {
                unreachable!()
            };
            infer[0].key
        };
        assert_ne!(key_of(&first), key_of(&second));

        // Two conditionals in one declaration, each with its own `infer U`.
        let alias = alias_with_param(&mut a, &mut keys, "Both", 200);
        let never = a.never();
        let mut arms = Vec::new();
        for (n, pattern_of) in [(0u32, true), (1, false)] {
            let u = TypeParameterId::new(300 + n, 0);
            let u_node = a.alloc(Type::GenericParameter(u, "U".into(), None));
            let extends = if pattern_of {
                a.alloc(Type::Array(u_node))
            } else {
                a.alloc(Type::Object(ObjectType::new(vec![prop("value", u_node)])))
            };
            arms.push(a.alloc(Type::Conditional(ConditionalType {
                check_type: alias.t_node,
                extends_type: extends,
                true_type: u_node,
                false_type: never,
                infer_params: vec![u],
                distributive_param: Some(alias.t),
            })));
        }
        let both = a.alloc_union(arms);
        let decl = export_alias(&a, &keys, &alias, "Both", both);
        let owners: Vec<DeclKey> = conditional_nodes(&decl)
            .iter()
            .map(|n| match n {
                PNode::Conditional { infer, .. } => infer[0].key.owner,
                _ => unreachable!(),
            })
            .collect();
        assert_eq!(owners.len(), 2);
        assert_ne!(owners[0], owners[1], "each conditional is its own scope");

        let provider = provider_of(&[&decl]);
        let mut b = TypeArena::new();
        let mut importer = Importer::new();
        let imported = importer.import_decl(&mut b, &provider, alias.key).unwrap();
        let Type::Union(members) = b.get(imported).clone() else {
            panic!("a union")
        };
        let ids: Vec<TypeParameterId> = members
            .iter()
            .map(|&m| match b.get(m) {
                Type::Conditional(c) => c.infer_params[0],
                other => panic!("a conditional, got {other:?}"),
            })
            .collect();
        assert_ne!(ids[0], ids[1]);
    }

    #[test]
    fn a_conditional_with_infer_exports_the_same_after_a_round_trip() {
        let mut a = TypeArena::new();
        let mut keys = Keys::default();
        let (alias, decl) = element_of(&mut a, &mut keys, "ElementOf", 1);
        let provider = provider_of(&[&decl]);

        let mut b = TypeArena::new();
        let mut importer = Importer::new();
        let imported = importer.import_decl(&mut b, &provider, alias.key).unwrap();
        let params = importer
            .generic_params(&mut b, &provider, alias.key)
            .unwrap();
        let again = export_decl(
            &b,
            &importer,
            &DeclInput {
                key: alias.key,
                name: "ElementOf",
                kind: DeclKind::Alias,
                body: imported,
                type_params: &[TypeParamInput {
                    id: params[0].id,
                    name: "T".into(),
                    bound: None,
                    default: None,
                }],
                bases: &[],
            },
        )
        .expect("exports again");
        assert_eq!(again.sig, decl.sig, "the signature hash is the same");
        assert_eq!(again, decl, "and so is everything else");
    }

    // type DeepUnwrap<T> = T extends Promise<infer U> ? (U extends Promise<infer V> ? V : U) : T
    #[test]
    fn nested_infer_scopes_stay_independent() {
        let mut a = TypeArena::new();
        let mut keys = Keys::default();
        let alias = alias_with_param(&mut a, &mut keys, "Deep", 1);
        let u = TypeParameterId::new(10, 0);
        let v = TypeParameterId::new(20, 0);
        let u_node = a.alloc(Type::GenericParameter(u, "U".into(), None));
        let v_node = a.alloc(Type::GenericParameter(v, "V".into(), None));
        let (u_array, v_array) = (a.alloc(Type::Array(u_node)), a.alloc(Type::Array(v_node)));
        let never = a.never();
        let inner = a.alloc(Type::Conditional(ConditionalType {
            check_type: u_node,
            extends_type: v_array,
            true_type: v_node,
            false_type: u_node,
            infer_params: vec![v],
            distributive_param: Some(u),
        }));
        let outer = a.alloc(Type::Conditional(ConditionalType {
            check_type: alias.t_node,
            extends_type: u_array,
            true_type: inner,
            false_type: never,
            infer_params: vec![u],
            distributive_param: Some(alias.t),
        }));
        let decl = export_alias(&a, &keys, &alias, "Deep", outer);
        let keys_found: Vec<TypeParamKey> = conditional_nodes(&decl)
            .iter()
            .flat_map(|n| match n {
                PNode::Conditional { infer, .. } => infer.iter().map(|p| p.key).collect::<Vec<_>>(),
                _ => Vec::new(),
            })
            .collect();
        assert_eq!(keys_found.len(), 2);
        assert_ne!(keys_found[0], keys_found[1]);

        let provider = provider_of(&[&decl]);
        let mut b = TypeArena::new();
        let mut importer = Importer::new();
        let imported = importer.import_decl(&mut b, &provider, alias.key).unwrap();
        let Type::Conditional(outer) = b.get(imported).clone() else {
            panic!("a conditional")
        };
        let Type::Conditional(inner) = b.get(outer.true_type).clone() else {
            panic!("a nested conditional")
        };
        assert_eq!(outer.infer_params.len(), 1);
        assert_eq!(inner.infer_params.len(), 1);
        assert_ne!(outer.infer_params[0], inner.infer_params[0]);
        // Each branch reads its own binder.
        assert!(
            matches!(b.get(inner.true_type), Type::GenericParameter(id, _, _) if *id == inner.infer_params[0])
        );
        assert!(
            matches!(b.get(inner.false_type), Type::GenericParameter(id, _, _) if *id == outer.infer_params[0])
        );
    }
}

fn is_typed_array(name: &str) -> bool {
    matches!(
        name,
        "Int8Array"
            | "Uint8Array"
            | "Uint8ClampedArray"
            | "Int16Array"
            | "Uint16Array"
            | "Int32Array"
            | "Uint32Array"
            | "Float16Array"
            | "Float32Array"
            | "Float64Array"
            | "BigInt64Array"
            | "BigUint64Array"
    )
}
