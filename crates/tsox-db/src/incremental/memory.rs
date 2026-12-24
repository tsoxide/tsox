//! What the project's results take, and the budget they would be held to.
//!
//! The numbers are estimates: a result is measured by the length of what it says, not by the
//! allocator, and the working memory of a check, which is gone when it ends, is not in them.
//! The budget for results is reported, not enforced: every check asks for every unit, so evicting
//! one only makes the next check compute it again and hold it again, and results are a percent or
//! two of the process. What does bound the peak is the number of workers (`workers_for`).

/// How many workers the free memory has room for, never fewer than one. A worker is allowed as
/// much as the loaded project already takes: a larger project gets larger arenas.
pub(crate) fn workers_for(available: u64, project_resident: u64) -> usize {
    usize::try_from(available / project_resident.max(1))
        .unwrap_or(usize::MAX)
        .max(1)
}

/// What this process holds now. Only Linux says it here.
pub(crate) fn resident_memory() -> Option<u64> {
    kilobyte_field("/proc/self/status", "VmRSS:")
}

fn kilobyte_field(file: &str, name: &str) -> Option<u64> {
    let text = std::fs::read_to_string(file).ok()?;
    let line = text.lines().find(|line| line.starts_with(name))?;
    let kilobytes: u64 = line.split_whitespace().nth(1)?.parse().ok()?;
    Some(kilobytes * 1024)
}

/// A count of what is held now.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MemoryReport {
    pub source_bytes: u64,
    pub units: usize,
    pub unit_bytes: u64,
    pub largest_unit_bytes: u64,
    pub provider_bytes: u64,
    pub type_table_bytes: u64,
    /// The most the results have taken after any check of this project.
    pub peak_result_bytes: u64,
}

impl MemoryReport {
    pub fn result_bytes(&self) -> u64 {
        self.unit_bytes + self.provider_bytes + self.type_table_bytes
    }

    /// The budget for this project: what its own results have been seen to take, never above
    /// what the host has free (when the host says) and never below its largest result.
    pub fn budget(&self, host_available: Option<u64>) -> u64 {
        self.peak_result_bytes
            .max(self.result_bytes())
            .min(host_available.unwrap_or(u64::MAX))
            .max(self.largest_unit_bytes)
    }
}

/// What the host can still give out, for `IncrementalProject::set_host_memory`. Only Linux
/// says it here.
pub fn host_available_memory() -> Option<u64> {
    kilobyte_field("/proc/meminfo", "MemAvailable:")
}

#[cfg(test)]
mod tests {
    use super::{MemoryReport, workers_for};

    #[test]
    fn a_host_short_of_memory_gets_fewer_workers() {
        assert_eq!(workers_for(0, 100), 1);
        assert_eq!(workers_for(1000, 400), 2);
        assert_eq!(workers_for(1000, 10), 100);
    }

    #[test]
    fn the_budget_follows_the_results_between_the_largest_unit_and_the_host() {
        let report = MemoryReport {
            unit_bytes: 4000,
            peak_result_bytes: 8000,
            largest_unit_bytes: 500,
            ..MemoryReport::default()
        };
        assert_eq!(report.budget(None), 8000);
        assert_eq!(report.budget(Some(3000)), 3000);
        assert_eq!(report.budget(Some(100)), 500);
    }
}
