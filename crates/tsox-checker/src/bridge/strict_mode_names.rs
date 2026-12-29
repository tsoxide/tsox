use oxc_ast::ast::{
    AssignmentExpression, AssignmentTarget, BindingPattern, CatchClause, Class, Function,
    FunctionType, Program, SimpleAssignmentTarget, TSExternalModuleDeclaration,
    TSNamespaceDeclaration, UpdateExpression, VariableDeclaration, VariableDeclarationKind,
    VariableDeclarator,
};
use oxc_ast_visit::{Visit, walk};
use oxc_span::Span;

use crate::diagnostic_messages::messages;

use super::context::CheckContext;
use super::exports::is_module_file;

// Problem: `var arguments`, `function f(eval)` and `arguments = 1` are errors wherever the code
// is strict, and every file is once `moduleDetection` is forced or `alwaysStrict` is on; tsox
// said nothing (TS1215 in a module, TS1210 inside a class, TS1100 otherwise).
// Picked: the places tsc's binder checks: a variable or parameter or catch binding (also inside
// a destructuring pattern), the name of a function declaration or expression, the target of an
// assignment (compound included), and the operand of `++` and `--`. Strict means the file is a
// module, `alwaysStrict` is on, a class encloses the code, or the file opens with "use strict".
// Cost: a function body with its own "use strict" directive is not noticed.
fn is_predefined_type_name(name: &str) -> bool {
    matches!(
        name,
        "any"
            | "unknown"
            | "never"
            | "number"
            | "object"
            | "boolean"
            | "string"
            | "symbol"
            | "bigint"
            | "void"
            | "undefined"
    )
}

pub fn report_strict_mode_names<'ast>(
    program: &'ast Program<'ast>,
    ctx: &mut CheckContext<'ast, '_>,
) {
    let has_other_exports = program.body.iter().any(|stmt| {
        matches!(
            stmt,
            // `export {}` exports nothing, so `export =` beside it is not beside an export.
            oxc_ast::ast::Statement::ExportNamedDeclaration(named)
                if !named.specifiers.is_empty()
        ) || matches!(
            stmt,
            oxc_ast::ast::Statement::ExportDeclaration(_)
                | oxc_ast::ast::Statement::ExportDefaultDeclaration(_)
                | oxc_ast::ast::Statement::ExportAllDeclaration(_)
        )
    });
    if has_other_exports {
        for stmt in &program.body {
            if let oxc_ast::ast::Statement::TSExportAssignment(assign) = stmt {
                ctx.error(
                    messages::export_assignment_with_other_exports(),
                    assign.span,
                );
            }
        }
    }
    let in_module = is_module_file(
        program,
        ctx.option(crate::check_options::OptionField::ModuleDetectionForce),
    );
    let file_strict = ctx.option(crate::check_options::OptionField::AlwaysStrict)
        || in_module
        || program
            .directives
            .iter()
            .any(|directive| directive.directive == "use strict");
    let mut walker = Walker {
        ctx,
        file_strict,
        in_module,
        class_depth: 0,
        ambient_depth: 0,
        var_decl_let_or_const: false,
        await_context: false,
        function_depth: 0,
    };
    walker.visit_program(program);
}

struct Walker<'c, 'ast, 'src> {
    ctx: &'c mut CheckContext<'ast, 'src>,
    file_strict: bool,
    in_module: bool,
    class_depth: u32,
    // Inside `declare class`, `declare function` or `declare namespace`: tsc's binder skips the
    // strict-mode name check for ambient declarations.
    ambient_depth: u32,
    // True while the walker is inside the binding pattern of a `let`/`const` (not `var`)
    // declaration, so a binding named `let` there is TS2480 in addition to TS1212. Reset to
    // false for the declarator's initializer (a function parameter or a nested `var` named
    // `let` is not TS2480), and saved/restored across the whole declaration.
    var_decl_let_or_const: bool,
    // Whether the names being visited belong to an `async` function: its parameters, its
    // body, and the name of an `async` function expression.
    await_context: bool,
    // How many functions enclose the walk: `await` is reserved at a module's top level.
    function_depth: u32,
}

