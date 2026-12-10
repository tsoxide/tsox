//! Ten small rules for a discarded call. A rule answers the kind of a call, or `None` when the
//! call is not its shape. `RULES` is tried in order and the first answer is kept, so a rule
//! that accepts a shape another also accepts must come first.

use std::collections::{HashMap, HashSet};

use oxc_ast::ast::{CallExpression, Expression};
use oxc_semantic::{Scoping, SymbolId};

/// What a discarded call was taken to do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CallKind {
    Never,
    Asserts,
    Predicate,
    Async,
    Void,
    Iife,
    Member,
    Unresolved,
    Eval,
    SuperCall,
    Other,
}

/// A type predicate in a function's return type: `x is T` or `asserts x [is T]`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Predicate {
    pub asserts: bool,
    /// Position of the parameter the predicate names, if the function declares it.
    pub param_index: Option<usize>,
    /// The type text after `is`, if written. `asserts x` alone has none.
    pub narrowed: Option<String>,
}

/// What a function's own declaration says about its calls.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Declared {
    pub predicate: Option<Predicate>,
    pub is_async: bool,
    pub void: bool,
}

/// The facts the rules read, computed once per program.
#[derive(Default)]
pub struct Facts {
    pub never: HashSet<SymbolId>,
    pub declared: HashMap<SymbolId, Declared>,
    /// Start offsets of the names the checker itself reports as unknown (`Cannot find name`).
    pub checker_unresolved: HashSet<u32>,
}

pub type RuleFn = for<'a> fn(&CallExpression<'a>, &Scoping, &Facts) -> Option<CallKind>;

pub struct Rule {
    pub name: &'static str,
    pub doc: &'static str,
    pub run: RuleFn,
}

pub const RULES: &[Rule] = &[
    Rule {
        name: "super_call",
        doc: "`super(...)`: the parent constructor call, which must run before `this` is used.",
        run: super_call,
    },
    Rule {
        name: "eval_call",
        doc: "`eval(...)` with no declaration of its own: tsox does not support `eval`.",
        run: eval_call,
    },
    Rule {
        name: "never_call",
        doc: "`f()` where `f` is declared to return `never`.",
        run: never_call,
    },
    Rule {
        name: "asserts_call",
        doc: "`f(x)` where `f` is declared to return `asserts x` or `asserts x is T`.",
        run: asserts_call,
    },
    Rule {
        name: "predicate_call",
        doc: "`f(x)` where `f` is declared to return a type predicate `x is T`.",
        run: predicate_call,
    },
    Rule {
        name: "process_exit",
        doc: "`process.exit(...)` where `process` is a known global (the checker does not report it): never returns.",
        run: process_exit,
    },
    Rule {
        name: "async_call",
        doc: "`f()` where `f` is declared `async`: its promise is discarded.",
        run: async_call,
    },
    Rule {
        name: "void_call",
        doc: "`f()` where `f` is declared to return `void`.",
        run: void_call,
    },
    Rule {
        name: "iife",
        doc: "`(function () { ... })()` or `(() => ...)()`: a function called where it is written.",
        run: iife,
    },
    Rule {
        name: "member_call",
        doc: "`a.b()` or `a[b]()`: a method call on a value.",
        run: member_call,
    },
    Rule {
        name: "unresolved_call",
        doc: "`f()` where `f` is not declared in this file (a global or a missing name).",
        run: unresolved_call,
    },
];

fn unwrap_parens<'e, 'a>(mut expression: &'e Expression<'a>) -> &'e Expression<'a> {
    while let Expression::ParenthesizedExpression(inner) = expression {
        expression = &inner.expression;
    }
    expression
}

/// The symbol of a callee written as a plain name (parentheses allowed), if it has one.
fn callee_symbol(call: &CallExpression<'_>, scoping: &Scoping) -> Option<SymbolId> {
    let Expression::Identifier(identifier) = unwrap_parens(&call.callee) else {
        return None;
    };
    identifier
        .reference_id
        .get()
        .and_then(|reference| scoping.get_reference(reference).symbol_id())
}

/// Whether a callee written as a plain name is not declared in this file.
fn callee_is_undeclared(call: &CallExpression<'_>, scoping: &Scoping) -> bool {
    let Expression::Identifier(identifier) = unwrap_parens(&call.callee) else {
        return false;
    };
    identifier
        .reference_id
        .get()
        .is_some_and(|reference| scoping.get_reference(reference).symbol_id().is_none())
}

/// The predicate of a call to a declared function, if it has one.
pub fn predicate_of<'f>(
    call: &CallExpression<'_>,
    scoping: &Scoping,
    facts: &'f Facts,
) -> Option<&'f Predicate> {
    let symbol = callee_symbol(call, scoping)?;
    facts.declared.get(&symbol)?.predicate.as_ref()
}

