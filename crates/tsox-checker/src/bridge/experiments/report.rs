//! The soundness report: one line for every discarded call, whatever tsc says about it. Each call
//! kind has its own `SND####` code, a namespace separate from tsc's and tsox's, so a line can be
//! read next to tsc's output without being confused with one of its diagnostics. The report says
//! what the checker understood each call to do, and what that means for soundness. It is an
//! experiment, measured against tsc, not required to match it.

use super::{CallKind, CallRecord, Origin};

/// One line of the report: where it is, its code, and what it says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Finding {
    pub code: &'static str,
    pub start: u32,
    pub end: u32,
    pub message: String,
}

/// The code of each call kind. Every kind has one, so every call gets a line.
pub fn code_of(kind: CallKind) -> &'static str {
    match kind {
        CallKind::Never => "SND0001",
        CallKind::Asserts => "SND0002",
        CallKind::Predicate => "SND0003",
        CallKind::Async => "SND0004",
        CallKind::Void => "SND0005",
        CallKind::Iife => "SND0006",
        CallKind::Member => "SND0007",
        CallKind::Unresolved => "SND0008",
        CallKind::Eval => "SND0009",
        CallKind::SuperCall => "SND0011",
        CallKind::Other => "SND0010",
    }
}

/// The value a method is called on, in words, for the message.
fn origin_phrase(origin: Origin) -> &'static str {
    match origin {
        Origin::Declared => "a value declared in this file",
        Origin::Imported => "an imported value",
        Origin::This => "a member of this class or object",
        Origin::Unknown => "a value the checker cannot see",
    }
}

/// What a call of this kind means for soundness, in words.
fn describe(record: &CallRecord) -> String {
    let callee = &record.callee;
    match record.kind {
        CallKind::Never => {
            format!("'{callee}' never returns, so the code after it cannot run.")
        }
        CallKind::Asserts => match (&record.argument, &record.narrowed_to) {
            (Some(argument), Some(type_text)) => format!(
                "'{callee}' narrows '{}' to '{type_text}' from here on.",
                argument.text
            ),
            (Some(argument), None) => {
                format!("'{callee}' asserts '{}' from here on.", argument.text)
            }
            (None, _) => format!("'{callee}' asserts a condition from here on."),
        },
        CallKind::Predicate => format!(
            "'{callee}' returns a type predicate, and the result is discarded, so nothing is narrowed."
        ),
        CallKind::Async => format!(
            "The promise returned by '{callee}' is discarded, so a rejection would go unhandled."
        ),
        CallKind::Void => format!("'{callee}' returns void, so its result is not used."),
        CallKind::Iife => {
            "A function is called where it is written; its body runs at this point.".to_string()
        }
        CallKind::Member => format!(
            "'{callee}' calls a method on {}; the method's effect is not followed.",
            origin_phrase(record.origin)
        ),
        CallKind::Unresolved => {
            format!("'{callee}' is not declared in this file, so what it does is unknown.")
        }
        CallKind::Eval => {
            "'eval' can add names and change scope in ways the checker cannot see.".to_string()
        }
        CallKind::SuperCall => format!(
            "'{callee}' calls the parent constructor, which must run before 'this' is used."
        ),
        CallKind::Other => match record.origin {
            Origin::Declared => format!(
                "'{callee}' is declared in this file, and the checker tracks no effect for it."
            ),
            Origin::Imported => {
                format!("'{callee}' is imported, so what it does is not followed here.")
            }
            Origin::This => format!(
                "'{callee}' is a member of this class or object, and the checker tracks no effect for it."
            ),
            Origin::Unknown => format!(
                "'{callee}' has no declaration the checker can see, so its effect is unknown."
            ),
        },
    }
}

/// One finding per record, in the order the records are given.
pub fn findings(records: &[CallRecord]) -> Vec<Finding> {
    records
        .iter()
        .map(|record| Finding {
            code: code_of(record.kind),
            start: record.start,
            end: record.end,
            message: describe(record),
        })
        .collect()
}

/// Renders findings the way tsc does: `file(line,column): warning CODE: message`, one per line.
pub fn render(file: &str, source: &str, findings: &[Finding]) -> String {
    findings
        .iter()
        .map(|finding| {
            let (line, column) = line_and_column(source, finding.start);
            format!(
                "{file}({line},{column}): warning {}: {}\n",
                finding.code, finding.message
            )
        })
        .collect()
}

/// The 1-based line and column of a byte offset.
fn line_and_column(source: &str, offset: u32) -> (usize, usize) {
    let before = &source[..offset as usize];
    let line = before.matches('\n').count() + 1;
    let line_start = before.rfind('\n').map_or(0, |index| index + 1);
    (line, before.len() - line_start + 1)
}

#[cfg(test)]
mod tests {
    use super::super::record_calls;
    use super::*;
    use oxc_allocator::Allocator;
    use oxc_parser::Parser;
    use oxc_semantic::SemanticBuilder;
    use oxc_span::SourceType;

    fn findings_of(source: &str) -> Vec<Finding> {
        let allocator = Allocator::default();
        let parsed = Parser::new(&allocator, source, SourceType::ts()).parse();
        let semantic = SemanticBuilder::new().build(&parsed.program).semantic;
        findings(&record_calls(
            source,
            &parsed.program,
            semantic.scoping(),
            &Default::default(),
        ))
    }

    #[test]
    fn every_discarded_call_gets_a_line_with_its_kinds_code() {
        let source = "async function save() {}\nsave();\neval(\"1\");\nfunction run() {}\nrun();\n";
        let found = findings_of(source);
        let codes: Vec<&str> = found.iter().map(|f| f.code).collect();
        assert_eq!(codes, vec!["SND0004", "SND0009", "SND0010"]);
        assert_eq!(
            render("a.ts", source, &found),
            "a.ts(2,1): warning SND0004: The promise returned by 'save' is discarded, so a rejection would go unhandled.\n\
             a.ts(3,1): warning SND0009: 'eval' can add names and change scope in ways the checker cannot see.\n\
             a.ts(5,1): warning SND0010: 'run' is declared in this file, and the checker tracks no effect for it.\n"
        );
    }

    #[test]
    fn an_assertion_line_names_the_argument_and_the_type() {
        let source = "declare function assertIsString(x: unknown): asserts x is string;\ndeclare const value: unknown;\nassertIsString(value);\n";
        let found = findings_of(source);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].code, "SND0002");
        assert_eq!(
            found[0].message,
            "'assertIsString' narrows 'value' to 'string' from here on."
        );
    }

    #[test]
    fn a_file_with_one_plain_call_still_gets_a_line() {
        let found = findings_of("function run() {}\nrun();\n");
        assert_eq!(found.len(), 1);
    }
}
