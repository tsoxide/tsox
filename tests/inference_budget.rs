// Inference walks a parameter type against an argument type under a bound on how many pairs it
// visits. Properties that name no type parameter must not spend that bound, so the answer for a
// large but finite type does not depend on how many other properties there are or where the one
// that names `T` sits.
use tsox::TypeChecker;

fn check(source: &str) -> Vec<tsox::Diagnostic> {
    TypeChecker::new()
        .check_source(source, "budget.ts")
        .expect("fixture parses")
        .diagnostics
}

// `Big<T>` has `count` ordinary properties and one, `t`, of type `T`; `first` reads `t`.
fn big(count: usize, t_first: bool) -> String {
    let plain: String = (0..count).map(|i| format!("  p{i}: number;\n")).collect();
    let (head, tail) = if t_first {
        ("  t: T;\n", "")
    } else {
        ("", "  t: T;\n")
    };
    let mut source = format!("interface Big<T> {{\n{head}{plain}{tail}}}\n");
    source += "declare function first<T>(box: Big<T>): T;\n";
    // The argument is a literal object type, so the walk is structural, not through `App`.
    source += "declare const arg: { t: string";
    for i in 0..count {
        source += &format!("; p{i}: number");
    }
    source += " };\n";
    source += "export const wrong: number = first(arg);\n";
    source
}

fn expect_t_is_string(diagnostics: &[tsox::Diagnostic]) {
    assert_eq!(diagnostics.len(), 1, "got: {diagnostics:?}");
    assert!(
        diagnostics[0].message.contains("string"),
        "T should be string, got: {diagnostics:?}"
    );
}

#[test]
fn a_property_of_t_after_thousands_of_plain_ones_is_still_inferred() {
    expect_t_is_string(&check(&big(4500, false)));
}

#[test]
fn a_property_of_t_before_thousands_of_plain_ones_gives_the_same_answer() {
    expect_t_is_string(&check(&big(4500, true)));
}

// A type that grows at every step cannot be walked to its end. The walk stops at its bound and
// the call infers nothing from it, which loses a type; it neither hangs nor reports an error
// built from whichever members happened to be visited first. The depth warning is the explicit
// signal that part of the program was not checked.
#[test]
fn an_expanding_type_hits_the_bound_and_infers_nothing_from_it() {
    let source = "\
interface Grow<T> { v: T; next: Grow<T[]> }
declare function read<T>(g: Grow<T>): T;
declare const g: Grow<number>;
export const r = read(g);
";
    let diagnostics = check(source);
    // The checker says so in a warning; what must not appear is an error from a partial walk.
    assert!(
        diagnostics
            .iter()
            .all(|d| d.severity == tsox::Severity::Warning),
        "got: {diagnostics:?}"
    );
}
