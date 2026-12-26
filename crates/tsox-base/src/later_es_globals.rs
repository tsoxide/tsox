// Every global name that only a library after ES2020 declares, derived by `build.rs`. Sorted.
include!(concat!(env!("OUT_DIR"), "/later_es_globals.rs"));
