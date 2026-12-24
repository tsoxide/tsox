// An alias that names itself through arrays used to hang the bound and argument checks.
use tsox::TypeChecker;

#[test]
fn a_self_referencing_array_alias_is_checked_and_ends() {
    for source in [
        "type T<X> = T<X>[];",
        "type T<X> = T<X>[]; declare function f<A>(a: T<A>): void; let v: T<string>;",
        "type T<X> = T<X>[]; interface Box<E extends string> { e: E } let b: Box<T<number>>;",
    ] {
        let checked = TypeChecker::new().check_source(source, "alias.ts");
        assert!(checked.is_ok(), "{source}");
    }
}
