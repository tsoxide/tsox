# Performance: worst cases and caching

## How worst cases are found

`cargo run --release -p tsox-xtask --bin scaling` checks 34 generated program shapes at N and 4N
and prints the growth. A linear case takes about 4 times as long; a quadratic one about 16. Cases
over the limit (default 8) are marked and the exit status is 1. The shapes cover what real code
repeats: many functions, classes, overloads, members, unions, switches, long chains.

`insight-soundness` and `insight-impact-soundness` (xtask, `--features insight`,
`insight-project`) check the incremental plan, not speed: the plan must name every item whose
diagnostics change. Both run in Rust, in process.

Profiling: build with `CARGO_PROFILE_RELEASE_DEBUG=1 CARGO_PROFILE_RELEASE_LTO=off` into a
separate target directory and run `valgrind --tool=callgrind`; `callgrind_annotate --inclusive=yes`
names the hot call path.

## Found and fixed (N=800, before -> after)

| Shape | Cause | Before | After |
| --- | --- | --- | --- |
| plain functions | flow builder walked every node and reference of the file once per body | 34 ms | 5 ms |
| classes / closures | same | 42 / 22 ms | 5 / 5 ms |
| union narrowing | union allocation compared every member with every other | 1250 ms | 100 ms |
| overloads | intersection allocation: pairwise primitive check and linear de-duplication | 237 ms | 19 ms |
| interface members | linear name scan and span scan per member | 13 ms | 1.6 ms |
| interface chain | `retain` + `push` per inherited property | 528 ms | 130 ms |
| discriminated switch | edge de-duplication, per-clause copy of all tests, linear test-block lookups | 402 ms | 170 ms |
| item plan, 32k items | ordinal scan in `build`, name scan in `plan`, per-name scan in `impacted` | 7.9 s / 6.8 s / 10 s | 0.19 s / 19 ms / 19 ms |

The remaining super-linear cases are ones whose output grows with N: a class or interface chain
of depth N materialises N members at the last level (about N^2/2 entries), and narrowing a union
of N members N times does N^2 element visits. They cost 0.1 s at N=800.

## Real projects

Warm library cache, 2 cores: fpts 1.6 s, got 0.5 s, ky 0.08 s. A cold cache costs 5.6 s, 6.4 s and
2.0 s. The fpts profile is flat (allocator about 20%, type-annotation resolution 46% inclusive);
there is no remaining quadratic path in it.

## Incremental checks: what is cached and what is not

- Per-file checking is a unit with recorded reads (`FileReport.reads`, `import_reads`).
- The library is cached on disk by content key; the key does not name the binary.
- The item plan (`insight::plan`, `changed_exports`, `impacted`, `exported_among`) says which items
  of the edited file and of its importers can change. It is sound on 24,000 mutated single-file
  items and on fpts, got and ky with transitive propagation, and now linear.
- Compared with the driver (`insight-impact-soundness --features insight-driver`, same edits applied
  through `IncrementalProject`): the plan is a sound over-approximation of the driver's re-run set,
  but 4 to 6 times larger on fpts (847 to 1,137 files named against 177 to 181 units re-run),
  because the driver backdates a unit whose output did not change. The driver's re-run set is
  already tight; the plan is the cheap pre-filter, not a replacement.
- Not done: checking only the planned items of a file, which needs the checker to accept a set of
  items to run. The comparison says the gain is within a file, not between files.
- Each stored library unit carries the options it read and their values (`SNAPSHOT_FORMAT` 7).
  Reading more options (`strictNullChecks`, `strictFunctionTypes`, `noImplicitAny`) makes more
  variants per unit; `MAX_VARIANTS` is 12 and the prebuilt cache covers the common option sets.
