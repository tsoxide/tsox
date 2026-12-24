# Experimental analyses

Off by default. A default build behaves like tsc.

## Flags

- `experimental`: umbrella. Turns on both analyses below.
- `inspect-analysis`: file structure questions, run as `tsox inspect <question>`:
  `outline`, `deps`, `diff`, `impact`.
- `insight-effects`: side effects of each function, from the checker's own types. Enabled
  with `TSOX_EFFECTS=1` in a build that has the feature. Adds `TSR9301` warnings and changes
  no other diagnostic.

Build example: `cargo build -p tsox-cli --features experimental`.

## TSR9301

One warning per function that has a side-effect finding. The message names the function,
its verdict (`effectful`, `unknown`), and the findings. `unknown` means at least one call
could not be classified. It is never read as safe.

## Limits

- Method calls are classified only when the checker resolves the callee and the layer has a rule
  for it. The layer keeps no table of method names: a method whose behaviour the checker does
  not provide is not supported yet, and its calls are unknown.
- A call whose resolved signature takes a function links the function arguments as callbacks.
  The callbacks' effects pass to the function that makes the call. The call itself is still
  unknown until its own behaviour is known.
- A call into another file takes that file's record for the callee (see "Across files"). A
  callee with no record stays unknown, and the caller is unknown with it.
- `impact` with an explicit importer list matches each importer's imports by path. With
  `--project`, importers and their resolved specifiers come from the module graph. If no importer
  resolves to the edited file, the output says so.

## Known issues

- `TSR1607` fires on a function declared `never` that calls `process.exit`. tsc does not
  report it. This is a checker false positive, not fixed here. Repro:
  `docs/known-issues/tsr1607-process-exit.ts`.
- `insight_impact`: `a_body_edit_that_changes_an_inferred_return_reaches_the_importer` fails.
  The CLI reports the cross-file change correctly, so the failure is in the library project path
  (`check_project`), which does not report it. Which path is right is still to be decided.

## What the side-effects analysis does not cover

- Writes to shared module state (for example, `cache[key] = value` on an exported object).
- Floating promises: a call to an async function whose result is not awaited.
- `async` functions that never await.
- Method calls the checker gives no signature for. The call stays unclassified, so the function
  is unknown.

## Measurement

There is no labelled set of real bugs yet. The findings are supported by examples checked
against source lines, not by a measured precision or recall. The corpus gate checks that
output does not change; it does not measure whether findings are correct.

## Across files

A call to a function declared in another file takes that declaration's effect record, which the
checker computes when the other file is checked. A record that says the callee has unknown calls
keeps the call unknown. The records are kept in the cache: a run with the layer on reads only cache
entries that were written with records, so a cached unit gives the same answer as a fresh check.

A name that is both a type and a value takes the function's record. Overloads, which are several
function declarations under one name, get no record, so a call to one stays unknown.
