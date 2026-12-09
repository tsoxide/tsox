use tsox::{CheckOptions, FileId, Severity, UnitContext, Worker};

// Each case is a construct tsox used to report wrongly. Expectations are tsc 6.0.3's.

fn found(source: &str) -> Vec<(usize, u32)> {
    found_with(
        source,
        CheckOptions {
            strict: true,
            no_implicit_any: true,
            ..CheckOptions::default()
        },
    )
}

fn found_with(source: &str, options: CheckOptions) -> Vec<(usize, u32)> {
    let mut worker = Worker::new();
    let ctx = UnitContext::new(FileId::ROOT, "t.ts", source).with_options(options);
    let result = worker.check_unit(&ctx).expect("the unit checks");
    let mut out: Vec<(usize, u32)> = result
        .diagnostics
        .iter()
        .filter(|d| d.severity == Severity::Error)
        .filter_map(|d| {
            let code = d.code.tsc_code()?;
            Some((source[..d.start as usize].matches('\n').count() + 1, code))
        })
        .collect();
    out.sort_unstable();
    out
}

// A literal `undefined` used as an object is "cannot be used here" (TS18050), not "possibly
// undefined" (TS18048): nothing is left to be possibly anything.
#[test]
fn a_literal_undefined_object_is_reported_as_cannot_be_used() {
    assert_eq!(found("undefined.toBAZ();\n"), vec![(1, 18050)]);
}

// `export =` inside an ambient module is a declaration, so the ECMAScript module-format rule
// (TS1203) does not apply to it.
#[test]
fn an_export_assignment_in_an_ambient_module_is_not_a_module_format_error() {
    let source =
        "declare module \"foo\" {\n    export interface x { a: string }\n    export = x;\n}\n";
    assert!(
        found(source).iter().all(|(_, code)| *code != 1203),
        "{:?}",
        found(source)
    );
}

// TS2695 (a side-effect-free comma operand) is reported unless `allowUnreachableCode` is written
// as `true`. An omitted option, which tsox reads as `true`, does not suppress it.
#[test]
fn a_comma_operand_is_reported_unless_allow_unreachable_code_is_explicitly_true() {
    let source = "const a = 1;\nlet s = (\"\", a);\n";
    let omitted = CheckOptions {
        strict: true,
        allow_unreachable_code: true,
        allow_unreachable_code_set: false,
        ..CheckOptions::default()
    };
    assert!(found_with(source, omitted).contains(&(2, 2695)));
    let explicit = CheckOptions {
        allow_unreachable_code_set: true,
        ..omitted
    };
    assert!(
        found_with(source, explicit)
            .iter()
            .all(|(_, code)| *code != 2695),
        "{:?}",
        found_with(source, explicit)
    );
}

// An object literal argument for a union is elaborated against the member it most resembles
// (here `Foo`, which shares both `a` and `b`), so the error is on `b`, a TS2322 on the property,
// and not a TS2345 on the whole argument.
#[test]
fn an_object_literal_for_a_union_is_elaborated_against_its_closest_member() {
    let source = "interface Foo { a: string; b: number }\ninterface Other { c: number }\ndeclare function f(x: Foo | Other): any;\nf({ a: '', b: '' });\n";
    let found = found(source);
    assert!(found.contains(&(4, 2322)), "{found:?}");
    assert!(!found.contains(&(4, 2345)), "{found:?}");
}

// A fresh object literal for a union reports a name no member has as an excess property
// (TS2353) on that name, and not an assignability error for the whole argument. A name some
// member does have is still left to the assignability check.
#[test]
fn an_excess_name_for_a_union_is_reported_on_the_name() {
    let source = "interface Foo { a: string; b: number }\ninterface Other { c: number }\ndeclare function f(x: Foo | Other): any;\nf({ a: '', b: 1, zz: 2 });\nf({ a: '', b: 1 });\n";
    let found = found(source);
    assert!(found.contains(&(4, 2353)), "{found:?}");
    assert!(
        !found.iter().any(|(line, code)| *line == 4 && *code == 2345),
        "{found:?}"
    );
}

// A fresh literal for a generic mapped type with an `as` clause: no key the clause produces is
// the literal's name, so it is an excess property (TS2353), and not an assignability error.
#[test]
fn an_excess_name_for_a_generic_mapped_type_is_reported_on_the_name() {
    let source = "type Model = { a: string; b: number };\ntype MappedModel<S extends string> = { [K in keyof Model as `${K}${S}`]: Model[K] };\nfunction f<T extends string>() {\n    const x: MappedModel<T> = { a: 'test' };\n}\n";
    let found = found(source);
    assert!(found.contains(&(4, 2353)), "{found:?}");
    assert!(
        !found.iter().any(|(line, code)| *line == 4 && *code == 2322),
        "{found:?}"
    );
}

// An object target's excess name is reported on the name, for an argument as for a declaration.
#[test]
fn an_excess_name_for_an_object_argument_is_reported_on_the_name() {
    let source = "declare function g(x: { a: string }): void;\ng({ a: '', b: 1 });\n";
    let found = found(source);
    assert!(found.contains(&(2, 2353)), "{found:?}");
    assert!(
        !found.iter().any(|(line, code)| *line == 2 && *code == 2345),
        "{found:?}"
    );
}

// A literal whose every property fits the union of that property's types is not elaborated: the
// error stays on the whole declaration, as tsc reports it.
#[test]
fn a_literal_that_fits_each_property_of_a_union_is_reported_on_the_whole_value() {
    let source = "declare var s: string | number;\nvar o: { prop: string } | { prop: number } = {\n    prop: s\n};\n";
    let found = found(source);
    assert_eq!(found, vec![(2, 2322)], "{found:?}");
}

// An index of type `any` takes the object's string index (else its number index); it is not an
// implicit-any element access.
#[test]
fn an_any_key_indexes_an_object_with_an_index_signature() {
    let source = "declare var a: any;\ndeclare var m: { [n: string]: number };\nvar x: number | undefined = m[<any>null];\nvar y: number | undefined = m[a];\n";
    let found = found(source);
    assert!(found.is_empty(), "{found:?}");
}
