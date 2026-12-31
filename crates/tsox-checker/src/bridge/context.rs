use oxc_span::Span;

use crate::arena::{TypeArena, TypeId};
use crate::diagnostic_messages::DiagnosticMessage;
use crate::diagnostics::{Diagnostic, Severity};
use crate::fxhash::{FxHashMap, FxHashSet};
use crate::keys::DeclKey;
use crate::namespace::TypeNamespace;
use crate::portable::{ImportSource, Importer};
use crate::semantic::SemanticQueries;
use crate::semantic::queries::RelationCache;
use crate::symbol_map::SymbolTypeMap;
use crate::types::FileId;
use crate::unit::CancelToken;
use oxc_semantic::SymbolId;

use super::narrow::{NarrowState, WriteMap};

// The shared mutable state for checking one program. Every feature module
// (expressions, statements, narrowing) takes &mut CheckContext rather than owning
// its own state, by design: one file's check stays single-threaded and simple, and the
// unit of parallelism is one independent CheckContext per file, which is how a layer of
// the module graph runs, rather than fine-grained locking inside one file's check.
// See docs/architecture.md for the fuller rationale.
pub struct DestructuredGroup {
    pub source: TypeId,
    pub members: Vec<(oxc_semantic::SymbolId, String)>,
    /// The variable the group was destructured from, when it is a plain name. Its property
    /// narrowing (`if (root.payload)`) narrows each member that reads that property.
    pub root: Option<oxc_semantic::SymbolId>,
}

#[derive(Clone, Copy)]
pub struct TypePredicate {
    // Which parameter the predicate is about.
    pub param_index: usize,
    // The `T` of `x is T`; none for a bare `asserts x`.
    pub type_id: Option<TypeId>,
    pub asserts: bool,
}

/// The symbol-space capabilities of one lexical binding. `has_type` and
/// `has_value` describe what the declaration contributes; `value_available`
/// distinguishes a real runtime binding from a value side erased by `import type`.
/// This distinguishes a type-only interface/alias (TS2693) from a class imported
/// with `import type` (both sides exist, but the value side was erased, TS1361).
#[derive(Clone, Copy, Debug, Default)]
pub struct SymbolCapabilities {
    pub has_type: bool,
    pub has_value: bool,
    pub value_available: bool,
}

pub struct CheckContext<'ast, 'src> {
    pub arena: TypeArena,
    pub namespace: TypeNamespace<'ast>,
    pub symbols: SymbolTypeMap,
    pub diagnostics: Vec<Diagnostic>,
    pub file_name: &'src str,
    // The source text of the unit being checked, for a message that quotes it (empty until set).
    pub source_text: &'src str,
    // True only when the project is known to declare no `JSX.IntrinsicElements`; an intrinsic
    // JSX element is then implicitly any (TS7026). Stays false when that is not known.
    pub jsx_intrinsics_absent: bool,
    // The compiler options this unit is checked under (see check_options.rs).
    pub options: crate::check_options::CheckOptions,
    /// The options this unit has read (see `CheckContext::option`).
    pub options_read: std::cell::Cell<crate::check_options::OptionReads>,
    #[cfg(feature = "insight-effects")]
    /// Experiment: discarded calls read from the checked types (`insight-effects` feature).
    pub typed_calls: Vec<crate::bridge::experiments::typed::TypedCall>,
    #[cfg(feature = "insight-effects")]
    /// Experiment: the result type of every call expression, keyed by its callee's start.
    pub call_results: Vec<(u32, crate::arena::TypeId)>,
    #[cfg(feature = "insight-effects")]
    /// Experiment: the checked type of every callee, keyed by its start.
    pub call_callees: Vec<(u32, crate::arena::TypeId)>,
    #[cfg(feature = "insight-effects")]
    /// Experiment: for each value import, the local name's position and the exporting declarations.
    pub import_origins: Vec<(u32, Vec<DeclKey>)>,
    /// The effect record of each named function, by its name. Empty unless the effect layer ran.
    pub export_effects: Vec<(String, tsox_types::portable::ExportEffects)>,
    /// Constant members of the enums declared so far: (enum, member, value), in source order.
    /// Reads the backward flow walk narrowed: (variable name, type), in the order they were read.
    pub flow_reads: Vec<(Box<str>, crate::arena::TypeId)>,
    pub enum_values: Vec<(Box<str>, Box<str>, tsox_model::ConstValue)>,
    /// Every member name of every enum declared so far, as written, whether or not its members
    /// evaluate: an enum with one member that does not evaluate still names its other members.
    pub enum_member_names: Vec<(Box<str>, Box<str>)>,

    pub narrow: NarrowState,

    // What the structural flow pass found: dead statements, falling-through clauses and reads of
    // variables that may be unassigned. Computed once, before any body is checked, because the
    // identifier check reads it.
    pub flow: crate::reachability::Reachability,

    // The symbols of functions declared with a `never` return type in this file. A call to one
    // ends control flow, so `if (x === undefined) fail()` makes the consequent leave the flow:
    // narrowing then drops the `undefined` arm of `x` on the fall-through. Set once in
    // `analyze_flow`; read by the ctx-aware `statement_leaves_flow`.
    pub never_functions: std::collections::HashSet<oxc_semantic::SymbolId>,
    // Whether a class's first declaration is abstract, by symbol: merged declarations of one name
    // take their abstractness from the first, as tsc does.
    pub abstract_classes: super::journal::TrialMap<SymbolId, bool, crate::fxhash::FxBuildHasher>,

    // What the checker knows about each function's return type, by where the function starts:
    // the declared type if it has an annotation, and the types its body returned when this
    // checker collected them. The return-path report pairs these with the flow's facts.
    pub function_returns: super::journal::TrialMap<u32, FunctionReturn>,
    /// What each unannotated class method returns and property starts with, for declaration
    /// emit only: their types stay what they were declared as for checking.
    pub method_returns: super::journal::TrialMap<u32, Vec<TypeId>>,

    // The backward flow walk that answers reads of variables. Set for every checked file.
    pub flow_walk: Option<Box<super::flow_walk::FlowWalk<'ast>>>,

