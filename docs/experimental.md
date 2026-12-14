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

- Method calls are classified from the receiver's type for arrays, strings, `Map` and `Set`,
  for methods in the table in `effects.rs`. Array callback methods (`map`, `forEach`, `filter`,
  `reduce`, and others) pass the effect of the callback they receive. Other method calls stay
  unclassified. A callback method on a receiver that is not an array is not linked to its callback.
- A call to a function in the same file is followed. A call into another file is not, so the
  caller is unknown. Such a function is reported only if it has a finding of its own.
- Effects across files are not followed.
- `impact` matches importers by the edited file's path. If no importer resolves to it, the
  output says so.

## Known issues

- `TSR1607` fires on a function declared `never` that calls `process.exit`. tsc does not
  report it. This is a checker false positive, not fixed here. Repro:
  `docs/known-issues/tsr1607-process-exit.ts`.
- `insight_impact`: `a_body_edit_that_changes_an_inferred_return_reaches_the_importer` fails.
  It asserts a checker diagnostic in another file. Not yet investigated.

## What the side-effects analysis does not cover

- Writes to shared module state (for example, `cache[key] = value` on an exported object).
- Floating promises: a call to an async function whose result is not awaited.
- `async` functions that never await.
- Method calls on receivers other than arrays, or on arrays with a call-back method such as
  `map`. The call stays unclassified, so the function is unknown.

## Measurement

There is no labelled set of real bugs yet. The findings are supported by examples checked
against source lines, not by a measured precision or recall. The corpus gate checks that
output does not change; it does not measure whether findings are correct.
