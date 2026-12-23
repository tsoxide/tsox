//! Who may write while inferring, and who may reuse an answer.
//!
//! A trial (an overload candidate, a loop head pass) goes through `speculate`, which undoes
//! what it wrote. One function, `journaled`, says which parts of the context that is; it
//! names every field, so a new one does not compile until someone decides. Narrowing asks
//! `reread`, and the walk asks `take_early`, for a result already inferred, instead of
//! inferring it again.

use oxc_ast::ast::Expression;
use oxc_semantic::Scoping;
use oxc_span::GetSpan;

use super::context::CheckContext;
use super::infer_count::InferSite;
use super::journal::Trial;
use super::narrow::NarrowState;
use crate::arena::TypeId;
use crate::diagnostics::Diagnostic;

/// An inferred result: the type, the narrowing it was inferred under and, for a
/// declaration read ahead of the walk, what inferring it reported.
pub(super) struct Inferred {
    type_id: TypeId,
    narrow: NarrowState,
    report: Option<Vec<Diagnostic>>,
}

/// The marks of every journaled part, in the order `journaled` gives them.
pub(super) struct Mark(Vec<usize>);

impl CheckContext<'_, '_> {
    // What a trial can write and `speculate` undoes. The fields left out are named too:
    // they are either final whoever computed them, or restored by the scope that set them.
    fn journaled(&mut self) -> Vec<&mut dyn Trial> {
        let CheckContext {
            symbols,
            diagnostics,
            flow_reads,
            enum_values,
            enum_member_names,
            conditional_arms,
            return_reads,
            inferred_returns,
            function_returns,
            exported_function_types,
            constructor_access,
            abstract_classes,
            abstract_members,
            static_members,
            compared_names,
            tautology_compared_names,
            exhaustive_switches,
            indirect_call_sequences,
            expandos,
            var_annotations,
            destructured_groups,
            discriminant_aliases,
            method_guards,
            aliased_conditions,
            destructured_index,
            overload_signatures,
            implementation_signatures,
            type_predicates,
            export_effects,
            nesting_reported,
            #[cfg(feature = "insight-effects")]
            typed_calls,
            #[cfg(feature = "insight-effects")]
            call_results,
            #[cfg(feature = "insight-effects")]
            call_callees,
            #[cfg(feature = "insight-effects")]
            import_origins,
            // Final: interned values, caches that check their own validity, and results
            // of reading a declaration, which `settled` keeps.
            arena: _,
            namespace: _,
            relation_cache: _,
            lazy: _,
            importer: _,
            options_read: _,
            inferred: _,
            results: _,
            trials: _,
            // Set before the walk, from the file or the project.
            file_name: _,
            source_text: _,
            jsx_intrinsics_absent: _,
            options: _,
            flow: _,
            never_functions: _,
            writes: _,
            cancel: _,
            imports: _,
            imported_names: _,
            imported_function_symbols: _,
            class_instances: _,
            global_values: _,
            symbol_capabilities: _,
            type_only_value_names: _,
            // Restored by the scope that set them.
            narrow: _,
            current_return_type: _,
            current_return_async: _,
            current_class_instance: _,
            current_class_ids: _,
            in_constructor: _,
            in_export_declaration: _,
            loop_probe: _,
            operand_spans: _,
            compound_operator: _,
            bracket_access: _,
            implicit_this: _,
            next_function_has_no_this: _,
            check_pattern_defaults: _,
            call_return_context: _,
            contextual: _,
            const_context: _,
            jump_frames: _,
            pending_loop_label: _,
            ambient_depth: _,
            shadow: _,
            // Taken out around a trial, so a trial offers nothing to hover.
            probe: _,
            // Only move on.
            cancelled: _,
            statements_seen: _,
        } = self;
        #[allow(unused_mut)]
        let mut parts: Vec<&mut dyn Trial> = vec![
            symbols,
            diagnostics,
            flow_reads,
            enum_values,
            enum_member_names,
            conditional_arms,
            return_reads,
            inferred_returns,
            function_returns,
            exported_function_types,
            constructor_access,
            abstract_classes,
            abstract_members,
            static_members,
            compared_names,
            tautology_compared_names,
            exhaustive_switches,
            indirect_call_sequences,
            expandos,
            var_annotations,
            destructured_groups,
            discriminant_aliases,
            method_guards,
            aliased_conditions,
            destructured_index,
            overload_signatures,
            implementation_signatures,
            type_predicates,
            export_effects,
            nesting_reported,
        ];
        #[cfg(feature = "insight-effects")]
        {
            parts.push(typed_calls);
            parts.push(call_results);
            parts.push(call_callees);
            parts.push(import_origins);
        }
        parts
    }

    pub(super) fn begin_trial(&mut self) -> Mark {
        Mark(
            self.journaled()
                .into_iter()
                .map(|part| part.begin())
                .collect(),
        )
    }

    pub(super) fn roll_back(&mut self, mark: Mark) {
        for (part, at) in self.journaled().into_iter().zip(mark.0) {
            part.roll_back(at);
        }
    }

