# Semantic entry points

Which code each caller goes through to reach the checker. Read from source at `ba568f0`.

## Three routes into the checker

| Route | Entry | Scheduling and reuse |
| --- | --- | --- |
| Single source | `TypeChecker::check_source[_with_options]`, `CheckSession::check_source` (`src/lib.rs`), which call `bridge::check_program*` | One file, no module graph. A session reuses its arena. |
| Scheduler | `run_project` (`tsox-project`, `module_resolution/check.rs`) | SCC units on a ready queue. The query project drives it; `check_project` is it with no memo, for tests and tools. |
| Query project | `IncrementalProject::check` / `check_cancellable` (`tsox-db`) | Salsa decides what reruns. |

## Callers

| Caller | Route |
| --- | --- |
| CLI with a `tsconfig` (default), `--cold` / `--fast`, `--watch`, `--incremental`, `--cycles`, `--partial`, `--eager-libs`, `--explain-drops` | Query project (`--cold` without the library cache) |
| CLI built without `module-resolution` | Single source, file by file (`check_flat`) |
| `insight` command | Query project |
| LSP diagnostics | Query project (`check_cancellable`) |
| LSP hover and signature help | Query project, `type_at` (see below) |
| wasm `TsoxProject` | Query project over the files the caller gives (in memory) |
| wasm project `diagnostics` | Query project |
| `tsox-xtask` tools | Single source or the scheduler alone; `insight-impact-soundness` also opens a query project |

## Inside the query project

`check_scc` runs a unit with `check_unit_isolated`, or `check_unit_rechecking` when only part of a
cycle changed. `check_provider` runs `check_provider_isolated`. Both functions live in
`tsox-project`, next to the batch driver, and the unit check ends in `run_unit` there.

## Types for hover

`IncrementalProject::type_at` answers from a table of the whole file's types. A file that an
editor holds, or that was asked about once, is watched, and each later check of its unit records
the table (`incremental/hover.rs`). The last 8 watched files are kept. A file asked about for the
first time, with no table, is checked once more.

## Cost of `--cold` against the batch path

Measured with release builds on 2 cores, same output: 2 files 37 ms against 28 ms, 400 small files
232 ms against 149 ms. About 25 ms is opening the project; the rest is in `run_project`.

## Duplicate work

- **Two project drivers** schedule units and build export digests (ADR-016). The batch driver
  stays as the reference until a corpus run shows the query layer equal to it.
