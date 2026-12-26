// The backward flow resolver (F2).
//
// The overlay in `narrow/` threads a "what is known about each variable" state forward through
// the statements. The flow table (`crate::flow`) is the same program as a graph, and the question
// "what is the type of this read" is answered on it by walking antecedents backwards from the
// read: an assignment gives the assigned type, a condition narrows the type before it, a join
// unions its paths, a loop head iterates to a fixpoint. This module does that walk, and it has two
// roles.
//
// Active (the default): the walk answers each read of a variable whose declared type narrowing
// changes (a union, or `unknown`), and the overlay answers whenever the walk cannot. The walk
// says it cannot, and the overlay keeps the read, for:
//   * code that can be reached through an exception edge (`try`/`catch`/`finally`): the graph
//     enters a `catch` from the end of its `try`, where tsc enters it from the start and from after
//     every assignment, so the overlay stays in charge there until the graph is fixed;
//   * an `a ?? b` edge, and an assignment whose type the forward pass has not recorded: an
//     `x += 1`, a destructuring, or a write later in a loop's body than the read at its top;
//   * a variable declared in an outer function (the overlay carries narrowing of a `const` into a
//     closure; the walk starts a function from the declared type);
//   * a variable in a destructuring group, and every variable in a file that declares an
//     assertion function: the overlay narrows through those at places the graph has no node for;
//   * a read nothing reaches.
// `TSOX_FLOW=overlay` turns the walk off and leaves the overlay alone.
//
// Shadow (`TSOX_FLOW_SHADOW=1`): the overlay answers and the walk is compared with it at every read,
// each difference reported as a warning (TSR9201). `=all` also reports every read the walk answered
// (TSR9202), for joining both sides with tsc's types. This is how the cutover was measured.
//
// What is reused rather than rewritten: a condition narrows a type by the overlay's own
// `narrow_condition` (a scratch overlay holding just the one variable at the type being
// narrowed), a `switch` clause by `narrow_switch_case` / `narrow_switch_default`, and an
// assignment by `assigned_narrowed_type`, fed the assigned type the forward pass recorded at the
// assignment. So a disagreement is about the graph walk (which paths meet, in what order, what a
// loop settles to), not about how one test narrows one type.

use crate::fxhash::{FxHashMap as HashMap, FxHashSet as HashSet};
use std::cell::Cell;

use oxc_ast::AstKind;
use oxc_ast::ast::{Expression, Program, SwitchStatement};
use oxc_semantic::{Scoping, Semantic, SymbolId};
use oxc_span::{GetSpan, Span};

use super::context::CheckContext;
use super::narrow::{
    NarrowState, SwitchDiscriminant, assigned_narrowed_type, narrow_condition, narrow_switch_case,
    narrow_switch_default, switch_discriminant, without_repeated_tags,
};
use crate::arena::TypeId;
use crate::check_options::{FlowMode, FlowOptions};
use crate::flow::{
    Assignment, Assume, EdgeKind, FileFlow, FlowId, FlowKind, FlowNode, build_with_roots,
};
use crate::types::Type;

thread_local! {
    static FLOW: Cell<FlowOptions> = const { Cell::new(FlowOptions::DEFAULT) };
    static ENABLED: Cell<Option<bool>> = const { Cell::new(None) };
    static EVERY_READ: Cell<bool> = const { Cell::new(false) };
    static OVERLAY_ONLY: Cell<bool> = const { Cell::new(false) };
    static STEPS: Cell<(u64, u64)> = const { Cell::new((0, 0)) };
}

/// What the last file checked on this thread cost the walk: `(type_at calls, nodes computed)`.
/// A test asserts on these instead of on a wall clock, so a complexity regression fails it and
/// machine load does not.
pub fn walk_steps_for_current_thread() -> (u64, u64) {
    STEPS.with(|cell| cell.get())
}

/// Turns the comparison (shadow mode) on or off for checks run on this thread. Tests use this; a
/// process that is not a test uses `TSOX_FLOW_SHADOW`.
pub fn enable_for_current_thread(on: bool) {
    ENABLED.with(|cell| cell.set(Some(on)));
}

/// With the shadow on for this thread, also report every read it could answer, agreeing or not
/// (TSR9202), so a test can see that the walk actually ran.
pub fn report_every_read_for_current_thread(on: bool) {
    EVERY_READ.with(|cell| cell.set(on));
}

/// Makes checks on this thread use the forward overlay alone, as if `TSOX_FLOW=overlay`.
pub fn use_overlay_only_for_current_thread(on: bool) {
    OVERLAY_ONLY.with(|cell| cell.set(on));
}

// Which role the walk plays. A thread-local override wins over the options: shadow comparison
// first, then overlay-only. Without an override the options of the file being checked decide.
fn mode() -> Mode {
    mode_with_overrides(FLOW.with(|cell| cell.get()))
}

