# The flow graph

`tsox_checker::flow` (the code is `bridge/flow.rs`, and `tsox_checker::reachability` is `bridge/reachability.rs`: both read the Oxc AST, so they sit in `bridge/`, and `cargo xtask layering` fails if any other file of the crate names an Oxc crate) builds, for every function body and the top level of a file, a table of
flow nodes in the shape tsc's binder produces. It is arena-free data and a pure function of the
source, so it fits the query layer like the other unit outputs. Nothing reads it for narrowing
yet; see "Phases" below.

## Hybrid: what comes from where

| From `oxc_cfg` (the skeleton) | From one AST pass (what the skeleton lacks) |
|---|---|
| Basic blocks and edges | Which successor is the true one and which the false one: the edge into an `if`, ternary or loop body, or into the right operand of `&&`, `\|\|`, `??` |
| `Finalize` and explicit `Error` edges (try, catch, finally) | Assignments: declarators, `x = v`, `x++`, `for (x of ...)`, destructuring, `a.b.c = v` |
| The node-to-block map (`nodes().cfg_id`), used for every AST node | Switch dispatch: the block each `case` is entered by, and what falling through means |
| Block order inside a body | Where an expression ends when it branches (`a ?? b` ends in the block where its paths meet) |

Back edges are found by a depth-first walk, not read from oxc: oxc marks the closing edge of a
`while` or `for` as `Backedge` but a `continue` as an ordinary jump.

## Reachability: the one place the skeleton is not used

"Is this statement dead" is answered by `crate::reachability`, not by oxc's `is_unreachable`.
oxc builds a correct graph of JavaScript, and tsc's binder builds a different one, and every
difference changes which statements tsc calls dead:

- a condition is constant only when it is the bare `true` or `false` keyword; `(true)`, `!true`,
  `1` and `null` are not, while `&&` and `||` carry constants through their operands and `??`
  does not;
- `break` and `continue` jump straight to their target, past an enclosing `finally`;
- a `catch` and a `finally` are entered from the start of their `try`, so they are live whenever
  the `try` is;
- a `switch` with no `default` always falls out of the bottom;
- a diagnostic covers a run of adjacent dead statements, and a function declaration, an empty
  statement, a `var` without initializer or a block ends the run.

`reachability::analyze` replays those rules over the AST and returns the dead statements and
the TS7027 / TS7029 spans. It is a pure function of the program, so definite assignment and the
narrowing resolver can ask the same question and get the same answer. The graph stays what it
is good for, blocks and the node-to-block map, for the dataflow phases below.

Still open here because they need types: a call to a `never`-returning or `asserts false`
function, and a `switch` that exhausts its discriminant. tsc folds both into the same question
when it checks.

## Definite assignment (TS2454)

The same structural walk carries a second thing besides "is this point reachable": which
variables are definitely assigned. Two paths meet by keeping the variables both assigned; a dead
path gives way to the other. Assignments only add variables, so a loop needs no fixpoint: what is
assigned at the top of a loop is what was assigned on the way in.

A tracked variable is a `let` or `var` with a type annotation and no initializer. The walk runs
twice, the first time only to learn which variables are tracked and where they are assigned, so a
read that comes before its declaration (a hoisted `var`) is known to be of a tracked variable.

The rules that are not obvious, all taken from tsc:

- `x = v`, a destructuring, a `for (x of ...)` head and a logical assignment assign; `x += 1` and
  `x++` do not, so the variable still counts as possibly `undefined` afterwards.
- `||=` and `??=` read their target as a condition: where they short-circuit the variable is
  already known not to be `undefined`; `&&=` short-circuits on a value that can be.
- A `catch` and a `finally` start from what was assigned before the `try`, not from what the
  `try` assigned. `break` skips a `finally`.
- A test that names the variable (`if (x)`, `x !== undefined`, `typeof x === "number"`, `x ==
  null`) removes `undefined` on the edge where it rules it out. Anything fancier waits for the
  narrowing resolver.
- Inside a function that is not called where it is written, tsc assumes the variable is assigned,
  unless it is a plain `let` that nothing assigns with `=` anywhere. Then an arrow or function
  expression whose read is past the last assignment continues from the flow where it was created,
  and anything else starts a flow in which nothing is assigned. An async or generator function
  that is called where it is written counts as part of the function around it for this.