    // Memoizes is_subtype, is_assignable and is_disjoint answers by relation and the
    // exact TypeId pair asked about, for the lifetime of this one file's check. The
    // pair is ordered, never symmetrized for subtyping: subtyping is not symmetric
    // (see subtyping.rs), so (a, b) and (b, a) are independent entries.
    //
    // The cache is tied to the arena's generation (see RelationCache). Resolving a
    // declaration's Ref with TypeArena::resolve_ref changes what an existing id means,
    // and the next query drops every answer from before it, so nothing stale can be
    // read back.
    //
    // This only catches repeats of the *same* TypeId pair. alloc() reuses one TypeId
    // for identical anonymous composites (so the same-shaped object literal at two
    // call sites shares an entry here), but a named type, a union or a
    // declaration's Ref has its own id and its own entries even when it
    // matches another by shape. What it does catch: the same subterm pair reached from
    // different branches of one recursive object or union comparison, and the
    // (candidate, existing) pairs generic inference compares, so a call like
    // `allSame(1, 2, ..., 8)` computes each pair once.
    //
    // type_annotation::check_type_argument_constraint does not use it, because that
    // function receives only the namespace and the arena, not this context. The
    // generation check would make a cached answer safe there too; it stays uncached
    // because threading the cache through a resolution-time call has not been needed.
    pub relation_cache: RelationCache,

    pub current_return_type: Option<TypeId>,
    // True while the body of an `async` function is walked. What its `return` statements
    // give is checked against the awaited type, since the annotation says Promise<T> but
    // the body returns a T.
    pub current_return_async: bool,
    // Problem: a function with no return annotation has no declared type to check its
    // `return` statements against, and none to give its callers.
    // Picked: while such a function's body is walked, every returned type lands here,
    // and enter_return_scope / leave_return_scope keep it per function, so a nested
    // function, arrow or method never adds its returns to the enclosing one.
    // Cost: a caller checked before the body is walked sees the placeholder `any`.
    pub inferred_returns: Option<Vec<TypeId>>,

    // Problem: a function with no return annotation takes its return type from its body,
    // and a call to another such function inside a `return` needs that function's type
    // too. Two functions that each need the other's have no answer, and the placeholder
    // `any` they get was passed off as one without a word.
    // Picked: while an unannotated function's `return` expressions are checked, each call
    // to a function declaration is noted as an edge from that function to the callee. A
    // cycle among those edges is reported once for each function on it (TS7023).
    // Cost: only calls by name to a function declared in the same file are seen. A call
    // through an import, a method or a variable is not, so a cycle through one is not
    // reported and still reads as `any`.
    pub return_reads: ReturnReads,

    // Variables read before the walk reaches them, resolved on demand (see lazy.rs).
    pub lazy: super::lazy::LazyResolver<'ast>,

    // Inferred signatures for anonymous default function declarations, keyed by their
    // source start offset. They have no SymbolId, but their bodies still need checking
    // before the portable export table is written.
    pub exported_function_types:
        super::journal::TrialMap<u32, TypeId, crate::fxhash::FxBuildHasher>,

    pub current_class_instance: Option<TypeId>,
    /// Identities (see `class_identity`) of the classes whose bodies enclose the code being
    /// checked, innermost last. A `private` member is reachable only while its class is here.
    pub current_class_ids: Vec<u64>,
    // Top-level classes whose constructor is `private` or `protected`, for TS2673 and TS2674.
    pub(super) constructor_access: Vec<super::accessibility::ConstructorAccess>,
    /// Checking the body of a constructor, where a `readonly` member of `this` may be assigned.
    pub in_constructor: bool,
    /// Abstract member names per top-level class: implementing one needs no `override`.
    pub abstract_members: super::journal::TrialMap<String, std::collections::HashSet<String>>,
    /// Static member names per top-level class, inherited ones included: a static member that
    /// redeclares one needs `override` under `noImplicitOverride` (TS4114).
    pub static_members: super::journal::TrialMap<String, std::collections::HashSet<String>>,
    /// Names already compared with `==` or `===`: such a comparison narrows the name for the
    /// code after it, so a later literal comparison is not judged on the declared literal type.
    pub compared_names: super::journal::TrialSet<String>,
    /// Subset of `compared_names` whose most recent comparison was a tautology — both operands
    /// the same literal (or the variable's own literal value), making the comparison always
    /// true. Code after `if (x == 1) { break; }` when `x: 1` is unreachable, and tsc silences a
    /// later `x == 2` there. tsox's flow narrowing does not narrow a literal to `never`, so this
    /// set carries that signal forward for the next comparison of the same name.
    pub tautology_compared_names: super::journal::TrialSet<String>,
    // The start offsets of the `switch` statements whose cases cover every value of their
    // discriminant. The flow is run again with these before the return-path and unassigned
    // reports are made (see unreachable_code::check_unreachable_code).
    pub exhaustive_switches: super::journal::TrialSet<u32>,
    /// Start offsets of comma expressions that are the callee of an indirect call, `(0, o.f)()`,
    /// whose unused left side tsc does not report (its `isIndirectCall`).
    pub indirect_call_sequences: super::journal::TrialSet<u32>,
    pub expandos: super::journal::TrialMap<SymbolId, Vec<String>>,
    // The annotated type of the first `var` declaration of each symbol, for TS2403.
    pub var_annotations: super::journal::TrialMap<oxc_semantic::SymbolId, TypeId>,
    /// Variables whose first declaration was written with `export`.
    pub exported_vars: std::collections::HashSet<oxc_semantic::SymbolId>,
    // The library's type of each `var` global this script file declares again.
    pub lib_var_types: super::journal::TrialMap<String, TypeId>,
    // True while the declaration behind an `export` is checked.
    pub in_export_declaration: bool,
    // True while a loop body is walked only to find the state its head settles on.
    pub loop_probe: bool,
    // How often each expression is inferred (see infer_count.rs).
    pub(super) inferred: super::infer_count::InferCount,
    // Trials open now, what their conditional arms replaced, and the answers narrowing may
    // reuse (see speculate.rs).
    pub(super) trials: u32,
    pub(super) results: crate::fxhash::FxHashMap<(u32, u32), super::speculate::Inferred>,
    /// The spans of the operands of the binary operation being checked, for the diagnostics that
    /// belong to one operand (TS2362 on the left, TS2363 on the right).
    pub operand_spans: Option<(oxc_span::Span, oxc_span::Span)>,
    // The compound operator (`+=`) a binary check stands in for, so the message names the
    // operator the source wrote, as tsc does. `None` for a plain binary expression.
    pub compound_operator: Option<&'static str>,
    /// Set while a bracket access with a literal key is looked up like a property read.
    pub bracket_access: bool,

