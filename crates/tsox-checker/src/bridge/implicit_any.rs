// The implicit-`any` reports that depend on the declaration alone and never on a
// contextual type: a member with no type and no initializer (TS7008), a function, method
// or signature with no body and no return type (TS7010, TS7020, TS7013), and the
// parameters of such declarations, of setters and of function types (TS7006).
//
// A parameter of a function that has a body is reported where the body is checked, so
// this pass leaves those alone and a diagnostic is never written twice.

use oxc_ast::ast::{
    BindingPattern, FormalParameters, Function, MethodDefinitionKind, Program, PropertyKey,
    TSCallSignatureDeclaration, TSConstructSignatureDeclaration, TSConstructorType, TSFunctionType,
    TSMethodSignature, TSMethodSignatureKind, TSPropertySignature,
};
use oxc_ast::ast::{MethodDefinition, PropertyDefinition};
use oxc_ast_visit::{Visit, walk};
use oxc_span::{GetSpan, Span};

use crate::diagnostic_codes::DiagnosticCode;
use crate::diagnostic_messages::messages;

use super::context::CheckContext;

pub fn report_implicit_any<'ast>(program: &Program<'ast>, ctx: &mut CheckContext<'ast, '_>) {
    report_missing_implementations(program, ctx);
    // Every report of this pass is "implicitly has an 'any' type": nothing without the option.
    if !ctx.option(crate::check_options::OptionField::NoImplicitAny) {
        return;
    }
    let mut walker = Walker {
        ctx,
        source: program.source_text,
        ambient: 0,
        constructor_assigned: Vec::new(),
        context_free_returns: Vec::new(),
        next_is_method: false,
        class_declarations: Vec::new(),
        generators: Vec::new(),
        yield_parent: YieldParent::Unknown,
        contextless_functions: Vec::new(),
    };
    walker.visit_program(program);
}

// TS2391: a run of body-less function declarations (overload signatures) that nothing
// implements: the statement after the run is not a function. Reported on the run's last signature.
// An ambient `declare` function is not checked.
fn report_missing_implementations(program: &Program<'_>, ctx: &mut CheckContext<'_, '_>) {
    use oxc_ast::ast::Statement;
    let body = &program.body;
    let mut index = 0;
    while index < body.len() {
        let Statement::FunctionDeclaration(func) = &body[index] else {
            index += 1;
            continue;
        };
        let (Some(id), false) = (&func.id, func.declare) else {
            index += 1;
            continue;
        };
        if func.body.is_some() {
            index += 1;
            continue;
        }
        // The run of body-less declarations of this name, starting here.
        let mut last = index;
        while let Some(Statement::FunctionDeclaration(next)) = body.get(last + 1)
            && next.body.is_none()
            && !next.declare
            && next.id.as_ref().is_some_and(|n| n.name == id.name)
        {
            last += 1;
        }
        // A following function declaration of any name is either the implementation (tsc's
        // TS2389 when the name differs) or the start of another run, so only a run followed by
        // something else, or by nothing, is a missing implementation.
        match body.get(last + 1) {
            Some(Statement::FunctionDeclaration(next)) => {
                if next.body.is_some()
                    && let Some(next_id) = &next.id
                    && next_id.name != id.name
                {
                    ctx.error(
                        crate::diagnostic_messages::messages::function_implementation_name_mismatch(
                            &id.name,
                        ),
                        next_id.span,
                    );
                }
            }
            _ => {
                let Statement::FunctionDeclaration(tail) = &body[last] else {
                    unreachable!("the run is made of function declarations")
                };
                if let Some(tail_id) = &tail.id {
                    ctx.error(
                        crate::diagnostic_messages::messages::function_implementation_missing(),
                        tail_id.span,
                    );
                }
            }
        }
        index = last + 1;
    }
}

