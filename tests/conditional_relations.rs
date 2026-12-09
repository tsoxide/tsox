use tsox::{CheckOptions, FileId, Severity, UnitContext, Worker};

// Two deferred conditional types are related when they test the same thing and their branches
// relate (tsc's rule). Expectations are tsc 6.0.3's.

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

// Identical recursive conditionals, with `infer` parameters of different declarations, relate
// in both directions.
#[test]
fn identical_recursive_conditionals_with_infer_are_related() {
    let source = "type Unpack1<T> = T extends (infer U)[] ? Unpack1<U> : T;\ntype Unpack2<T> = T extends (infer U)[] ? Unpack2<U> : T;\nfunction f<T>(x: Unpack1<T>, y: Unpack2<T>) {\n    x = y;\n    y = x;\n}\n";
    assert!(found(source).is_empty(), "{:?}", found(source));
}

// The same shape with a different branch is not related, in either direction.
#[test]
fn conditionals_with_different_branches_are_not_related() {
    let source = "type R<T> = T extends (infer U)[] ? U : string;\ntype S<T> = T extends (infer U)[] ? U : number;\nfunction h<T>(x: R<T>, y: S<T>) {\n    x = y;\n}\n";
    assert!(found(source).contains(&(4, 2322)), "{:?}", found(source));
}

// Different extends types are not related.
#[test]
fn conditionals_with_different_extends_are_not_related() {
    let source = "type P<T> = T extends string ? number : boolean;\ntype Q<T> = T extends number ? number : boolean;\nfunction h<T>(x: P<T>, y: Q<T>) {\n    x = y;\n}\n";
    assert!(found(source).contains(&(4, 2322)), "{:?}", found(source));
}

// A distributive conditional instantiated at different check types is not related to itself at the
// other: `Covariant<B>` is not assignable to `Covariant<A>` only because `B extends A`.
#[test]
fn distributive_conditionals_at_different_check_types_are_not_related() {
    let source = "interface Covariant<T> { foo: T extends string ? T : number; }\nfunction f<A, B extends A>(a: Covariant<A>, b: Covariant<B>) {\n    a = b;\n    b = a;\n}\n";
    assert!(found(source).contains(&(4, 2322)), "{:?}", found(source));
}
