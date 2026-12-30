<div align="center">

# tsox

**A TypeScript compiler front end written in Rust, built on [Oxc](https://oxc.rs/).**
One incremental engine checks types for the command line, the language server and the browser,
and it answers questions about a codebase.

[![CI](https://github.com/tsoxide/tsox/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/tsoxide/tsox/actions/workflows/ci.yml)
[![Docs](https://github.com/tsoxide/tsox/actions/workflows/docs.yml/badge.svg)](https://tsoxide.github.io/tsox/)
[![License](https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-blue)](#license)
[![Rust](https://img.shields.io/badge/rust-1.98%2B-orange)](Cargo.toml)
[![Status](https://img.shields.io/badge/status-experimental-yellow)](#status)

[Documentation](https://tsoxide.github.io/tsox/) ·
[Install](https://tsoxide.github.io/tsox/guide/install) ·
[How it works](https://tsoxide.github.io/tsox/architecture) ·
[Contributing](https://tsoxide.github.io/tsox/contributing) ·
[Report a problem](https://github.com/tsoxide/tsox/issues)

`typescript` · `type-checker` · `compiler` · `rust` · `oxc` · `incremental` · `language-server` · `wasm` · `typescript-tools`

</div>

## What it does

One engine sits under every front end:

| Front end | What you get | Crate |
| --- | --- | --- |
| Command line | `tsox --project tsconfig.json` checks a project and prints diagnostics. `--incremental` and `--watch` keep it in memory (build with `--features incremental`). | `tsox-cli` |
| Language server | Diagnostics, hover, completion, signature help, go to definition, references, rename, outline, folding, workspace symbols. | `tsox-lsp` |
| WebAssembly | The same checker in JavaScript, for the browser or Node. | `tsox-wasm` (`@tsox/wasm`) |
| Emit (library) | Strips types from TypeScript and prints JavaScript with Oxc's code generator. | `tsox-emit` |

Under them:

- **The checker** (`tsox-checker`, `tsox-types`): a type arena with interning, structural assignability,
  generic inference and substitution, control-flow narrowing, classes and intersections.
- **The project layer** (`tsox-project`): module resolution from `tsconfig.json` (`paths`, `baseUrl`,
  `extends`, `references`), the module graph, a scheduler, and partial results when a file cannot be
  fully checked.
- **The incremental query layer** (`tsox-db`, behind the `incremental` feature): re-checks only what an
  edit can affect. The language server and the WebAssembly build use it.

Each crate depends only on the ones before it in the list under [Crates](#crates).

## Experiments

These are behind Cargo features and off by default. They do not change what the checker reports.

- **Insight** (`--features insight`, `tsox insight ...`). Questions about a file's items and what an edit affects:
  - `tsox insight outline <file>`: items with their kinds and hashes.
  - `tsox insight deps <file> <item>`: what an item reads, and what reads it, transitively.
  - `tsox insight effects <file>`: what each function does beyond returning a value: I/O, throws, async.
  - `tsox insight diff <old> <new>`: what an edit changes, and what has to be checked again.
  - `tsox insight impact <old> <new> <files...>`: which of the other files an edit affects.

  The design is in [semantic intelligence](docs/architecture/semantic-intelligence.md). Promotion to the
  default build waits on the criteria in that document.

## Status

tsox is **experimental**. Do not use it as your only TypeScript check. It reports what it finds
itself and can differ from `tsc`: it misses some errors (gaps) and, less often, reports an error
`tsc` does not (a false positive).

How close it is to `tsc` is measured, not claimed. Every change is run over TypeScript's own test
suite (release **v6.0.3**: 12,404 test files in `tests/cases/compiler` and `conformance`; 8 known crashers
are left out, and 257 that hold no TypeScript file have nothing to compare) and compared with a recorded map
of what `tsc` says:

<!-- corpus-status:start -->
| | |
| --- | --- |
| Tests where tsox and tsc agree exactly | **7,646 of 12,139** (63.0%) |
| Lines with a diagnostic from either side | 40,694, of which 24,339 agree |
| Gaps (tsc reports, tsox misses) | 11,489 lines; most often TS2322 (1128), TS7006 (610), TS7026 (603), TS1005 (577), TS2339 (539) |
| False positives (tsox reports, tsc does not) | 1,365 lines; most often TS2322 (507), TS2339 (252), TS2345 (204), TS18048 (36), TS2349 (27) |
| Corpus | TypeScript v6.0.3, recorded in `tests/corpus/typescript-6.0.3` |
<!-- corpus-status:end -->

The numbers come from [`tests/corpus`](tests/corpus) and are described in
[the corpus map](https://tsoxide.github.io/tsox/corpus). What it catches and what it does not yet
is in [language coverage](https://tsoxide.github.io/tsox/language-coverage) and the
[roadmap](https://tsoxide.github.io/tsox/roadmap).

## Install

Prebuilt programs (`tsox`, `tsox-lsp`) for Linux x86_64 and Windows x86_64 are attached to each
[release](https://github.com/tsoxide/tsox/releases). Or build from source (Rust 1.98 or newer):

```sh
git clone https://github.com/tsoxide/tsox
cd tsox
cargo install --path crates/tsox-cli     # the `tsox` command
cargo install --path crates/tsox-lsp     # the `tsox-lsp` language server
```

In JavaScript, the WebAssembly build: `npm install @tsox/wasm`.

## Use

**Command line**

```sh
tsox --project path/to/tsconfig.json
```

It reads the config, checks the files it selects, follows imports, and prints diagnostics.
`tsox --help` lists everything.

**Editors.** `tsox-lsp` serves the features listed above. A [VS Code extension](editors/vscode) and
a [Zed extension](editors/zed) start it for you; any editor that can launch `tsox-lsp --stdio` works.

**JavaScript and the browser**

```js
import init, { TsoxProject } from "tsox";
await init();
const project = new TsoxProject({ "/project/a.ts": "let a: string = 1;" });
console.log(project.diagnostics("/project/a.ts"));
// [{ severity: "Error", message: "Type 'number' is not assignable to type 'string'.", file_name: "/project/a.ts", ... }]
```

More in the [guide](https://tsoxide.github.io/tsox/guide/install).

## How it works

tsox checks a project in five stages. Each stage hands a plain result to the next, so the checker
itself never needs to know whether it runs once from the command line or inside a long-lived editor.

1. **Configuration.** `tsconfig.json` decides which files are in the project and how imports resolve
   (`paths`, `baseUrl`, `extends`, `references`). The resolver is `oxc_resolver`, wrapped so its
   errors become tsox's own.
2. **Module graph.** Each file is a node, and each resolved import is an edge. The graph is then
   split into strongly connected components: a group of files that import each other in a cycle is one
   component, and the components form a directed acyclic graph (a DAG). Nothing in that DAG depends on
   itself, so it can be ordered.
3. **Scheduler.** Each component waits for the components it imports. A count of unfinished
   dependencies is kept per component, and a component that reaches zero goes onto a ready queue, so a
   worker takes it as soon as its inputs are done. Results are gathered by component, so the report
   is the same whatever order the work finished in, and a panic in one component is reported as that
   component's failure without stopping the rest.
4. **Checking a component.** Each component is checked in its own type arena. It reads only what the
   components it imports have published: their declarations and export lists. Its own declarations are
   then published for the components that import it, which is what lets a cross-file name resolve.
5. **Query layer (editor and watch mode).** The same units are memoized in an incremental query engine
   (Salsa, in `tsox-db`). Each unit's answer is a query keyed by what it reads. An edit reruns the
   units whose inputs changed, stops where a rerun produces the same output (so an unchanged export
   cuts off its importers), and reuses everything else. A body edit that keeps a file's exports
   reruns only that file.

```text
files ─► module graph ─► DAG of components ─► scheduler (ready queue) ─► unit per component ─► report
                                                      │                        ▲
                                                      └─► query layer ─────────┘  (memos, reruns only what an edit reaches)
```

The command line keeps the one-shot path by default, which is the fastest cold run. `--incremental`
and `--watch` use the query layer; the language server and the WebAssembly build use it directly.
Both paths produce the same report, and that is tested against a cold check after random edits.

### Crates

Oxc supplies the parser, AST and scopes. tsox is the part that makes TypeScript mean something.
The crates, in dependency order: `tsox-base` · `tsox-types` · `tsox-model` · `tsox-checker` ·
`tsox-project` · `tsox-db` · `tsox` (facade) · `tsox-ir` · `tsox-cli` · `tsox-emit` · `tsox-lsp` ·
`tsox-wasm` · `tsox-xtask`. A script enforces that each depends only on those before it.

- **`tsox-types`:** the type arena with interning, structural assignability, and generic inference.
- **`tsox-checker`:** walks the AST and produces diagnostics. Its control-flow narrowing is answered by a
  backward walk over a flow graph, one read at a time.
- **`tsox-project`:** the module graph, the scheduler, configuration, and partial results when a file
  cannot be fully checked.
- **`tsox-db`:** the incremental query layer (behind the `incremental` feature).

The full tree and the milestone-to-test map are in [project structure](docs/project-structure.md). The
design notes are under [docs/architecture](docs/architecture): start with
[the project engine](docs/architecture/project-engine.md) and [the query layer](docs/architecture/query-layer.md).

## Develop

```sh
bash scripts/ci.sh                                   # fmt, layering, tests: what CI runs
cargo test --workspace --all-features                # tests only

cargo xtask corpus fetch                      # TypeScript's test suite, by tag
cargo xtask corpus run && cargo xtask corpus verify    # the corpus map
cargo xtask corpus update                             # after an improvement: rewrite the map
cargo xtask corpus status --readme                    # refresh the numbers in Status
```

The corpus map is a gate. `corpus verify` exits 1 when a change makes any file worse, and exits 3 when
nothing got worse but the map is out of date. A change that makes tsox agree with `tsc` more often must
therefore update `tests/corpus/` in the same commit, or the **Corpus map** check fails. Run `corpus update`,
review the diff, and commit it with the code. The README numbers are regenerated from the map the same way.

The checks that gate a merge are described in [contributing](docs/contributing.md) and
[the corpus map](docs/corpus.md).

## How it is made

tsox is built with AI assistance (Claude, from Anthropic), and a person decides and checks what goes in:

- **Design choices are human.** The maintainer sets the direction (the crate layers, what is built first,
  what is left out) and records each decision, with its reason and what would reopen it, in
  [decisions](docs/decisions.md).
- **Every change is reviewed and applied by the maintainer.** The AI drafts code, tests and docs as patches; the
  maintainer reads them, applies them and merges. Nothing reaches `main` without passing the checks below.
- **Tests, not trust.** A change must pass **All green** and **Corpus map**: the output over TypeScript's own suite
  may not get worse. The numbers in [Status](#status) are measured by that run, not written by hand.
- **Say if it looks wrong.** AI-written code can be wrong in ways that are easy to miss. If tsox disagrees
  with `tsc`, trust `tsc` and [report it](https://github.com/tsoxide/tsox/issues).

## Contributing

Bug reports, failing cases and pull requests are welcome. The smallest source that shows a difference
from `tsc` is the best report. Every branch must pass **All green** (fmt, layering, tests) and
**Corpus map** (nothing worse than the recorded results). `main` only receives changes that passed
them. The owner's own branches merge automatically; a pull request from anyone else is reviewed and
merged by the owner. See [CONTRIBUTING.md](CONTRIBUTING.md).

## Documentation

The site is built from [`docs/`](docs) and published at **https://tsoxide.github.io/tsox/**
(`cd docs && npm ci && npm run dev` to read it locally).

## Security

See [SECURITY.md](SECURITY.md).

## License

Dual licensed under [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE), at your option.
