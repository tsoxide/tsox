// Lazy resolution of a variable that is read before the walk reaches its declaration.
//
// tsc types a symbol on demand: a read asks for the symbol's type, the type of its initializer
// is worked out right then, and a symbol asked for while it is already being worked out is a
// cycle (TS7022 for a variable, TS7023 when the initializer is a function). tsox walks the
// statements in source order, so a function that reads a later `const` met a name with no type
// yet and got the error sentinel, and every use of the result was unchecked.
//
// This module is the on-demand side. A read of an unannotated top-level variable with no type
// yet resolves its initializer here, under a stack of the symbols being resolved, and keeps the
// answer. What the initializer reports is dropped: the walk reaches the declaration later and
// reports it once there. A cycle is reported here, once for each symbol on it, because the walk
// cannot see a cycle that closes through a declaration it has not reached.
//
// Cost: a forward-read variable's initializer is inferred twice (here and in the walk). Only
// top-level unannotated declarators with a plain name are resolved; a nested one, a destructured
// one or an annotated one keeps its old path (an annotated one is already in the declare pass).

use oxc_ast::ast::{
    BindingPattern, Declaration, Expression, Function, Program, Statement, VariableDeclarator,
};
use oxc_semantic::{Scoping, SymbolId};
use oxc_span::{GetSpan, Span};

use super::context::CheckContext;
use crate::arena::TypeId;
use crate::fxhash::{FxHashMap, FxHashSet};

#[derive(Clone, Copy)]
enum Item<'ast> {
    Variable(&'ast VariableDeclarator<'ast>),
    Function(&'ast Function<'ast>),
}

#[derive(Default)]
pub struct LazyResolver<'ast> {
    // What can be worked out ahead of the walk, by symbol: an unannotated top-level variable, or
    // a top-level function declaration with an inferred return type.
    items: FxHashMap<SymbolId, Item<'ast>>,
    // The functions whose body the walk (or an earlier look-ahead) has already been through.
    done: FxHashSet<SymbolId>,
    // Above zero while a body is being walked ahead of its turn.
    pub silent: u32,
    memo: FxHashMap<SymbolId, TypeId>,
    stack: Vec<SymbolId>,
    circular: FxHashSet<SymbolId>,
    reported: FxHashSet<SymbolId>,
    // Cycle reports found while a resolution was still running: an outer resolution drops what
    // its initializer reported, so they are written once the stack is empty.
    pending: Vec<(crate::diagnostic_messages::DiagnosticMessage, Span)>,
}

impl<'ast> LazyResolver<'ast> {
    pub fn collect(&mut self, program: &'ast Program<'ast>) {
        for statement in &program.body {
            // `export function f` and `export const x` are read ahead like the bare forms.
            let declaration = match statement {
                Statement::FunctionDeclaration(func) => {
                    self.collect_function(func);
                    continue;
                }
                Statement::VariableDeclaration(declaration) => declaration,
                Statement::ExportDeclaration(export) => match &export.declaration {
                    Declaration::FunctionDeclaration(func) => {
                        self.collect_function(func);
                        continue;
                    }
                    Declaration::VariableDeclaration(declaration) => declaration,
                    _ => continue,
                },
                _ => continue,
            };
            if declaration.declare {
                continue;
            }
            for declarator in &declaration.declarations {
                if declarator.type_annotation.is_some() || declarator.init.is_none() {
                    continue;
                }
                if let BindingPattern::BindingIdentifier(id) = &declarator.id
                    && let Some(symbol) = id.symbol_id.get()
                {
                    self.items.insert(symbol, Item::Variable(declarator));
                }
            }
        }
    }

    fn collect_function(&mut self, func: &'ast Function<'ast>) {
        if func.body.is_some()
            && !func.declare
            && func.return_type.is_none()
            && func.type_parameters.is_none()
            && let Some(id) = &func.id
            && let Some(symbol) = id.symbol_id.get()
        {
            self.items.insert(symbol, Item::Function(func));
        }
    }

    fn variable(&self, symbol: SymbolId) -> Option<&'ast VariableDeclarator<'ast>> {
        match self.items.get(&symbol)? {
            Item::Variable(declarator) => Some(declarator),
            Item::Function(_) => None,
        }
    }

    fn function(&self, symbol: SymbolId) -> Option<&'ast Function<'ast>> {
        match self.items.get(&symbol)? {
            Item::Function(function) => Some(function),
            Item::Variable(_) => None,
        }
    }

    pub fn memoized(&self, symbol: SymbolId) -> Option<TypeId> {
        self.memo.get(&symbol).copied()
    }
}

