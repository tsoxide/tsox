interface FloatTag {
  readonly [Symbol.toStringTag]: "Float32Array";
}
interface IntegerTag {
  readonly [Symbol.toStringTag]: "Int32Array";
}

declare const floatTag: FloatTag;
const integerTag: IntegerTag = floatTag; // error TS2322