struct Walker<'c, 'ast, 'src> {
    ctx: &'c mut CheckContext<'ast, 'src>,
    source: &'c str,
    // Inside `declare class`, `declare namespace` and the like. Their private members
    // carry no types in a declaration, so tsc asks none of them.
    ambient: u32,
    // Per enclosing class: the members its constructor assigns through `this`. tsc infers
    // an untyped member's type from those, so such a member is not an implicit any.
    constructor_assigned: Vec<std::collections::HashSet<String>>,
    // Per enclosing function: whether a `return` there has no contextual type, which is so for a
    // function declaration or a class method that writes no return type. A function or arrow
    // returned from one has nothing to take its parameter types from.
    context_free_returns: Vec<bool>,
    // The next function visited is the value of a class method.
    next_is_method: bool,
    // Per enclosing class: whether it is a declaration. A class expression can be typed from
    // where it is used, so its methods are contextually typed.
    class_declarations: Vec<bool>,
    // Per enclosing function: whether it is a generator with no return type. Only such a
    // generator reports a `yield` whose result is read and has no type to come from (TS7057).
    generators: Vec<bool>,
    // What the expression about to be visited sits under, set by the parent just before it
    // visits that child and taken by `visit_expression`.
    yield_parent: YieldParent,
    // Where the function expressions that nothing types start.
    contextless_functions: Vec<u32>,
}

#[derive(Clone, Copy, PartialEq)]
enum YieldParent {
    // Not one of the positions below: a `yield` here may have a contextual type, so it is
    // not reported.
    Unknown,
    // An expression statement: the result is not used.
    Unused,
    // A position that gives the expression no contextual type: the initializer of an
    // unannotated variable, parameter, property or enum member, a computed key, a template
    // literal's substitution, the operand of another `yield`.
    NoContext,
}

// How tsc writes a member name in these messages: an identifier as is, a string with its
// quotes, a number as written. A computed key has no name to report.
fn key_name(key: &PropertyKey<'_>, source: &str) -> Option<String> {
    match key {
        PropertyKey::StaticIdentifier(id) => Some(id.name.to_string()),
        PropertyKey::PrivateIdentifier(id) => Some(format!("#{}", id.name)),
        PropertyKey::StringLiteral(lit) => {
            let span = lit.span;
            source
                .get(span.start as usize..span.end as usize)
                .map(str::to_string)
        }
        PropertyKey::NumericLiteral(lit) => {
            let span = lit.span;
            source
                .get(span.start as usize..span.end as usize)
                .map(str::to_string)
        }
        _ => None,
    }
}

impl<'c, 'ast, 'src> Walker<'c, 'ast, 'src> {
    // An expression nothing gives a type to: a function it evaluates to takes `any`
    // parameters. Only the forms that pass "no contextual type" on are followed.
    fn contextless(&mut self, expr: &oxc_ast::ast::Expression<'_>) {
        use oxc_ast::ast::{Expression, LogicalOperator};
        if super::declare::is_javascript_file(&self.ctx.file_name) {
            return;
        }
        match expr {
            Expression::ParenthesizedExpression(inner) => self.contextless(&inner.expression),
            Expression::ConditionalExpression(conditional) => {
                self.contextless(&conditional.consequent);
                self.contextless(&conditional.alternate);
            }
            Expression::SequenceExpression(sequence) => {
                for part in &sequence.expressions {
                    self.contextless(part);
                }
            }
            // The right side of `||` and `??` is typed from the left one.
            Expression::LogicalExpression(logical) => {
                self.contextless(&logical.left);
                if logical.operator == LogicalOperator::And {
                    self.contextless(&logical.right);
                }
            }
            Expression::ArrowFunctionExpression(arrow) => {
                self.params(&arrow.params);
                if arrow.return_type.is_none()
                    && let Some(body) = arrow.body.as_expression()
                {
                    self.contextless(body);
                }
            }
            Expression::FunctionExpression(func) => {
                self.contextless_functions.push(func.span.start);
                self.params(&func.params);
            }
            _ => {}
        }
    }

    fn already(&self, code: DiagnosticCode, start: u32) -> bool {
        self.ctx
            .diagnostics
            .iter()
            .any(|d| d.code == code && d.start == start)
    }