// The type of `symbol` when it has no type yet and is an unannotated top-level variable.
pub(super) fn resolve<'ast>(
    symbol: SymbolId,
    scoping: &Scoping,
    ctx: &mut CheckContext<'ast, '_>,
) -> Option<TypeId> {
    if let Some(done) = ctx.lazy.memo.get(&symbol) {
        return Some(*done);
    }
    let declarator = ctx.lazy.variable(symbol)?;
    if let Some(position) = ctx.lazy.stack.iter().position(|s| *s == symbol) {
        // A cycle: everything from the first visit of this symbol on is part of it.
        let members: Vec<SymbolId> = ctx.lazy.stack[position..].to_vec();
        ctx.lazy.circular.extend(members);
        // The same quiet sentinel an unresolved read has always had; the symbols on the cycle
        // get `any` once the cycle is closed.
        return Some(ctx.arena.error());
    }
    let init = declarator.init.as_ref()?;
    // A generic function needs its type parameters in scope to be typed; the walk does that.
    let generic = match init {
        Expression::ArrowFunctionExpression(f) => f.type_parameters.is_some(),
        Expression::FunctionExpression(f) => f.type_parameters.is_some(),
        _ => false,
    };
    if generic {
        return None;
    }

    ctx.lazy.stack.push(symbol);
    let before = ctx.diagnostics.len();
    let outer_narrow = std::mem::take(&mut ctx.narrow);
    let outer_shadow = ctx.shadow.take();
    let outer_contextual = ctx.contextual.take();
    let inferred = ctx.during(crate::bridge::InferSite::ReadAhead, |ctx| {
        crate::bridge::expressions::infer_expression_type(init, scoping, ctx)
    });
    ctx.contextual = outer_contextual;
    ctx.shadow = outer_shadow;
    ctx.narrow = outer_narrow;
    ctx.diagnostics.truncate(before);
    ctx.lazy.stack.pop();

    let is_const = scoping.symbol_flags(symbol).is_const_variable();
    let mut answer = if is_const {
        inferred
    } else {
        crate::types::widen(&ctx.arena, inferred)
    };
    if conclude(symbol, scoping, ctx) {
        answer = ctx.arena.any();
    }
    flush_when_idle(ctx);
    ctx.lazy.memo.insert(symbol, answer);
    Some(answer)
}

// Whether `symbol` is on a cycle; the cycle is queued for a report when it has company.
fn conclude(symbol: SymbolId, scoping: &Scoping, ctx: &mut CheckContext<'_, '_>) -> bool {
    if !ctx.lazy.circular.contains(&symbol) {
        return false;
    }
    // One symbol alone is the direct self-reference the use-before-declaration pass owns.
    let alone = ctx.lazy.circular.len() == 1;
    if !alone
        && ctx.lazy.reported.insert(symbol)
        && let Some(declarator) = ctx.lazy.variable(symbol)
        && let Some(init) = declarator.init.as_ref()
        && ctx.option(crate::check_options::OptionField::NoImplicitAny)
    {
        let name = scoping.symbol_name(symbol).to_string();
        let message = if matches!(
            init,
            Expression::ArrowFunctionExpression(_) | Expression::FunctionExpression(_)
        ) {
            crate::diagnostic_messages::messages::return_implicitly_any(&name)
        } else {
            crate::diagnostic_messages::messages::variable_implicitly_any_circular(&name)
        };
        if ctx.option(crate::check_options::OptionField::NoImplicitAny) {
            ctx.lazy.pending.push((message, declarator.id.span()));
        }
    }
    true
}

fn flush_when_idle(ctx: &mut CheckContext<'_, '_>) {
    if ctx.lazy.stack.is_empty() {
        ctx.lazy.circular.clear();
        for (message, span) in std::mem::take(&mut ctx.lazy.pending) {
            ctx.error(message, span);
        }
    }
}

// The walk is about to infer the initializer of `symbol`. A read of it from inside that
// initializer (a getter that returns the object being built) is then a cycle, not a forward read.
pub(super) fn begin_walk(symbol: SymbolId, ctx: &mut CheckContext<'_, '_>) -> bool {
    if ctx.lazy.variable(symbol).is_some() {
        ctx.lazy.stack.push(symbol);
        true
    } else {
        false
    }
}

pub(super) fn end_walk(symbol: SymbolId, scoping: &Scoping, ctx: &mut CheckContext<'_, '_>) {
    ctx.lazy.stack.pop();
    conclude(symbol, scoping, ctx);
    flush_when_idle(ctx);
}

// The body walk of a function has finished (in its turn or ahead of it).
pub(crate) fn note_function_done(symbol: SymbolId, ctx: &mut CheckContext<'_, '_>) {
    ctx.lazy.done.insert(symbol);
}

// A call to a function declared further down would see the `any` placeholder for its return.
// tsc types the return on demand, so the body is walked now, with its diagnostics dropped
// (the walk reaches it later and reports them once). A function already being walked ahead is
// a cycle and keeps the placeholder; the call graph in `return_reads` reports it.
pub(super) fn walk_function_ahead<'ast>(
    symbol: SymbolId,
    scoping: &Scoping,
    ctx: &mut CheckContext<'ast, '_>,
) {
    if ctx.lazy.done.contains(&symbol)
        || ctx.lazy.stack.contains(&symbol)
        || ctx.overload_signatures.contains_key(&symbol)
    {
        return;
    }
    let Some(func) = ctx.lazy.function(symbol) else {
        return;
    };
    ctx.lazy.stack.push(symbol);
    ctx.lazy.silent += 1;
    let before = ctx.diagnostics.len();
    let outer_shadow = ctx.shadow.take();
    let outer_contextual = ctx.contextual.take();
    let outer_owner = ctx.return_reads.owner.take();
    let outer_in_return = std::mem::replace(&mut ctx.return_reads.in_return_expression, false);
    ctx.during(crate::bridge::InferSite::ReadAhead, |ctx| {
        crate::bridge::statements::check_function_ahead(func, scoping, ctx)
    });
    ctx.return_reads.owner = outer_owner;
    ctx.return_reads.in_return_expression = outer_in_return;
    ctx.contextual = outer_contextual;
    ctx.shadow = outer_shadow;
    ctx.diagnostics.truncate(before);
    ctx.lazy.silent -= 1;
    ctx.lazy.stack.pop();
    ctx.lazy.done.insert(symbol);
}
