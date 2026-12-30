export type Severity = "Error" | "Warning";

/** One problem found in a project file. Lines and columns are one-based; columns count UTF-16 units. */
export interface Diagnostic {
  severity: Severity;
  message: string;
  /** The file the problem is in, as the project keys it: an absolute path such as `/project/a.ts`. */
  file_name: string;
  start_line: number;
  start_column: number;
  end_line: number;
  end_column: number;
  /** tsox's own code, for example `TSR1002`. Always present. */
  code: string;
  /** The tsc code this maps to, for example `TS2345`. `null` when there is none (a "not yet checked" marker). */
  tsc_code: string | null;
  /** The line the command line prints: `file:line:column: error: TS2322 message`. Its columns count UTF-8 bytes. */
  text: string;
}

/** Compiler options, with tsconfig's names and values. Without `compilerOptions`, tsc's own defaults apply. */
export type CompilerOptions = Record<string, unknown>;

export interface ProjectOptions {
  /** The project root, an absolute path. Default `/project`. */
  root?: string;
  /** The path of a tsconfig inside `files`. With none, one is made from `compilerOptions`. */
  tsconfig?: string;
  /** The `compilerOptions` of a tsconfig, as an object (any tsconfig name and value). */
  compilerOptions?: CompilerOptions;
  /** With `true`, every change drops the project and the next `diagnostics` call checks from nothing. */
  cold?: boolean;
  /** Bytes the embedder has free. It lowers the memory budget reported by `stats()`. */
  availableMemory?: number;
  /**
   * The cache of checked files, which a host can keep across instances: the bundled libraries and
   * the project's own files. A stored file is used only when every answer it relied on holds
   * for this project. The fingerprint names the build the entries came from (default: `buildId()`);
   * entries from another fingerprint are never read. Give `entries` from `takeLibraryEntries()`.
   */
  libraryCache?: { fingerprint?: string; entries?: Array<[string, Uint8Array]> };
}

/** The build this module was made from. `unversioned` when it was built without scripts/build-wasm.sh. */
export declare function buildId(): string;

/**
 * The files this module instance checked since the last call, as `[key, bytes]` pairs. Keep
 * them, and pass them back in `libraryCache.entries` of a later instance to skip checking those
 * libraries again. Lives in this instance only; nothing is written to disk.
 */
export declare function takeLibraryEntries(): Array<[string, Uint8Array]>;

/** What a project has done, so a caller can see that work follows demand. */
export interface ProjectStats {
  /** Reads of the project's own files (the embedded libraries are not counted). */
  reads: number;
  /** Module graphs built. */
  builds: number;
  /** Units the checker ran for. A unit answered from its memo is not counted. */
  checks: number;
  /** Files in the current graph, libraries included; 0 before the first check. */
  files_in_graph: number;
  /** Estimated bytes the results hold. */
  result_bytes: number;
  /** The budget for those results. */
  budget_bytes: number;
  /** The module's linear WebAssembly memory, in bytes. It never shrinks, so this is also its peak. */
  wasm_memory_bytes: number;
}

/**
 * A project of files held in memory, checked incrementally. Only the files in the project are
 * checked, and imports between them are followed. `setFile` and `removeFile` write the file map and
 * do no work; the next `diagnostics` call refreshes the project and rechecks only what the change
 * reaches. The first `diagnostics` call checks every file the project reaches, once.
 *
 * After any call throws a `RuntimeError` or a `RangeError` (the host's stack ran out), discard
 * the module instance: a trap leaves its stack unusable.
 */
export class TsoxProject {
  /** `files` maps absolute paths to text. Throws a string for a bad option or a relative root. */
  constructor(files: Record<string, string>, options?: ProjectOptions);
  setFile(path: string, text: string): void;
  removeFile(path: string): void;
  /** The diagnostics of one file. Throws a string if the file is not in the project. */
  diagnostics(path: string): Diagnostic[];
  stats(): ProjectStats;
  free(): void;
}

/** Browsers and bundlers: call once, with the wasm URL or bytes, before `new TsoxProject()`. */
export default function init(module?: unknown): Promise<unknown>;