fn mode_with_overrides(flow: FlowOptions) -> Mode {
    if let Some(on) = ENABLED.with(|cell| cell.get()) {
        return match (on, EVERY_READ.with(|cell| cell.get())) {
            (false, _) => Mode::Off,
            (true, false) => Mode::Disagreements,
            (true, true) => Mode::All,
        };
    }
    if OVERLAY_ONLY.with(|cell| cell.get()) {
        return Mode::Off;
    }
    match flow.mode {
        FlowMode::Overlay => Mode::Off,
        FlowMode::Active => Mode::Active,
        FlowMode::Disagreements => Mode::Disagreements,
        FlowMode::All => Mode::All,
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    /// The walk plays no part.
    Off,
    /// The walk answers where it can; the overlay answers where it cannot.
    Active,
    Disagreements,
    All,
}

// The kinds of structure a body can have that the walk may be switched on for separately. A body
// with neither is conditions and assignments only.
// Marks an id as a property path (see `FlowShadow::paths`).
const PATH: u32 = 1 << 31;

const SWITCH: u8 = 1;
const LOOP: u8 = 2;

// Which of them the walk answers for, from the options of the file being checked.
fn enabled_features() -> u8 {
    features_of(FLOW.with(|cell| cell.get()))
}

fn features_of(flow: FlowOptions) -> u8 {
    (if flow.switch { SWITCH } else { 0 }) | (if flow.loops { LOOP } else { 0 })
}

// Sets the flow settings for the checks that follow on this thread. The checker calls this at the
// start of each file with that file's options, so a worker thread that checks many files always
// uses the options of the file in front of it.
pub fn configure_for_current_thread(flow: FlowOptions) {
    FLOW.with(|cell| cell.set(flow));
}

// What the comparison found, summed over every file this process checked. The library prints
// nothing: a front end asks for the text with `take_summary` when it is done.
static SUMMARY: std::sync::Mutex<Option<Summary>> = std::sync::Mutex::new(None);

#[derive(Default)]
struct Summary {
    agreed: usize,
    disagreed: usize,
    unknown: usize,
    unreachable: usize,
    fallback: FallbackCounts,
}

fn add_to_summary(stats: &ShadowStats) {
    let mut guard = SUMMARY
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let summary = guard.get_or_insert_with(Summary::default);
    summary.agreed += stats.agreed as usize;
    summary.disagreed += stats.disagreed as usize;
    summary.unknown += stats.unknown as usize;
    summary.unreachable += stats.unreachable as usize;
    let (sum, add) = (&mut summary.fallback, &stats.fallback);
    sum.destructured += add.destructured;
    sum.assertion_function += add.assertion_function;
    sum.unsupported_structure += add.unsupported_structure;
    sum.dead_code += add.dead_code;
    sum.not_narrowable += add.not_narrowable;
    sum.walk_inconclusive += add.walk_inconclusive;
    sum.why_outer_variable += add.why_outer_variable;
    sum.why_unrecorded_write += add.why_unrecorded_write;
    sum.why_other += add.why_other;
}

/// The comparison totals of every shadow-mode file checked so far, as the two lines
/// `xtask flow-stress` reads, and clears them. `None` when no file was compared.
pub fn take_summary() -> Option<String> {
    let summary = SUMMARY
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .take()?;
    let mut text = format!(
        "flow shadow: {} agreed, {} disagreed, {} unknown, {} unreachable",
        summary.agreed, summary.disagreed, summary.unknown, summary.unreachable
    );
    text.push_str(&format!("\nflow shadow fallbacks: {:?}", summary.fallback));
    Some(text)
}

#[cfg(test)]
mod settings_tests {
    use super::*;

    #[test]
    fn the_settings_that_change_an_answer_change_the_fingerprint() {
        let default = settings_fingerprint(FlowOptions::default());
        use_overlay_only_for_current_thread(true);
        let overlay = settings_fingerprint(FlowOptions::default());
        use_overlay_only_for_current_thread(false);
        enable_for_current_thread(true);
        let shadow = settings_fingerprint(FlowOptions::default());
        enable_for_current_thread(false);
        assert_ne!(default, overlay);
        assert_ne!(default, shadow);
        assert_ne!(overlay, shadow);
    }
}

/// A number that changes when any setting that changes what a check reports changes: the
/// comparison mode, the overlay-only switch and the enabled features. A cache keyed on the
/// options alone would otherwise hand a result made under one setting to a run under another.
pub fn settings_fingerprint(flow: FlowOptions) -> u64 {
    let mode = match mode_with_overrides(flow) {
        Mode::Off => 0u64,
        Mode::Active => 1,
        Mode::Disagreements => 2,
        Mode::All => 3,
    };
    mode | (u64::from(features_of(flow)) << 8) | (u64::from(OVERLAY_ONLY.with(|c| c.get())) << 16)
}

/// What the walk found for one question.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Found {
    /// No path reaches here (yet): the identity of a join.
    Bottom,
    Ty(TypeId),
    /// The walk met something it does not model.
    Unknown,
}

impl Found {
    fn join(self, other: Found, ctx: &mut CheckContext<'_, '_>) -> Found {
        match (self, other) {
            (Found::Unknown, _) | (_, Found::Unknown) => Found::Unknown,
            (Found::Bottom, other) | (other, Found::Bottom) => other,
            (Found::Ty(a), Found::Ty(b)) if a == b => Found::Ty(a),
            (Found::Ty(a), Found::Ty(b)) => Found::Ty(ctx.arena.alloc_union(vec![a, b])),
        }
    }
}

/// One read the walk answered, and what each side said.
#[derive(Clone, Debug)]
pub struct Observation {
    pub span: Span,
    pub name: String,
    pub overlay: String,
    pub flow: String,
    pub agree: bool,
}

#[derive(Default, Debug, Clone)]
pub struct ShadowStats {
    pub agreed: u32,
    pub disagreed: u32,
    pub unknown: u32,
    pub unreachable: u32,
    /// Reads the walk handed back to the overlay, by reason (active mode).
    pub fallback: FallbackCounts,
}

/// Why the walk left a read to the overlay. One counter per reason in `resolve_now`.
#[derive(Default, Debug, Clone)]
pub struct FallbackCounts {
    pub destructured: u32,
    pub assertion_function: u32,
    pub unsupported_structure: u32,
    pub dead_code: u32,
    pub not_narrowable: u32,
    pub walk_inconclusive: u32,
    // Within an inconclusive walk, the node that gave no answer.
    pub why_outer_variable: u32,
    pub why_unrecorded_write: u32,
    pub why_other: u32,
}

type Key = (usize, FlowId, u32);

pub struct FlowShadow<'ast> {
    mode: Mode,
    graph: FileFlow,
    // Where each body's `ExprRef`s count from: add one to a reference to get a node index.
    roots: Vec<u32>,
    // A read's node index to the body it is in, the flow node it is read at, and its variable.
    reads: HashMap<u32, (usize, FlowId, u32)>,
    // Node indexes of variable declarators, whose assignment needs no record to be understood.
    declarators: HashSet<u32>,
    // The right-hand side of each `x = value` to a plain variable, by the assignment's node index,
    // for a write the forward pass has not typed yet (see `compute`).
    assign_rights: HashMap<u32, &'ast Expression<'ast>>,
    // `for (x of xs)` and `for (x in o)` with a variable on the left, by the statement's node index.
    each_targets: HashSet<u32>,
    // The statement each read sits in (by where it starts), to tell a read in dead code, and which
    // kinds of structure each body has, so each kind can be switched on separately.
    read_statement: HashMap<u32, u32>,
    body_uses: Vec<u8>,
    // The name written by a `??=`, by the index of its node: the left side of the condition.
    nullish_targets: HashMap<u32, SymbolId>,
    // For a body that is an arrow function or function expression: the body it is made in, the
    // flow node there, and where the closure starts. Indexed by body.
    made_in: Vec<Option<(usize, FlowId, u32)>>,
    features: u8,
    // Where the expressions the flow nodes name are, by node index, and the expressions
    // themselves where they can be taken from the node that holds them: a test from its `if`, a
    // `switch`'s discriminant from the `switch`. Holding the semantic nodes' own references keeps
    // the lookup constant time and the lifetimes honest.
    spans: HashMap<u32, Span>,
    expressions: HashMap<u32, &'ast Expression<'ast>>,
    switches: HashMap<u32, &'ast SwitchStatement<'ast>>,
    // What the forward pass assigned at each assignment or declarator, by node index: the
    // variable's declared type and the assigned type.
    assigned: HashMap<u32, (TypeId, TypeId)>,
    // A destructuring writes several variables at one node, so these are kept per symbol.
    destructured: HashMap<(u32, u32), (TypeId, TypeId)>,
    // Results that do not depend on a loop assumption.
    // Each answer with the declared type it started from: an overload trial gives a
    // parameter another one, and an answer from a rejected trial must not survive it.
    cache: HashMap<Key, (TypeId, Found)>,
    // The property paths asked about (`a.b.c` as `a` and `["b", "c"]`). Each walks under the
    // id `PATH | index`, beside the symbols, so joins, loops and the cache treat it alike.
    paths: Vec<(u32, Vec<String>)>,
    // What the forward pass found each plain write of a path (`a.b = v`) leaves it reading as.
    member_writes: HashMap<u32, Option<TypeId>>,
    // Results computed while a loop head's type is only assumed; thrown away when it changes.
    scratch: HashMap<Key, Found>,
    // Reads the walk could not answer during the current read, so a join chain that meets the same
    // unanswerable node along every path asks once, not once per path. Cleared with `scratch`:
    // the answer can change when a loop assumption does or when the next read starts.
    unknown: HashSet<Key>,
    // Set when a path was cut off by the recursion budget. An `Unknown` found after that is a
    // property of the path taken, not of the node, so it is not remembered.
    budget_hit: bool,
    // Calls to `type_at` and nodes computed, for `walk_steps_for_current_thread`.
    calls: u64,
    computed: u64,
    assumptions: HashMap<Key, Found>,
    loop_depth: u32,
    recursion: u32,
    // The reads met so far, answered once the whole file has been checked: a read at the top of
    // a loop is met before the assignments in the loop's body, whose types the walk needs.
    pending: Vec<PendingRead>,
    observations: Vec<Observation>,
    pub stats: ShadowStats,
}

