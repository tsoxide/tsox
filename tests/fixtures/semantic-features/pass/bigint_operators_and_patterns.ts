let value: bigint = 1n;
value += 2n;
value -= 1n;
value *= 2n;
value /= 2n;
value %= 2n;
value **= 2n;
value <<= 1n;
value >>= 1n;
value &= 3n;
value |= 4n;
value ^= 5n;
value++;
--value;
const relational = value < 4;
const concatenated = value + " units";

type BigIntText = `${bigint}`;
const decimal: BigIntText = "1234";
const negative: BigIntText = "-1234";
const hexadecimal: BigIntText = "0xAB";
const negativeHexadecimal: BigIntText = "-0xAB";

type NumberText = `${number}`;
const decimalNumber: NumberText = "1.25";
const exponentNumber: NumberText = "1e3";

if (typeof value === "bigint") {
  const narrowed: bigint = value;
}

declare let numericUnion: number | bigint;
const updatedNumericUnion = numericUnion++;
const preservedNumericUnion: number | bigint = updatedNumericUnion;
const negatedNumericUnion: number | bigint = -numericUnion;
const invertedNumericUnion: number | bigint = ~numericUnion;
function updateGenericNumeric<T extends number | bigint>(input: T) {
  const incremented = input++;
  const negated = -input;
  const inverted = ~input;
  const accepted: number | bigint = incremented;
  return [negated, inverted, accepted] as const;
}

type BigIntIdentity<T> = T;
type ResolvedBigInt = BigIntIdentity<bigint>;
const resolvedBigInt: ResolvedBigInt = 1n;
type BigIntPartial = Partial<bigint>;
const partialBigInt: BigIntPartial = 1n;
const normalizedBigInt: bigint = partialBigInt;

function genericBigIntMath<T extends bigint>(left: T, right: T) {
  const subtraction: number = left - right;
  const shift: number = left >>> right;
  const negation: number = -left;
  const increment: number = left++;
  return [subtraction, shift, negation, increment] as const;
}
function genericNumericUnionMath<T extends number | bigint>(left: T, right: T) {
  const subtraction: number = left - right;
  return subtraction;
}

function genericBigIntDifferentParameters<T extends bigint, U extends bigint>(
  left: T,
  right: U,
) {
  const subtraction: number = left - right;
  const shift: number = left << right;
  const bitwise: number = left & right;
  return [subtraction, shift, bitwise] as const;
}

function genericBigIntWithNumber<T extends bigint>(left: T, right: number) {
  const subtraction: number = left - right;
  const bitwise: number = left & right;
  return [subtraction, bitwise] as const;
}