    // Keeps what was written, and says whether anything but diagnostics was.
    fn commit(&mut self, mark: Mark) -> bool {
        let mut wrote = false;
        for (index, (part, at)) in self.journaled().into_iter().zip(mark.0).enumerate() {
            // `diagnostics` is second in the list above.
            wrote |= index != 1 && part.wrote_since(at);
            part.commit(at);
        }
        wrote
    }

    /// Runs a trial. Everything it wrote to the parts `journaled` names, and its hover
    /// offers, are undone when it returns; only the value it returns survives.
    pub(super) fn speculate<R>(&mut self, site: InferSite, work: impl FnOnce(&mut Self) -> R) -> R {
        let mark = self.begin_trial();
        let probe = self.probe.take();
        self.trials += 1;
        let result = self.during(site, work);
        self.trials -= 1;
        self.probe = probe;
        self.roll_back(mark);
        result
    }

    /// Runs work whose answers are final even inside a trial: reading a declaration ahead
    /// of the walk is not repeated because a trial asked first.
    pub(super) fn settled<R>(&mut self, work: impl FnOnce(&mut Self) -> R) -> R {
        let suspended = self.symbols.suspend_trials();
        let result = self.during(InferSite::ReadAhead, work);
        self.symbols.resume_trials(suspended);
        result
    }

    /// Whether what is inferred now may be handed to a later reader.
    pub(super) fn keeps_results(&self) -> bool {
        self.trials == 0 && !self.loop_probe
    }

    // Nothing around the expression that could change what inferring it reports.
    fn plain_surroundings(&self) -> bool {
        self.contextual.is_none()
            && !self.const_context
            && self.current_class_instance.is_none()
            && self.current_class_ids.is_empty()
            && self.ambient_depth == 0
            && !self.in_constructor
            && !self.implicit_this
    }

    pub(super) fn keep_result(&mut self, at: (u32, u32), type_id: TypeId, narrow: NarrowState) {
        self.results.insert(
            at,
            Inferred {
                type_id,
                narrow,
                report: None,
            },
        );
    }

    /// Infers an initializer ahead of the walk. When that wrote nothing but diagnostics,
    /// the walk can take the result: the type and the diagnostics, reported then.
    pub(super) fn infer_early(&mut self, expr: &Expression, scoping: &Scoping) -> TypeId {
        let keep = self.keeps_results() && self.plain_surroundings();
        let reported = self.diagnostics.len();
        let narrow = self.narrow.clone();
        let mark = self.begin_trial();
        let type_id =
            self.settled(|ctx| super::expressions::infer_expression_type(expr, scoping, ctx));
        let report = self.diagnostics[reported..].to_vec();
        let wrote = self.commit(mark);
        if keep && !wrote {
            let span = expr.span();
            self.results.insert(
                (span.start, span.end),
                Inferred {
                    type_id,
                    narrow,
                    report: Some(report),
                },
            );
        }
        type_id
    }

    /// The result of `infer_early`, taken once, with its diagnostics reported now.
    pub(super) fn take_early(&mut self, at: (u32, u32)) -> Option<TypeId> {
        if !(self.keeps_results() && self.plain_surroundings()) {
            return None;
        }
        let held = self.results.get(&at)?;
        if held.report.is_none() || !held.narrow.same_as(&self.narrow) {
            return None;
        }
        let held = self.results.remove(&at)?;
        self.diagnostics.extend(held.report.into_iter().flatten());
        Some(held.type_id)
    }

    /// The type of an expression the walk has already inferred under this narrowing, or a
    /// fresh inference. A fresh one here reports nothing of its own: the caller drops it.
    pub(super) fn reread(&mut self, expr: &Expression, scoping: &Scoping) -> TypeId {
        let span = expr.span();
        if let Some(held) = self.results.get(&(span.start, span.end))
            && held.report.is_none()
            && held.narrow.same_as(&self.narrow)
        {
            return held.type_id;
        }
        self.during(InferSite::Narrowing, |ctx| {
            super::expressions::infer_expression_type(expr, scoping, ctx)
        })
    }
}

#[cfg(test)]
mod tests {
    use crate::arena::TypeArena;
    use crate::bridge::{FileEnv, check_file};
    use crate::types::FileId;

    fn errors(source: &str) -> usize {
        let mut arena = TypeArena::default();
        check_file(
            source,
            "a.ts",
            FileId::new(0),
            &mut arena,
            FileEnv::default(),
        )
        .unwrap()
        .unwrap()
        .0
        .len()
    }

    #[test]
    fn a_reused_read_does_not_outlive_the_narrowing_it_was_made_under() {
        let narrowed = "declare const o: { a: string | null; f(): string | number };\n\
            if (o.a !== null && o.a !== '') { const s: string = o.a; }\n\
            if (typeof o.a === 'string') { const s: string = o.a; }\n";
        assert_eq!(errors(narrowed), 0);
        let after = "declare const o: { a: string | null };\n\
            if (o.a !== null) { const s: string = o.a; }\n\
            const t: string = o.a;\n";
        assert_eq!(errors(after), 1);
    }
}
