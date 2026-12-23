//! Who may write while inferring, and who may reuse an answer.
//!
//! A trial (an overload candidate) goes through `speculate`, which undoes what it wrote.
//! Narrowing asks `reread` for a type the walk has just inferred instead of inferring it
//! again.

use oxc_ast::ast::Expression;
use oxc_semantic::Scoping;
use oxc_span::GetSpan;

use super::context::CheckContext;
use super::infer_count::InferSite;
use super::narrow::NarrowState;
use crate::arena::TypeId;

/// What a member read or a call was inferred as, and the narrowing it was inferred under.
pub(super) struct Inferred {
    type_id: TypeId,
    narrow: NarrowState,
}

impl CheckContext<'_, '_> {
    /// Runs a trial. Its diagnostics, symbol types, conditional arms, flow reads and hover
    /// offers are undone when it returns; only the value it returns survives. Types it
    /// added to the arena stay, as they are values.
    pub(super) fn speculate<R>(&mut self, work: impl FnOnce(&mut Self) -> R) -> R {
        let reported = self.diagnostics.len();
        let flow_reads = self.flow_reads.len();
        let symbols = self.symbols.begin_trial();
        let arms = self.arm_journal.len();
        let probe = self.probe.take();
        self.trials += 1;
        let result = self.during(InferSite::Overload, work);
        self.trials -= 1;
        self.probe = probe;
        while self.arm_journal.len() > arms {
            if let Some((at, held)) = self.arm_journal.pop() {
                match held {
                    Some(held) => self.conditional_arms.insert(at, held),
                    None => self.conditional_arms.remove(&at),
                };
            }
        }
        self.symbols.roll_back(symbols);
        self.flow_reads.truncate(flow_reads);
        self.diagnostics.truncate(reported);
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

    pub(super) fn record_arms(&mut self, at: u32, arms: (TypeId, TypeId)) {
        let held = self.conditional_arms.insert(at, arms);
        if self.trials > 0 {
            self.arm_journal.push((at, held));
        }
    }

    /// Whether what is inferred now may be handed to a later reader.
    pub(super) fn keeps_results(&self) -> bool {
        self.trials == 0 && !self.loop_probe
    }

    pub(super) fn keep_result(&mut self, at: (u32, u32), type_id: TypeId, narrow: NarrowState) {
        self.results.insert(at, Inferred { type_id, narrow });
    }

    /// The type of an expression the walk has already inferred under this narrowing, or a
    /// fresh inference. A fresh one here reports nothing of its own: the caller drops it.
    pub(super) fn reread(&mut self, expr: &Expression, scoping: &Scoping) -> TypeId {
        if let Some(held) = self.results.get(&(expr.span().start, expr.span().end))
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
