// The project's own units across module instances. The write step checks a small project and keeps
// what it stored. Each later step runs in a new process with an edited project: its diagnostics must
// equal a fresh check of the same edit (the reference, with no cache), and the number of units it
// checks again must be the number the edit reaches.
//   TSOX_WASM=/path/to/tsox.js node crates/tsox-wasm/test/project_cache.cjs
const assert = require("node:assert/strict");
const fs = require("node:fs");
const os = require("node:os");
const path = require("node:path");
const { spawnSync } = require("node:child_process");

const wasmPath = process.env.TSOX_WASM || path.resolve(__dirname, "../../../npm/tsox/node/tsox.js");

const base = {
  "/project/a.ts": "export const n: number = 1;\nexport function f(x: number): number {\n  return x;\n}\n",
  "/project/b.ts": "import { n, f } from './a';\nexport const s: string = n;\nexport const r: number = f('x');\n",
  "/project/c.ts": "export const k: number = 3;\n",
};
const options = { compilerOptions: { strict: true } };

// The edits: the files to change, and how many units each reaches (a.ts's export changes reach b.ts).
const cases = {
  exportChanged: { files: { "/project/a.ts": base["/project/a.ts"].replace("export const n: number = 1;", "export const n: string = 'one';") }, misses: 2 },
  bodyOnly: { files: { "/project/a.ts": base["/project/a.ts"].replace("  return x;", "  return x + 0;") }, misses: 1 },
  unrelated: { files: { "/project/c.ts": "export const k: number = 4;\n" }, misses: 1 },
};

if (process.argv[2] === "--child") {
  // argv: node, this file, --child, a placeholder, the mode, the store, the edit.
  const [, , , , mode, store, edit] = process.argv;
  const { TsoxProject, takeLibraryEntries, buildId } = require(wasmPath);
  const files = { ...base, ...(edit ? JSON.parse(edit) : {}) };
  const saved = store && fs.existsSync(store) ? JSON.parse(fs.readFileSync(store, "utf8")) : [];
  const entries = saved.map(([key, b64]) => [key, new Uint8Array(Buffer.from(b64, "base64"))]);
  const libraryCache = mode === "reference" ? undefined : mode === "write" ? {} : { entries };
  const project = new TsoxProject(files, { ...options, libraryCache });
  const diagnostics = Object.keys(files).sort().map((file) => [file, project.diagnostics(file).map((d) => [d.code, d.start_line, d.start_column, d.message])]);
  const taken = mode === "reference" ? [] : takeLibraryEntries();
  if (mode === "write") {
    fs.writeFileSync(store, JSON.stringify(taken.map(([key, bytes]) => [key, Buffer.from(bytes).toString("base64")])));
  }
  console.log(JSON.stringify({ buildId: buildId(), diagnostics, stored: taken.length }));
  process.exit(0);
}

function child(mode, store, edit) {
  const args = [__filename, "--child", "x", mode, store ?? "", edit ? JSON.stringify(edit) : ""];
  const run = spawnSync(process.execPath, args, { encoding: "utf8" });
  if (run.status !== 0) throw new Error(`${mode} step failed: ${run.stderr}`);
  return JSON.parse(run.stdout.trim().split("\n").pop());
}

const dir = fs.mkdtempSync(path.join(os.tmpdir(), "tsox-project-cache-"));
const store = path.join(dir, "project.json");
try {
  const write = child("write", store, null);
  assert.notEqual(write.buildId, "unversioned", "the test needs a build id: build with scripts/build-wasm.sh");
  for (const [name, edit] of Object.entries(cases)) {
    const reference = child("reference", null, edit.files);
    const restored = child("read", store, edit.files);
    assert.deepEqual(restored.diagnostics, reference.diagnostics, `${name}: restored units give a fresh check's diagnostics`);
    assert.equal(restored.stored, edit.misses, `${name}: the edit reaches ${edit.misses} unit(s), and only those are checked again`);
  }
  console.log(`tsox project cache test: ok (stored ${write.stored}; edits checked again: ${Object.values(cases).map((c) => c.misses).join(", ")})`);
} finally {
  fs.rmSync(dir, { recursive: true, force: true });
}
