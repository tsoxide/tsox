// Runs the built wasm module under Node: the project API, its options and its incremental behavior.
//   TSOX_WASM=/path/to/tsox.js node crates/tsox-wasm/test/smoke.cjs
const assert = require("node:assert/strict");
const path = require("node:path");
const { TsoxProject } = require(
  process.env.TSOX_WASM || path.resolve(__dirname, "../../../npm/tsox/node/tsox.js"),
);

function test(name, body) {
  try {
    body();
    console.log("ok   ", name);
  } catch (error) {
    console.log("FAIL ", name, "\n     ", error.message);
    process.exitCode = 1;
  }
}

const messages = (list) => list.map((d) => d.message);

const files = () => ({
  "/project/src/a.ts":
    "import { b } from './b';\nconst n: number = b;\nconst m = [1, 2].map((x) => x * 2).length;\nconst p: Promise<number> = Promise.resolve(1);\nexport const a = n + m;\n",
  "/project/src/b.ts": "export const b: string = 'x';\n",
  "/project/src/unused.ts": "export const u: number = 'never read';\n",
});

test("a project with no options uses tsc's defaults", () => {
  const list = new TsoxProject({
    "/project/a.ts": "const a: number[] = [1];\nconst x: number = a[0];\n",
  }).diagnostics("/project/a.ts");
  assert.deepEqual(list, []);
});

test("a single file in a project sees the standard library", () => {
  const project = new TsoxProject(
    { "/project/a.ts": "const s: string = 'a'.toUpperCase(); [1].map((x) => x);\n" },
    { compilerOptions: { strict: true } },
  );
  assert.deepEqual(project.diagnostics("/project/a.ts"), []);
});

test("compiler options reach the checker", () => {
  const source = "const a: number[] = [1];\nconst x: number = a[0];\n";
  const project = (compilerOptions) =>
    new TsoxProject({ "/project/a.ts": source }, { compilerOptions }).diagnostics("/project/a.ts");
  assert.equal(project({ strict: true }).length, 0);
  assert.ok(
    messages(project({ strict: true, noUncheckedIndexedAccess: true })).some((m) => m.includes("undefined")),
  );
});

test("stats report the module's linear memory, in whole wasm pages", () => {
  const project = new TsoxProject({ "/project/a.ts": "const n: number = 1;\n" });
  project.diagnostics("/project/a.ts");
  const { wasm_memory_bytes } = project.stats();
  assert.ok(wasm_memory_bytes > 0, "the module has memory");
  assert.equal(wasm_memory_bytes % 65536, 0, "linear memory grows in 64 KiB pages");
});

test("the memory budget follows the memory the embedder says it has", () => {
  const project = new TsoxProject({ "/project/a.ts": "const n: number = 1;\n" }, { availableMemory: 500000 });
  project.diagnostics("/project/a.ts");
  const stats = project.stats();
  assert.ok(stats.result_bytes > 0);
  assert.equal(stats.budget_bytes, 500000);
});

test("diagnostics carry the tsox and tsc codes and the command-line text", () => {
  const [d] = new TsoxProject(
    { "/project/src/b.ts": "let y: string = 1;\n" },
    { compilerOptions: { strict: true } },
  ).diagnostics("/project/src/b.ts");
  assert.match(d.code, /^TSR\d+$/);
  assert.equal(d.tsc_code, "TS2322");
  assert.equal(d.file_name, "/project/src/b.ts");
  assert.match(d.text, /^\/project\/src\/b\.ts:1:\d+: error: TS2322 /);
});

test("a project file is checked with what it imports, and the libraries are embedded", () => {
  const project = new TsoxProject(files(), { compilerOptions: { strict: true } });
  const list = project.diagnostics("/project/src/a.ts");
  assert.deepEqual(list.map((d) => d.tsc_code), ["TS2322"], messages(list).join("; "));
  assert.equal(list[0].start_line, 2);
});

test("the project is checked once; a file nothing imports is a lookup", () => {
  const project = new TsoxProject(files(), { compilerOptions: { strict: true } });
  project.diagnostics("/project/src/a.ts");
  const afterFirst = project.stats();
  // A file nothing imports is part of that build, so asking for it costs no build and no check.
  project.diagnostics("/project/src/unused.ts");
  const later = project.stats();
  assert.equal(later.builds, afterFirst.builds, "no second build");
  assert.equal(later.checks, afterFirst.checks, "no second check");
  assert.ok(later.files_in_graph >= afterFirst.files_in_graph, "the graph covers the project");
});

test("a cold project gives the same diagnostics", () => {
  const sample = () => ({
    "/project/src/a.ts": "export const a: number = 'x';\nexport const d = document.title;\n",
    "/project/src/b.ts": "import { a } from './a';\nexport const b: string = a;\n",
  });
  const incremental = new TsoxProject(sample(), { compilerOptions: { strict: true } });
  const cold = new TsoxProject(sample(), { cold: true, compilerOptions: { strict: true } });
  for (const path of ["/project/src/a.ts", "/project/src/b.ts"]) {
    assert.deepEqual(cold.diagnostics(path), incremental.diagnostics(path), path);
  }
  assert.throws(() => new TsoxProject(sample(), { cold: "yes" }), /`cold` must be true or false/);
});

test("a change is recorded and applied on the next request", () => {
  const project = new TsoxProject(files(), { compilerOptions: { strict: true } });
  project.diagnostics("/project/src/a.ts");
  const before = project.stats();
  project.setFile("/project/src/b.ts", "export const b: number = 1;\n");
  const recorded = project.stats();
  assert.equal(recorded.builds, before.builds, "recording does no build");
  assert.equal(recorded.checks, before.checks, "recording does no check");
  assert.equal(project.diagnostics("/project/src/a.ts").length, 0);
  const after = project.stats();
  // A body edit rebuilds no graph; b is checked again.
  assert.equal(after.builds, before.builds);
  assert.ok(after.checks > before.checks, "b is checked again");
});

test("a file added or removed changes the graph on the next request", () => {
  const project = new TsoxProject(
    { "/project/src/a.ts": "import { b } from './b';\nexport const n: number = b;\n" },
    { compilerOptions: { strict: true } },
  );
  assert.ok(messages(project.diagnostics("/project/src/a.ts")).some((m) => m.includes("Cannot find module")));
  project.setFile("/project/src/b.ts", "export const b: number = 1;\n");
  assert.deepEqual(project.diagnostics("/project/src/a.ts"), []);
  project.removeFile("/project/src/b.ts");
  assert.ok(messages(project.diagnostics("/project/src/a.ts")).some((m) => m.includes("Cannot find module")));
});

test("bad project input is an error, not a crash", () => {
  const project = new TsoxProject(files());
  assert.throws(() => project.diagnostics("/project/src/none.ts"), /no such file/);
  assert.throws(() => new TsoxProject({}, { root: "relative" }), /absolute/);
  assert.throws(() => new TsoxProject({}, { rot: "/x" }), /unknown project option `rot`/);
});
