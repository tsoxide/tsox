#![cfg(feature = "module-resolution")]
#![allow(dead_code)]

use std::fs;
use std::path::{Path, PathBuf};

use tsox::{
    CheckResult, CheckerError, FileOutcome, ModuleGraph, ModuleResolver, ProjectConfig, Severity,
    check_project,
};

// Checks `source` as `a.ts` in a project with the standard library (ES2020), the way a program is
// checked. A unit with no library declares no `String`, `Array` or `Object` members, so tests that
// read library members go through a project. Returns the diagnostics of `a.ts`.
pub fn project_diagnostics(test: &str, source: &str) -> Vec<(Severity, Option<u32>)> {
    // One directory per test: the tests run in parallel, so they cannot share one.
    let root = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("project-{test}"));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).unwrap();
    fs::write(
        root.join("tsconfig.json"),
        r#"{"compilerOptions":{"strict":true,"target":"es2020","lib":["es2020"],"moduleResolution":"node","module":"commonjs"},"files":["a.ts"]}"#,
    )
    .unwrap();
    fs::write(root.join("a.ts"), source).unwrap();
    let config = ProjectConfig::load(root.join("tsconfig.json")).unwrap();
    let resolver = ModuleResolver::with_tsconfig(config.config_file());
    let entries: Vec<_> = config
        .project_entries_with_standard_libraries(&resolver)
        .unwrap()
        .into_iter()
        .map(|path| fs::canonicalize(path).unwrap())
        .collect();
    let graph = ModuleGraph::build(&entries, &resolver)
        .unwrap()
        .with_root(&root)
        .with_config(&config);
    let report = check_project(&graph);
    let mut found = Vec::new();
    for file in &report.files {
        let name = graph
            .files()
            .path(file.file_id)
            .unwrap()
            .file_name()
            .unwrap()
            .to_string_lossy()
            .into_owned();
        if name != "a.ts" {
            continue;
        }
        if let FileOutcome::Checked(diagnostics) = &file.outcome {
            for d in diagnostics {
                found.push((d.severity, d.code.tsc_code()));
            }
        }
    }
    found
}

// The options `TypeChecker::new()` checks under (the comparison harness profile), as a project's
// `compilerOptions`, with the standard library the program would load.
const HARNESS_OPTIONS: &str = r#"{"strict":true,"noUncheckedIndexedAccess":true,"noPropertyAccessFromIndexSignature":true,"allowUnreachableCode":false,"target":"es2020","lib":["es2020"],"moduleResolution":"node","module":"commonjs"}"#;

// Checks `source` as the file `file_name` of a project with the standard library, under the
// harness options, and returns what a one-shot check returns. A test that reads library members
// goes through here: a single file checked alone has no library, so `String` and `Array` have
// no members there.
pub fn check_source(source: &str, file_name: &str) -> Result<CheckResult, CheckerError> {
    check_source_under(source, file_name, HARNESS_OPTIONS)
}

// The same check under explicit `CheckOptions`: every option the tsconfig can name is written, so
// the project starts from exactly these values (not from TypeScript's defaults). The options the
// tsconfig cannot express (the module and resolution modes) stay as the harness has them.
pub fn check_source_with(
    source: &str,
    file_name: &str,
    options: tsox::CheckOptions,
) -> Result<CheckResult, CheckerError> {
    let flag = |on: bool| if on { "true" } else { "false" };
    let compiler_options = format!(
        r#"{{"strict":{},"noImplicitAny":{},"noImplicitThis":{},"strictNullChecks":{},"strictFunctionTypes":{},"strictBindCallApply":{},"strictPropertyInitialization":{},"alwaysStrict":{},"strictBuiltinIteratorReturn":{},"noUncheckedIndexedAccess":{},"allowUnreachableCode":{},"useUnknownInCatchVariables":{},"exactOptionalPropertyTypes":{},"noPropertyAccessFromIndexSignature":{},"noImplicitOverride":{},"noImplicitReturns":{},"noFallthroughCasesInSwitch":{},"experimentalDecorators":{},"target":"es2020","lib":["es2020"],"moduleResolution":"node","module":"commonjs"}}"#,
        flag(options.strict),
        flag(options.no_implicit_any),
        flag(options.no_implicit_this),
        flag(options.strict_null_checks),
        flag(options.strict_function_types),
        flag(options.strict_bind_call_apply),
        flag(options.strict_property_initialization),
        flag(options.always_strict),
        flag(options.strict_builtin_iterator_return),
        flag(options.no_unchecked_indexed_access),
        flag(options.allow_unreachable_code),
        flag(options.use_unknown_in_catch_variables),
        flag(options.exact_optional_property_types),
        flag(options.no_property_access_from_index_signature),
        flag(options.no_implicit_override),
        flag(options.no_implicit_returns),
        flag(options.no_fallthrough_cases_in_switch),
        flag(options.experimental_decorators),
    );
    check_source_under(source, file_name, &compiler_options)
}

