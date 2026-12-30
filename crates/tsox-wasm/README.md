# tsox-wasm

**Front end.** The browser build, a wasm-bindgen `cdylib`:

- `buildId()` and `takeLibraryEntries()`: the build this module was made from, and the checked
  files (library and project) an instance keeps. A stored file is used only when every answer it
  relied on still holds. A host persists the entries and passes them to a new instance
  in `libraryCache`. Entries are keyed by the build's fingerprint, so another build never reads
  them. The cache lives in the instance; the host, not this crate, decides where it is kept.
- `TsoxProject`: the only entry point. A project of files held in memory, checked by the
  incremental query layer (`tsox::IncrementalProject`, the one the CLI and the language server use).
  The first `diagnostics(path)` opens the project; `setFile` and `removeFile` write the file map,
  and the next call refreshes the project from it and rechecks only the units the change reaches.
  A file added or removed rebuilds the module graph. The engine reads through a `Host` over the
  files the caller gives and the standard-library files embedded in the module (the `embedded-libs`
  feature), so it needs no file system and no WASI. With `cold: true` a change drops the project and
  the next call checks from nothing.

Depends only on the `tsox` facade, with `wasm`, `module-resolution` and `embedded-libs`.
Positions are UTF-16 code units, as JavaScript and editors expect.

```text
scripts/build-wasm.sh        # the npm package: wasm, then glue for Node and the web
scripts/test-wasm.sh         # builds it, then runs the Node harness in crates/tsox-wasm/test
```

The artifact is `tsox_wasm.wasm`. The crate is not a default workspace member, since it needs the
`wasm32-unknown-unknown` target and a `wasm-bindgen` CLI at the version in `Cargo.lock`.

## Things a wasm build changes

- **Stack.** `.cargo/config.toml` sets the shadow stack to 1 MiB (`-zstack-size`), the same
  number as `tsox_base::stack_guard::WASM_STACK_BYTES`, which the recursion guard is armed
  against when no thread can be made (there are none). Change them together. An environment
  `RUSTFLAGS` replaces that config entry, so a build that sets it must repeat the argument.
- **Nesting limit.** `WASM_BRACKET_DEPTH` is 256, not 1,024 as on native, because the host's own
  stack (about a megabyte) is also in use. It was measured under Node 22: nested objects, arrays
  and calls work at 700 levels and overflow at 1,000.
- **After a trap.** A `RuntimeError` or `RangeError` leaves the instance's stack unusable. The
  module cannot recover itself; the host must instantiate it again.
- **Paths.** `Path::is_absolute` is false for every path on `wasm32-unknown-unknown`; use
  `tsox_base::host::is_absolute_path`.
- **Libraries.** `crates/tsox-base/src/embedded_libs_table.rs` lists the library files. The test
  `the_table_is_the_directory` (feature `embedded-libs`) fails when the directory and the table
  differ.
