// Every global value name tsc's default library (the ES5 to ES2025 files and the DOM files) declares,
// derived from them by `build.rs`. Sorted.
include!(concat!(env!("OUT_DIR"), "/default_lib_value_globals.rs"));
