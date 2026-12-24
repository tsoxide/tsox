# Cross-file verdicts in the editor

The editor shows each function's side-effect verdict as an inlay hint. A call into another file
takes the record the project computed for the function it calls, so the verdict follows across
files.

## Where the verdicts come from

There is one source: the incremental project (the query engine). Each file's check, run with the
effect layer on, produces a record for every named function. The record keeps the verdict, the
effects, and the count of unknown calls. The project stores it with the file's exports, and
`IncrementalProject::function_records` reads it from the stored result of the file's component.
A record that is not current is not returned.

The file-alone verdict function was removed, so nothing else answers the same question.

## Pieces

- `tsox-checker`: the layer fills `export_effects` for every named function. The field is always
  present on the check's metrics and on the unit output; it is empty unless the layer ran.
- `tsox-project`: `UnitExports::function_effects` holds every named function's record, by name.
- `tsox-db`: `IncrementalProject::function_records(path)` reads it from the stored result.
- `tsox-lsp`: the worker answers a `FunctionRecords` query. The server maps each record to the
  function's name and shows its verdict. A server built with `experimental` turns the layer on
  before the worker starts.

## Labels

- effectful: "has side effects"
- no known effects: "no known side effects" (the layer cannot prove a function pure)
- unknown: "side effects unknown"

## Tests

- `tests/function_records.rs`: a function that calls an imported one takes that function's record,
  read from the query engine's last check.
- `crates/tsox-lsp`: the lens and hover wording, and the affected-files chain test.

## Verification

Run by the author, on the branch:

- `tests/function_records.rs` passes: a function that calls an imported one takes that function's
  record, read from the query engine's last check.
- The experimental `tsox-lsp` suites passed (159, 57 and 18). The default suites passed on the
  build before the most recent changes.
- The sample session in `sample/lsp-session.txt` was run against the experimental server.

Still to run: the default `tsox-lsp` suites on the latest changes, and the full
`incremental_project` file. Run the long tests one at a time.