    fn report(
        &mut self,
        code: DiagnosticCode,
        message: crate::diagnostic_messages::DiagnosticMessage,
        span: Span,
    ) {
        if !self.already(code, span.start) {
            self.ctx.error(message, span);
        }
    }

    fn params(&mut self, params: &FormalParameters<'_>) {
        for param in &params.items {
            if param.type_annotation.is_some() || param.initializer.is_some() {
                continue;
            }
            let BindingPattern::BindingIdentifier(id) = &param.pattern else {
                let mut found = Vec::new();
                super::statements::implicit_any_bindings(&param.pattern, &mut found);
                for (name, span) in found {
                    self.report(
                        DiagnosticCode::ImplicitAnyBinding,
                        messages::binding_element_implicitly_any(&name),
                        span,
                    );
                }
                continue;
            };
            self.report(
                DiagnosticCode::ImplicitAnyParameter,
                messages::parameter_implicitly_any(&id.name),
                id.span,
            );
        }
        if let Some(rest) = &params.rest
            && rest.type_annotation.is_none()
            && let BindingPattern::BindingIdentifier(id) = &rest.rest.argument
        {
            self.report(
                DiagnosticCode::ImplicitAnyParameter,
                messages::rest_parameter_implicitly_any(&id.name),
                rest.span,
            );
        }
    }

    fn lacks_return(&mut self, key: &PropertyKey<'_>, computed: bool) {
        if computed {
            return;
        }
        let source = self.source;
        if let Some(name) = key_name(key, source) {
            self.report(
                DiagnosticCode::ImplicitAnyFunctionReturn,
                messages::function_lacks_return_annotation(&name),
                key.span(),
            );
        }
    }
}

