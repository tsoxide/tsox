#![cfg(feature = "module-resolution")]

use std::fs;
use std::path::{Path, PathBuf};

use tsox::{
    CheckOptions, FileId, FileOutcome, ModuleGraph, ModuleResolver, ProjectConfig, UnitContext,
    Worker, check_project,
};

// Problem: the checker had one fixed behavior, so a tsconfig that turned off
// `noUncheckedIndexedAccess` or turned on `allowUnreachableCode` or
// `useUnknownInCatchVariables` changed nothing.
// Picked: direct/single-file checks retain the comparison-harness profile, while an actual
// tsconfig starts from TypeScript defaults and derives strict sub-options from `strict`.
// Now: the tests below pin the default, each override, and the path from a tsconfig.

const INDEXED: &str = "const xs: number[] = [1];\nconst n: number = xs[0];\n";
const UNREACHABLE: &str = "function f(): number {\n  return 1;\n  const x = 2;\n}\n";
const CATCH: &str = "try {\n  throw 1;\n} catch (e) {\n  const n: number = e;\n}\n";

fn count(source: &str, options: CheckOptions) -> usize {
    let mut worker = Worker::new();
    let ctx = UnitContext::new(FileId::ROOT, "t.ts", source).with_options(options);
    worker
        .check_unit(&ctx)
        .expect("the unit checks")
        .diagnostics
        .iter()
        .filter(|d| d.severity == tsox::Severity::Error)
        .count()
}

#[test]
fn the_direct_check_default_keeps_the_comparison_harness_profile() {
    let defaults = CheckOptions::default();
    assert_eq!(count(INDEXED, defaults), 1, "xs[0] is number | undefined");
    assert_eq!(count(UNREACHABLE, defaults), 1, "dead code is reported");
    assert_eq!(
        count(CATCH, defaults),
        0,
        "the compatibility profile keeps catch as any"
    );
}

#[test]
fn explicit_typescript_defaults_do_not_enable_harness_extras() {
    let defaults = CheckOptions::typescript_defaults();
    assert_eq!(
        count(INDEXED, defaults),
        0,
        "noUncheckedIndexedAccess defaults to false"
    );
    assert_eq!(
        count(UNREACHABLE, defaults),
        0,
        "omitted allowUnreachableCode suppresses diagnostics"
    );
    assert_eq!(count(CATCH, defaults), 0, "strict defaults to false");
}

#[test]
fn indexed_access_without_undefined_when_the_option_is_off() {
    let options = CheckOptions {
        no_unchecked_indexed_access: false,
        ..CheckOptions::default()
    };
    assert_eq!(count(INDEXED, options), 0);
}

#[test]
fn unreachable_code_is_allowed_when_the_option_says_so() {
    let options = CheckOptions {
        allow_unreachable_code: true,
        ..CheckOptions::default()
    };
    assert_eq!(count(UNREACHABLE, options), 0);
}

#[test]
fn a_catch_variable_is_unknown_when_the_option_says_so() {
    let options = CheckOptions {
        use_unknown_in_catch_variables: true,
        ..CheckOptions::default()
    };
    assert_eq!(
        count(CATCH, options),
        1,
        "unknown is not assignable to number"
    );
}

struct Project {
    root: PathBuf,
}

impl Project {
    fn new(test: &str, tsconfig: &str, source: &str) -> Self {
        let root = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("check-options-{test}"));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join("tsconfig.json"), tsconfig).unwrap();
        fs::write(root.join("main.ts"), source).unwrap();
        Self { root }
    }

    fn errors(&self) -> usize {
        let config = ProjectConfig::load(self.root.join("tsconfig.json")).expect("config loads");
        let entries = config.entry_files();
        let resolver = ModuleResolver::with_tsconfig(config.config_file());
        let graph = ModuleGraph::build(&entries, &resolver)
            .expect("graph builds")
            .with_root(config.root().to_path_buf())
            .with_config(&config);
        let report = check_project(&graph);
        report
            .files
            .iter()
            .map(|file| match &file.outcome {
                FileOutcome::Checked(diagnostics) => diagnostics
                    .iter()
                    .filter(|d| d.severity == tsox::Severity::Error)
                    .count(),
                _ => 0,
            })
            .sum()
    }
}

#[test]
fn an_empty_tsconfig_uses_typescript_compiler_defaults() {
    assert_eq!(Project::new("empty", "{}", INDEXED).errors(), 0);
    assert_eq!(Project::new("empty-dead", "{}", UNREACHABLE).errors(), 0);
    assert_eq!(Project::new("empty-catch", "{}", CATCH).errors(), 0);
}

#[test]
fn strict_derives_its_sub_options_and_explicit_values_win() {
    let strict = r#"{"compilerOptions":{"strict":true}}"#;
    assert_eq!(Project::new("strict-catch", strict, CATCH).errors(), 1);

    let overridden = r#"{"compilerOptions":{"strict":true,"useUnknownInCatchVariables":false}}"#;
    assert_eq!(
        Project::new("strict-catch-override", overridden, CATCH).errors(),
        0
    );
}

