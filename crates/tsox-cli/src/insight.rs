// `tsox inspect`: questions about what a file's items are and what an edit affects. It reads the
// item tree (`tsox::inspect`) and decides nothing about what the checker reports.
//
//   tsox inspect outline <file>             items with kind and hashes
//   tsox inspect deps <file> <item>         what <item> reads, and what reads it (transitively)
//   tsox inspect effects <file>             what each function does beyond returning: I/O, throws, async
//   tsox inspect diff <old-file> <new-file> what an edit changes, and what must be checked again

use std::fs;
use std::process::ExitCode;

use tsox::inspect as insight;
use tsox::inspect::{Item, ItemKind};

const USAGE: &str = "usage:\n  tsox inspect outline <file> [--hashes]\n  tsox inspect deps <file> <item>\n  tsox inspect effects <file>\n  tsox inspect diff <old-file> <new-file>\n  tsox inspect impact <old-file> <new-file> <other-file>...\n";

pub fn run(args: &[String]) -> ExitCode {
    let result = match args
        .iter()
        .map(String::as_str)
        .collect::<Vec<_>>()
        .as_slice()
    {
        ["outline", file] => read(file).map(|(source, items)| outline(&source, &items, false)),
        ["outline", file, "--hashes"] => {
            read(file).map(|(source, items)| outline(&source, &items, true))
        }
        ["effects", file] => read(file).and_then(|(source, _)| effects(file, &source)),
        ["deps", file, item] => items(file).map(|items| deps(&items, item)),
        ["diff", old, new] => items(old).and_then(|old| items(new).map(|new| diff(&old, &new))),
        ["impact", old, new, others @ ..] if !others.is_empty() => impact(old, new, others),
        _ => Err(USAGE.to_string()),
    };
    match result {
        Ok(text) => {
            print!("{text}");
            ExitCode::SUCCESS
        }
        Err(message) => {
            eprintln!("error: {message}");
            ExitCode::from(2)
        }
    }
}

fn read(file: &str) -> Result<(String, Vec<Item>), String> {
    let source = fs::read_to_string(file).map_err(|error| format!("{file}: {error}"))?;
    let items =
        insight::items_of_source(&source, file).map_err(|error| format!("{file}: {error}"))?;
    Ok((source, items))
}

fn items(file: &str) -> Result<Vec<Item>, String> {
    read(file).map(|(_, items)| items)
}

// The 1-based line a byte offset is on.
fn line_of(source: &str, offset: u32) -> usize {
    let end = (offset as usize).min(source.len());
    source.as_bytes()[..end]
        .iter()
        .filter(|b| **b == b'\n')
        .count()
        + 1
}

fn kind(kind: ItemKind) -> &'static str {
    match kind {
        ItemKind::Function => "function",
        ItemKind::Class => "class",
        ItemKind::Method => "method",
        ItemKind::Property => "property",
        ItemKind::Variable => "variable",
        ItemKind::Interface => "interface",
        ItemKind::TypeAlias => "type",
        ItemKind::Enum => "enum",
        ItemKind::Namespace => "namespace",
        ItemKind::Statement => "statement",
    }
}

// A reader's view: what the item is, whether others can import it, where it is, and what it uses.
// The hashes are the item's identity for the planner and mean nothing to a reader, so they are
// shown only on request.
fn outline(source: &str, items: &[Item], hashes: bool) -> String {
    let mut out = String::new();
    for item in items {
        let first = line_of(source, item.span.0);
        let last = line_of(source, item.span.1.saturating_sub(1));
        let lines = if first == last {
            format!("line {first}")
        } else {
            format!("lines {first}-{last}")
        };
        let scope = if item.exported { "exported" } else { "local" };
        let heading = if item.label().starts_with("<statement>") {
            "top-level statement".to_string()
        } else {
            format!("{} {}", kind(item.kind), item.label())
        };
        out.push_str(&format!("{heading}  ({scope}, {lines})\n"));
        let mut uses: Vec<&str> = item
            .signature_refs
            .iter()
            .chain(&item.body_refs)
            .map(AsRef::as_ref)
            .collect();
        uses.sort();
        uses.dedup();
        if !uses.is_empty() {
            out.push_str(&format!("    uses {}\n", uses.join(", ")));
        }
        if hashes {
            out.push_str(&format!(
                "    identity: signature {:08x}, body {:08x}\n",
                item.signature as u32, item.body as u32
            ));
        }
    }
    out
}

