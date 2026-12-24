//! The effects layer's reporter. For each function with a v1 call-effect finding it emits one
//! `TSR9301` warning, the same way the flow layer reports `TSR9201`. Nothing else changes.

use std::collections::HashSet;

use oxc_ast::ast::Program;
use oxc_semantic::Scoping;
use oxc_span::Span;

use super::effects::{self, Verdict};
use super::typed::TypedCall;
use crate::bridge::context::CheckContext;

/// Reports the v1 findings of each function in `program` as warnings on the function.
pub fn report(
    ctx: &mut CheckContext<'_, '_>,
    program: &Program<'_>,
    scoping: &Scoping,
    source: &str,
    calls: &[TypedCall],
) {
    // Only discarded calls count for a floating promise: `result_promise` is recorded for those.
    let promises: HashSet<u32> = calls
        .iter()
        .filter(|call| call.result_promise == Some(true))
        .map(|call| call.start)
        .collect();
    // A call takes a callback when a parameter of its resolved signature is a function type.
    // The checker decides this; the layer keeps no list of method names.
    let callback_calls: std::collections::HashSet<u32> = ctx
        .call_callees
        .iter()
        .filter(|(_, callee)| takes_callback(ctx.arena.get(*callee), ctx))
        .map(|(start, _)| *start)
        .collect();
    // The records of imported declarations, keyed by where each import's local name is declared.
    let mut import_records: std::collections::HashMap<u32, crate::portable::ExportEffects> =
        std::collections::HashMap::new();
    if let Some(imports) = ctx.imports {
        for (local, keys) in &ctx.import_origins {
            if let Some(record) = keys.iter().find_map(|key| imports.export_effects(*key)) {
                import_records.insert(*local, record);
            }
        }
    }
    let summaries = effects::function_summaries_with_promises(
        source,
        program,
        scoping,
        &promises,
        &callback_calls,
        &import_records,
    );
    // Each named function's record, for the files that import it. A name shared by two
    // declarations has no single record, so it is left out.
    let mut counts: std::collections::HashMap<&str, usize> = std::collections::HashMap::new();
    for summary in &summaries {
        *counts.entry(summary.name.as_str()).or_insert(0) += 1;
    }
    for summary in &summaries {
        if counts.get(summary.name.as_str()) == Some(&1) && !summary.name.starts_with('(') {
            ctx.export_effects
                .push((summary.name.clone(), effects::export_record(summary)));
        }
    }
    for summary in summaries.iter() {
        let findings: Vec<String> = summary
            .effects
            .iter()
            .copied()
            .filter(|effect| effects::is_v1_finding(*effect))
            .map(|effect| format!("{effect:?}"))
            .collect();
        if findings.is_empty() {
            continue;
        }
        let verdict = match summary.verdict {
            Verdict::Effectful => "effectful",
            Verdict::Unknown => "unknown",
            Verdict::NoKnownEffects => "no known effects",
        };
        let message = crate::diagnostic_messages::messages::effect_summary(
            &summary.name,
            verdict,
            &format!("v1 findings: {}", findings.join(", ")),
            summary.unknown_calls,
        );
        ctx.warning(message, Span::new(summary.start, summary.end));
    }
}

#[cfg(test)]
mod tests {
    use crate::arena::TypeArena;
    use crate::bridge::check_program_with_state;
    use crate::bridge::experiments::enable_for_current_thread;
    use crate::types::FileId;

    fn codes(source: &str) -> Vec<String> {
        let mut arena = TypeArena::new();
        let (diagnostics, _) =
            check_program_with_state(source, "t.ts", FileId::ROOT, &mut arena).expect("checks");
        diagnostics
            .iter()
            .filter(|d| d.code.to_string() == "TSR9301")
            .map(|d| d.message.clone())
            .collect()
    }

    #[test]
    fn the_layer_is_off_by_default() {
        enable_for_current_thread(false);
        assert!(
            codes("import fs from \"fs\";\nfunction read() { fs.readFileSync(\"a\"); }\n")
                .is_empty()
        );
    }

    #[test]
    fn the_layer_reports_a_function_with_a_v1_finding() {
        enable_for_current_thread(true);
        let found = codes("import fs from \"fs\";\nfunction read() { fs.readFileSync(\"a\"); }\n");
        enable_for_current_thread(false);
        assert_eq!(found.len(), 1);
        assert!(found[0].contains("'read'"), "{found:?}");
        assert!(found[0].contains("FileRead"), "{found:?}");
    }

    #[test]
    fn a_typed_receiver_method_call_is_not_classified_yet() {
        // The layer takes method behaviour from the checker's signatures, not from a name table.
        // Without a signature to read, the call is not classified, so the function is unknown.
        let found =
            verdict_of("export function f(s: string): void {\n  console.log(s.trim());\n}\n");
        assert_eq!(found.len(), 1, "{found:?}");
        assert!(found[0].contains("is unknown"), "{found:?}");
        assert!(found[0].contains("1 call(s) not classified"), "{found:?}");
    }

    fn verdict_of(source: &str) -> Vec<String> {
        enable_for_current_thread(true);
        let found = codes(source);
        enable_for_current_thread(false);
        found
    }

    #[test]
    fn a_method_call_the_checker_gives_no_signature_for_is_not_classified_yet() {
        // The layer takes method behaviour from the checker's signatures, not from a name table.
        // Without a signature to read, the call is not classified, so the function is unknown.
        let found =
            verdict_of("export function f(s: string): void {\n  console.log(s.trim());\n}\n");
        assert_eq!(found.len(), 1, "{found:?}");
        assert!(found[0].contains("is unknown"), "{found:?}");
        assert!(found[0].contains("1 call(s) not classified"), "{found:?}");
    }

