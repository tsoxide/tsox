//! What the project's results take, and the budget they would be held to.
//!
//! The numbers are estimates: a result is measured by the length of what it says, not by the
//! allocator, and the working memory of a check, which is gone when it ends, is not in them.
//! The budget for results is reported, not enforced: every check asks for every unit, so evicting
//! one only makes the next check compute it again and hold it again, and results are a percent or
//! two of the process. What does bound the peak is the number of workers (`workers_for`).

// Retained bytes allowed per byte of source. The most measured is 11.7, a one-line project with
// the DOM libraries, whose declarations outweigh their source; zod and rxjs take 8 to 9.
const BYTES_PER_SOURCE_BYTE: u64 = 16;
// What one checking worker may add to the peak. The most measured for one more worker is about
// 230 MB (rxjs from its root config).
const BYTES_PER_WORKER: u64 = 256 << 20;

/// How many workers half of the free memory has room for, never fewer than one.
pub(crate) fn workers_for(available: u64) -> usize {
    usize::try_from(available / 2 / BYTES_PER_WORKER)
        .unwrap_or(usize::MAX)
        .max(1)
}
// The most a budget may be, whatever the project and the host.
const HARD_CAP: u64 = 4 << 30;

/// A count of what is held now.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MemoryReport {
    pub source_bytes: u64,
    pub units: usize,
    pub unit_bytes: u64,
    pub largest_unit_bytes: u64,
    pub provider_bytes: u64,
    pub type_table_bytes: u64,
}

impl MemoryReport {
    pub fn result_bytes(&self) -> u64 {
        self.unit_bytes + self.provider_bytes + self.type_table_bytes
    }

    /// The budget for a project of this size: in proportion to its source, never below its
    /// largest result, and never above half of what the host has free (when the host says)
    /// or the hard cap. The floor wins over the ceiling, so one unit always fits.
    pub fn budget(&self, host_available: Option<u64>) -> u64 {
        let ceiling = host_available.map_or(HARD_CAP, |free| (free / 2).min(HARD_CAP));
        self.source_bytes
            .saturating_mul(BYTES_PER_SOURCE_BYTE)
            .min(ceiling)
            .max(self.largest_unit_bytes)
    }
}

/// What the host can still give out, for `IncrementalProject::set_host_memory`. Only Linux
/// says it here; elsewhere the budget keeps to its hard cap.
pub fn host_available_memory() -> Option<u64> {
    let text = std::fs::read_to_string("/proc/meminfo").ok()?;
    let line = text
        .lines()
        .find(|line| line.starts_with("MemAvailable:"))?;
    let kilobytes: u64 = line.split_whitespace().nth(1)?.parse().ok()?;
    Some(kilobytes * 1024)
}

#[cfg(test)]
mod tests {
    use super::{HARD_CAP, MemoryReport, workers_for};

    #[test]
    fn a_host_short_of_memory_gets_fewer_workers() {
        assert_eq!(workers_for(0), 1);
        assert_eq!(workers_for(1 << 30), 2);
        assert_eq!(workers_for(16 << 30), 32);
    }

    #[test]
    fn the_budget_follows_the_source_between_the_largest_unit_and_the_host() {
        let report = MemoryReport {
            source_bytes: 1000,
            largest_unit_bytes: 500,
            ..MemoryReport::default()
        };
        assert_eq!(report.budget(None), 16000);
        assert_eq!(report.budget(Some(6000)), 3000);
        assert_eq!(report.budget(Some(100)), 500);
        let huge = MemoryReport {
            source_bytes: u64::MAX,
            ..MemoryReport::default()
        };
        assert_eq!(huge.budget(None), HARD_CAP);
    }
}
