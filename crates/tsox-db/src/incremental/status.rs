//! How far a check got.

use tsox_project::module_resolution::{FileOutcome, ProjectReport};

/// The state of a result. A value that is not there is not given a stand-in.
#[derive(Debug)]
pub enum Completion<T> {
    Complete(T),
    /// A value that says less than a full check would: a file could not be read or checked,
    /// or an import cycle did not settle.
    Partial(T),
    Cancelled,
    Failed(String),
    /// Nothing gives this yet: over the budget, results are evicted and recomputed.
    BudgetExceeded,
}

impl<T> Completion<T> {
    pub fn value(&self) -> Option<&T> {
        match self {
            Self::Complete(value) | Self::Partial(value) => Some(value),
            Self::Cancelled | Self::Failed(_) | Self::BudgetExceeded => None,
        }
    }

    pub fn name(&self) -> &'static str {
        match self {
            Self::Complete(_) => "complete",
            Self::Partial(_) => "partial",
            Self::Cancelled => "cancelled",
            Self::Failed(_) => "failed",
            Self::BudgetExceeded => "over budget",
        }
    }
}

impl Completion<ProjectReport> {
    /// The state of a report that a check returned.
    pub fn of(report: ProjectReport) -> Self {
        if report.cancelled {
            return Self::Cancelled;
        }
        let whole = report.unsettled.is_empty()
            && report
                .files
                .iter()
                .all(|file| matches!(file.outcome, FileOutcome::Checked(_)));
        if whole {
            Self::Complete(report)
        } else {
            Self::Partial(report)
        }
    }
}
