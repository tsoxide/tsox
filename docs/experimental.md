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

- Method calls on values whose type is unknown are not classified.
- Effects across files are not followed.
- `impact` matches importers by the edited file's path. If no importer resolves to it, the
  output says so.

## Known issues

- `TSR1607` fires on a function declared `never` that calls `process.exit`. tsc does not
  report it. This is a checker false positive, not fixed here.
- `insight_impact`: `a_body_edit_that_changes_an_inferred_return_reaches_the_importer` fails.
  It asserts a checker diagnostic in another file. Not yet investigated.
