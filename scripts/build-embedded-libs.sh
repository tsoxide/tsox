#!/usr/bin/env bash
# Builds tsox with the checked standard library inside it: build, check the usual library
# sets once, then build again with those results embedded.
set -euo pipefail
cd "$(dirname "$0")/.."
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
mkdir "$work/units" "$work/project"
cargo build --release -p tsox-cli
echo 'export const x: number = 1; document.title;' > "$work/project/a.ts"
# One option set, strict, as most projects are. Each further option set adds megabytes; a project with others
# checks what differs once and keeps it in its disk cache.
printf '{"compilerOptions":{"strict":true,"noEmit":true},"files":["a.ts"]}' > "$work/project/tsconfig.json"
# Diagnostics give a non-zero status; the entries are what is wanted.
TSOX_CACHE_SOURCE_KEYED=1 TSOX_PREBUILT_CACHE=off target/release/tsox \
  --project "$work/project/tsconfig.json" --lib-cache "$work/units" --eager-libs || true
TSOX_LIB_SNAPSHOT="$work/units" cargo build --release -p tsox-cli
