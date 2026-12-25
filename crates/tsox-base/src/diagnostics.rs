use crate::diagnostic_codes::DiagnosticCode;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(
    any(feature = "wasm", feature = "snapshot"),
    derive(serde::Serialize, serde::Deserialize)
)]
pub enum Severity {
    Error,
    Warning,
}
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "snapshot", derive(serde::Serialize, serde::Deserialize))]
pub struct Diagnostic {
    pub severity: Severity,
    pub code: DiagnosticCode,
    pub message: String,
    pub file_name: String,

    // Byte offsets into the source, not line and column. Converting to line and
    // column needs the LineIndex built during parsing, which is not always
    // available at the point a diagnostic gets constructed, so the raw offsets are
    // kept here and converted lazily by whichever formatter actually needs them.
    pub start: u32,
    pub end: u32,
}

impl Diagnostic {
    pub fn format_with_position(
        &self,
        line_index: &crate::line_index::LineIndex,
        source: &str,
    ) -> String {
        self.format_with_code(line_index, source, false)
    }

    /// The same line with the code written as tsc's (`TS2322`) when `tsc_codes` is set
    /// and the diagnostic has one; a diagnostic with none (a "not yet checked" marker)
    /// keeps its own code. A message that is a chain of reasons continues on the
    /// following lines, indented, exactly as tsc prints it.
    pub fn format_with_code(
        &self,
        line_index: &crate::line_index::LineIndex,
        source: &str,
        tsc_codes: bool,
    ) -> String {
        let view = self.to_view(line_index, source);
        let code = if tsc_codes { self.code.tsc_str() } else { None }
            .unwrap_or_else(|| self.code.to_string());
        format!(
            "{}:{}:{}: {}: {} {}",
            self.file_name,
            view.range.start.line,
            view.range.start.column,
            match self.severity {
                Severity::Error => "error",
                Severity::Warning => "warning",
            },
            code,
            view.message
        )
    }
}

/// Puts one file's diagnostics in the order they are reported, which is tsc's
/// (`sortAndDeduplicateDiagnostics`): by position, then length, then code, then message. One
/// found by two passes is kept once. Every place that adds to a file's list ends with this, so
/// the order does not depend on which pass, worker or check found a diagnostic first.
pub fn sort_and_dedupe(diagnostics: &mut Vec<Diagnostic>) {
    diagnostics.sort_by(|a, b| {
        let key = |d: &Diagnostic| {
            (
                d.start,
                d.end.saturating_sub(d.start),
                d.code.tsc_code().unwrap_or(0),
            )
        };
        key(a).cmp(&key(b)).then_with(|| a.message.cmp(&b.message))
    });
    diagnostics.dedup_by(|b, a| {
        a.start == b.start && a.end == b.end && a.code == b.code && a.message == b.message
    });
}

#[cfg(test)]
mod tests {
    use super::{Diagnostic, Severity, sort_and_dedupe};
    use crate::diagnostic_codes::DiagnosticCode;

    #[test]
    fn the_order_is_position_then_length_then_code_and_repeats_go() {
        let at = |start, end, message: &str| Diagnostic {
            severity: Severity::Error,
            code: DiagnosticCode::ArgumentNotAssignable,
            message: message.to_string(),
            file_name: "a.ts".to_string(),
            start,
            end,
        };
        let mut list = vec![at(4, 9, "b"), at(4, 6, "z"), at(1, 2, "c"), at(4, 6, "z")];
        sort_and_dedupe(&mut list);
        let spans: Vec<(u32, u32)> = list.iter().map(|d| (d.start, d.end)).collect();
        assert_eq!(spans, [(1, 2), (4, 6), (4, 9)]);
    }
}
