mod accessibility;
mod ambient_checks;
mod bigint_checks;
mod class_implements;
mod class_index;
mod comment_directives;
mod context;
mod declare;
mod decorators;
mod duplicate_members;
mod duplicates;
mod expando;
#[cfg(feature = "insight-effects")]
pub mod experiments;
mod exports;
mod expressions;
pub mod flow;
pub mod flow_walk;
mod implicit_any;
mod imports;
mod infer_count;
#[cfg(feature = "inspect-analysis")]
pub mod item_tree;
mod journal;
pub(crate) mod lazy;
mod lib_declarations;
mod model;
mod narrow;
mod octal_escapes;
mod overload_compat;
mod parameter_properties;
mod parse;
mod passes;
mod probe;
pub mod reachability;
mod speculate;
mod statements;
mod strict_mode_names;
mod syntax_errors;
mod syntax_repair;
mod tuple_grammar;
mod unreachable_code;
mod unresolved_names;
mod use_before_declaration;

use oxc_allocator::Allocator;
use oxc_ast::ast::Program;
use oxc_semantic::{Scoping, Semantic};

use crate::arena::{TypeArena, TypeArenaStats};
use crate::diagnostics::Diagnostic;
use crate::error::CheckerError;
use crate::keys::ModuleKey;
use crate::namespace::NamespaceStats;
use crate::portable::ImportSource;
use crate::semantic::queries::QueryStats;
use crate::types::FileId;
use crate::unit::CancelToken;
use context::CheckContext;
pub use exports::ExportTable;
pub use exports::IncompleteReason;
pub use infer_count::{InferSite, count_inferences, inference_counts, memo_counts};
pub use probe::{ProbeRequest, ProbeState, TypeAtOffset, TypeTable};

pub(crate) use parse::analyze;
pub use parse::parse;

pub fn parse_and_bind_only(source: &str, file_name: &str) -> Result<(), CheckerError> {
    let allocator = Allocator::default();
    let program = parse(&allocator, source, file_name)?;
    let _semantic = parse::analyze(&program);
    Ok(())
}

/// Sizes and cache counters from one check, for benchmarks and regression reports.
pub struct CheckMetrics {
    pub arena: TypeArenaStats,
    pub queries: QueryStats,
    pub namespace: NamespaceStats,
    #[cfg(feature = "insight-effects")]
    /// Experiment: discarded calls read from the checked types (`insight-effects` feature).
    pub typed_calls: Vec<experiments::typed::TypedCall>,
    #[cfg(feature = "insight-effects")]
    /// Experiment: for each value import, the local name's position and the exporting declarations.
    pub import_origins: Vec<(u32, Vec<crate::keys::DeclKey>)>,
    /// The effect record of each named function, by its name. Empty unless the effect layer ran.
    pub export_effects: Vec<(String, tsox_types::portable::ExportEffects)>,
}

// The whole checking pipeline for one file, in the phases LLD 4.3 gives a unit: declare
// resolves every top-level signature first, so a function can call another declared
// later in the same file, then bodies walks statement and expression bodies against
// those already-resolved signatures, then publish turns what the passes collected into
// the ordered diagnostic list. The shapes phase has no pass of its own yet, because
// declare resolves signatures eagerly; it splits out when expansion becomes lazy.
//
// The arena is borrowed, not created here, so a CheckSession can keep one allocation
// across successive versions of a file. It is cleared first, so nothing from the
// previous check (types, names, intern entries) is visible to this one, and handed
// back at the end with the retained capacity.
pub fn check_program_with_state(
    source: &str,
    file_name: &str,
    file_id: FileId,
    arena: &mut TypeArena,
) -> Result<(Vec<Diagnostic>, CheckMetrics), CheckerError> {
    match check_file(source, file_name, file_id, arena, FileEnv::default())? {
        Some((diagnostics, metrics, _exports)) => Ok((diagnostics, metrics)),
        None => unreachable!("a check without a cancel token is never cancelled"),
    }
}