    // True while checking the body of a function whose `this` has no type at all:
    // a plain function expression with no `this` parameter and no contextual
    // type. A `this` used there is an implicit any, which tsc reports under
    // noImplicitThis. Left false everywhere else, including object literal
    // methods (whose `this` is the literal) and any function this checker cannot
    // yet prove has no contextual `this`, so those stay silent.
    pub implicit_this: bool,

    // A one-shot request from the caller of infer_function_expression_type: the
    // very next function expression checked is known to have no contextual
    // `this`, so its body should run with implicit_this set. Consumed on entry.
    pub next_function_has_no_this: bool,
    // Set while a pattern is bound from a type the program wrote (an annotated parameter or
    // declarator): only then is a default inside the pattern checked against the type of the
    // name it supplies. A type inferred from an initializer is not one tsc holds a default to.
    pub check_pattern_defaults: bool,
    // The type the call or `new` expression being checked is expected to produce, handed
    // from infer_expression_type to check_callable (which reads it before any argument is
    // inferred, since an argument's own call would overwrite it). Used as low-priority
    // evidence for type parameters that only the return type mentions.
    pub call_return_context: Option<TypeId>,
    // The declared type the very next expression is being checked against, handed down by
    // a caller that has one (an annotated variable, a return type, a parameter). Only an
    // object or array literal reads it, to keep a literal property whose declared type is
    // a literal; infer_expression_type takes it on entry, so it never reaches a deeper
    // expression by accident.
    pub contextual: Option<TypeId>,
    /// Set while the operand of `as const` is inferred: literals are kept, arrays become tuples.
    pub const_context: bool,

    // The type of each branch of every conditional expression checked so far, by the
    // expression's start offset. tsc reports a ternary that does not fit its target
    // once per branch that does not fit; the branches' types cannot be recovered from
    // the union the whole expression has, and inferring them again would report their
    // own errors twice, so they are kept when they are first inferred.
    pub conditional_arms: super::journal::TrialMap<u32, (TypeId, TypeId)>,

    // The label of a `label: while (...)` waiting for its loop, so a `continue label` can
    // find the loop. Set by the labeled statement and consumed by the loop it labels.
    pub pending_loop_label: Option<String>,

    // Where each variable is written, collected once per file by check_top_level. Empty
    // until then, which makes every loop and closure behave as if nothing were assigned.
    pub writes: WriteMap,

    // Set when a unit is checked under a token. The flag is read once every
    // CANCEL_CHECK_INTERVAL statements rather than on each one, because statements are
    // the hottest thing the walker visits and an atomic load per statement would show.
    // Once it has seen the token cancelled, `cancelled` stays true and every later
    // statement returns at once, which unwinds the walk without a panic or an error type
    // threaded through every checker function.
    pub cancel: Option<CancelToken>,
    pub cancelled: bool,
    // Set when a caller asked what type is at an offset (see probe.rs). Expressions that
    // hold the offset offer their type to it as they are typed.
    pub probe: Option<super::probe::ProbeState>,
    // Set once the stack guard has stopped a descent, so one file gives one diagnostic
    // for it however many branches of the nesting hit the limit.
    pub(super) nesting_reported: bool,
    pub(super) statements_seen: u32,

    // Where this file's imports come from, when it is checked as part of a project. None
    // for a single-file check, which then leaves its import declarations alone.
    pub imports: Option<&'src dyn ImportSource>,
    // `imports.global_value_names()`, which reads every global's declaration: asked for once
    // a unit, however many names it cannot resolve.
    pub project_value_names: std::cell::OnceCell<Vec<String>>,
    // Rebuilds the imported declarations in this check's arena. One per check: it
    // remembers which slot stands for which key, so two uses of an imported declaration
    // share one id, and it is the key resolver for anything imported that the file
    // exports again.
    pub importer: Importer,
    // Each imported local name and the declarations it was bound to, so `export { X }`
    // of an import can be answered with the key the declaration already has. Only ever
    // looked up by name, never walked.
    pub imported_names: FxHashMap<String, Vec<DeclKey>>,
    // The instance types of imported classes, as the importer made them: what a class's
    // constructor returns until a merged interface changes the type bound to its name.
    pub class_instances: std::collections::HashSet<TypeId>,
    // The overload signatures of a function, in the order written: `function f(a: string): number;
    // function f(a: number): string; function f(a: any): any {}` has two, and callers see only
    // them. The implementation's own signature is kept apart, because the body is checked against
    // it and it is not part of what a caller can call.
    // What a function that returns `x is T` or `asserts x [is T]` says about its argument.
    pub type_predicates: super::journal::TrialMap<oxc_semantic::SymbolId, TypePredicate>,
    // `const { kind, a } = x` where `x` is a union: narrowing `kind` narrows `a` too.
    pub destructured_groups: Vec<DestructuredGroup>,
    // `const isString = typeof x === "string"`: what the condition narrows on each edge, for a later
    // `if (isString)` (control flow analysis of aliased conditions).
    /// `const kind = obj.kind` / `const { kind } = obj`: the name stands for the property of a
    /// variable nothing assigns to, so testing it narrows that variable (tsc's aliased discriminant).
    pub discriminant_aliases:
        super::journal::TrialMap<oxc_semantic::SymbolId, (oxc_semantic::SymbolId, String)>,
    /// Type guards that are methods, by method name; see `narrow/method_guards.rs`.
    pub method_guards: super::journal::TrialMap<String, crate::bridge::narrow::MethodGuard>,
    pub aliased_conditions: super::journal::TrialMap<
        oxc_semantic::SymbolId,
        (
            crate::bridge::narrow::NarrowState,
            crate::bridge::narrow::NarrowState,
        ),
    >,
    pub destructured_index: super::journal::TrialMap<oxc_semantic::SymbolId, (usize, String)>,
    pub overload_signatures: super::journal::TrialMap<oxc_semantic::SymbolId, Vec<TypeId>>,
    pub implementation_signatures: super::journal::TrialMap<oxc_semantic::SymbolId, TypeId>,
    // The imported bindings that are functions, by symbol, with the declarations they were
    // bound to. A call to one inside a return expression is noted in `return_reads`.
    pub imported_function_symbols: FxHashMap<SymbolId, Vec<DeclKey>>,