fn check_source_under(
    source: &str,
    file_name: &str,
    compiler_options: &str,
) -> Result<CheckResult, CheckerError> {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    std::hash::Hash::hash(source, &mut hasher);
    std::hash::Hash::hash(file_name, &mut hasher);
    std::hash::Hash::hash(compiler_options, &mut hasher);
    // One directory per check: the tests run in parallel, so they cannot share one.
    let root = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("check-{:x}", std::hash::Hasher::finish(&hasher)));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).unwrap();
    fs::write(
        root.join("tsconfig.json"),
        format!(r#"{{"compilerOptions":{compiler_options},"files":["{file_name}"]}}"#),
    )
    .unwrap();
    let path = root.join(file_name);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(&path, source).unwrap();
    let config = ProjectConfig::load(root.join("tsconfig.json")).unwrap();
    let resolver = ModuleResolver::with_tsconfig(config.config_file());
    let entries: Vec<_> = config
        .project_entries_with_standard_libraries(&resolver)
        .unwrap()
        .into_iter()
        .map(|entry| fs::canonicalize(entry).unwrap())
        .collect();
    let graph = ModuleGraph::build(&entries, &resolver)
        .unwrap()
        .with_root(&root)
        .with_config(&config);
    let report = check_project(&graph);
    for file in report.files {
        let is_ours = graph
            .files()
            .path(file.file_id)
            .is_some_and(|p| p.ends_with(file_name));
        if !is_ours {
            continue;
        }
        return match file.outcome {
            FileOutcome::Checked(diagnostics) => Ok(CheckResult { diagnostics }),
            FileOutcome::CheckFailed(error) => Err(error),
            FileOutcome::ReadFailed(message) => panic!("{message}"),
        };
    }
    panic!("{file_name} is not part of the project");
}

// A project graph over `files` (paths under `root`) with the standard library, under the harness
// options: for a test that checks several files together.
pub fn project_graph(root: &Path, files: &[PathBuf]) -> ModuleGraph {
    let names: Vec<String> = files
        .iter()
        .map(|file| {
            format!(
                "\"{}\"",
                file.strip_prefix(root)
                    .unwrap()
                    .to_string_lossy()
                    .replace('\\', "/")
            )
        })
        .collect();
    fs::write(
        root.join("tsconfig.json"),
        format!(
            r#"{{"compilerOptions":{HARNESS_OPTIONS},"files":[{}]}}"#,
            names.join(",")
        ),
    )
    .unwrap();
    let config = ProjectConfig::load(root.join("tsconfig.json")).unwrap();
    let resolver = ModuleResolver::with_tsconfig(config.config_file());
    let entries: Vec<_> = config
        .project_entries_with_standard_libraries(&resolver)
        .unwrap()
        .into_iter()
        .map(|entry| fs::canonicalize(entry).unwrap())
        .collect();
    ModuleGraph::build(&entries, &resolver)
        .unwrap()
        .with_root(root)
        .with_config(&config)
}

// The unit API the tests used before the library was loaded for them. A unit is checked as a
// project with the standard library (`check_source`); the options a test passes are the harness
// options, which is what `CheckOptions::default()` is.
pub struct UnitContext<'a> {
    name: &'a str,
    source: &'a str,
}

impl<'a> UnitContext<'a> {
    pub fn new(_file: tsox::FileId, name: &'a str, source: &'a str) -> Self {
        Self { name, source }
    }

    pub fn with_options(self, _options: tsox::CheckOptions) -> Self {
        self
    }
}

pub struct Worker;

impl Worker {
    pub fn new() -> Self {
        Self
    }

    pub fn check_unit(&mut self, ctx: &UnitContext<'_>) -> Result<CheckResult, CheckerError> {
        check_source(ctx.source, ctx.name)
    }
}
