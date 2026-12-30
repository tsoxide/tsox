# npm (WebAssembly)

```sh
npm install @tsox/wasm
```

```js
const { TsoxProject } = require("@tsox/wasm");
const project = new TsoxProject({ "/project/a.ts": "const n: number = 'x';\n" });
console.log(project.diagnostics("/project/a.ts"));
```

In a browser or bundler, call `init()` first:

```js
import init, { TsoxProject } from "@tsox/wasm";
await init();
```

`TsoxProject` takes the files in memory (and optionally a `tsconfig.json` among them), resolves
their imports as the command line does, and checks them incrementally. Each diagnostic has
`severity`, `message`, `file_name` and one-based line and column positions in UTF-16 units.
`cold: true` checks from nothing after every change instead, as `--cold` does on the command line.
