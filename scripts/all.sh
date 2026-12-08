#!/usr/bin/env bash
# One entry point: builds every binary the corpus, harness and benches need, then runs them.
#   ./scripts/all.sh            build + corpus verify (fast loop)
#   ./scripts/all.sh corpus     same
#   ./scripts/all.sh update     build + corpus update + status --readme + owners
#   ./scripts/all.sh harness [args]   build + harness (tsox vs tsc/tsgo; default Zustand)
#   ./scripts/all.sh bench [name]     build + cargo bench (all, or one e.g. checker_benchmark)
#   ./scripts/all.sh test       full scripts/ci.sh
#   ./scripts/all.sh build      only build the binaries
# Needs: rust toolchain, node + npm (corpus compare uses real tsc), git.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
cmd="${1:-corpus}"; [ $# -gt 0 ] && shift

# Where cargo puts binaries (honors CARGO_TARGET_DIR / ~/.cargo/config.toml, so it need not be ./target).
TARGET="$(cargo metadata --format-version 1 --no-deps 2>/dev/null | sed -n 's/.*"target_directory":"\([^"]*\)".*/\1/p')"
TARGET="${TARGET:-$PWD/target}"
REL="$TARGET/release"
XT="$REL/xtask"

works() { [ -x "$1" ] && "$1" --version >/dev/null 2>&1; }

build() {
  # Prebuilt binaries (the tarball) are used only when they actually run on this machine;
  # otherwise (other OS, missing file) everything is built from source.
  if [ -z "${REBUILD:-}" ] && works "$REL/tsox" && works "$XT"; then
    export TSOX_BIN="$REL/tsox"; return
  fi
  # module-resolution is required: without it the corpus has no project mode.
  cargo build --release --bin tsox --features module-resolution
  cargo build --release --bin xtask --bin harness
  export TSOX_BIN="$REL/tsox"
  for f in "$TSOX_BIN" "$XT"; do
    [ -x "$f" ] || { echo "build finished but $f is missing; run: cargo build --release --workspace --features module-resolution"; exit 1; }
  done
}

case "$cmd" in
  build)   build ;;
  corpus)  build; "$XT" corpus run && "$XT" corpus verify ;;
  update)  build; "$XT" corpus run && "$XT" corpus update \
             && "$XT" corpus status --readme && "$XT" owners ;;
  harness) cargo build --release --bin tsox --features module-resolution
           cargo build --release --bin harness
           export TSOX_BIN="$REL/tsox"
           "$REL/harness" "$@" ;;
  bench)   cargo bench --features module-resolution ${1:+--bench "$1"} ;;
  test)    exec bash scripts/ci.sh ;;
  *) echo "unknown: $cmd (build|corpus|update|harness|bench|test)"; exit 2 ;;
esac