struct PendingRead {
    node_index: u32,
    symbol: SymbolId,
    name: String,
    span: Span,
    overlay: TypeId,
}

impl<'ast> FlowShadow<'ast> {
    /// Builds the shadow for a file, or `None` when it is off or the file has no flow to walk.
    pub fn new(program: &'ast Program<'ast>, semantic: &Semantic<'ast>) -> Option<Self> {
        let mode = mode();
        if mode == Mode::Off {
            return None;
        }
        let (graph, roots) = build_with_roots(semantic, program);
        if graph.bodies.is_empty() {
            return None;
        }
        let roots: Vec<u32> = roots.iter().map(|root| root.index() as u32).collect();
        let mut reads = HashMap::default();
        for (body_index, body) in graph.bodies.iter().enumerate() {
            let root = roots[body_index];
            for reference in &body.references {
                reads.insert(
                    root + reference.node.0,
                    (body_index, reference.flow, reference.symbol),
                );
            }
        }
        let mut needed: HashSet<u32> = HashSet::default();
        for (body_index, body) in graph.bodies.iter().enumerate() {
            let root = roots[body_index];
            for node in &body.nodes {
                match &node.kind {
                    FlowKind::Condition { test, .. } => {
                        needed.insert(root + test.0);
                    }
                    FlowKind::Clause {
                        discriminant,
                        matched,
                        all_tests,
                        ..
                    } => {
                        needed.insert(root + discriminant.0);
                        needed.extend(matched.iter().map(|e| root + e.0));
                        needed.extend(all_tests.iter().map(|e| root + e.0));
                    }
                    FlowKind::Assign(assignment)
                        if assignment.target == crate::flow::AssignTarget::Call =>
                    {
                        needed.insert(root + assignment.at.0);
                    }
                    _ => {}
                }
            }
        }
        let body_uses: Vec<u8> = graph
            .bodies
            .iter()
            .map(|body| {
                body.nodes.iter().fold(0u8, |uses, node| match node.kind {
                    FlowKind::Clause { .. } => uses | SWITCH,
                    FlowKind::LoopHead => uses | LOOP,
                    _ => uses,
                })
            })
            .collect();
        let mut made_in: Vec<Option<(usize, FlowId, u32)>> = vec![None; graph.bodies.len()];
        {
            let by_node: HashMap<u32, usize> = roots
                .iter()
                .enumerate()
                .map(|(index, root)| (*root, index))
                .collect();
            for (parent, body) in graph.bodies.iter().enumerate() {
                for closure in &body.closures {
                    if let Some(&child) = by_node.get(&closure.node) {
                        made_in[child] = Some((parent, closure.flow, closure.start));
                    }
                }
            }
        }
        let mut nullish_targets = HashMap::default();
        for node in semantic.nodes().iter() {
            if let AstKind::AssignmentExpression(a) = node.kind()
                && a.operator == oxc_ast::ast::AssignmentOperator::LogicalNullish
                && let oxc_ast::ast::AssignmentTarget::AssignmentTargetIdentifier(id) = &a.left
                && let Some(reference) = id.reference_id.get()
                && let Some(symbol) = semantic.scoping().get_reference(reference).symbol_id()
            {
                nullish_targets.insert(id.node_id.get().index() as u32, symbol);
            }
        }
        let mut read_statement = HashMap::default();
        let mut declarators = HashSet::default();
        let mut assign_rights = HashMap::default();
        let mut each_targets = HashSet::default();
        let mut spans = HashMap::default();
        let mut expressions = HashMap::default();
        let mut switches = HashMap::default();
        for node in semantic.nodes().iter() {
            let index = node.id().index() as u32;
            if matches!(node.kind(), AstKind::VariableDeclarator(_)) {
                declarators.insert(index);
            }
            if let AstKind::ForOfStatement(f) = node.kind()
                && matches!(
                    &f.left,
                    oxc_ast::ast::ForStatementLeft::AssignmentTargetIdentifier(_)
                )
            {
                each_targets.insert(index);
            }
            if let AstKind::ForInStatement(f) = node.kind()
                && matches!(
                    &f.left,
                    oxc_ast::ast::ForStatementLeft::AssignmentTargetIdentifier(_)
                )
            {
                each_targets.insert(index);
            }
            if let AstKind::AssignmentExpression(a) = node.kind()
                && a.operator == oxc_ast::ast::AssignmentOperator::Assign
                && matches!(
                    &a.left,
                    oxc_ast::ast::AssignmentTarget::AssignmentTargetIdentifier(_)
                )
            {
                assign_rights.insert(index, &a.right);
            }
            if reads.contains_key(&index) {
                // The nearest statement around the read, from the node's ancestors.
                if let Some(start) = semantic
                    .nodes()
                    .ancestor_kinds(node.id())
                    .find_map(statement_start)
                {
                    read_statement.insert(index, start);
                }
            }
            if needed.contains(&index) {
                let span = node.kind().span();
                spans.insert(index, span);
                let parent = semantic.nodes().parent_kind(node.id());
                if let Some(expression) = expression_child(parent, span) {
                    expressions.insert(index, expression);
                }
                if let AstKind::SwitchStatement(switch) = parent {
                    if switch.discriminant.span() == span {
                        switches.insert(index, switch);
                    }
                }
            }
        }
        let _ = program;
        Some(Self {
            mode,
            graph,
            roots,
            reads,
            declarators,
            assign_rights,
            each_targets,
            read_statement,
            body_uses,
            nullish_targets,
            made_in,
            features: enabled_features(),
            spans,
            expressions,
            switches,
            assigned: HashMap::default(),
            destructured: HashMap::default(),
            cache: HashMap::default(),
            paths: Vec::new(),
            member_writes: HashMap::default(),
            scratch: HashMap::default(),
            unknown: HashSet::default(),
            budget_hit: false,
            calls: 0,
            computed: 0,
            assumptions: HashMap::default(),
            loop_depth: 0,
            recursion: 0,
            pending: Vec::new(),
            observations: Vec::new(),
            stats: ShadowStats::default(),
        })
    }