/// The name shown for an item. Unnamed top-level statements are stored as `<statement>`; in
/// a message they read as "a top-level statement".
fn shown(name: &str) -> String {
    if name.starts_with("<statement>") {
        "a top-level statement".to_string()
    } else {
        name.to_string()
    }
}

fn list(title: &str, names: &[String]) -> String {
    if names.is_empty() {
        format!("{title}: none\n")
    } else {
        format!("{title}: {}\n", names.join(", "))
    }
}

fn deps(items: &[Item], name: &str) -> String {
    if !items.iter().any(|item| item.path[0].as_ref() == name) {
        return format!("no top-level item named `{name}`\n");
    }
    let (reads, read_by) = insight::neighbours(items, name);
    let shown_list = |names: Vec<String>| -> String {
        let mut shown_names: Vec<String> = names.iter().map(|n| shown(n)).collect();
        shown_names.dedup();
        shown_names.join(", ")
    };
    let mut out = if reads.is_empty() {
        format!("{name} reads nothing from this file.\n")
    } else {
        format!("{name} reads: {}.\n", shown_list(reads))
    };
    out.push_str(&if read_by.is_empty() {
        format!("{name} is used by nothing in this file.\n")
    } else {
        format!("{name} is used by: {}.\n", shown_list(read_by))
    });
    let dependents = insight::dependents(items, name);
    out.push_str(&if dependents.is_empty() {
        format!("A change to {name} affects nothing else in this file.\n")
    } else {
        format!(
            "A change to {name} means these must be checked again: {}.\n",
            shown_list(dependents)
        )
    });
    out
}

fn diff(old: &[Item], new: &[Item]) -> String {
    let plan = insight::plan(old, new);
    let mut out = String::new();
    let mut line = |title: &str, names: &[String]| {
        if !names.is_empty() {
            out.push_str(&format!("{title}: {}\n", names.join(", ")));
        }
    };
    line("added", &plan.added);
    line("removed", &plan.removed);
    line(
        "signature changed (callers must be checked)",
        &plan.signature_changed,
    );
    line(
        "body changed only (callers are not affected)",
        &plan.body_changed,
    );
    line("to re-check", &plan.recheck);
    if out.is_empty() {
        out.push_str("no change: nothing needs checking again\n");
    }
    out
}

// What an edit to one file asks of the others. The plan of the edited file names the exports
// whose signature changed, appeared or went; a file that imports one of them (matched by the
// module text against the edited file's path) must check again the items that read the
// imported name, and the items that read those, to a fixpoint.
fn impact(old: &str, new: &str, others: &[&str]) -> Result<String, String> {
    use std::path::{Component, Path, PathBuf};
    let (_, old_items) = read(old)?;
    let (_, new_items) = read(new)?;
    let plan = insight::plan(&old_items, &new_items);
    let changed = insight::changed_exports(&old_items, &new_items, &plan);
    let normal = |path: &Path| -> PathBuf {
        let mut out = PathBuf::new();
        for part in path.components() {
            match part {
                Component::ParentDir => {
                    out.pop();
                }
                Component::CurDir => {}
                other => out.push(other),
            }
        }
        out.with_extension("")
    };
    let target = normal(Path::new(new));
    let mut out = if changed.is_empty() {
        "no exported name changed, so no other file needs re-checking\n".to_string()
    } else {
        list("exported names changed", &changed)
    };
    for other in others {
        let (source, items) = read(other)?;
        let imports =
            insight::imports_of_source(&source, other).map_err(|e| format!("{other}: {e}"))?;
        let dir = Path::new(other).parent().unwrap_or(Path::new(""));
        let affected = insight::impacted(&items, &imports, &changed, |specifier| {
            specifier.starts_with('.') && normal(&dir.join(specifier)) == target
        });
        if !affected.is_empty() {
            out.push_str(&list(&format!("re-check in {other}"), &affected));
        }
    }
    Ok(out)
}

