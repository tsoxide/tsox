---
name: tsox-workflow
description: Use when starting, verifying or handing over a change in tsox, including building patches.
---

# Change loop

1. Note the baseline commit (the latest `newtypes`).
2. Reproduce or measure the problem. No fix without a cause you have seen.
3. When you find an error or a slow path on the way, state the cause and the better fix, then do
   it if it is in scope. Ask first if it changes behaviour a user chose.
4. Make one focused change with its test.
5. `bash scripts/verify.sh <baseline>`; `bash scripts/verify.sh --full` before handover.
6. Commit locally, one subject per commit.

# Verification limits

Do not run the full corpus unless the owner asks. Say which checks ran, on which compiler, and
which did not.

# Handover

The owner commits and pushes. Send nothing until asked. Then:

    bash scripts/make-patches.sh <baseline> [out.mbox]

which the owner applies with `git am out.mbox`.

# Status

Short updates: what is done, what is verified, what is next. Mark a plan item done only when a test
or a measurement shows it.