// What a check reads besides the source: all optional, and `Default` is a one-file check with no
// project around it, no cancel token and the checker's default options.
#[derive(Default)]
pub struct FileEnv<'a> {
    pub cancel: Option<&'a CancelToken>,
    pub module: Option<ModuleKey>,
    pub imports: Option<&'a dyn ImportSource>,
    pub options: crate::check_options::CheckOptions,
    // Skip `bodies_phase`: the diagnostics-only pass (see `UnitContext::skip_bodies`).
    pub skip_bodies: bool,
    // A question about the type at an offset, answered as the unit is checked (probe.rs).
    pub probe: Option<&'a ProbeRequest>,
}

pub type Checked = (Vec<Diagnostic>, CheckMetrics, ExportTable);

// The same check under an optional cancel token. A cancelled check returns None: it has
// no diagnostics to report, because the ones found before the stop are a prefix of the
// file's and would pass for the whole list. The arena goes back to the caller either
// way.
pub fn check_file(
    source: &str,
    file_name: &str,
    file_id: FileId,
    arena: &mut TypeArena,
    env: FileEnv<'_>,
) -> Result<Option<Checked>, CheckerError> {
    let FileEnv {
        cancel,
        module,
        imports,
        options,
        skip_bodies,
        probe,
    } = env;
    arena.clear();
    // The flow settings come from this file's options, so a thread that checks many files never
    // runs one file with another's settings.
    flow_walk::configure_for_current_thread(options.flow);
    // A cut recorded by an earlier unit on this thread is not this unit's.
    crate::stack_guard::take_cut();
    if cancel.is_some_and(CancelToken::is_cancelled) {
        return Ok(None);
    }

    let allocator = Allocator::default();
    let parsed = parse::parse_with_syntax_errors(&allocator, source, file_name)?;
    let (program, syntax_errors, gave_up, offsets) = (
        parsed.program,
        parsed.syntax,
        parsed.gave_up,
        parsed.offsets,
    );
    // semantic is kept for the whole check on purpose: it owns the Scoping borrowed
    // here, and it is where the control flow graph lives once flow analysis reads
    // it. Keeping only the Scoping would drop the graph along with the rest.
    let semantic = parse::analyze(&program);

    let reusable_arena = std::mem::take(arena);
    let mut ctx = CheckContext::with_arena_and_file_id(file_name, file_id, reusable_arena);
    ctx.source_text = source;
    ctx.namespace.signatures_enabled =
        !std::path::Path::new(file_name).starts_with(tsox_base::standard_lib::library_directory());
    ctx.cancel = cancel.cloned();
    ctx.imports = imports;
    ctx.options = options;
    let nullish = !ctx.option(crate::check_options::OptionField::StrictNullChecks);
    ctx.arena.set_nullish_everywhere(nullish);
    let bivariant = !ctx.option(crate::check_options::OptionField::StrictFunctionTypes);
    ctx.arena.set_bivariant_functions(bivariant);
    ctx.probe = probe.map(ProbeState::new);

    declare_phase(&program, semantic.scoping(), &mut ctx);
    // The pass is left out only when asked for and only when nothing in the file can need it.
    if !(skip_bodies && !declarations_need_the_pass(&semantic)) {
        bodies_phase(&program, &semantic, &mut ctx);
    }
    // Effects layer (`CheckOptions::effects`): reads the checked types of discarded calls and reports each
    // function's v1 call effects. It only adds warnings; with the switch off it does nothing.
    #[cfg(feature = "insight-effects")]
    if experiments::effects_on(&ctx) {
        let calls = experiments::typed::observe(
            &program,
            semantic.scoping(),
            &ctx.symbols,
            &ctx.arena,
            &ctx.type_predicates,
            &ctx.call_results,
            source,
        );
        experiments::layer::report(&mut ctx, &program, semantic.scoping(), source, &calls);
        ctx.typed_calls = calls;
    }
    // The guard in the namespace has no diagnostics of its own to write to, so it left a
    // flag. The position is the start of the file, since a cut chain has no one place.
    if ctx.namespace.take_depth_cut() | crate::stack_guard::take_cut() {
        ctx.nesting_too_deep(oxc_span::Span::new(0, 0));
    }
    if ctx.cancelled {
        *arena = ctx.arena;
        return Ok(None);
    }
    // The question about an offset is answered here, with the arena still holding the types.
    if let (Some(request), Some(state)) = (probe, ctx.probe.take()) {
        state.finish(request, &semantic, &ctx.symbols, &ctx.arena);
    }
    // Read the exports out before publish and before the arena goes back: they are
    // copied out of it, and it is cleared as soon as the unit ends. A check with no
    // module key has no identity to give a declaration, so it exports nothing.
    let mut exports = match module {
        Some(module) => exports::collect_exports(&program, semantic.scoping(), &mut ctx, module),
        None => ExportTable::default(),
    };
    if gave_up {
        exports.mark(IncompleteReason::SyntaxErrorNoTree);
    }
    exports.import_uses = model::import_uses(&program, semantic.scoping());
    exports.node_types = model::node_types(&exports.decls);
    exports.node_symbols = model::node_symbols(&semantic, &program, &exports.decls);
    exports.enum_typed = model::enum_typed(semantic.scoping(), &ctx.symbols, &ctx.arena);
    exports.enum_typed.extend(model::returned_types(
        ctx.function_returns
            .iter()
            .filter(|(_, info)| info.declared.is_none())
            .filter_map(|(key, info)| Some((key, info.returned.as_deref()?)))
            .chain(
                ctx.method_returns
                    .iter()
                    .map(|(key, all)| (key, all.as_slice())),
            ),
        &ctx.arena,
    ));
    if let Some(module) = module {
        exports.const_values = ctx
            .enum_values
            .iter()
            .map(|(e, m, v)| (tsox_model::enum_member_key(module, e, m), v.clone()))
            .collect();
    }
    // Exported functions whose return type is inferred from imported functions: the project
    // looks for a circle among them, which no one file can see. A function that is not
    // exported cannot be the way back into this file, so it is not a node of such a circle.
    exports.return_reads = ctx
        .return_reads
        .cross_file()
        .into_iter()
        .filter_map(|(_, name, span, callees, reported_locally)| {
            let owner = exports
                .decls
                .iter()
                .find(|decl| decl.kind == crate::keys::DeclKind::Function && *decl.name == *name)?
                .key;
            Some(crate::unit::ReturnRead {
                owner,
                name,
                start: span.start,
                end: span.end,
                callees,
                reported_locally,
            })
        })
        .collect();
    let (mut diagnostics, metrics) = publish(&mut ctx);
    // Legacy octal numeric literals (TS1121) and octal/invalid string escapes
    // (TS1487/TS1488): oxc accepts them, so this scan is the only place they are
    // raised. Spans are in the parsed source's space, so the offset mapping below
    // and the `// @ts-` directives applied after it cover them too.
    diagnostics.extend(octal_escapes::scan(source, &program, file_name));
    // A repaired copy of the source was checked: its offsets go back to the original's.
    if let Some(map) = &offsets {
        for diagnostic in &mut diagnostics {
            diagnostic.start = map.to_original(diagnostic.start, false);
            diagnostic.end = map.to_original(diagnostic.end, true);
        }
    }

    comment_directives::apply(&program, source, offsets.as_ref(), &mut diagnostics);

    // As in tsc, a file that does not parse gets no reserved-word or missing-global-type errors.
    if !syntax_errors.is_empty() {
        diagnostics.retain(|diagnostic| {
            !matches!(
                diagnostic.code.tsc_code(),
                Some(1212 | 1213 | 1214 | 1215 | 1359 | 2318)
            )
        });
    }

    // The parser's syntax errors come first, at the original source's offsets (the repairs
    // already put them there, so they skip the mapping above).
    diagnostics.splice(
        0..0,
        syntax_errors.into_iter().map(|found| Diagnostic {
            severity: tsox_base::diagnostics::Severity::Error,
            code: found.message.code,
            message: found.message.text,
            file_name: file_name.to_string(),
            start: found.span.start,
            end: found.span.end,
        }),
    );

    // The passes here run in their own order.
    tsox_base::diagnostics::sort_and_dedupe(&mut diagnostics);

    *arena = ctx.arena;
    exports.options_read = ctx.options_read.get();
    Ok(Some((diagnostics, metrics, exports)))
}

