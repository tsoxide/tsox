---
name: tsox-architecture
description: Use before adding or moving code in tsox, or changing how data flows between the checker, project driver, query layer and front ends.
---

# Layering

Dependencies point only downwards. `cargo xtask layering` enforces it, dev-dependencies included.

    tsox-base < tsox-types < tsox-model < tsox-checker < tsox-project < tsox-db < tsox
      < tsox-ir < tsox-cli, tsox-lsp, tsox-wasm, tsox-emit, tsox-xtask

| Crate | Put here |
| --- | --- |
| base | Identities, diagnostics, options, small shared helpers |
| types | The type system: arena, relations, inference, instantiation |
| model | Arena-free tables other tools read |
| checker | One file: bind, declare, narrow, check. AST work goes in `bridge/` |
| project | Module graph, discovery, scheduling, the batch driver |
| db | Salsa queries. The only crate that depends on Salsa |
| front ends | Argument parsing, protocol, rendering. No semantics |

Put new code in the lowest crate that can hold it.

# Data flow

    front end -> IncrementalProject::check (db) -> check_scc / check_provider
              -> check_unit_isolated (project) -> checker -> types

Every project front end takes this route; `--cold` is the same route with no library cache. A front
end never calls the scheduler itself, so checker work needs no change in a front end. See `docs/architecture/entry-points.md`.

- A unit reads only what the units it waits for published. No `TypeId` crosses a unit.
- Output never depends on finishing order, worker count or hash map iteration (`clippy.toml`).

# Invariants

1. One semantic implementation. Cold and incremental differ only in what is reused.
2. A memo key holds every input that can change its value.
3. Budgets, eviction and caches change cost, never answers.
4. A partial, cancelled or over-budget result is never reported as complete.
5. No new environment reads in library crates. The binary reads options once and passes them down.
   (Some old reads remain, for example `TSOX_RELATION_BUDGET`; do not add to them.)

# Scope

Conformance work changes `types`, `checker` and their tests. Changing a front end, a driver or a
query key needs a stated reason first.

# Checklist for a design change

- Which crate owns it, and does `cargo xtask layering` still pass?
- What is the cold answer, and which test shows incremental equals it after an edit?
- Does it change `docs/decisions.md`? Then say so and why.
