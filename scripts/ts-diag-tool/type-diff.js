#!/usr/bin/env node
// Prints the type tsc and tsox each give to the names of a file, and where they differ.
//
// Problem: the corpus compares final diagnostics, so a wrong type shows up as an error many
// lines away from the declaration that went wrong, and finding it meant adding prints to the
// checker and rebuilding. A type that tsox leaves unknown shows up as nothing at all.
// Picked: ask both checkers for the type of the same expression, with no change to either.
// An expression is probed by appending `const __dumpN: never = <expr>;`, which both report as
// "Type 'X' is not assignable to type 'never'". tsc says what the type is; a probe tsox stays
// silent on means tsox does not know the type (unknown or any), which is a finding of its own.
// Cost: the type is printed by each checker's own printer, so two spellings of one type
// (`string[]` and `Array<string>`) are reported as a difference; read those as noise. A name
// both agree on can still hide a difference below it, which --deep looks into.
//
// Usage (from scripts/ts-diag-tool):
//   node type-diff.js <file.ts> [--expr <expression>]... [--deep] [--only-diff]
//                     [--option <key>=<value>]... [--json]
//   <file.ts>   its top-level variables, functions, classes, enums and namespaces are probed;
//               leading `// @target: es2020`, `@strict`, `@lib`, `@noImplicitAny` lines are read.
//   --expr      probe this expression as well (`Intl.PluralRules`, `new Intl.Locale("en")`);
//               with --expr and no other statement the file may be empty.
//   --deep      also probe `name.member` for the first members tsc lists for each name.
//   --only-diff print only the rows where the two disagree.
//   --option    a compiler option for both (`target=es2020`, `lib=es2022,es2023.intl`).
//
// The tsox binary is $TSOX_BIN, else TSOX_BIN in the repository's .tsox-paths file (see
// .tsox-paths.example); a relative value is relative to the repository root. Exit code 1 when
// any probe differs, so it can be used in a script.

"use strict";
const fs = require("fs");
const os = require("os");
const path = require("path");
const { spawnSync } = require("child_process");
const ts = require("typescript");

const REPO = path.resolve(__dirname, "..", "..");