    // How many ambient blocks (`declare namespace`, `declare module "x" { }`) the walker
    // is inside. Zero outside any. tsc treats every declaration in such a block as ambient
    // without its own `declare`, so a class there has no property initializers to demand
    // (TS2564) and a private member of it is not an implicit-any report (TS7006).
    pub ambient_depth: u32,

    /// Global value bindings exposed by `export as namespace` in a project dependency.
    /// These are consulted only when Oxc has no lexical symbol for the identifier, so a
    /// local declaration still shadows a UMD global normally.
    pub global_values: FxHashMap<String, TypeId>,

    // Where a missing name has been reported so far: tsc looks for a spelling suggestion only
    // for the first ten of them.
    pub unresolved_name_sites: std::collections::HashSet<u32>,

    /// Separate type/value-space capabilities for lexical symbols, both local and
    /// imported. Kept by SymbolId rather than spelling so shadowing and aliases stay correct.
    pub symbol_capabilities: FxHashMap<SymbolId, SymbolCapabilities>,

    /// Local names imported with `import type` whose declaration has a value side (a class,
    /// enum, function, variable, or a whole `import type * as ns`). Oxc does not bind a
    /// value-position reference to a type-only import, so such a reference arrives without a
    /// symbol; this is how it is told apart from a name that is simply undeclared (TS1361).
    pub type_only_value_names: std::collections::HashSet<String>,
}

impl CheckContext<'_, '_> {
    /// Runs `work` as part of a trial, so that what it infers again is counted against it.
    pub(super) fn during<R>(
        &mut self,
        site: super::infer_count::InferSite,
        work: impl FnOnce(&mut Self) -> R,
    ) -> R {
        let outer = std::mem::replace(&mut self.inferred.site, site);
        let result = work(self);
        self.inferred.site = outer;
        result
    }
}

const CANCEL_CHECK_INTERVAL: u32 = 32;

// What a function body replaces on entry and gives back on exit, so the two pieces
// of return bookkeeping can never be restored out of step with each other.
pub struct ReturnScope {
    outer_type: Option<TypeId>,
    outer_inferred: Option<Vec<TypeId>>,
    outer_async: bool,
    outer_owner: Option<SymbolId>,
}

// The record of which function declarations an unannotated function's return expressions
// call (see `CheckContext::return_reads`).
#[derive(Default)]
pub struct ReturnReads {
    marks: Vec<[usize; 6]>,
    // The function whose return type is being inferred from the body being walked. None in
    // any nested function, arrow or method, which has its own scope and its own answer.
    pub owner: Option<SymbolId>,
    // True while the expression of a `return` statement is being checked.
    pub in_return_expression: bool,
    // The call graph as two adjacency maps (callers to callees and back) with a set for the
    // membership test, so a walk costs the edges it visits and not the edges there are.
    edge_set: super::journal::TrialSet<(SymbolId, SymbolId), crate::fxhash::FxBuildHasher>,
    succ: super::journal::TrialMap<SymbolId, Vec<SymbolId>, crate::fxhash::FxBuildHasher>,
    pred: super::journal::TrialMap<SymbolId, Vec<SymbolId>, crate::fxhash::FxBuildHasher>,
    // The same record for calls to imported functions: the declarations a call reaches.
    imported_by: super::journal::TrialMap<
        SymbolId,
        std::collections::BTreeSet<DeclKey>,
        crate::fxhash::FxBuildHasher,
    >,
    names: super::journal::TrialMap<SymbolId, (String, Span), crate::fxhash::FxBuildHasher>,
    reported: super::journal::TrialSet<SymbolId, crate::fxhash::FxBuildHasher>,
}

impl ReturnReads {
    // A call by name to the function declaration `callee`, seen where it can affect the
    // return type of the function being inferred.
    pub fn note_call(&mut self, callee: SymbolId) {
        if !self.in_return_expression {
            return;
        }
        if let Some(owner) = self.owner
            && self.edge_set.insert((owner, callee))
        {
            self.succ.get_or_default(owner).push(callee);
            self.pred.get_or_default(callee).push(owner);
        }
    }

    // A call by name to an imported function, seen where it can affect the return type of the
    // function being inferred. The project joins these across files (see `cross_file`).
    pub fn note_imported_call(&mut self, callees: &[DeclKey]) {
        if !self.in_return_expression {
            return;
        }
        if let Some(owner) = self.owner {
            self.imported_by
                .get_or_default(owner)
                .extend(callees.iter().copied());
        }
    }

    // Every inferred function that reaches an imported function, with the name and place to
    // report it at, the imported declarations it reaches (through functions of its own file
    // too), and whether the file already reported it as part of a circle of its own.
    pub fn cross_file(&self) -> Vec<(SymbolId, String, Span, Vec<DeclKey>, bool)> {
        let mut out = Vec::new();
        for (symbol, (name, span)) in &self.names {
            let mut seen: FxHashSet<SymbolId> = FxHashSet::default();
            seen.insert(*symbol);
            let mut pending = vec![*symbol];
            let mut callees: std::collections::BTreeSet<DeclKey> = Default::default();
            while let Some(node) = pending.pop() {
                if let Some(keys) = self.imported_by.get(&node) {
                    callees.extend(keys.iter().copied());
                }
                for to in self.succ.get(&node).into_iter().flatten() {
                    if seen.insert(*to) {
                        pending.push(*to);
                    }
                }
            }
            if callees.is_empty() {
                continue;
            }
            let callees: Vec<DeclKey> = callees.into_iter().collect();
            out.push((
                *symbol,
                name.clone(),
                *span,
                callees,
                self.reported.contains(symbol),
            ));
        }
        out.sort_by_key(|entry| entry.2.start);
        out
    }

    pub fn note_owner(&mut self, symbol: SymbolId, name: &str, span: Span) {
        self.owner = Some(symbol);
        self.names
            .get_or_insert_with(symbol, || (name.to_string(), span));
    }

