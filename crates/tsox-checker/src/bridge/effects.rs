// Problem: a person reading a function wants to know what calling it does beyond returning a value:
// does it write a file, reach the network, print, throw, never return, start async work.
// Picked: read the syntax of each function the item tree names, with the import bindings of the
// file, and attach facts to the item. Nothing here reads checker state or reports a diagnostic, so
// what the checker says is the same with or without it. A fact has a confidence: `Known` for a
// bound import or a global that the file does not redeclare, `Possible` for what a call to
// another function of the file passes on. A function with no fact is not "pure": it is
// `NoKnownEffects` only when every call in it is to something known, and `Unknown` otherwise.
// Cost: syntactic. No types, so a method call on a value (`client.get()`) is unresolved and makes
// its function `Unknown`; effects of other files are not followed.
// Not covered yet: mutation of arguments, `this` or globals, discarded promises, clocks,
// randomness, process and environment, dynamic code.

use std::collections::{HashMap, HashSet};

use oxc_ast::ast::{
    BindingPattern, CallExpression, Class, ClassElement, Declaration, Expression,
    ImportDeclarationSpecifier, NewExpression, Program, Statement, TSType,
};
use oxc_ast_visit::{Visit, walk};
use oxc_span::GetSpan;

use super::item_tree::{self, ItemKind};

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Effect {
    /// The declared return type is `never`.
    NeverReturns,
    /// A `throw` that does not always run, or a call to a function that may throw.
    MayThrow,
    /// A `throw` that runs whenever the body does, with no `return` before it.
    AlwaysThrows,
    /// A call to a function of this file that is declared `async`.
    AsyncExecution,
    ConsoleOutput,
    Network,
    FileRead,
    FileWrite,
    /// A call of a parameter. Plumbing: what the callback does is the caller's business, so this
    /// makes a verdict `Unknown` and is never a finding on its own.
    InvokesCallbackParam,
}

