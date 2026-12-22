//! Experiment: call effects recorded as data.
//!
//! Each discarded call (an expression statement whose value is a call, parentheses allowed) is
//! recorded with its callee's text and span and the kind the first matching rule gave it. For
//! an assertion or a predicate the record also carries the argument it narrows and the type it
//! narrows to. The rules are in `rules.rs`, as a table like the checker's other registries.
//! Calls that match no rule are recorded as `Other`.
//!
//! The checker does not call this module. It is an analysis over a parsed program, run on
//! demand, so nothing it finds can change a diagnostic. Whether it is adopted is decided later,
//! on measured results.
//!
//! Not covered yet: optional call chains (`f?.()`) and comma sequences (`a(), b();`).

pub mod effects;
pub mod layer;
mod report;
mod rules;
pub mod typed;

use std::collections::{HashMap, HashSet};

use oxc_ast::ast::{
    BindingPattern, CallExpression, Expression, ExpressionStatement, FormalParameter, Function,
    Program, TSFunctionType, TSType, TSTypePredicateName, VariableDeclarator,
};
use oxc_ast_visit::{Visit, walk};
use oxc_semantic::{Scoping, SymbolId};
use oxc_span::GetSpan;

pub use report::{Finding, findings, render};
pub use rules::{CallKind, Declared, Facts, Predicate, RULES, Rule};

/// Where the root name of a callee comes from, as the symbol table says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Origin {
    /// Declared in this file.
    Declared,
    /// An import binding.
    Imported,
    /// Rooted at `this`: a member of the enclosing class or object.
    This,
    /// No declaration the checker can see.
    Unknown,
}

/// One discarded call and what the rules made of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CallRecord {
    pub callee: String,
    pub start: u32,
    pub end: u32,
    pub kind: CallKind,
    /// Where the callee's root name comes from.
    pub origin: Origin,
    /// For an assertion or a predicate: the argument it narrows.
    pub argument: Option<ArgumentRecord>,
    /// For an assertion or a predicate: the type it narrows that argument to, as written.
    pub narrowed_to: Option<String>,
}

/// An argument of a call: its text and its span.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArgumentRecord {
    pub text: String,
    pub start: u32,
    pub end: u32,
}

/// The facts the rules read, gathered from `program` once.
pub fn facts(source: &str, program: &Program<'_>, checker_unresolved: HashSet<u32>) -> Facts {
    let mut facts = Facts {
        never: crate::bridge::reachability::never_functions(program),
        declared: HashMap::new(),
        checker_unresolved,
    };
    DeclaredFunctions {
        source,
        declared: &mut facts.declared,
    }
    .visit_program(program);
    facts
}

/// Every discarded call in `program`, in source order, including calls inside functions.
/// Every discarded call in `program`, in source order, including calls inside functions.
/// `checker_unresolved` holds the start offsets of the names the checker reports as unknown.
pub fn record_calls(
    source: &str,
    program: &Program<'_>,
    scoping: &Scoping,
    checker_unresolved: &HashSet<u32>,
) -> Vec<CallRecord> {
    let facts = facts(source, program, checker_unresolved.clone());
    let mut collector = Collector {
        source,
        scoping,
        facts: &facts,
        records: Vec::new(),
    };
    collector.visit_program(program);
    collector.records
}

/// The start offsets of the names the checker reports as unknown in `diagnostics`.
pub fn unresolved_starts(diagnostics: &[tsox_base::diagnostics::Diagnostic]) -> HashSet<u32> {
    use tsox_base::diagnostic_codes::DiagnosticCode;
    diagnostics
        .iter()
        .filter(|d| {
            matches!(
                d.code,
                DiagnosticCode::UnresolvedIdentifier | DiagnosticCode::MissingNodeTypes
            )
        })
        .map(|d| d.start)
        .collect()
}

struct Collector<'s> {
    source: &'s str,
    scoping: &'s Scoping,
    facts: &'s Facts,
    records: Vec<CallRecord>,
}

impl Collector<'_> {
    fn text(&self, start: u32, end: u32) -> String {
        self.source
            .get(start as usize..end as usize)
            .unwrap_or("")
            .to_string()
    }
}

impl<'a> Visit<'a> for Collector<'_> {
    fn visit_expression_statement(&mut self, statement: &ExpressionStatement<'a>) {
        if let Some(call) = discarded_call(&statement.expression) {
            let kind = RULES
                .iter()
                .find_map(|rule| (rule.run)(call, self.scoping, self.facts))
                .unwrap_or(CallKind::Other);

            let (argument, narrowed_to) = match kind {
                CallKind::Asserts | CallKind::Predicate => self.narrowing(call),
                _ => (None, None),
            };

            let span = call.callee.span();
            self.records.push(CallRecord {
                callee: self.text(span.start, span.end),
                start: span.start,
                end: span.end,
                kind,
                argument,
                narrowed_to,
                origin: root_origin(&call.callee, self.scoping),
            });
        }
        walk::walk_expression_statement(self, statement);
    }
}

