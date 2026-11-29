let numberValue: number = 1n; // error TS2322
let bigintValue: bigint = 1; // error TS2322
let counter = 1n;
counter += 1; // error TS2365
const mixedAddition = 1n + 1; // error TS2365
const unsignedShift = 1n >>> 2n; // error TS2365
let minusCounter: bigint = 1n;
minusCounter -= 1; // error TS2365
let shiftCounter: bigint = 1n;
shiftCounter >>>= 1n; // error TS2365
let bitwiseCounter: bigint = 1n;
bitwiseCounter &= 1; // error TS2365
declare const anyValue: any;
const invalidAnyShift = anyValue >>> 1n; // error TS2365
const unaryPlus = +1n; // error TS2736
const invalidStaticKey = { 1n: "value" }; // error TS1539
const invalidComputedLiteral = { [1n]: "value" }; // error TS2464
const computedBigIntKey: bigint = 3n;
const invalidComputedIdentifier = { [computedBigIntKey]: "value" }; // error TS2464
const bigintKey: bigint = 2n;
const record: Record<string, number> = {};
const invalidIndex = record[bigintKey]; // error TS2538

type BigIntText = `${bigint}`;
const decimalIsNotBigInt: BigIntText = "1.5"; // error TS2322
const exponentIsNotBigInt: BigIntText = "1e3"; // error TS2322
const leadingZeroIsNotBigInt: BigIntText = "01"; // error TS2322

interface BigIntPropertyKeyInterface { 3n: string } // error TS1539
type BigIntPropertyKeyType = { 5n: number }; // error TS1539
class BigIntPropertyKeyClass { 7n: string = "value"; } // error TS1539

declare let invalidUpdateUnion: number | string;
invalidUpdateUnion++; // error TS2356

function genericBigIntCompound<T extends bigint>(target: T, delta: T) {
  target -= delta; // error TS2322
}
function genericNumericUnionCompound<T extends number | bigint>(target: T, delta: T) {
  target -= delta; // error TS2322
}

function genericBigIntPlusNumber<T extends bigint>(left: T, right: number) {
  return left + right; // error TS2365
}
function genericBigIntWithString<T extends bigint>(left: T, right: string) {
  return left - right; // error TS2363
}
