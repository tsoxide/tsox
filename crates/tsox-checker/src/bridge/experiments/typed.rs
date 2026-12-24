//! The type-based reading of discarded calls. Runs after a file's bodies are checked, and reads
//! the checker's symbol types and arena, so a call's `never` comes from the type the checker
//! gave the callee and not from its annotation text.
//!
//! It only observes. The result travels in the checker's metrics, so nothing it finds can change
//! a diagnostic.

use oxc_ast::ast::{CallExpression, Expression, ExpressionStatement, Program};
use oxc_ast_visit::{Visit, walk};
use oxc_span::GetSpan;

use std::collections::HashMap;

use oxc_semantic::{Scoping, SymbolId};

use crate::arena::{TypeArena, TypeId};
use crate::bridge::context::TypePredicate;
use crate::symbol_map::SymbolTypeMap;
use crate::type_display::display_type;
use crate::types::Type;

/// One discarded call, read from the checker's types.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TypedCall {
    pub start: u32,
    pub end: u32,
    /// The callee's type is a function whose return type is `never`.
    pub never: bool,
    /// The callee has an `asserts` predicate in the checker's predicate table.
    pub asserts: bool,
    /// The type the predicate narrows to, as the checker prints it (`string` for `asserts x is string`).
    pub narrowed_to: Option<String>,
    /// Whether the callee's return type is a `Promise`. `None` when the checker has no type for the
    /// callee, which is not the same as "not a promise".
    pub returns_promise: Option<bool>,
    /// Whether the call's own result type is a `Promise`, for any callee shape.
    pub result_promise: Option<bool>,
}

/// Reads the discarded calls of a checked file. The checker keeps the result in its metrics.
pub fn observe(
    program: &Program<'_>,
    scoping: &Scoping,
    symbols: &SymbolTypeMap,
    arena: &TypeArena,
    predicates: &HashMap<SymbolId, TypePredicate>,
    call_results: &[(u32, TypeId)],
    source: &str,
) -> Vec<TypedCall> {
    // tsc counts an assertion only when the callee is declared with an explicit annotation.
    let declared = super::facts(source, program, Default::default()).declared;
    let explicit = crate::bridge::reachability::never_functions(program);
    let mut collector = Collector {
        scoping,
        symbols,
        arena,
        predicates,
        call_results,
        explicit: &explicit,
        declared: &declared,
        calls: Vec::new(),
    };
    collector.visit_program(program);
    collector.calls
}

struct Collector<'a> {
    scoping: &'a Scoping,
    symbols: &'a SymbolTypeMap,
    arena: &'a TypeArena,
    predicates: &'a HashMap<SymbolId, TypePredicate>,
    call_results: &'a [(u32, TypeId)],
    /// Callees whose declaration carries an explicit `never` annotation. tsc counts only these.
    explicit: &'a std::collections::HashSet<SymbolId>,
    declared: &'a HashMap<SymbolId, super::Declared>,
    calls: Vec<TypedCall>,
}

impl<'a> Visit<'a> for Collector<'_> {
    fn visit_expression_statement(&mut self, statement: &ExpressionStatement<'a>) {
        if let Some(call) = super::discarded_call(&statement.expression) {
            let span = call.callee.span();
            let never = self.callee_returns_never(call);
            let predicate = self
                .callee_symbol(call)
                .and_then(|symbol| self.predicates.get(&symbol));
            let explicit_assertion = self.callee_symbol(call).is_some_and(|symbol| {
                self.declared
                    .get(&symbol)
                    .and_then(|declared| declared.predicate.as_ref())
                    .is_some_and(|predicate| predicate.asserts)
            });
            let asserts =
                predicate.is_some_and(|predicate| predicate.asserts) && explicit_assertion;
            let narrowed_to = predicate
                .and_then(|predicate| predicate.type_id)
                .map(|type_id| display_type(self.arena, type_id));
            let returns_promise = self.callee_returns_promise(call);
            let result_promise = self
                .call_results
                .iter()
                .rev()
                .find(|(start, _)| *start == span.start)
                .map(|(_, type_id)| matches!(self.arena.app_parts(*type_id), Some(("Promise", _))));
            self.calls.push(TypedCall {
                start: span.start,
                end: span.end,
                never,
                asserts,
                narrowed_to,
                returns_promise,
                result_promise,
            });
        }
        walk::walk_expression_statement(self, statement);
    }
}

