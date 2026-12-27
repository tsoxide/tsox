// Derives the two global-name lists from the vendored library files, so no name list is kept
// by hand: `LIB_GLOBAL_TYPES` (every type name the default ES2020 libraries declare) and
// `DOM_ONLY_GLOBALS` (names only the DOM-family files declare). Both are sorted.
use std::{collections::BTreeSet, env, fs, path::Path};

const DOM_FAMILY: [&str; 5] = [
    "dom",
    "dom.iterable",
    "dom.asynciterable",
    "webworker.importscripts",
    "scripthost",
];

fn is_es(name: &str) -> bool {
    let Some(rest) = name.strip_prefix("es") else {
        return false;
    };
    let year = rest.split('.').next().unwrap_or("");
    matches!(
        year,
        "5" | "2015" | "2016" | "2017" | "2018" | "2019" | "2020"
    ) && !name.ends_with(".full")
}

// The name a top-level declaration line introduces, if it is a type or a value declaration.
fn declared(line: &str, types_only: bool) -> Option<&str> {
    let line = line.strip_prefix("declare ").unwrap_or(line);
    let mut words = line
        .strip_prefix("abstract ")
        .unwrap_or(line)
        .split_whitespace();
    let kind = words.next()?;
    let ok = match kind {
        "interface" | "type" | "class" | "enum" => true,
        "var" | "let" | "const" | "function" | "namespace" => !types_only,
        _ => false,
    };
    let name = words.next()?;
    let end = name
        .find(|c: char| !(c.is_alphanumeric() || c == '_' || c == '$'))
        .unwrap_or(name.len());
    (ok && end > 0).then(|| &name[..end])
}

fn names(text: &str, types_only: bool) -> BTreeSet<String> {
    text.lines()
        .filter(|l| !l.starts_with(char::is_whitespace))
        .filter_map(|l| declared(l, types_only).map(str::to_owned))
        .collect()
}

// The names a top-level declaration gives a value: what an expression can refer to.
fn value_names(text: &str) -> impl Iterator<Item = String> + '_ {
    text.lines()
        .filter(|l| !l.starts_with(char::is_whitespace))
        .filter_map(|l| {
            let rest = l.strip_prefix("declare ").unwrap_or(l);
            let kind = rest.split_whitespace().next()?;
            matches!(
                kind,
                "var" | "let" | "const" | "function" | "class" | "namespace"
            )
            .then(|| declared(l, false).map(str::to_owned))?
        })
}

fn emit(out: &Path, file: &str, ident: &str, set: &BTreeSet<String>) {
    let mut s = format!("pub(crate) static {ident}: &[&str] = &[\n");
    for n in set {
        s.push_str(&format!("    {n:?},\n"));
    }
    s.push_str("];\n");
    fs::write(out.join(file), s).unwrap();
}

fn main() {
    println!("cargo:rerun-if-changed=lib");
    let dir = Path::new("lib/typescript-6.0.3");
    let (mut es_all, mut dom_all, mut types) = (BTreeSet::new(), BTreeSet::new(), BTreeSet::new());
    let mut dom_values = BTreeSet::new();
    let mut es_values = BTreeSet::new();
    let mut later = BTreeSet::new();
    for entry in fs::read_dir(dir).unwrap() {
        let file = entry.unwrap().file_name().into_string().unwrap();
        let Some(stem) = file
            .strip_prefix("lib.")
            .and_then(|f| f.strip_suffix(".d.ts"))
        else {
            continue;
        };
        // Names only a library after ES2020 declares: known names, not misspellings.
        if stem.starts_with("es") && !is_es(stem) && !stem.ends_with(".full") {
            let text = fs::read_to_string(dir.join(&file)).unwrap();
            later.extend(names(&text, false));
            // tsc 6.0's default target is ES2025, so these values are in its default library.
            if !stem.starts_with("esnext") {
                es_values.extend(value_names(&text));
            }
        }
        let dom = DOM_FAMILY.contains(&stem);
        if !(dom || is_es(stem) || stem == "decorators" || stem == "decorators.legacy") {
            continue;
        }
        let text = fs::read_to_string(dir.join(&file)).unwrap();
        types.extend(names(&text, true));
        if dom {
            dom_all.extend(names(&text, false));
            // The worker and script-host files are not part of the default libraries.
            if stem.starts_with("dom") {
                dom_values.extend(value_names(&text));
            }
        } else if is_es(stem) {
            es_all.extend(names(&text, false));
            es_values.extend(value_names(&text));
        }
    }
    let dom_only: BTreeSet<String> = dom_all.difference(&es_all).cloned().collect();
    let out = std::path::PathBuf::from(env::var("OUT_DIR").unwrap());
    emit(&out, "lib_global_types.rs", "LIB_GLOBAL_TYPES", &types);
    emit(&out, "dom_only_globals.rs", "DOM_ONLY_GLOBALS", &dom_only);
    emit(
        &out,
        "dom_value_globals.rs",
        "DOM_VALUE_GLOBALS",
        &dom_values,
    );
    // What tsc's default library (ES2025 plus DOM) declares as a value: the names a standalone
    // check accepts without any library loaded.
    let default_values: BTreeSet<String> = es_values.union(&dom_values).cloned().collect();
    emit(
        &out,
        "default_lib_value_globals.rs",
        "DEFAULT_LIB_VALUE_GLOBALS",
        &default_values,
    );
    let later: BTreeSet<String> = later.difference(&es_all).cloned().collect();
    emit(&out, "later_es_globals.rs", "LATER_ES_GLOBALS", &later);
}
