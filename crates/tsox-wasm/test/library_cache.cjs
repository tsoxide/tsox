// The library cache across module instances. Each step runs in its own process, so nothing can
// be shared in memory: the write step checks the bundled libraries and keeps what the checker
// stored; the read step gives those entries to a new instance; the other-build step gives them to
// an instance whose fingerprint differs, which must not use them.
//   TSOX_WASM=/path/to/tsox.js node crates/tsox-wasm/test/library_cache.cjs
const assert = require("node:assert/strict");
const fs = require("node:fs");
const os = require("node:os");
const path = require("node:path");
const { spawnSync } = require("node:child_process");

const wasmPath = process.env.TSOX_WASM || path.resolve(__dirname, "../../../npm/tsox/node/tsox.js");

const files = {
  "/project/a.ts":
    "export const n: number = [1, 2].map((x) => x * 2).length;\n" +
    "export const t: string = document.title;\n" +
    "export const bad: number = 'x';\n",
};
const options = { compilerOptions: { strict: true } };

if (process.argv[2] === "--child") {
  // argv: node, this file, --child, a placeholder, the mode, the store.
  const [, , , , mode, store] = process.argv;
  const { TsoxProject, takeLibraryEntries, buildId } = require(wasmPath);
  const saved = store && fs.existsSync(store) ? JSON.parse(fs.readFileSync(store, "utf8")) : [];
  const entries = saved.map(([key, b64]) => [key, new Uint8Array(Buffer.from(b64, "base64"))]);
  const libraryCache =
    mode === "write" ? {} : mode === "read" ? { entries } : { fingerprint: "a different build", entries };
  const project = new TsoxProject(files, { ...options, libraryCache });
  const diagnostics = project.diagnostics("/project/a.ts").map((d) => [d.code, d.start_line, d.start_column, d.message]);
  const taken = takeLibraryEntries();
  if (mode === "write") {
    fs.writeFileSync(store, JSON.stringify(taken.map(([key, bytes]) => [key, Buffer.from(bytes).toString("base64")])));
  }
  console.log(JSON.stringify({ buildId: buildId(), diagnostics, stored: taken.length }));
  process.exit(0);
}

function child(mode, store) {
  const run = spawnSync(process.execPath, [__filename, "--child", "x", mode, store], { encoding: "utf8" });
  if (run.status !== 0) throw new Error(`${mode} step failed: ${run.stderr}`);
  return JSON.parse(run.stdout.trim().split("\n").pop());
}

const dir = fs.mkdtempSync(path.join(os.tmpdir(), "tsox-library-cache-"));
const store = path.join(dir, "library.json");
try {
  const write = child("write", store);
  assert.notEqual(write.buildId, "unversioned", "the test needs a build id: build with scripts/build-wasm.sh");
  assert.ok(write.stored > 0, "the first instance stores the library units it checks");

  const read = child("read", store);
  assert.deepEqual(read.diagnostics, write.diagnostics, "a restored library gives the same diagnostics");
  assert.ok(read.stored < write.stored, `a new instance checks fewer library units (stored ${read.stored}, was ${write.stored})`);

  const other = child("other", store);
  assert.deepEqual(other.diagnostics, write.diagnostics, "another build gives the same diagnostics");
  assert.equal(other.stored, write.stored, "another build's fingerprint reads none of the entries");

  console.log(`tsox library cache test: ok (stored ${write.stored}; a new instance stored ${read.stored}; another build stored ${other.stored})`);
} finally {
  fs.rmSync(dir, { recursive: true, force: true });
}
