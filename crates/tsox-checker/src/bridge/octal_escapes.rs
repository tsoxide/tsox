//! Legacy octal numeric literals (TS1121) and octal or invalid escape sequences in
//! string literals (TS1487, TS1488). oxc accepts these as valid JavaScript, so the
//! parser never surfaces them; tsc reports them, so this pass scans the raw source
//! text of every string and numeric literal and the raw text of every template quasi
//! and raises the matching diagnostic.
//!
//! Inside template literals tsc raises TS1487 for octal escapes but not TS1488 for
//! `\8`/`\9`, so the `\8`/`\9` arm is taken only for quoted strings.

use oxc_ast::ast::Expression;
use oxc_ast_visit::{Visit, walk};
use oxc_span::{GetSpan, Span};

use crate::diagnostic_codes::DiagnosticCode;
use crate::diagnostics::{Diagnostic, Severity};

/// Scan every string and numeric literal and every template quasi in `program` for
/// the legacy octal forms tsc reports but oxc silently accepts. Spans are in the
/// space of `source` (the text the AST was parsed from), so they ride the same
/// offset mapping the caller applies.
pub fn scan<'ast>(
    source: &str,
    program: &oxc_ast::ast::Program<'ast>,
    file_name: &str,
) -> Vec<Diagnostic> {
    let mut collector = Collector {
        source,
        file_name,
        found: Vec::new(),
    };
    collector.visit_program(program);
    collector.found
}

struct Collector<'a> {
    source: &'a str,
    file_name: &'a str,
    found: Vec<Diagnostic>,
}

impl<'a> Collector<'a> {
    fn push(&mut self, code: DiagnosticCode, text: String, span: Span) {
        self.found.push(Diagnostic {
            severity: Severity::Error,
            code,
            message: text,
            file_name: self.file_name.to_string(),
            start: span.start,
            end: span.end,
        });
    }

    fn scan_string_literal(&mut self, span: Span) {
        // The raw source includes the quotes: `"..."` or `'...'`.
        let Some(raw) = self.source.get(span.start as usize..span.end as usize) else {
            return;
        };
        let bytes = raw.as_bytes();
        if bytes.len() < 2 {
            return;
        }
        let quote = bytes[0];
        if quote != b'"' && quote != b'\'' {
            return;
        }
        // Inner text is between the quotes; escape offsets are relative to it.
        let inner = &raw[1..raw.len() - 1];
        self.scan_escapes(inner, span.start + 1, true);
    }

    fn scan_template_quasi(&mut self, quasi: &oxc_ast::ast::TemplateElement<'a>) {
        // `.raw` keeps backslashes literal, so octal escapes appear as written.
        self.scan_escapes(quasi.value.raw.as_str(), quasi.span.start, false);
    }