    // The functions on a cycle through `symbol` that have not been reported yet, with the
    // name and place to report each at. Empty when `symbol` is on no cycle.
    pub fn take_cycle(&mut self, symbol: SymbolId) -> Vec<(String, Span)> {
        // A function nothing calls, or that calls nothing, is on no cycle.
        if !self.succ.contains_key(&symbol) || !self.pred.contains_key(&symbol) {
            return Vec::new();
        }
        let reach = |from: SymbolId, forward: bool| -> Vec<SymbolId> {
            let graph = if forward { &self.succ } else { &self.pred };
            let mut seen: FxHashSet<SymbolId> = FxHashSet::default();
            let mut order: Vec<SymbolId> = Vec::new();
            let mut pending = vec![from];
            while let Some(node) = pending.pop() {
                for next in graph.get(&node).into_iter().flatten() {
                    if seen.insert(*next) {
                        order.push(*next);
                        pending.push(*next);
                    }
                }
            }
            order
        };
        let ahead = reach(symbol, true);
        let behind: FxHashSet<SymbolId> = reach(symbol, false).into_iter().collect();
        let mut found = Vec::new();
        for member in ahead.into_iter().filter(|node| behind.contains(node)) {
            if !self.reported.insert(member) {
                continue;
            }
            if let Some((name, span)) = self.names.get(&member) {
                found.push((name.clone(), *span));
            }
        }
        found.sort_by_key(|(_, span)| span.start);
        found
    }
}

/// What the checker knows about one function's return type, for the return-path report.
#[derive(Clone, Debug)]
pub struct FunctionReturn {
    /// The annotation, with an async function's `Promise<T>` already read as `T`. `None` when
    /// the function has no annotation, or has one the checker could not resolve.
    pub declared: Option<TypeId>,
    /// The types the body returned, when this checker collected them (a function with no
    /// annotation that it infers). `None` when it did not, and nothing is said about the
    /// inferred type then.
    pub returned: Option<Vec<TypeId>>,
}

impl<'ast, 'src> CheckContext<'ast, 'src> {
    /// The value of one compiler option, recording that this unit read it. Every read of an
    /// option goes through here (a test greps for direct `.options.` reads), so the unit's
    /// `options_read` is exactly the options its answer can depend on.
    pub fn option(&self, field: crate::check_options::OptionField) -> bool {
        let mut reads = self.options_read.get();
        reads.insert(field);
        self.options_read.set(reads);
        self.options.get(field)
    }

    /// Tells the flow shadow what was just assigned, so its walk can apply the same narrowing at
    /// the assignment node. Nothing happens when the shadow is off.
    pub fn flow_note_assignment(&mut self, node_index: u32, declared: TypeId, assigned: TypeId) {
        if let Some(flow_walk) = self.flow_walk.as_mut() {
            flow_walk.note_assignment(node_index, declared, assigned);
        }
    }

    pub fn note_function_return(
        &mut self,
        key: u32,
        declared: Option<TypeId>,
        is_async: bool,
        returned: Option<Vec<TypeId>>,
    ) {
        // An async function's annotation is `Promise<T>` and it is `T` that must be returned. When
        // the annotation is not a `Promise<...>` this checker can read (it resolves to an empty
        // object while the standard library's Promise is not modelled), the type is not known.
        let declared = declared.and_then(|ty| {
            if !is_async {
                return Some(ty);
            }
            match self.arena.app_parts(ty) {
                Some(("Promise", [inner])) => Some(*inner),
                _ => None,
            }
        });
        self.function_returns
            .insert(key, FunctionReturn { declared, returned });
    }

    // `infer` is true only for a function declaration with no return annotation, the one
    // place that collects what its body returns. Every other function leaves the
    // collection off, which also hides the enclosing function's list from its body.
    pub fn enter_return_scope(&mut self, return_type: Option<TypeId>, infer: bool) -> ReturnScope {
        ReturnScope {
            outer_type: std::mem::replace(&mut self.current_return_type, return_type),
            outer_inferred: std::mem::replace(&mut self.inferred_returns, infer.then(Vec::new)),
            outer_async: std::mem::replace(&mut self.current_return_async, false),
            outer_owner: self.return_reads.owner.take(),
        }
    }

    // enter_return_scope for a function that may be `async`. The annotation of an async
    // function is Promise<T>, but its body returns a T, so the body is checked against T.
    pub fn enter_function_return_scope(
        &mut self,
        declared: Option<TypeId>,
        infer: bool,
        is_async: bool,
    ) -> ReturnScope {
        let expected = declared.map(|ty| if is_async { self.promised_type(ty) } else { ty });
        // A generator's `return` is checked against the iterator's return type argument, not
        // against the iterator type itself, and the iteration protocol is not modelled far
        // enough to take it apart: a function annotated with one is not checked at `return`.
        let expected = expected.filter(|&ty| {
            !matches!(
                self.arena.app_parts(ty),
                Some((
                    "Generator"
                        | "AsyncGenerator"
                        | "IterableIterator"
                        | "AsyncIterableIterator"
                        | "Iterator"
                        | "AsyncIterator"
                        | "Iterable"
                        | "AsyncIterable",
                    _
                ))
            )
        });
        let scope = self.enter_return_scope(expected, infer);
        self.current_return_async = is_async;
        scope
    }

    // `Promise<T>` as T; any other type is left as it is.
    pub fn promised_type(&self, declared: TypeId) -> TypeId {
        match self.arena.app_parts(declared) {
            Some(("Promise", [inner])) => *inner,
            _ => declared,
        }
    }

    // What `await` gives for a type: every Promise layer comes off.
    pub fn awaited_type(&self, ty: TypeId) -> TypeId {
        let mut ty = ty;
        while let Some(("Promise", [inner])) = self.arena.app_parts(ty) {
            ty = *inner;
        }
        ty
    }

    // Restores the enclosing function's state and hands back the types this function
    // returned (empty unless it was entered with `infer`).
    pub fn leave_return_scope(&mut self, scope: ReturnScope) -> Vec<TypeId> {
        self.current_return_type = scope.outer_type;
        self.current_return_async = scope.outer_async;
        self.return_reads.owner = scope.outer_owner;
        std::mem::replace(&mut self.inferred_returns, scope.outer_inferred).unwrap_or_default()
    }

