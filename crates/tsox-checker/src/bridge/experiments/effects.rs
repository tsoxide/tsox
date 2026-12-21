//! Effects of calls and assignments that can be recognized from syntax and the symbol table.
//!
//! Call effects: known I/O APIs of Node modules (bound by an import or a top-level `require`),
//! clock and randomness reads, dynamic code (`eval`, `Function`), and calls of a callback that
//! arrived as a parameter. Mutation effects: assignments to a property of a parameter, through
//! `this`, or of an undeclared global.
//!
//! Every fact carries where its knowledge came from and how sure it is, so a missing fact is
//! never read as the absence of an effect.
//!
//! Not covered: effects that need types (promise rejection, nullable returns), effects that need
//! data flow (aliasing, resources, callback escape), and calls through an object passed in
//! (dependency injection), re-exported wrappers, destructured `require`, and `require` inside a
//! function body.

use std::collections::{HashMap, HashSet};

use oxc_ast::ast::{
    Argument, AssignmentExpression, AssignmentTarget, BindingPattern, CallExpression, Expression,
    IdentifierReference, ImportDeclarationSpecifier, ModuleExportName, NewExpression, Program,
    Statement,
};
use oxc_ast_visit::{Visit, walk};
use oxc_semantic::{Scoping, SymbolId};

use crate::portable::{EffectCode, EffectVerdict, ExportEffects};
use oxc_span::GetSpan;

/// What a call is known or likely to do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CallEffect {
    FileRead,
    FileWrite,
    CommandExecution,
    Network,
    Clock,
    Randomness,
    DynamicCode,
    InvokesCallbackParam,
    ConsoleOutput,
    ConcurrentExecution,
    ProcessInteraction,
    /// `require(...)` of a module the file does not declare: loading it runs that module's code.
    ModuleLoad,
    /// `assert(...)` from the `assert` module: throws when the check fails.
    Assertion,
}

/// What an assignment changes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MutationKind {
    /// A property of the parameter at this position is assigned: the caller's object changes.
    Argument(usize),
    /// A property of `this` is assigned.
    Receiver,
    /// A property of an undeclared name is assigned.
    Global,
    /// A variable declared outside the function that assigns it is assigned.
    Closure,
    /// A property of something that is not a name or `this` (e.g. a call result) is assigned.
    Unknown,
}

/// A contract a declaration states about its calls. Read from annotations only.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContractEffect {
    /// The declared return type is `never`.
    NeverReturns,
    /// The declared return type is `asserts x` or `asserts x is T`.
    AssertsArgument,
    /// The declared return type is `x is T`.
    ReturnsTypePredicate,
    /// The function is declared `async`.
    AsyncExecution,
}

/// How a call exits: a `throw` that runs whenever the function body does, or one that may not.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ControlEffect {
    MayThrow,
    AlwaysThrows,
}

/// One effect: a call, an assignment, a read of the process environment, or a control exit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Effect {
    Call(CallEffect),
    Mutation(MutationKind),
    /// A read of `process.env`.
    ProcessEnvironment,
    Control(ControlEffect),
    /// A call whose result the checker types as a `Promise`, discarded: the promise is never
    /// awaited or handled, so a rejection goes unhandled.
    DiscardedPromise,
    /// A contract the callee's declaration states, as a call-level fact.
    Contract(ContractEffect),
}

/// Where the knowledge came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EffectSource {
    /// A built-in table of known APIs.
    BuiltinKnowledge,
    /// The shape of the syntax alone.
    SyntacticShape,
}

/// How sure the fact is. `Known` is a bound or built-in name; `Possible` is a name that could be
/// declared elsewhere, or a call whose target may or may not be the parameter it looks like.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EffectConfidence {
    Known,
    Possible,
}

/// One effect fact: what it is, the text and span it is about, and the evidence behind it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EffectFact {
    pub effect: Effect,
    pub text: String,
    pub start: u32,
    pub end: u32,
    pub source: EffectSource,
    pub confidence: EffectConfidence,
}

/// A top-level name bound to a module.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Binding {
    /// The module object (`import fs from "fs"`, `const fs = require("fs")`); a call is
    /// `fs.method(...)`.
    Module(String),
    /// A named export (`import { readFile } from "fs"`); a call is `readFile(...)`.
    Named { module: String, export: String },
}

/// Whether a module name is the `assert` module, with or without the `node:` prefix.
fn is_assert_module(module: &str) -> bool {
    module.strip_prefix("node:").unwrap_or(module) == "assert"
}

/// The call effect of `module.method` according to the built-in table.
fn known_api(module: &str, method: &str) -> Option<CallEffect> {
    let module = module.strip_prefix("node:").unwrap_or(module);
    match (module, method) {
        (
            "fs" | "fs/promises",
            "readFile" | "readFileSync" | "readdir" | "readdirSync" | "stat" | "statSync"
            | "access" | "createReadStream" | "open" | "openSync",
        ) => Some(CallEffect::FileRead),
        (
            "fs" | "fs/promises",
            "writeFile" | "writeFileSync" | "appendFile" | "appendFileSync" | "createWriteStream"
            | "unlink" | "unlinkSync" | "rm" | "rmSync" | "rmdir" | "rmdirSync" | "mkdir"
            | "mkdirSync" | "rename" | "renameSync" | "copyFile" | "copyFileSync",
        ) => Some(CallEffect::FileWrite),
        (
            "child_process",
            "exec" | "execSync" | "execFile" | "execFileSync" | "spawn" | "spawnSync" | "fork",
        ) => Some(CallEffect::CommandExecution),
        ("http" | "https", "request" | "get") => Some(CallEffect::Network),
        ("net", "connect" | "createConnection") => Some(CallEffect::Network),
        ("tls", "connect") => Some(CallEffect::Network),
        (
            "crypto",
            "randomBytes" | "randomUUID" | "randomInt" | "randomFill" | "randomFillSync"
            | "randomBytesSync",
        ) => Some(CallEffect::Randomness),
        _ => None,
    }
}

fn export_name(name: &ModuleExportName<'_>) -> String {
    match name {
        ModuleExportName::IdentifierName(identifier) => identifier.name.to_string(),
        ModuleExportName::IdentifierReference(identifier) => identifier.name.to_string(),
        ModuleExportName::StringLiteral(literal) => literal.value.to_string(),
    }
}

/// The module a top-level `require("...")` call names, if the expression is one.
fn required_module(expression: &Expression<'_>) -> Option<String> {
    let Expression::CallExpression(call) = expression else {
        return None;
    };
    let Expression::Identifier(callee) = &call.callee else {
        return None;
    };
    if callee.name != "require" {
        return None;
    }
    match call.arguments.first()? {
        Argument::StringLiteral(literal) => Some(literal.value.to_string()),
        _ => None,
    }
}

/// The bindings the file makes at its top level, keyed by the symbol they declare.
fn top_level_bindings(program: &Program<'_>) -> HashMap<SymbolId, Binding> {
    let mut requires = RequireBindings(HashMap::new());
    requires.visit_program(program);
    let mut bindings = requires.0;
    for statement in &program.body {
        match statement {
            Statement::ImportDeclaration(declaration) => {
                let module = declaration.source.value.to_string();
                for specifier in declaration.specifiers.iter().flatten() {
                    match specifier {
                        ImportDeclarationSpecifier::ImportDefaultSpecifier(s) => {
                            if let Some(symbol) = s.local.symbol_id.get() {
                                bindings.insert(symbol, Binding::Module(module.clone()));
                            }
                        }
                        ImportDeclarationSpecifier::ImportNamespaceSpecifier(s) => {
                            if let Some(symbol) = s.local.symbol_id.get() {
                                bindings.insert(symbol, Binding::Module(module.clone()));
                            }
                        }
                        ImportDeclarationSpecifier::ImportSpecifier(s) => {
                            if let Some(symbol) = s.local.symbol_id.get() {
                                bindings.insert(
                                    symbol,
                                    Binding::Named {
                                        module: module.clone(),
                                        export: export_name(&s.imported),
                                    },
                                );
                            }
                        }
                    }
                }
            }
            _ => {}
        }
    }
    bindings
}

/// Standard built-ins that touch nothing outside the program. A call to one of these is classified
/// as having no external effect. That is a claim about the built-in, not about its arguments.
const PURE_BUILTINS: &[&str] = &[
    "Array.isArray",
    "Array.from",
    "Number.isInteger",
    "Number.isFinite",
    "Number.isNaN",
    "Object.hasOwn",
    "Object.keys",
    "Object.entries",
    "Object.values",
    "Symbol.for",
    "Math.floor",
    "Math.ceil",
    "Math.min",
    "Math.max",
    "Math.abs",
    "Math.round",
    "Math.trunc",
];

/// The console methods that write output.
const CONSOLE_OUTPUT: &[&str] = &[
    "log", "info", "warn", "error", "debug", "trace", "table", "dir", "dirxml", "group", "groupEnd",
];

