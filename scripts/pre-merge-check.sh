#!/usr/bin/env bash
# Checks to run before merging. Stops at the first failure.
set -euo pipefail

if [ -n "$(git status --porcelain)" ]; then
  echo "pre-merge: the working tree is not clean. Commit or stash first." >&2
  git status --short >&2
  exit 1
fi

echo "pre-merge: formatting"
cargo fmt --all -- --check

echo "pre-merge: layering"
cargo xtask layering

echo "pre-merge: default build behaves like tsc (no experimental code in the checker tests)"
cargo test -p tsox-checker

echo "pre-merge: experimental build"
cargo test -p tsox-checker --features experimental

echo "pre-merge: inspection tests (root crate)"
cargo test --features experimental --test insight_impact

echo "pre-merge: CLI in both configurations"
cargo check -p tsox-cli
cargo check -p tsox-cli --features experimental

echo "pre-merge: all checks passed"
