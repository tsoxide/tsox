// The backward flow resolver: the one place narrowing across statements is answered.
//
// The flow table (`crate::flow`) is the program as a graph, and "what is the type of this read"
// is answered on it by walking antecedents backwards from the read: an assignment gives the
// assigned type, a condition narrows the type before it, a join unions its paths, a loop head
// iterates to a fixpoint. A read the walk cannot answer has its declared type.
//
// What is reused: a condition narrows a type by `narrow_condition` (a scratch state holding
// just the one variable at the type being narrowed), a `switch` clause by `narrow_switch_case`
// / `narrow_switch_default`, and an assignment by `assigned_narrowed_type`, fed the assigned
// type the checking pass recorded at the assignment.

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
use crate::check_options::FlowOptions;
use crate::flow::{
    Assignment, Assume, EdgeKind, FileFlow, FlowId, FlowKind, FlowNode, build_with_roots,
};
use crate::types::Type;

thread_local! {
    static FLOW: Cell<FlowOptions> = const { Cell::new(FlowOptions::DEFAULT) };
    static STEPS: Cell<(u64, u64)> = const { Cell::new((0, 0)) };
}

/// What the last file checked on this thread cost the walk: `(type_at calls, nodes computed)`.
/// A test asserts on these instead of on a wall clock, so a complexity regression fails it and
/// machine load does not.
pub fn walk_steps_for_current_thread() -> (u64, u64) {
    STEPS.with(|cell| cell.get())
}

const PATH: u32 = 1 << 31;

// Sets the flow settings for the checks that follow on this thread. The checker calls this at the
// start of each file with that file's options, so a worker thread that checks many files always
// uses the options of the file in front of it.
pub fn configure_for_current_thread(flow: FlowOptions) {
    FLOW.with(|cell| cell.set(flow));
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

type Key = (usize, FlowId, u32);

pub struct FlowShadow<'ast> {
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
    // The statement each read sits in (by where it starts), to tell a read in dead code.
    read_statement: HashMap<u32, u32>,
    // The name written by a `??=`, by the index of its node: the left side of the condition.
    nullish_targets: HashMap<u32, SymbolId>,
    // For a body that is an arrow function or function expression: the body it is made in, the
    // flow node there, and where the closure starts. Indexed by body.
    made_in: Vec<Option<(usize, FlowId, u32)>>,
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
}

impl<'ast> FlowShadow<'ast> {
    /// Builds the shadow for a file, or `None` when it is off or the file has no flow to walk.
    pub fn new(program: &'ast Program<'ast>, semantic: &Semantic<'ast>) -> Option<Self> {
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
            graph,
            roots,
            reads,
            declarators,
            assign_rights,
            each_targets,
            read_statement,
            nullish_targets,
            made_in,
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
        })
    }

    /// The forward pass assigned `assigned` to a variable declared as `declared` at the
    /// assignment or declarator with this node index.
    // A rejected write (`o.s += "!"` on a number): the path reads as it did before.
    pub fn note_member_write_rejected(&mut self, node_index: u32) {
        self.member_writes.insert(node_index, None);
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

    /// The walk's type for a read, or `None` when it has none and the declared type stands.
    pub fn on_read(
        &mut self,
        ctx: &mut CheckContext<'ast, '_>,
        scoping: &Scoping,
        node_index: u32,
        symbol: SymbolId,
    ) -> Option<TypeId> {
        self.resolve_now(ctx, scoping, node_index, symbol)
    }

    // No leftovers from the last read. Returns where the diagnostics stood, so the caller can
    // drop anything the walk emitted while it typed an initializer.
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
                    None => Found::Unknown,
                }
            }
            other => other,
        };
        ctx.diagnostics.truncate(diagnostics_before);
        match found {
            Found::Ty(ty) => Some(ty),
            _ => None,
        }
    }

    /// Records what the file cost, for `walk_steps_for_current_thread`.
    pub fn finish(self) {
        STEPS.with(|cell| cell.set((self.calls, self.computed)));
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
        let &(body, flow, read_symbol) = self.reads.get(&root_node)?;
        if read_symbol as usize != read_as.index() {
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
