// Runs against a built package: `scripts/build-wasm.sh && node npm/tests/smoke.js`.
const assert = require("assert");
const { TsoxChecker } = require("../tsox");

const checker = new TsoxChecker();
const clean = checker.checkSource("export const n: number = 1;\n", "ok.ts");
assert.deepStrictEqual(clean, [], "a clean file has no diagnostics");

const bad = checker.checkSource("const n: number = 'x';\n", "bad.ts");
assert.ok(bad.length >= 1, "a type error is reported");
assert.strictEqual(bad[0].severity, "Error");
assert.strictEqual(bad[0].file_name, "bad.ts");
assert.strictEqual(bad[0].start_line, 1, "lines are one-based");
// tsc reports a declaration's mismatch on the variable name (`n`, column 7), not on the
// initializer (`'x'`). Verified with tsc 5: `bad.ts(1,7): error TS2322`.
assert.strictEqual(bad[0].start_column, 7, "columns are one-based");

// UTF-16 columns: the astral character counts as two units. The name `n` sits at UTF-16
// column 23; tsc 5 reports `wide.ts(1,23): error TS2322` for the same input.
const wide = checker.checkSource("const s = '😀'; const n: number = 'x';\n", "wide.ts");
assert.strictEqual(wide[0].start_column, 23, "the astral character counts as two UTF-16 units");
console.log("tsox wasm smoke test: ok");