impl Collector<'_> {
    /// The argument a call narrows and the type it narrows to, from its predicate.
    fn narrowing(&self, call: &CallExpression<'_>) -> (Option<ArgumentRecord>, Option<String>) {
        let Some(predicate) = rules::predicate_of(call, self.scoping, self.facts) else {
            return (None, None);
        };
        let Some(index) = rules::narrowed_argument_index(predicate, call) else {
            return (None, None);
        };
        let span = call.arguments[index].span();
        let argument = ArgumentRecord {
            text: self.text(span.start, span.end),
            start: span.start,
            end: span.end,
        };
        (Some(argument), predicate.narrowed.clone())
    }
}

/// The origin of a callee's root name: the identifier at the start of `a.b.c`, or the callee itself.
fn root_origin(callee: &Expression<'_>, scoping: &Scoping) -> Origin {
    let mut expression = callee;
    loop {
        match expression {
            Expression::ParenthesizedExpression(inner) => expression = &inner.expression,
            Expression::StaticMemberExpression(member) => expression = &member.object,
            Expression::ComputedMemberExpression(member) => expression = &member.object,
            Expression::Identifier(identifier) => {
                return match identifier
                    .reference_id
                    .get()
                    .and_then(|reference| scoping.get_reference(reference).symbol_id())
                {
                    None => Origin::Unknown,
                    Some(symbol) if scoping.symbol_flags(symbol).is_import() => Origin::Imported,
                    Some(_) => Origin::Declared,
                };
            }
            Expression::ThisExpression(_) => return Origin::This,
            _ => return Origin::Unknown,
        }
    }
}

pub(super) fn discarded_call<'e, 'a>(
    mut expression: &'e Expression<'a>,
) -> Option<&'e CallExpression<'a>> {
    while let Expression::ParenthesizedExpression(inner) = expression {
        expression = &inner.expression;
    }
    match expression {
        Expression::CallExpression(call) => Some(call),
        _ => None,
    }
}

/// Records what each declared function says about its calls, keyed by the function's symbol.
struct DeclaredFunctions<'d, 's> {
    source: &'s str,
    declared: &'d mut HashMap<SymbolId, Declared>,
}

impl<'a> Visit<'a> for DeclaredFunctions<'_, '_> {
    fn visit_variable_declarator(&mut self, declarator: &VariableDeclarator<'a>) {
        if let BindingPattern::BindingIdentifier(id) = &declarator.id
            && let Some(symbol) = id.symbol_id.get()
            && let Some(annotation) = &declarator.type_annotation
            && let TSType::TSFunctionType(function_type) = &annotation.type_annotation
            && let Some(predicate) = self.function_type_predicate(function_type)
        {
            self.declared.insert(
                symbol,
                Declared {
                    predicate: Some(predicate),
                    ..Declared::default()
                },
            );
        }
        walk::walk_variable_declarator(self, declarator);
    }

    fn visit_formal_parameter(&mut self, parameter: &FormalParameter<'a>) {
        if let BindingPattern::BindingIdentifier(id) = &parameter.pattern
            && let Some(symbol) = id.symbol_id.get()
            && let Some(annotation) = &parameter.type_annotation
            && let TSType::TSFunctionType(function_type) = &annotation.type_annotation
            && let Some(predicate) = self.function_type_predicate(function_type)
        {
            self.declared.insert(
                symbol,
                Declared {
                    predicate: Some(predicate),
                    ..Declared::default()
                },
            );
        }
        walk::walk_formal_parameter(self, parameter);
    }

    fn visit_function(&mut self, function: &Function<'a>, flags: oxc_semantic::ScopeFlags) {
        if let Some(symbol) = function.id.as_ref().and_then(|id| id.symbol_id.get()) {
            let mut info = Declared {
                is_async: function.r#async,
                ..Declared::default()
            };
            if let Some(annotation) = &function.return_type {
                match &annotation.type_annotation {
                    TSType::TSTypePredicate(predicate) => {
                        let param_index = match &predicate.parameter_name {
                            TSTypePredicateName::Identifier(name) => {
                                param_position(function, name.name.as_str())
                            }
                            TSTypePredicateName::This(_) => None,
                        };
                        let narrowed = predicate.type_annotation.as_ref().map(|annotation| {
                            let span = annotation.type_annotation.span();
                            self.source
                                .get(span.start as usize..span.end as usize)
                                .unwrap_or("")
                                .to_string()
                        });
                        info.predicate = Some(Predicate {
                            asserts: predicate.asserts,
                            param_index,
                            narrowed,
                        });
                    }
                    TSType::TSVoidKeyword(_) => info.void = true,
                    _ => {}
                }
            }
            self.declared.insert(symbol, info);
        }
        walk::walk_function(self, function, flags);
    }
}

