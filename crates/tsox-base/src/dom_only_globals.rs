// The top-level names the DOM-family library files declare that no ES library declares,
// derived from the vendored library files by `build.rs`. Sorted for binary search.
include!(concat!(env!("OUT_DIR"), "/dom_only_globals.rs"));
