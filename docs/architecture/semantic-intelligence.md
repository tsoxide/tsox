# Case study: the semantic-intelligence layer

Status: behind the `insight` feature, off by default. Nothing here changes what the checker reports.
Promotion to the default build waits on the criteria in section 6.

## 1. The problem

The checker answers one question: is this program valid. People who work on a codebase ask
others. What is in this file? What does this function depend on? If I change this signature, what
else has to be looked at? Today each caller would have to re-derive the answer from the AST or reach
into the checker. The design document reviewed in `design-review.md` called this layer
"semantic intelligence" and tied it to a replayable event log.

## 2. What we found already in the repository

Before writing anything we read what exists. The architecture is closer to this layer than the
design document assumed:

| Already there | Where |
| --- | --- |
| An arena-free, offset-free semantic model written by the checker (node types, symbol links, narrowed reads, constants, module info) | `tsox-model`, `UnitOutput.model` |
| A signature hash and a stable key for exported declarations | `DeclKey`, `portable.rs::sig_hash` |
| A typed read log for options: a unit records which options it read, and an option no unit reads re-checks 0 of 13 units | `CheckContext::option`, `FileReport.options_read` |
| A plan for the rest: item identity, signature and body hashes, same-file reads, a dirty plan | `modular-architecture-proposal.md` ("Item identity and the item tree", "Deciding what to rerun") |

What was missing: identity and hashes for non-exported and nested items, a body hash, and the
edges between items. The model names an item by a hash of its name alone, which cannot tell
overloads from each other or a method from a function of the same name.

## 3. Decisions

**3.1 No event-log replay.** The design document proposed a log of narrowing events that the flow
walk replays. We dropped it. The flow graph is already an append-only, position-independent record
of assignments and conditions (a test proves a comment above the code does not change it), and
the backward walk is the replay. A second log would duplicate it and would mean changing the
checker's core. The goal behind it (change-impact facts) is reached a cheaper way.

**3.2 A pure item tree, not a checker feature.** An item tree is a function of the parsed
program: no arena, no type check. That keeps it fast, testable in isolation and impossible to make
the checker's output depend on it.

**3.3 Hash the printed form.** Each hash is taken over the code the printer produces for an AST
node. A printed node has no comments and no spans, so a comment, a blank line or an edit above an
item changes no hash. Cost: a change the printer does not show (a pure parenthesis) is not seen.
We chose that over hashing source text, which a comment would change, and over hashing the AST
structure by hand, which would drift whenever the parser gains a field.

**3.4 Signature and body are different facts.** The signature is what other code can see: type
parameters, parameters and return type of a function; the annotation of a variable, or its
initializer when it has no annotation (the type comes from it); the whole of a type. The body is
what only the item sees. A function (or method) without a return annotation puts its body in its
signature too, because its inferred return is read from the body and nothing else records it. This
over-approximates: a body edit that leaves the inferred type alone still reaches the readers.

**3.5 Edges from the syntax, over-approximated.** An edge is a mention of another top-level
item's name in the signature or the body. A local variable that shadows a top-level name adds an
edge that is not real. We accept extra edges because a missing one would make the plan wrong in the
unsafe direction. The checker's own read log can replace this later and make it exact.

**3.6 Behind a feature, in a front end.** `tsox-checker/insight` builds the tree (it needs the
printer from `oxc_codegen`), `tsox/insight` re-exports it, and `tsox-cli/insight` adds the
`tsox insight` command. The layering rule that keeps Oxc inside `tsox-checker/src/bridge/` still
holds: the command names no Oxc crate.

## 4. What it does

`tsox insight outline <file>`: every item with kind, whether it is exported, its lines and the
names it uses. `--hashes` adds the signature and body hash, which are the item's identity for the
planner and mean nothing to a reader.

`tsox insight effects <file>`: what each function does beyond returning (see `architecture-next.md`,
"Call effects"), in sentences with line numbers.