/// The `Promise` statics that run promises concurrently or wait on several at once.
const CONCURRENT: &[&str] = &["all", "allSettled", "race", "any"];

/// Names Node provides at module scope in every CommonJS file. They are not undeclared globals, so
/// assigning to their properties (`module.exports = ...`) is not a global mutation.
const NODE_MODULE_SCOPE: &[&str] = &["module", "exports", "require", "__dirname", "__filename"];

/// Binds the names a `require("module")` call assigns, in any scope: `const fs = require("fs")`
/// (a module binding) and `const { readFile } = require("fs")` (named bindings). Bindings are
/// keyed by symbol, so a binding made in one function does not reach another.
struct RequireBindings(HashMap<SymbolId, Binding>);

impl<'a> Visit<'a> for RequireBindings {
    fn visit_variable_declarator(&mut self, declarator: &oxc_ast::ast::VariableDeclarator<'a>) {
        if let Some(init) = &declarator.init {
            if let Some(module) = required_module(init) {
                match &declarator.id {
                    BindingPattern::BindingIdentifier(id) => {
                        if let Some(symbol) = id.symbol_id.get() {
                            self.0.insert(symbol, Binding::Module(module));
                        }
                    }
                    BindingPattern::ObjectPattern(pattern) => {
                        for property in &pattern.properties {
                            let (Some(key), BindingPattern::BindingIdentifier(value)) =
                                (property.key.static_name(), &property.value)
                            else {
                                continue;
                            };
                            if let Some(symbol) = value.symbol_id.get() {
                                self.0.insert(
                                    symbol,
                                    Binding::Named {
                                        module: module.clone(),
                                        export: key.to_string(),
                                    },
                                );
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
        walk::walk_variable_declarator(self, declarator);
    }
}

/// Every parameter of every function in the program, by symbol.
fn parameter_symbols(program: &Program<'_>) -> HashMap<SymbolId, usize> {
    struct Params(HashMap<SymbolId, usize>);
    impl<'a> Visit<'a> for Params {
        fn visit_formal_parameters(&mut self, parameters: &oxc_ast::ast::FormalParameters<'a>) {
            for (position, parameter) in parameters.items.iter().enumerate() {
                if let BindingPattern::BindingIdentifier(id) = &parameter.pattern {
                    if let Some(symbol) = id.symbol_id.get() {
                        self.0.insert(symbol, position);
                    }
                }
            }
            walk::walk_formal_parameters(self, parameters);
        }
    }
    let mut params = Params(HashMap::new());
    params.visit_program(program);
    params.0
}

/// The contracts the declarations in `program` state, by the symbol they are declared under.
fn contracts_of(source: &str, program: &Program<'_>) -> HashMap<SymbolId, ContractEffect> {
    let facts = super::facts(source, program, HashSet::new());
    let mut contracts = HashMap::new();
    for symbol in &facts.never {
        contracts.insert(*symbol, ContractEffect::NeverReturns);
    }
    for (symbol, declared) in &facts.declared {
        if contracts.contains_key(symbol) {
            continue;
        }
        let contract = match &declared.predicate {
            Some(predicate) if predicate.asserts => Some(ContractEffect::AssertsArgument),
            Some(_) => Some(ContractEffect::ReturnsTypePredicate),
            None if declared.is_async => Some(ContractEffect::AsyncExecution),
            None => None,
        };
        if let Some(contract) = contract {
            contracts.insert(*symbol, contract);
        }
    }
    contracts
}

/// The shared code for an effect, when the effect is part of the shared record.
pub fn effect_code(effect: Effect) -> Option<EffectCode> {
    match effect {
        Effect::Call(CallEffect::FileRead) => Some(EffectCode::FileRead),
        Effect::Call(CallEffect::FileWrite) => Some(EffectCode::FileWrite),
        Effect::Call(CallEffect::ConsoleOutput) => Some(EffectCode::ConsoleOutput),
        Effect::Call(CallEffect::Network) => Some(EffectCode::Network),
        Effect::Control(ControlEffect::MayThrow) => Some(EffectCode::MayThrow),
        Effect::Control(ControlEffect::AlwaysThrows) => Some(EffectCode::AlwaysThrows),
        Effect::Contract(ContractEffect::NeverReturns) => Some(EffectCode::NeverReturns),
        Effect::Contract(ContractEffect::AsyncExecution) => Some(EffectCode::AsyncExecution),
        _ => None,
    }
}

/// The checker's effect for a shared code.
pub fn effect_from_code(code: EffectCode) -> Effect {
    match code {
        EffectCode::FileRead => Effect::Call(CallEffect::FileRead),
        EffectCode::FileWrite => Effect::Call(CallEffect::FileWrite),
        EffectCode::ConsoleOutput => Effect::Call(CallEffect::ConsoleOutput),
        EffectCode::Network => Effect::Call(CallEffect::Network),
        EffectCode::MayThrow => Effect::Control(ControlEffect::MayThrow),
        EffectCode::AlwaysThrows => Effect::Control(ControlEffect::AlwaysThrows),
        EffectCode::NeverReturns => Effect::Contract(ContractEffect::NeverReturns),
        EffectCode::AsyncExecution => Effect::Contract(ContractEffect::AsyncExecution),
    }
}

fn collect<'s>(
    source: &'s str,
    program: &Program<'_>,
    scoping: &'s Scoping,
    callback_calls: HashSet<u32>,
    import_records: HashMap<u32, ExportEffects>,
) -> Collector<'s> {
    let mut collector = Collector {
        source,
        scoping,
        bindings: top_level_bindings(program),
        params: parameter_symbols(program),
        facts: Vec::new(),
        functions: Vec::new(),
        function_symbols: Vec::new(),
        calls: Vec::new(),
        top_throws: HashSet::new(),
        no_effect_calls: HashSet::new(),
        returning: HashSet::new(),
        top_throw_facts: Vec::new(),
        function_stack: Vec::new(),
        contracts: contracts_of(source, program),
        depth: 0,
        conditional_calls: HashSet::new(),
        callback_calls,
        import_records,
        partial_imports: HashSet::new(),
        callbacks: Vec::new(),
    };
    collector.visit_program(program);
    collector
}

/// Every effect fact in `program`, in source order.
pub fn effect_facts(source: &str, program: &Program<'_>, scoping: &Scoping) -> Vec<EffectFact> {
    collect(source, program, scoping, HashSet::new(), HashMap::new()).facts
}

/// Whether a function's own calls and effects are all known. `NoKnownEffects` is not a purity
/// claim: it only means nothing known happens and every call in the body was classified.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    NoKnownEffects,
    Effectful,
    /// At least one call in the body is not classified, so its effects are unknown.
    Unknown,
}

/// What one function does on its own: its effects, and how many of its calls are unclassified.
/// A nested function's effects belong to the nested function, not to the one around it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FunctionSummary {
    pub name: String,
    pub start: u32,
    pub end: u32,
    pub effects: Vec<Effect>,
    pub unknown_calls: usize,
    pub verdict: Verdict,
}

/// The innermost function whose span contains `position`.
fn owner(functions: &[(u32, u32, String)], position: u32) -> Option<usize> {
    functions
        .iter()
        .enumerate()
        .filter(|(_, (start, end, _))| *start <= position && position < *end)
        .min_by_key(|(_, (start, end, _))| end - start)
        .map(|(index, _)| index)
}

/// One summary per function in `program`, in source order of the functions. A call to a function
/// declared in the same file inherits that function's effects, and makes the caller unknown when
/// the callee is. The propagation runs until nothing changes, so recursion settles.
pub fn function_summaries(
    source: &str,
    program: &Program<'_>,
    scoping: &Scoping,
) -> Vec<FunctionSummary> {
    function_summaries_with_promises(
        source,
        program,
        scoping,
        &HashSet::new(),
        &HashSet::new(),
        &HashMap::new(),
    )
}

/// The same summaries, with `discarded_promises` (the call starts the checker types as a discarded
/// `Promise`) counted as `DiscardedPromise` effects of their enclosing function.
pub fn function_summaries_with_promises(
    source: &str,
    program: &Program<'_>,
    scoping: &Scoping,
    discarded_promises: &HashSet<u32>,
    callback_calls: &HashSet<u32>,
    import_records: &HashMap<u32, ExportEffects>,
) -> Vec<FunctionSummary> {
    let collector = collect(
        source,
        program,
        scoping,
        callback_calls.clone(),
        import_records.clone(),
    );
    let index_of: HashMap<SymbolId, usize> = collector
        .function_symbols
        .iter()
        .enumerate()
        .filter_map(|(index, symbol)| symbol.map(|symbol| (symbol, index)))
        .collect();
    let mut summaries: Vec<FunctionSummary> = collector
        .functions
        .iter()
        .map(|(start, end, name)| FunctionSummary {
            name: name.clone(),
            start: *start,
            end: *end,
            effects: Vec::new(),
            unknown_calls: 0,
            verdict: Verdict::NoKnownEffects,
        })
        .collect();
    for fact in &collector.facts {
        if let Some(index) = owner(&collector.functions, fact.start) {
            if !summaries[index].effects.contains(&fact.effect) {
                summaries[index].effects.push(fact.effect);
            }
        }
    }
    // A call whose imported record reports unknown calls is not classified by its own effects.
    let mut classified: HashSet<u32> = collector
        .facts
        .iter()
        .filter(|fact| !matches!(fact.effect, Effect::Contract(_)))
        .filter(|fact| !collector.partial_imports.contains(&fact.start))
        .map(|fact| fact.start)
        .collect();
    classified.extend(collector.no_effect_calls.iter().copied());
    classified.extend(discarded_promises.iter().copied());
    for start in discarded_promises {
        if let Some(index) = owner(&collector.functions, *start) {
            if !summaries[index].effects.contains(&Effect::DiscardedPromise) {
                summaries[index].effects.push(Effect::DiscardedPromise);
            }
        }
    }
    let mut edges: Vec<(usize, usize, bool)> = Vec::new();
    // A callback may run zero or more times, so an always-throw from it is only a may-throw here.
    for &(call_start, callback_start) in &collector.callbacks {
        if let (Some(caller), Some(callee)) = (
            owner(&collector.functions, call_start),
            owner(&collector.functions, callback_start),
        ) {
            edges.push((caller, callee, true));
        }
    }
    for (start, _, symbol) in &collector.calls {
        if classified.contains(start) {
            continue;
        }
        let Some(caller) = owner(&collector.functions, *start) else {
            continue;
        };
        match symbol.and_then(|symbol| index_of.get(&symbol)) {
            Some(&callee) => {
                edges.push((caller, callee, collector.conditional_calls.contains(start)))
            }
            None => summaries[caller].unknown_calls += 1,
        }
    }
    let mut unknown: Vec<bool> = summaries.iter().map(|s| s.unknown_calls > 0).collect();
    loop {
        let mut changed = false;
        for &(caller, callee, conditional) in &edges {
            let inherited = summaries[callee].effects.clone();
            for effect in inherited {
                // A contract describes the callee's own declaration; it does not pass to callers.
                if matches!(effect, Effect::Contract(_)) {
                    continue;
                }
                // A call that may not run cannot make the caller always throw.
                let effect =
                    if conditional && effect == Effect::Control(ControlEffect::AlwaysThrows) {
                        Effect::Control(ControlEffect::MayThrow)
                    } else {
                        effect
                    };
                if !summaries[caller].effects.contains(&effect) {
                    summaries[caller].effects.push(effect);
                    changed = true;
                }
            }
            if unknown[callee] && !unknown[caller] {
                unknown[caller] = true;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    for (summary, unknown) in summaries.iter_mut().zip(unknown) {
        summary.verdict = if unknown {
            Verdict::Unknown
        } else if !summary.effects.is_empty() {
            Verdict::Effectful
        } else {
            Verdict::NoKnownEffects
        };
    }
    summaries
}

/// Diagnostic: the text and shape of every call that is neither classified nor a local function.
pub fn collect_for_gap(
    source: &str,
    program: &Program<'_>,
    scoping: &Scoping,
) -> Vec<(String, &'static str)> {
    let collector = collect(source, program, scoping, HashSet::new(), HashMap::new());
    let classified: HashSet<u32> = collector
        .facts
        .iter()
        .map(|fact| fact.start)
        .filter(|start| !collector.partial_imports.contains(start))
        .collect();
    let local: HashSet<SymbolId> = collector
        .function_symbols
        .iter()
        .flatten()
        .copied()
        .collect();
    let mut out = Vec::new();
    for (start, end, symbol) in &collector.calls {
        if classified.contains(start) || symbol.is_some_and(|symbol| local.contains(&symbol)) {
            continue;
        }
        let text = source
            .get(*start as usize..*end as usize)
            .unwrap_or("")
            .to_string();
        let shape = if text.starts_with("this.") {
            "this_member"
        } else if text.contains('.') {
            "member"
        } else {
            "identifier"
        };
        out.push((text, shape));
    }
    out
}

/// The v1 finding set (see `v1-lock.md`). Every other effect is still computed and kept in the
/// summaries, because propagation needs it, but it is not reported as a v1 finding.
pub fn is_v1_finding(effect: Effect) -> bool {
    matches!(
        effect,
        Effect::Control(_)
            | Effect::Contract(ContractEffect::NeverReturns | ContractEffect::AsyncExecution)
            | Effect::Call(
                CallEffect::ConsoleOutput
                    | CallEffect::Network
                    | CallEffect::FileRead
                    | CallEffect::FileWrite
            )
    )
}

/// Renders the summaries one per line, in the `file(line,column)` form of the other reports. Only
/// v1 findings are listed; the verdict still reflects every effect and every unclassified call.
pub fn render_summaries(file: &str, source: &str, summaries: &[FunctionSummary]) -> String {
    summaries
        .iter()
        .map(|summary| {
            let before = &source[..summary.start as usize];
            let line = before.matches('\n').count() + 1;
            let column = before.len() - before.rfind('\n').map_or(0, |index| index + 1) + 1;
            let findings: Vec<Effect> = summary
                .effects
                .iter()
                .copied()
                .filter(|effect| is_v1_finding(*effect))
                .collect();
            format!(
                "{file}({line},{column}): info {:?} {} unknown_calls={} v1_findings={:?}\n",
                summary.verdict, summary.name, summary.unknown_calls, findings
            )
        })
        .collect()
}

/// Renders the facts one per line, in the same `file(line,column)` form as the other reports.
pub fn render(file: &str, source: &str, facts: &[EffectFact]) -> String {
    facts
        .iter()
        .map(|fact| {
            let before = &source[..fact.start as usize];
            let line = before.matches('\n').count() + 1;
            let column = before.len() - before.rfind('\n').map_or(0, |index| index + 1) + 1;
            format!(
                "{file}({line},{column}): info {:?} [{:?}, {:?}] {}\n",
                fact.effect, fact.source, fact.confidence, fact.text
            )
        })
        .collect()
}

struct Collector<'s> {
    source: &'s str,
    scoping: &'s Scoping,
    bindings: HashMap<SymbolId, Binding>,
    params: HashMap<SymbolId, usize>,
    facts: Vec<EffectFact>,
    /// Every function: its span, its name, and the span of its body.
    functions: Vec<(u32, u32, String)>,
    /// The symbol a function is declared under, parallel to `functions`, if it has a name.
    function_symbols: Vec<Option<SymbolId>>,
    /// The callee span of every call expression, and the symbol of a plain-name callee.
    calls: Vec<(u32, u32, Option<SymbolId>)>,
    /// Starts of `throw` statements that sit directly in a function body.
    top_throws: HashSet<u32>,
    /// Starts of calls classified as having no external effect (`PURE_BUILTINS`).
    no_effect_calls: HashSet<u32>,
    /// Functions (by start) that contain a return statement in their own body.
    returning: HashSet<u32>,
    /// Top-level throws of a body, as (function start, index into `facts`), until settled.
    top_throw_facts: Vec<(u32, usize)>,
    /// The spans of the functions being visited, innermost last.
    function_stack: Vec<(u32, u32)>,
    /// Contracts a declaration states, by the symbol it is declared under.
    contracts: HashMap<SymbolId, ContractEffect>,
    /// How many conditional constructs (if, loops, switch, try, ?:, && ||) enclose the walk now.
    depth: usize,
    /// Calls that sit inside a conditional construct of their own function.
    conditional_calls: HashSet<u32>,
    /// The records of the imported declarations, keyed by the import's local position.
    import_records: HashMap<u32, ExportEffects>,
    /// Calls whose imported record reports unknown calls: their effects are known, the call is not.
    partial_imports: HashSet<u32>,
    /// Callback arguments of array methods that call them: (call start, callback start).
    callbacks: Vec<(u32, u32)>,
    /// Calls whose checked signature takes a function, as reported by the checker.
    callback_calls: HashSet<u32>,
}

impl Collector<'_> {
    /// Whether `symbol` is declared outside the function currently being visited.
    fn declared_outside_innermost(&self, symbol: SymbolId) -> bool {
        let Some(&(start, end)) = self.function_stack.last() else {
            return false;
        };
        let declared = self.scoping.symbol_span(symbol).start;
        declared < start || declared >= end
    }

    fn push_contract(&mut self, span: (u32, u32), contract: ContractEffect) {
        self.facts.push(EffectFact {
            effect: Effect::Contract(contract),
            text: self.text(span.0, span.1),
            start: span.0,
            end: span.1,
            source: EffectSource::SyntacticShape,
            confidence: EffectConfidence::Known,
        });
    }

    /// Records the `throw` statements that run whenever the body does.
    /// Settles the top-level throws of the function that starts at `function_start`: they are
    /// AlwaysThrows only when the body has no return statement, since a return can skip them.
    fn settle(&mut self, function_start: u32) {
        let returning = self.returning.contains(&function_start);
        let mut remaining = Vec::new();
        for (start, index) in std::mem::take(&mut self.top_throw_facts) {
            if start != function_start {
                remaining.push((start, index));
            } else if !returning {
                self.facts[index].effect = Effect::Control(ControlEffect::AlwaysThrows);
            }
        }
        self.top_throw_facts = remaining;
    }

    /// The effects of an imported callee, as its record says them. A contract does not pass to
    /// callers, and a conditional call cannot make its caller always throw.
    fn apply_imported_record(&mut self, start: u32, end: u32, record: &ExportEffects) {
        for code in &record.effects {
            let effect = effect_from_code(*code);
            if matches!(effect, Effect::Contract(_)) {
                continue;
            }
            let effect = if self.depth > 0 && effect == Effect::Control(ControlEffect::AlwaysThrows)
            {
                Effect::Control(ControlEffect::MayThrow)
            } else {
                effect
            };
            self.facts.push(EffectFact {
                effect,
                text: self.text(start, end),
                start,
                end,
                source: EffectSource::SyntacticShape,
                confidence: EffectConfidence::Known,
            });
        }
        if record.unknown_calls == 0 && record.verdict != EffectVerdict::Unknown {
            self.no_effect_calls.insert(start);
        } else {
            self.partial_imports.insert(start);
        }
    }

    fn enter_body(&mut self, statements: &[Statement<'_>]) {
        for statement in statements {
            if let Statement::ThrowStatement(throw) = statement {
                self.top_throws.insert(throw.span.start);
            }
        }
    }

    fn symbol_of(&self, identifier: &IdentifierReference<'_>) -> Option<SymbolId> {
        identifier
            .reference_id
            .get()
            .and_then(|reference| self.scoping.get_reference(reference).symbol_id())
    }

    fn text(&self, start: u32, end: u32) -> String {
        self.source
            .get(start as usize..end as usize)
            .unwrap_or("")
            .to_string()
    }

    fn push_call(
        &mut self,
        call_span: (u32, u32),
        effect: CallEffect,
        source: EffectSource,
        confidence: EffectConfidence,
    ) {
        self.facts.push(EffectFact {
            effect: Effect::Call(effect),
            text: self.text(call_span.0, call_span.1),
            start: call_span.0,
            end: call_span.1,
            source,
            confidence,
        });
    }

    /// The root of `a.b.c` (through static and computed member accesses), if it is an identifier
    /// or `this`.
    fn member_root<'e, 'a>(
        &self,
        mut expression: &'e Expression<'a>,
    ) -> Option<&'e Expression<'a>> {
        loop {
            match expression {
                Expression::StaticMemberExpression(member) => expression = &member.object,
                Expression::ComputedMemberExpression(member) => expression = &member.object,
                Expression::ParenthesizedExpression(inner) => expression = &inner.expression,
                Expression::Identifier(_) | Expression::ThisExpression(_) => {
                    return Some(expression);
                }
                _ => return None,
            }
        }
    }

    /// Whether `name` is a global the file does not declare, so the built-in meaning applies.
    fn is_undeclared_global(&self, expression: &Expression<'_>, name: &str) -> bool {
        match expression {
            Expression::Identifier(identifier) => {
                identifier.name == name && self.symbol_of(identifier).is_none()
            }
            _ => false,
        }
    }
}

impl<'a> Visit<'a> for Collector<'_> {
    fn visit_function(
        &mut self,
        function: &oxc_ast::ast::Function<'a>,
        flags: oxc_semantic::ScopeFlags,
    ) {
        let name = function.id.as_ref().map_or_else(
            || "(anonymous function)".to_string(),
            |id| id.name.to_string(),
        );
        self.functions
            .push((function.span.start, function.span.end, name));
        // A declaration without a body is external code. Its effects are unknown, unless the
        // checker gives it a contract (an assertion, a predicate or a never type), which then
        // classifies the calls to it.
        let symbol = function.id.as_ref().and_then(|id| id.symbol_id.get());
        let resolvable = function.body.is_some()
            || symbol.is_some_and(|symbol| self.contracts.contains_key(&symbol));
        self.function_symbols
            .push(if resolvable { symbol } else { None });
        if let Some(id) = function.id.as_ref() {
            if let Some(symbol) = id.symbol_id.get() {
                if self.contracts.get(&symbol) == Some(&ContractEffect::NeverReturns) {
                    self.push_contract((id.span.start, id.span.end), ContractEffect::NeverReturns);
                }
            }
        }
        if let Some(body) = &function.body {
            self.enter_body(&body.statements);
        }
        self.function_stack
            .push((function.span.start, function.span.end));
        let outer_depth = std::mem::replace(&mut self.depth, 0);
        walk::walk_function(self, function, flags);
        self.depth = outer_depth;
        self.function_stack.pop();
        self.settle(function.span.start);
    }

    fn visit_arrow_function_expression(
        &mut self,
        arrow: &oxc_ast::ast::ArrowFunctionExpression<'a>,
    ) {
        self.functions.push((
            arrow.span.start,
            arrow.span.end,
            "(arrow function)".to_string(),
        ));
        self.function_symbols.push(None);
        if let oxc_ast::ast::ArrowFunctionBody::FunctionBody(body) = &arrow.body {
            self.enter_body(&body.statements);
        }
        self.function_stack.push((arrow.span.start, arrow.span.end));
        let outer_depth = std::mem::replace(&mut self.depth, 0);
        walk::walk_arrow_function_expression(self, arrow);
        self.depth = outer_depth;
        self.function_stack.pop();
        self.settle(arrow.span.start);
    }

    fn visit_if_statement(&mut self, it: &oxc_ast::ast::IfStatement<'a>) {
        self.depth += 1;
        walk::walk_if_statement(self, it);
        self.depth -= 1;
    }

    fn visit_conditional_expression(&mut self, it: &oxc_ast::ast::ConditionalExpression<'a>) {
        self.depth += 1;
        walk::walk_conditional_expression(self, it);
        self.depth -= 1;
    }

    fn visit_logical_expression(&mut self, it: &oxc_ast::ast::LogicalExpression<'a>) {
        self.depth += 1;
        walk::walk_logical_expression(self, it);
        self.depth -= 1;
    }

    fn visit_for_statement(&mut self, it: &oxc_ast::ast::ForStatement<'a>) {
        self.depth += 1;
        walk::walk_for_statement(self, it);
        self.depth -= 1;
    }

    fn visit_for_in_statement(&mut self, it: &oxc_ast::ast::ForInStatement<'a>) {
        self.depth += 1;
        walk::walk_for_in_statement(self, it);
        self.depth -= 1;
    }

    fn visit_for_of_statement(&mut self, it: &oxc_ast::ast::ForOfStatement<'a>) {
        self.depth += 1;
        walk::walk_for_of_statement(self, it);
        self.depth -= 1;
    }

    fn visit_while_statement(&mut self, it: &oxc_ast::ast::WhileStatement<'a>) {
        self.depth += 1;
        walk::walk_while_statement(self, it);
        self.depth -= 1;
    }

    fn visit_do_while_statement(&mut self, it: &oxc_ast::ast::DoWhileStatement<'a>) {
        self.depth += 1;
        walk::walk_do_while_statement(self, it);
        self.depth -= 1;
    }

    fn visit_switch_statement(&mut self, it: &oxc_ast::ast::SwitchStatement<'a>) {
        self.depth += 1;
        walk::walk_switch_statement(self, it);
        self.depth -= 1;
    }

    fn visit_try_statement(&mut self, it: &oxc_ast::ast::TryStatement<'a>) {
        self.depth += 1;
        walk::walk_try_statement(self, it);
        self.depth -= 1;
    }

    fn visit_throw_statement(&mut self, throw: &oxc_ast::ast::ThrowStatement<'a>) {
        // Every throw starts as MayThrow. A throw directly in a body becomes AlwaysThrows only once
        // the whole body is seen, and only if the body has no return statement (see `settle`).
        self.facts.push(EffectFact {
            effect: Effect::Control(ControlEffect::MayThrow),
            text: "throw".to_string(),
            start: throw.span.start,
            end: throw.span.end,
            source: EffectSource::SyntacticShape,
            confidence: EffectConfidence::Known,
        });
        if self.top_throws.contains(&throw.span.start) {
            if let Some(&(function_start, _)) = self.function_stack.last() {
                self.top_throw_facts
                    .push((function_start, self.facts.len() - 1));
            }
        }
        walk::walk_throw_statement(self, throw);
    }

    fn visit_return_statement(&mut self, statement: &oxc_ast::ast::ReturnStatement<'a>) {
        if let Some(&(function_start, _)) = self.function_stack.last() {
            self.returning.insert(function_start);
        }
        walk::walk_return_statement(self, statement);
    }

    fn visit_call_expression(&mut self, call: &CallExpression<'a>) {
        let span = (call.callee.span().start, call.callee.span().end);
        let mut callee = &call.callee;
        while let Expression::ParenthesizedExpression(inner) = callee {
            callee = &inner.expression;
        }
        let plain_symbol = match callee {
            Expression::Identifier(identifier) => self.symbol_of(identifier),
            _ => None,
        };
        // A call to an imported function takes the record of the declaration it resolves to.
        if let Expression::Identifier(ident) = callee {
            if let Some(symbol) = self.symbol_of(ident) {
                let declared_at = self.scoping.symbol_span(symbol).start;
                if let Some(record) = self.import_records.get(&declared_at).cloned() {
                    self.apply_imported_record(span.0, span.1, &record);
                }
            }
        }
        self.calls.push((span.0, span.1, plain_symbol));
        if self.depth > 0 {
            self.conditional_calls.insert(span.0);
        }
        if self.callback_calls.contains(&span.0) {
            // The callee takes a function: each function argument is a callback, and its effects
            // pass to the function that makes the call. The call itself is not classified here.
            for argument in &call.arguments {
                let callback = match argument {
                    Argument::ArrowFunctionExpression(arrow) => Some(arrow.span.start),
                    Argument::FunctionExpression(function) => Some(function.span.start),
                    _ => None,
                };
                if let Some(start) = callback {
                    self.callbacks.push((span.0, start));
                }
            }
        }
        match callee {
            Expression::Identifier(identifier) => {
                let symbol = self.symbol_of(identifier);
                if let Some(contract) = symbol
                    .and_then(|symbol| self.contracts.get(&symbol))
                    .copied()
                {
                    // An unconditional call to a never function means the caller never returns. A
                    // conditional call says nothing about the caller, which may still return.
                    if contract != ContractEffect::NeverReturns || self.depth == 0 {
                        self.push_contract(span, contract);
                    }
                }
                match symbol
                    .and_then(|symbol| self.bindings.get(&symbol))
                    .cloned()
                {
                    Some(Binding::Named { module, export }) => {
                        if let Some(effect) = known_api(&module, &export) {
                            self.push_call(
                                span,
                                effect,
                                EffectSource::BuiltinKnowledge,
                                EffectConfidence::Known,
                            );
                        }
                    }
                    Some(Binding::Module(module)) => {
                        if is_assert_module(&module) {
                            self.push_call(
                                span,
                                CallEffect::Assertion,
                                EffectSource::BuiltinKnowledge,
                                EffectConfidence::Known,
                            );
                        }
                    }
                    None => {
                        if identifier.name == "require" && symbol.is_none() {
                            self.push_call(
                                span,
                                CallEffect::ModuleLoad,
                                EffectSource::BuiltinKnowledge,
                                EffectConfidence::Known,
                            );
                        } else if symbol.is_none()
                            && matches!(
                                identifier.name.as_str(),
                                "Symbol" | "String" | "Number" | "Boolean"
                            )
                        {
                            self.no_effect_calls.insert(span.0);
                        }
                        if let Some(symbol) = symbol {
                            if self.params.contains_key(&symbol) {
                                self.push_call(
                                    span,
                                    CallEffect::InvokesCallbackParam,
                                    EffectSource::SyntacticShape,
                                    EffectConfidence::Possible,
                                );
                            }
                        } else if identifier.name == "eval" {
                            self.push_call(
                                span,
                                CallEffect::DynamicCode,
                                EffectSource::BuiltinKnowledge,
                                EffectConfidence::Known,
                            );
                        } else if identifier.name == "Function" {
                            self.push_call(
                                span,
                                CallEffect::DynamicCode,
                                EffectSource::BuiltinKnowledge,
                                EffectConfidence::Known,
                            );
                        } else if identifier.name == "fetch" {
                            self.push_call(
                                span,
                                CallEffect::Network,
                                EffectSource::BuiltinKnowledge,
                                EffectConfidence::Possible,
                            );
                        }
                    }
                }
            }
            Expression::StaticMemberExpression(member) => {
                let method = member.property.name.as_str();
                if let Some(root) = self.member_root(&member.object) {
                    if let Expression::Identifier(identifier) = root {
                        let symbol = self.symbol_of(identifier);
                        if let Some(Binding::Module(module)) = symbol
                            .and_then(|symbol| self.bindings.get(&symbol))
                            .cloned()
                        {
                            if is_assert_module(&module) {
                                self.push_call(
                                    span,
                                    CallEffect::Assertion,
                                    EffectSource::BuiltinKnowledge,
                                    EffectConfidence::Known,
                                );
                            }
                            if let Some(effect) = known_api(&module, method) {
                                self.push_call(
                                    span,
                                    effect,
                                    EffectSource::BuiltinKnowledge,
                                    EffectConfidence::Known,
                                );
                            }
                        }
                    }
                    if let Expression::Identifier(_) = &member.object {
                        if self.is_undeclared_global(root, "console")
                            && CONSOLE_OUTPUT.contains(&method)
                        {
                            self.push_call(
                                span,
                                CallEffect::ConsoleOutput,
                                EffectSource::BuiltinKnowledge,
                                EffectConfidence::Known,
                            );
                        } else if self.is_undeclared_global(root, "Promise")
                            && CONCURRENT.contains(&method)
                        {
                            self.push_call(
                                span,
                                CallEffect::ConcurrentExecution,
                                EffectSource::BuiltinKnowledge,
                                EffectConfidence::Known,
                            );
                        } else if self.is_undeclared_global(root, "process") && method != "nextTick"
                        {
                            self.push_call(
                                span,
                                CallEffect::ProcessInteraction,
                                EffectSource::BuiltinKnowledge,
                                EffectConfidence::Known,
                            );
                        }
                    }
                    let callee_text = self.text(span.0, span.1);
                    if PURE_BUILTINS.contains(&callee_text.as_str())
                        && self
                            .is_undeclared_global(root, callee_text.split('.').next().unwrap_or(""))
                    {
                        self.no_effect_calls.insert(span.0);
                    }
                    if self.is_undeclared_global(root, "Math") && method == "random" {
                        self.push_call(
                            span,
                            CallEffect::Randomness,
                            EffectSource::BuiltinKnowledge,
                            EffectConfidence::Known,
                        );
                    } else if (self.is_undeclared_global(root, "Date")
                        || self.is_undeclared_global(root, "performance"))
                        && method == "now"
                    {
                        self.push_call(
                            span,
                            CallEffect::Clock,
                            EffectSource::BuiltinKnowledge,
                            EffectConfidence::Known,
                        );
                    }
                }
            }
            _ => {}
        }
        walk::walk_call_expression(self, call);
    }

    fn visit_static_member_expression(
        &mut self,
        member: &oxc_ast::ast::StaticMemberExpression<'a>,
    ) {
        if member.property.name == "env" {
            if let Expression::Identifier(identifier) = &member.object {
                if self.is_undeclared_global(&member.object, "process") {
                    let span = member.span();
                    self.facts.push(EffectFact {
                        effect: Effect::ProcessEnvironment,
                        text: self.text(span.start, span.end),
                        start: span.start,
                        end: span.end,
                        source: EffectSource::BuiltinKnowledge,
                        confidence: EffectConfidence::Known,
                    });
                }
                let _ = identifier;
            }
        }
        walk::walk_static_member_expression(self, member);
    }

    fn visit_new_expression(&mut self, expression: &NewExpression<'a>) {
        if let Expression::Identifier(identifier) = &expression.callee {
            if identifier.name == "Function" && self.symbol_of(identifier).is_none() {
                let span = (expression.span.start, expression.span.end);
                self.push_call(
                    span,
                    CallEffect::DynamicCode,
                    EffectSource::BuiltinKnowledge,
                    EffectConfidence::Known,
                );
            }
        }
        walk::walk_new_expression(self, expression);
    }

    fn visit_assignment_expression(&mut self, assignment: &AssignmentExpression<'a>) {
        // A plain name on the left: a closure mutation when it is declared outside the function,
        // and a global mutation when nothing declares it.
        if let AssignmentTarget::AssignmentTargetIdentifier(identifier) = &assignment.left {
            let kind = match self.symbol_of(identifier) {
                None => Some(MutationKind::Global),
                Some(symbol) => self
                    .declared_outside_innermost(symbol)
                    .then_some(MutationKind::Closure),
            };
            if let Some(kind) = kind {
                let confidence = match kind {
                    MutationKind::Global => EffectConfidence::Possible,
                    _ => EffectConfidence::Known,
                };
                self.facts.push(EffectFact {
                    effect: Effect::Mutation(kind),
                    text: identifier.name.to_string(),
                    start: identifier.span.start,
                    end: identifier.span.end,
                    source: EffectSource::SyntacticShape,
                    confidence,
                });
            }
        }
        let target_expression = match &assignment.left {
            AssignmentTarget::StaticMemberExpression(member) => Some(&member.object),
            AssignmentTarget::ComputedMemberExpression(member) => Some(&member.object),
            _ => None,
        };
        if let Some(object) = target_expression {
            let target_span = assignment.left.span();
            let text = self.text(target_span.start, target_span.end);
            let kind = match self.member_root(object) {
                Some(Expression::ThisExpression(_)) => Some(MutationKind::Receiver),
                Some(Expression::Identifier(root)) => match self.symbol_of(root) {
                    Some(symbol) if self.params.contains_key(&symbol) => {
                        Some(MutationKind::Argument(self.params[&symbol]))
                    }
                    None if NODE_MODULE_SCOPE.contains(&root.name.as_str()) => None,
                    None => Some(MutationKind::Global),
                    Some(symbol) => self
                        .declared_outside_innermost(symbol)
                        .then_some(MutationKind::Closure),
                },
                _ => Some(MutationKind::Unknown),
            };
            if let Some(kind) = kind {
                let confidence = match kind {
                    MutationKind::Global | MutationKind::Unknown => EffectConfidence::Possible,
                    _ => EffectConfidence::Known,
                };
                self.facts.push(EffectFact {
                    effect: Effect::Mutation(kind),
                    text,
                    start: target_span.start,
                    end: target_span.end,
                    source: EffectSource::SyntacticShape,
                    confidence,
                });
            }
        }
        walk::walk_assignment_expression(self, assignment);
    }
}

/// One named function's verdict, as an editor shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FunctionVerdict {
    pub name: String,
    /// Where the function's declaration starts in the source.
    pub start: u32,
    pub verdict: Verdict,
}

/// The verdict of every named function in one file, read from that file alone. A call into
/// another file is not followed here, so such a function is unknown unless it has a finding of
/// its own.
pub fn function_verdicts(source: &str, file_name: &str) -> Vec<FunctionVerdict> {
    let allocator = oxc_allocator::Allocator::default();
    let source_type =
        oxc_span::SourceType::from_path(file_name).unwrap_or_else(|_| oxc_span::SourceType::ts());
    let parsed = oxc_parser::Parser::new(&allocator, source, source_type).parse();
    let semantic = oxc_semantic::SemanticBuilder::new()
        .build(&parsed.program)
        .semantic;
    function_summaries(source, &parsed.program, semantic.scoping())
        .into_iter()
        .filter(|summary| !summary.name.starts_with('('))
        .map(|summary| FunctionVerdict {
            name: summary.name,
            start: summary.start,
            verdict: summary.verdict,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use oxc_allocator::Allocator;
    use oxc_parser::Parser;
    use oxc_semantic::SemanticBuilder;
    use oxc_span::SourceType;

    fn facts_of_all(source: &str) -> Vec<(String, Effect, EffectConfidence)> {
        let allocator = Allocator::default();
        let parsed = Parser::new(&allocator, source, SourceType::ts()).parse();
        let semantic = SemanticBuilder::new().build(&parsed.program).semantic;
        effect_facts(source, &parsed.program, semantic.scoping())
            .into_iter()
            .map(|fact| (fact.text, fact.effect, fact.confidence))
            .collect()
    }

    fn facts_of(source: &str) -> Vec<(String, Effect, EffectConfidence)> {
        let allocator = Allocator::default();
        let parsed = Parser::new(&allocator, source, SourceType::ts()).parse();
        let semantic = SemanticBuilder::new().build(&parsed.program).semantic;
        effect_facts(source, &parsed.program, semantic.scoping())
            .into_iter()
            .filter(|fact| fact.effect != Effect::Call(CallEffect::ModuleLoad))
            .map(|fact| (fact.text, fact.effect, fact.confidence))
            .collect()
    }

    fn call(effect: CallEffect) -> Effect {
        Effect::Call(effect)
    }

    fn mutation(kind: MutationKind) -> Effect {
        Effect::Mutation(kind)
    }

    #[test]
    fn an_imported_module_method_is_a_known_file_read() {
        assert_eq!(
            facts_of("import fs from \"fs\";\nfs.readFile(\"a\", () => {});\n"),
            vec![(
                "fs.readFile".to_string(),
                call(CallEffect::FileRead),
                EffectConfidence::Known
            )]
        );
    }

    #[test]
    fn a_required_module_method_is_a_known_command_execution() {
        assert_eq!(
            facts_of("const cp = require(\"child_process\");\ncp.exec(\"ls\");\n"),
            vec![(
                "cp.exec".to_string(),
                call(CallEffect::CommandExecution),
                EffectConfidence::Known
            )]
        );
    }

    #[test]
    fn a_named_import_from_the_promises_module_is_a_known_file_write() {
        assert_eq!(
            facts_of("import { writeFile } from \"node:fs/promises\";\nwriteFile(\"a\", \"b\");\n"),
            vec![(
                "writeFile".to_string(),
                call(CallEffect::FileWrite),
                EffectConfidence::Known
            )]
        );
    }

    #[test]
    fn a_local_function_with_the_same_name_is_not_reported() {
        assert_eq!(facts_of("function readFile() {}\nreadFile();\n"), vec![]);
    }

    #[test]
    fn a_parameter_that_shadows_the_module_is_not_reported() {
        assert_eq!(
            facts_of("import fs from \"fs\";\nfunction f(fs: any) { fs.readFile(\"x\"); }\n"),
            vec![]
        );
    }

    #[test]
    fn a_global_fetch_is_possible_network_access() {
        assert_eq!(
            facts_of("fetch(\"https://example.com\");\n"),
            vec![(
                "fetch".to_string(),
                call(CallEffect::Network),
                EffectConfidence::Possible
            )]
        );
    }

    #[test]
    fn math_random_and_date_now_are_known_reads() {
        assert_eq!(
            facts_of("Math.random();\nDate.now();\n"),
            vec![
                (
                    "Math.random".to_string(),
                    call(CallEffect::Randomness),
                    EffectConfidence::Known
                ),
                (
                    "Date.now".to_string(),
                    call(CallEffect::Clock),
                    EffectConfidence::Known
                ),
            ]
        );
    }

    #[test]
    fn crypto_through_a_require_is_randomness() {
        assert_eq!(
            facts_of("const c = require(\"crypto\");\nc.randomUUID();\n"),
            vec![(
                "c.randomUUID".to_string(),
                call(CallEffect::Randomness),
                EffectConfidence::Known
            )]
        );
    }

    #[test]
    fn eval_and_function_construction_are_dynamic_code() {
        let facts = facts_of("eval(\"1\");\nnew Function(\"return 1\");\n");
        let effects: Vec<Effect> = facts.iter().map(|f| f.1).collect();
        assert_eq!(
            effects,
            vec![call(CallEffect::DynamicCode), call(CallEffect::DynamicCode)]
        );
    }

    #[test]
    fn calling_a_callback_parameter_is_a_possible_callback_invocation() {
        assert_eq!(
            facts_of("function run(cb: () => void) { cb(); }\n"),
            vec![(
                "cb".to_string(),
                call(CallEffect::InvokesCallbackParam),
                EffectConfidence::Possible
            )]
        );
    }

    #[test]
    fn assigning_a_property_of_a_parameter_is_argument_mutation() {
        assert_eq!(
            facts_of("function update(user: any) { user.name = \"a\"; }\n"),
            vec![(
                "user.name".to_string(),
                mutation(MutationKind::Argument(0)),
                EffectConfidence::Known
            )]
        );
    }

    #[test]
    fn assigning_a_property_of_this_is_receiver_mutation() {
        assert_eq!(
            facts_of("class C { m() { this.x = 1; } }\n"),
            vec![(
                "this.x".to_string(),
                mutation(MutationKind::Receiver),
                EffectConfidence::Known
            )]
        );
    }

    #[test]
    fn assigning_a_property_of_an_undeclared_name_is_global_mutation() {
        assert_eq!(
            facts_of("counter.total = 1;\n"),
            vec![(
                "counter.total".to_string(),
                mutation(MutationKind::Global),
                EffectConfidence::Possible
            )]
        );
    }

    #[test]
    fn commonjs_module_scope_names_are_not_global_mutation() {
        assert_eq!(facts_of("module.exports = {};\nexports.x = 1;\n"), vec![]);
    }

    #[test]
    fn a_destructured_require_gives_named_bindings() {
        assert_eq!(
            facts_of("const { readFile } = require(\"fs\");\nreadFile(\"a\");\n"),
            vec![(
                "readFile".to_string(),
                call(CallEffect::FileRead),
                EffectConfidence::Known
            )]
        );
    }

    #[test]
    fn a_require_inside_a_function_binds_only_in_that_function() {
        assert_eq!(
            facts_of(
                "function a() { const fs = require(\"fs\"); fs.readFile(\"x\"); }\n\
                 function b() { fs.readFile(\"y\"); }\n"
            ),
            vec![(
                "fs.readFile".to_string(),
                call(CallEffect::FileRead),
                EffectConfidence::Known
            )]
        );
    }

    #[test]
    fn console_output_is_known_when_console_is_the_global() {
        assert_eq!(
            facts_of("console.log(\"x\");\n"),
            vec![(
                "console.log".to_string(),
                call(CallEffect::ConsoleOutput),
                EffectConfidence::Known
            )]
        );
    }

    #[test]
    fn a_local_console_is_not_reported() {
        assert_eq!(
            facts_of("const console = { log(x: unknown) {} };\nconsole.log(1);\n"),
            vec![]
        );
    }

    #[test]
    fn promise_statics_that_run_concurrently_are_known() {
        assert_eq!(
            facts_of("Promise.all([]);\n"),
            vec![(
                "Promise.all".to_string(),
                call(CallEffect::ConcurrentExecution),
                EffectConfidence::Known
            )]
        );
    }

    #[test]
    fn a_process_method_call_is_process_interaction() {
        assert_eq!(
            facts_of("process.cwd();\n"),
            vec![(
                "process.cwd".to_string(),
                call(CallEffect::ProcessInteraction),
                EffectConfidence::Known
            )]
        );
    }

    #[test]
    fn process_next_tick_is_scheduling_not_process_interaction() {
        assert_eq!(facts_of("process.nextTick(() => {});\n"), vec![]);
    }

    #[test]
    fn reading_process_env_is_a_process_environment_effect() {
        assert_eq!(
            facts_of("const home = process.env.HOME;\n"),
            vec![(
                "process.env".to_string(),
                Effect::ProcessEnvironment,
                EffectConfidence::Known
            )]
        );
    }

    #[test]
    fn a_parameter_named_process_is_not_reported() {
        assert_eq!(
            facts_of("function f(process: any) { return process.env.X; }\n"),
            vec![]
        );
    }

    fn summaries_of(source: &str) -> Vec<(String, Verdict, usize, Vec<Effect>)> {
        let allocator = Allocator::default();
        let parsed = Parser::new(&allocator, source, SourceType::ts()).parse();
        let semantic = SemanticBuilder::new().build(&parsed.program).semantic;
        function_summaries(source, &parsed.program, semantic.scoping())
            .into_iter()
            .map(|s| (s.name, s.verdict, s.unknown_calls, s.effects))
            .collect()
    }

    #[test]
    fn a_function_with_a_known_file_read_is_effectful() {
        assert_eq!(
            summaries_of(
                "import fs from \"fs\";\nfunction read(p: string) { return fs.readFileSync(p); }\n"
            ),
            vec![(
                "read".to_string(),
                Verdict::Effectful,
                0,
                vec![Effect::Call(CallEffect::FileRead)]
            )]
        );
    }

    #[test]
    fn a_discarded_promise_is_an_effect_of_its_function() {
        let source = "const o = { async m() {} };\nfunction f() { o.m(); }\n";
        let allocator = Allocator::default();
        let parsed = Parser::new(&allocator, source, SourceType::ts()).parse();
        let semantic = SemanticBuilder::new().build(&parsed.program).semantic;
        let start = source.find("o.m()").unwrap() as u32;
        let promises: HashSet<u32> = [start].into_iter().collect();
        let summaries: Vec<(String, Verdict, usize, Vec<Effect>)> =
            function_summaries_with_promises(
                source,
                &parsed.program,
                semantic.scoping(),
                &promises,
                &HashSet::new(),
                &HashMap::new(),
            )
            .into_iter()
            .map(|s| (s.name, s.verdict, s.unknown_calls, s.effects))
            .collect();
        assert_eq!(
            summaries,
            vec![
                (
                    "(anonymous function)".to_string(),
                    Verdict::NoKnownEffects,
                    0,
                    vec![]
                ),
                (
                    "f".to_string(),
                    Verdict::Effectful,
                    0,
                    vec![Effect::DiscardedPromise]
                ),
            ]
        );
    }

    #[test]
    fn a_call_to_a_never_returning_function_carries_a_never_contract() {
        let summaries = summaries_of(
            "function fail(): never { throw new Error(); }\nfunction f() { fail(); }\n",
        );
        assert_eq!(
            summaries[1],
            (
                "f".to_string(),
                Verdict::Effectful,
                0,
                vec![
                    Effect::Contract(ContractEffect::NeverReturns),
                    Effect::Control(ControlEffect::AlwaysThrows),
                ]
            )
        );
    }

    #[test]
    fn a_call_to_an_async_function_carries_an_async_contract() {
        assert_eq!(
            summaries_of("async function s() {}\nfunction h() { s(); }\n")[1],
            (
                "h".to_string(),
                Verdict::Effectful,
                0,
                vec![Effect::Contract(ContractEffect::AsyncExecution)]
            )
        );
    }

    #[test]
    fn a_call_to_an_asserting_function_carries_an_assertion_contract() {
        assert_eq!(
            summaries_of(
                "declare function a(x: unknown): asserts x is string;\nfunction g(v: unknown) { a(v); }\n"
            )[1],
            (
                "g".to_string(),
                Verdict::Effectful,
                0,
                vec![Effect::Contract(ContractEffect::AssertsArgument)]
            )
        );
    }

    #[test]
    fn a_call_to_a_predicate_function_carries_a_predicate_contract() {
        assert_eq!(
            summaries_of(
                "declare function p(x: unknown): x is string;\nfunction k(v: unknown) { p(v); }\n"
            )[1],
            (
                "k".to_string(),
                Verdict::Effectful,
                0,
                vec![Effect::Contract(ContractEffect::ReturnsTypePredicate)]
            )
        );
    }

    #[test]
    fn a_call_to_a_local_function_inherits_its_effects() {
        assert_eq!(
            summaries_of(
                "import fs from \"fs\";\nfunction helper() { fs.readFileSync(\"a\"); }\nfunction caller() { helper(); }\n"
            ),
            vec![
                (
                    "helper".to_string(),
                    Verdict::Effectful,
                    0,
                    vec![Effect::Call(CallEffect::FileRead)]
                ),
                (
                    "caller".to_string(),
                    Verdict::Effectful,
                    0,
                    vec![Effect::Call(CallEffect::FileRead)]
                ),
            ]
        );
    }

    #[test]
    fn an_unknown_call_reached_through_a_local_function_makes_the_caller_unknown() {
        assert_eq!(
            summaries_of(
                "function helper() { unknownThing(); }\nfunction caller() { helper(); }\n"
            ),
            vec![
                ("helper".to_string(), Verdict::Unknown, 1, vec![]),
                ("caller".to_string(), Verdict::Unknown, 0, vec![]),
            ]
        );
    }

    #[test]
    fn mutually_recursive_local_functions_settle() {
        assert_eq!(
            summaries_of("function a() { b(); }\nfunction b() { a(); }\n"),
            vec![
                ("a".to_string(), Verdict::NoKnownEffects, 0, vec![]),
                ("b".to_string(), Verdict::NoKnownEffects, 0, vec![]),
            ]
        );
    }

    #[test]
    fn requiring_an_undeclared_module_is_a_module_load() {
        assert_eq!(
            facts_of_all("const x = require(\"y\");\n"),
            vec![(
                "require".to_string(),
                call(CallEffect::ModuleLoad),
                EffectConfidence::Known
            )]
        );
    }

    #[test]
    fn the_node_prefixed_assert_module_is_recognized() {
        assert_eq!(
            facts_of("const assert = require(\"node:assert\");\nassert(true);\n"),
            vec![(
                "assert".to_string(),
                call(CallEffect::Assertion),
                EffectConfidence::Known
            )]
        );
    }

    #[test]
    fn calling_assert_from_the_assert_module_may_throw() {
        assert_eq!(
            facts_of("const assert = require(\"assert\");\nassert(1 === 1);\nassert.ok(true);\n"),
            vec![
                (
                    "assert".to_string(),
                    call(CallEffect::Assertion),
                    EffectConfidence::Known
                ),
                (
                    "assert.ok".to_string(),
                    call(CallEffect::Assertion),
                    EffectConfidence::Known
                ),
            ]
        );
    }

    #[test]
    fn a_standard_builtin_with_no_external_effect_is_classified() {
        assert_eq!(
            summaries_of("function f(x: unknown) { return Array.isArray(x); }\n"),
            vec![("f".to_string(), Verdict::NoKnownEffects, 0, vec![])]
        );
    }

    #[test]
    fn a_local_array_is_not_the_standard_builtin() {
        assert_eq!(
            summaries_of(
                "const Array = { isArray(x: unknown) { return x; } };\nfunction f(x: unknown) { return Array.isArray(x); }\n"
            ),
            vec![
                (
                    "(anonymous function)".to_string(),
                    Verdict::NoKnownEffects,
                    0,
                    vec![]
                ),
                ("f".to_string(), Verdict::Unknown, 1, vec![]),
            ]
        );
    }

    #[test]
    fn tls_connect_is_network() {
        assert_eq!(
            facts_of("import { connect } from \"tls\";\nconnect(443);\n"),
            vec![(
                "connect".to_string(),
                call(CallEffect::Network),
                EffectConfidence::Known
            )]
        );
    }

    #[test]
    fn a_throw_after_an_early_return_is_not_always_throws() {
        assert_eq!(
            summaries_of("function b(x: number) { if (x) { return 1; } throw new Error(); }\n"),
            vec![(
                "b".to_string(),
                Verdict::Effectful,
                0,
                vec![Effect::Control(ControlEffect::MayThrow)]
            )]
        );
    }

    #[test]
    fn a_throw_that_always_runs_is_always_throws() {
        assert_eq!(
            summaries_of("function boom() { throw new Error(\"x\"); }\n"),
            vec![(
                "boom".to_string(),
                Verdict::Effectful,
                0,
                vec![Effect::Control(ControlEffect::AlwaysThrows)]
            )]
        );
    }

    #[test]
    fn a_throw_under_a_condition_may_throw() {
        assert_eq!(
            summaries_of("function g(x: number) { if (x) { throw new Error(); } }\n"),
            vec![(
                "g".to_string(),
                Verdict::Effectful,
                0,
                vec![Effect::Control(ControlEffect::MayThrow)]
            )]
        );
    }

    #[test]
    fn an_empty_function_has_no_known_effects_and_no_unknown_calls() {
        assert_eq!(
            summaries_of("function e() {}\n"),
            vec![("e".to_string(), Verdict::NoKnownEffects, 0, vec![])]
        );
    }

    #[test]
    fn a_nested_function_owns_its_own_effects() {
        assert_eq!(
            summaries_of(
                "import fs from \"fs\";\nfunction outer() { function inner() { fs.readFileSync(\"a\"); } }\n"
            ),
            vec![
                ("outer".to_string(), Verdict::NoKnownEffects, 0, vec![]),
                (
                    "inner".to_string(),
                    Verdict::Effectful,
                    0,
                    vec![Effect::Call(CallEffect::FileRead)]
                ),
            ]
        );
    }

    #[test]
    fn assigning_a_property_of_the_second_parameter_records_its_position() {
        assert_eq!(
            facts_of("function f(a: any, b: any) { b.x = 1; }\n"),
            vec![(
                "b.x".to_string(),
                Effect::Mutation(MutationKind::Argument(1)),
                EffectConfidence::Known
            )]
        );
    }

    #[test]
    fn only_the_locked_v1_findings_are_reported() {
        assert!(is_v1_finding(Effect::Control(ControlEffect::MayThrow)));
        assert!(is_v1_finding(Effect::Contract(
            ContractEffect::NeverReturns
        )));
        assert!(is_v1_finding(Effect::Call(CallEffect::FileWrite)));
        assert!(!is_v1_finding(Effect::Call(
            CallEffect::InvokesCallbackParam
        )));
        assert!(!is_v1_finding(Effect::Mutation(MutationKind::Receiver)));
        assert!(!is_v1_finding(Effect::Call(CallEffect::ProcessInteraction)));
    }

    #[test]
    fn assigning_a_captured_variable_is_closure_mutation() {
        assert_eq!(
            summaries_of("let count = 0;\nfunction bump() { count = count + 1; }\n")[0],
            (
                "bump".to_string(),
                Verdict::Effectful,
                0,
                vec![Effect::Mutation(MutationKind::Closure)]
            )
        );
    }

    #[test]
    fn assigning_a_local_variable_is_not_closure_mutation() {
        assert_eq!(
            summaries_of("function f() { let x = 0; x = 1; }\n"),
            vec![("f".to_string(), Verdict::NoKnownEffects, 0, vec![])]
        );
    }

    #[test]
    fn assigning_a_property_of_a_call_result_is_unknown_mutation() {
        assert_eq!(
            facts_of("getObj().x = 1;\n"),
            vec![(
                "getObj().x".to_string(),
                Effect::Mutation(MutationKind::Unknown),
                EffectConfidence::Possible
            )]
        );
    }

    #[test]
    fn assigning_a_property_of_a_local_object_is_not_reported() {
        assert_eq!(facts_of("const o = { a: 1 };\no.a = 2;\n"), vec![]);
    }

    // Unit tests for behaviour the layer must have. Written before the fix: they describe the
    // expected result, and the ones that fail show the current defect.

    #[test]
    fn a_call_under_a_condition_does_not_make_the_caller_always_throw() {
        // `fail` always throws, but `f` calls it only when `x > 0`, so `f` may return normally.
        let summaries = summaries_of(
            "function fail(): never { throw new Error(); }\nfunction f(x: number) {\n  if (x > 0) {\n    fail();\n  }\n}\n",
        );
        let f = summaries
            .iter()
            .find(|s| s.0 == "f")
            .expect("f is summarised");
        assert!(
            !f.3.contains(&Effect::Control(ControlEffect::AlwaysThrows)),
            "f must not be reported as always throwing: {:?}",
            f.3
        );
    }

    #[test]
    fn a_function_declared_never_records_never_returns_on_its_declaration() {
        // The declared type says the function never returns; that fact belongs on the declaration.
        let summaries = summaries_of("function fail(): never { throw new Error(); }\n");
        let fail = summaries
            .iter()
            .find(|s| s.0 == "fail")
            .expect("fail is summarised");
        assert!(
            fail.3
                .contains(&Effect::Contract(ContractEffect::NeverReturns)),
            "fail must carry NeverReturns: {:?}",
            fail.3
        );
    }

    #[test]
    fn a_call_to_a_never_function_does_not_make_the_caller_never_return() {
        // `fail` never returns, but `f` calls it only when `x > 0`: `f` itself can return.
        let summaries = summaries_of(
            "function fail(): never { throw new Error(); }\nfunction f(x: number) {\n  if (x > 0) {\n    fail();\n  }\n}\n",
        );
        let f = summaries
            .iter()
            .find(|s| s.0 == "f")
            .expect("f is summarised");
        assert!(
            !f.3.contains(&Effect::Contract(ContractEffect::NeverReturns)),
            "f must not carry NeverReturns: {:?}",
            f.3
        );
        assert_eq!(
            f.2, 0,
            "the call to fail is classified, so nothing is unknown"
        );
    }

    #[test]
    fn effect_codes_round_trip_for_the_shared_record() {
        let effects = [
            Effect::Call(CallEffect::FileRead),
            Effect::Call(CallEffect::FileWrite),
            Effect::Call(CallEffect::ConsoleOutput),
            Effect::Call(CallEffect::Network),
            Effect::Control(ControlEffect::MayThrow),
            Effect::Control(ControlEffect::AlwaysThrows),
            Effect::Contract(ContractEffect::NeverReturns),
            Effect::Contract(ContractEffect::AsyncExecution),
        ];
        for effect in effects {
            let code = effect_code(effect).expect("a shared effect has a code");
            assert_eq!(effect_from_code(code), effect, "{code:?}");
        }
        assert_eq!(effect_code(Effect::Call(CallEffect::Clock)), None);
    }

    #[test]
    fn function_verdicts_name_each_function_with_its_verdict() {
        let verdicts = function_verdicts(
            "function a() {\n  console.log(1);\n}\nfunction b() {\n  return 1;\n}\n",
            "x.ts",
        );
        let verdict_of = |name: &str| verdicts.iter().find(|v| v.name == name).unwrap().verdict;
        assert_eq!(verdict_of("a"), Verdict::Effectful);
        assert_eq!(verdict_of("b"), Verdict::NoKnownEffects);
    }
}

/// The record another file sees for a checked function.
pub fn export_record(summary: &FunctionSummary) -> crate::portable::ExportEffects {
    let verdict = match summary.verdict {
        Verdict::Effectful => EffectVerdict::Effectful,
        Verdict::Unknown => EffectVerdict::Unknown,
        Verdict::NoKnownEffects => EffectVerdict::NoKnownEffects,
    };
    let mut effects: Vec<EffectCode> = Vec::new();
    for effect in &summary.effects {
        if let Some(code) = effect_code(*effect) {
            if !effects.contains(&code) {
                effects.push(code);
            }
        }
    }
    crate::portable::ExportEffects {
        verdict,
        effects,
        unknown_calls: summary.unknown_calls,
    }
}