/// The argument a predicate narrows: the one at the parameter it names. `None` when the
/// predicate names no parameter or the call passes too few arguments.
pub fn narrowed_argument_index(predicate: &Predicate, call: &CallExpression<'_>) -> Option<usize> {
    let index = predicate.param_index?;
    (index < call.arguments.len()).then_some(index)
}

fn declared_is(
    call: &CallExpression<'_>,
    scoping: &Scoping,
    facts: &Facts,
    test: impl Fn(&Declared) -> bool,
) -> bool {
    callee_symbol(call, scoping)
        .and_then(|symbol| facts.declared.get(&symbol))
        .is_some_and(test)
}

fn eval_call<'a>(call: &CallExpression<'a>, scoping: &Scoping, _: &Facts) -> Option<CallKind> {
    let Expression::Identifier(identifier) = unwrap_parens(&call.callee) else {
        return None;
    };
    (identifier.name == "eval" && callee_is_undeclared(call, scoping)).then_some(CallKind::Eval)
}

fn never_call<'a>(call: &CallExpression<'a>, scoping: &Scoping, facts: &Facts) -> Option<CallKind> {
    if call.optional {
        return None;
    }
    let symbol = callee_symbol(call, scoping)?;
    facts.never.contains(&symbol).then_some(CallKind::Never)
}

fn asserts_call<'a>(
    call: &CallExpression<'a>,
    scoping: &Scoping,
    facts: &Facts,
) -> Option<CallKind> {
    let predicate = predicate_of(call, scoping, facts)?;
    (predicate.asserts && narrowed_argument_index(predicate, call).is_some())
        .then_some(CallKind::Asserts)
}

fn predicate_call<'a>(
    call: &CallExpression<'a>,
    scoping: &Scoping,
    facts: &Facts,
) -> Option<CallKind> {
    let predicate = predicate_of(call, scoping, facts)?;
    (!predicate.asserts && narrowed_argument_index(predicate, call).is_some())
        .then_some(CallKind::Predicate)
}

fn process_exit<'a>(
    call: &CallExpression<'a>,
    scoping: &Scoping,
    facts: &Facts,
) -> Option<CallKind> {
    let Expression::StaticMemberExpression(member) = unwrap_parens(&call.callee) else {
        return None;
    };
    let Expression::Identifier(object) = unwrap_parens(&member.object) else {
        return None;
    };
    // Only when `process` is a known global: a file declaration or a name the checker cannot
    // find (no Node types) leaves what `process.exit` does unknown.
    let is_process = object.name == "process"
        && !facts.checker_unresolved.contains(&object.span.start)
        && object
            .reference_id
            .get()
            .is_some_and(|reference| scoping.get_reference(reference).symbol_id().is_none());
    (is_process && member.property.name == "exit").then_some(CallKind::Never)
}

fn async_call<'a>(call: &CallExpression<'a>, scoping: &Scoping, facts: &Facts) -> Option<CallKind> {
    declared_is(call, scoping, facts, |d| d.is_async).then_some(CallKind::Async)
}

fn void_call<'a>(call: &CallExpression<'a>, scoping: &Scoping, facts: &Facts) -> Option<CallKind> {
    declared_is(call, scoping, facts, |d| d.void).then_some(CallKind::Void)
}

fn super_call<'a>(call: &CallExpression<'a>, _: &Scoping, _: &Facts) -> Option<CallKind> {
    matches!(unwrap_parens(&call.callee), Expression::Super(_)).then_some(CallKind::SuperCall)
}

fn iife<'a>(call: &CallExpression<'a>, _: &Scoping, _: &Facts) -> Option<CallKind> {
    match unwrap_parens(&call.callee) {
        Expression::FunctionExpression(_) | Expression::ArrowFunctionExpression(_) => {
            Some(CallKind::Iife)
        }
        _ => None,
    }
}

fn member_call<'a>(call: &CallExpression<'a>, _: &Scoping, _: &Facts) -> Option<CallKind> {
    match unwrap_parens(&call.callee) {
        Expression::StaticMemberExpression(_) | Expression::ComputedMemberExpression(_) => {
            Some(CallKind::Member)
        }
        _ => None,
    }
}

fn unresolved_call<'a>(call: &CallExpression<'a>, _: &Scoping, facts: &Facts) -> Option<CallKind> {
    let Expression::Identifier(identifier) = unwrap_parens(&call.callee) else {
        return None;
    };
    facts
        .checker_unresolved
        .contains(&identifier.span.start)
        .then_some(CallKind::Unresolved)
}
