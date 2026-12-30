// The depth limits of the built module, one fresh process per input. A trap leaves an instance
// unusable, so every case must start from a new process, not a new `TsoxProject`.
//   TSOX_WASM=/path/to/tsox.js node crates/tsox-wasm/test/limits.cjs
const { spawnSync } = require("node:child_process");
const path = require("node:path");

if (process.argv[2] === "--case") {
  const [kind, count] = [process.argv[3], Number(process.argv[4])];
  const { TsoxProject } = require(
    process.env.TSOX_WASM || path.resolve(__dirname, "../../../npm/tsox/node/tsox.js"),
  );
  const make = {
    sum: (n) => "const x = " + Array(n).fill("1").join("+") + ";",
    parens: (n) => "const x = " + "(".repeat(n) + "1" + ")".repeat(n) + ";",
    objects: (n) => "const x = " + "{a:".repeat(n) + "1" + "}".repeat(n) + ";",
    arrays: (n) => "const x = " + "[".repeat(n) + "1" + "]".repeat(n) + ";",
    calls: (n) => "declare function f(x: any): any;\nconst x = " + "f(".repeat(n) + "1" + ")".repeat(n) + ";",
  }[kind];
  try {
    const list = new TsoxProject({ "/project/a.ts": make(count) }).diagnostics("/project/a.ts");
    console.log(list.some((d) => /nested too deeply/.test(d.message)) ? "diagnostic" : "ok");
  } catch (error) {
    console.log(typeof error === "string" ? "refused" : "TRAP " + error.name);
  }
  process.exit(0);
}

// What each case may do. `refused` and `diagnostic` are clean answers; a TRAP is a failure.
const cases = [
  ["objects", 100, ["ok"]],
  ["objects", 256, ["ok"]],
  ["objects", 257, ["refused"]],
  ["objects", 1000, ["refused"]],
  ["arrays", 1000, ["refused"]],
  ["calls", 1000, ["refused"]],
  ["parens", 1000, ["refused"]],
  ["sum", 1000, ["ok"]],
  ["sum", 4300, ["ok", "diagnostic"]],
];
let failed = 0;
for (const [kind, count, allowed] of cases) {
  const run = spawnSync(process.execPath, [__filename, "--case", kind, String(count)], { encoding: "utf8" });
  const got = run.stdout.trim().split("\n").pop();
  const good = allowed.includes(got);
  if (!good) failed++;
  console.log(good ? "ok   " : "FAIL ", `${kind} ${count}: ${got}`);
}
process.exit(failed ? 1 : 0);