#[test]
fn strict_derives_the_individual_strict_flags_but_explicit_values_win() {
    let root = Path::new(env!("CARGO_TARGET_TMPDIR")).join("effective-strict-options");
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).unwrap();
    let config_path = root.join("tsconfig.json");
    fs::write(
        &config_path,
        r#"{"compilerOptions":{"strict":true,"strictNullChecks":false,"noImplicitAny":false,"exactOptionalPropertyTypes":true}}"#,
    )
    .unwrap();

    let config = ProjectConfig::load(config_path).unwrap();
    let options = config.effective_compiler_options().check;
    assert!(options.strict);
    assert!(
        !options.strict_null_checks,
        "explicit false overrides strict"
    );
    assert!(!options.no_implicit_any, "explicit false overrides strict");
    assert!(options.no_implicit_this);
    assert!(options.strict_function_types);
    assert!(options.strict_bind_call_apply);
    assert!(options.strict_property_initialization);
    assert!(options.always_strict);
    assert!(options.strict_builtin_iterator_return);
    assert!(options.use_unknown_in_catch_variables);
    assert!(options.exact_optional_property_types);
    assert!(!options.no_unchecked_indexed_access);
    assert!(options.allow_unreachable_code);
}

#[test]
fn target_libraries_and_library_check_flags_are_preserved_in_effective_options() {
    let root = Path::new(env!("CARGO_TARGET_TMPDIR")).join("effective-options-shape");
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).unwrap();
    let config_path = root.join("tsconfig.json");
    fs::write(
        &config_path,
        r#"{"compilerOptions":{"target":"ES2022","lib":["ES2022","DOM"],"noLib":true,"skipLibCheck":true}}"#,
    )
    .unwrap();

    let config = ProjectConfig::load(config_path).unwrap();
    let options = config.effective_compiler_options();
    assert_eq!(options.target, tsox::ScriptTarget::Es2022);
    assert_eq!(
        options.lib,
        Some(vec!["es2022".to_owned(), "dom".to_owned()])
    );
    assert!(options.no_lib);
    assert!(options.skip_lib_check);
}

#[test]
fn a_tsconfig_key_reaches_the_checker() {
    let off = r#"{"compilerOptions":{"noUncheckedIndexedAccess":false}}"#;
    assert_eq!(Project::new("indexed-off", off, INDEXED).errors(), 0);
    let on = r#"{"compilerOptions":{"noUncheckedIndexedAccess":true,"strictNullChecks":true}}"#;
    assert_eq!(Project::new("indexed-on", on, INDEXED).errors(), 1);
    let allow = r#"{"compilerOptions":{"allowUnreachableCode":true}}"#;
    assert_eq!(Project::new("dead-allowed", allow, UNREACHABLE).errors(), 0);
    let disallow = r#"{"compilerOptions":{"allowUnreachableCode":false}}"#;
    assert_eq!(
        Project::new("dead-reported", disallow, UNREACHABLE).errors(),
        1
    );
    let unknown = r#"{"compilerOptions":{"useUnknownInCatchVariables":true}}"#;
    assert_eq!(Project::new("catch-unknown", unknown, CATCH).errors(), 1);
}

