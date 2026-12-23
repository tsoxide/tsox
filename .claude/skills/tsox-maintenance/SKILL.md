---
name: tsox-maintenance
description: Use when writing or reviewing tsox code, comments, tests or documentation.
---

# Code

- Feature-oriented modules. Do not split a file to meet a line count.
- No `unwrap()` as error handling. Do not relax a lint to pass CI.
- Fix the rule, not the fixture. No special case keyed on a test's names.
- When behaviour is uncertain, probe TypeScript 6.0.3; do not guess.

# Comments

Say why: the invariant relied on, the alternative rejected, what breaks if removed. Skip what the
code already says. Longer design history goes in `docs/`.

# Tests

- Every fix carries a small test that fails without it.
- A semantic rule gets a fixture checked against tsc.
- A cache or a skip gets an edit test: the incremental report equals a fresh one.
- Changing an existing test's expectation needs the reason written beside it.

# Documentation

| Change | Update |
| --- | --- |
| Command-line behaviour | `docs/guide/cli.md` and the help text |
| Architecture or data flow | the page in `docs/architecture/` |
| A design decision | `docs/decisions.md` |
| Diagnostic codes | `cargo xtask owners` |

Docs describe what the code does now. A plan is labelled as a plan. A claim that was not checked
says so.
