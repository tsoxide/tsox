//! The helpers a down-level transform calls as `babelHelpers.name(...)`, inlined into the file
//! that uses them so the output needs no runtime package.

use std::collections::BTreeSet;

use crate::helper_table::HELPERS;

/// The definitions of every helper `code` calls, with what those import. Empty when it calls
/// none; an error names a helper that is not carried.
pub(crate) fn definitions(code: &str) -> Result<String, String> {
    let mut order: Vec<String> = Vec::new();
    let mut seen = BTreeSet::new();
    for rest in code.split("babelHelpers.").skip(1) {
        let name: String = rest
            .chars()
            .take_while(|c| c.is_alphanumeric() || *c == '_')
            .collect();
        add(&name, &mut seen, &mut order)?;
    }
    if order.is_empty() {
        return Ok(String::new());
    }
    let mut out = String::from("var babelHelpers = {};\n");
    for name in order {
        let source = source_of(&name)?;
        let mut body = String::new();
        let mut params = Vec::new();
        let mut arguments = Vec::new();
        let mut result = String::new();
        for line in source.lines() {
            if let Some((local, from)) = import_of(line) {
                params.push(local.to_owned());
                arguments.push(format!("babelHelpers.{from}"));
            } else if let Some(at) = line.find("export {") {
                body.push_str(&line[..at]);
                result = line[at + "export {".len()..]
                    .split_whitespace()
                    .next()
                    .unwrap_or_default()
                    .to_owned();
            } else {
                body.push_str(line);
                body.push('\n');
            }
        }
        out.push_str(&format!(
            "babelHelpers.{name} = (function ({}) {{\n{body}\nreturn {result};\n}})({});\n",
            params.join(", "),
            arguments.join(", ")
        ));
    }
    Ok(out)
}

fn source_of(name: &str) -> Result<&'static str, String> {
    HELPERS
        .iter()
        .find(|(n, _)| *n == name)
        .map(|(_, source)| *source)
        .ok_or_else(|| format!("no inline form of the helper `{name}`"))
}

fn import_of(line: &str) -> Option<(&str, &str)> {
    let rest = line.strip_prefix("import ")?;
    let (local, rest) = rest.split_once(" from \"./")?;
    Some((local, rest.split_once(".js\"")?.0))
}

// Dependencies first, so each definition can take what it needs as it is made.
fn add(name: &str, seen: &mut BTreeSet<String>, order: &mut Vec<String>) -> Result<(), String> {
    if !seen.insert(name.to_owned()) {
        return Ok(());
    }
    for line in source_of(name)?.lines() {
        if let Some((_, from)) = import_of(line) {
            add(from, seen, order)?;
        }
    }
    order.push(name.to_owned());
    Ok(())
}
