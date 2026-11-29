// Comparison diagnostics checked against the TypeScript 6.0.3 corpus map.

interface NumberOptional { value?: number }
interface StringOptional { value?: string }
declare const optionalNumber: NumberOptional;
declare const optionalString: StringOptional;
optionalNumber < optionalString; // error TS2365
optionalString < optionalNumber; // error TS2365
optionalNumber > optionalString; // error TS2365
optionalString > optionalNumber; // error TS2365
optionalNumber <= optionalString; // error TS2365
optionalString <= optionalNumber; // error TS2365
optionalNumber >= optionalString; // error TS2365
optionalString >= optionalNumber; // error TS2365
optionalNumber == optionalString; // error TS2367
optionalString == optionalNumber; // error TS2367
optionalNumber != optionalString; // error TS2367
optionalString != optionalNumber; // error TS2367
optionalNumber === optionalString; // error TS2367
optionalString === optionalNumber; // error TS2367
optionalNumber !== optionalString; // error TS2367
optionalString !== optionalNumber; // error TS2367

interface NumberProperty { value: number }
interface StringProperty { value: string }
declare const numberProperty: NumberProperty;
declare const stringProperty: StringProperty;
numberProperty < stringProperty; // error TS2365
numberProperty === stringProperty; // error TS2367

interface LeftShape { shared: string; left: number }
interface RightShape { shared: string; right: boolean }
declare const leftShape: LeftShape;
declare const rightShape: RightShape;
leftShape === rightShape; // error TS2367

interface CallLeft { run(value: number, label: string): void }
interface CallRight { run(value: string): void }
declare const callLeft: CallLeft;
declare const callRight: CallRight;
callLeft < callRight; // error TS2365
callLeft === callRight; // error TS2367

type ConstructLeft = new (value: number) => { result: string };
type ConstructRight = new (value: string) => { result: string };
declare const constructLeft: ConstructLeft;
declare const constructRight: ConstructRight;
constructLeft < constructRight; // error TS2365
constructLeft === constructRight; // error TS2367

type StringIndex = { [key: string]: string };
type NumberIndex = { [key: string]: number };
declare const stringIndex: StringIndex;
declare const numberIndex: NumberIndex;
stringIndex < numberIndex; // error TS2365
stringIndex === numberIndex; // error TS2367

declare const missing: void;
declare const numeric: number;
missing < numeric; // error TS2365
missing === numeric; // error TS2367

enum NumericEnum { First, Second }
declare const enumValue: NumericEnum;
declare const booleanValue: boolean;
enumValue === booleanValue; // error TS2367

declare const emptyObject: {};
declare const objectValue: { toString(): string };

function compareParameters<T, U, V>(t: T, u: U, v: V): void {
    t < u; // error TS2365
    t > u; // error TS2365
    t <= u; // error TS2365
    t >= u; // error TS2365
    t == u; // error TS2367
    t != u; // error TS2367
    t === u; // error TS2367
    t !== u; // error TS2367

    u < t; // error TS2365
    u > t; // error TS2365
    u <= t; // error TS2365
    u >= t; // error TS2365
    u == t; // error TS2367
    u != t; // error TS2367
    u === t; // error TS2367
    u !== t; // error TS2367

    t < v; // error TS2365
    t > v; // error TS2365
    t <= v; // error TS2365
    t >= v; // error TS2365
    t == v; // error TS2367
    t != v; // error TS2367
    t === v; // error TS2367
    t !== v; // error TS2367

    v < t; // error TS2365
    v > t; // error TS2365
    v <= t; // error TS2365
    v >= t; // error TS2365
    v == t; // error TS2367
    v != t; // error TS2367
    v === t; // error TS2367
    v !== t; // error TS2367

    // Unconstrained parameters remain comparable to a concrete object type.
    t === emptyObject;
    t === objectValue;
}

function compareSameConstraint<T extends string, U extends string>(left: T, right: U): void {
    left === right; // error TS2367
}

function compareRelatedConstraint<T extends U, U>(left: T, right: U): void {
    left === right;
}