// Each function in a sentence a reader can take in at a glance: what it does beyond returning,
// where, and (when nothing is known) which call stops us from saying.
fn effects(file: &str, source: &str) -> Result<String, String> {
    use tsox::insight_effects::{Confidence, Effect, Verdict};
    let all = tsox::insight_effects::effects_of_source(source, file)
        .map_err(|error| format!("{file}: {error}"))?;
    let text = |span: (u32, u32)| {
        let slice = &source[span.0 as usize..(span.1 as usize).min(source.len())];
        let first = slice.lines().next().unwrap_or("").trim();
        let call = first.split('(').next().unwrap_or(first).trim();
        format!("`{call}(...)`")
    };
    let mut out = String::new();
    let (mut effectful, mut none, mut unknown) = (0, 0, 0);
    for function in &all {
        let headline = match function.verdict {
            Verdict::Effectful => {
                effectful += 1;
                "has side effects"
            }
            Verdict::NoKnownEffects => {
                none += 1;
                "no side effects found (not proof it is pure)"
            }
            Verdict::Unknown => {
                unknown += 1;
                "unknown: some calls cannot be classified"
            }
        };
        out.push_str(&format!(
            "{}{} (line {}): {headline}\n",
            function.label,
            if function.is_async { " [async]" } else { "" },
            line_of(source, function.span.0)
        ));
        for fact in &function.facts {
            let what = match fact.effect {
                Effect::NeverReturns => "never returns (declared `never`)",
                Effect::AlwaysThrows => "always throws an error",
                Effect::MayThrow => "can throw an error",
                Effect::AsyncExecution => "starts async work it does not wait for here",
                Effect::ConsoleOutput => "prints to the console",
                Effect::Network => "makes a network request",
                Effect::FileRead => "reads a file or folder",
                Effect::FileWrite => "writes, changes or deletes a file or folder",
                Effect::InvokesCallbackParam => continue,
            };
            let via = fact
                .via
                .as_deref()
                .map_or(String::new(), |v| format!(", through `{v}`"));
            let maybe = if fact.confidence == Confidence::Possible {
                " (possibly)"
            } else {
                ""
            };
            out.push_str(&format!(
                "  - {what}{maybe}{via}, line {}\n",
                line_of(source, fact.span.0)
            ));
        }
        if function.verdict == Verdict::Unknown
            || (function.verdict == Verdict::Effectful && !function.unknown_because.is_empty())
        {
            let lead = if function.verdict == Verdict::Unknown {
                "unknown: it calls"
            } else {
                "may do more: it also calls"
            };
            for call in function.unknown_because.iter().take(3) {
                let why = match &call.via {
                    Some(name) => format!("`{name}`, whose effects are also unknown"),
                    None => format!("{}, whose effects are not known", text(call.span)),
                };
                out.push_str(&format!(
                    "  - {lead} {why}, line {}\n",
                    line_of(source, call.span.0)
                ));
            }
            if function.unknown_because.len() > 3 {
                out.push_str(&format!(
                    "  - ...and {} more\n",
                    function.unknown_because.len() - 3
                ));
            }
        }
    }
    out.push_str(&format!(
        "\n{} functions: {effectful} with side effects, {none} with none found, {unknown} unknown. \"None found\" is not proof the function is pure.\n",
        all.len()
    ));
    Ok(out)
}