impl<'a> Visit<'a> for Walker<'_, '_, '_> {
    fn visit_class(&mut self, class: &oxc_ast::ast::Class<'a>) {
        let ambient = class.declare;
        // Nothing types the `yield` of a heritage clause.
        if let Some(heritage) = &class.heritage
            && let oxc_ast::ast::Expression::YieldExpression(yielded) =
                heritage.expression.without_parentheses()
            && !yielded.delegate
            && self.generators.last().copied().unwrap_or(false)
        {
            self.report(
                DiagnosticCode::ImplicitAnyYield,
                messages::yield_implicitly_any(),
                yielded.span,
            );
        }
        self.ambient += u32::from(ambient);
        let mut assigned = ThisAssignments::default();
        let mut last_ctor_sig_span: Option<Span> = None;
        let mut has_ctor_impl = false;
        for element in &class.body.body {
            if let oxc_ast::ast::ClassElement::StaticBlock(block) = element {
                for statement in &block.body {
                    assigned.visit_statement(statement);
                }
            }
            if let oxc_ast::ast::ClassElement::MethodDefinition(method) = element
                && method.kind == MethodDefinitionKind::Constructor
            {
                if let Some(body) = &method.value.body {
                    has_ctor_impl = true;
                    assigned.visit_function_body(body);
                } else {
                    last_ctor_sig_span = Some(method.key.span());
                }
            }
        }
        if self.ambient == 0
            && !is_declaration_file_name(&self.ctx.file_name)
            && !has_ctor_impl
            && let Some(span) = last_ctor_sig_span
        {
            self.ctx
                .error(messages::constructor_implementation_missing(), span);
        }
        if self.ambient == 0 && !is_declaration_file_name(&self.ctx.file_name) {
            let elements = &class.body.body;
            let mut idx = 0;
            while idx < elements.len() {
                let oxc_ast::ast::ClassElement::MethodDefinition(method) = &elements[idx] else {
                    idx += 1;
                    continue;
                };
                // An abstract method has no body and no implementation to wait for.
                if method.kind != MethodDefinitionKind::Method
                    || method.optional
                    || method.value.body.is_some()
                    || method.r#type
                        == oxc_ast::ast::MethodDefinitionType::TSAbstractMethodDefinition
                {
                    idx += 1;
                    continue;
                }
                let Some(name) = method.key.static_name() else {
                    idx += 1;
                    continue;
                };
                let is_static = method.r#static;
                let mut last = idx;
                while let Some(oxc_ast::ast::ClassElement::MethodDefinition(next)) =
                    elements.get(last + 1)
                    && next.kind == MethodDefinitionKind::Method
                    && next.r#static == is_static
                    && next.value.body.is_none()
                    && !next.optional
                    && next.r#type != oxc_ast::ast::MethodDefinitionType::TSAbstractMethodDefinition
                    && next.key.static_name().is_some_and(|n| n == name)
                {
                    last += 1;
                }
                let next = match elements.get(last + 1) {
                    Some(oxc_ast::ast::ClassElement::MethodDefinition(next))
                        if next.kind == MethodDefinitionKind::Method =>
                    {
                        Some(next)
                    }
                    _ => None,
                };
                let same_name =
                    next.filter(|next| next.key.static_name().is_some_and(|n| n == name));
                if let Some(next) = same_name {
                    // Static and instance members are overloaded apart. Reported on the
                    // member that breaks the run.
                    if next.r#static != is_static {
                        self.ctx.error(
                            messages::function_overload_static(is_static),
                            next.key.span(),
                        );
                    }
                } else if let Some(next) = next.filter(|next| next.value.body.is_some()) {
                    self.ctx.error(
                        messages::function_implementation_name_mismatch(&name),
                        next.key.span(),
                    );
                } else if let oxc_ast::ast::ClassElement::MethodDefinition(tail) = &elements[last] {
                    self.ctx
                        .error(messages::function_implementation_missing(), tail.key.span());
                }
                idx = last + 1;
            }
        }
        self.constructor_assigned.push(assigned.names);
        self.class_declarations
            .push(class.r#type == oxc_ast::ast::ClassType::ClassDeclaration);
        walk::walk_class(self, class);
        self.class_declarations.pop();
        self.constructor_assigned.pop();
        self.ambient -= u32::from(ambient);
    }

    fn visit_ts_namespace_declaration(&mut self, decl: &oxc_ast::ast::TSNamespaceDeclaration<'a>) {
        self.ambient += u32::from(decl.declare);
        walk::walk_ts_namespace_declaration(self, decl);
        self.ambient -= u32::from(decl.declare);
    }

    fn visit_ts_external_module_declaration(
        &mut self,
        decl: &oxc_ast::ast::TSExternalModuleDeclaration<'a>,
    ) {
        self.ambient += 1;
        walk::walk_ts_external_module_declaration(self, decl);
        self.ambient -= 1;
    }

    fn visit_expression(&mut self, expr: &oxc_ast::ast::Expression<'a>) {
        use oxc_ast::ast::Expression;
        let parent = std::mem::replace(&mut self.yield_parent, YieldParent::Unknown);
        match expr {
            // Parentheses do not change what is around the expression.
            Expression::ParenthesizedExpression(_) => self.yield_parent = parent,
            Expression::YieldExpression(yield_expression)
                if parent == YieldParent::NoContext
                    && !yield_expression.delegate
                    && self.generators.last().copied().unwrap_or(false) =>
            {
                self.report(
                    DiagnosticCode::ImplicitAnyYield,
                    messages::yield_implicitly_any(),
                    yield_expression.span,
                );
            }
            _ => {}
        }
        walk::walk_expression(self, expr);
        self.yield_parent = YieldParent::Unknown;
    }

    fn visit_expression_statement(&mut self, statement: &oxc_ast::ast::ExpressionStatement<'a>) {
        self.yield_parent = YieldParent::Unused;
        self.contextless(&statement.expression);
        self.visit_expression(&statement.expression);
    }

    fn visit_yield_expression(&mut self, yield_expression: &oxc_ast::ast::YieldExpression<'a>) {
        if let Some(argument) = &yield_expression.argument {
            // `yield* x` takes its type from the iterable it delegates to.
            self.yield_parent = if yield_expression.delegate {
                YieldParent::Unknown
            } else {
                YieldParent::NoContext
            };
            self.visit_expression(argument);
        }
    }

    fn visit_variable_declarator(&mut self, declarator: &oxc_ast::ast::VariableDeclarator<'a>) {
        self.visit_binding_pattern(&declarator.id);
        if let Some(annotation) = &declarator.type_annotation {
            self.visit_ts_type_annotation(annotation);
        }
        if let Some(init) = &declarator.init {
            // A destructuring pattern gives the initializer a contextual type of its own.
            self.yield_parent = if declarator.type_annotation.is_some()
                || !matches!(
                    declarator.id,
                    oxc_ast::ast::BindingPattern::BindingIdentifier(_)
                ) {
                YieldParent::Unknown
            } else {
                YieldParent::NoContext
            };
            if declarator.type_annotation.is_none()
                && matches!(
                    declarator.id,
                    oxc_ast::ast::BindingPattern::BindingIdentifier(_)
                )
            {
                self.contextless(init);
            }
            self.visit_expression(init);
        }
    }

    fn visit_formal_parameter(&mut self, param: &oxc_ast::ast::FormalParameter<'a>) {
        self.visit_decorators(&param.decorators);
        self.visit_binding_pattern(&param.pattern);
        if let Some(annotation) = &param.type_annotation {
            self.visit_ts_type_annotation(annotation);
        }
        if let Some(initializer) = &param.initializer {
            self.yield_parent = if param.type_annotation.is_some() {
                YieldParent::Unknown
            } else {
                YieldParent::NoContext
            };
            self.visit_expression(initializer);
        }
    }

    fn visit_ts_enum_member(&mut self, member: &oxc_ast::ast::TSEnumMember<'a>) {
        self.visit_ts_enum_member_name(&member.id);
        if let Some(initializer) = &member.initializer {
            self.yield_parent = YieldParent::NoContext;
            self.visit_expression(initializer);
        }
    }

    fn visit_template_literal(&mut self, template: &oxc_ast::ast::TemplateLiteral<'a>) {
        self.visit_template_elements(&template.quasis);
        for expression in &template.expressions {
            self.contextless(expression);
            self.yield_parent = YieldParent::NoContext;
            self.visit_expression(expression);
        }
    }

    // A tag types its substitutions, so they are not the untagged template's.
    fn visit_tagged_template_expression(
        &mut self,
        tagged: &oxc_ast::ast::TaggedTemplateExpression<'a>,
    ) {
        self.visit_expression(&tagged.tag);
        for expression in &tagged.quasi.expressions {
            self.visit_expression(expression);
        }
    }

    fn visit_unary_expression(&mut self, unary: &oxc_ast::ast::UnaryExpression<'a>) {
        if unary.operator == oxc_ast::ast::UnaryOperator::Void {
            self.contextless(&unary.argument);
        }
        walk::walk_unary_expression(self, unary);
    }

    fn visit_sequence_expression(&mut self, sequence: &oxc_ast::ast::SequenceExpression<'a>) {
        if let Some((_, discarded)) = sequence.expressions.split_last() {
            for part in discarded {
                self.contextless(part);
            }
        }
        walk::walk_sequence_expression(self, sequence);
    }

    fn visit_logical_expression(&mut self, logical: &oxc_ast::ast::LogicalExpression<'a>) {
        if logical.operator == oxc_ast::ast::LogicalOperator::And {
            self.contextless(&logical.left);
        }
        walk::walk_logical_expression(self, logical);
    }

    fn visit_object_property(&mut self, property: &oxc_ast::ast::ObjectProperty<'a>) {
        // A computed key is read with no contextual type. That holds for a plain property;
        // tsc says nothing about a `yield` in the key of a method or accessor.
        if property.computed
            && property.kind == oxc_ast::ast::PropertyKind::Init
            && !property.method
        {
            self.yield_parent = YieldParent::NoContext;
        }
        self.visit_property_key(&property.key);
        self.yield_parent = YieldParent::Unknown;
        self.visit_expression(&property.value);
    }

    fn visit_function(&mut self, func: &Function<'a>, flags: oxc_semantic::ScopeFlags) {
        let is_method = std::mem::take(&mut self.next_is_method);
        let declaration = func.r#type == oxc_ast::ast::FunctionType::FunctionDeclaration;
        // A function expression or an object method can be typed from where it is used
        // (`f(function* () { const a = yield 0 })`), so only a declaration or a class method
        // is known to have no contextual return type.
        let untyped =
            declaration || is_method || self.contextless_functions.contains(&func.span.start);
        self.generators
            .push(func.generator && func.return_type.is_none() && untyped);
        self.context_free_returns
            .push((declaration || is_method) && func.return_type.is_none());
        if func.body.is_none() {
            self.params(&func.params);
            if func.return_type.is_none()
                && let Some(id) = &func.id
            {
                self.report(
                    DiagnosticCode::ImplicitAnyFunctionReturn,
                    messages::function_lacks_return_annotation(&id.name),
                    id.span,
                );
            }
        }
        walk::walk_function(self, func, flags);
        self.context_free_returns.pop();
        self.generators.pop();
    }

    fn visit_arrow_function_expression(
        &mut self,
        arrow: &oxc_ast::ast::ArrowFunctionExpression<'a>,
    ) {
        self.context_free_returns.push(false);
        self.generators.push(false);
        walk::walk_arrow_function_expression(self, arrow);
        self.generators.pop();
        self.context_free_returns.pop();
    }

    fn visit_return_statement(&mut self, statement: &oxc_ast::ast::ReturnStatement<'a>) {
        use oxc_ast::ast::Expression;
        if self.context_free_returns.last().copied().unwrap_or(false) {
            match &statement.argument {
                Some(Expression::ArrowFunctionExpression(arrow)) => self.params(&arrow.params),
                Some(Expression::FunctionExpression(func)) => self.params(&func.params),
                _ => {}
            }
            self.yield_parent = YieldParent::NoContext;
        }
        walk::walk_return_statement(self, statement);
    }

    fn visit_method_definition(&mut self, method: &MethodDefinition<'a>) {
        let func = &method.value;
        let exempt = self.ambient > 0
            && method.accessibility == Some(oxc_ast::ast::TSAccessibility::Private);
        if exempt {
            return;
        }
        if func.body.is_none() {
            // The `function` visit that follows reports the parameters of a bodyless
            // method; only the name needs reporting here.
            if method.kind == MethodDefinitionKind::Method && func.return_type.is_none() {
                self.lacks_return(&method.key, method.computed);
            }
        }
        self.next_is_method = method.kind == MethodDefinitionKind::Method
            && self.class_declarations.last().copied().unwrap_or(false);
        walk::walk_method_definition(self, method);
        self.next_is_method = false;
    }

    fn visit_property_definition(&mut self, property: &PropertyDefinition<'a>) {
        let exempt = self.ambient > 0
            && (property.accessibility == Some(oxc_ast::ast::TSAccessibility::Private)
                || matches!(property.key, PropertyKey::PrivateIdentifier(_)));
        if !exempt
            && property.type_annotation.is_none()
            && property.value.is_none()
            && !property.computed
        {
            let source = self.source;
            if let Some(name) = key_name(&property.key, source)
                && !self
                    .constructor_assigned
                    .last()
                    .is_some_and(|names| names.contains(name.trim_matches(['\'', '"'])))
            {
                self.report(
                    DiagnosticCode::ImplicitAnyMember,
                    messages::member_implicitly_any(&name),
                    property.key.span(),
                );
            }
        }
        // An unannotated class property initialised with a function has no contextual type.
        if property.type_annotation.is_none()
            && self.class_declarations.last().copied().unwrap_or(false)
        {
            match &property.value {
                Some(oxc_ast::ast::Expression::ArrowFunctionExpression(arrow)) => {
                    self.params(&arrow.params)
                }
                Some(oxc_ast::ast::Expression::FunctionExpression(func)) => {
                    self.params(&func.params)
                }
                _ => {}
            }
        }
        walk::walk_property_definition(self, property);
    }

    fn visit_ts_property_signature(&mut self, signature: &TSPropertySignature<'a>) {
        if signature.type_annotation.is_none() && !signature.computed {
            let source = self.source;
            if let Some(name) = key_name(&signature.key, source) {
                self.report(
                    DiagnosticCode::ImplicitAnyMember,
                    messages::member_implicitly_any(&name),
                    signature.key.span(),
                );
            }
        }
        walk::walk_ts_property_signature(self, signature);
    }

    fn visit_ts_method_signature(&mut self, signature: &TSMethodSignature<'a>) {
        self.params(&signature.params);
        if signature.return_type.is_none() && signature.kind == TSMethodSignatureKind::Method {
            self.lacks_return(&signature.key, signature.computed);
        }
        walk::walk_ts_method_signature(self, signature);
    }

    fn visit_ts_call_signature_declaration(&mut self, signature: &TSCallSignatureDeclaration<'a>) {
        self.params(&signature.params);
        if signature.return_type.is_none() {
            self.report(
                DiagnosticCode::ImplicitAnyCallSignature,
                messages::call_signature_lacks_return_annotation(),
                signature.span,
            );
        }
        walk::walk_ts_call_signature_declaration(self, signature);
    }

    fn visit_ts_construct_signature_declaration(
        &mut self,
        signature: &TSConstructSignatureDeclaration<'a>,
    ) {
        self.params(&signature.params);
        if signature.return_type.is_none() {
            self.report(
                DiagnosticCode::ImplicitAnyConstructSignature,
                messages::construct_signature_lacks_return_annotation(),
                signature.span,
            );
        }
        walk::walk_ts_construct_signature_declaration(self, signature);
    }

    fn visit_ts_function_type(&mut self, function: &TSFunctionType<'a>) {
        self.params(&function.params);
        walk::walk_ts_function_type(self, function);
    }

    fn visit_ts_constructor_type(&mut self, constructor: &TSConstructorType<'a>) {
        self.params(&constructor.params);
        walk::walk_ts_constructor_type(self, constructor);
    }
}