    /// Walk `text` (the literal's inner source, backslashes literal) and raise
    /// TS1487 for every octal escape and, when `allow_bad` is set, TS1488 for `\8`/
    /// `\9`. `base` is the byte offset of `text[0]` in the file.
    fn scan_escapes(&mut self, text: &str, base: u32, allow_bad: bool) {
        let bytes = text.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            if bytes[i] != b'\\' {
                i += 1;
                continue;
            }
            let Some(next) = bytes.get(i + 1).copied() else {
                i += 1;
                continue;
            };
            match next {
                b'0'..=b'7' => {
                    // The lone null escape `\0` not followed by a digit is allowed
                    // (it is the NUL character); `\0` followed by any digit 0-9 is
                    // treated by tsc as an octal escape and flagged.
                    let followed_by_digit = bytes.get(i + 2).is_some_and(|c| c.is_ascii_digit());
                    if next == b'0' && !followed_by_digit {
                        i += 2;
                        continue;
                    }
                    // Consume the octal digits. tsc allows three digits when the first
                    // is 0-3 (`\377` = 255) but only two when it is 4-7 (`\477` is `\47`
                    // followed by a literal `7`, since three digits would exceed a byte).
                    let max_digits = if next <= b'3' { 3 } else { 2 };
                    let mut digits_end = i + 1;
                    while digits_end - (i + 1) < max_digits
                        && digits_end < bytes.len()
                        && (bytes[digits_end] >= b'0' && bytes[digits_end] <= b'7')
                    {
                        digits_end += 1;
                    }
                    let j = digits_end;
                    let value = u32::from_str_radix(&text[i + 1..j], 8).unwrap_or(0);
                    let msg = format!(
                        "Octal escape sequences are not allowed. Use the syntax '\\x{:02x}'.",
                        value
                    );
                    let esc_start = base + i as u32;
                    self.push(
                        DiagnosticCode::OctalEscapeSequence,
                        msg,
                        Span::new(esc_start, esc_start + (j as u32 - i as u32)),
                    );
                    i = j;
                }
                b'8' | b'9' if allow_bad => {
                    let msg = format!("Escape sequence '\\{}' is not allowed.", next as char);
                    let esc_start = base + i as u32;
                    self.push(
                        DiagnosticCode::InvalidEscapeSequence,
                        msg,
                        Span::new(esc_start, esc_start + 2),
                    );
                    i += 2;
                }
                _ => {
                    // A recognized escape (`\n`, `\x..`, `\u..`, `\"`, `\\`, ...):
                    // skip the backslash and the escaped character. Any digits after
                    // a `\x` or `\u` escape are ordinary characters here and never
                    // re-enter this arm because no backslash precedes them.
                    i += 2;
                }
            }
        }
    }

    fn scan_numeric_literal(&mut self, span: Span) {
        let Some(raw) = self.source.get(span.start as usize..span.end as usize) else {
            return;
        };
        let bytes = raw.as_bytes();
        // Legacy octal: a leading `0` followed only by octal digits 0-7, length > 1.
        // `0x..`, `0o..`, `0b..`, `0.5`, `0e1`, `08`, `09` and a plain `0` are not it.
        if bytes.len() < 2 || bytes[0] != b'0' {
            return;
        }
        if !bytes[1].is_ascii_digit() {
            return;
        }
        if !bytes.iter().all(|b| (b'0'..=b'7').contains(b)) {
            return;
        }
        // Suggestion: `0o` + the octal digits with leading zeros stripped (or "0").
        let stripped = raw[1..].trim_start_matches('0');
        let digits = if stripped.is_empty() { "0" } else { stripped };
        let mut suggestion = format!("0o{}", digits);
        // tsc keeps a leading unary minus in the suggestion (`-03` -> `-0o3`). A `-`
        // right before the literal is unary when the character before it is not the
        // tail of another value (identifier, closing bracket, quote), so `a - 03`
        // stays `0o3`. This only changes wording, so it can mismatch at worst, never
        // produce a false positive.
        if span.start > 0 {
            let src = self.source.as_bytes();
            let prev = src[(span.start - 1) as usize];
            if prev == b'-' {
                let before = if span.start >= 2 {
                    Some(src[(span.start - 2) as usize])
                } else {
                    None
                };
                let unary = match before {
                    None => true,
                    Some(c) => {
                        !c.is_ascii_alphanumeric()
                            && !matches!(c, b'_' | b')' | b']' | b'}' | b'"' | b'\'' | b'`')
                    }
                };
                if unary {
                    suggestion.insert(0, '-');
                }
            }
        }
        let msg = format!(
            "Octal literals are not allowed. Use the syntax '{}'.",
            suggestion
        );
        self.push(DiagnosticCode::OctalLiteral, msg, span);
    }
}

impl<'ast> Visit<'ast> for Collector<'ast> {
    fn visit_expression(&mut self, expr: &Expression<'ast>) {
        match expr {
            Expression::StringLiteral(lit) => self.scan_string_literal(lit.span()),
            Expression::NumericLiteral(lit) => self.scan_numeric_literal(lit.span()),
            Expression::TemplateLiteral(template) => {
                for quasi in &template.quasis {
                    self.scan_template_quasi(quasi);
                }
                for expression in &template.expressions {
                    self.visit_expression(expression);
                }
            }
            _ => walk::walk_expression(self, expr),
        }
    }
}
