// Problem: Oxc's transformer strips types but leaves `import` and `export` as they are, and
// `tsc` rewrites them when `module` asks for CommonJS, AMD or UMD.
// Picked: rewrite the stripped tree. Exports are getters on `exports`, defined before any
// `require`, so they are live and visible to a module that imports back; an imported name is
// read through its module object at each use. AMD and UMD wrap the CommonJS body.
// Cost: the output does what `tsc`'s does but is not the same text, and an export cannot be
// assigned to from outside.

use std::collections::HashMap;

use oxc_allocator::{Allocator, TakeIn};
use oxc_ast::ast::*;
use oxc_ast_visit::{VisitMut, walk_mut};
use oxc_parser::Parser;
use oxc_semantic::{Scoping, SemanticBuilder, SymbolId};
use oxc_span::{SPAN, SourceType, Span};

const IMPORT_DEFAULT: &str = "var __importDefault = function (mod) { return mod && mod.__esModule ? mod : { default: mod }; };";
const IMPORT_STAR: &str = "var __importStar = function (mod) { if (mod && mod.__esModule) return mod; var result = {}; if (mod != null) Object.getOwnPropertyNames(mod).forEach(function (k) { if (k !== \"default\") Object.defineProperty(result, k, { enumerable: true, get: function () { return mod[k]; } }); }); result.default = mod; return result; };";
const EXPORT_STAR: &str = "var __exportStar = function (mod) { Object.keys(mod).forEach(function (k) { if (k !== \"default\" && !Object.prototype.hasOwnProperty.call(exports, k)) Object.defineProperty(exports, k, { enumerable: true, get: function () { return mod[k]; } }); }); };";

/// What the wrapper of a module format needs to know about the body.
pub(crate) struct Rewritten {
    /// False for a script, which is left as it is.
    pub module: bool,
    pub specifiers: Vec<String>,
}

fn parse_statements<'a>(allocator: &'a Allocator, code: &str) -> Vec<Statement<'a>> {
    let code = allocator.alloc_str(code);
    let parsed = Parser::new(allocator, code, SourceType::cjs()).parse();
    let mut body: Vec<Statement<'a>> = parsed.program.body.into_iter().collect();
    for statement in &mut body {
        NoSpans.visit_statement(statement);
    }
    body
}

fn parse_expression<'a>(allocator: &'a Allocator, code: &str) -> Expression<'a> {
    let mut statements = parse_statements(allocator, &format!("({code});"));
    match statements.pop() {
        Some(Statement::ExpressionStatement(statement)) => {
            let statement = statement.unbox();
            match statement.expression {
                Expression::ParenthesizedExpression(inner) => inner.unbox().expression,
                other => other,
            }
        }
        _ => unreachable!("generated code is one expression: {code}"),
    }
}

// Generated nodes must not claim a place in the source map.
struct NoSpans;

impl VisitMut<'_> for NoSpans {
    fn visit_span(&mut self, span: &mut Span) {
        *span = SPAN;
    }
}

fn quote(text: &str) -> String {
    let mut out = String::from("\"");
    for c in text.chars() {
        match c {
            '"' | '\\' => {
                out.push('\\');
                out.push(c);
            }
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            _ => out.push(c),
        }
    }
    out.push('"');
    out
}

fn member(object: &str, name: &str) -> String {
    let plain = name
        .chars()
        .enumerate()
        .all(|(i, c)| c == '_' || c == '$' || c.is_alphabetic() || (i > 0 && c.is_numeric()));
    if plain && !name.is_empty() {
        format!("{object}.{name}")
    } else {
        format!("{object}[{}]", quote(name))
    }
}

struct Rewrite<'a> {
    allocator: &'a Allocator,
    scoping: Scoping,
    imports: HashMap<SymbolId, String>,
    specifiers: Vec<String>,
    requires: Vec<String>,
    exports: Vec<(String, String)>,
    default_helper: bool,
    star_helper: bool,
    export_star_helper: bool,
    taken: std::collections::HashSet<String>,
    error: Option<String>,
}

