# tsox

A TypeScript type checker written in Rust, built to WebAssembly. It checks one source string and
returns diagnostics. It is an early release: it reports what it finds itself and can differ from
`tsc`. Please report differences at https://github.com/tsoxide/tsox/issues.

## Node

```js
const { TsoxChecker } = require("tsox");
const checker = new TsoxChecker();
const diagnostics = checker.checkSource("const n: number = 'x';", "a.ts");
console.log(diagnostics);
```

## Browser / bundler

```js
import init, { TsoxChecker } from "tsox"; // or "tsox/web" to force the browser build
await init(); // fetches tsox_bg.wasm next to the module
const checker = new TsoxChecker();
console.log(checker.checkSource("let a: string = 1;", "a.ts"));
```

Each diagnostic has `severity`, `message`, `file_name`, one-based `start_line`, `start_column`,
`end_line`, `end_column` (columns count UTF-16 units, as JavaScript strings do), `code` (tsox's
own, `TSR1002`), `tsc_code` (the tsc code it maps to, or `null`) and `text` (the line the command
line prints).

## Options

```js
const checker = new TsoxChecker({ strict: true, noUncheckedIndexedAccess: true });
```

Names are tsconfig's and every value is a boolean. With no argument the checker keeps its
historical defaults. A name that is not an option makes the constructor throw, so a typo does not
silently check under other options.

## Projects

```js
const project = new TsoxProject(
  {
    "/project/src/a.ts": "import { b } from './b';\nconst n: number = b;\n",
    "/project/src/b.ts": "export const b: string = 'x';\n",
  },
  { compilerOptions: { strict: true } },
);
project.diagnostics("/project/src/a.ts"); // the first call checks every file of the project, once
project.setFile("/project/src/b.ts", "export const b: number = 1;\n"); // recorded, no work yet
project.diagnostics("/project/src/a.ts"); // applies the change, then checks again
project.stats(); // { reads, builds, checks, applied, pending, files_in_graph }
```

Paths are absolute. The standard library files are inside the module, so no file system is
needed. The first `diagnostics` call builds one module graph over every file in the project; the
other files are then lookups in that result. With `cold: true`, every change is followed by a check from
nothing, which is the reference the default is compared against.

## Limits

- A file may nest `(`, `[` and `{` 256 levels deep. Deeper input throws a string, and the
  instance keeps working.
- A single expression chain of about 8,000 terms or more (`1 + 1 + ...`, `a.b.c...`) can
  overflow the host's stack, which throws a `RangeError` or a `RuntimeError`. After either, the
  instance is unusable: create a new one (instantiate the module again). Chains up to about
  4,000 terms check normally, and past that the checker answers with a "nested too deeply"
  diagnostic until the host's limit.
- Changing a file does not rebuild the project. The next `diagnostics` call applies the batch of
  changes and checks only the units they reach; the rest are answered from the last result. Adding
  or removing a file rebuilds the module graph.