function readPathsFile() {
  const values = {};
  let text = "";
  try {
    text = fs.readFileSync(path.join(REPO, ".tsox-paths"), "utf8");
  } catch (_) {
    return values;
  }
  for (const raw of text.split(/\r?\n/)) {
    const line = raw.trim();
    if (!line || line.startsWith("#")) continue;
    const eq = line.indexOf("=");
    if (eq < 0) continue;
    values[line.slice(0, eq).trim()] = line.slice(eq + 1).trim().replace(/^["']|["']$/g, "");
  }
  return values;
}

function tsoxBinary() {
  const configured = process.env.TSOX_BIN || readPathsFile().TSOX_BIN;
  if (!configured) {
    fail("no tsox binary: set TSOX_BIN in the environment or in .tsox-paths");
  }
  const resolved = path.isAbsolute(configured) ? configured : path.join(REPO, configured);
  if (!fs.existsSync(resolved)) fail(`tsox binary not found at ${resolved}`);
  return resolved;
}

function fail(message) {
  process.stderr.write(`error: ${message}\n`);
  process.exit(2);
}

function parseArgs(argv) {
  const args = { file: null, exprs: [], deep: false, onlyDiff: false, json: false, options: {} };
  for (let i = 0; i < argv.length; i++) {
    const a = argv[i];
    if (a === "--expr") args.exprs.push(argv[++i] ?? fail("--expr needs a value"));
    else if (a === "--deep") args.deep = true;
    else if (a === "--only-diff") args.onlyDiff = true;
    else if (a === "--json") args.json = true;
    else if (a === "--option") {
      const kv = argv[++i] ?? fail("--option needs key=value");
      const eq = kv.indexOf("=");
      if (eq < 0) fail(`--option ${kv}: expected key=value`);
      args.options[kv.slice(0, eq)] = kv.slice(eq + 1);
    } else if (a.startsWith("--")) fail(`unknown option ${a}`);
    else if (!args.file) args.file = a;
    else fail(`unexpected argument ${a}`);
  }
  if (!args.file && args.exprs.length === 0) fail("usage: type-diff.js <file.ts> [--expr <e>]...");
  return args;
}

// `// @key: value` lines at the top of a corpus file, as the options they stand for.
function directives(text) {
  const out = {};
  for (const line of text.split(/\r?\n/)) {
    const m = /^\/\/\s*@(\w+)\s*:\s*(.*?)\s*$/.exec(line);
    if (m) out[m[1].toLowerCase()] = m[2];
  }
  return out;
}

function compilerOptions(text, overrides) {
  const d = directives(text);
  const raw = { target: "es2020", strict: "true" };
  for (const key of ["target", "strict", "lib", "noimplicitany"]) {
    if (d[key] !== undefined) raw[key === "noimplicitany" ? "noImplicitAny" : key] = d[key];
  }
  Object.assign(raw, overrides);
  const options = { noEmit: true, types: [] };
  for (const [key, value] of Object.entries(raw)) {
    if (value === "true") options[key] = true;
    else if (value === "false") options[key] = false;
    else if (key === "lib") options[key] = value.split(",").map((s) => s.trim()).filter(Boolean);
    else options[key] = value;
  }
  return options;
}

// tsc wants enum values and `lib.*.d.ts` names; the tsconfig form is what both tools accept.
function tscOptions(options) {
  const parsed = ts.convertCompilerOptionsFromJson(options, ".");
  if (parsed.errors.length) fail(parsed.errors.map((e) => ts.flattenDiagnosticMessageText(e.messageText, "\n")).join("\n"));
  return { ...parsed.options, noErrorTruncation: true };
}

function topLevelNames(sourceFile) {
  const names = [];
  for (const statement of sourceFile.statements) {
    if (ts.isVariableStatement(statement)) {
      for (const declaration of statement.declarationList.declarations) {
        if (ts.isIdentifier(declaration.name)) names.push(declaration.name.text);
      }
    } else if (
      (ts.isFunctionDeclaration(statement) ||
        ts.isClassDeclaration(statement) ||
        ts.isEnumDeclaration(statement)) &&
      statement.name
    ) {
      names.push(statement.name.text);
    } else if (ts.isModuleDeclaration(statement) && ts.isIdentifier(statement.name)) {
      // A namespace with no value member is not an expression.
      const flags = ts.getCombinedModifierFlags(statement);
      if (!(flags & ts.ModifierFlags.Ambient) || statement.body) names.push(statement.name.text);
    }
  }
  return [...new Set(names)];
}

const IDENT = /^[A-Za-z_$][A-Za-z0-9_$]*$/;

function deepMembers(checker, sourceFile, expression, limit) {
  // The member list comes from the program that holds the real file, so look the name up there.
  const symbol = checker
    .getSymbolsInScope(sourceFile, ts.SymbolFlags.Value)
    .find((s) => s.getName() === expression);
  if (!symbol) return [];
  const type = checker.getTypeOfSymbolAtLocation(symbol, sourceFile);
  return checker
    .getPropertiesOfType(type)
    .map((p) => p.getName())
    .filter((n) => IDENT.test(n))
    .slice(0, limit)
    .map((n) => `${expression}.${n}`);
}

function runTsc(dir, options) {
  const program = ts.createProgram([path.join(dir, "t.ts")], tscOptions(options));
  const source = program.getSourceFile(path.join(dir, "t.ts"));
  const out = [];
  for (const d of ts.getPreEmitDiagnostics(program, source)) {
    if (!d.file || d.start === undefined) continue;
    const { line } = d.file.getLineAndCharacterOfPosition(d.start);
    out.push({ line: line + 1, code: d.code, text: ts.flattenDiagnosticMessageText(d.messageText, "\n") });
  }
  return out;
}

function runTsox(dir, options) {
  const config = { compilerOptions: options, files: ["t.ts"] };
  fs.writeFileSync(path.join(dir, "tsconfig.json"), JSON.stringify(config));
  const result = spawnSync(tsoxBinary(), ["--project", "tsconfig.json", "--no-incremental", "--tsc-codes"], {
    cwd: dir,
    encoding: "utf8",
    maxBuffer: 1 << 28,
  });
  const out = [];
  const lines = (result.stdout || "").split(/\r?\n/);
  for (let i = 0; i < lines.length; i++) {
    const m = /^.*?t\.ts:(\d+):\d+: (error|warning): (TS\d+) (.*)$/.exec(lines[i]);
    if (m) out.push({ line: Number(m[1]), severity: m[2], code: m[3], text: m[4] });
  }
  return out;
}

const NEVER = /Type '([\s\S]*)' is not assignable to type 'never'/;

function probedType(diagnostics, line) {
  const rows = diagnostics.filter((d) => d.line === line);
  for (const row of rows) {
    const m = NEVER.exec(row.text.split("\n")[0]);
    if (m) return { type: m[1].replace(/\s+/g, " ") };
  }
  const other = rows.find((r) => r.severity !== "warning");
  if (other) return { problem: `${other.code} ${other.text.split("\n")[0]}` };
  return { silent: true };
}

function main() {
  const args = parseArgs(process.argv.slice(2));
  const original = args.file ? fs.readFileSync(args.file, "utf8") : "";
  const options = compilerOptions(original, args.options);
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "type-diff-"));
  const file = path.join(dir, "t.ts");

  // The names, and with --deep their members, come from tsc on the file as written.
  fs.writeFileSync(file, original);
  const first = ts.createProgram([file], tscOptions(options));
  const sourceFile = first.getSourceFile(file);
  let expressions = topLevelNames(sourceFile).concat(args.exprs);
  if (args.deep) {
    const checker = first.getTypeChecker();
    const more = [];
    for (const name of topLevelNames(sourceFile)) more.push(...deepMembers(checker, sourceFile, name, 40));
    expressions = expressions.concat(more);
  }
  expressions = [...new Set(expressions)];

  const base = original.split(/\r?\n/).length;
  const probes = expressions.map((e, i) => `const __dump${i}: never = ${e};`);
  fs.writeFileSync(file, `${original}\n${probes.join("\n")}\n`);
  const lineOf = (i) => base + 1 + i;

  const tsc = runTsc(dir, options);
  const tsox = runTsox(dir, options);

  const rows = expressions.map((expression, i) => {
    const a = probedType(tsc, lineOf(i));
    const b = probedType(tsox, lineOf(i));
    let verdict;
    if (a.type !== undefined && b.type !== undefined) verdict = a.type === b.type ? "same" : "DIFF";
    else if (a.type !== undefined && b.silent) verdict = "tsox-unknown";
    else if (a.type !== undefined) verdict = "DIFF";
    else if (a.problem && b.problem) verdict = "both-error";
    else verdict = "tsc-error";
    return { expression, tsc: a.type ?? a.problem ?? "(no report)", tsox: b.type ?? b.problem ?? "(no report: unknown to tsox)", verdict };
  });

  const shown = args.onlyDiff ? rows.filter((r) => r.verdict !== "same") : rows;
  if (args.json) {
    process.stdout.write(JSON.stringify(shown, null, 2) + "\n");
  } else {
    for (const r of shown) {
      process.stdout.write(`${r.verdict.padEnd(13)} ${r.expression}\n`);
      if (r.verdict !== "same") {
        process.stdout.write(`    tsc : ${r.tsc}\n    tsox: ${r.tsox}\n`);
      }
    }
    const count = (v) => rows.filter((r) => r.verdict === v).length;
    process.stdout.write(
      `\n${rows.length} probed: ${count("same")} same, ${count("DIFF")} differ, ${count("tsox-unknown")} unknown to tsox, ${count("tsc-error")} tsc error, ${count("both-error")} both error\n`,
    );
  }
  fs.rmSync(dir, { recursive: true, force: true });
  process.exit(rows.some((r) => r.verdict === "DIFF") ? 1 : 0);
}

main();