    /// The forward pass assigned `assigned` to a variable declared as `declared` at the
    /// assignment or declarator with this node index.
    // A rejected write (`o.s += "!"` on a number): the path reads as it did before.
    pub fn note_member_write_rejected(&mut self, node_index: u32) {
        self.member_writes.insert(node_index, None);
    }

    pub fn is_active(&self) -> bool {
        self.mode == Mode::Active
    }

    pub fn note_member_write(&mut self, node_index: u32, leaves: TypeId) {
        self.member_writes.insert(node_index, Some(leaves));
    }

    pub fn note_assignment(&mut self, node_index: u32, declared: TypeId, assigned: TypeId) {
        self.assigned.insert(node_index, (declared, assigned));
    }

    pub fn note_destructured(
        &mut self,
        node_index: u32,
        symbol: SymbolId,
        declared: TypeId,
        assigned: TypeId,
    ) {
        self.destructured
            .insert((node_index, symbol.index() as u32), (declared, assigned));
    }

    /// A read of a variable, with the type the overlay gave it. In Active mode this answers with
    /// the walk's type when it has one; otherwise it notes the read for the comparison.
    pub fn on_read(
        &mut self,
        ctx: &mut CheckContext<'ast, '_>,
        scoping: &Scoping,
        node_index: u32,
        symbol: SymbolId,
        name: &str,
        span: Span,
        overlay: TypeId,
    ) -> Option<TypeId> {
        if self.mode == Mode::Active {
            return self.resolve_now(ctx, scoping, node_index, symbol);
        }
        self.note_read(node_index, symbol, name, span, overlay);
        None
    }

    // The walk's type for a read, now, or `None` when the overlay should answer. Only a declared
    // type that narrowing changes is asked about; anything else reads as itself either way. What
    // earlier reads found is reused (see `type_at`).
    // What every answer starts from, whether the walk answers the read (`resolve_now`) or only
    // compares with the overlay (`resolve_read`): no leftovers from the last read. The two used to
    // prepare differently, so a comparison could inherit an `Unknown` the answering path would
    // have asked again. Returns where the diagnostics stood, so the caller can drop anything the
    // walk emitted while it typed an initializer.
    fn begin_read(&mut self, ctx: &mut CheckContext<'ast, '_>) -> usize {
        self.scratch.clear();
        self.unknown.clear();
        self.budget_hit = false;
        ctx.diagnostics.len()
    }

    fn resolve_now(
        &mut self,
        ctx: &mut CheckContext<'ast, '_>,
        scoping: &Scoping,
        node_index: u32,
        symbol: SymbolId,
    ) -> Option<TypeId> {
        let &(body, flow, read_symbol) = self.reads.get(&node_index)?;
        if read_symbol as usize != symbol.index() {
            return None;
        }
        // A body with a kind of structure the walk is not switched on for stays with the overlay.
        if self.body_uses[body] & !self.features != 0 {
            self.stats.fallback.unsupported_structure += 1;
            return None;
        }
        let declared = ctx.symbols.get(symbol)?;
        // A read in code that cannot run: tsc gives it the declared type.
        if self
            .read_statement
            .get(&node_index)
            .is_some_and(|start| ctx.flow.is_dead(*start))
        {
            return Some(declared);
        }
        let diagnostics_before = self.begin_read(ctx);
        let found = self.type_at(ctx, scoping, body, flow, symbol.index() as u32, declared);
        // A test on one binding of a destructuring narrows the others (`const { kind, value } =
        // x`): each sibling is walked to the same point and the group's rule (`sibling_view`,
        // the overlay's own) says what that makes this binding.
        let found = match found {
            Found::Ty(own) if ctx.destructured_index.contains_key(&symbol) => {
                match self.group_type(ctx, scoping, body, flow, symbol, own) {
                    Some(ty) => Found::Ty(ty),
                    None => {
                        self.stats.fallback.destructured += 1;
                        Found::Unknown
                    }
                }
            }
            other => other,
        };
        ctx.diagnostics.truncate(diagnostics_before);
        match found {
            Found::Ty(ty) => Some(ty),
            _ => {
                self.stats.fallback.walk_inconclusive += 1;
                None
            }
        }
    }

    /// Notes a read and the type the overlay gave it. `overlay` is the type the checker is about
    /// to use for the read.
    pub fn note_read(
        &mut self,
        node_index: u32,
        symbol: SymbolId,
        name: &str,
        span: Span,
        overlay: TypeId,
    ) {
        if self.reads.contains_key(&node_index) {
            self.pending.push(PendingRead {
                node_index,
                symbol,
                name: name.to_string(),
                span,
                overlay,
            });
        }
    }

    // Compares the walk's answer for one read with what the overlay gave.
    fn resolve_read(
        &mut self,
        ctx: &mut CheckContext<'ast, '_>,
        scoping: &Scoping,
        read: PendingRead,
    ) {
        let Some(&(body, flow, read_symbol)) = self.reads.get(&read.node_index) else {
            return;
        };
        if read_symbol as usize != read.symbol.index() {
            return;
        }
        let Some(declared) = ctx.symbols.get(read.symbol) else {
            return;
        };
        let diagnostics_before = self.begin_read(ctx);
        let found = self.type_at(
            ctx,
            scoping,
            body,
            flow,
            read.symbol.index() as u32,
            declared,
        );
        ctx.diagnostics.truncate(diagnostics_before);
        let walked = match found {
            Found::Unknown => {
                self.stats.unknown += 1;
                return;
            }
            Found::Bottom => {
                self.stats.unreachable += 1;
                return;
            }
            Found::Ty(ty) => ty,
        };
        let agree = ctx.arena.structurally_equal(walked, read.overlay);
        if agree {
            self.stats.agreed += 1;
        } else {
            self.stats.disagreed += 1;
        }
        if !agree || self.mode == Mode::All {
            self.observations.push(Observation {
                span: read.span,
                name: read.name,
                overlay: crate::type_display::display_type(&ctx.arena, read.overlay),
                flow: crate::type_display::display_type(&ctx.arena, walked),
                agree,
            });
        }
    }

