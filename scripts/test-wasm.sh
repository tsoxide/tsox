#!/usr/bin/env bash
# Builds the npm package (WebAssembly) and runs the Node harness in crates/tsox-wasm/test on it:
# options, the project API and its demand behavior, and the depth limits.
#
# Needs what scripts/build-wasm.sh needs, and Node.
set -euo pipefail
cd "$(dirname "$0")/.."

bash scripts/build-wasm.sh
export TSOX_WASM="$PWD/npm/tsox/node/tsox.js"
node crates/tsox-wasm/test/smoke.cjs
node crates/tsox-wasm/test/limits.cjs
node crates/tsox-wasm/test/library_cache.cjs
node crates/tsox-wasm/test/project_cache.cjs