impl Walker<'_, '_, '_> {
    fn check(&mut self, name: &str, span: Span) {
        if name == "await" && self.await_context {
            self.ctx.error(messages::await_reserved_here(), span);
            return;
        }
        if name == "await"
            && self.in_module
            && self.function_depth == 0
            && self.ambient_depth == 0
            // tsc is silent on a name spelled with escapes.
            && !(self.ctx.source_text.get(span.start as usize..)).is_some_and(|text| text.starts_with('\\'))
        {
            self.ctx
                .error(messages::await_reserved_at_module_top(), span);
            return;
        }
        // Both the `eval`/`arguments` rule and the strict-mode reserved-word rule are binder
        // checks that tsc skips for ambient (`declare`) declarations, and that apply only in
        // strict code: a strict file (`alwaysStrict`, a module, or a leading "use strict") or
        // anywhere inside a class, whose body is always strict.
        if self.ambient_depth > 0 || !(self.file_strict || self.class_depth > 0) {
            return;
        }
        // A keyword written with a `\u` escape (e.g. `var \u0079ield = 1`) is NOT the reserved
        // word for these checks: tsc leaves the binding alone and reports TS1260 ("Keywords
        // cannot contain escape characters.") only where the escaped spelling is used in
        // keyword position. The decoded `name` is "yield" but the raw source at the span is
        // "\u0079ield", so they differ -- skip both TS1212 and TS2480 to avoid false positives.
        let escaped = self.raw_identifier(span) != name;
        // TS1212 (or the eval/arguments rule) for the reserved-word binding itself.
        let reserved = if matches!(name, "eval" | "arguments") {
            Some(messages::eval_or_arguments_in_strict_mode(
                name,
                self.class_depth > 0,
                self.in_module,
            ))
        } else if !escaped
            && matches!(
                name,
                "implements"
                    | "interface"
                    | "let"
                    | "package"
                    | "private"
                    | "protected"
                    | "public"
                    | "static"
                    | "yield"
            )
        {
            // These are reserved only in strict code, so a binding of one of them (a variable,
            // parameter, catch, function name, assignment target or `++`/`--` operand -- the
            // positions this walker visits) is "Identifier expected. 'X' is a reserved word in
            // strict mode." Property and member names are exempt, and the walker does not visit
            // them, so `obj.implements` or `{ implements: 1 }` is left alone, matching tsc.
            Some(messages::reserved_word_in_strict_mode(name))
        } else {
            None
        };
        // TS2480: `'let'` is additionally not allowed as a name in a `let`/`const` declaration
        // (only `let`, only let/const -- `var let` and `const static` stay at TS1212 alone).
        // It fires on the declarator's own binding pattern, where `var_decl_let_or_const` is set
        // (see `visit_variable_declaration`/`visit_variable_declarator`), not on a parameter or
        // a catch binding of a function nested in the initializer.
        let let_name = (!escaped && name == "let" && self.var_decl_let_or_const)
            .then(messages::let_name_in_let_or_const);
        for message in reserved.into_iter().chain(let_name) {
            let already = self
                .ctx
                .diagnostics
                .iter()
                .any(|d| d.start == span.start && d.code == message.code);
            if !already {
                self.ctx.error(message, span);
            }
        }
    }

    /// The identifier exactly as it is spelled in the source (escapes not decoded), by slicing
    /// `source_text` at the binding's span. Equal to the decoded `name` for a plain identifier;
    /// different when the name was written with a `\u` escape.
    fn raw_identifier(&self, span: Span) -> &str {
        let src = self.ctx.source_text;
        let (start, end) = (span.start as usize, span.end as usize);
        if start <= end && end <= src.len() {
            &src[start..end]
        } else {
            ""
        }
    }

    fn check_pattern(&mut self, pattern: &BindingPattern<'_>) {
        match pattern {
            BindingPattern::BindingIdentifier(id) => self.check(&id.name, id.span),
            BindingPattern::ObjectPattern(object) => {
                for property in &object.properties {
                    self.check_pattern(&property.value);
                }
                if let Some(rest) = &object.rest {
                    self.check_pattern(&rest.argument);
                }
            }
            BindingPattern::ArrayPattern(array) => {
                for element in array.elements.iter().flatten() {
                    self.check_pattern(element);
                }
                if let Some(rest) = &array.rest {
                    self.check_pattern(&rest.argument);
                }
            }
            BindingPattern::AssignmentPattern(assignment) => self.check_pattern(&assignment.left),
        }
    }
}

