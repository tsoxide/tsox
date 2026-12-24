//! Counting how often one expression is inferred, and what made it happen again.
//!
//! Step 1 of authoritative inference: before building a store for results, know which
//! place repeats most. Off unless asked for, and it changes nothing a check finds.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use crate::fxhash::FxHashMap;
use oxc_span::Span;

/// What the checker is doing when it infers.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum InferSite {
    /// The walk over the source. A repeat here with no earlier trial is `other`.
    #[default]
    Walk,
    Overload,
    ReadAhead,
    LoopPass,
    Narrowing,
}

const SITES: usize = 5;
const NAMES: [&str; SITES] = ["other", "overload", "read ahead", "loop pass", "narrowing"];

static ON: AtomicBool = AtomicBool::new(false);
static TOTAL: AtomicU64 = AtomicU64::new(0);
static AGAIN: [AtomicU64; SITES] = [const { AtomicU64::new(0) }; SITES];

// ADR-014: a memo stays only if it is used. Kept and used again, per memo.
static STORED: AtomicU64 = AtomicU64::new(0);
static USED: AtomicU64 = AtomicU64::new(0);

/// Member reads and calls kept for narrowing: how many were stored, and how many used.
pub fn memo_counts() -> (u64, u64) {
    (STORED.load(Ordering::SeqCst), USED.load(Ordering::SeqCst))
}

/// Turns counting on for the checks that start after this.
pub fn count_inferences() {
    ON.store(true, Ordering::SeqCst);
}

/// Inferences made so far, and how many of them were repeats, by cause.
pub fn inference_counts() -> (u64, Vec<(&'static str, u64)>) {
    let again = NAMES
        .iter()
        .zip(&AGAIN)
        .map(|(name, count)| (*name, count.load(Ordering::SeqCst)))
        .collect();
    (TOTAL.load(Ordering::SeqCst), again)
}

/// What one check keeps: the expressions it has inferred, by span.
pub struct InferCount {
    on: bool,
    pub(crate) site: InferSite,
    seen: FxHashMap<(u32, u32), InferSite>,
}

impl Default for InferCount {
    fn default() -> Self {
        Self {
            on: ON.load(Ordering::Relaxed),
            site: InferSite::default(),
            seen: FxHashMap::default(),
        }
    }
}

impl InferCount {
    pub(crate) fn stored(&self) {
        if self.on {
            STORED.fetch_add(1, Ordering::Relaxed);
        }
    }

    pub(crate) fn used(&self) {
        if self.on {
            USED.fetch_add(1, Ordering::Relaxed);
        }
    }

    pub(crate) fn note(&mut self, span: Span) {
        if !self.on {
            return;
        }
        TOTAL.fetch_add(1, Ordering::Relaxed);
        let now = self.site;
        match self.seen.entry((span.start, span.end)) {
            std::collections::hash_map::Entry::Vacant(entry) => {
                entry.insert(now);
            }
            // A repeat belongs to the trial making it, or else to the trial that came first.
            std::collections::hash_map::Entry::Occupied(entry) => {
                let cause = if now == InferSite::Walk {
                    *entry.get()
                } else {
                    now
                };
                AGAIN[cause as usize].fetch_add(1, Ordering::Relaxed);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{count_inferences, inference_counts};
    use crate::arena::TypeArena;
    use crate::bridge::{FileEnv, check_file};
    use crate::types::FileId;

    #[test]
    fn a_loop_that_writes_what_it_reads_is_counted_as_repeating() {
        count_inferences();
        let source =
            "declare const c: boolean;\nlet x: string | number = 'a';\nwhile (c) { x; x = 1; }\n";
        let loops = || {
            inference_counts()
                .1
                .iter()
                .find(|row| row.0 == "loop pass")
                .unwrap()
                .1
        };
        let before = loops();
        let mut arena = TypeArena::default();
        check_file(
            source,
            "a.ts",
            FileId::new(0),
            &mut arena,
            FileEnv::default(),
        )
        .unwrap();
        assert!(loops() > before);
    }
}
