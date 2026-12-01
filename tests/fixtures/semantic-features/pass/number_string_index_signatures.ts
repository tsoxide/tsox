interface CompatibleIndexes {
  [key: string]: string | number;
  [index: number]: number;
}

interface GenericCompatibleIndexes<T extends string | number> {
  [key: string]: string | number;
  [index: number]: T;
}

export {};
