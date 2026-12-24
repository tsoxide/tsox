//! What the project's results take, and the budget they would be held to.
//!
//! The numbers are estimates: a result is measured by the length of what it says, not by the
//! allocator, and the working memory of a check, which is gone when it ends, is not in them.
//! Unit results are held to the budget by evicting; that changes what is recomputed and never
//! what is found.

// Retained bytes allowed per byte of source. Provisional until measured across projects.
const BYTES_PER_SOURCE_BYTE: u64 = 8;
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

    /// How many unit results of the average size fit in `budget`, or `None` when those
    /// held already fit.
    pub fn capacity_within(&self, budget: u64) -> Option<usize> {
        if self.unit_bytes <= budget || self.units == 0 {
            return None;
        }
        let average = (self.unit_bytes / self.units as u64).max(1);
        Some((budget / average).max(1) as usize)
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
    use super::{HARD_CAP, MemoryReport};

    #[test]
    fn a_project_over_its_budget_keeps_as_many_units_as_fit() {
        let report = MemoryReport {
            units: 10,
            unit_bytes: 1000,
            ..MemoryReport::default()
        };
        assert_eq!(report.capacity_within(1000), None);
        assert_eq!(report.capacity_within(350), Some(3));
        assert_eq!(report.capacity_within(0), Some(1));
    }

    #[test]
    fn the_budget_follows_the_source_between_the_largest_unit_and_the_host() {
        let report = MemoryReport {
            source_bytes: 1000,
            largest_unit_bytes: 500,
            ..MemoryReport::default()
        };
        assert_eq!(report.budget(None), 8000);
        assert_eq!(report.budget(Some(6000)), 3000);
        assert_eq!(report.budget(Some(100)), 500);
        let huge = MemoryReport {
            source_bytes: u64::MAX,
            ..MemoryReport::default()
        };
        assert_eq!(huge.budget(None), HARD_CAP);
    }
}