    /// Emits what was found as warnings, in source order.
    pub fn report(mut self, ctx: &mut CheckContext<'ast, '_>, scoping: &Scoping) {
        for read in std::mem::take(&mut self.pending) {
            self.resolve_read(ctx, scoping, read);
        }
        STEPS.with(|cell| cell.set((self.calls, self.computed)));
        // With the fallbacks option, the active mode's fallbacks join the totals, which is how the
        // remaining reads the overlay answers are counted by reason.
        let fallbacks = FLOW.with(|cell| cell.get().fallbacks);
        if self.mode == Mode::All || (self.mode == Mode::Active && fallbacks) {
            add_to_summary(&self.stats);
        }
        self.observations.sort_by_key(|o| o.span.start);
        for observation in &self.observations {
            let message = if observation.agree {
                crate::diagnostic_messages::messages::flow_shadow_read(
                    &observation.name,
                    &observation.overlay,
                )
            } else {
                crate::diagnostic_messages::messages::flow_shadow_disagreement(
                    &observation.name,
                    &observation.overlay,
                    &observation.flow,
                )
            };
            ctx.warning(message, observation.span);
        }
    }

    // ---- the walk -------------------------------------------------------------------------

    // The type of a binding of a destructuring group at a read: what the walk found for the binding
    // itself (`own`), narrowed by each sibling the walk finds narrowed at the same point. `None`
    // when a sibling gives no answer, so the read stays with the overlay.
    fn group_type(
        &mut self,
        ctx: &mut CheckContext<'ast, '_>,
        scoping: &Scoping,
        body: usize,
        flow: FlowId,
        symbol: SymbolId,
        own: TypeId,
    ) -> Option<TypeId> {
        let (group, _) = ctx.destructured_index.get(&symbol).cloned()?;
        let source = ctx.destructured_groups[group].source;
        let members = ctx.destructured_groups[group].members.clone();
        let name = members.iter().find(|(s, _)| *s == symbol)?.1.clone();
        let mut result = own;
        for (other, other_property) in members {
            if other == symbol {
                continue;
            }
            let other_declared = ctx.symbols.get(other)?;
            let Found::Ty(other_type) = self.type_at(
                ctx,
                scoping,
                body,
                flow,
                other.index() as u32,
                other_declared,
            ) else {
                return None;
            };
            if other_type == other_declared {
                continue;
            }
            result = crate::bridge::narrow::destructure::sibling_view(
                &mut ctx.arena,
                source,
                &other_property,
                other_type,
                &name,
                Some(own),
            )
            .unwrap_or(result);
        }
        Some(result)
    }

    fn type_at(
        &mut self,
        ctx: &mut CheckContext<'ast, '_>,
        scoping: &Scoping,
        body: usize,
        flow: FlowId,
        symbol: u32,
        declared: TypeId,
    ) -> Found {
        let key = (body, flow, symbol);
        if let Some(&found) = self.assumptions.get(&key) {
            return found;
        }
        if let Some(&(from, found)) = self.cache.get(&key)
            && from == declared
        {
            return found;
        }
        if let Some(&found) = self.scratch.get(&key) {
            return found;
        }
        if self.unknown.contains(&key) {
            return Found::Unknown;
        }
        if self.recursion > 3000 {
            self.budget_hit = true;
            return Found::Unknown;
        }
        self.calls += 1;
        self.recursion += 1;
        let found = self.compute(ctx, scoping, body, flow, symbol, declared);
        self.recursion -= 1;
        // What the walk found is kept across reads, except `Unknown`: an assignment the forward
        // pass has not reached yet (later in a loop's body) turns an unknown into a known type, so
        // it is asked again, while a type or an unreachable result can only be the same later.
        if found == Found::Unknown {
            // Only an answer that is the node's own is remembered; one that came from running out
            // of budget somewhere below it would hide a node that a shorter path can answer.
            if !self.budget_hit {
                self.unknown.insert(key);
            }
        } else {
            if self.loop_depth == 0 {
                self.cache.insert(key, (declared, found));
            } else {
                self.scratch.insert(key, found);
            }
        }
        found
    }

    /// The walk's type for a read of `symbol.path`, at the flow node of the read of `symbol`
    /// that the access starts from. `None` when the overlay should answer.
    pub fn on_path_read(
        &mut self,
        ctx: &mut CheckContext<'ast, '_>,
        scoping: &Scoping,
        root_node: u32,
        symbol: SymbolId,
        // The symbol the node reads: the root, or a name destructured from it.
        read_as: SymbolId,
        path: &[String],
        declared: TypeId,
    ) -> Option<TypeId> {
        if self.mode != Mode::Active {
            return None;
        }
        let &(body, flow, read_symbol) = self.reads.get(&root_node)?;
        if read_symbol as usize != read_as.index() || self.body_uses[body] & !self.features != 0 {
            return None;
        }
        let root = symbol.index() as u32;
        let index = match self.paths.iter().position(|(s, p)| *s == root && p == path) {
            Some(index) => index,
            None => {
                self.paths.push((root, path.to_vec()));
                self.paths.len() - 1
            }
        };
        let diagnostics_before = self.begin_read(ctx);
        let found = self.type_at(ctx, scoping, body, flow, PATH | index as u32, declared);
        ctx.diagnostics.truncate(diagnostics_before);
        match found {
            Found::Ty(ty) => Some(ty),
            _ => None,
        }
    }