- A read where the declared type is `any`, `unknown`, `void`, or holds `undefined`, or is under
  `x!`, is never reported.

The flow pass is arena-free, so it only records the reads. The checker applies the declared-type
rule afterwards, in `unreachable_code`, and not where an identifier's type is inferred: the
expression checker does not cover every expression yet, and a read inside one it skips would be
lost. Where the checker has no type for the variable (it never walked the body the variable is
declared in), the annotation's own syntax decides when it can, and a name that would need
resolving is left alone.

Known to differ from tsc: a `while (v === undefined)` loop nested inside another loop, where tsc
does not report the read in the condition. See `scripts/flow-stress`.

## Return paths (TS2355, TS2366, TS2534, TS7030)

The flow pass records, for every function with a block body, whether the end of the body can be
reached and whether a `return` can be. The checker records each function's declared or inferred
return type where it checks the body. The report pairs the two in tsc's order, for a function whose
end can be reached:

1. a declared type of `void`, `any` or `undefined`, or a union with `void`, is never an error;
2. `never` cannot have a reachable end (TS2534);
3. a declared type and no reachable `return` at all: the function must return a value (TS2355);
4. under strict null checks, a declared type that `undefined` is not assignable to: the function
   lacks an ending return (TS2366);
5. otherwise, under `noImplicitReturns`, not all code paths return a value (TS7030).

Details that are easy to get wrong, all from tsc:

- A `return` counts as explicit only if the flow can reach it, and a bare `return;` counts. One in
  dead code does not, so `if (false) return 1;` leaves a `: number` function with no return at all.
- An unannotated function is checked by its inferred type, which is `void`, `undefined` or `any`
  unless some `return` gives another value. The checker's collected types are used when it has
  them; otherwise the return statements are read: none with a value, or only `undefined`.
- A bare `return;` is itself reported (TS7030) under `noImplicitReturns` only without strict null
  checks. With them tsc checks it as returning `undefined` and reports that instead.
- An immediately invoked function's end is reachable only if the code around it is, and a function
  in dead code that is not invoked there still starts reachable.

Not covered: an annotated generator, and an annotated async function whose `Promise<T>` the
checker cannot read (it resolves to an empty object while the library's `Promise` is not modelled)
unless the syntax of `T` settles it: a keyword, a literal type, a union of those. A name that
would need resolving is left alone.

## The flow walk

The type of a read is found by walking antecedents back from it on the flow table: an
assignment gives the assigned type, a condition narrows the type before it, a join unions its
paths, a loop head iterates until its type stops changing, a `switch` clause narrows by its
tests. `bridge/flow_shadow.rs` does that walk, and it is the only place narrowing across
statements is answered. A read it cannot answer has its declared type.

A condition narrows by `narrow_condition`, a `switch` clause by `narrow_switch_case` /
`narrow_switch_default`, and an assignment by `assigned_narrowed_type`, fed the assigned type
the checking pass recorded. `TSOX_FLOW_TRACE=1` prints the writes the walk could not explain.

## Checking it

`cargo test -p tsox-checker --lib flow::` runs the hand-written cases against
`crates/tsox-checker/tests/flow_fixtures/`, and the invariants (valid ids, a node without an
antecedent is a `Start`, no cycle without a back edge) over every file in `tests/fixtures/`.
The same invariants over a larger corpus:

```text
TSOX_FLOW_CORPUS=.corpus cargo test -p tsox-checker --lib flow::tests::corpus -- --ignored --nocapture
```

`TSOX_FLOW_FILE=x.ts cargo test -p tsox-checker --lib flow::tests::show -- --ignored --nocapture`
prints one file's graph.

## Checking reachability against tsc

`tests/reachability_rules.rs`, `tests/definite_assignment.rs` and `tests/return_paths.rs` pin the exact lines tsc reports for one case per rule above.
`cargo xtask flow-stress run` generates random control flow and compares tsox with tsc line by
line:

```text
cargo xtask flow-stress run --seed 1 --files 400 --codes 7027,7029
cargo xtask flow-stress run --mode assign --seed 1 --files 300 --codes 2454
cargo xtask flow-stress run --mode return --seed 1 --files 300 --codes 2355,2366,2534,7030
```

It prints, per code, how many lines agree and differ, then the statement around the first
differences. Any seed should report 0 differ.