#[test]
fn an_extended_config_key_applies() {
    let project = Project::new("extends", r#"{"extends":"./base.json"}"#, INDEXED);
    fs::write(
        project.root.join("base.json"),
        r#"{"compilerOptions":{"noUncheckedIndexedAccess":true,"strictNullChecks":true}}"#,
    )
    .unwrap();
    assert_eq!(project.errors(), 1);
}

// Problem: `const {a} = record` with `noPropertyAccessFromIndexSignature` was reported (TS4111),
// but tsc reports only a written `.a`.
#[test]
fn a_destructured_name_is_not_a_dot_access_of_an_index_signature() {
    let options = CheckOptions {
        no_property_access_from_index_signature: true,
        ..CheckOptions::default()
    };
    let destructured =
        "declare const o: Record<string, unknown>;\nconst { a } = o;\nexport { a };\n";
    let dotted = "declare const o: Record<string, unknown>;\nexport const b = o.b;\n";
    assert_eq!(count(destructured, options), 0);
    assert_eq!(count(dotted, options), 1);
}

// Problem: `interface M extends Array<string> { 0: string }` had no numeric index and no array
// members, so `m[i]` and `m.length` were reported although tsc accepts them.
#[test]
fn an_interface_that_extends_an_array_is_indexable_and_has_a_length() {
    let source = "interface M extends Array<string> { index?: number; 0: string }\n\
                  declare const m: M;\nexport const a: string = m[1]!;\nexport const n: number = m.length;\n";
    assert_eq!(count(source, CheckOptions::default()), 0);
}

// Problem: an index signature did not survive the export of its interface or alias, so across
// files `r["x"]` on `{ [k: string]: number }` was reported as an implicit any, and a wrong
// assignment through `[k: number]` was not reported.
#[test]
fn an_index_signature_survives_the_export_across_files() {
    let project = Project::new(
        "export-index",
        r#"{"compilerOptions":{"strict":true},"files":["main.ts","a.ts"]}"#,
        "import { R, T } from \"./a\";\ndeclare const r: R;\ndeclare const t: T;\nexport const s: string = r[\"foo\"];\nexport const n: number = t[1];\n",
    );
    fs::write(
        project.root.join("a.ts"),
        "export interface R { [k: string]: number }\nexport type T = { [k: number]: string };\n",
    )
    .unwrap();
    // Two assignment errors, and no implicit-any error on the indexing.
    assert_eq!(project.errors(), 2);
}

// Problem: `strictNullChecks` was stored and never read, so a project that turned it off still
// got "Type 'null' is not assignable", "'x' is possibly 'undefined'" and uninitialized-property
// errors, none of which tsc reports there.
// Picked: with the option off `null` and `undefined` are subtypes of every type but `never`
// (an arena flag the checker sets per file, from the option), the possibly-null reports are not
// made, and `strictPropertyInitialization` needs `strictNullChecks` as in tsc.
// Now: the tests below pin the three, and that the checks stay on when the option is on.

const NULLISH: &str = "export const s: string = null;\n\
    declare const m: string | undefined;\n\
    export const l = m.length;\n\
    declare const o: { a: string } | null;\n\
    export const a = o.a;\n\
    export class C { p: string; }\n";

#[test]
fn null_checks_are_reported_when_strict_null_checks_is_on() {
    let on = CheckOptions {
        strict_null_checks: true,
        ..CheckOptions::default()
    };
    assert_eq!(count(NULLISH, on), 4);
}

#[test]
fn null_and_undefined_are_in_every_type_when_strict_null_checks_is_off() {
    let off = CheckOptions {
        strict_null_checks: false,
        ..CheckOptions::default()
    };
    assert_eq!(count(NULLISH, off), 0);
    let never = "declare const n: never;\nexport const x: never = null;\n";
    assert_eq!(count(never, off), 1, "null is still not a never");
}

#[test]
fn property_initialization_needs_strict_null_checks() {
    let source = "export class C { p: string; }\n";
    let init_only = CheckOptions {
        strict_null_checks: false,
        strict_property_initialization: true,
        ..CheckOptions::default()
    };
    assert_eq!(count(source, init_only), 0);
    let both = CheckOptions {
        strict_null_checks: true,
        strict_property_initialization: true,
        ..CheckOptions::default()
    };
    assert_eq!(count(source, both), 1);
    let neither = CheckOptions {
        strict_null_checks: true,
        strict_property_initialization: false,
        ..CheckOptions::default()
    };
    assert_eq!(count(source, neither), 0);
}

// Problem: `strictFunctionTypes` was read nowhere, so a project with it off was held to
// contravariant parameters, which tsc only applies when it is on.
// Picked: an arena flag set per file from the option; function parameters are compared in either
// direction when it is off (methods always were).
const FUNCTION_PARAMS: &str = "declare let wide: (x: string | number) => void;\n\
    declare let narrow: (x: string) => void;\n\
    export const a: (x: string) => void = wide;\n\
    export const b: (x: string | number) => void = narrow;\n";

#[test]
fn function_parameters_are_contravariant_only_with_strict_function_types() {
    let on = CheckOptions {
        strict_function_types: true,
        ..CheckOptions::default()
    };
    assert_eq!(count(FUNCTION_PARAMS, on), 1, "`narrow` is not a `wide`");
    let off = CheckOptions {
        strict_function_types: false,
        ..CheckOptions::default()
    };
    assert_eq!(count(FUNCTION_PARAMS, off), 0, "bivariant parameters");
}

// `noImplicitAny` off: the implicit-any reports (parameters, variables, members) are not made.
#[test]
fn implicit_any_is_reported_only_with_no_implicit_any() {
    let source = "export function f(x) { return x; }\nexport let h;\nexport class K { p; }\n";
    let on = CheckOptions {
        no_implicit_any: true,
        ..CheckOptions::default()
    };
    assert_eq!(count(source, on), 3);
    let off = CheckOptions {
        no_implicit_any: false,
        ..CheckOptions::default()
    };
    assert_eq!(count(source, off), 0);
}

// Problem: `class C<T> extends T {}` in a project where a global `interface T` is declared in two
// other files overflowed the stack (`without_private_names` followed an intersection that reaches
// itself), found by checking a corpus part as one project.
// Picked: the walk is bounded.
// Now: the project below checks and exits normally.
#[test]
fn a_class_extending_a_type_parameter_named_like_a_split_global_interface_checks() {
    let project = Project::new(
        "split-global-t",
        r#"{"files":["main.ts","b.ts","c.ts"]}"#,
        "class C<T> extends T { }\n",
    );
    fs::write(
        project.root.join("b.ts"),
        "interface T { (x: number): void; }\n",
    )
    .unwrap();
    fs::write(
        project.root.join("c.ts"),
        "interface T { f(x: number): void; }\n",
    )
    .unwrap();
    let _ = project.errors();
}