    // `compute` for a property path. A write to the variable or to a prefix of the path starts
    // it again from the declared type; a write of the path itself is left to the overlay.
    fn compute_path(
        &mut self,
        ctx: &mut CheckContext<'ast, '_>,
        scoping: &Scoping,
        body: usize,
        flow: FlowId,
        key: u32,
        declared: TypeId,
    ) -> Found {
        let node = self.graph.bodies[body].nodes[flow as usize].clone();
        let (symbol, path) = self.paths[(key & !PATH) as usize].clone();
        let symbol_id = SymbolId::new(symbol as usize);
        match &node.kind {
            // Nothing known about a property is carried into a function.
            FlowKind::Start => Found::Ty(declared),
            FlowKind::LoopHead => self.loop_head(ctx, scoping, body, flow, key, declared),
            FlowKind::Assign(assignment) => match &assignment.target {
                crate::flow::AssignTarget::Symbol { symbol: s, .. } if *s == symbol => {
                    Found::Ty(declared)
                }
                crate::flow::AssignTarget::Member {
                    symbol: s,
                    path: written,
                    ..
                } if *s == symbol && path.starts_with(written) => {
                    if path == *written {
                        let at = self.roots[body] + assignment.at.0;
                        // Unrecorded (a `++`, or a write later in a loop): the overlay's.
                        match self.member_writes.get(&at).copied() {
                            Some(Some(ty)) => Found::Ty(ty),
                            Some(None) => self.before(ctx, scoping, body, &node, key, declared),
                            None => Found::Unknown,
                        }
                    } else {
                        Found::Ty(declared)
                    }
                }
                crate::flow::AssignTarget::Call => {
                    let before = self.before(ctx, scoping, body, &node, key, declared);
                    let Found::Ty(base) = before else {
                        return before;
                    };
                    let at = self.roots[body] + assignment.at.0;
                    let Some(&expression) = self.expressions.get(&at) else {
                        return Found::Ty(base);
                    };
                    let state = NarrowState::from_path(symbol_id, path.clone(), base);
                    let saved = std::mem::replace(&mut ctx.narrow, state);
                    super::narrow::apply_call_effects(expression, scoping, ctx);
                    let narrowed = ctx.narrow.get_path(symbol_id, &path);
                    ctx.narrow = saved;
                    Found::Ty(narrowed.unwrap_or(base))
                }
                _ => self.before(ctx, scoping, body, &node, key, declared),
            },
            FlowKind::Condition { test, assume } => {
                let before = self.before(ctx, scoping, body, &node, key, declared);
                let Found::Ty(base) = before else {
                    return before;
                };
                let on_true = match assume {
                    Assume::True => true,
                    Assume::False => false,
                    Assume::Nullish | Assume::NotNullish => return Found::Ty(base),
                };
                let Some(&test) = self.expressions.get(&(self.roots[body] + test.0)) else {
                    return Found::Unknown;
                };
                let state = NarrowState::from_path(symbol_id, path.clone(), base);
                let saved = std::mem::replace(&mut ctx.narrow, state);
                let (when_true, when_false) = narrow_condition(test, scoping, ctx);
                ctx.narrow = saved;
                let state = if on_true { when_true } else { when_false };
                Found::Ty(state.get_path(symbol_id, &path).unwrap_or(base))
            }
            // A `switch` narrows variables, never a path of its own.
            FlowKind::Join | FlowKind::Clause { .. } => {
                self.before(ctx, scoping, body, &node, key, declared)
            }
        }
    }

    fn compute(
        &mut self,
        ctx: &mut CheckContext<'ast, '_>,
        scoping: &Scoping,
        body: usize,
        flow: FlowId,
        symbol: u32,
        declared: TypeId,
    ) -> Found {
        self.computed += 1;
        if symbol & PATH != 0 {
            return self.compute_path(ctx, scoping, body, flow, symbol, declared);
        }
        let node = self.graph.bodies[body].nodes[flow as usize].clone();
        let root = self.roots[body];
        match &node.kind {
            FlowKind::Start => {
                // The top of a function. A variable of an outer function is the overlay's to
                // answer: it carries what is known of a `const` into a closure, and this starts
                // from the declared type.
                let declaring = scoping
                    .symbol_declaration(SymbolId::new(symbol as usize))
                    .index() as u32;
                if declaring > root {
                    return Found::Ty(declared);
                }
                // A variable of an enclosing function. A function expression or arrow function
                // keeps what is known of a `const` where it is made, and of any other variable
                // that is not written again from there on; anything else starts from the
                // declared type, as a function declaration does.
                match self.made_in[body] {
                    Some((parent, flow, start))
                        if scoping
                            .symbol_flags(SymbolId::new(symbol as usize))
                            .is_const_variable()
                            || !ctx
                                .writes
                                .assigned_at_or_after(SymbolId::new(symbol as usize), start) =>
                    {
                        self.type_at(ctx, scoping, parent, flow, symbol, declared)
                    }
                    _ => Found::Ty(declared),
                }
            }
            FlowKind::LoopHead => self.loop_head(ctx, scoping, body, flow, symbol, declared),
            FlowKind::Join => {
                let mut found = Found::Bottom;
                for ante in &node.antecedents {
                    let before = self.type_at(ctx, scoping, body, ante.from, symbol, declared);
                    found = found.join(before, ctx);
                }
                found
            }
            FlowKind::Assign(assignment) => {
                if assignment.target == crate::flow::AssignTarget::Call {
                    return self
                        .after_call(ctx, scoping, body, &node, assignment, symbol, declared);
                }
                let targets_this = matches!(
                    &assignment.target,
                    crate::flow::AssignTarget::Symbol { symbol: s, .. } if *s == symbol
                );
                if !targets_this {
                    return self.before(ctx, scoping, body, &node, symbol, declared);
                }
                let at = root + assignment.at.0;
                let recorded = self.destructured.get(&(at, symbol)).copied();
                match recorded.or_else(|| self.assigned.get(&at).copied()) {
                    Some((declared_here, assigned)) => {
                        Found::Ty(assigned_narrowed_type(ctx, declared_here, assigned))
                    }
                    // A declarator the forward pass did not narrow leaves the declared type; any
                    // other write it did not record (`x += 1`, a destructuring) is not modelled.
                    None if self.declarators.contains(&at) => Found::Ty(declared),
                    None => {
                        // A write later in a loop than the read being answered (a `do ... while
                        // (x = x.length)` test) has not been typed by the forward pass yet. Type
                        // its value here, as tsc does on demand: with this variable at its type
                        // before the write, and the shadow out of the way so the value's own
                        // reads use that state.
                        if let Some(&right) = self.assign_rights.get(&at) {
                            return match self.before(ctx, scoping, body, &node, symbol, declared) {
                                Found::Ty(base) => {
                                    let symbol_id = SymbolId::new(symbol as usize);
                                    let saved = std::mem::replace(
                                        &mut ctx.narrow,
                                        NarrowState::single(symbol_id, base),
                                    );
                                    let before = ctx.diagnostics.len();
                                    let value = super::expressions::infer_expression_type(
                                        right, scoping, ctx,
                                    );
                                    ctx.diagnostics.truncate(before);
                                    ctx.narrow = saved;
                                    Found::Ty(assigned_narrowed_type(ctx, declared, value))
                                }
                                other => other,
                            };
                        }
                        // The forward pass gives a `for (x of xs)` target back its declared type
                        // (whatever was known of it ends), and so does the walk.
                        if self.each_targets.contains(&at) {
                            return Found::Ty(declared);
                        }
                        self.stats.fallback.why_unrecorded_write += 1;
                        if FLOW.with(|cell| cell.get().trace)
                            && let Some(span) = self.spans.get(&at)
                        {
                            let text = ctx
                                .source_text
                                .get(
                                    span.start as usize
                                        ..(span.end as usize).min(span.start as usize + 60),
                                )
                                .unwrap_or("");
                            eprintln!("FLOWTRACE unrecorded write: {}", text.replace('\n', " "));
                        }
                        Found::Unknown
                    }
                }
            }
            FlowKind::Condition { test, assume } => {
                // A bare `true` or `false` is a constant condition: the edge that contradicts it
                // is never taken, as in tsc's binder, and nothing flows along it. The graph
                // builder does not know that, so `while (true)` has an exit by its condition that
                // does not exist.
                if let Some(Expression::BooleanLiteral(literal)) =
                    self.expressions.get(&(root + test.0)).copied()
                {
                    let contradicted = match assume {
                        Assume::True => !literal.value,
                        Assume::False => literal.value,
                        Assume::Nullish | Assume::NotNullish => false,
                    };
                    if contradicted {
                        return Found::Bottom;
                    }
                }
                let before = self.before(ctx, scoping, body, &node, symbol, declared);
                let Found::Ty(base) = before else {
                    return before;
                };
                let on_true = match assume {
                    Assume::True => true,
                    Assume::False => false,
                    // The branch of `a ?? b` taken on `a`'s being nullish or not.
                    Assume::Nullish | Assume::NotNullish => {
                        return self.narrow_by_nullish(
                            ctx,
                            scoping,
                            symbol,
                            base,
                            root + test.0,
                            matches!(assume, Assume::Nullish),
                        );
                    }
                };
                self.narrow_by_test(ctx, scoping, symbol, base, root + test.0, on_true)
            }
            FlowKind::Clause {
                discriminant,
                matched,
                includes_default,
                all_tests,
            } => {
                let before = self.before(ctx, scoping, body, &node, symbol, declared);
                let Found::Ty(base) = before else {
                    return before;
                };
                self.narrow_by_clause(
                    ctx,
                    scoping,
                    symbol,
                    base,
                    root + discriminant.0,
                    &matched.iter().map(|e| root + e.0).collect::<Vec<_>>(),
                    *includes_default,
                    &all_tests.iter().map(|e| root + e.0).collect::<Vec<_>>(),
                )
            }
        }
    }

