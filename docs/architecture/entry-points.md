# Semantic entry points

Which code each caller goes through to reach the checker. Read from source at `ba568f0`.

## Three routes into the checker

| Route | Entry | Scheduling and reuse |
| --- | --- | --- |
| Single source | `TypeChecker::check_source[_with_options]`, `CheckSession::check_source` (`src/lib.rs`), which call `bridge::check_program*` | One file, no module graph. A session reuses its arena. |
| Batch project | `check_project` (`tsox-project`, `module_resolution/check.rs`) | SCC units on a ready queue. No Salsa. |
| Query project | `IncrementalProject::check` / `check_cancellable` (`tsox-db`) | Salsa decides what reruns. |

## Callers

| Caller | Route |
| --- | --- |
| CLI with a `tsconfig` (default), `--watch`, `--incremental` | Query project |
| CLI `--cold` / `--fast`, `--no-incremental`, `--cycles`, `--partial`, `--eager-libs`, `--explain-drops` | Batch project |
| CLI built without `module-resolution` | Single source, file by file (`check_flat`) |
| `insight` command | Query project |
| LSP diagnostics | Query project (`check_cancellable`) |
| LSP hover and signature help | Query project, `type_at` (see below) |
| wasm `checkSource` | Single source |
| wasm project `diagnostics` | Batch project |
| `tsox-xtask` tools | Single source or batch project; `insight-impact-soundness` also opens a query project |

## Inside the query project

`check_scc` runs a unit with `check_unit_isolated`, or `check_unit_rechecking` when only part of a
cycle changed. `check_provider` runs `check_provider_isolated`. Both functions live in
`tsox-project`, next to the batch driver, and the unit check ends in `run_unit` there.

## Duplicate work found so far

- **Hover checks a unit again.** `IncrementalProject::type_at` calls `probe_unit_isolated`, which
  checks the file's unit a second time against its dependencies' exports and memoizes nothing.
  Every hover or signature-help request pays for one unit, and the answer comes from a separate
  walk from the one that produced the diagnostics (INV-2). This is input to Phase 2.
- **Two project drivers** schedule units and build export digests (ADR-016).
