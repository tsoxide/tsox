//! Worst-case scan: check generated programs of growing size and report how the time grows.
//!
//! Every case is a family of sources whose size is controlled by N. The checker runs on N and
//! 4N; a linear case takes about 4 times as long, a quadratic one about 16 times. A ratio above
//! the limit (default 8) is reported, and the exit status is 1 when any case is over it.
//!
//!   cargo run --release -p tsox-xtask --bin scaling -- [--n 400] [--limit 8] [--only NAME]

use std::time::{Duration, Instant};
use std::{env, process};

use tsox::TypeChecker;

type Case = (&'static str, fn(usize) -> String);

fn join(n: usize, f: impl Fn(usize) -> String) -> String {
    (0..n).map(f).collect::<Vec<_>>().join("\n")
}

fn cases() -> Vec<Case> {
    vec![
        ("functions", |n| {
            join(n, |i| {
                format!("function f{i}(x: number): number {{ return x + {i}; }}")
            })
        }),
        ("call chain", |n| {
            join(n, |i| {
                if i == 0 {
                    "function f0(x: number): number { return x; }".into()
                } else {
                    format!(
                        "function f{i}(x: number): number {{ return f{}(x) + 1; }}",
                        i - 1
                    )
                }
            })
        }),
        ("const chain", |n| {
            join(n, |i| {
                if i == 0 {
                    "const c0 = 1;".into()
                } else {
                    format!("const c{i} = c{} + 1;", i - 1)
                }
            })
        }),
        ("interface members", |n| {
            format!(
                "interface I {{\n{}\n}}\nconst v: I = null as any;\nconst r = v.p{};",
                join(n, |i| format!("  p{i}: number;")),
                n - 1
            )
        }),
        ("object literal", |n| {
            format!(
                "const o = {{\n{}\n}};\nconst r: number = o.p{};",
                join(n, |i| format!("  p{i}: {i},")),
                n - 1
            )
        }),
        ("union of literals", |n| {
            format!(
                "type U = {};\nconst u: U = 'a0';\nfunction f(x: U) {{ return x; }}\nf('a{}');",
                (0..n)
                    .map(|i| format!("'a{i}'"))
                    .collect::<Vec<_>>()
                    .join(" | "),
                n - 1
            )
        }),
        ("union narrowing", |n| {
            format!(
                "type U = {};\nfunction f(x: U) {{\n{}\n}}",
                (0..n)
                    .map(|i| format!("'a{i}'"))
                    .collect::<Vec<_>>()
                    .join(" | "),
                join(n, |i| format!("  if (x === 'a{i}') {{ return {i}; }}"))
            )
        }),
        ("discriminated switch", |n| {
            format!(
                "type U = {};\nfunction f(x: U) {{ switch (x.k) {{\n{}\n}} }}",
                (0..n)
                    .map(|i| format!("{{ k: 'a{i}'; v{i}: number }}"))
                    .collect::<Vec<_>>()
                    .join(" | "),
                join(n, |i| format!("  case 'a{i}': return x.v{i};"))
            )
        }),
        ("enum", |n| {
            format!(
                "enum E {{\n{}\n}}\nconst e: E = E.m{};",
                join(n, |i| format!("  m{i} = {i},")),
                n - 1
            )
        }),
        ("classes", |n| {
            join(n, |i| {
                format!("class C{i} {{ x: number = {i}; get(): number {{ return this.x; }} }}")
            })
        }),
        ("class chain", |n| {
            join(n, |i| {
                if i == 0 {
                    "class C0 { x = 0; }".into()
                } else {
                    format!("class C{i} extends C{} {{ y{i} = {i}; }}", i - 1)
                }
            })
        }),
        ("interface chain", |n| {
            join(n, |i| {
                if i == 0 {
                    "interface I0 { x0: number }".into()
                } else {
                    format!("interface I{i} extends I{} {{ x{i}: number }}", i - 1)
                }
            })
        }),
        ("long sum", |n| {
            format!(
                "const s: number = {};",
                (0..n)
                    .map(|i| i.to_string())
                    .collect::<Vec<_>>()
                    .join(" + ")
            )
        }),
        ("string concat", |n| {
            format!(
                "const s: string = {};",
                (0..n)
                    .map(|i| format!("'{i}'"))
                    .collect::<Vec<_>>()
                    .join(" + ")
            )
        }),
        ("array literal", |n| {
            format!(
                "const a = [{}];\nconst x: number = a[0];",
                (0..n).map(|i| i.to_string()).collect::<Vec<_>>().join(", ")
            )
        }),
        ("mixed array literal", |n| {
            format!(
                "const a = [{}];",
                (0..n)
                    .map(|i| if i % 2 == 0 {
                        i.to_string()
                    } else {
                        format!("'{i}'")
                    })
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        }),
        ("nested blocks", |n| {
            format!(
                "function f() {{\n{}\n{}\n}}",
                (0..n)
                    .map(|i| format!("{{ const v{i} = {i};"))
                    .collect::<String>(),
                "}".repeat(n)
            )
        }),
        ("if-else chain", |n| {
            format!(
                "function f(x: number): number {{\n{}\n return 0; }}",
                join(n, |i| format!(
                    "  {}if (x === {i}) {{ return {i}; }}",
                    if i == 0 { "" } else { "else " }
                ))
            )
        }),
        ("locals", |n| {
            format!(
                "function f(): number {{\n{}\n return v{}; }}",
                join(n, |i| format!("  let v{i}: number = {i};")),
                n - 1
            )
        }),
        ("local reassign", |n| {
            format!(
                "function f(x: number | string): number {{\n let v: number | string = x;\n{}\n return 0; }}",
                join(n, |i| format!("  v = {i}; v = '{i}';"))
            )
        }),
        ("generic calls", |n| {
            format!(
                "function id<T>(x: T): T {{ return x; }}\nconst r = {}0{};",
                "id(".repeat(n),
                ")".repeat(n)
            )
        }),
        ("nested arrays", |n| {
            format!("const a = {}1{};", "[".repeat(n), "]".repeat(n))
        }),
        ("overloads", |n| {
            format!(
                "{}\nfunction f(x: any): any {{ return x; }}\nconst r = f('s{}');",
                join(n, |i| format!("function f(x: 's{i}'): {i};")),
                n - 1
            )
        }),
        ("imports", |n| {
            format!(
                "{}\nconst x = 1;",
                join(n, |i| format!("type T{i} = {{ a: number }};"))
            )
        }),
        ("type params", |n| {
            format!(
                "type T<{}> = [{}];\nconst t: T<{}> = null as any;",
                (0..n)
                    .map(|i| format!("P{i}"))
                    .collect::<Vec<_>>()
                    .join(", "),
                (0..n)
                    .map(|i| format!("P{i}"))
                    .collect::<Vec<_>>()
                    .join(", "),
                (0..n).map(|_| "number").collect::<Vec<_>>().join(", ")
            )
        }),
        ("mapped keys", |n| {
            format!(
                "type K = {};\ntype M = {{ [P in K]: number }};\nconst m: M = null as any;\nconst r = m.k{};",
                (0..n)
                    .map(|i| format!("'k{i}'"))
                    .collect::<Vec<_>>()
                    .join(" | "),
                n - 1
            )
        }),
        ("intersection", |n| {
            format!(
                "{}\ntype X = {};\nconst x: X = null as any;\nconst r = x.p{};",
                join(n, |i| format!("type A{i} = {{ p{i}: number }};")),
                (0..n)
                    .map(|i| format!("A{i}"))
                    .collect::<Vec<_>>()
                    .join(" & "),
                n - 1
            )
        }),
        ("destructuring", |n| {
            format!(
                "const {{ {} }} = {{ {} }};",
                (0..n)
                    .map(|i| format!("a{i}"))
                    .collect::<Vec<_>>()
                    .join(", "),
                (0..n)
                    .map(|i| format!("a{i}: {i}"))
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        }),
        ("template literals", |n| {
            format!(
                "const s = `{}`;",
                (0..n).map(|i| format!("${{{i}}}")).collect::<String>()
            )
        }),
        ("diagnostics", |n| {
            join(n, |i| format!("const e{i}: number = 'x{i}';"))
        }),
        ("duplicate names", |n| {
            join(n, |_| "var dup = 1;".to_string())
        }),
        ("member access chain", |n| {
            format!(
                "const o: any = null;\nconst r = o{};",
                (0..n).map(|i| format!(".p{i}")).collect::<String>()
            )
        }),
        ("method chain", |n| {
            format!(
                "class B {{ m(): B {{ return this; }} }}\nconst r = new B(){};",
                ".m()".repeat(n)
            )
        }),
        ("conditional types", |n| {
            format!(
                "type C<T> = {} never;\ntype R = C<'a{}'>;",
                (0..n)
                    .map(|i| format!("T extends 'a{i}' ? {i} :"))
                    .collect::<Vec<_>>()
                    .join(" "),
                n - 1
            )
        }),
        ("closures", |n| {
            format!(
                "function f() {{\n let x = 0;\n{}\n return x; }}",
                join(n, |i| format!("  const g{i} = () => x + {i};"))
            )
        }),
    ]
}

fn time(source: &str) -> Duration {
    let start = Instant::now();
    let _ = TypeChecker::new().check_source(source, "scale.ts");
    start.elapsed()
}

fn main() {
    let (mut n, mut limit, mut only) = (400usize, 8.0f64, None);
    let mut args = env::args().skip(1);
    while let Some(flag) = args.next() {
        let value = args.next().unwrap_or_default();
        match flag.as_str() {
            "--n" => n = value.parse().unwrap_or(n),
            "--limit" => limit = value.parse().unwrap_or(limit),
            "--only" => only = Some(value),
            other => {
                eprintln!("unknown flag {other}");
                process::exit(2);
            }
        }
    }
    let mut over = 0;
    for (name, make) in cases() {
        if only.as_deref().is_some_and(|o| o != name) {
            continue;
        }
        // Run on a big stack in a thread: nesting cases recurse deeply.
        let handle = std::thread::Builder::new()
            .stack_size(1 << 30)
            .spawn(move || {
                let (small, big) = (make(n), make(n * 4));
                let _ = time(&small); // warm the library cache
                let a = time(&small).as_secs_f64();
                let b = time(&big).as_secs_f64();
                (a, b)
            })
            .unwrap();
        let Ok((a, b)) = handle.join() else {
            println!("{name:<22} PANIC");
            over += 1;
            continue;
        };
        let ratio = if a > 0.0005 { b / a } else { f64::NAN };
        let flag = if ratio > limit {
            "  <-- super-linear"
        } else {
            ""
        };
        if ratio > limit {
            over += 1;
        }
        println!(
            "{name:<22} n={n} {:>9.2}ms  n={} {:>9.2}ms  x{ratio:.1}{flag}",
            a * 1e3,
            n * 4,
            b * 1e3
        );
    }
    if over > 0 {
        process::exit(1);
    }
}