    // Takes an arena the caller already owns, so a session can hand the same
    // allocation to each check in turn. The arena must already be cleared: this does
    // not reset it, because the caller is the one who knows whether it is reusing one.
    pub fn with_arena_and_file_id(file_name: &'src str, file_id: FileId, arena: TypeArena) -> Self {
        Self {
            arena,
            namespace: TypeNamespace::with_file_id(file_id),
            symbols: SymbolTypeMap::new(),
            diagnostics: Vec::new(),
            file_name,
            source_text: "",
            jsx_intrinsics_absent: false,
            options: crate::check_options::CheckOptions::default(),
            options_read: std::cell::Cell::new(crate::check_options::OptionReads::none()),
            #[cfg(feature = "insight-effects")]
            typed_calls: Vec::new(),
            #[cfg(feature = "insight-effects")]
            call_results: Vec::new(),
            #[cfg(feature = "insight-effects")]
            call_callees: Vec::new(),
            #[cfg(feature = "insight-effects")]
            import_origins: Vec::new(),
            export_effects: Vec::new(),
            flow_reads: Vec::new(),
            enum_values: Vec::new(),
            enum_member_names: Vec::new(),
            narrow: NarrowState::new(),
            flow: crate::reachability::Reachability::default(),
            never_functions: std::collections::HashSet::new(),
            abstract_classes: Default::default(),
            function_returns: Default::default(),
            method_returns: Default::default(),
            flow_walk: None,
            relation_cache: RelationCache::default(),
            probe: None,
            current_return_type: None,
            current_return_async: false,
            inferred_returns: None,
            return_reads: ReturnReads::default(),
            lazy: super::lazy::LazyResolver::default(),
            exported_function_types: Default::default(),
            current_class_instance: None,
            current_class_ids: Vec::new(),
            constructor_access: Vec::new(),
            in_constructor: false,
            compared_names: Default::default(),
            tautology_compared_names: Default::default(),
            exhaustive_switches: Default::default(),
            indirect_call_sequences: Default::default(),
            expandos: Default::default(),
            var_annotations: Default::default(),
            exported_vars: Default::default(),
            lib_var_types: Default::default(),
            in_export_declaration: false,
            loop_probe: false,
            inferred: Default::default(),
            trials: 0,
            results: Default::default(),
            operand_spans: None,
            compound_operator: None,
            abstract_members: Default::default(),
            static_members: Default::default(),
            bracket_access: false,
            implicit_this: false,
            next_function_has_no_this: false,
            check_pattern_defaults: false,
            call_return_context: None,
            contextual: None,
            const_context: false,
            conditional_arms: Default::default(),
            pending_loop_label: None,
            writes: WriteMap::default(),
            cancel: None,
            cancelled: false,
            nesting_reported: false,
            statements_seen: 0,
            imports: None,
            project_value_names: Default::default(),
            importer: Importer::new(),
            imported_names: FxHashMap::default(),
            class_instances: std::collections::HashSet::new(),
            type_predicates: Default::default(),
            destructured_groups: Vec::new(),
            discriminant_aliases: Default::default(),
            method_guards: Default::default(),
            aliased_conditions: Default::default(),
            destructured_index: Default::default(),
            overload_signatures: Default::default(),
            implementation_signatures: Default::default(),
            imported_function_symbols: FxHashMap::default(),
            ambient_depth: 0,
            global_values: FxHashMap::default(),
            unresolved_name_sites: Default::default(),
            symbol_capabilities: FxHashMap::default(),
            type_only_value_names: std::collections::HashSet::new(),
        }
    }

    // True once the unit has been cancelled; the statement walker asks before each
    // statement and stops when it is.
    pub fn should_stop(&mut self) -> bool {
        if self.cancelled {
            return true;
        }
        self.statements_seen = self.statements_seen.wrapping_add(1);
        if self.statements_seen.is_multiple_of(CANCEL_CHECK_INTERVAL)
            && self.cancel.as_ref().is_some_and(CancelToken::is_cancelled)
        {
            self.cancelled = true;
        }
        self.cancelled
    }

    // Problem: a type declared in the namespace being checked was written `Test.ILineTokens`
    // in a message, where tsc writes `ILineTokens`: inside a namespace its members are
    // reachable by their short name, and tsc prints the shortest name that resolves there.
    // Picked: drop every enclosing namespace prefix from the finished text, a prefix only
    // when it starts a name (not when it ends another identifier or path).
    // Cost: a member of an enclosing namespace that a local name hides would also lose its
    // prefix, which tsc keeps.
    fn message_text(&self, code: crate::diagnostic_codes::DiagnosticCode, text: String) -> String {
        let mut text = if relation_error_code(code) {
            relation_names(&text)
        } else {
            text
        };
        let mut prefixes: Vec<&String> = self.namespace.scope_prefixes().iter().collect();
        prefixes.sort_by_key(|prefix| std::cmp::Reverse(prefix.len()));
        for prefix in prefixes {
            let needle = format!("{prefix}.");
            let mut out = String::with_capacity(text.len());
            let mut rest = text.as_str();
            while let Some(at) = rest.find(&needle) {
                let before = rest[..at].chars().next_back();
                let starts_a_name = before
                    .is_none_or(|c| !(c.is_alphanumeric() || c == '_' || c == '$' || c == '.'));
                out.push_str(&rest[..at]);
                if !starts_a_name {
                    out.push_str(&needle);
                }
                rest = &rest[at + needle.len()..];
            }
            out.push_str(rest);
            text = out;
        }
        text
    }

    // Called where the stack guard says a recursive walk must stop: reports once per file
    // and hands back the error type, so the caller carries on with an unknown type. It is a
    // warning, like the other "not checked" notices, because the code is fine and has no tsc
    // counterpart: an error would fail the run and show up as an extra error in a compare.
    /// Records a value's declared type and makes it nameable from a type position, so
    /// `typeof name` in an annotation reads it (see type_annotation::typeof_value_name).
    /// The first declaration of a name wins: the declare pass runs over the top level
    /// before any body is walked, so a local of the same name never replaces the file's.
    pub fn declare_value(
        &mut self,
        symbol_id: oxc_semantic::SymbolId,
        name: &str,
        type_id: TypeId,
    ) {
        self.symbols.declare(symbol_id, type_id);
        let query = crate::type_annotation::typeof_value_name(name);
        if !self.namespace.contains(&query) {
            self.namespace.insert_resolved(&query, type_id);
        }
    }

    pub fn nesting_too_deep(&mut self, span: Span) -> TypeId {
        if !self.nesting_reported {
            self.nesting_reported = true;
            self.warning(
                crate::diagnostic_messages::messages::nesting_too_deep(),
                span,
            );
        }
        self.arena.error()
    }

