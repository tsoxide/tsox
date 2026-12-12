//! Which newer `lib` declares a member a global type does not have here (TS2550). tsc reads
//! this from the library files themselves, so it is read from the vendored files too: the
//! interface of each library version is parsed once, on the first error that asks for it.

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

use oxc_allocator::Allocator;
use oxc_ast::ast::{PropertyKey, Statement, TSSignature};
use oxc_parser::Parser;
use oxc_span::SourceType;

// The members each library version adds to `container`, in the order the versions come.
type Versions = Vec<(String, Vec<String>)>;

static CACHE: OnceLock<Mutex<HashMap<String, Versions>>> = OnceLock::new();

// The first library version, in dependency order, that declares `member` on `container`. A
// member the selected libraries already have is never asked about, so the first hit is the lib
// tsc names.
pub(in crate::bridge) fn newer_lib_declaring(container: &str, member: &str) -> Option<String> {
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    let versions = {
        let mut cache = cache.lock().ok()?;
        cache
            .entry(container.to_string())
            .or_insert_with(|| versions_declaring(container))
            .clone()
    };
    versions
        .into_iter()
        .find(|(_, members)| members.iter().any(|name| name == member))
        .map(|(version, _)| version)
}

// Each library version (`es2015`, `esnext`, …) with the members its files add to `container`.
// Decorator and legacy files are not versions tsc names, so they are left out.
fn versions_declaring(container: &str) -> Versions {
    let mut versions: Versions = Vec::new();
    for name in tsox_base::standard_lib::esnext_library_names() {
        let version = name.split('.').next().unwrap_or(&name).to_string();
        if !is_version(&version) {
            continue;
        }
        let members = library_members(&name, container);
        match versions.iter_mut().find(|(known, _)| *known == version) {
            Some((_, collected)) => collected.extend(members),
            None => versions.push((version, members)),
        }
    }
    versions
}

fn is_version(name: &str) -> bool {
    name == "esnext"
        || (name.len() == 6
            && name.starts_with("es")
            && name[2..].chars().all(|c| c.is_ascii_digit()))
}

// The member names one library file declares in its `interface container`.
fn library_members(library: &str, container: &str) -> Vec<String> {
    let Ok(path) = tsox_base::standard_lib::resolve_library_reference(library) else {
        return Vec::new();
    };
    let Ok(source) = std::fs::read_to_string(&path) else {
        return Vec::new();
    };
    let allocator = Allocator::default();
    let parsed = Parser::new(&allocator, &source, SourceType::d_ts()).parse();
    let mut names = Vec::new();
    for statement in &parsed.program.body {
        let Statement::TSInterfaceDeclaration(declaration) = statement else {
            continue;
        };
        if declaration.id.name.as_str() != container {
            continue;
        }
        for signature in &declaration.body.body {
            let key = match signature {
                TSSignature::TSPropertySignature(property) => &property.key,
                TSSignature::TSMethodSignature(method) => &method.key,
                _ => continue,
            };
            if let Some(name) = member_name(key) {
                names.push(name);
            }
        }
    }
    names
}

fn member_name(key: &PropertyKey<'_>) -> Option<String> {
    key.static_name().map(|name| name.into_owned())
}
