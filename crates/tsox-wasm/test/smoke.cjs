// Runs the built wasm module under Node: options, the project API and its incremental behavior.
//   TSOX_WASM=/path/to/tsox.js node crates/tsox-wasm/test/smoke.cjs
const assert = require("node:assert/strict");
const path = require("node:path");
const { TsoxChecker, TsoxProject } = require(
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

test("the default checker keeps its historical options", () => {
  const list = new TsoxChecker().checkSource("const a: number[] = [1];\nconst x: number = a[0];\n", "a.ts");
  assert.ok(messages(list).some((m) => m.includes("undefined")), "index access is unchecked-by-default");
});

test("a single source sees the standard library", () => {
  const list = new TsoxChecker().checkSource("const s: string = 'a'.toUpperCase(); [1].map((x) => x);\n", "a.ts");
  assert.deepEqual(messages(list), []);
});

test("options reach the checker", () => {
  const source = "const a: number[] = [1];\nconst x: number = a[0];\n";
  const strict = new TsoxChecker({ strict: true }).checkSource(source, "a.ts");
  assert.equal(strict.length, 0);
  const unchecked = new TsoxChecker({ strict: true, noUncheckedIndexedAccess: true }).checkSource(source, "a.ts");
  assert.ok(messages(unchecked).some((m) => m.includes("undefined")));
});

test("the memory budget follows the memory the embedder says it has", () => {
  const project = new TsoxProject({ "/project/a.ts": "const n: number = 1;\n" }, { availableMemory: 1000000 });
  project.diagnostics("/project/a.ts");
  const stats = project.stats();
  assert.ok(stats.result_bytes > 0);
  assert.equal(stats.budget_bytes, 500000);
});

test("a mistyped option is refused", () => {
  assert.throws(() => new TsoxChecker({ strcit: true }), /unknown compiler option `strcit`/);
  assert.throws(() => new TsoxChecker({ strict: "yes" }), /invalid compiler options/);
});

test("diagnostics carry the tsox and tsc codes and the command-line text", () => {
  const [d] = new TsoxChecker({ strict: true }).checkSource("let y: string = 1;\n", "b.ts");
  assert.match(d.code, /^TSR\d+$/);
  assert.equal(d.tsc_code, "TS2322");
  assert.match(d.text, /^b\.ts:1:\d+: error: TS2322 /);
});

const files = () => ({
  "/project/src/a.ts":
    "import { b } from './b';\nconst n: number = b;\nconst m = [1, 2].map((x) => x * 2).length;\nconst p: Promise<number> = Promise.resolve(1);\nexport const a = n + m;\n",
  "/project/src/b.ts": "export const b: string = 'x';\n",
  "/project/src/unused.ts": "export const u: number = 'never read';\n",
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
  assert.deepEqual(
    { ...project.stats(), pending: 0 },
    { ...before, pending: 0 },
    "recording does no work",
  );
  assert.equal(project.stats().pending, 1);
  assert.equal(project.diagnostics("/project/src/a.ts").length, 0);
  const after = project.stats();
  // A body edit rebuilds no graph; b is checked again.
  assert.deepEqual([after.pending, after.applied, after.builds], [0, 1, before.builds]);
  assert.ok(after.checks > before.checks, "b is checked again");
});

test("bad project input is an error, not a crash", () => {
  const project = new TsoxProject(files());
  assert.throws(() => project.diagnostics("/project/src/none.ts"), /no such file/);
  assert.throws(() => new TsoxProject({}, { root: "relative" }), /absolute/);
  assert.throws(() => new TsoxProject({}, { rot: "/x" }), /unknown project option `rot`/);
});
