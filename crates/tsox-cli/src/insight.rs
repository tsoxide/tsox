// `tsox inspect`: questions about what a file's items are and what an edit affects. It reads the
// item tree (`tsox::inspect`) and decides nothing about what the checker reports.
//
//   tsox inspect outline <file>             items with kind and hashes
//   tsox inspect deps <file> <item>         what <item> reads, and what reads it (transitively)
//   tsox inspect diff <old-file> <new-file> what an edit changes, and what must be checked again

use std::fs;
use std::process::ExitCode;

use tsox::inspect as insight;
use tsox::inspect::{Item, ItemKind};

const USAGE: &str = "usage:\n  tsox inspect <file> [--hashes]\n  tsox inspect impact <old-file> <new-file> --project <tsconfig.json>\n  tsox inspect <old-file> <new-file> [importer...]\n  tsox inspect outline <file> [--hashes]\n  tsox inspect deps <file> <item>\n  tsox inspect diff <old-file> <new-file>\n  tsox inspect impact <old-file> <new-file> <other-file>...\n";

/// The files that depend on `edited` through the project's module graph, nearest first. Each one is
/// found by the resolver that the project itself uses, not by comparing path strings.
fn project_importers(config_file: &str, edited: &str) -> Result<Vec<String>, String> {
    let config_path =
        std::fs::canonicalize(config_file).map_err(|e| format!("{config_file}: {e}"))?;
    let config =
        tsox::ProjectConfig::load(&config_path).map_err(|e| format!("{config_file}: {e}"))?;
    let entries = config.entry_files();
    let resolver = tsox::ModuleResolver::with_tsconfig(config.config_file());
    let graph = tsox::ModuleGraph::build(&entries, &resolver)
        .map_err(|e| format!("{config_file}: {e}"))?
        .with_root(config.root().to_path_buf())
        .with_config(&config);
    let edited_path = std::fs::canonicalize(edited).map_err(|e| format!("{edited}: {e}"))?;
    let files = graph.files();
    let start = files
        .id(&edited_path)
        .ok_or_else(|| format!("{edited} is not a file of {config_file}"))?;
    let mut seen = std::collections::BTreeSet::from([start]);
    let mut queue = std::collections::VecDeque::from([start]);
    let mut importers = Vec::new();
    while let Some(id) = queue.pop_front() {
        for &dependent in graph.dependents(id) {
            if seen.insert(dependent) {
                if let Some(path) = files.path(dependent) {
                    importers.push(path.display().to_string());
                }
                queue.push_back(dependent);
            }
        }
    }
    Ok(importers)
}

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
        ["deps", file, item] => items(file).map(|items| deps(&items, item)),
        ["diff", old, new] => items(old).and_then(|old| items(new).map(|new| diff(&old, &new))),
        ["impact", old, new, "--project", config] => std::fs::canonicalize(new)
            .map_err(|e| format!("{new}: {e}"))
            .and_then(|new_path| {
                let new_path = new_path.display().to_string();
                project_importers(config, &new_path).and_then(|others| {
                    let others: Vec<&str> = others.iter().map(String::as_str).collect();
                    impact(old, &new_path, &others)
                })
            }),
        ["impact", old, new, others @ ..] if !others.is_empty() => impact(old, new, others),
        [file] | [file, "--hashes"] if !is_question(file) => {
            read(file).and_then(|(source, items)| whole_file(file, &source, &items))
        }
        [old, new, others @ ..] if !is_question(old) => two_files(old, new, others),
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

fn is_question(word: &str) -> bool {
    matches!(word, "outline" | "deps" | "diff" | "impact")
}

fn refs(names: &[Box<str>]) -> String {
    if names.is_empty() {
        "none".to_string()
    } else {
        names
            .iter()
            .map(|n| n.as_ref())
            .collect::<Vec<_>>()
            .join(", ")
    }
}

fn names_or_none(names: &[String]) -> String {
    if names.is_empty() {
        "none".to_string()
    } else {
        names
            .iter()
            .map(|name| shown(name))
            .collect::<Vec<_>>()
            .join(", ")
    }
}