impl<'a> Rewrite<'a> {
    // A name the file does not use, made from the specifier.
    fn name_for(&mut self, specifier: &str) -> String {
        let last = specifier.rsplit('/').next().unwrap_or_default();
        let stem: String = last
            .split('.')
            .next()
            .unwrap_or_default()
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
            .collect();
        let stem = if stem.is_empty() || stem.starts_with(|c: char| c.is_ascii_digit()) {
            format!("_{stem}")
        } else {
            stem
        };
        let mut n = 1;
        loop {
            let name = format!("{stem}_{n}");
            if self.taken.insert(name.clone()) {
                return name;
            }
            n += 1;
        }
    }

    fn require(&mut self, specifier: &str) -> String {
        if !self.specifiers.iter().any(|s| s == specifier) {
            self.specifiers.push(specifier.to_owned());
        }
        format!("require({})", quote(specifier))
    }

    fn import(&mut self, import: &ImportDeclaration<'a>) {
        let specifier = import.source.value.to_string();
        let call = self.require(&specifier);
        let Some(specifiers) = import.specifiers.as_ref().filter(|s| !s.is_empty()) else {
            self.requires.push(format!("{call};"));
            return;
        };
        let wants_default = specifiers.iter().any(|s| match s {
            ImportDeclarationSpecifier::ImportDefaultSpecifier(_) => true,
            ImportDeclarationSpecifier::ImportSpecifier(s) => s.imported.name() == "default",
            ImportDeclarationSpecifier::ImportNamespaceSpecifier(_) => false,
        });
        let namespace = specifiers.iter().find_map(|s| match s {
            ImportDeclarationSpecifier::ImportNamespaceSpecifier(s) => Some(&s.local),
            _ => None,
        });
        let object = match namespace {
            Some(local) => local.name.to_string(),
            None => self.name_for(&specifier),
        };
        let wrapped = if namespace.is_some() {
            self.star_helper = true;
            format!("__importStar({call})")
        } else if wants_default {
            self.default_helper = true;
            format!("__importDefault({call})")
        } else {
            call
        };
        self.requires.push(format!("const {object} = {wrapped};"));
        for specifier in specifiers {
            let (local, read) = match specifier {
                ImportDeclarationSpecifier::ImportDefaultSpecifier(s) => {
                    (&s.local, member(&object, "default"))
                }
                ImportDeclarationSpecifier::ImportSpecifier(s) => {
                    (&s.local, member(&object, &s.imported.name()))
                }
                ImportDeclarationSpecifier::ImportNamespaceSpecifier(_) => continue,
            };
            if let Some(symbol) = local.symbol_id.get() {
                self.imports.insert(symbol, read);
            }
        }
    }

    // What an identifier that refers to an import is read as.
    fn read_of(&self, identifier: &IdentifierReference<'a>) -> Option<&str> {
        let reference = identifier.reference_id.get()?;
        let symbol = self.scoping.get_reference(reference).symbol_id()?;
        self.imports.get(&symbol).map(String::as_str)
    }

    fn export_local(&mut self, exported: String, local: &ModuleExportName<'a>) {
        let read = match local {
            ModuleExportName::IdentifierReference(id) => self
                .read_of(id)
                .map(str::to_owned)
                .unwrap_or_else(|| id.name.to_string()),
            other => other.name().to_string(),
        };
        self.exports.push((exported, read));
    }
}

impl<'a> VisitMut<'a> for Rewrite<'a> {
    fn visit_expression(&mut self, expression: &mut Expression<'a>) {
        match expression {
            Expression::Identifier(id) => {
                if let Some(read) = self.read_of(id) {
                    *expression = parse_expression(self.allocator, read);
                }
                return;
            }
            Expression::ImportExpression(import) => {
                if let Expression::StringLiteral(source) = &import.source {
                    self.star_helper = true;
                    let code = format!(
                        "Promise.resolve().then(() => __importStar(require({})))",
                        quote(&source.value)
                    );
                    if !self.specifiers.iter().any(|s| *s == source.value.as_str()) {
                        self.specifiers.push(source.value.to_string());
                    }
                    *expression = parse_expression(self.allocator, &code);
                    return;
                }
                self.error = Some("`import()` of a computed specifier is not supported".into());
            }
            _ => {}
        }
        walk_mut::walk_expression(self, expression);
    }

    fn visit_call_expression(&mut self, call: &mut CallExpression<'a>) {
        // `f()` on an import must not receive the module object as `this`.
        if let Expression::Identifier(id) = &call.callee {
            if let Some(read) = self.read_of(id) {
                call.callee = parse_expression(self.allocator, &format!("(0, {read})"));
            }
        }
        walk_mut::walk_call_expression(self, call);
    }

    fn visit_object_property(&mut self, property: &mut ObjectProperty<'a>) {
        if property.shorthand {
            if let Expression::Identifier(id) = &property.value {
                if self.read_of(id).is_some() {
                    property.shorthand = false;
                }
            }
        }
        walk_mut::walk_object_property(self, property);
    }
}

