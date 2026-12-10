use std::fs;
use std::path::Path;

use tsox::OptionField;

// Problem: an option the checker stores but never reads makes the checks that depend on it wrong
// (an error tsc does not report, or one it does and we lose) without anything saying so; eight
// of twenty were in that state.
// Picked: every `OptionField` must be read somewhere in the checker's sources or be on the list
// below with the reason that not reading it is safe. A new field fails here until it is one or
// the other.
// Now: the list is the honest remainder of decision 4 in docs/architecture/architecture-next.md.

const UNREAD: &[(&str, &str)] = &[
    (
        "Strict",
        "an umbrella: the config derives the others from it",
    ),
    (
        "StrictBindCallApply",
        "`bind`, `call` and `apply` are typed `any` already, which is the option-off result",
    ),
    (
        "StrictBuiltinIteratorReturn",
        "the library's iterator result types are used as written; only an error is lost",
    ),
    (
        "ExactOptionalPropertyTypes",
        "optional properties accept `undefined`, the option-off result; only an error is lost",
    ),
];

fn sources(dir: &Path, out: &mut String) {
    for entry in fs::read_dir(dir).unwrap().flatten() {
        let path = entry.path();
        if path.is_dir() {
            sources(&path, out);
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push_str(&fs::read_to_string(&path).unwrap());
        }
    }
}

#[test]
fn every_option_is_read_or_listed_with_a_reason() {
    let mut text = String::new();
    sources(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("crates/tsox-checker/src"),
        &mut text,
    );
    sources(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("crates/tsox-types/src"),
        &mut text,
    );
    for field in OptionField::ALL {
        let name = format!("{field:?}");
        let needle = format!("OptionField::{name}");
        // A whole identifier: `Strict` is a prefix of `StrictNullChecks`.
        let read = text.match_indices(&needle).any(|(at, _)| {
            !text[at + needle.len()..]
                .chars()
                .next()
                .is_some_and(|c| c.is_alphanumeric() || c == '_')
        });
        let listed = UNREAD.iter().any(|(n, _)| *n == name);
        assert!(
            read != listed,
            "{name}: {}",
            if read {
                "is read, so take it off the UNREAD list"
            } else {
                "is read nowhere: model it or list it with a reason"
            }
        );
    }
}
