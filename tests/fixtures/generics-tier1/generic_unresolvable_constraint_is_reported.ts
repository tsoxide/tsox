// `typeof globalThis.foo` is not something this checker's type resolver understands, so
// this bound cannot be resolved and T is left unconstrained.
function first<T extends typeof globalThis.foo>(item: T): T {
  return item;
}