    // Reports the same code at the same start only once. For a check that inference can reach
    // more than once for one node (a callback inferred again for each overload, say).
    pub fn error_once(&mut self, message: DiagnosticMessage, span: Span) {
        let code = message.code;
        if self
            .diagnostics
            .iter()
            .any(|d| d.code == code && d.start == span.start)
        {
            return;
        }
        self.error(message, span);
    }

    pub fn error(&mut self, mut message: DiagnosticMessage, span: Span) {
        // A comparison that ran out of its budget fails, and tsc reports that as TS2859 in
        // place of the mismatch it would otherwise give.
        if matches!(message.code.tsc_code(), Some(2322 | 2345))
            && let Some((source, target)) = crate::subtyping::take_relation_overflow()
        {
            message = crate::diagnostic_messages::messages::excessive_complexity(
                &crate::type_display::display_type(&self.arena, source),
                &crate::type_display::display_type(&self.arena, target),
            );
        }
        let text = well_known_symbols_as_written(self.message_text(message.code, message.text));
        if matches!(message.code.tsc_code(), Some(2322 | 2345)) && judged_unevaluated_type(&text) {
            return;
        }
        self.diagnostics.push(Diagnostic {
            severity: Severity::Error,
            code: message.code,
            message: text,
            file_name: self.file_name.to_string(),
            start: span.start,
            end: span.end,
        });
    }

    // The seam between AST-facing bridge code and the semantic core. Bridge code
    // calls ctx.semantic().is_assignable(...) instead of reaching into subtyping
    // directly, so a TypeScript assignability rule that is not plain structural
    // subtyping has one place to live without changing call sites. Excess property
    // checks are not one of them: they need the literal's syntax, so they run after this
    // check has passed (see expressions/excess.rs).
    //
    // Takes &mut self (not &self) because SemanticQueries carries a mutable
    // handle to relation_cache alongside the arena. Field-level destructuring
    // here borrows the two fields disjointly, but that disjointness is only
    // visible inside this function body; past this call boundary the returned
    // SemanticQueries opaquely holds part of `self`, so callers cannot access
    // ctx.arena or ctx.relation_cache directly while a SemanticQueries from this
    // call is still alive. In practice this means any TypeId needed as an
    // argument (e.g. ctx.arena.number()) must be read into a local *before*
    // calling ctx.semantic(), not inline as part of the same expression.
    pub fn semantic(&mut self) -> SemanticQueries<'_> {
        SemanticQueries::new(&self.arena, &mut self.relation_cache)
    }

    // Problem: `<T>(x: T) => T` passed where `(x: number) => number` is expected was
    // rejected, because the comparison sees an unbound T against number. tsc first
    // instantiates the generic source against the target's parameter types.
    // Picked: infer the source's own type parameters from the target's parameter types,
    // fill any left over from their default, constraint or unknown, and compare the
    // instantiated signature. Only the check sees the instantiated type; messages keep
    // the declared one.
    // Cost: only a generic function at the top of the comparison is instantiated, not one
    // nested inside an object property or a union member, and a generic target is
    // compared as it is.
    pub fn is_assignable_instantiating(&mut self, source: TypeId, target: TypeId) -> bool {
        let source = self.instantiate_generic_source(source, target);
        let source = self.library_view(source, target);
        self.semantic().is_assignable(source, target)
    }

    // A primitive or an array has the members its library interface declares (`length`, `join`,
    // ...). Compared with an object type that has members, it is compared as that interface's
    // instance (`Array<number>` for `number[]`), so those members are the ones checked. An
    // object target with no members, and every other source, are compared as they are.
    pub(in crate::bridge) fn library_view(&mut self, source: TypeId, target: TypeId) -> TypeId {
        use crate::types::Type;
        let Type::Object(object) = self.arena.get(target) else {
            return source;
        };
        if object.properties.is_empty() {
            return source;
        }
        let (interface, args) = match self.arena.get(source) {
            Type::Array(element) => ("Array", vec![*element]),
            Type::String | Type::StringLiteral(_) => ("String", Vec::new()),
            Type::Number | Type::NumberLiteral(_) => ("Number", Vec::new()),
            Type::Boolean | Type::BooleanLiteral(_) => ("Boolean", Vec::new()),
            Type::BigInt => ("BigInt", Vec::new()),
            _ => return source,
        };
        self.namespace
            .interface_instance(interface, &args, &mut self.arena)
            .unwrap_or(source)
    }

    // The type a message explains: the generic source as the check saw it. Same as
    // `source` when nothing was instantiated.
    pub fn instantiate_for_message(&mut self, source: TypeId, target: TypeId) -> TypeId {
        self.instantiate_generic_source(source, target)
    }

    fn instantiate_generic_source(&mut self, source: TypeId, target: TypeId) -> TypeId {
        use crate::types::{FunctionType, Param, Type};
        let (Type::Function(from), Type::Function(to)) =
            (self.arena.get(source), self.arena.get(target))
        else {
            return source;
        };
        // A generic target's own parameters stay opaque: the source is instantiated with
        // them, as tsc does (`<S extends X[]>(x: S)` against `<T extends X>(x: T[])`).
        if from.type_params.is_empty()
            || to
                .type_params
                .iter()
                .any(|p| from.type_params.iter().any(|own| own.id == p.id))
        {
            return source;
        }
        let (from, to) = (from.clone(), to.clone());
        let own: Vec<_> = from.type_params.iter().map(|p| p.id).collect();
        let mut bindings = Vec::new();
        for position in 0..from.params.len().max(to.params.len()) {
            if let (Some(wanted), Some(given)) = (
                crate::subtyping::param_type_at(&self.arena, &from.params, position),
                crate::subtyping::param_type_at(&self.arena, &to.params, position),
            ) {
                crate::semantic::GenericSolver::infer_type_param_bindings(
                    &mut self.arena,
                    wanted,
                    given,
                    &mut bindings,
                    &[],
                    &mut self.relation_cache,
                );
            }
        }
        bindings.retain(|(id, _)| own.contains(id));
        // Against a generic target a parameter nothing informed would be filled with its
        // bound, which the target's own parameter is not: leave the two to be matched.
        if !to.type_params.is_empty()
            && own
                .iter()
                .any(|id| !bindings.iter().any(|(bound, _)| bound == id))
        {
            return source;
        }
        // An inferred type that breaks its parameter's `extends` bound falls back to the
        // bound, which is what makes `<T extends string>(x: T)` fail against `(x: number)`.
        for parameter in &from.type_params {
            let Some(constraint) = parameter.constraint else {
                continue;
            };
            let Some(slot) = bindings.iter().position(|(id, _)| *id == parameter.id) else {
                continue;
            };
            let inferred = bindings[slot].1;
            if !self.semantic().is_assignable(inferred, constraint) {
                bindings[slot].1 = constraint;
            }
        }
        // Inference from an `any` parameter yields any, so a parameter nothing else informed
        // takes it instead of unknown.
        let any = self.arena.any();
        let target_has_any = to.params.iter().any(|p| p.type_id == any);
        for parameter in &from.type_params {
            if !bindings.iter().any(|(id, _)| *id == parameter.id) {
                let fill = if target_has_any {
                    any
                } else {
                    parameter
                        .default
                        .or(parameter.constraint)
                        .unwrap_or_else(|| self.arena.unknown())
                };
                bindings.push((parameter.id, fill));
            }
        }
        let substitute = |arena: &mut TypeArena, id: TypeId| {
            crate::semantic::GenericSolver::substitute_bound_type_params(arena, id, &bindings)
        };
        let params: Vec<Param> = from
            .params
            .iter()
            .map(|p| Param {
                type_id: substitute(&mut self.arena, p.type_id),
                ..p.clone()
            })
            .collect();
        let return_type = substitute(&mut self.arena, from.return_type);
        self.arena.alloc(Type::Function(FunctionType {
            params,
            return_type,
            type_params: Vec::new(),
            is_untyped: from.is_untyped,
            construct: from.construct,
        }))
    }

    pub fn warning(&mut self, message: DiagnosticMessage, span: Span) {
        let text = self.message_text(message.code, message.text);
        self.diagnostics.push(Diagnostic {
            severity: Severity::Warning,
            code: message.code,
            message: text,
            file_name: self.file_name.to_string(),
            start: span.start,
            end: span.end,
        });
    }
}