// Whether the file has a construct whose result could come from the pass that checks
// expressions, which a declaration file leaves out when asked to (`UnitContext::skip_bodies`).
// The one known case is the type of an ambient variable with an initializer and no
// annotation (`declare const answer = 42`), which is inferred there and read from there when
// the file's exports are collected. Anything else that holds an expression is treated the
// same way, as a precaution: initializers of variables, class properties and enum members,
// `export default` of an expression, `export =` of anything but a name, and a base class
// that is not a plain (possibly dotted) name. A declaration file made of types and
// signatures has none of these, and is nearly all of every dependency's text.
fn declarations_need_the_pass(semantic: &Semantic<'_>) -> bool {
    use oxc_ast::AstKind;
    use oxc_ast::ast::{ExportDefaultDeclarationKind, Expression};

    fn plain_name(expression: &Expression<'_>) -> bool {
        match expression {
            Expression::Identifier(_) => true,
            Expression::StaticMemberExpression(member) => plain_name(&member.object),
            _ => false,
        }
    }

    semantic.nodes().iter().any(|node| match node.kind() {
        AstKind::VariableDeclarator(declarator) => declarator.init.is_some(),
        AstKind::PropertyDefinition(property) => property.value.is_some(),
        AstKind::AccessorProperty(property) => property.value.is_some(),
        AstKind::TSEnumMember(member) => member.initializer.is_some(),
        AstKind::TSExportAssignment(assignment) => {
            !matches!(assignment.expression, Expression::Identifier(_))
        }
        AstKind::ExportDefaultDeclaration(export) => !matches!(
            export.declaration,
            ExportDefaultDeclarationKind::FunctionDeclaration(_)
                | ExportDefaultDeclarationKind::ClassDeclaration(_)
                | ExportDefaultDeclarationKind::TSInterfaceDeclaration(_)
        ),
        AstKind::Class(class) => class
            .heritage
            .as_ref()
            .is_some_and(|base| !plain_name(&base.expression)),
        _ => false,
    })
}

