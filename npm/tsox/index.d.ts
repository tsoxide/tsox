export type Severity = "Error" | "Warning";

/** One problem found in the checked source. Lines and columns are one-based; columns count UTF-16 units. */
export interface Diagnostic {
  severity: Severity;
  message: string;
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

/**
 * Compiler options, with tsconfig's names. Every value is a boolean. `strict` turns on the strict
 * family unless a member is set explicitly. A name outside this list makes the constructor throw.
 */
export interface CheckerOptions {
  strict?: boolean;
  noImplicitAny?: boolean;
  strictNullChecks?: boolean;
  strictFunctionTypes?: boolean;
  strictBindCallApply?: boolean;
  strictPropertyInitialization?: boolean;
  useUnknownInCatchVariables?: boolean;
  noUncheckedIndexedAccess?: boolean;
  exactOptionalPropertyTypes?: boolean;
  noImplicitOverride?: boolean;
  noImplicitReturns?: boolean;
  noFallthroughCasesInSwitch?: boolean;
  noPropertyAccessFromIndexSignature?: boolean;
  experimentalDecorators?: boolean;
}

export class TsoxChecker {
  /** With no options the checker keeps its historical defaults. Throws a string for an unknown option name. */
  constructor(options?: CheckerOptions);
  /** Checks one TypeScript source text. Throws a string if it cannot be checked at all. */
  checkSource(source: string, fileName: string): Diagnostic[];
  free(): void;
}

export interface ProjectOptions {
  /** The project root, an absolute path. Default `/project`. */
  root?: string;
  /** The path of a tsconfig inside `files`. With none, one is made from `compilerOptions`. */
  tsconfig?: string;
  /** The `compilerOptions` of a tsconfig, as an object (any tsconfig name and value). */
  compilerOptions?: Record<string, unknown>;
}

/** What a project has done, so a caller can see that work follows demand. */
export interface ProjectStats {
  /** Reads of the project's own files (the embedded libraries are not counted). */
  reads: number;
  /** Module graphs built. */
  builds: number;
  /** Times the checker ran over a graph. */
  checks: number;
  /** Recorded changes applied to the files. */
  applied: number;
  /** Recorded changes not yet applied. */
  pending: number;
  /** Files in the current graph, libraries included; 0 before the first check. */
  files_in_graph: number;
}

/**
 * A project of files held in memory, checked on demand. Nothing is read or checked until
 * `diagnostics` asks for a file, and then only that file's imports are followed. `setFile` and
 * `removeFile` only record a change; the next `diagnostics` call applies the batch.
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

/** Browsers and bundlers: call once, with the wasm URL or bytes, before `new TsoxChecker()`. */
export default function init(module?: unknown): Promise<unknown>;
