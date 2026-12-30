# tsox

A TypeScript type checker written in Rust, built to WebAssembly. It checks a project of files held
in memory and returns diagnostics for each file. It is an early release: it reports what it finds
itself and can differ from `tsc`. Please report differences at
https://github.com/tsoxide/tsox/issues.

## Node

```js
const { TsoxProject } = require("tsox");
const project = new TsoxProject({ "/project/a.ts": "const n: number = 'x';\n" });
console.log(project.diagnostics("/project/a.ts"));
```

## Browser / bundler

```js
import init, { TsoxProject } from "tsox"; // or "tsox/web" to force the browser build
await init(); // fetches tsox_bg.wasm next to the module
const project = new TsoxProject({ "/project/a.ts": "let a: string = 1;\n" });
console.log(project.diagnostics("/project/a.ts"));
```

Each diagnostic has `severity`, `message`, `file_name` (the absolute path of the file), one-based
`start_line`, `start_column`, `end_line`, `end_column` (columns count UTF-16 units, as JavaScript
strings do), `code` (tsox's own, `TSR1002`), `tsc_code` (the tsc code it maps to, or `null`) and
`text` (the line the command line prints).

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
project.diagnostics("/project/src/a.ts"); // refreshes the project, then checks what the change reaches
project.stats(); // { reads, builds, checks, files_in_graph, result_bytes, budget_bytes, wasm_memory_bytes }
```

Paths are absolute. The standard library files are inside the module, so no file system is
needed. The first `diagnostics` call builds one module graph over every file the project reaches;
the other files are then lookups in that result. Without `compilerOptions`, tsc's own defaults
apply. With `cold: true`, every change is followed by a check from nothing, which is the reference
the default is compared against.

Pass `root` to use another project root and `tsconfig` to use a configuration file among the files
you give. A name that is not a project option makes the constructor throw.

## Keeping checked files

A new module instance checks the files again, unless the host gives it the entries an earlier
instance checked. That covers the bundled libraries and the project's own files. `takeLibraryEntries()` returns those entries; keep them however the
host stores data, and pass them back in `libraryCache`:

```js
const first = new TsoxProject(files, { libraryCache: {} });
first.diagnostics("/project/a.ts");
const kept = takeLibraryEntries(); // [key, Uint8Array] pairs; save them

// later, in a new instance (a new page load, or another process):
const second = new TsoxProject(files, { libraryCache: { entries: kept } });
```

A stored file is used only when every answer it relied on holds: the imports it asked about,
the declarations it read, and the options it depended on. An edit that changes one of those answers
makes the file check again, and nothing else. Entries are tied to the build that wrote them
(`buildId()`, or a `fingerprint` the host names), so a rebuilt package never reads them. Persisting
is up to the host; nothing is written to disk here. On the ky repository, restoring the entries
made a fresh check about 3.5 times faster (1.3 s against 4.4 s), and the entries came to about 16 MB.

## Limits

- A file may nest `(`, `[` and `{` 256 levels deep. Deeper input throws a string, and the
  instance keeps working.
- A single expression chain of about 8,000 terms or more (`1 + 1 + ...`, `a.b.c...`) can
  overflow the host's stack, which throws a `RangeError` or a `RuntimeError`. After either, the
  instance is unusable: create a new one (instantiate the module again). Chains up to about
  4,000 terms check normally, and past that the checker answers with a "nested too deeply"
  diagnostic until the host's limit.
- Changing a file does not rebuild the project. The next `diagnostics` call checks only the units
  the change reaches; the rest are answered from the last result. Adding or removing a file
  rebuilds the module graph.
