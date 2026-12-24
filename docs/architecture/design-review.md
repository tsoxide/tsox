# Design review: what we adopt from the system design document, and why

The "tsox System Design Architecture — Master Document" (written against `newtypes` @ 7cee324) was
read in full and each claim was checked against the code, the architecture documents in this
directory and tsc 6.0.3. This page records only what we adopt, adapt or implement, and the reason.
Anything not listed here was checked and is not planned.

Rules for every item: it is built on a separate branch first, merged only when the full
`scripts/ci.sh` passes and `xtask corpus verify` shows 0 worse, and shipped with a test that fails
without it.

## 1. Flow settings move into `CheckOptions`

**Claim (P2-F06, P3-F02).** `TSOX_FLOW`, `TSOX_FLOW_SHADOW` and `TSOX_FLOW_FEATURES` are read from
the process environment, so two runs can produce different diagnostics from the same options.

**Checked.** True. `flow_shadow.rs` reads all three. `TSOX_FLOW=overlay` changes which reads are
answered. The library-unit cache key hashes the options, which do not contain these settings.

**Adapted.** The document proposes new key fields. We already have the mechanism: `CheckOptions`
is hashed into the key and `OptionReads` records what a unit read (the `Option` read in
`modular-architecture-proposal.md`). The flow settings become fields of `CheckOptions` read through
`OptionReads`, so they enter the key and the incremental dependencies with no new machinery. The
environment is read once at the CLI and LSP edge. The thread-local test overrides stay.

**Why.** It removes ambient state from the semantic core, which the caching rules require (pure,
deterministic, no environment). Open: whether library units pass through the walk; a test with a
library file under two settings decides how far the key matters.

## 2. No library output on stderr

**Claim (P2-F07, P3-F07).** `report()` prints two `eprintln!` stat lines.

**Checked.** True (`flow_shadow.rs`). The crate is linked into the LSP (framed stdio) and WASM.

**Implemented.** Stats go through the existing stats and observation channel and the front end
decides how to show them. `xtask flow-stress shadow` parses the stderr line today, so it is
changed in the same commit.

## 3. Deterministic step counts replace the wall-clock test

**Claim (P2-F14, P5-F06).** `tests/flow_walk_memo.rs` times out at 20 seconds and asserts only that
the check finished.

**Checked.** True. A walk that answers nothing passes, and a loaded machine can fail it.

**Implemented.** The walk exposes per-thread counts (`type_at` calls and nodes computed). The test
asserts a budget on them and that diagnostics are produced. A second test compares the default
engine with overlay-only output on the flow fixtures, so the two engines cannot drift unnoticed.

**Why.** It makes a complexity regression fail the test, not machine load, and it gives later flow
work a measurable baseline.

## 4. One entry prologue and a separate budget signal in the walk

**Claim (P2-F04, P2-F05).** Active and shadow reads prepare state differently, and running out of
the recursion budget is remembered as if the node were unanswerable.

**Checked.** Both are true in the code. Neither fires today: across all 9,686 checked corpus units
the budget was never reached, and the two read paths give the same results.

**Implemented as hygiene, small.** One shared prologue; a budget abort is not memoized. Included
because the fix is a few lines and the step counter of item 3 can prove it, not because the corpus
shows a bug.

## 5. WASM gets options, a code field and the deep stack

**Claim (P4-F13, P4-F15, P4-F16).** `TsoxChecker::new()` and `check_source` take no options,
diagnostics carry no code, and `with_deep_stack` is never called.

**Checked.** True (`tsox-wasm/src/lib.rs`).

**Adapted.** We do not flip `CheckOptions::default()` for everyone, because hundreds of tests and
the corpus harness rely on it. The front ends choose a profile explicitly: WASM takes an options
parameter and defaults to `typescript_defaults()`. The diagnostic gets a code field, and the check
runs inside the deep-stack wrapper when the platform supports it.

**Why.** A browser user currently gets harness semantics with no way to change them.

## 6. Language server: queries stay answerable, config changes are noticed

**Claim (P4-F01, P4-F02, P4-F03, P4-F06/F07).**

**Checked.** True. `worker.rs` requeues queries and skips them while a check is cancelled. `WATCHED`
has no dependency or output directory exclusion. `FilesChanged` only sets `rescan` and does not
re-run config discovery. The line index is rebuilt per request.

**Implemented.** Queries are answered from the last completed check when the current one is
cancelled, using the version match `type_at` already has. Dependency and output directories are
excluded from the watcher. A `tsconfig.json` added mid-session is found. Documents are shared
(`Arc<str>`) and the line index is cached and invalidated on change.

**Why.** These are user-visible hangs and silent wrong settings in the editor, independent of
checker accuracy.

## 7. Scoreboard residual is published

**Claim (P5-F01).** The README's categories do not add up.

**Checked.** True: 21,732 + 13,544 + 1,829 = 37,105 against 41,158, so 4,053 lines are unnamed.
The cause is not yet confirmed; the likely one is lines where both tools report something but
disagree on code or message.

**Implemented.** Find the exact category in the corpus comparison code, then publish it as a row
or state the counting basis.

