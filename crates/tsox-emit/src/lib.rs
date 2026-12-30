// Problem: tsox only checks. Producing JavaScript needs the types stripped and the result
// printed with a source map, and none of that should wait for, or depend on, the checker: tsc
// itself emits a file whose types have errors unless `noEmitOnError` says otherwise.
// Picked: a separate crate that parses with Oxc, runs Oxc's transformer to strip types, and
// prints with Oxc's code generator. It reads the semantic model only for the two things that
// need type knowledge (import elision and `const enum` inlining, in `model_pass`); with no
// model it is a syntactic strip.
// Cost: whether to keep Oxc's transformer or write an own pass is still open (proposal, open
// decision 5); this crate keeps that choice behind `emit_js` so callers do not change.

use oxc_allocator::Allocator;
use oxc_ast::ast::Statement;
use oxc_ast::ast::{AccessorProperty, Decorator, Program};
use oxc_ast_visit::Visit;
use oxc_codegen::{Codegen, CodegenOptions, IndentChar};
use oxc_parser::Parser;
use oxc_semantic::SemanticBuilder;
use oxc_span::SourceType;
use oxc_transformer::{
    EnvOptions, HelperLoaderMode, JsxOptions, JsxRuntime, Module, TransformOptions, Transformer,
};
use thiserror::Error;
use tsox_model::SemanticModel;

#[derive(Clone, Debug, Default)]
pub struct EmitOptions {
    /// Produce a source map next to the code.
    pub source_map: bool,
    /// The module the file is, which names its enum members in the model. Without it the model's
    /// constant values cannot be looked up and `const enum` references are left alone.
    pub module: Option<tsox_base::keys::ModuleKey>,
    pub jsx: Jsx,
    pub format: ModuleFormat,
    /// The `target` option, lowercase. `None` keeps the newest syntax.
    pub target: Option<String>,
    /// `experimentalDecorators` and `emitDecoratorMetadata`.
    pub legacy_decorators: bool,
    pub decorator_metadata: bool,
    /// Class fields are assigned in the constructor, not defined: `useDefineForClassFields`
    /// false, which a `target` below ES2022 implies.
    pub assign_class_fields: bool,
}

/// What the `module` option asks of this file.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Hash)]
pub enum ModuleFormat {
    #[default]
    Esm,
    CommonJs,
    Amd,
    Umd,
}

/// What the `jsx` compiler option asks for.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Hash)]
pub enum Jsx {
    /// JSX is left in the output (`preserve`, `react-native`, or no option).
    #[default]
    Preserve,
    /// `React.createElement` calls (`react`).
    Classic,
    /// The `react/jsx-runtime` import (`react-jsx`, `react-jsxdev`).
    Automatic { development: bool },
}

