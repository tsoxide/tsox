// Every global type name the default ES2020 libraries declare, derived from the vendored
// library files by `build.rs`. Sorted so lookups can binary-search.
include!(concat!(env!("OUT_DIR"), "/lib_global_types.rs"));

pub fn lib_global_type_names() -> &'static [&'static str] {
    LIB_GLOBAL_TYPES
}

// True when `name` is a type the standard library provides without any declaration in
// the file. tsox does not model these yet, so a reference to one is an unsupported
// type, not a missing name.
pub fn is_lib_global_type(name: &str) -> bool {
    LIB_GLOBAL_TYPES.binary_search(&name).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_list_is_sorted_and_free_of_duplicates() {
        assert!(LIB_GLOBAL_TYPES.windows(2).all(|pair| pair[0] < pair[1]));
    }
}
