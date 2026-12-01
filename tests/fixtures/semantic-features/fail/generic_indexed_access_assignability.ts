interface HasNumericValue {
  value: number;
}

function indexedValueCannotWidenToString<T extends HasNumericValue>(value: T["value"]): string {
  return value; // error TS2322
}

function unconstrainedIndexedValueCannotAssumeNumber<T, K extends keyof T>(value: T[K]): number {
  return value; // error TS2322
}

function genericKeyofValueCannotAssumeNumber<T>(value: T[keyof T]): number {
  return value; // error TS2322
}