impl Effect {
    pub fn name(self) -> &'static str {
        match self {
            Effect::NeverReturns => "never-returns",
            Effect::MayThrow => "may-throw",
            Effect::AlwaysThrows => "always-throws",
            Effect::AsyncExecution => "async",
            Effect::ConsoleOutput => "console",
            Effect::Network => "network",
            Effect::FileRead => "file-read",
            Effect::FileWrite => "file-write",
            Effect::InvokesCallbackParam => "invokes-callback",
        }
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Confidence {
    Known,
    Possible,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EffectFact {
    pub effect: Effect,
    pub confidence: Confidence,
    /// The call or statement the fact is about, as byte offsets of the source.
    pub span: (u32, u32),
    /// The function of this file the fact came through, when it did not happen in the body.
    pub via: Option<Box<str>>,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Verdict {
    Unknown,
    Effectful,
    NoKnownEffects,
}

impl Verdict {
    pub fn name(self) -> &'static str {
        match self {
            Verdict::Unknown => "unknown",
            Verdict::Effectful => "effectful",
            Verdict::NoKnownEffects => "no-known-effects",
        }
    }
}

#[derive(Clone, Debug)]
pub struct FunctionEffects {
    /// The item's label (`f`, `C.m`, `f#1`).
    pub label: String,
    pub kind: ItemKind,
    pub span: (u32, u32),
    pub is_async: bool,
    pub verdict: Verdict,
    pub facts: Vec<EffectFact>,
    /// Why a verdict is `Unknown`: the calls whose effects are not known, with the function of
    /// this file they came through when the call is to one that is itself unknown.
    pub unknown_because: Vec<UnknownCall>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UnknownCall {
    pub span: (u32, u32),
    pub via: Option<Box<str>>,
}

/// Parses `source` and lists the effects of each of its functions, methods and function-valued
/// constants, in source order.
pub fn effects_of_source(
    source: &str,
    file_name: &str,
) -> Result<Vec<FunctionEffects>, crate::error::CheckerError> {
    let allocator = oxc_allocator::Allocator::default();
    let parsed = super::parse::parse_with_syntax_errors(&allocator, source, file_name)?;
    let mut out = effects(&parsed.program);
    if let Some(map) = &parsed.offsets {
        for entry in &mut out {
            entry.span = (
                map.to_original(entry.span.0, false),
                map.to_original(entry.span.1, true),
            );
            for call in &mut entry.unknown_because {
                call.span = (
                    map.to_original(call.span.0, false),
                    map.to_original(call.span.1, true),
                );
            }
            for fact in &mut entry.facts {
                fact.span = (
                    map.to_original(fact.span.0, false),
                    map.to_original(fact.span.1, true),
                );
            }
        }
    }
    Ok(out)
}

/// What a name bound at the top of the file refers to.
#[derive(Clone, Debug)]
enum Binding {
    /// The module object: `fs.readFile(...)`.
    Module(String),
    /// One export: `readFile(...)`.
    Named { module: String, export: String },
}

// A function-like node, reduced to what the walk needs.
struct Unit<'p, 'a> {
    span: (u32, u32),
    /// The name a call in this file can use, for a top-level function or function-valued constant.
    callable: Option<String>,
    is_async: bool,
    returns_never: bool,
    params: HashSet<String>,
    body: Option<Body<'p, 'a>>,
}

enum Body<'p, 'a> {
    Function(&'p oxc_ast::ast::FunctionBody<'a>),
    Arrow(&'p oxc_ast::ast::ArrowFunctionBody<'a>),
}

fn effects(program: &Program<'_>) -> Vec<FunctionEffects> {
    let items = item_tree::build(program);
    let bindings = bindings_of(program);
    let mut declared = Declared::default();
    declared.visit_program(program);
    let mut units: Vec<Unit<'_, '_>> = Vec::new();
    for statement in &program.body {
        collect(statement, &mut units);
    }
    let by_span: HashMap<(u32, u32), usize> = units
        .iter()
        .enumerate()
        .map(|(i, unit)| (unit.span, i))
        .collect();
    let top_callables: HashMap<String, usize> = units
        .iter()
        .enumerate()
        .filter_map(|(i, unit)| unit.callable.clone().map(|name| (name, i)))
        .collect();

    // Own facts and calls of every unit.
    let mut own: Vec<Walk> = units
        .iter()
        .map(|unit| {
            let mut walk = Walk::new(&bindings, &declared, &top_callables, &unit.params);
            match unit.body {
                Some(Body::Function(body)) => walk.visit_function_body(body),
                Some(Body::Arrow(body)) => walk.visit_arrow_function_body(body),
                None => {}
            }
            walk
        })
        .collect();
    for (unit, walk) in units.iter().zip(own.iter_mut()) {
        if unit.returns_never {
            walk.facts.push(EffectFact {
                effect: Effect::NeverReturns,
                confidence: Confidence::Known,
                span: unit.span,
                via: None,
            });
        }
    }

    // Same-file calls: an async callee is a fact at the call; what a callee does comes along,
    // repeated until nothing new is added.
    let mut facts: Vec<Vec<EffectFact>> = own.iter().map(|w| w.facts.clone()).collect();
    for (i, walk) in own.iter().enumerate() {
        for call in &walk.local_calls {
            if units[call.callee].is_async {
                facts[i].push(EffectFact {
                    effect: Effect::AsyncExecution,
                    confidence: Confidence::Known,
                    span: call.span,
                    via: units[call.callee].callable.clone().map(Into::into),
                });
            }
        }
    }
    let mut unknown: Vec<bool> = own.iter().map(|w| !w.unresolved.is_empty()).collect();
    loop {
        let mut changed = false;
        for (i, walk) in own.iter().enumerate() {
            for call in &walk.local_calls {
                if call.callee == i {
                    continue;
                }
                let name: Box<str> = units[call.callee]
                    .callable
                    .clone()
                    .unwrap_or_default()
                    .into();
                let passed: Vec<EffectFact> = facts[call.callee]
                    .iter()
                    .filter_map(|fact| pass_on(fact, call.caught, &name, call.span))
                    .collect();
                for fact in passed {
                    let seen = facts[i]
                        .iter()
                        .any(|f| f.effect == fact.effect && f.span == fact.span);
                    if !seen {
                        facts[i].push(fact);
                        changed = true;
                    }
                }
                if unknown[call.callee] && !unknown[i] {
                    unknown[i] = true;
                    changed = true;
                }
            }
        }
        if !changed {
            break;
        }
    }

    let reasons: Vec<Vec<UnknownCall>> = own
        .iter()
        .enumerate()
        .map(|(i, walk)| {
            let mut list: Vec<UnknownCall> = walk
                .unresolved
                .iter()
                .map(|&span| UnknownCall { span, via: None })
                .collect();
            for call in &walk.local_calls {
                if call.callee != i && unknown[call.callee] {
                    list.push(UnknownCall {
                        span: call.span,
                        via: units[call.callee].callable.clone().map(Into::into),
                    });
                }
            }
            list.sort_by_key(|c| c.span);
            list
        })
        .collect();
    let mut out = Vec::new();
    for item in &items {
        if !matches!(
            item.kind,
            ItemKind::Function | ItemKind::Method | ItemKind::Variable
        ) {
            continue;
        }
        let Some(&i) = by_span.get(&item.span) else {
            continue;
        };
        let mut fs = std::mem::take(&mut facts[i]);
        fs.sort_by_key(|f| f.span);
        let verdict = if fs.iter().any(|f| f.effect != Effect::InvokesCallbackParam) {
            Verdict::Effectful
        } else if unknown[i] {
            Verdict::Unknown
        } else {
            Verdict::NoKnownEffects
        };
        out.push(FunctionEffects {
            label: item.label(),
            kind: item.kind,
            span: item.span,
            is_async: units[i].is_async,
            verdict,
            facts: fs,
            unknown_because: reasons[i].clone(),
        });
    }
    out
}

// What a callee's fact becomes in a caller that calls it at `span`. Console, network and file
// effects happen in the caller too; a throw may; "never returns", "always throws" and an async
// call are about the callee's own body or call, not the caller's.
fn pass_on(fact: &EffectFact, caught: bool, via: &str, span: (u32, u32)) -> Option<EffectFact> {
    let (effect, confidence) = match fact.effect {
        Effect::ConsoleOutput | Effect::Network | Effect::FileRead | Effect::FileWrite => {
            (fact.effect, fact.confidence)
        }
        Effect::MayThrow | Effect::AlwaysThrows if !caught => {
            (Effect::MayThrow, Confidence::Possible)
        }
        _ => return None,
    };
    Some(EffectFact {
        effect,
        confidence,
        span,
        via: Some(fact.via.clone().unwrap_or_else(|| via.into())),
    })
}

fn bare_name(path: &str) -> &str {
    path.strip_prefix("node:").unwrap_or(path)
}

fn bindings_of(program: &Program<'_>) -> HashMap<String, Binding> {
    let mut out = HashMap::new();
    for statement in &program.body {
        match statement {
            Statement::ImportDeclaration(import) => {
                let module = bare_name(import.source.value.as_str()).to_string();
                let Some(specifiers) = &import.specifiers else {
                    continue;
                };
                for specifier in specifiers {
                    match specifier {
                        ImportDeclarationSpecifier::ImportDefaultSpecifier(it) => {
                            out.insert(it.local.name.to_string(), Binding::Module(module.clone()));
                        }
                        ImportDeclarationSpecifier::ImportNamespaceSpecifier(it) => {
                            out.insert(it.local.name.to_string(), Binding::Module(module.clone()));
                        }
                        ImportDeclarationSpecifier::ImportSpecifier(it) => {
                            let export = it.imported.name().to_string();
                            let local = it.local.name.to_string();
                            if module == "fs" && export == "promises" {
                                out.insert(local, Binding::Module("fs/promises".into()));
                            } else {
                                out.insert(
                                    local,
                                    Binding::Named {
                                        module: module.clone(),
                                        export,
                                    },
                                );
                            }
                        }
                    }
                }
            }
            Statement::VariableDeclaration(declaration) => {
                for declarator in &declaration.declarations {
                    if let (BindingPattern::BindingIdentifier(id), Some(init)) =
                        (&declarator.id, &declarator.init)
                        && let Some(module) = require_of(init)
                    {
                        out.insert(id.name.to_string(), Binding::Module(module));
                    }
                }
            }
            _ => {}
        }
    }
    out
}

// `require("fs")`, as the module name.
fn require_of(expression: &Expression<'_>) -> Option<String> {
    let Expression::CallExpression(call) = expression else {
        return None;
    };
    let Expression::Identifier(callee) = &call.callee else {
        return None;
    };
    if callee.name != "require" || call.arguments.len() != 1 {
        return None;
    }
    match call.arguments[0].as_expression()? {
        Expression::StringLiteral(text) => Some(bare_name(text.value.as_str()).to_string()),
        _ => None,
    }
}

// Every name the file declares other than by an import: a global the file redeclares is its own.
#[derive(Default)]
struct Declared(HashSet<String>);

impl<'a> Visit<'a> for Declared {
    fn visit_binding_identifier(&mut self, it: &oxc_ast::ast::BindingIdentifier<'a>) {
        self.0.insert(it.name.to_string());
    }
}

fn collect<'p, 'a>(statement: &'p Statement<'a>, units: &mut Vec<Unit<'p, 'a>>) {
    match statement {
        Statement::ExportDeclaration(export) => collect_declaration(&export.declaration, units),
        other => {
            if let Some(declaration) = other.as_declaration() {
                collect_declaration(declaration, units);
            }
        }
    }
}

fn collect_declaration<'p, 'a>(declaration: &'p Declaration<'a>, units: &mut Vec<Unit<'p, 'a>>) {
    match declaration {
        Declaration::FunctionDeclaration(function) => {
            if let Some(id) = &function.id {
                units.push(Unit {
                    span: (function.span.start, function.span.end),
                    callable: Some(id.name.to_string()),
                    is_async: function.r#async,
                    returns_never: returns_never(function.return_type.as_deref()),
                    params: param_names(&function.params),
                    body: function.body.as_deref().map(Body::Function),
                });
            }
        }
        Declaration::VariableDeclaration(declaration) => {
            for declarator in &declaration.declarations {
                let BindingPattern::BindingIdentifier(id) = &declarator.id else {
                    continue;
                };
                let Some(init) = &declarator.init else {
                    continue;
                };
                let mut init = init;
                while let Expression::ParenthesizedExpression(inner) = init {
                    init = &inner.expression;
                }
                match init {
                    Expression::ArrowFunctionExpression(arrow) => units.push(Unit {
                        span: (declarator.span.start, declarator.span.end),
                        callable: Some(id.name.to_string()),
                        is_async: arrow.r#async,
                        returns_never: returns_never(arrow.return_type.as_deref()),
                        params: param_names(&arrow.params),
                        body: Some(Body::Arrow(&arrow.body)),
                    }),
                    Expression::FunctionExpression(function) => units.push(Unit {
                        span: (declarator.span.start, declarator.span.end),
                        callable: Some(id.name.to_string()),
                        is_async: function.r#async,
                        returns_never: returns_never(function.return_type.as_deref()),
                        params: param_names(&function.params),
                        body: function.body.as_deref().map(Body::Function),
                    }),
                    _ => {}
                }
            }
        }
        Declaration::ClassDeclaration(class) => collect_class(class, units),
        _ => {}
    }
}

fn collect_class<'p, 'a>(class: &'p Class<'a>, units: &mut Vec<Unit<'p, 'a>>) {
    if class.id.is_none() {
        return;
    }
    for element in &class.body.body {
        if let ClassElement::MethodDefinition(method) = element
            && method.key.static_name().is_some()
        {
            let function = &method.value;
            units.push(Unit {
                span: (method.span.start, method.span.end),
                callable: None,
                is_async: function.r#async,
                returns_never: returns_never(function.return_type.as_deref()),
                params: param_names(&function.params),
                body: function.body.as_deref().map(Body::Function),
            });
        }
    }
}

fn returns_never(annotation: Option<&oxc_ast::ast::TSTypeAnnotation<'_>>) -> bool {
    matches!(
        annotation.map(|it| &it.type_annotation),
        Some(TSType::TSNeverKeyword(_))
    )
}

fn param_names(params: &oxc_ast::ast::FormalParameters<'_>) -> HashSet<String> {
    let mut names = Declared::default();
    names.visit_formal_parameters(params);
    names.0
}

struct LocalCall {
    callee: usize,
    span: (u32, u32),
    /// Inside a `try` that has a `catch`.
    caught: bool,
}

// The body of one function: its own facts, its calls to other functions of the file, and whether
// any call was left unresolved.
struct Walk<'w> {
    bindings: &'w HashMap<String, Binding>,
    declared: &'w Declared,
    top: &'w HashMap<String, usize>,
    params: &'w HashSet<String>,
    facts: Vec<EffectFact>,
    local_calls: Vec<LocalCall>,
    unresolved: Vec<(u32, u32)>,
    /// Depth of if, loop, switch and try around the node being visited.
    conditional: u32,
    caught: u32,
    returned: bool,
}

impl<'w> Walk<'w> {
    fn new(
        bindings: &'w HashMap<String, Binding>,
        declared: &'w Declared,
        top: &'w HashMap<String, usize>,
        params: &'w HashSet<String>,
    ) -> Self {
        Walk {
            bindings,
            declared,
            top,
            params,
            facts: Vec::new(),
            local_calls: Vec::new(),
            unresolved: Vec::new(),
            conditional: 0,
            caught: 0,
            returned: false,
        }
    }

    fn fact(&mut self, effect: Effect, confidence: Confidence, span: oxc_span::Span) {
        self.facts.push(EffectFact {
            effect,
            confidence,
            span: (span.start, span.end),
            via: None,
        });
    }

    // The effect of `root.member...(...)` where `root` is a bound module or an undeclared global.
    fn member_call(&mut self, call: &CallExpression<'_>) -> bool {
        let mut path: Vec<&str> = Vec::new();
        let mut at = &call.callee;
        loop {
            match at {
                Expression::StaticMemberExpression(member) => {
                    path.push(member.property.name.as_str());
                    at = &member.object;
                }
                Expression::Identifier(root) => {
                    path.reverse();
                    return self.classify(root.name.as_str(), &path, call);
                }
                _ => return false,
            }
        }
    }

    fn classify(&mut self, root: &str, path: &[&str], call: &CallExpression<'_>) -> bool {
        let span = call.span;
        let effect = match self.bindings.get(root) {
            Some(Binding::Module(module)) => {
                let (module, path) = match (module.as_str(), path) {
                    ("fs", ["promises", rest @ ..]) => ("fs/promises", rest),
                    (m, p) => (m, p),
                };
                match path {
                    [name] => module_effect(module, name),
                    _ => None,
                }
            }
            // A named import is called by its own name, not through a member.
            Some(Binding::Named { .. }) => None,
            None if !self.declared.0.contains(root) => match (root, path) {
                ("console", [name]) if CONSOLE.contains(name) => Some(Effect::ConsoleOutput),
                ("JSON", ["parse"]) => {
                    self.fact(Effect::MayThrow, Confidence::Known, span);
                    return true;
                }
                ("Math", _) | ("JSON", ["stringify"]) | ("Number", _) | ("Object", _) => {
                    return true;
                }
                ("Array", ["isArray" | "of" | "from"]) => return true,
                _ => None,
            },
            None => None,
        };
        match effect {
            Some(effect) => {
                self.fact(effect, Confidence::Known, span);
                true
            }
            None => false,
        }
    }
}

const CONSOLE: &[&str] = &[
    "log", "info", "warn", "error", "debug", "trace", "table", "dir", "group", "groupEnd", "time",
    "timeEnd",
];

fn module_effect(module: &str, name: &str) -> Option<Effect> {
    let sync = name.strip_suffix("Sync").unwrap_or(name);
    match module {
        "fs" | "fs/promises" => match sync {
            "readFile" | "readdir" | "readlink" | "stat" | "lstat" | "access" | "exists"
            | "createReadStream" | "opendir" | "realpath" => Some(Effect::FileRead),
            "writeFile" | "appendFile" | "mkdir" | "rm" | "rmdir" | "unlink" | "rename"
            | "copyFile" | "createWriteStream" | "truncate" | "chmod" | "mkdtemp" | "symlink" => {
                Some(Effect::FileWrite)
            }
            _ => None,
        },
        "net" | "tls" | "http" | "https" | "http2" | "dgram" => match name {
            "request" | "get" | "connect" | "createConnection" | "createSocket" => {
                Some(Effect::Network)
            }
            _ => None,
        },
        _ => None,
    }
}

impl<'a> Visit<'a> for Walk<'_> {
    // A nested function is another unit's business: its body does not run when this one does.
    fn visit_function(&mut self, _: &oxc_ast::ast::Function<'a>, _: oxc_semantic::ScopeFlags) {}
    fn visit_arrow_function_expression(&mut self, _: &oxc_ast::ast::ArrowFunctionExpression<'a>) {}
    fn visit_class(&mut self, _: &Class<'a>) {}

    fn visit_if_statement(&mut self, it: &oxc_ast::ast::IfStatement<'a>) {
        self.visit_expression(&it.test);
        self.conditional += 1;
        self.visit_statement(&it.consequent);
        if let Some(other) = &it.alternate {
            self.visit_statement(other);
        }
        self.conditional -= 1;
    }
    fn visit_for_statement(&mut self, it: &oxc_ast::ast::ForStatement<'a>) {
        self.conditional += 1;
        walk::walk_for_statement(self, it);
        self.conditional -= 1;
    }
    fn visit_for_in_statement(&mut self, it: &oxc_ast::ast::ForInStatement<'a>) {
        self.conditional += 1;
        walk::walk_for_in_statement(self, it);
        self.conditional -= 1;
    }
    fn visit_for_of_statement(&mut self, it: &oxc_ast::ast::ForOfStatement<'a>) {
        self.conditional += 1;
        walk::walk_for_of_statement(self, it);
        self.conditional -= 1;
    }
    fn visit_while_statement(&mut self, it: &oxc_ast::ast::WhileStatement<'a>) {
        self.conditional += 1;
        walk::walk_while_statement(self, it);
        self.conditional -= 1;
    }
    fn visit_do_while_statement(&mut self, it: &oxc_ast::ast::DoWhileStatement<'a>) {
        self.conditional += 1;
        walk::walk_do_while_statement(self, it);
        self.conditional -= 1;
    }
    fn visit_switch_statement(&mut self, it: &oxc_ast::ast::SwitchStatement<'a>) {
        self.visit_expression(&it.discriminant);
        self.conditional += 1;
        for case in &it.cases {
            self.visit_switch_case(case);
        }
        self.conditional -= 1;
    }
    fn visit_try_statement(&mut self, it: &oxc_ast::ast::TryStatement<'a>) {
        self.conditional += 1;
        if it.handler.is_some() {
            self.caught += 1;
            self.visit_block_statement(&it.block);
            self.caught -= 1;
        } else {
            self.visit_block_statement(&it.block);
        }
        if let Some(handler) = &it.handler {
            self.visit_catch_clause(handler);
        }
        if let Some(finalizer) = &it.finalizer {
            self.visit_block_statement(finalizer);
        }
        self.conditional -= 1;
    }
    fn visit_conditional_expression(&mut self, it: &oxc_ast::ast::ConditionalExpression<'a>) {
        self.visit_expression(&it.test);
        self.conditional += 1;
        self.visit_expression(&it.consequent);
        self.visit_expression(&it.alternate);
        self.conditional -= 1;
    }
    fn visit_logical_expression(&mut self, it: &oxc_ast::ast::LogicalExpression<'a>) {
        self.visit_expression(&it.left);
        self.conditional += 1;
        self.visit_expression(&it.right);
        self.conditional -= 1;
    }

    fn visit_return_statement(&mut self, it: &oxc_ast::ast::ReturnStatement<'a>) {
        walk::walk_return_statement(self, it);
        self.returned = true;
    }

    fn visit_throw_statement(&mut self, it: &oxc_ast::ast::ThrowStatement<'a>) {
        walk::walk_throw_statement(self, it);
        // A throw inside a `try` with a `catch` stays in the function.
        if self.caught > 0 {
            return;
        }
        let effect = if self.conditional == 0 && !self.returned {
            Effect::AlwaysThrows
        } else {
            Effect::MayThrow
        };
        self.fact(effect, Confidence::Known, it.span);
    }

    fn visit_new_expression(&mut self, it: &NewExpression<'a>) {
        walk::walk_new_expression(self, it);
        let pure = matches!(
            &it.callee,
            Expression::Identifier(id)
                if !self.declared.0.contains(id.name.as_str())
                    && matches!(
                        id.name.as_str(),
                        "Error" | "TypeError" | "RangeError" | "SyntaxError" | "Map" | "Set"
                            | "WeakMap" | "WeakSet" | "Array" | "Object"
                    )
        );
        if !pure {
            self.unresolved.push((it.span.start, it.span.end));
        }
    }

    fn visit_call_expression(&mut self, it: &CallExpression<'a>) {
        walk::walk_call_expression(self, it);
        match &it.callee {
            Expression::Identifier(id) => {
                let name = id.name.as_str();
                if self.params.contains(name) {
                    self.fact(Effect::InvokesCallbackParam, Confidence::Known, it.span);
                    self.unresolved.push((it.span.start, it.span.end));
                } else if let Some(Binding::Named { module, export }) = self.bindings.get(name) {
                    match module_effect(module, export).or_else(|| {
                        (module == "fs/promises").then(|| module_effect("fs", export))?
                    }) {
                        Some(effect) => self.fact(effect, Confidence::Known, it.span),
                        None => self.unresolved.push((it.span.start, it.span.end)),
                    }
                } else if let Some(&callee) = self.top.get(name) {
                    self.local_calls.push(LocalCall {
                        callee,
                        span: (it.span.start, it.span.end),
                        caught: self.caught > 0,
                    });
                } else if name == "fetch" && !self.declared.0.contains(name) {
                    self.fact(Effect::Network, Confidence::Known, it.span);
                } else if !(matches!(
                    name,
                    "parseInt" | "parseFloat" | "String" | "Number" | "Boolean" | "isNaN"
                ) && !self.declared.0.contains(name))
                {
                    self.unresolved.push((it.span.start, it.span.end));
                }
            }
            Expression::StaticMemberExpression(_) => {
                if !self.member_call(it) {
                    self.unresolved.push((it.span.start, it.span.end));
                }
            }
            Expression::ParenthesizedExpression(_)
            | Expression::ComputedMemberExpression(_)
            | Expression::PrivateFieldExpression(_) => {
                self.unresolved.push((it.span.start, it.span.end))
            }
            _ => self.unresolved.push((it.span.start, it.span.end)),
        }
        let _ = it.callee.span();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(source: &str) -> Vec<FunctionEffects> {
        effects_of_source(source, "t.ts").unwrap()
    }

    fn of<'a>(all: &'a [FunctionEffects], label: &str) -> &'a FunctionEffects {
        all.iter().find(|f| f.label == label).expect(label)
    }

    fn names(f: &FunctionEffects) -> Vec<&'static str> {
        f.facts.iter().map(|x| x.effect.name()).collect()
    }

    #[test]
    fn io_from_imports_and_globals() {
        let all = run(
            "import fs from 'node:fs';\nimport { request } from 'https';\n\
             export function a(p: string) { return fs.readFileSync(p); }\n\
             export function b(p: string) { fs.writeFileSync(p, ''); }\n\
             export function c() { return request('x'); }\n\
             export async function d() { return fetch('x'); }\n\
             export function e() { console.log(1); }\n",
        );
        assert_eq!(names(of(&all, "a")), ["file-read"]);
        assert_eq!(names(of(&all, "b")), ["file-write"]);
        assert_eq!(names(of(&all, "c")), ["network"]);
        assert_eq!(names(of(&all, "d")), ["network"]);
        assert_eq!(names(of(&all, "e")), ["console"]);
        assert_eq!(of(&all, "e").verdict, Verdict::Effectful);
    }

    #[test]
    fn a_redeclared_global_is_not_the_global() {
        let all = run("function f(console: { log(x: number): void }) { console.log(1); }");
        assert!(of(&all, "f").facts.is_empty());
        assert_eq!(of(&all, "f").verdict, Verdict::Unknown);
    }

    #[test]
    fn throws() {
        let all = run("function a() { throw new Error('x'); }\n\
             function b(x: number) { if (x) throw new Error('x'); return 1; }\n\
             function c(x: number) { if (x) return 1; throw new Error('x'); }\n\
             function d() { try { throw new Error('x'); } catch {} }\n\
             function e(x: number) { for (;;) { throw new Error('x'); } }\n");
        assert_eq!(names(of(&all, "a")), ["always-throws"]);
        assert_eq!(names(of(&all, "b")), ["may-throw"]);
        assert_eq!(names(of(&all, "c")), ["may-throw"]);
        assert!(of(&all, "d").facts.is_empty());
        assert_eq!(names(of(&all, "e")), ["may-throw"]);
    }

    #[test]
    fn declared_never() {
        let all = run("function fail(m: string): never { throw new Error(m); }");
        assert_eq!(names(of(&all, "fail")), ["never-returns", "always-throws"]);
    }

    #[test]
    fn effects_pass_through_same_file_calls() {
        let all = run("import fs from 'fs';\n\
             function inner(p: string) { fs.writeFileSync(p, ''); }\n\
             async function later() { return 1; }\n\
             function outer(p: string) { inner(p); later(); }\n\
             function guarded(p: string) { try { risky(); } catch {} }\n\
             function risky() { throw new Error('x'); }\n");
        let outer = of(&all, "outer");
        assert_eq!(names(outer), ["file-write", "async"]);
        assert_eq!(outer.facts[0].via.as_deref(), Some("inner"));
        assert_eq!(outer.facts[0].confidence, Confidence::Known);
        // Caught, so the throw does not leave `guarded`.
        assert!(of(&all, "guarded").facts.is_empty());
    }

    #[test]
    fn callbacks_and_unresolved_calls_are_unknown_not_pure() {
        let all = run("function a(cb: () => void) { cb(); }\n\
             function b(o: { go(): void }) { o.go(); }\n\
             function c(x: number) { return Math.max(x, 1) + 1; }\n\
             function d(x: number) { return c(x); }\n\
             function e(cb: () => void) { return a(cb); }\n");
        assert_eq!(of(&all, "a").verdict, Verdict::Unknown);
        assert_eq!(of(&all, "b").verdict, Verdict::Unknown);
        assert_eq!(of(&all, "c").verdict, Verdict::NoKnownEffects);
        assert_eq!(of(&all, "d").verdict, Verdict::NoKnownEffects);
        assert_eq!(of(&all, "e").verdict, Verdict::Unknown);
    }

    #[test]
    fn methods_and_arrow_constants() {
        let all = run("import fs from 'fs';\n\
             class C { m() { return fs.readFileSync('x'); } }\n\
             export const f = (p: string) => fs.rmSync(p);\n");
        assert_eq!(names(of(&all, "C.m")), ["file-read"]);
        assert_eq!(names(of(&all, "f")), ["file-write"]);
    }

    #[test]
    fn the_item_tree_is_not_changed_by_it() {
        let source = "function f() { console.log(1); }";
        let a = item_tree::items_of_source(source, "t.ts").unwrap();
        let _ = run(source);
        let b = item_tree::items_of_source(source, "t.ts").unwrap();
        assert_eq!(a, b);
    }
}