fn declare_phase<'ast>(
    program: &'ast Program<'ast>,
    scoping: &Scoping,
    ctx: &mut CheckContext<'ast, '_>,
) {
    // Imports first: a local declaration, a signature or an annotation may name any of
    // them, and the declare pass resolves in source order only within itself.
    imports::bind_imports(program, scoping, ctx);
    accessibility::record_constructor_access(&program.body, ctx);
    declare::declare_top_level(program, ctx);
}

fn bodies_phase<'ast>(
    program: &'ast Program<'ast>,
    semantic: &Semantic<'ast>,
    ctx: &mut CheckContext<'ast, '_>,
) {
    let scoping = semantic.scoping();
    unreachable_code::analyze_flow(program, scoping, ctx);
    // Declaration files hold nothing a read could be narrowed in.
    ctx.flow_walk = if ctx.file_name.ends_with(".d.ts")
        || ctx.file_name.ends_with(".d.mts")
        || ctx.file_name.ends_with(".d.cts")
    {
        None
    } else {
        flow_walk::FlowWalk::new(program, semantic).map(Box::new)
    };
    narrow::collect_method_guards(program, ctx);
    narrow::collect_inferred_guards(program, scoping, ctx);
    ctx.lazy.collect(program);
    statements::check_top_level(program, scoping, ctx);
    if let Some(flow_walk) = ctx.flow_walk.take() {
        flow_walk.finish();
    }
    if ctx.cancelled {
        return;
    }
    passes::run_passes(program, scoping, ctx);
}

