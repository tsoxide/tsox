interface FloatTag {
  readonly [Symbol.toStringTag]: "Float32Array";
}
interface IntegerTag {
  readonly [Symbol.toStringTag]: "Int32Array";
}

declare const floatTag: FloatTag;
declare const integerTag: IntegerTag;
const floatName: "Float32Array" = floatTag[Symbol.toStringTag];
const integerName: "Int32Array" = integerTag[Symbol.toStringTag];