    #[test]
    fn a_map_method_call_is_not_classified_yet() {
        // The layer takes method behaviour from the checker's signatures, not from a name table.
        // Without a signature to read, the call is not classified, so the function is unknown.
        let found = verdict_of(
            "export function f(m: Map<string, number>): void {\n  console.log(m.get(\"a\"));\n}\n",
        );
        assert_eq!(found.len(), 1, "{found:?}");
        assert!(found[0].contains("is unknown"), "{found:?}");
        assert!(found[0].contains("1 call(s) not classified"), "{found:?}");
    }

    #[test]
    fn a_callback_parameter_of_a_resolved_signature_passes_the_callbacks_effect() {
        // `each` is declared with a function-typed parameter, so the checker's signature says the
        // call takes a callback. The arrow passed to it writes a file, and that effect passes to
        // `f`. The call to `each` is not classified, so `f` is unknown, and the finding still shows.
        let found = verdict_of(
            "import { writeFileSync } from \"node:fs\";\ndeclare function each(items: string[], callback: (item: string) => void): void;\nexport function f(xs: string[]): void {\n  each(xs, (x) => writeFileSync(x, \"\"));\n}\n",
        );
        let for_f = found
            .iter()
            .find(|message| message.contains("'f'"))
            .unwrap_or_else(|| panic!("f has no warning: {found:?}"));
        assert!(for_f.contains("FileWrite"), "{found:?}");
        assert!(for_f.contains("is unknown"), "{found:?}");
    }

    struct Imports {
        record: crate::portable::ExportEffects,
    }

    impl crate::portable::DeclProvider for Imports {
        fn decl(
            &self,
            _key: crate::keys::DeclKey,
        ) -> Option<std::sync::Arc<crate::portable::PortableDecl>> {
            None
        }
    }

    impl crate::portable::ImportSource for Imports {
        fn export_keys(&self, specifier: &str, name: &str) -> Vec<crate::keys::DeclKey> {
            if specifier == "./a" && name == "f" {
                vec![crate::keys::DeclKey::builtin("f")]
            } else {
                Vec::new()
            }
        }

        fn export_effects(
            &self,
            key: crate::keys::DeclKey,
        ) -> Option<crate::portable::ExportEffects> {
            (key == crate::keys::DeclKey::builtin("f")).then(|| self.record.clone())
        }
    }

    fn verdict_with_import(record: crate::portable::ExportEffects) -> Vec<String> {
        let imports = Imports { record };
        let env = crate::bridge::FileEnv {
            imports: Some(&imports),
            ..crate::bridge::FileEnv::default()
        };
        crate::bridge::experiments::enable_for_current_thread(true);
        let mut arena = crate::arena::TypeArena::new();
        let checked = crate::bridge::check_file(
            "import { f } from \"./a\";\nexport function g(): void {\n  f();\n}\n",
            "t.ts",
            crate::types::FileId::ROOT,
            &mut arena,
            env,
        )
        .expect("checks")
        .expect("checked");
        crate::bridge::experiments::enable_for_current_thread(false);
        checked
            .0
            .iter()
            .filter(|d| d.code.to_string() == "TSR9301")
            .map(|d| d.message.clone())
            .collect()
    }

    #[test]
    fn a_call_to_an_imported_function_takes_the_record_of_its_declaration() {
        let found = verdict_with_import(crate::portable::ExportEffects {
            verdict: crate::portable::EffectVerdict::Effectful,
            effects: vec![crate::portable::EffectCode::FileWrite],
            unknown_calls: 0,
        });
        let for_g = found
            .iter()
            .find(|m| m.contains("'g'"))
            .unwrap_or_else(|| panic!("{found:?}"));
        assert!(for_g.contains("is effectful"), "{found:?}");
        assert!(for_g.contains("FileWrite"), "{found:?}");
        assert!(for_g.contains("0 call(s) not classified"), "{found:?}");
    }

    #[test]
    fn a_call_to_an_imported_function_with_unknown_calls_stays_unknown() {
        let found = verdict_with_import(crate::portable::ExportEffects {
            verdict: crate::portable::EffectVerdict::Unknown,
            effects: vec![crate::portable::EffectCode::FileWrite],
            unknown_calls: 1,
        });
        let for_g = found
            .iter()
            .find(|m| m.contains("'g'"))
            .unwrap_or_else(|| panic!("{found:?}"));
        assert!(for_g.contains("is unknown"), "{found:?}");
        assert!(for_g.contains("FileWrite"), "{found:?}");
        assert!(for_g.contains("1 call(s) not classified"), "{found:?}");
    }
}

/// Whether a callee's checked type has a function-typed parameter in one of its signatures.
fn takes_callback(
    callee: &crate::types::Type,
    ctx: &crate::bridge::context::CheckContext<'_, '_>,
) -> bool {
    let signature_takes_callback = |function: &crate::types::FunctionType| {
        function.params.iter().any(|parameter| {
            matches!(
                ctx.arena.get(parameter.type_id),
                crate::types::Type::Function(_)
            )
        })
    };
    match callee {
        crate::types::Type::Function(function) => signature_takes_callback(function),
        crate::types::Type::Intersection(parts) => parts.iter().any(|part| {
            matches!(ctx.arena.get(*part), crate::types::Type::Function(function) if signature_takes_callback(function))
        }),
        _ => false,
    }
}