// Turns what the passes left in the namespace into diagnostics and returns the file's
// diagnostics in order, with the metrics of the check that made them.
// Whether a type argument's violation is reported: see the loop above.
fn type_argument_is_judged(ctx: &CheckContext<'_, '_>, actual: crate::arena::TypeId) -> bool {
    use crate::types::Type;
    // An alias that names itself through arrays (`type T<X> = T<X>[]`) makes a cycle of
    // arrays. Each step is followed once; a repeat is not judged, so nothing is reported.
    let mut visited: Vec<crate::arena::TypeId> = Vec::new();
    let mut current = actual;
    loop {
        if visited.contains(&current) {
            return false;
        }
        visited.push(current);
        match ctx.arena.get(current) {
            Type::Conditional(_)
            | Type::Mapped(_)
            | Type::IndexedAccess(..)
            | Type::Error
            | Type::Keyof(_)
            | Type::Variadic(_) => return false,
            // An application that reads as a bare parameter (`ReturnType<typeof f>` left at its
            // `infer R`) was not decided, so there is no argument to judge.
            Type::GenericParameter(..) if ctx.arena.app_parts(current).is_some() => return false,
            Type::GenericParameter(id, _, _) => {
                return *id != crate::types::polymorphic_this_id()
                    && !ctx.namespace.is_infer_type_param(*id);
            }
            Type::Array(element) => current = *element,
            _ => return !crate::semantic::GenericSolver::contains_type_param(&ctx.arena, current),
        }
    }
}

fn publish(ctx: &mut CheckContext<'_, '_>) -> (Vec<Diagnostic>, CheckMetrics) {
    for issue in ctx.namespace.take_interface_property_issues() {
        if issue.modifier_mismatch {
            let message =
                crate::diagnostic_messages::messages::property_declarations_must_have_identical_modifiers(
                    &issue.name,
                );
            ctx.error(message, issue.span);
            if let Some(related_span) = issue.related_span {
                let message =
                    crate::diagnostic_messages::messages::property_declarations_must_have_identical_modifiers(
                        &issue.name,
                    );
                ctx.error(message, related_span);
            }
        } else {
            ctx.error(
                crate::diagnostic_messages::messages::subsequent_property_declaration_must_match(
                    &ctx.arena,
                    &issue.name,
                    issue.existing,
                    issue.incoming,
                ),
                issue.span,
            );
        }
    }

    for (span, message) in ctx.namespace.take_tuple_index_issues() {
        ctx.error(
            crate::diagnostic_messages::messages::tuple_index_out_of_range(message),
            span,
        );
    }

    for span in ctx.namespace.take_too_complex() {
        ctx.error(
            crate::diagnostic_messages::messages::expression_too_complex(),
            span,
        );
    }

    // The declaration pass may have reported a parameter already. The starts it reported are
    // collected once, so each parameter is one set lookup, not a scan of every diagnostic.
    let implicit_any_params = ctx.namespace.take_implicit_any_params();
    if !implicit_any_params.is_empty() {
        let mut reported: std::collections::HashSet<_> = ctx
            .diagnostics
            .iter()
            .filter(|d| d.code == crate::diagnostic_codes::DiagnosticCode::ImplicitAnyParameter)
            .map(|d| d.start)
            .collect();
        for (name, span) in implicit_any_params {
            if !reported.insert(span.start) {
                continue;
            }
            ctx.error(
                crate::diagnostic_messages::messages::parameter_implicitly_any(&name),
                span,
            );
        }
    }

    for (name, span) in ctx.namespace.take_unresolved_constraints() {
        ctx.warning(
            crate::diagnostic_messages::messages::unresolvable_type_parameter_constraint(&name),
            span,
        );
    }

    for issue in ctx.namespace.take_type_argument_issues() {
        let name = issue.name.as_str();
        // A JavaScript file may leave a generic untyped (`class W extends WeakSet {}`); tsc
        // types it from the defaults, not as an error. A wrong non-zero count is still reported.
        if issue.given == 0 && declare::is_javascript_file(ctx.file_name) {
            continue;
        }
        if issue.expected == 0 {
            ctx.error(
                crate::diagnostic_messages::messages::type_is_not_generic(name),
                issue.span,
            );
        } else {
            // Includes a bare `Box` for `Box<T>` (given == 0), which tsc also
            // reports as a missing type argument.
            // tsc prints the generic with its parameter list: `Box<T>`, `Pair<A, B>`.
            let display_name = match ctx.namespace.declared_type_param_decl(name) {
                Some(decl) => {
                    let params: Vec<&str> =
                        decl.params.iter().map(|p| p.name.name.as_str()).collect();
                    format!("{name}<{}>", params.join(", "))
                }
                None => match ctx.namespace.imported_generic(name) {
                    Some(imported) => {
                        let params: Vec<&str> =
                            imported.params.iter().map(|p| p.name.as_str()).collect();
                        format!("{name}<{}>", params.join(", "))
                    }
                    None => ctx
                        .namespace
                        .unmodelled_generic_display(name)
                        .unwrap_or_else(|| name.to_string()),
                },
            };
            ctx.error(
                crate::diagnostic_messages::messages::type_argument_count_mismatch(
                    &display_name,
                    issue.required,
                    issue.expected,
                ),
                issue.span,
            );
        }
    }

    for (_, actual, constraint, span) in ctx.namespace.take_constraint_violations() {
        // A type argument that is still generic in a way this checker cannot read (a
        // conditional, mapped or indexed type, an `infer` parameter, `this`) or that failed to
        // resolve is not judged: tsc defers those to the instantiation. A declared type
        // parameter, or an array of one, is: it stands for the unknown type its own bound allows,
        // so `Box<V>` for an unconstrained `V` does not satisfy `T extends string`.
        if !type_argument_is_judged(ctx, actual) {
            continue;
        }
        ctx.error(
            crate::diagnostic_messages::messages::type_argument_constraint_violation(
                &ctx.arena, actual, constraint,
            ),
            span,
        );
    }

    let metrics = CheckMetrics {
        arena: ctx.arena.stats(),
        queries: ctx.relation_cache.stats(),
        namespace: ctx.namespace.stats(),
        #[cfg(feature = "insight-effects")]
        typed_calls: std::mem::take(&mut ctx.typed_calls),
        #[cfg(feature = "insight-effects")]
        import_origins: std::mem::take(&mut ctx.import_origins),
        export_effects: std::mem::take(&mut ctx.export_effects),
    };
    tracing::info!(
        diagnostic_count = ctx.diagnostics.len(),
        arena_types = metrics.arena.type_count,
        relation_hits = metrics.queries.relation_hits,
        relation_misses = metrics.queries.relation_misses,
        generic_instantiations = metrics.namespace.instantiations,
        "check complete"
    );

    // Checking is not in source order: declarations are resolved ahead of bodies.
    let mut diagnostics = std::mem::take(&mut ctx.diagnostics);
    tsox_base::diagnostics::sort_and_dedupe(&mut diagnostics);
    (diagnostics, metrics)
}