impl Collector<'_> {
    fn callee_symbol(&self, call: &CallExpression<'_>) -> Option<SymbolId> {
        let mut callee = &call.callee;
        while let Expression::ParenthesizedExpression(inner) = callee {
            callee = &inner.expression;
        }
        let Expression::Identifier(identifier) = callee else {
            return None;
        };
        identifier
            .reference_id
            .get()
            .and_then(|reference| self.scoping.get_reference(reference).symbol_id())
    }

    /// Whether the callee's return type is a `Promise`. `None` when the checker has no type for the
    /// callee.
    fn callee_returns_promise(&self, call: &CallExpression<'_>) -> Option<bool> {
        let symbol = self.callee_symbol(call)?;
        let type_id = self.symbols.get(symbol)?;
        match self.arena.get(type_id) {
            Type::Function(function) => Some(matches!(
                self.arena.app_parts(function.return_type),
                Some(("Promise", _))
            )),
            _ => None,
        }
    }

    fn callee_returns_never(&self, call: &CallExpression<'_>) -> bool {
        let Some(symbol) = self.callee_symbol(call) else {
            return false;
        };
        if !self.explicit.contains(&symbol) {
            return false;
        }
        let Some(type_id) = self.symbols.get(symbol) else {
            return false;
        };
        match self.arena.get(type_id) {
            Type::Function(function) => matches!(self.arena.get(function.return_type), Type::Never),
            _ => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::arena::TypeArena;
    use crate::bridge::check_program_with_state;
    use crate::types::FileId;

    fn typed_of(source: &str) -> Vec<TypedCall> {
        crate::bridge::experiments::enable_for_current_thread(true);
        let mut arena = TypeArena::new();
        let (_, metrics) =
            check_program_with_state(source, "t.ts", FileId::ROOT, &mut arena).expect("checks");
        metrics.typed_calls
    }

    #[test]
    fn a_discarded_call_to_an_async_function_returns_a_promise() {
        let calls = typed_of("async function f() { return 1; }\nf();\n");
        assert_eq!(
            calls.iter().map(|c| c.returns_promise).collect::<Vec<_>>(),
            vec![Some(true)]
        );
    }

    #[test]
    fn a_discarded_call_to_a_plain_function_does_not_return_a_promise() {
        let calls = typed_of("function h(): number { return 1; }\nh();\n");
        assert_eq!(
            calls.iter().map(|c| c.returns_promise).collect::<Vec<_>>(),
            vec![Some(false)]
        );
    }

    #[test]
    fn a_discarded_method_call_is_read_from_its_result_type() {
        let calls = typed_of("const o = { async m() { return 1; } };\no.m();\n");
        assert_eq!(
            calls.iter().map(|c| c.result_promise).collect::<Vec<_>>(),
            vec![Some(true)]
        );
    }

    #[test]
    fn a_discarded_call_with_a_non_promise_result_is_not_a_promise() {
        let calls = typed_of("function h(): number { return 1; }\nh();\n");
        assert_eq!(
            calls.iter().map(|c| c.result_promise).collect::<Vec<_>>(),
            vec![Some(false)]
        );
    }

    #[test]
    fn a_discarded_call_to_an_unknown_name_has_no_known_return_type() {
        let calls = typed_of("unknownFn();\n");
        assert_eq!(
            calls.iter().map(|c| c.returns_promise).collect::<Vec<_>>(),
            vec![None]
        );
    }

    #[test]
    fn a_call_to_a_function_annotated_never_is_read_as_never() {
        let source = "function fail(): never { throw new Error(\"x\"); }\nfail();\nfunction run() {}\nrun();\n";
        let calls = typed_of(source);
        let flags: Vec<bool> = calls.iter().map(|call| call.never).collect();
        assert_eq!(flags, vec![true, false]);
    }
}
