#!/usr/bin/env bash
# Writes every commit since <baseline> as one mbox, for `git am`.
set -euo pipefail
cd "$(dirname "$0")/.."
base="${1:?usage: make-patches.sh <baseline> [out.mbox]}"
out="${2:-tsox-since-${base:0:12}.mbox}"
if [ -n "$(git status --porcelain --untracked-files=no)" ]; then
  echo "make-patches: uncommitted changes would be left out. Commit or stash first." >&2
  exit 1
fi
git format-patch --stdout "$base"..HEAD >"$out"
echo "$(git rev-list --count "$base"..HEAD) patch(es) -> $out"
