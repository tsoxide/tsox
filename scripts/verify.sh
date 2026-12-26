#!/usr/bin/env bash
# The fast gate while working: formatting, layering, and the tests of what changed.
#   bash scripts/verify.sh <baseline>   crates changed since <baseline>, plus the CLI tests
#   bash scripts/verify.sh --full       the whole branch gate (scripts/ci.sh)
# Never runs the corpus. TSOX_IGNORE_RUST_VERSION=1 builds with an older compiler.
set -euo pipefail
cd "$(dirname "$0")/.."

flags=()
[ -n "${TSOX_IGNORE_RUST_VERSION:-}" ] && flags+=(--ignore-rust-version)

base="${1:?usage: verify.sh <baseline> | --full}"
if [ "$base" = "--full" ]; then
  exec bash scripts/ci.sh
fi
git rev-parse --verify --quiet "$base^{commit}" >/dev/null || { echo "verify: unknown baseline $base" >&2; exit 2; }

cargo fmt --all -- --check
cargo run "${flags[@]}" -q -p tsox-xtask --bin xtask -- layering
cargo run "${flags[@]}" -q -p tsox-xtask --bin xtask -- owners --check

changed=$( (git diff --name-only "$base"; git ls-files --others --exclude-standard) | sort -u)
packages=(-p tsox-cli)
for crate in $(sed -n 's#^crates/\([^/]*\)/.*#\1#p' <<<"$changed" | sort -u); do
  [ "$crate" = tsox-cli ] || packages+=(-p "$crate")
done
if grep -qE '^(src|tests)/' <<<"$changed"; then
  packages+=(-p tsox)
fi
echo "==> cargo test ${packages[*]}"
cargo test "${flags[@]}" --locked "${packages[@]}"
echo "==> verify passed"
