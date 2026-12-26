// Every global value name tsc's default library (the ES2020 files and the DOM files) declares,
// derived from them by `build.rs`. Sorted.
include!(concat!(env!("OUT_DIR"), "/default_lib_value_globals.rs"));