/// The whole of one file: every item with its references, identity and dependents; its imports;
/// and the reader index. All of it, in one view.
fn whole_file(file: &str, source: &str, items: &[Item]) -> Result<String, String> {
    let mut out = format!("== Items ({})\n", items.len());
    for item in items {
        let label = item.label();
        let first = line_of(source, item.span.0);
        let last = line_of(source, item.span.1.saturating_sub(1));
        let lines = if first == last {
            format!("line {first}")
        } else {
            format!("lines {first}-{last}")
        };
        let scope = if item.exported { "exported" } else { "local" };
        let heading = if label.starts_with("<statement>") {
            "top-level statement".to_string()
        } else {
            format!("{} {}", kind(item.kind), label)
        };
        out.push_str(&format!("{heading}  ({scope}, {lines})\n"));
        out.push_str(&format!("    id: {}\n", insight::short_id(item.id)));
        out.push_str(&format!(
            "    signature refs: {}\n",
            refs(&item.signature_refs)
        ));
        out.push_str(&format!("    body refs: {}\n", refs(&item.body_refs)));
        out.push_str(&format!(
            "    identity: signature {:08x}, body {:08x}\n",
            item.signature as u32, item.body as u32
        ));
        let top = item.path[0].to_string();
        let (_, read_by) = insight::neighbours(items, &top);
        out.push_str(&format!("    used by: {}\n", names_or_none(&read_by)));
        out.push_str(&format!(
            "    a change affects: {}\n",
            names_or_none(&insight::dependents(items, &top))
        ));
    }
    let imports = insight::imports_of_source(source, file).map_err(|e| format!("{file}: {e}"))?;
    out.push_str(&format!("\n== Imports ({})\n", imports.len()));
    for import in &imports {
        out.push_str(&format!(
            "    {} <- {} from \"{}\"\n",
            import.local, import.imported, import.specifier
        ));
    }
    out.push_str("\n== Reader index\n");
    let names: std::collections::BTreeSet<String> =
        items.iter().map(|item| item.path[0].to_string()).collect();
    for name in names {
        let (_, read_by) = insight::neighbours(items, &name);
        out.push_str(&format!(
            "    {} <- {}\n",
            shown(&name),
            names_or_none(&read_by)
        ));
    }
    Ok(out)
}

/// What changed between two versions of a file, and, when importers are given, what must be
/// re-checked because of it.
fn two_files(old: &str, new: &str, others: &[&str]) -> Result<String, String> {
    let old_items = items(old)?;
    let new_items = items(new)?;
    let mut out = diff(&old_items, &new_items);
    if others.is_empty() {
        out.push_str(
            "no importers given: add the files that import it to see what must be re-checked\n",
        );
    } else {
        out.push_str(&impact(old, new, others)?);
    }
    Ok(out)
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
        out.push_str(&format!("    id: {}\n", insight::short_id(item.id)));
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
    let names: Vec<String> = names.iter().map(|name| shown(name)).collect();
    let names = &names[..];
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
    let mut direct_hits = 0usize;
    let mut visited: std::collections::BTreeSet<PathBuf> =
        std::collections::BTreeSet::from([target.clone()]);
    let mut queue: std::collections::VecDeque<(PathBuf, String, Vec<String>)> =
        std::collections::VecDeque::from([(target.clone(), new.to_string(), changed.clone())]);
    while let Some((edited, edited_name, names)) = queue.pop_front() {
        for other in others {
            let other_path = normal(Path::new(other));
            if visited.contains(&other_path) {
                continue;
            }
            let (source, items) = read(other)?;
            let imports =
                insight::imports_of_source(&source, other).map_err(|e| format!("{other}: {e}"))?;
            let dir = Path::new(other).parent().unwrap_or(Path::new(""));
            let hits = std::cell::Cell::new(0usize);
            let affected = insight::impacted(&items, &imports, &names, |specifier| {
                let matched = specifier.starts_with('.') && normal(&dir.join(specifier)) == edited;
                if matched {
                    hits.set(hits.get() + 1);
                }
                matched
            });
            if hits.get() == 0 {
                continue;
            }
            if edited == target {
                direct_hits += hits.get();
            }
            if affected.is_empty() {
                continue;
            }
            visited.insert(other_path.clone());
            out.push_str(&list(
                &format!("re-check in {other} (because {edited_name} changed)"),
                &affected,
            ));
            let next: Vec<String> = items
                .iter()
                .filter(|item| item.exported && affected.contains(&item.label()))
                .map(|item| item.label())
                .collect();
            if !next.is_empty() {
                queue.push_back((other_path, other.to_string(), next));
            }
        }
    }
    if !changed.is_empty() && direct_hits == 0 {
        out.push_str(&format!(
            "note: no other file imports {} by a path that resolves to it. Importers are matched by the edited file's path, so check that the edited file sits where they import it.\n",
            target.display()
        ));
    }
    Ok(out)
}

// Each function in a sentence a reader can take in at a glance: what it does beyond returning,
// where, and (when nothing is known) which call stops us from saying.
