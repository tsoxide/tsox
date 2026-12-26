//! How often each query body ran and how long it took.
//!
//! A time includes the queries the body asked for and had to run, so the rows overlap and do
//! not add up to the time of a check. A query answered from its memo runs no body and is not
//! counted.

use std::collections::BTreeMap;
use std::sync::Mutex;
use std::time::Duration;

/// One query's runs since the last `take`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct QueryMetric {
    pub name: &'static str,
    pub runs: u64,
    pub time: Duration,
}

#[derive(Default)]
pub struct Metrics(Mutex<BTreeMap<&'static str, (u64, Duration)>>);

impl Metrics {
    /// Counts one run of `name`, timed until the returned value is dropped.
    pub fn time(&self, name: &'static str) -> QueryTimer<'_> {
        QueryTimer {
            metrics: self,
            name,
            watch: Stopwatch::start(),
        }
    }

    pub fn take(&self) -> Vec<QueryMetric> {
        std::mem::take(&mut *self.0.lock().unwrap_or_else(|e| e.into_inner()))
            .into_iter()
            .map(|(name, (runs, time))| QueryMetric { name, runs, time })
            .collect()
    }
}

pub struct QueryTimer<'a> {
    metrics: &'a Metrics,
    name: &'static str,
    watch: Stopwatch,
}

impl Drop for QueryTimer<'_> {
    fn drop(&mut self) {
        let mut rows = self.metrics.0.lock().unwrap_or_else(|e| e.into_inner());
        let row = rows.entry(self.name).or_default();
        row.0 += 1;
        row.1 += self.watch.elapsed();
    }
}

// `Instant::now` panics on wasm32-unknown-unknown, which has no clock, so there it reads zero.
#[cfg(not(target_family = "wasm"))]
#[derive(Clone, Copy)]
pub(super) struct Stopwatch(std::time::Instant);

#[cfg(not(target_family = "wasm"))]
impl Stopwatch {
    pub(super) fn start() -> Self {
        Self(std::time::Instant::now())
    }

    pub(super) fn elapsed(&self) -> Duration {
        self.0.elapsed()
    }
}

#[cfg(target_family = "wasm")]
#[derive(Clone, Copy)]
pub(super) struct Stopwatch;

#[cfg(target_family = "wasm")]
impl Stopwatch {
    pub(super) fn start() -> Self {
        Self
    }

    pub(super) fn elapsed(&self) -> Duration {
        Duration::ZERO
    }
}