## 8. Differential check on the narrowing change surface

**Claim (P2-F01).** The walk's cache can hold a stale declarator answer.

**Checked.** Not reproduced. A probe with a declared type, narrowing assignments, a loop and a
closure matched tsc, and reads inside loops use the uncached tier. We keep the doc's useful
instrument: the default-versus-overlay comparison of item 3 covers the declarator and loop shapes
so a regression there would show.

## 9. Order of work

1. Items 1 and 2 (options and stderr, with the `flow-stress` change).
2. Item 3, then item 4 (needs the step counter).
3. Item 5, then item 6.
4. Item 7.
5. Accuracy work the document does not cover: destructured declarators, optional-chain
   narrowing, and the false positives found in the ky project. These show up in output, which the
   document's findings do not.
6. Constant-factor work in the walk (cloned flow nodes, `HashMap<u32, _>` tables) and the
   `FlowShadow` rename, only if a profile shows they matter.

## 10. `strictNullChecks` and `noImplicitAny` when off (found while doing item 5)

**Probe.** `function f(x: string | undefined, n: number | null) { const a = x.length; const b = n + 1; }`
under a tsconfig with `strict: false`. tsc reports nothing. tsox reports 2 errors (the same two it
reports under `strict: true`).

**Why.** With the option off tsc removes `null` and `undefined` from every union and lets them
convert to anything. This checker keeps them in its types in both modes. A flag test at one
report site (the "possibly undefined" messages) was tried and reverted: it hid one message and the
probe then showed `Property 'length' does not exist on type 'string | undefined'`, so the gap is in
the type layer, not in the reports. The corpus does not exercise it (the attempt changed 0 of
12,139 compared tests).

**Status.** Modelled. The option is a relation parameter: the arena carries it once per file, and
`null` and `undefined` are subtypes of every type but `never` when it is off. `tests/check_options.rs`
covers it (see `architecture-next.md`, decision 4).

**Also learned in the same pass.** The browser build's one-shot check already runs on the big
guarded stack, and on `wasm32-unknown-unknown` there are no threads to spawn it on, so the
document's finding that WASM never enters the deep-stack wrapper is not a fix we can make:
the fallback runs on the calling stack by design. The options and code field are tested on the
host, through the same code path.

**Second case: `noImplicitAny`.** `function f(a) {}` with `noImplicitAny: false` gives tsc nothing,
and tsox reported TS7006 because the implicit-any pass did not read the option. A one-line gate broke
`ambient_and_nested_destructuring`, since the harness profile (`CheckOptions::default()`, where the
option is off) expected those errors. The fix sets the option in that profile and makes every
implicit-any report depend on it, in one change. Status: done (`architecture-next.md`, decision 4).

## ky false positives, re-measured

At the time of this measurement, `tsox --project` on ky gave 12 errors where tsc gives none (one fixed: a destructured name was reported as an index-signature dot access). Remaining, by cause:
- Narrowing of a generic `T` by `Array.isArray`/`instanceof`/`typeof` (merge.ts, options.ts), and `Object.hasOwn` key narrowing: five to six errors.
- `validate<[Expect<Equal<...>>]>()` type-level equality (constants.ts): two errors.
Column of TS4111 differs from tsc (tsox: start of the expression, tsc: the property name).

### Array bases (`interface X extends Array<T>`)
An interface with an array base now has the numeric index and the array's members (typed `any`, `length` a number), so `m[i]` and `m.length` are accepted. Corpus: 2 better (`indexIntoArraySubclass` now matches), 1 worse (`interfaceDoesNotDependOnBaseTypes`: tsc's three errors there, one of which tsox reported by accident while the interface was unresolved, are now lost; no error is invented).
The library's `RegExpMatchArray` and `RegExpExecArray` were still failing with TSR1402 at this point, because their ES5 part was never resolved. That was fixed later: both are fully modelled (`architecture-next.md`, decision 3).

### Why `RegExpMatchArray` was not indexable (history)
The ES5 part of `RegExpMatchArray` is dropped because `0: string` (a numeric-literal member name) is not read, so the interface is unresolvable and only the ES2018/ES2022 parts remain. Reading numeric names makes it resolve, and then `m[i]` is accepted — but the corpus gets 9 files worse, all new false positives (`unionTypeFromArrayLiteral`, `arrayLiterals3`, the tuple arity tests, and others): an object that extends an array is not yet assignable to, or from, `T[]` and tuples, so every place a match result meets an array type reports an error tsc does not. The fix was to model "object with an array base" in assignability, then read numeric names. Both are in place (`architecture-next.md`, decision 3).

### Index signatures across files (fixed)
An index signature was dropped when an interface or alias was exported (`PNode::Object` had no field for it, and the stable hash ignored it). Across files `r["x"]` on `{ [k: string]: number }` gave an invented TSR1402, and a wrong assignment through `[k: number]` was missed. The signatures now travel as members named `[string]key` / `[number]key` (sorted and hashed with the other members; the library cache key has a new shape revision). Corpus: 3 better, 0 worse.