impl<'a> Visit<'a> for Walker<'_, '_, '_> {
    // A reserved word used as a value or type name is the same error as one declared.
    fn visit_identifier_reference(&mut self, id: &oxc_ast::ast::IdentifierReference<'a>) {
        // `await` as a reference here is a type's name: the value form parses as an expression.
        if !matches!(id.name.as_str(), "eval" | "arguments" | "await") {
            self.check(&id.name, id.span);
        }
    }

    fn visit_import_declaration(&mut self, it: &oxc_ast::ast::ImportDeclaration<'a>) {
        use oxc_ast::ast::ImportDeclarationSpecifier as Specifier;
        for specifier in it.specifiers.iter().flatten() {
            let local = match specifier {
                Specifier::ImportSpecifier(named) => &named.local,
                Specifier::ImportDefaultSpecifier(default) => &default.local,
                Specifier::ImportNamespaceSpecifier(namespace) => &namespace.local,
            };
            if local.name == "await" {
                self.check(&local.name, local.span);
            }
        }
    }

    fn visit_class(&mut self, it: &Class<'a>) {
        if let Some(id) = &it.id
            && is_predefined_type_name(id.name.as_str())
        {
            self.ctx
                .error(messages::class_name_cannot_be(id.name.as_str()), id.span);
        }
        self.class_depth += 1;
        self.ambient_depth += u32::from(it.declare);
        walk::walk_class(self, it);
        self.ambient_depth -= u32::from(it.declare);
        self.class_depth -= 1;
    }

    fn visit_ts_interface_declaration(&mut self, it: &oxc_ast::ast::TSInterfaceDeclaration<'a>) {
        if is_predefined_type_name(it.id.name.as_str()) {
            self.ctx.error(
                messages::interface_name_cannot_be(it.id.name.as_str()),
                it.id.span,
            );
        }
        walk::walk_ts_interface_declaration(self, it);
    }

    fn visit_ts_namespace_declaration(&mut self, it: &TSNamespaceDeclaration<'a>) {
        self.ambient_depth += u32::from(it.declare);
        walk::walk_ts_namespace_declaration(self, it);
        self.ambient_depth -= u32::from(it.declare);
    }

    fn visit_ts_external_module_declaration(&mut self, it: &TSExternalModuleDeclaration<'a>) {
        self.ambient_depth += u32::from(it.declare);
        walk::walk_ts_external_module_declaration(self, it);
        self.ambient_depth -= u32::from(it.declare);
    }

    fn visit_variable_declaration(&mut self, it: &VariableDeclaration<'a>) {
        // TS2480 applies only to `let`/`const` (not `var`) declarations, so remember the kind
        // while the declarator bindings are checked. Saved/restored so a nested declaration in
        // an initializer does not change the outer one's flag.
        let saved = self.var_decl_let_or_const;
        self.ambient_depth += u32::from(it.declare);
        self.var_decl_let_or_const = matches!(
            it.kind,
            VariableDeclarationKind::Let | VariableDeclarationKind::Const
        );
        walk::walk_variable_declaration(self, it);
        self.var_decl_let_or_const = saved;
        self.ambient_depth -= u32::from(it.declare);
    }

    fn visit_variable_declarator(&mut self, it: &VariableDeclarator<'a>) {
        // The declarator's own binding pattern is checked with `var_decl_let_or_const` still set
        // (so a binding named `let` here gets TS2480). The initializer is walked with the flag
        // off: a function parameter or a nested `var` named `let` inside it is not TS2480.
        self.check_pattern(&it.id);
        let saved = self.var_decl_let_or_const;
        self.var_decl_let_or_const = false;
        walk::walk_variable_declarator(self, it);
        self.var_decl_let_or_const = saved;
    }

    fn visit_function(&mut self, it: &Function<'a>, flags: oxc_semantic::ScopeFlags) {
        self.ambient_depth += u32::from(it.declare);
        if matches!(
            it.r#type,
            FunctionType::FunctionDeclaration | FunctionType::FunctionExpression
        ) && let Some(id) = &it.id
        {
            let outer = self.await_context;
            // A declaration's name belongs to the scope around it, an expression's to itself.
            if it.r#type == FunctionType::FunctionExpression {
                self.await_context = it.r#async;
            }
            self.check(&id.name, it.span);
            self.await_context = outer;
        }
        let outer_await = std::mem::replace(&mut self.await_context, it.r#async);
        for parameter in &it.params.items {
            self.check_pattern(&parameter.pattern);
        }
        if let Some(rest) = &it.params.rest {
            self.check_pattern(&rest.rest.argument);
        }
        self.function_depth += 1;
        walk::walk_function(self, it, flags);
        self.function_depth -= 1;
        self.await_context = outer_await;
        self.ambient_depth -= u32::from(it.declare);
    }

    fn visit_arrow_function_expression(&mut self, it: &oxc_ast::ast::ArrowFunctionExpression<'a>) {
        let outer = std::mem::replace(&mut self.await_context, it.r#async);
        for parameter in &it.params.items {
            if it.r#async {
                self.check_pattern(&parameter.pattern);
            }
        }
        self.function_depth += 1;
        walk::walk_arrow_function_expression(self, it);
        self.function_depth -= 1;
        self.await_context = outer;
    }

    fn visit_catch_clause(&mut self, it: &CatchClause<'a>) {
        if let Some(parameter) = &it.param {
            self.check_pattern(&parameter.pattern);
        }
        walk::walk_catch_clause(self, it);
    }

    fn visit_assignment_expression(&mut self, it: &AssignmentExpression<'a>) {
        if let AssignmentTarget::AssignmentTargetIdentifier(id) = &it.left {
            self.check(&id.name, it.span);
        }
        walk::walk_assignment_expression(self, it);
    }

    fn visit_update_expression(&mut self, it: &UpdateExpression<'a>) {
        if let SimpleAssignmentTarget::AssignmentTargetIdentifier(id) = &it.argument {
            self.check(&id.name, it.span);
        }
        walk::walk_update_expression(self, it);
    }
}
