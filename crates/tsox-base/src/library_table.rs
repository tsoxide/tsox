//! Which standard-library names the checker binds from only some of their declarations.
//!
//! A library interface is written in several files (`RegExpMatchArray` in ES5, ES2018 and
//! ES2022). A part the checker cannot carry over is dropped at export, and the name binds from
//! the parts that remain. For most names that is right: the surviving members are used and the
//! dropped ones read as missing members only where nothing relies on them. For a few it is
//! wrong, because the dropped part holds what makes the type what it is: `RegExpMatchArray`'s
//! ES5 part is `extends Array<string>` with the numeric index, so the surviving members alone
//! make `m[0]` an error tsc does not report.
//!
//! This table is the explicit, per-name decision. A name listed here binds as unmodelled when
//! any of its parts was dropped: uses of it read leniently (an error may be lost, none is
//! invented). Every other name with a dropped part binds from its surviving parts, as before.
//! The reason is written beside each entry, and a test in `tsox-project` keeps the list of
//! partially bound names current, so a new library version that adds one has to be classified.

/// Names that become unmodelled when a part is dropped, with why.
pub const UNMODELLED_WHEN_PARTIAL: &[(&str, &str)] = &[];

pub fn unmodelled_when_partial(name: &str) -> bool {
    UNMODELLED_WHEN_PARTIAL.iter().any(|(n, _)| *n == name)
}

#[cfg(test)]
mod tests {
    use super::UNMODELLED_WHEN_PARTIAL;

    #[test]
    fn every_listed_name_is_partially_bound_in_the_bundled_library() {
        let partial = include_str!("../../tsox-cli/tests/fixtures/library-partial-names.txt");
        for (name, reason) in UNMODELLED_WHEN_PARTIAL {
            assert!(!reason.is_empty());
            assert!(
                partial
                    .lines()
                    .any(|line| line.split(' ').next() == Some(*name)),
                "{name} is listed but no part of it is dropped"
            );
        }
    }
}