// A mismatch whose target is a type this checker does not evaluate reliably: a conditional,
// mapped or indexed access type left standing, or an argument position where inference came to
// `unknown`. Such a report is more often invented than right, so it is not made. Remove a case
// once its evaluation is complete.
fn judged_unevaluated_type(text: &str) -> bool {
    let head = text.split('\n').next().unwrap_or(text);
    let Some((_, target)) = head
        .split_once(" is not assignable to parameter of type '")
        .or_else(|| head.split_once(" is not assignable to type '"))
    else {
        return false;
    };
    let target = target.trim_end_matches("'.");
    let argument = head.contains(" parameter of type '");
    let unknown = argument
        && target
            .split(|c: char| !c.is_ascii_alphanumeric())
            .any(|word| word == "unknown")
        && target != "unknown";
    let mapped = target.contains("[K in ") || target.contains("[P in ");
    let conditional = target.contains(" extends ") && target.contains(" ? ");
    let indexed = !argument
        && !target.contains('{')
        && target
            .as_bytes()
            .windows(2)
            .any(|pair| (pair[0].is_ascii_alphanumeric() || pair[0] == b'>') && pair[1] == b'[')
        && !target.contains("[]");
    unknown || mapped || conditional || indexed
}

// A well-known symbol member is stored as `@@iterator`; tsc names it `[Symbol.iterator]`.
fn well_known_symbols_as_written(text: String) -> String {
    if !text.contains("@@") {
        return text;
    }
    let mut parts = text.split("@@");
    let mut out = parts.next().unwrap_or_default().to_string();
    for part in parts {
        let end = part
            .find(|c: char| !c.is_ascii_alphanumeric())
            .unwrap_or(part.len());
        out.push_str("[Symbol.");
        out.push_str(&part[..end]);
        out.push(']');
        out.push_str(&part[end..]);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn context() -> CheckContext<'static, 'static> {
        CheckContext::with_arena_and_file_id("t.ts", FileId::ROOT, TypeArena::new())
    }

    #[test]
    fn a_raised_token_is_seen_within_one_interval_and_stays_seen() {
        let token = CancelToken::new();
        let mut ctx = context();
        ctx.cancel = Some(token.clone());

        for _ in 0..CANCEL_CHECK_INTERVAL - 1 {
            assert!(!ctx.should_stop());
        }
        token.cancel();
        assert!(ctx.should_stop());
        assert!(ctx.cancelled);
        assert!(ctx.should_stop());
    }

    #[test]
    fn a_context_with_no_token_never_stops() {
        let mut ctx = context();
        for _ in 0..CANCEL_CHECK_INTERVAL * 4 {
            assert!(!ctx.should_stop());
        }
    }
}

// The codes whose lines tsc builds with its relation-error printer (TS2322 and its kin).
fn relation_error_code(code: crate::diagnostic_codes::DiagnosticCode) -> bool {
    matches!(
        code.tsc_code(),
        Some(2322 | 2345 | 2415 | 2416 | 2420 | 2430 | 2739 | 2740 | 2741)
    )
}

// tsc prints a type in these messages by its own name (`B`, not `A.B`), and keeps the paths only
// where two different ones end in the same name, so the reader can tell them apart
// (`Type 'Abcd.E' is not assignable to type 'First.E'`). Each line is handled alone, as tsc
// builds each line alone.
fn relation_names(text: &str) -> String {
    text.split('\n')
        .map(crate::type_display::unqualify_names)
        .collect::<Vec<_>>()
        .join("\n")
}

impl super::journal::Trial for ReturnReads {
    fn begin(&mut self) -> usize {
        // One mark for the six logs: each is the outer state when its own length is kept.
        let marks = [
            self.edge_set.begin(),
            self.succ.begin(),
            self.pred.begin(),
            self.imported_by.begin(),
            self.names.begin(),
            self.reported.begin(),
        ];
        self.marks.push(marks);
        self.marks.len() - 1
    }

    fn roll_back(&mut self, mark: usize) {
        let marks = self.marks[mark];
        self.marks.truncate(mark);
        self.edge_set.roll_back(marks[0]);
        self.succ.roll_back(marks[1]);
        self.pred.roll_back(marks[2]);
        self.imported_by.roll_back(marks[3]);
        self.names.roll_back(marks[4]);
        self.reported.roll_back(marks[5]);
    }
}
