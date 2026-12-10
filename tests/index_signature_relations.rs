use tsox::{CheckOptions, FileId, Severity, UnitContext, Worker};

// An index signature constrains the properties a declaration inherits as well as its own
// (tsc's TS2411), reported at the index signature. Expectations are tsc 6.0.3's.

fn found(source: &str) -> Vec<(usize, u32)> {
    let options = CheckOptions {
        strict: true,
        no_implicit_any: true,
        ..CheckOptions::default()
    };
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

// An inherited numeric member is checked against a number index of the derived interface.
#[test]
fn an_inherited_numeric_member_is_checked_against_the_derived_index() {
    let source = "interface Z { s: string }\ninterface A { 1: Z; }\ninterface B extends A { [n: number]: string; }\n";
    assert!(found(source).contains(&(3, 2411)), "{:?}", found(source));
}

// An inherited property is checked against a string index of the derived interface too.
#[test]
fn an_inherited_property_is_checked_against_the_derived_string_index() {
    let source = "interface A { x: boolean; }\ninterface B extends A { [s: string]: number; }\n";
    assert!(found(source).contains(&(2, 2411)), "{:?}", found(source));
}

// Inherited properties that fit the index are not reported.
#[test]
fn inherited_properties_that_fit_the_index_are_not_reported() {
    let source =
        "interface A { x: number; 1: number; }\ninterface B extends A { [s: string]: number; }\n";
    assert!(
        found(source).iter().all(|(_, code)| *code != 2411),
        "{:?}",
        found(source)
    );
}
