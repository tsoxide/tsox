# npm (WebAssembly)

```sh
npm install @tsox/wasm
```

```js
const { TsoxChecker } = require("@tsox/wasm");
const checker = new TsoxChecker();
console.log(checker.checkSource("const n: number = 'x';", "a.ts"));
```

In a browser or bundler, call `init()` first:

```js
import init, { TsoxChecker } from "@tsox/wasm";
await init();
```

Each diagnostic has `severity`, `message`, `file_name` and one-based line and column
positions in UTF-16 units.

`TsoxChecker` checks one source string on its own, with no module resolution. For several
files that import each other, use `TsoxProject`: it takes the files in memory (and optionally a
`tsconfig.json` among them), resolves their imports as the command line does, and checks them
incrementally. `cold: true` checks from nothing after every change instead, as `--cold` does on the
command line.
