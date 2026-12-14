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
    let receiver_kinds: std::collections::HashMap<oxc_semantic::SymbolId, &'static str> = scoping
        .symbol_ids()
        .filter_map(|symbol| {
            let type_id = ctx.symbols.get(symbol)?;
            let kind = match ctx.arena.get(type_id) {
                crate::types::Type::Array(_) => "Array",
                crate::types::Type::String => "String",
                _ => match ctx.arena.app_parts(type_id) {
                    Some(("Map", _)) => "Map",
                    Some(("Set", _)) => "Set",
                    _ => return None,
                },
            };
            Some((symbol, kind))
        })
        .collect();
    for summary in effects::function_summaries_with_promises(
        source,
        program,
        scoping,
        &promises,
        &receiver_kinds,
    ) {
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
    fn a_method_call_on_a_typed_receiver_is_classified_from_its_type() {
        // `lines.join` is a method of the array type the checker knows `lines` has, so it is
        // classified. The only other call, `console.log`, is known. Nothing is left unclassified,
        // so the verdict is effectful, not unknown.
        enable_for_current_thread(true);
        let found = codes(
            "export function f(lines: string[]): void {\n  console.log(lines.join(\",\"));\n}\n",
        );
        enable_for_current_thread(false);
        assert_eq!(found.len(), 1, "{found:?}");
        assert!(found[0].contains("is effectful"), "{found:?}");
        assert!(found[0].contains("0 call(s) not classified"), "{found:?}");
    }

    fn verdict_of(source: &str) -> Vec<String> {
        enable_for_current_thread(true);
        let found = codes(source);
        enable_for_current_thread(false);
        found
    }

    #[test]
    fn a_method_call_on_a_string_is_classified_from_its_type() {
        // `s` is a string, and `trim` never calls back into user code. Nothing is unclassified.
        let found =
            verdict_of("export function f(s: string): void {\n  console.log(s.trim());\n}\n");
        assert_eq!(found.len(), 1, "{found:?}");
        assert!(found[0].contains("is effectful"), "{found:?}");
        assert!(found[0].contains("0 call(s) not classified"), "{found:?}");
    }

    #[test]
    fn a_method_call_on_a_map_is_classified_from_its_type() {
        // `get` on a Map reads the map and never calls back into user code.
        let found = verdict_of(
            "export function f(m: Map<string, number>): void {\n  console.log(m.get(\"a\"));\n}\n",
        );
        assert_eq!(found.len(), 1, "{found:?}");
        assert!(found[0].contains("is effectful"), "{found:?}");
        assert!(found[0].contains("0 call(s) not classified"), "{found:?}");
    }

    #[test]
    fn a_callback_method_passes_the_effect_of_its_callback() {
        // `map` calls its callback, which writes a file. The function is effectful for that reason.
        let found = verdict_of(
            "import { writeFileSync } from \"node:fs\";\nexport function f(xs: string[]): void {\n  xs.map((x) => writeFileSync(x, \"\"));\n}\n",
        );
        let for_f = found
            .iter()
            .find(|message| message.contains("'f'"))
            .unwrap_or_else(|| panic!("f has no warning: {found:?}"));
        assert!(for_f.contains("is effectful"), "{found:?}");
        assert!(for_f.contains("FileWrite"), "{found:?}");
    }
}
