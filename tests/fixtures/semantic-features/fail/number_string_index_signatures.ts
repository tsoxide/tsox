interface IncompatibleIndexes {
  [key: string]: string;
  [index: number]: number; // error TS2413
}

interface IncompatibleInheritedIndexes extends StringIndexBase, NumberIndexBase {} // error TS2413
interface StringIndexBase { [key: string]: { a: any } }
interface NumberIndexBase { [index: number]: {} }

export {};