    // The type on entry to a node that has one way in (or several, joined).
    fn before(
        &mut self,
        ctx: &mut CheckContext<'ast, '_>,
        scoping: &Scoping,
        body: usize,
        node: &crate::flow::FlowNode,
        symbol: u32,
        declared: TypeId,
    ) -> Found {
        let mut found = Found::Bottom;
        for ante in &node.antecedents {
            let before = self.type_at(ctx, scoping, body, ante.from, symbol, declared);
            found = found.join(before, ctx);
        }
        found
    }

    // A loop head's type is what it was on entry joined with what the loop gives back, and what
    // the loop gives back depends on the head's own type. Start from the entry type and iterate
    // until it stops changing.
    fn loop_head(
        &mut self,
        ctx: &mut CheckContext<'ast, '_>,
        scoping: &Scoping,
        body: usize,
        flow: FlowId,
        symbol: u32,
        declared: TypeId,
    ) -> Found {
        let key = (body, flow, symbol);
        let node = self.graph.bodies[body].nodes[flow as usize].clone();
        let mut entry = Found::Bottom;
        for ante in node.antecedents.iter().filter(|a| a.edge != EdgeKind::Back) {
            let before = self.type_at(ctx, scoping, body, ante.from, symbol, declared);
            entry = entry.join(before, ctx);
        }
        if entry == Found::Unknown {
            return Found::Unknown;
        }
        let mut current = entry;
        self.loop_depth += 1;
        for _ in 0..8 {
            self.assumptions.insert(key, current);
            self.scratch.clear();
            self.unknown.clear();
            let mut back = Found::Bottom;
            for ante in node.antecedents.iter().filter(|a| a.edge == EdgeKind::Back) {
                let before = self.type_at(ctx, scoping, body, ante.from, symbol, declared);
                back = back.join(before, ctx);
            }
            let next = entry.join(back, ctx);
            if next == current || next == Found::Unknown {
                current = next;
                break;
            }
            current = next;
        }
        self.assumptions.remove(&key);
        self.loop_depth -= 1;
        self.scratch.clear();
        self.unknown.clear();
        current
    }

    // Narrows `base`, the type of `symbol` before a test, by the test being true or false, with
    // the overlay's own rules: a scratch overlay holds just that variable at that type.
    // A call used as a statement. A callee declared `: never` ends the flow; an `asserts`
    // callee narrows what it is given from here on. Nothing else about a call matters.
    #[allow(clippy::too_many_arguments)]
    fn after_call(
        &mut self,
        ctx: &mut CheckContext<'ast, '_>,
        scoping: &Scoping,
        body: usize,
        node: &FlowNode,
        assignment: &Assignment,
        symbol: u32,
        declared: TypeId,
    ) -> Found {
        let before = self.before(ctx, scoping, body, node, symbol, declared);
        let Found::Ty(base) = before else {
            return before;
        };
        let at = self.roots[body] + assignment.at.0;
        let Some(&expression) = self.expressions.get(&at) else {
            return Found::Ty(base);
        };
        let mut unwrapped = expression;
        while let Expression::ParenthesizedExpression(inner) = unwrapped {
            unwrapped = &inner.expression;
        }
        let Expression::CallExpression(call) = unwrapped else {
            return Found::Ty(base);
        };
        if let Expression::Identifier(callee) = &call.callee
            && let Some(callee) = super::narrow::resolve_symbol_id(callee, scoping)
            && ctx.never_functions.contains(&callee)
        {
            return Found::Bottom;
        }
        let symbol_id = SymbolId::new(symbol as usize);
        let saved = std::mem::replace(&mut ctx.narrow, NarrowState::single(symbol_id, base));
        super::narrow::apply_call_effects(expression, scoping, ctx);
        let narrowed = ctx.narrow.get(symbol_id);
        ctx.narrow = saved;
        Found::Ty(narrowed.unwrap_or(base))
    }

    // `a ?? b`: `b` is reached when `a` is null or undefined, and the value of the whole is `a`
    // when it is not. Only the left operand being the variable itself narrows it; `a.b ?? c`
    // narrows the reference `a.b`, which this walk does not track.
    fn narrow_by_nullish(
        &mut self,
        ctx: &mut CheckContext<'ast, '_>,
        scoping: &Scoping,
        symbol: u32,
        base: TypeId,
        test_index: u32,
        nullish: bool,
    ) -> Found {
        let symbol_id = SymbolId::new(symbol as usize);
        if let Some(target) = self.nullish_targets.get(&test_index) {
            return Found::Ty(if *target == symbol_id {
                narrow_nullish(ctx, base, nullish)
            } else {
                base
            });
        }
        let Some(&test) = self.expressions.get(&test_index) else {
            return Found::Unknown;
        };
        let mut operand = test;
        while let Expression::ParenthesizedExpression(inner) = operand {
            operand = &inner.expression;
        }
        let Expression::Identifier(ident) = operand else {
            return Found::Ty(base);
        };
        if super::narrow::resolve_symbol_id(ident, scoping) != Some(symbol_id) {
            return Found::Ty(base);
        }
        Found::Ty(narrow_nullish(ctx, base, nullish))
    }