`tsox insight deps <file> <item>`: what the item reads, what reads it, and everything affected if
it changes.

`tsox insight diff <old> <new>`: added, removed, changed how others see it, changed inside only, and
the items to check again; it says so when nothing affects checking.

`tsox insight impact <old> <new> <other>...`: the exports the edit changes, and for each other file the
items that must be checked again because they import those exports. It reads direct relative imports
only. A changed default export is not seen, and re-exports (`export ... from`, `export *`) and dynamic
imports are not followed.

The plan follows the four passes in `modular-architecture-proposal.md`: direct edits, then
propagation of signature changes to the items that mention them, to a fixpoint. A removed item
counts as a signature change for its readers. Backdating (a rerun that gives the same result
stops the propagation) needs the checker's result digests and is not done, so the plan
over-approximates.

## 5. Evidence

Unit tests (`bridge/item_tree.rs`): a comment, a blank line and an item added above change no
hash; a body edit changes only the body hash; a parameter or return edit changes the signature;
an unannotated `const` carries its initializer in the signature and an annotated one does not;
overloads get ordinals and members get paths; a body edit rechecks one item and a signature edit
reaches exactly its readers; a removed item dirties its readers; a comment dirties nothing.

Over all 14,780 corpus files the outline runs in 24 seconds with no panic. 459 files do not parse
(the conformance suite's deliberate syntax errors); the command reports the parse error and does
not guess.

## 6. Not done yet, and what would prove it

| Open | How it will be decided |
| --- | --- |
| Destructured declarations, `export default`, and top-level statements other than expressions (`if`, loops) are not items, so the plan ignores edits to them | Add them if a measured case needs them. Until then the soundness claim covers items only |
| Edges are syntactic | Replace by `Item` and `ReturnOf` reads recorded by the checker; proof is the corpus at 0 worse and the same plans |
| Plans are over-approximate | Backdating with the checker's result digests; proof is fewer rechecked items on real edits |
| The plan is looser than the incremental driver: 4 to 6 times its re-run set on fpts | Measured in `architecture-next.md`, section 4. The plan stays a pre-filter until the checker accepts a set of items to run |
| Cross-file checks run on real projects, not on the multi-file corpus tests | Cross-file harness over the corpus tests in Rust (not done) |
| `impact` misses changed default exports and does not follow re-exports or dynamic imports | Make default exports items, and follow `export ... from` and `export *` in the module graph. Not started |

Promotion criteria: full `scripts/ci.sh` passes, the corpus shows 0 worse, and on real edits the plan
rechecks fewer items than the checker does today without missing one. The soundness half is met (see
below). The precision half is not.

## Soundness test results

`cargo run --release -p tsox-xtask --features insight --bin insight-soundness` takes sampled corpus files (400 by default; `--files` and `--seed` change the sample). In each file it makes up to six signature edits and up to six body edits, each to a different item. A signature edit swaps a `number`, `string` or `boolean` annotation in the item's head; a body edit swaps a numeric literal. An item with neither is not edited, so the claim covers those two shapes only. For each edit it runs `tsox insight diff` and requires every changed diagnostic to fall in an item the plan lists.

- Seeds 1–6, 2,500 files each: about 360–435 edits per seed changed a diagnostic; **0 missed**.
- Plan precision: about 2,000 of 7,500–8,300 items per run are planned for re-check.
- About 40 diagnostics per run sit outside every item (stray top-level syntax, syntax-error files). The plan cannot cover them.

Three defects the test found, now fixed:
1. Class members with no static name (private names, computed keys, auto-accessors, static blocks) were dropped. They are now folded into the class hash.
2. Files the parser repaired reported spans in the repaired copy. Spans now map back to the original.
3. Top-level expression statements (`foo = function…`) were not items. They are now `Statement` items.

Cross-file impact on real projects (`fpts`, `got`, `ky`) and the comparison with the incremental driver
are measured in `architecture-next.md`, section 4.