// The names `this.x = ...`, `this["x"] = ...` and `this[0] = ...` assign anywhere in a body.
#[derive(Default)]
struct ThisAssignments {
    names: std::collections::HashSet<String>,
}

impl<'a> Visit<'a> for ThisAssignments {
    fn visit_assignment_expression(&mut self, assignment: &oxc_ast::ast::AssignmentExpression<'a>) {
        use oxc_ast::ast::{AssignmentTarget, Expression};
        match &assignment.left {
            AssignmentTarget::StaticMemberExpression(member)
                if matches!(member.object, Expression::ThisExpression(_)) =>
            {
                self.names.insert(member.property.name.to_string());
            }
            AssignmentTarget::PrivateFieldExpression(member)
                if matches!(member.object, Expression::ThisExpression(_)) =>
            {
                self.names.insert(format!("#{}", member.field.name));
            }
            AssignmentTarget::ComputedMemberExpression(member)
                if matches!(member.object, Expression::ThisExpression(_)) =>
            {
                match &member.expression {
                    Expression::StringLiteral(lit) => {
                        self.names.insert(lit.value.to_string());
                    }
                    Expression::NumericLiteral(lit) => {
                        self.names.insert(lit.value.to_string());
                    }
                    _ => {}
                }
            }
            _ => {}
        }
        walk::walk_assignment_expression(self, assignment);
    }
}

// `.d.ts`, `.d.mts`, `.d.cts` and `.d.<ext>.ts` (`component.d.html.ts`): every declaration in one
// is ambient, so a body-less member there has nothing to implement.
fn is_declaration_file_name(file_name: &str) -> bool {
    file_name.ends_with(".ts")
        && (file_name.contains(".d.")
            || file_name.ends_with(".d.mts")
            || file_name.ends_with(".d.cts"))
        || file_name.ends_with(".d.mts")
        || file_name.ends_with(".d.cts")
}