    fn narrow_by_test(
        &mut self,
        ctx: &mut CheckContext<'ast, '_>,
        scoping: &Scoping,
        symbol: u32,
        base: TypeId,
        test_index: u32,
        on_true: bool,
    ) -> Found {
        let symbol_id = SymbolId::new(symbol as usize);
        let Some(&test) = self.expressions.get(&test_index) else {
            return Found::Unknown;
        };
        let saved = std::mem::replace(&mut ctx.narrow, NarrowState::single(symbol_id, base));
        let (when_true, when_false) = narrow_condition(test, scoping, ctx);
        ctx.narrow = saved;
        let state = if on_true { when_true } else { when_false };
        Found::Ty(state.get(symbol_id).unwrap_or(base))
    }

    #[allow(clippy::too_many_arguments)]
    fn narrow_by_clause(
        &mut self,
        ctx: &mut CheckContext<'ast, '_>,
        scoping: &Scoping,
        symbol: u32,
        base: TypeId,
        discriminant_index: u32,
        matched: &[u32],
        includes_default: bool,
        all_tests: &[u32],
    ) -> Found {
        let symbol_id = SymbolId::new(symbol as usize);
        let Some(&switch) = self.switches.get(&discriminant_index) else {
            return Found::Unknown;
        };
        let spans_of = |indexes: &[u32]| -> Vec<Span> {
            indexes
                .iter()
                .filter_map(|index| self.spans.get(index).copied())
                .collect()
        };
        let matched_spans = spans_of(matched);
        let all_spans = spans_of(all_tests);
        let Some(discriminant) = switch_discriminant(&switch.discriminant, scoping) else {
            return Found::Unknown;
        };
        // The clause names the symbol it narrows only through its discriminant.
        let names_symbol = match &discriminant {
            // `switch (true)` narrows through its tests; one that does not name the variable
            // leaves it as it was.
            SwitchDiscriminant::True => true,
            SwitchDiscriminant::Identifier(s) => {
                *s == symbol_id
                    || ctx
                        .discriminant_aliases
                        .get(s)
                        .is_some_and(|(root, _)| *root == symbol_id)
            }
            SwitchDiscriminant::Property(s, _) | SwitchDiscriminant::Typeof(s) => *s == symbol_id,
        };
        if !names_symbol {
            return Found::Ty(base);
        }
        let tests_of = |spans: &[Span]| -> Vec<&Expression> {
            switch
                .cases
                .iter()
                .filter_map(|case| case.test.as_ref())
                .filter(|test| spans.contains(&test.span()))
                .collect()
        };
        let saved = std::mem::replace(&mut ctx.narrow, NarrowState::single(symbol_id, base));
        let state = if includes_default {
            narrow_switch_default(&discriminant, &tests_of(&all_spans), scoping, ctx)
        } else {
            // A `typeof` tag an earlier case already names is a case nothing reaches.
            let matched_tests = tests_of(&matched_spans);
            let first = matched_spans.iter().map(|span| span.start).min();
            let earlier: Vec<&Expression> = switch
                .cases
                .iter()
                .filter_map(|case| case.test.as_ref())
                .filter(|test| first.is_some_and(|first| test.span().start < first))
                .collect();
            let reached = without_repeated_tags(&discriminant, &matched_tests, &earlier);
            narrow_switch_case(&discriminant, &reached, scoping, ctx)
        };
        ctx.narrow = saved;
        Found::Ty(state.get(symbol_id).unwrap_or(base))
    }
}

// Where a statement starts, for the kinds that can hold a read.
fn statement_start(kind: AstKind<'_>) -> Option<u32> {
    match kind {
        AstKind::ExpressionStatement(it) => Some(it.span.start),
        AstKind::IfStatement(it) => Some(it.span.start),
        AstKind::WhileStatement(it) => Some(it.span.start),
        AstKind::DoWhileStatement(it) => Some(it.span.start),
        AstKind::ForStatement(it) => Some(it.span.start),
        AstKind::ForInStatement(it) => Some(it.span.start),
        AstKind::ForOfStatement(it) => Some(it.span.start),
        AstKind::ReturnStatement(it) => Some(it.span.start),
        AstKind::ThrowStatement(it) => Some(it.span.start),
        AstKind::SwitchStatement(it) => Some(it.span.start),
        AstKind::TryStatement(it) => Some(it.span.start),
        AstKind::LabeledStatement(it) => Some(it.span.start),
        AstKind::VariableDeclaration(it) => Some(it.span.start),
        _ => None,
    }
}

// The expression among a node's own fields that has this span: the test of an `if`, a loop or a
// conditional, an operand of `&&`, `||` or `??`, the argument of `!`, the discriminant or test of a
// `switch`. These are the places a condition the flow graph names can sit.
fn expression_child<'a>(parent: AstKind<'a>, span: Span) -> Option<&'a Expression<'a>> {
    let pick = |expression: &'a Expression<'a>| (expression.span() == span).then_some(expression);
    match parent {
        AstKind::IfStatement(it) => pick(&it.test),
        AstKind::WhileStatement(it) => pick(&it.test),
        AstKind::DoWhileStatement(it) => pick(&it.test),
        AstKind::ForStatement(it) => it.test.as_ref().and_then(pick),
        AstKind::ConditionalExpression(it) => pick(&it.test),
        AstKind::LogicalExpression(it) => pick(&it.left).or_else(|| pick(&it.right)),
        AstKind::UnaryExpression(it) => pick(&it.argument),
        AstKind::ParenthesizedExpression(it) => pick(&it.expression),
        AstKind::ExpressionStatement(it) => pick(&it.expression),
        AstKind::SwitchStatement(it) => pick(&it.discriminant),
        AstKind::SwitchCase(it) => it.test.as_ref().and_then(pick),
        _ => None,
    }
}

// The members of `ty` that remain when it is known to be nullish (null or undefined), or known not
// to be.
fn narrow_nullish(ctx: &mut CheckContext<'_, '_>, ty: TypeId, nullish: bool) -> TypeId {
    let Type::Union(members) = ctx.arena.get(ty).clone() else {
        // A single type: only a definitely-nullish one changes, and only when it is ruled out.
        return match (ctx.arena.get(ty), nullish) {
            (Type::Null | Type::Undefined, false) => ctx.arena.never(),
            _ => ty,
        };
    };
    let keep: Vec<TypeId> = members
        .iter()
        .copied()
        .filter(|m| {
            let is_nullish = matches!(ctx.arena.get(*m), Type::Null | Type::Undefined);
            if nullish {
                is_nullish || matches!(ctx.arena.get(*m), Type::Any | Type::Unknown)
            } else {
                !is_nullish
            }
        })
        .collect();
    match keep.len() {
        0 => ctx.arena.never(),
        1 => keep[0],
        _ => ctx.arena.alloc_union(keep),
    }
}
