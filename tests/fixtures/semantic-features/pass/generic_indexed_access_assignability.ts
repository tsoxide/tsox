interface HasOptionalNumericValue {
  value?: number;
}

function indexedValueKeepsItsConstraint<T extends HasOptionalNumericValue>(
  value: T["value"],
): number | undefined {
  return value;
}

function indexedValueFitsItsConstraint<T extends { value: number }>(value: T["value"]): number {
  return value;
}

function indexedValueFitsTheWholeKeyUnion<T, K extends keyof T>(value: T[K]): T[keyof T] {
  return value;
}
