// Generated once from the old scripts/coverage-probes.py; edit by hand from here.
/// (area, name, files). Each probe is a tiny project; tsc is the reference.
pub const PROBES: &[(&str, &str, &[(&str, &str)])] = &[
    (
        r#"Basics"#,
        r#"assign wrong primitive"#,
        &[(r#"a.ts"#, r####"export const x: number = "a";"####)],
    ),
    (
        r#"Basics"#,
        r#"call with wrong argument"#,
        &[(
            r#"a.ts"#,
            r####"function f(a: number) {}
f("x");
export {};"####,
        )],
    ),
    (
        r#"Basics"#,
        r#"wrong argument count"#,
        &[(
            r#"a.ts"#,
            r####"function f(a: number) {}
f();
export {};"####,
        )],
    ),
    (
        r#"Basics"#,
        r#"implicit any parameter"#,
        &[(
            r#"a.ts"#,
            r####"function f(a) {}
export {};"####,
        )],
    ),
    (
        r#"Basics"#,
        r#"undefined name"#,
        &[(r#"a.ts"#, r####"export const y = notDeclared;"####)],
    ),
    (
        r#"Basics"#,
        r#"null not assignable"#,
        &[(r#"a.ts"#, r####"export const x: string = null;"####)],
    ),
    (
        r#"Basics"#,
        r#"possibly null access"#,
        &[(
            r#"a.ts"#,
            r####"function f(x: string | null) { return x.length; }
export {};"####,
        )],
    ),
    (
        r#"Basics"#,
        r#"use before assigned"#,
        &[(
            r#"a.ts"#,
            r####"function f() { let a: number; return a + 1; }
export {};"####,
        )],
    ),
    (
        r#"Basics"#,
        r#"return type mismatch"#,
        &[(
            r#"a.ts"#,
            r####"function f(): number { return "x"; }
export {};"####,
        )],
    ),
    (
        r#"Basics"#,
        r#"duplicate identifier"#,
        &[(
            r#"a.ts"#,
            r####"let a = 1;
let a = 2;
export {};"####,
        )],
    ),
    (
        r#"Narrowing"#,
        r#"typeof narrowing"#,
        &[(
            r#"a.ts"#,
            r####"function f(x: string | number) { if (typeof x === "string") { return x.toFixed(); } return x; }
export {};"####,
        )],
    ),
    (
        r#"Narrowing"#,
        r#"truthiness narrowing"#,
        &[(
            r#"a.ts"#,
            r####"function f(x: string | undefined) { if (x) { return x.length; } return x.length; }
export {};"####,
        )],
    ),
    (
        r#"Narrowing"#,
        r#"in operator narrowing"#,
        &[(
            r#"a.ts"#,
            r####"function f(x: {a: 1} | {b: 2}) { if ("a" in x) { return x.b; } return 0; }
export {};"####,
        )],
    ),
    (
        r#"Narrowing"#,
        r#"discriminated union"#,
        &[(
            r#"a.ts"#,
            r####"type S = {k: "a"; a: number} | {k: "b"; b: string};
function f(s: S) { switch (s.k) { case "a": return s.b; default: return s.b; } }
export {};"####,
        )],
    ),
    (
        r#"Narrowing"#,
        r#"type predicate"#,
        &[(
            r#"a.ts"#,
            r####"function isS(x: unknown): x is string { return typeof x === "string"; }
function g(x: unknown) { if (isS(x)) { x.toFixed(); } }
export {};"####,
        )],
    ),
    (
        r#"Narrowing"#,
        r#"instanceof narrowing"#,
        &[(
            r#"a.ts"#,
            r####"class A { a = 1 } class B { b = 2 }
function f(x: A | B) { if (x instanceof A) { return x.b; } return x.b; }
export {};"####,
        )],
    ),
    (
        r#"Narrowing"#,
        r#"assertion function"#,
        &[(
            r#"a.ts"#,
            r####"function assertS(x: unknown): asserts x is string {}
function g(x: unknown) { assertS(x); x.toFixed(); }
export {};"####,
        )],
    ),
    (
        r#"Narrowing"#,
        r#"valid narrowing (no errors)"#,
        &[(
            r#"a.ts"#,
            r####"function f(x: string | number | null) { if (x === null) return 0; if (typeof x === "number") return x + 1; return x.length; }
export {};"####,
        )],
    ),
    (
        r#"Objects"#,
        r#"excess property"#,
        &[(
            r#"a.ts"#,
            r####"const o: {a: number} = {a: 1, b: 2};
export {};"####,
        )],
    ),
    (
        r#"Objects"#,
        r#"missing property"#,
        &[(
            r#"a.ts"#,
            r####"const o: {a: number; b: string} = {a: 1};
export {};"####,
        )],
    ),
    (
        r#"Objects"#,
        r#"interface extends"#,
        &[(
            r#"a.ts"#,
            r####"interface A {a: number} interface B extends A {b: string}
const b: B = {a: 1};
export {};"####,
        )],
    ),
    (
        r#"Objects"#,
        r#"readonly assignment"#,
        &[(
            r#"a.ts"#,
            r####"const o: {readonly a: number} = {a: 1};
o.a = 2;
export {};"####,
        )],
    ),
    (
        r#"Objects"#,
        r#"index signature"#,
        &[(
            r#"a.ts"#,
            r####"const o: {[k: string]: number} = {a: "x"};
export {};"####,
        )],
    ),
    (
        r#"Objects"#,
        r#"optional property misuse"#,
        &[(
            r#"a.ts"#,
            r####"const o: {a?: number} = {};
const n: number = o.a;
export {};"####,
        )],
    ),
    (
        r#"Objects"#,
        r#"destructuring missing name"#,
        &[(
            r#"a.ts"#,
            r####"const {a, b} = {a: 1};
export {};"####,
        )],
    ),
    (
        r#"Objects"#,
        r#"spread into wrong type"#,
        &[(
            r#"a.ts"#,
            r####"const a = [1, 2];
const b: string[] = [...a];
export {};"####,
        )],
    ),
    (
        r#"Objects"#,
        r#"object spread valid (no errors)"#,
        &[(
            r#"a.ts"#,
            r####"const a = {x: 1}; const b = {...a, y: "s"}; const c: {x: number; y: string} = b;
export {};"####,
        )],
    ),
    (
        r#"Objects"#,
        r#"satisfies"#,
        &[(
            r#"a.ts"#,
            r####"const o = {a: 1} satisfies {a: string};
export {};"####,
        )],
    ),
    (
        r#"Objects"#,
        r#"as const readonly tuple"#,
        &[(
            r#"a.ts"#,
            r####"const t = [1, 2] as const;
t.push(3);
export {};"####,
        )],
    ),
    (
        r#"Generics"#,
        r#"generic inference wrong use"#,
        &[(
            r#"a.ts"#,
            r####"function id<T>(x: T): T { return x; }
const s: string = id(1);
export {};"####,
        )],
    ),
    (
        r#"Generics"#,
        r#"constraint violation"#,
        &[(
            r#"a.ts"#,
            r####"function f<T extends {a: number}>(x: T) {}
f({b: 1});
export {};"####,
        )],
    ),
    (
        r#"Generics"#,
        r#"overload no match"#,
        &[(
            r#"a.ts"#,
            r####"function f(a: string): string;
function f(a: number): number;
function f(a: any) { return a; }
f(true);
export {};"####,
        )],
    ),
    (
        r#"Generics"#,
        r#"function type mismatch"#,
        &[(
            r#"a.ts"#,
            r####"const f: (a: number) => string = (a) => a;
export {};"####,
        )],
    ),
    (
        r#"Generics"#,
        r#"generic class member"#,
        &[(
            r#"a.ts"#,
            r####"class Box<T> { v!: T }
const b = new Box<number>();
const s: string = b.v;
export {};"####,
        )],
    ),
    (
        r#"Generics"#,
        r#"array map callback"#,
        &[(
            r#"a.ts"#,
            r####"const a = [1, 2, 3];
const b: string[] = a.map(x => x * 2);
export {};"####,
        )],
    ),
    (
        r#"Generics"#,
        r#"Promise then chain"#,
        &[(
            r#"a.ts"#,
            r####"const p = Promise.resolve(1);
const q: Promise<string> = p.then(x => x + 1);
export {};"####,
        )],
    ),
    (
        r#"Generics"#,
        r#"default type parameter"#,
        &[(
            r#"a.ts"#,
            r####"interface B<T = string> {v: T}
const b: B = {v: 1};
export {};"####,
        )],
    ),
    (
        r#"Classes"#,
        r#"missing member"#,
        &[(
            r#"a.ts"#,
            r####"class A { x = 1 }
new A().y;
export {};"####,
        )],
    ),
    (
        r#"Classes"#,
        r#"abstract instantiation"#,
        &[(
            r#"a.ts"#,
            r####"abstract class A {}
new A();
export {};"####,
        )],
    ),
    (
        r#"Classes"#,
        r#"private access"#,
        &[(
            r#"a.ts"#,
            r####"class A { private p = 1 }
new A().p;
export {};"####,
        )],
    ),
    (
        r#"Classes"#,
        r#"hash private access"#,
        &[(
            r#"a.ts"#,
            r####"class A { #p = 1 }
new A().#p;
export {};"####,
        )],
    ),
    (
        r#"Classes"#,
        r#"implements missing"#,
        &[(
            r#"a.ts"#,
            r####"interface I {m(): void}
class C implements I {}
export {};"####,
        )],
    ),
    (
        r#"Classes"#,
        r#"override wrong type"#,
        &[(
            r#"a.ts"#,
            r####"class A { m(): number { return 1 } }
class B extends A { m(): string { return "" } }
export {};"####,
        )],
    ),
    (
        r#"Classes"#,
        r#"property not initialized"#,
        &[(
            r#"a.ts"#,
            r####"class A { x: number }
export {};"####,
        )],
    ),
    (
        r#"Classes"#,
        r#"parameter properties"#,
        &[(
            r#"a.ts"#,
            r####"class A { constructor(public x: number) {} }
const s: string = new A(1).x;
export {};"####,
        )],
    ),
    (
        r#"Classes"#,
        r#"static member"#,
        &[(
            r#"a.ts"#,
            r####"class A { static s = 1 }
const n: string = A.s;
export {};"####,
        )],
    ),
    (
        r#"Classes"#,
        r#"getter type"#,
        &[(
            r#"a.ts"#,
            r####"class A { get v(): number { return 1 } }
const s: string = new A().v;
export {};"####,
        )],
    ),
    (
        r#"Types"#,
        r#"enum assignment"#,
        &[(
            r#"a.ts"#,
            r####"enum E {A, B}
const e: E = "x";
export {};"####,
        )],
    ),
    (
        r#"Types"#,
        r#"tuple length"#,
        &[(
            r#"a.ts"#,
            r####"const t: [number, string] = [1];
export {};"####,
        )],
    ),
    (
        r#"Types"#,
        r#"keyof"#,
        &[(
            r#"a.ts"#,
            r####"type K = keyof {a: 1; b: 2};
const k: K = "c";
export {};"####,
        )],
    ),
    (
        r#"Types"#,
        r#"indexed access type"#,
        &[(
            r#"a.ts"#,
            r####"type T = {a: number}["a"];
const t: T = "x";
export {};"####,
        )],
    ),
    (
        r#"Types"#,
        r#"mapped type"#,
        &[(
            r#"a.ts"#,
            r####"type M = {[K in "a" | "b"]: number};
const m: M = {a: 1};
export {};"####,
        )],
    ),
    (
        r#"Types"#,
        r#"conditional type"#,
        &[(
            r#"a.ts"#,
            r####"type C<T> = T extends string ? 1 : 2;
const c: C<string> = 2;
export {};"####,
        )],
    ),
    (
        r#"Types"#,
        r#"template literal type"#,
        &[(
            r#"a.ts"#,
            r####"type T = `a-${string}`;
const t: T = "b";
export {};"####,
        )],
    ),
    (
        r#"Types"#,
        r#"infer in conditional"#,
        &[(
            r#"a.ts"#,
            r####"type E<T> = T extends (infer U)[] ? U : never;
const e: E<number[]> = "x";
export {};"####,
        )],
    ),
    (
        r#"Types"#,
        r#"Partial / Pick utility"#,
        &[(
            r#"a.ts"#,
            r####"interface A {a: number; b: string}
const p: Pick<A, "a"> = {a: "x"};
export {};"####,
        )],
    ),
    (
        r#"Types"#,
        r#"Record utility"#,
        &[(
            r#"a.ts"#,
            r####"const r: Record<"a" | "b", number> = {a: 1};
export {};"####,
        )],
    ),
    (
        r#"Types"#,
        r#"namespace member"#,
        &[(
            r#"a.ts"#,
            r####"namespace N { export const a = 1 }
N.b;
export {};"####,
        )],
    ),
    (
        r#"Async"#,
        r#"await wrong type"#,
        &[(
            r#"a.ts"#,
            r####"async function f() { return 1 }
async function g() { const x: string = await f(); }
export {};"####,
        )],
    ),
    (
        r#"Async"#,
        r#"async return type"#,
        &[(
            r#"a.ts"#,
            r####"async function f(): Promise<number> { return "x"; }
export {};"####,
        )],
    ),
    (
        r#"Iteration"#,
        r#"for-of over non-iterable"#,
        &[(
            r#"a.ts"#,
            r####"for (const x of 5) {}
export {};"####,
        )],
    ),
    (
        r#"Iteration"#,
        r#"generator yield type"#,
        &[(
            r#"a.ts"#,
            r####"function* g(): Generator<number> { yield "x"; }
export {};"####,
        )],
    ),
    (
        r#"Modules"#,
        r#"import function"#,
        &[
            (
                r#"a.ts"#,
                r####"export function f(x: number): string { return ""; }"####,
            ),
            (
                r#"b.ts"#,
                r####"import {f} from "./a";
const n: number = f(1);"####,
            ),
        ],
    ),
    (
        r#"Modules"#,
        r#"import interface"#,
        &[
            (r#"a.ts"#, r####"export interface I {a: number}"####),
            (
                r#"b.ts"#,
                r####"import {I} from "./a";
const i: I = {a: "x"};"####,
            ),
        ],
    ),
    (
        r#"Modules"#,
        r#"import class"#,
        &[
            (r#"a.ts"#, r####"export class A { x = 1 }"####),
            (
                r#"b.ts"#,
                r####"import {A} from "./a";
new A().y;"####,
            ),
        ],
    ),
    (
        r#"Modules"#,
        r#"import enum"#,
        &[
            (r#"a.ts"#, r####"export enum E {A, B}"####),
            (
                r#"b.ts"#,
                r####"import {E} from "./a";
const e: E = "x";"####,
            ),
        ],
    ),
    (
        r#"Modules"#,
        r#"import type alias"#,
        &[
            (r#"a.ts"#, r####"export type T = {a: number}"####),
            (
                r#"b.ts"#,
                r####"import type {T} from "./a";
const t: T = {a: "x"};"####,
            ),
        ],
    ),
    (
        r#"Modules"#,
        r#"import generic function"#,
        &[
            (
                r#"a.ts"#,
                r####"export function id<T>(x: T): T { return x; }"####,
            ),
            (
                r#"b.ts"#,
                r####"import {id} from "./a";
const s: string = id(1);"####,
            ),
        ],
    ),
    (
        r#"Modules"#,
        r#"import overloaded function"#,
        &[
            (
                r#"a.ts"#,
                r####"export function f(a: string): string;
export function f(a: number): number;
export function f(a: any) { return a; }"####,
            ),
            (
                r#"b.ts"#,
                r####"import {f} from "./a";
f(true);"####,
            ),
        ],
    ),
    (
        r#"Modules"#,
        r#"import default export"#,
        &[
            (r#"a.ts"#, r####"export default class A { x = 1 }"####),
            (
                r#"b.ts"#,
                r####"import A from "./a";
new A().y;"####,
            ),
        ],
    ),
    (
        r#"Modules"#,
        r#"import namespace"#,
        &[
            (
                r#"a.ts"#,
                r####"export const a = 1;
export const b = "s";"####,
            ),
            (
                r#"b.ts"#,
                r####"import * as ns from "./a";
const n: string = ns.a;"####,
            ),
        ],
    ),
    (
        r#"Modules"#,
        r#"re-export"#,
        &[
            (r#"a.ts"#, r####"export const a = 1;"####),
            (
                r#"b.ts"#,
                r####"export {a} from "./a";
export const z: string = 1;"####,
            ),
        ],
    ),
    (
        r#"Modules"#,
        r#"missing export"#,
        &[
            (r#"a.ts"#, r####"export const a = 1;"####),
            (r#"b.ts"#, r####"import {nope} from "./a";"####),
        ],
    ),
    (
        r#"Modules"#,
        r#"missing module"#,
        &[
            (r#"a.ts"#, r####"export const a = 1;"####),
            (r#"b.ts"#, r####"import {x} from "./missing";"####),
        ],
    ),
    (
        r#"Modules"#,
        r#"const enum"#,
        &[
            (r#"a.ts"#, r####"export const enum E {A = 1}"####),
            (
                r#"b.ts"#,
                r####"import {E} from "./a";
const e: string = E.A;"####,
            ),
        ],
    ),
    (
        r#"Modules"#,
        r#"inferred export"#,
        &[
            (r#"a.ts"#, r####"export const v = [1, 2, 3];"####),
            (
                r#"b.ts"#,
                r####"import {v} from "./a";
const s: string = v;"####,
            ),
        ],
    ),
    (
        r#"Modules"#,
        r#"abstract class export"#,
        &[
            (r#"a.ts"#, r####"export abstract class A {}"####),
            (
                r#"b.ts"#,
                r####"import {A} from "./a";
new A();"####,
            ),
        ],
    ),
    (
        r#"Modules"#,
        r#"circular imports"#,
        &[
            (
                r#"a.ts"#,
                r####"import {b} from "./b";
export const a: number = 1;
export const c: string = b;"####,
            ),
            (
                r#"b.ts"#,
                r####"import {a} from "./a";
export const b: number = a;"####,
            ),
        ],
    ),
    (
        r#"Valid programs"#,
        r#"static member read"#,
        &[(
            r#"a.ts"#,
            r####"class A { static s = 1 }
export const n: number = A.s;"####,
        )],
    ),
    (
        r#"Valid programs"#,
        r#"static method call"#,
        &[(
            r#"a.ts"#,
            r####"class A { static make(): A { return new A(); } }
export const a: A = A.make();"####,
        )],
    ),
    (
        r#"Valid programs"#,
        r#"class inheritance"#,
        &[(
            r#"a.ts"#,
            r####"class A { x = 1 }
class B extends A { y = 2 }
export const b: B = new B();
export const n: number = b.x + b.y;"####,
        )],
    ),
    (
        r#"Valid programs"#,
        r#"abstract class extension"#,
        &[(
            r#"a.ts"#,
            r####"abstract class A { abstract m(): number }
class B extends A { m() { return 1 } }
export const n: number = new B().m();"####,
        )],
    ),
    (
        r#"Valid programs"#,
        r#"interface implements"#,
        &[(
            r#"a.ts"#,
            r####"interface I { m(): number }
class C implements I { m() { return 1 } }
export const i: I = new C();"####,
        )],
    ),
    (
        r#"Valid programs"#,
        r#"getter and setter"#,
        &[(
            r#"a.ts"#,
            r####"class A { private _v = 1; get v(): number { return this._v } set v(x: number) { this._v = x } }
const a = new A(); a.v = 2;
export const n: number = a.v;"####,
        )],
    ),
    (
        r#"Valid programs"#,
        r#"enum usage"#,
        &[(
            r#"a.ts"#,
            r####"enum E { A = 1, B }
export const e: E = E.B;
export const n: number = E.A;"####,
        )],
    ),
    (
        r#"Valid programs"#,
        r#"generic function and class"#,
        &[(
            r#"a.ts"#,
            r####"function id<T>(x: T): T { return x }
class Box<T> { constructor(public v: T) {} }
export const n: number = id(1) + new Box(2).v;"####,
        )],
    ),
    (
        r#"Valid programs"#,
        r#"async and await"#,
        &[(
            r#"a.ts"#,
            r####"async function f() { return 1 }
export async function g(): Promise<number> { return (await f()) + 1 }"####,
        )],
    ),
    (
        r#"Valid programs"#,
        r#"optional chaining and nullish"#,
        &[(
            r#"a.ts"#,
            r####"type O = { a?: { b?: number } }
export function f(o: O): number { return o.a?.b ?? 0 }"####,
        )],
    ),
    (
        r#"Valid programs"#,
        r#"union and intersection"#,
        &[(
            r#"a.ts"#,
            r####"type A = { a: number } & { b: string };
export const x: A = { a: 1, b: "s" };
export const y: string | number = x.b;"####,
        )],
    ),
    (
        r#"Valid programs"#,
        r#"tuple destructuring"#,
        &[(
            r#"a.ts"#,
            r####"export const t: [number, string] = [1, "a"];
export const [n, s] = t;
export const m: number = n;"####,
        )],
    ),
    (
        r#"Valid programs"#,
        r#"array methods with explicit types"#,
        &[(
            r#"a.ts"#,
            r####"const a: number[] = [1, 2, 3];
export const b: number = a.length + a.indexOf(2);
a.push(4);"####,
        )],
    ),
    (
        r#"Valid programs"#,
        r#"object with methods and this"#,
        &[(
            r#"a.ts"#,
            r####"const o = { n: 1, m() { return this.n } };
export const r: number = o.m();"####,
        )],
    ),
    (
        r#"Valid programs"#,
        r#"namespace merge"#,
        &[(
            r#"a.ts"#,
            r####"namespace N { export const a = 1 }
export const n: number = N.a;"####,
        )],
    ),
    (
        r#"Valid programs"#,
        r#"Partial and Readonly"#,
        &[(
            r#"a.ts"#,
            r####"interface A { a: number; b: string }
export const p: Partial<A> = {};
export const r: Readonly<A> = { a: 1, b: "s" };"####,
        )],
    ),
    (
        r#"Valid programs"#,
        r#"for-of over array"#,
        &[(
            r#"a.ts"#,
            r####"const a = [1, 2];
let s = 0;
for (const x of a) { s += x }
export { s };"####,
        )],
    ),
    (
        r#"Valid programs"#,
        r#"template literal value"#,
        &[(
            r#"a.ts"#,
            r####"const n = 1;
export const s: string = `n=${n}`;"####,
        )],
    ),
    (
        r#"Valid programs"#,
        r#"cross-file class with static"#,
        &[
            (r#"a.ts"#, r####"export class A { static s = 1; x = 2 }"####),
            (
                r#"b.ts"#,
                r####"import {A} from "./a";
export const n: number = A.s + new A().x;"####,
            ),
        ],
    ),
    (
        r#"Valid programs"#,
        r#"cross-file generic and re-export"#,
        &[
            (
                r#"a.ts"#,
                r####"export function id<T>(x: T): T { return x }"####,
            ),
            (r#"b.ts"#, r####"export {id} from "./a";"####),
            (
                r#"c.ts"#,
                r####"import {id} from "./b";
export const n: number = id(1);"####,
            ),
        ],
    ),
];