fn transform_options(options: &EmitOptions) -> Result<TransformOptions, EmitError> {
    let mut transform = TransformOptions::default();
    if let Some(target) = options.target.as_deref().filter(|t| *t != "esnext") {
        if matches!(target, "es3" | "es5") {
            return Err(EmitError::Transform(format!(
                "target {target} is not supported; the oldest is es2015"
            )));
        }
        transform.env = EnvOptions::from_target(target).map_err(EmitError::Transform)?;
    }
    if options.format != ModuleFormat::Esm {
        // Lets the TypeScript transform print `export =` and `import x = require()`.
        transform.env.module = Module::CommonJS;
    }
    transform.helper_loader.mode = HelperLoaderMode::External;
    transform.decorator.legacy = options.legacy_decorators;
    transform.decorator.emit_decorator_metadata = options.decorator_metadata;
    if options.assign_class_fields {
        transform.assumptions.set_public_class_fields = true;
        transform.typescript.remove_class_fields_without_initializer = true;
    }
    match options.jsx {
        Jsx::Preserve => transform.jsx = JsxOptions::disable(),
        Jsx::Classic => transform.jsx.runtime = JsxRuntime::Classic,
        Jsx::Automatic { development } => {
            transform.jsx.runtime = JsxRuntime::Automatic;
            transform.jsx.development = development;
        }
    }
    Ok(transform)
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct EmitOutput {
    pub code: String,
    /// The source map as JSON, when asked for.
    pub map: Option<String>,
}

#[derive(Debug, Error)]
pub enum EmitError {
    #[error("the file could not be parsed: {0}")]
    Parse(String),
    #[error("the transform failed: {0}")]
    Transform(String),
    #[error("{0}")]
    Declaration(String),
}

// What a target below `esnext` needs rewritten and Oxc does not rewrite. Printing it as it
// stands would give a file that does not run, so the file is refused instead.
fn unlowered(program: &Program<'_>, legacy_decorators: bool) -> Result<(), EmitError> {
    #[derive(Default)]
    struct Found {
        decorator: bool,
        accessor: bool,
    }
    impl<'a> Visit<'a> for Found {
        fn visit_decorator(&mut self, _: &Decorator<'a>) {
            self.decorator = true;
        }
        fn visit_accessor_property(&mut self, _: &AccessorProperty<'a>) {
            self.accessor = true;
        }
    }
    let mut found = Found::default();
    found.visit_program(program);
    let what = if found.decorator && !legacy_decorators {
        "standard decorators"
    } else if found.accessor {
        "`accessor` properties"
    } else {
        return Ok(());
    };
    Err(EmitError::Transform(format!(
        "{what} can only be emitted for the esnext target"
    )))
}

/// Strips the types from one TypeScript file and prints JavaScript. `model` is what the checker
/// knows about the file; `None` means a purely syntactic strip.
pub fn emit_js(
    source: &str,
    file_name: &str,
    options: &EmitOptions,
    model: Option<&SemanticModel>,
) -> Result<EmitOutput, EmitError> {
    let allocator = Allocator::default();
    let source_type = SourceType::from_path(file_name)
        .unwrap_or_else(|_| SourceType::default().with_typescript(true));
    let parsed = Parser::new(&allocator, source, source_type).parse();
    if parsed.diagnostics.has_errors() {
        return Err(EmitError::Parse(
            parsed
                .diagnostics
                .errors()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join("; "),
        ));
    }
    let mut program = parsed.program;
    if options.target.as_deref() != Some("esnext") {
        unlowered(&program, options.legacy_decorators)?;
    }
    let module_syntax = program
        .body
        .iter()
        .any(|s| s.as_module_declaration().is_some());
    let assigns_exports = program
        .body
        .iter()
        .any(|s| matches!(s, Statement::TSExportAssignment(_)));
    if let Some(model) = model {
        model_pass::apply(&allocator, &mut program, model, options.module);
    }
    let scoping = SemanticBuilder::new()
        .with_enum_eval(true)
        .build(&program)
        .semantic
        .into_scoping();
    let path = std::path::Path::new(file_name);
    let transformed = Transformer::new(&allocator, path, &transform_options(options)?)
        .build_with_scoping(scoping, &mut program);
    if transformed.diagnostics.has_errors() {
        return Err(EmitError::Transform(
            transformed
                .diagnostics
                .errors()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join("; "),
        ));
    }
    let mut wrap = None;
    if options.format != ModuleFormat::Esm {
        let rewritten =
            module_format::to_commonjs(&allocator, &mut program, module_syntax, assigns_exports)
                .map_err(EmitError::Transform)?;
        if rewritten.module && options.format != ModuleFormat::CommonJs {
            wrap = Some(module_format::wrapper(
                options.format == ModuleFormat::Amd,
                &rewritten.specifiers,
                assigns_exports,
            ));
        }
    }
    let printed = Codegen::new()
        .with_options(CodegenOptions {
            source_map_path: options.source_map.then(|| path.to_path_buf()),
            ..layout()
        })
        .build(&program);
    let mut code = printed.code;
    let mut map = printed.map.map(|map| map.to_json_string());
    // Lines put ahead of the printed code, which the source map has to skip.
    let mut added = 0;
    let helpers = helpers::definitions(&code).map_err(EmitError::Transform)?;
    if !helpers.is_empty() {
        let at = if code.starts_with("\"use strict\";\n") {
            "\"use strict\";\n".len()
        } else {
            0
        };
        added += helpers.matches('\n').count();
        code.insert_str(at, &helpers);
    }
    if options.format != ModuleFormat::Esm {
        // Anything with no CommonJS form, such as a top-level `await`, fails here.
        let check = Allocator::default();
        let checked = Parser::new(&check, &code, SourceType::cjs().with_jsx(true)).parse();
        if checked.diagnostics.has_errors() {
            return Err(EmitError::Transform(
                "the file uses something CommonJS cannot express, such as top-level await".into(),
            ));
        }
    }
    if let Some((before, after)) = wrap {
        added += before.matches('\n').count();
        code = format!("{before}{code}{after}");
    }
    if added > 0 {
        map = map.map(|map| {
            map.replacen(
                "\"mappings\":\"",
                &format!("\"mappings\":\"{}", ";".repeat(added)),
                1,
            )
        });
    }
    Ok(EmitOutput { code, map })
}

mod declarations;
pub use declarations::{Declarations, emit_dts};
mod facts;
pub use facts::{ModuleFacts, module_facts};
mod helper_table;
mod helpers;
mod model_pass;
mod module_format;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn types_are_stripped_and_values_stay() {
        let out = emit_js(
            "interface P { x: number }\nconst n: number = 1;\nexport function f(p: P): number { return p.x + n; }\n",
            "a.ts",
            &EmitOptions::default(),
            None,
        )
        .unwrap();
        assert!(!out.code.contains("interface"), "{}", out.code);
        assert!(!out.code.contains(": number"), "{}", out.code);
        assert!(out.code.contains("function f(p)"), "{}", out.code);
        assert!(out.map.is_none());
    }

    #[test]
    fn a_source_map_is_produced_when_asked_for() {
        let out = emit_js(
            "export const a: string = 'x';\n",
            "b.ts",
            &EmitOptions {
                source_map: true,
                ..Default::default()
            },
            None,
        )
        .unwrap();
        assert!(out.map.is_some_and(|map| map.contains("mappings")));
    }

    fn module() -> tsox_base::keys::ModuleKey {
        tsox_base::keys::ModuleKey::builtin()
    }

    fn with_enum(values: &[(&str, &str, tsox_model::ConstValue)]) -> SemanticModel {
        let mut model = SemanticModel::default();
        for (e, m, v) in values {
            model
                .const_values
                .insert(tsox_model::enum_member_key(module(), e, m), v.clone());
        }
        model
    }

    #[test]
    fn a_const_enum_reference_is_replaced_by_its_value_and_the_declaration_goes() {
        use tsox_model::ConstValue;
        let model = with_enum(&[
            ("E", "A", ConstValue::number(0.0)),
            ("E", "B", ConstValue::number(-2.0)),
            ("E", "S", ConstValue::String("x".into())),
        ]);
        let out = emit_js(
            "const enum E { A, B = -2, S = 'x' }\nexport const v = [E.A, E.B, E['S']];\n",
            "c.ts",
            &EmitOptions {
                module: Some(module()),
                ..Default::default()
            },
            Some(&model),
        )
        .unwrap();
        assert!(!out.code.contains("E."), "{}", out.code);
        assert!(!out.code.contains("var E"), "{}", out.code);
        assert!(
            out.code.contains("-2") && out.code.contains("\"x\""),
            "{}",
            out.code
        );
    }

    #[test]
    fn an_exported_const_enum_keeps_its_declaration() {
        use tsox_model::ConstValue;
        let model = with_enum(&[("E", "A", ConstValue::number(0.0))]);
        let out = emit_js(
            "export const enum E { A }\nexport const v = E.A;\n",
            "d.ts.ts",
            &EmitOptions {
                module: Some(module()),
                ..Default::default()
            },
            Some(&model),
        )
        .unwrap();
        assert!(out.code.contains("E"), "{}", out.code);
        assert!(out.code.contains("v = 0"), "{}", out.code);
    }

    #[test]
    fn an_import_the_model_calls_type_only_is_dropped_and_a_bare_import_stays() {
        let mut model = SemanticModel::default();
        model.module_info.imports = vec![
            ("./types".into(), tsox_model::ImportUse::TypeOnly),
            ("./effect".into(), tsox_model::ImportUse::Value),
        ];
        let out = emit_js(
            "import { T } from './types';\nimport './effect';\nexport const n = 1;\n",
            "i.ts",
            &EmitOptions::default(),
            Some(&model),
        )
        .unwrap();
        assert!(!out.code.contains("./types"), "{}", out.code);
        assert!(out.code.contains("./effect"), "{}", out.code);
    }

    #[test]
    fn without_a_model_a_const_enum_is_left_to_the_transformer() {
        let out = emit_js(
            "const enum E { A }\nexport const v = E.A;\n",
            "n.ts",
            &EmitOptions::default(),
            None,
        )
        .unwrap();
        assert!(out.code.contains("E"), "{}", out.code);
    }
}

/// A source map as tsc writes one: its source named from where the map is, and not carried
/// inside it. `None` if the map does not read back.
pub fn relocate_map(map: &str, source: &str) -> Option<String> {
    let mut map = oxc_sourcemap::SourceMap::from_json_string(map).ok()?;
    map.set_sources([source]);
    map.set_source_contents(Vec::new());
    Some(map.to_json_string())
}

// tsc indents by four spaces.
pub(crate) fn layout() -> CodegenOptions {
    CodegenOptions {
        indent_char: IndentChar::Space,
        indent_width: 4,
        ..CodegenOptions::default()
    }
}