impl DeclaredFunctions<'_, '_> {
    /// The predicate of a function type written as a type annotation: `(x: T) => asserts x is U`.
    fn function_type_predicate(&self, function_type: &TSFunctionType<'_>) -> Option<Predicate> {
        let TSType::TSTypePredicate(predicate) = &function_type.return_type.type_annotation else {
            return None;
        };
        let param_index = match &predicate.parameter_name {
            TSTypePredicateName::Identifier(name) => function_type.params.items.iter().position(|param| {
                matches!(&param.pattern, BindingPattern::BindingIdentifier(p) if p.name.as_str() == name.name.as_str())
            }),
            TSTypePredicateName::This(_) => None,
        };
        let narrowed = predicate.type_annotation.as_ref().map(|annotation| {
            let span = annotation.type_annotation.span();
            self.source
                .get(span.start as usize..span.end as usize)
                .unwrap_or("")
                .to_string()
        });
        Some(Predicate {
            asserts: predicate.asserts,
            param_index,
            narrowed,
        })
    }
}

/// The position of the parameter called `name`, if the function declares one.
fn param_position(function: &Function<'_>, name: &str) -> Option<usize> {
    function.params.items.iter().position(|param| {
        matches!(&param.pattern, BindingPattern::BindingIdentifier(id) if id.name.as_str() == name)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use oxc_allocator::Allocator;
    use oxc_parser::Parser;
    use oxc_semantic::SemanticBuilder;
    use oxc_span::SourceType;

    fn parse_and_record(source: &str) -> Vec<CallRecord> {
        let allocator = Allocator::default();
        let parsed = Parser::new(&allocator, source, SourceType::ts()).parse();
        let semantic = SemanticBuilder::new().build(&parsed.program).semantic;
        let mut arena = crate::arena::TypeArena::new();
        let (diagnostics, _) = crate::bridge::check_program_with_state(
            source,
            "t.ts",
            crate::types::FileId::ROOT,
            &mut arena,
        )
        .expect("checks");
        record_calls(
            source,
            &parsed.program,
            semantic.scoping(),
            &unresolved_starts(&diagnostics),
        )
    }

    fn recorded(source: &str) -> Vec<(String, CallKind)> {
        parse_and_record(source)
            .into_iter()
            .map(|record| (record.callee, record.kind))
            .collect()
    }

    #[test]
    fn there_are_ten_rules_with_unique_names_and_docs() {
        assert_eq!(RULES.len(), 11);
        let mut seen = std::collections::HashSet::new();
        for rule in RULES {
            assert!(seen.insert(rule.name), "duplicate rule {}", rule.name);
            assert!(!rule.doc.is_empty());
        }
    }

    #[test]
    fn each_rule_records_its_kind() {
        let source = "\
function fail(): never { throw new Error(); }
declare function assertIsString(x: unknown): asserts x is string;
declare function isString(x: unknown): x is string;
async function save() {}
function log(): void {}
function run() {}
declare const value: unknown;
const obj = { method() {} };
fail();
assertIsString(value);
isString(value);
save();
log();
(() => 1)();
obj.method();
eval(\"1\");
missing();
process.exit(1);
run();
";
        assert_eq!(
            recorded(source),
            vec![
                ("fail".to_string(), CallKind::Never),
                ("assertIsString".to_string(), CallKind::Asserts),
                ("isString".to_string(), CallKind::Predicate),
                ("save".to_string(), CallKind::Async),
                ("log".to_string(), CallKind::Void),
                ("(() => 1)".to_string(), CallKind::Iife),
                ("obj.method".to_string(), CallKind::Member),
                ("eval".to_string(), CallKind::Eval),
                ("missing".to_string(), CallKind::Unresolved),
                // The checker reports `process` as unknown here (no Node types), so the call is a member call.
                ("process.exit".to_string(), CallKind::Member),
                ("run".to_string(), CallKind::Other),
            ]
        );
    }

    #[test]
    fn callee_origins_say_where_the_root_name_comes_from() {
        let source = "import imported from \"lib\";\nfunction local() {}\nconst obj = { method() {} };\nlocal();\nimported();\nobj.method();\nimported.method();\n";
        let allocator = Allocator::default();
        let parsed = Parser::new(&allocator, source, SourceType::ts()).parse();
        let semantic = SemanticBuilder::new().build(&parsed.program).semantic;
        let origins: Vec<Origin> = record_calls(
            source,
            &parsed.program,
            semantic.scoping(),
            &Default::default(),
        )
        .into_iter()
        .map(|record| record.origin)
        .collect();
        assert_eq!(
            origins,
            vec![
                Origin::Declared,
                Origin::Imported,
                Origin::Declared,
                Origin::Imported
            ]
        );
    }

    #[test]
    fn a_super_call_is_recorded_as_a_super_call() {
        let source =
            "class Base {}\nclass Child extends Base {\n  constructor() {\n    super();\n  }\n}\n";
        assert_eq!(
            recorded(source),
            vec![("super".to_string(), CallKind::SuperCall)]
        );
    }

    #[test]
    fn process_exit_on_a_declared_process_is_a_member_call() {
        // `process_exit` is the Node global only; a `process` declared in the file is not it.
        let source = "declare const process: { exit(code: number): never };\nprocess.exit(1);\n";
        assert_eq!(
            recorded(source),
            vec![("process.exit".to_string(), CallKind::Member)]
        );
    }

    #[test]
    fn unknown_names_are_unresolved_only_where_the_checker_reports_them() {
        let source = "declared();\nfunction known() {}\nknown();\n";
        assert_eq!(
            recorded(source),
            vec![
                ("declared".to_string(), CallKind::Unresolved),
                ("known".to_string(), CallKind::Other),
            ]
        );
    }

    #[test]
    fn an_assertion_records_the_argument_it_narrows_and_the_type() {
        let source = "\
declare function assertIsString(x: unknown): asserts x is string;
declare const value: unknown;
assertIsString(value);
";
        let records = parse_and_record(source);
        let record = records.last().expect("one record");
        assert_eq!(record.kind, CallKind::Asserts);
        assert_eq!(record.narrowed_to.as_deref(), Some("string"));
        let argument = record.argument.as_ref().expect("the narrowed argument");
        assert_eq!(argument.text, "value");
        assert_eq!(
            &source[argument.start as usize..argument.end as usize],
            "value"
        );
    }

    #[test]
    fn a_predicate_takes_the_argument_at_the_parameter_it_names() {
        let source = "\
declare function isNumber(a: unknown, b: unknown): b is number;
declare const first: unknown;
declare const second: unknown;
isNumber(first, second);
";
        let record = parse_and_record(source).pop().expect("one record");
        assert_eq!(record.kind, CallKind::Predicate);
        assert_eq!(record.narrowed_to.as_deref(), Some("number"));
        assert_eq!(record.argument.expect("argument").text, "second");
    }

    #[test]
    fn an_assertion_with_no_type_narrows_without_a_type() {
        let source = "\
declare function assertTruthy(x: unknown): asserts x;
declare const value: unknown;
assertTruthy(value);
";
        let record = parse_and_record(source).pop().expect("one record");
        assert_eq!(record.kind, CallKind::Asserts);
        assert_eq!(record.narrowed_to, None);
        assert_eq!(record.argument.expect("argument").text, "value");
    }

    #[test]
    fn a_predicate_naming_no_parameter_is_not_an_assertion() {
        let source = "\
declare function weird(y: unknown): asserts x;
declare const value: unknown;
weird(value);
";
        let record = parse_and_record(source).pop().expect("one record");
        assert_eq!(record.kind, CallKind::Other);
        assert_eq!(record.argument, None);
    }

    #[test]
    fn a_call_with_no_argument_for_the_predicate_is_not_an_assertion() {
        let source = "\
declare function assertIsString(x: unknown): asserts x is string;
assertIsString();
";
        let record = parse_and_record(source).pop().expect("one record");
        assert_eq!(record.kind, CallKind::Other);
        assert_eq!(record.argument, None);
    }
}

thread_local! {
    static ENABLED: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

/// Turns the effects layer on or off for the current thread. Used by tests, as the flow layer
/// does with its own switch.
pub fn enable_for_current_thread(on: bool) {
    ENABLED.with(|cell| cell.set(Some(on)));
}

/// Whether the effects layer runs on this thread by override. Tests set it with
/// `enable_for_current_thread`; a project or a run turns the layer on through `CheckOptions::effects`,
/// which the checker reads with `effects_on`.
pub fn enabled() -> bool {
    ENABLED.with(|cell| cell.get()).unwrap_or(false)
}

/// Whether the effects layer runs for the unit being checked.
pub fn effects_on(ctx: &crate::bridge::context::CheckContext<'_, '_>) -> bool {
    ctx.option(crate::check_options::OptionField::Effects) || enabled()
}

pub use effects::Verdict;
