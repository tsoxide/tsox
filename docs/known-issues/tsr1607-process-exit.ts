// Expected: no error. tsc accepts this. tsox reports TSR1607 on line 2.
export function shutdown(code: number): never {
  process.exit(code);
}