/// Turns the module syntax of a type-stripped program into `require` and `exports`.
/// `assigns_exports` is set for a file that used `export =`, which gets no ES module marker.
pub(crate) fn to_commonjs<'a>(
    allocator: &'a Allocator,
    program: &mut Program<'a>,
    module_syntax: bool,
    assigns_exports: bool,
) -> Result<Rewritten, String> {
    let semantic = SemanticBuilder::new().build(program).semantic;
    let scoping = semantic.into_scoping();
    let taken = scoping.symbol_names().map(str::to_owned).collect();
    let mut rewrite = Rewrite {
        allocator,
        scoping,
        imports: HashMap::new(),
        specifiers: Vec::new(),
        requires: Vec::new(),
        exports: Vec::new(),
        default_helper: false,
        star_helper: false,
        export_star_helper: false,
        taken,
        error: None,
    };
    let old: Vec<Statement<'a>> = program.body.take_in(&allocator).into_iter().collect();
    // Imports first: they are hoisted, and every later use needs to know them.
    for statement in &old {
        if let Statement::ImportDeclaration(import) = statement {
            rewrite.import(import);
        }
    }
    let mut body: Vec<Statement<'a>> = Vec::new();
    for statement in old {
        match statement {
            Statement::ImportDeclaration(_) => {}
            Statement::ExportDeclaration(export) => {
                let declaration = export.unbox().declaration;
                let names: Vec<String> = match &declaration {
                    Declaration::VariableDeclaration(d) => d
                        .declarations
                        .iter()
                        .flat_map(|d| d.id.get_binding_identifiers())
                        .map(|id| id.name.to_string())
                        .collect(),
                    Declaration::FunctionDeclaration(f) => {
                        f.id.iter().map(|id| id.name.to_string()).collect()
                    }
                    Declaration::ClassDeclaration(c) => {
                        c.id.iter().map(|id| id.name.to_string()).collect()
                    }
                    _ => Vec::new(),
                };
                rewrite
                    .exports
                    .extend(names.into_iter().map(|n| (n.clone(), n)));
                body.push(Statement::from(declaration));
            }
            Statement::ExportNamedDeclaration(export) => {
                for s in &export.specifiers {
                    rewrite.export_local(s.exported.name().to_string(), &s.local);
                }
            }
            Statement::ExportFromDeclaration(export) => {
                let specifier = export.source.value.to_string();
                let call = rewrite.require(&specifier);
                let object = rewrite.name_for(&specifier);
                let default = export
                    .specifiers
                    .iter()
                    .any(|s| s.local.name() == "default");
                rewrite.default_helper |= default;
                rewrite.requires.push(if default {
                    format!("const {object} = __importDefault({call});")
                } else {
                    format!("const {object} = {call};")
                });
                for s in &export.specifiers {
                    let read = member(&object, &s.local.name());
                    rewrite.exports.push((s.exported.name().to_string(), read));
                }
            }
            Statement::ExportAllDeclaration(export) => {
                let call = rewrite.require(&export.source.value);
                match &export.exported {
                    Some(name) => {
                        rewrite.star_helper = true;
                        let object = rewrite.name_for(&export.source.value);
                        rewrite
                            .requires
                            .push(format!("const {object} = __importStar({call});"));
                        rewrite.exports.push((name.name().to_string(), object));
                    }
                    None => {
                        rewrite.export_star_helper = true;
                        rewrite.requires.push(format!("__exportStar({call});"));
                    }
                }
            }
            Statement::ExportDefaultDeclaration(export) => match export.unbox().declaration {
                ExportDefaultDeclarationKind::FunctionDeclaration(mut function) => {
                    if function.id.is_none() {
                        let name = rewrite.name_for("default");
                        if let Some(Statement::FunctionDeclaration(f)) =
                            parse_statements(allocator, &format!("function {name}() {{}}")).pop()
                        {
                            function.id = f.unbox().id;
                        }
                    }
                    if let Some(id) = &function.id {
                        rewrite
                            .exports
                            .push(("default".into(), id.name.to_string()));
                    }
                    body.push(Statement::FunctionDeclaration(function));
                }
                ExportDefaultDeclarationKind::ClassDeclaration(mut class) => {
                    if class.id.is_none() {
                        let name = rewrite.name_for("default");
                        if let Some(Statement::ClassDeclaration(c)) =
                            parse_statements(allocator, &format!("class {name} {{}}")).pop()
                        {
                            class.id = c.unbox().id;
                        }
                    }
                    if let Some(id) = &class.id {
                        rewrite
                            .exports
                            .push(("default".into(), id.name.to_string()));
                    }
                    body.push(Statement::ClassDeclaration(class));
                }
                other => {
                    if let Ok(value) = Expression::try_from(other) {
                        let mut statement = parse_statements(allocator, "exports.default = 0;");
                        if let Some(Statement::ExpressionStatement(s)) = statement.first_mut() {
                            if let Expression::AssignmentExpression(a) = &mut s.expression {
                                a.right = value;
                            }
                        }
                        body.append(&mut statement);
                    }
                }
            },
            other => body.push(other),
        }
    }
    for statement in &mut body {
        rewrite.visit_statement(statement);
    }
    if let Some(error) = rewrite.error.take() {
        return Err(error);
    }
    if !module_syntax {
        program.body.extend(body);
        return Ok(Rewritten {
            module: false,
            specifiers: rewrite.specifiers,
        });
    }
    let mut head = String::from("\"use strict\";\n");
    if !assigns_exports {
        head.push_str("Object.defineProperty(exports, \"__esModule\", { value: true });\n");
    }
    for (helper, wanted) in [
        (IMPORT_DEFAULT, rewrite.default_helper),
        (IMPORT_STAR, rewrite.star_helper),
        (EXPORT_STAR, rewrite.export_star_helper),
    ] {
        if wanted {
            head.push_str(helper);
            head.push('\n');
        }
    }
    for (exported, read) in &rewrite.exports {
        head.push_str(&format!(
            "Object.defineProperty(exports, {}, {{ enumerable: true, get: function () {{ return {read}; }} }});\n",
            quote(exported)
        ));
    }
    for require in &rewrite.requires {
        head.push_str(require);
        head.push('\n');
    }
    let head = parse_statements(allocator, &head);
    program.body.extend(head);
    program.body.extend(body);
    Ok(Rewritten {
        module: true,
        specifiers: rewrite.specifiers,
    })
}

/// The lines an AMD or UMD module puts before and after its CommonJS body.
pub(crate) fn wrapper(
    amd_only: bool,
    specifiers: &[String],
    uses_module: bool,
) -> (String, String) {
    let mut deps = vec!["\"require\"".to_owned(), "\"exports\"".to_owned()];
    let mut params = "require, exports";
    if uses_module {
        deps.push("\"module\"".to_owned());
        params = "require, exports, module";
    }
    deps.extend(specifiers.iter().map(|s| quote(s)));
    let deps = deps.join(", ");
    if amd_only {
        (
            format!("define([{deps}], function ({params}) {{\n"),
            "});\n".to_owned(),
        )
    } else {
        (
            format!(
                "(function (factory) {{\n    if (typeof module === \"object\" && typeof module.exports === \"object\") {{\n        var v = factory(require, exports, module);\n        if (v !== undefined) module.exports = v;\n    }}\n    else if (typeof define === \"function\" && define.amd) {{\n        define([{deps}], factory);\n    }}\n}})(function ({params}) {{\n"
            ),
            "});\n".to_owned(),
        )
    }
}