// The one-shot entry point, for callers that check a file once and do not need to
// keep state: it owns a throwaway arena, so no FileId or arena handling leaks into
// their code.
#[tracing::instrument(skip_all, fields(file_name))]
pub fn check_program(source: &str, file_name: &str) -> Result<Vec<Diagnostic>, CheckerError> {
    check_program_with_options(
        source,
        file_name,
        crate::check_options::CheckOptions::default(),
    )
}

// The one-shot entry under explicit compiler options. `check_program` is this with the
// historical default options, kept so existing callers do not change behavior.
#[tracing::instrument(skip_all, fields(file_name))]
pub fn check_program_with_options(
    source: &str,
    file_name: &str,
    options: crate::check_options::CheckOptions,
) -> Result<Vec<Diagnostic>, CheckerError> {
    let run = || {
        let mut arena = TypeArena::new();
        let env = FileEnv {
            options,
            ..FileEnv::default()
        };
        match check_file(source, file_name, FileId::ROOT, &mut arena, env)? {
            Some((diagnostics, _metrics, _exports)) => Ok(diagnostics),
            None => unreachable!("a check without a cancel token is never cancelled"),
        }
    };
    // A caller's own thread (a test thread has 2 MB, a WASM instance about 1 MB) is not a stack
    // the checker's recursion was sized for. The one-shot entry owns its arena, so it can run
    // on a big, guarded stack of its own; a thread that is already guarded is used as it is.
    if crate::stack_guard::armed() {
        run()
    } else {
        crate::stack_guard::on_big_stack(run)
    }
}
