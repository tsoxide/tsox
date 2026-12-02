//! `cargo xtask flow-stress run|shadow [--seed N] [--files N] [--mode M] ...`
//!
//! Seeded generator of small, valid TypeScript files full of control flow, used to compare tsox
//! with tsc (`run`) or the backward flow walk with the forward overlay (`shadow`). Every statement
//! sits on its own line, so a line-by-line compare points at the construct that differs. The files
//! are valid on purpose, so any diagnostic that differs is about flow, not about the generator.
//!
//!   run    [--seed N] [--files N] [--mode reach|assign|return] [--codes 7027,7029] [--keep DIR]
//!   shadow [--seed N] [--files N] [--mode narrow|narrow-try] [--show N]
//!
//! Uses `TSOX_BIN` (default: target/release/tsox) and the repository's tsc (node).

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::Command;

use regex::Regex;

// ---- a small seeded generator (SplitMix64); sequences differ from the old Python script

struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Rng(seed)
    }
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }
    fn random(&mut self) -> f64 {
        (self.next() >> 11) as f64 / (1u64 << 53) as f64
    }
    fn int(&mut self, lo: usize, hi: usize) -> usize {
        lo + (self.next() % (hi - lo + 1) as u64) as usize
    }
    fn pick<'a, T>(&mut self, items: &'a [T]) -> &'a T {
        &items[self.int(0, items.len() - 1)]
    }
    fn sample<'a, T>(&mut self, items: &'a [T], k: usize) -> Vec<&'a T> {
        let mut idx: Vec<usize> = (0..items.len()).collect();
        let k = k.min(idx.len());
        for i in 0..k {
            let j = self.int(i, idx.len() - 1);
            idx.swap(i, j);
        }
        idx[..k].iter().map(|&i| &items[i]).collect()
    }
}

const COND: &[&str] = &[
    "true",
    "false",
    "c",
    "(true)",
    "!true",
    "!false",
    "1",
    "0",
    "true && c",
    "c || true",
    "c && false",
    "null",
    "!c",
    "c && d",
    "c || d",
    "!(true && c)",
    "!(c || true)",
    "!(!c)",
    "((true))",
    "(true || c) && d",
    "c ? true : false",
    "!!true",
    "nb ?? true",
    "nb ?? false",
    "(nb ?? c) && false",
    "!(false || false)",
    "true && true",
    "false || false",
    "(c && false) || d",
    "c && (d || true)",
    "!(c && false)",
    "true as boolean",
    "void 0",
    "undefined",
];

const NARROW_CONDS: &[&str] = &[
    "{v}",
    "!{v}",
    "{v} === null",
    "{v} !== null",
    "{v} === undefined",
    "{v} !== undefined",
    "{v} == null",
    "{v} != null",
    "typeof {v} === \"string\"",
    "typeof {v} === \"number\"",
    "typeof {v} !== \"string\"",
    "typeof {v} === \"undefined\"",
    "typeof {v} === \"object\"",
];

type Labels = Vec<(String, bool)>;

struct G {
    r: Rng,
    mode: String,
    n: usize,
    label_n: usize,
    vars: Vec<(String, String)>,
    ret_values: Vec<String>,
    in_func: bool,
    switch_vars: Vec<String>,
}

fn ind(lines: Vec<String>) -> Vec<String> {
    lines.into_iter().map(|l| format!("  {l}")).collect()
}

fn s(x: &str) -> String {
    x.to_string()
}

impl G {
    fn new(r: Rng, mode: &str) -> Self {
        G {
            r,
            mode: mode.to_string(),
            n: 0,
            label_n: 0,
            vars: Vec::new(),
            ret_values: Vec::new(),
            in_func: false,
            switch_vars: Vec::new(),
        }
    }

    fn fresh(&mut self) -> usize {
        self.label_n += 1;
        self.label_n
    }

    fn mark(&mut self) -> String {
        self.n += 1;
        format!("m({});", self.n)
    }

    fn narrow(&self) -> bool {
        self.mode.starts_with("narrow")
    }

    fn cond(&mut self) -> String {
        if self.narrow() && self.r.random() < 0.8 {
            return self.narrow_cond();
        }
        if self.mode == "assign" && !self.vars.is_empty() && self.r.random() < 0.4 {
            let (v, t) = self.r.pick(&self.vars.clone()).clone();
            let kind = if t == "string" { "string" } else { "number" };
            let forms = [
                v.clone(),
                format!("!{v}"),
                format!("{v} !== undefined"),
                format!("{v} === undefined"),
                format!("{v} != null"),
                format!("{v} == null"),
                format!("typeof {v} === \"{kind}\""),
                format!("typeof {v} !== \"undefined\""),
                format!("typeof {v} === \"undefined\""),
            ];
            return self.r.pick(&forms).clone();
        }
        s(self.r.pick(COND))
    }

    fn narrow_cond(&mut self) -> String {
        let v = *self.r.pick(&["u", "w"]);
        let form = self.r.pick(NARROW_CONDS).replace("{v}", v);
        let shape = self.r.random();
        if shape < 0.12 {
            return format!("c && {form}");
        }
        if shape < 0.24 {
            let other = self.r.pick(NARROW_CONDS).replace("{v}", "u");
            return format!("{form} || {other}");
        }
        if shape < 0.3 {
            return format!("k === {}", self.r.pick(&["\"a\"", "\"b\"", "\"c\""]));
        }
        if shape < 0.34 {
            return format!("!({form})");
        }
        form
    }

    fn narrow_stmt(&mut self, depth: usize, lp: bool, sw: bool, labels: &Labels) -> Vec<String> {
        let mut kinds = vec!["read", "read", "read", "assign", "assign"];
        if depth < 3 {
            kinds.extend(["switchk", "switcht", "ifelse", "ifelse"]);
        }
        let k = *self.r.pick(&kinds);
        match k {
            "read" => {
                if self.mode == "narrow-diag" {
                    let f = *self.r.pick(&[
                        "needString",
                        "needNumber",
                        "needNull",
                        "needUndef",
                        "needStrNum",
                    ]);
                    let v = *self.r.pick(&["u", "w"]);
                    return vec![format!("{f}({v});")];
                }
                vec![format!("{};", self.r.pick(&["u", "w", "k"]))]
            }
            "assign" => {
                let (var, values): (&str, &[&str]) = *self.r.pick(&[
                    ("u", &["1", "\"s\"", "null", "undefined"][..]),
                    ("w", &["1", "\"s\""][..]),
                    ("k", &["\"a\"", "\"b\"", "\"c\""][..]),
                ]);
                vec![format!("{var} = {};", self.r.pick(values))]
            }
            "ifelse" => {
                let d = depth + 1;
                let mut out = vec![format!("if ({}) {{", self.narrow_cond())];
                out.extend(ind(self.block(d, lp, sw, labels, None)));
                out.push(s("} else {"));
                out.extend(ind(self.block(d, lp, sw, labels, None)));
                out.push(s("}"));
                out
            }
            _ => {
                let d = depth + 1;
                let (head, lits): (&str, &[&str]) = if k == "switchk" {
                    ("switch (k) {", &["\"a\"", "\"b\"", "\"c\""])
                } else {
                    (
                        "switch (typeof u) {",
                        &["\"string\"", "\"number\"", "\"object\"", "\"undefined\""],
                    )
                };
                let mut out = vec![s(head)];
                let count = self.r.int(1, 3);
                for lit in self.r.sample(lits, count) {
                    out.push(format!("  case {lit}:"));
                    out.extend(ind(ind(self.block(d, lp, true, labels, None))));
                    if self.r.random() < 0.8 {
                        out.push(s("    break;"));
                    }
                }
                if self.r.random() < 0.5 {
                    out.push(s("  default:"));
                    out.extend(ind(ind(self.block(d, lp, true, labels, None))));
                }
                out.push(s("}"));
                out
            }
        }
    }

    fn read(v: &str, t: &str) -> String {
        match t {
            "string" => format!("ms({v});"),
            "number | undefined" => format!("mz({v});"),
            _ => format!("m({v});"),
        }
    }

    fn assign_stmt(&mut self, depth: usize, lp: bool, sw: bool, labels: &Labels) -> Vec<String> {
        let (v, t) = self.r.pick(&self.vars.clone()).clone();
        let val = match t.as_str() {
            "string" => "\"s\"",
            _ => "1",
        };
        let k = *self.r.pick(&[
            "assign",
            "assign",
            "read",
            "read",
            "read",
            "inc",
            "condassign",
            "ternassign",
            "closure",
            "fndecl",
            "iife",
            "destructure",
            "local",
        ]);
        match k {
            "assign" => vec![format!("{v} = {val};")],
            "read" => vec![Self::read(&v, &t)],
            "inc" => {
                if t == "number" {
                    vec![if self.r.random() < 0.5 {
                        format!("{v}++;")
                    } else {
                        format!("{v} += 1;")
                    }]
                } else {
                    vec![format!("{v} = {val};")]
                }
            }
            "condassign" => {
                let p = *self.r.pick(&["c && ", "c || ", "d && "]);
                vec![format!("{p}({v} = {val});")]
            }
            "ternassign" => vec![format!("c ? ({v} = {val}) : ({v} = {val});")],
            "closure" => {
                let f = self.fresh();
                vec![format!("const g{f} = () => {{ {} }};", Self::read(&v, &t))]
            }
            "fndecl" => {
                let f = self.fresh();
                vec![format!("function g{f}() {{ {} }}", Self::read(&v, &t))]
            }
            "iife" => vec![format!("(() => {{ {v} = {val}; }})();")],
            "destructure" => {
                if t == "number" {
                    vec![if self.r.random() < 0.5 {
                        format!("[{v}] = [1];")
                    } else {
                        format!("({{ a: {v} }} = {{ a: 1 }});")
                    }]
                } else {
                    vec![format!("{v} = {val};")]
                }
            }
            _ => {
                let name = format!("t{}", self.fresh());
                self.vars.push((name.clone(), s("number")));
                let count = self.r.int(1, 4);
                let inner = self.block(depth + 1, lp, sw, labels, Some(count));
                self.vars.pop();
                let mut out = vec![s("{"), format!("  let {name}: number;")];
                out.extend(ind(inner));
                out.push(s("}"));
                out
            }
        }
    }

    fn block(
        &mut self,
        depth: usize,
        lp: bool,
        sw: bool,
        labels: &Labels,
        count: Option<usize>,
    ) -> Vec<String> {
        let n = count.unwrap_or_else(|| self.r.int(1, 4));
        let mut out = Vec::new();
        for _ in 0..n {
            out.extend(self.stmt(depth, lp, sw, labels));
        }
        out
    }

    fn func_body(&mut self, d: usize) -> Vec<String> {
        let saved = self.in_func;
        self.in_func = true;
        let body = self.block(d, false, false, &Vec::new(), None);
        self.in_func = saved;
        body
    }

    fn with(&self, labels: &Labels, add: &[(String, bool)]) -> Labels {
        let mut l = labels.clone();
        l.extend(add.iter().cloned());
        l
    }

    fn stmt(&mut self, depth: usize, lp: bool, sw: bool, labels: &Labels) -> Vec<String> {
        if self.mode == "assign" && !self.vars.is_empty() && self.r.random() < 0.5 {
            return self.assign_stmt(depth, lp, sw, labels);
        }
        if self.narrow() && self.r.random() < 0.55 {
            return self.narrow_stmt(depth, lp, sw, labels);
        }
        if self.mode == "return" && self.in_func && self.r.random() < 0.2 {
            if !self.ret_values.is_empty() && self.r.random() < 0.9 {
                let v = self.r.pick(&self.ret_values.clone()).clone();
                return vec![format!("return {v};")];
            }
            return vec![s("return;")];
        }
        let mut simple = vec![
            "mark",
            "mark",
            "mark",
            "throw",
            "decl",
            "empty",
            "funcdecl",
            "exprcond",
            "ternary",
            "vardecl",
            "classdecl",
            "typedecl",
            "enumdecl",
            "debugger",
        ];
        if self.in_func {
            simple.extend(["return", "return"]);
        }
        if lp || sw {
            simple.extend(["break", "break"]);
        }
        if lp {
            simple.push("continue");
        }
        if !labels.is_empty() {
            simple.push("breaklabel");
            if labels.iter().any(|(_, is_loop)| *is_loop) {
                simple.push("continuelabel");
            }
        }
        let mut compound = vec![
            "if",
            "ifelse",
            "while",
            "dowhile",
            "forever",
            "forcond",
            "forof",
            "forin",
            "switch",
            "try",
            "labeled",
            "block",
            "arrow",
            "iife",
            "iife",
            "static",
            "labelchain",
        ];
        if self.mode == "narrow" || self.mode == "narrow-diag" {
            compound.retain(|c| *c != "try");
        }
        let pool: Vec<&str> = if depth >= 3 {
            simple
        } else {
            simple
                .into_iter()
                .chain(compound.iter().chain(compound.iter()).copied())
                .collect()
        };
        let k = *self.r.pick(&pool);
        let d = depth + 1;
        match k {
            "mark" => vec![self.mark()],
            "return" => vec![s("return;")],
            "throw" => vec![s("throw new Error();")],
            "break" => vec![s("break;")],
            "continue" => vec![s("continue;")],
            "breaklabel" => vec![format!("break {};", self.r.pick(labels).0)],
            "decl" => vec![format!("const v{} = 1;", self.fresh())],
            "empty" => vec![s(";")],
            "debugger" => vec![s("debugger;")],
            "continuelabel" => {
                let loops: Vec<&(String, bool)> = labels.iter().filter(|(_, l)| *l).collect();
                vec![format!("continue {};", self.r.pick(&loops).0)]
            }
            "funcdecl" => {
                let f = self.fresh();
                vec![format!("function h{f}() {{ {} }}", self.mark())]
            }
            "exprcond" => {
                let mut cond = self.cond();
                if cond.contains("??") {
                    cond = format!("({cond})");
                }
                let m = self.mark();
                vec![format!("{cond} && {};", &m[..m.len() - 1])]
            }
            "ternary" => {
                let c = self.cond();
                let (a, b) = (self.mark(), self.mark());
                vec![format!(
                    "{c} ? {} : {};",
                    &a[..a.len() - 1],
                    &b[..b.len() - 1]
                )]
            }
            "vardecl" => vec![format!("var w{};", self.fresh())],
            "classdecl" => vec![format!("class K{} {{ x = 1; }}", self.fresh())],
            "typedecl" => vec![format!("type T{} = number;", self.fresh())],
            "enumdecl" => {
                let kw = *self.r.pick(&["enum", "const enum"]);
                vec![format!("{kw} E{} {{ A }}", self.fresh())]
            }
            "if" | "ifelse" => {
                let mut out = vec![format!("if ({}) {{", self.cond())];
                out.extend(ind(self.block(d, lp, sw, labels, None)));
                if k == "ifelse" {
                    out.push(s("} else {"));
                    out.extend(ind(self.block(d, lp, sw, labels, None)));
                }
                out.push(s("}"));
                out
            }
            "while" | "forever" | "forcond" | "forof" | "forin" => {
                let head = match k {
                    "while" => format!("while ({}) {{", self.cond()),
                    "forever" => s("for (;;) {"),
                    "forcond" => format!("for (let i = 0; {}; i++) {{", self.cond()),
                    "forof" => s("for (const x of arr) {"),
                    _ => s("for (const k in obj) {"),
                };
                let mut out = vec![head];
                out.extend(ind(self.block(d, true, sw, labels, None)));
                out.push(s("}"));
                out
            }
            "dowhile" => {
                let mut out = vec![s("do {")];
                out.extend(ind(self.block(d, true, sw, labels, None)));
                out.push(format!("}} while ({});", self.cond()));
                out
            }
            "switch" => {
                let var = format!("sv{}", self.fresh());
                self.switch_vars.push(var.clone());
                let mut out = vec![format!("switch ({var}) {{")];
                for case in 0..self.r.int(1, 3) {
                    out.push(format!("  case {case}:"));
                    out.extend(ind(ind(self.block(d, lp, true, labels, None))));
                }
                if self.r.random() < 0.6 {
                    out.push(s("  default:"));
                    out.extend(ind(ind(self.block(d, lp, true, labels, None))));
                }
                out.push(s("}"));
                out
            }
            "try" => {
                let mut out = vec![s("try {")];
                out.extend(ind(self.block(d, lp, sw, labels, None)));
                let has_catch = self.r.random() < 0.7;
                let has_finally = !has_catch || self.r.random() < 0.4;
                if has_catch {
                    out.push(s("} catch {"));
                    out.extend(ind(self.block(d, lp, sw, labels, None)));
                }
                if has_finally {
                    out.push(s("} finally {"));
                    out.extend(ind(self.block(d, lp, sw, labels, None)));
                }
                out.push(s("}"));
                out
            }
            "labeled" => {
                let name = format!("L{}", self.fresh());
                if self.r.random() < 0.5 {
                    let mut out = vec![format!("{name}: while ({}) {{", self.cond())];
                    let l = self.with(labels, &[(name, true)]);
                    out.extend(ind(self.block(d, true, sw, &l, None)));
                    out.push(s("}"));
                    out
                } else {
                    let mut out = vec![format!("{name}: {{")];
                    let l = self.with(labels, &[(name, false)]);
                    out.extend(ind(self.block(d, lp, sw, &l, None)));
                    out.push(s("}"));
                    out
                }
            }
            "block" => {
                let mut out = vec![s("{")];
                out.extend(ind(self.block(d, lp, sw, labels, None)));
                out.push(s("}"));
                out
            }
            "arrow" => {
                let mut out = vec![s("(() => {")];
                out.extend(ind(self.func_body(d)));
                out.push(s("})();"));
                out
            }
            "iife" => {
                let (open, close) = *self.r.pick(&[
                    ("(() => {", "})();"),
                    ("(function () {", "})();"),
                    ("(async () => {", "})();"),
                    ("(function* () {", "})();"),
                    ("(async function () {", "})();"),
                    ("(() => {", "}).call(undefined);"),
                    ("void (() => {", "})();"),
                    ("!function () {", "}();"),
                ]);
                let mut out = vec![s(open)];
                out.extend(ind(self.func_body(d)));
                out.push(s(close));
                out
            }
            "static" => {
                let name = format!("S{}", self.fresh());
                let saved = self.in_func;
                self.in_func = false;
                let body = self.block(d, false, false, &Vec::new(), None);
                self.in_func = saved;
                let mut out = vec![format!("class {name} {{"), s("  static {")];
                out.extend(ind(ind(body)));
                out.push(s("  }"));
                out.push(s("}"));
                out
            }
            "labelchain" => {
                let (a, b) = (format!("A{}", self.fresh()), format!("B{}", self.fresh()));
                let mut out = vec![format!("{a}: {b}: while ({}) {{", self.cond())];
                let l = self.with(labels, &[(a, true), (b, true)]);
                out.extend(ind(self.block(d, true, sw, &l, None)));
                out.push(s("}"));
                out
            }
            other => unreachable!("{other}"),
        }
    }
}

const PRELUDE: &str = "declare function m(n: number): void;
declare function needString(x: string): void;
declare function needNumber(x: number): void;
declare function needNull(x: null): void;
declare function needUndef(x: undefined): void;
declare function needStrNum(x: string | number): void;
declare function ms(s: string): void;
declare function mz(n: number | undefined): void;
declare const c: boolean;
declare const d: boolean;
declare const nb: boolean | null;
declare const arr: number[];
declare const obj: { a: number };";

fn finish(g: &G, mut body: Vec<String>) -> String {
    body.push(s("export {};"));
    let mut out = vec![s(PRELUDE)];
    out.extend(
        g.switch_vars
            .iter()
            .map(|v| format!("declare const {v}: number;")),
    );
    out.extend(body);
    out.join("\n") + "\n"
}

fn make_assign_file(g: &mut G, idx: usize) -> String {
    let mut out = Vec::new();
    for f in 0..g.r.int(3, 6) {
        let keyword = *g.r.pick(&["let", "let", "var"]);
        let late = keyword == "var" && g.r.random() < 0.3;
        let decls = vec![
            format!("{keyword} x: number;"),
            format!("{keyword} y: string;"),
            format!("{keyword} z: number | undefined;"),
            format!("{keyword} k!: number;"),
        ];
        g.vars = vec![
            (s("x"), s("number")),
            (s("y"), s("string")),
            (s("z"), s("number | undefined")),
            (s("k"), s("number")),
        ];
        g.in_func = true;
        let count = g.r.int(3, 8);
        let body = g.block(0, false, false, &Vec::new(), Some(count));
        g.in_func = false;
        out.push(format!("function f{idx}_{f}() {{"));
        out.extend(ind(if late { Vec::new() } else { decls.clone() }));
        out.extend(ind(body));
        out.extend(ind(if late { decls } else { Vec::new() }));
        out.push(s("}"));
    }
    g.vars.clear();
    finish(g, out)
}

const RETURN_PROFILES: &[(Option<&str>, &[&str])] = &[
    (Some("number"), &["1"]),
    (Some("string"), &["\"s\""]),
    (Some("number | undefined"), &["1", "undefined"]),
    (Some("void"), &[]),
    (Some("any"), &["1"]),
    (Some("never"), &[]),
    (Some("boolean"), &["true"]),
    (Some("unknown"), &["1"]),
    (Some("number | void"), &["1"]),
    (Some("undefined"), &["undefined"]),
    (None, &["1"]),
    (None, &["\"s\""]),
    (None, &["1", "\"s\""]),
    (None, &["undefined"]),
    (None, &[]),
    (None, &["1", "undefined"]),
];

fn make_return_file(g: &mut G, idx: usize) -> String {
    let mut out = Vec::new();
    for f in 0..g.r.int(4, 8) {
        let (annotation, values) = *g.r.pick(RETURN_PROFILES);
        let kind = *g.r.pick(&[
            "decl",
            "arrow",
            "expr",
            "method",
            "async_decl",
            "async_arrow",
        ]);
        let is_async = kind.starts_with("async");
        let written = annotation.map(|a| {
            if is_async {
                format!("Promise<{a}>")
            } else {
                s(a)
            }
        });
        g.ret_values = values.iter().map(|v| s(v)).collect();
        g.in_func = true;
        let count = g.r.int(1, 6);
        let body = g.block(0, false, false, &Vec::new(), Some(count));
        g.in_func = false;
        let a = written.map(|w| format!(": {w}")).unwrap_or_default();
        let name = format!("f{idx}_{f}");
        let pre = if is_async { "async " } else { "" };
        match kind {
            "decl" | "async_decl" => {
                out.push(format!("{pre}function {name}(){a} {{"));
                out.extend(ind(body));
                out.push(s("}"));
            }
            "arrow" | "async_arrow" => {
                out.push(format!("const {name} = {pre}(){a} => {{"));
                out.extend(ind(body));
                out.push(s("};"));
            }
            "expr" => {
                out.push(format!("const {name} = function (){a} {{"));
                out.extend(ind(body));
                out.push(s("};"));
            }
            _ => {
                out.push(format!("class C{idx}_{f} {{"));
                out.push(format!("  m(){a} {{"));
                out.extend(ind(ind(body)));
                out.push(s("  }"));
                out.push(s("}"));
            }
        }
    }
    g.ret_values.clear();
    finish(g, out)
}

fn make_narrow_file(g: &mut G, idx: usize) -> String {
    let mut out = Vec::new();
    for f in 0..g.r.int(3, 6) {
        g.in_func = true;
        let count = g.r.int(3, 8);
        let body = g.block(0, false, false, &Vec::new(), Some(count));
        g.in_func = false;
        out.push(format!(
            "function f{idx}_{f}(u: string | number | null | undefined, w: string | number, k: \"a\" | \"b\" | \"c\") {{"
        ));
        out.extend(ind(body));
        out.push(s("}"));
    }
    finish(g, out)
}

fn make_file(rng: Rng, mode: &str, idx: usize) -> String {
    let mut g = G::new(rng, mode);
    if mode.starts_with("narrow") {
        return make_narrow_file(&mut g, idx);
    }
    if mode == "return" {
        return make_return_file(&mut g, idx);
    }
    if mode == "assign" {
        return make_assign_file(&mut g, idx);
    }
    let mut out = Vec::new();
    if g.r.random() < 0.5 {
        let count = g.r.int(1, 3);
        out.extend(g.block(1, false, false, &Vec::new(), Some(count)));
    }
    if g.r.random() < 0.4 {
        let name = format!("N{}", g.fresh());
        out.push(format!("namespace {name} {{"));
        out.push(s("  export const x = 1;"));
        let count = g.r.int(1, 3);
        out.extend(ind(g.block(1, false, false, &Vec::new(), Some(count))));
        out.push(s("}"));
    }
    for f in 0..g.r.int(2, 4) {
        out.push(format!("function f{idx}_{f}() {{"));
        g.in_func = true;
        let count = g.r.int(2, 6);
        out.extend(ind(g.block(0, false, false, &Vec::new(), Some(count))));
        g.in_func = false;
        out.push(s("}"));
    }
    finish(&g, out)
}

fn generate(dir: &Path, seed: u64, files: usize, mode: &str) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    for i in 0..files {
        let rng = Rng::new(seed.wrapping_mul(1_000_003).wrapping_add(i as u64));
        std::fs::write(
            dir.join(format!("g{seed}_{i:04}.ts")),
            make_file(rng, mode, i),
        )?;
    }
    Ok(())
}

// ---- running tsox and tsc

fn tsox_bin() -> PathBuf {
    std::env::var("TSOX_BIN")
        .map(PathBuf::from)
        .unwrap_or_else(|_| crate::root().join("target/release/tsox"))
}

fn tsc_bin() -> PathBuf {
    let local = crate::root().join("scripts/ts-diag-tool/node_modules/.bin/tsc");
    if local.exists() {
        local
    } else {
        PathBuf::from("tsc")
    }
}

fn write_config(dir: &Path) -> PathBuf {
    let config = dir.join("tsconfig.json");
    let _ = std::fs::write(
        &config,
        r#"{"compilerOptions":{"strict":true,"noEmit":true,"target":"es2020","module":"commonjs","skipLibCheck":true,"types":[]},"include":["*.ts"]}"#,
    );
    config
}

fn flag(args: &[String], name: &str) -> Option<String> {
    args.iter()
        .position(|a| a == name)
        .and_then(|i| args.get(i + 1))
        .cloned()
}

fn number(args: &[String], name: &str, default: usize) -> usize {
    flag(args, name)
        .and_then(|v| v.parse().ok())
        .unwrap_or(default)
}

fn temp_dir(keep: Option<String>) -> PathBuf {
    let dir = keep.map(PathBuf::from).unwrap_or_else(|| {
        std::env::temp_dir().join(format!("tsox-flow-stress-{}", std::process::id()))
    });
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

fn context(file: &Path, line: usize, before: usize, after: usize) -> String {
    let text = std::fs::read_to_string(file).unwrap_or_default();
    let lines: Vec<&str> = text.split('\n').collect();
    let (lo, hi) = (
        line.saturating_sub(before + 1),
        (line + after).min(lines.len()),
    );
    (lo..hi)
        .map(|i| {
            format!(
                "{} {:3} {}",
                if i + 1 == line { ">>" } else { "  " },
                i + 1,
                lines[i]
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn run(args: &[String]) -> u8 {
    let seed = number(args, "--seed", 1) as u64;
    let files = number(args, "--files", 300);
    let mode = flag(args, "--mode").unwrap_or_else(|| s("reach"));
    let only: BTreeSet<String> = flag(args, "--codes")
        .map(|c| {
            c.split(',')
                .filter(|x| !x.is_empty())
                .map(|x| x.trim_start_matches("TS").to_string())
                .collect()
        })
        .unwrap_or_default();
    let dir = temp_dir(flag(args, "--keep"));
    if let Err(e) = generate(&dir, seed, files, &mode) {
        eprintln!("generate: {e}");
        return 2;
    }
    let config = write_config(&dir);
    let tsc = Command::new(tsc_bin())
        .arg("-p")
        .arg(&config)
        .args(["--pretty", "false"])
        .output();
    let tsox = Command::new(tsox_bin())
        .arg("--project")
        .arg(&config)
        .arg("--tsc-codes")
        .output();
    let (Ok(tsc), Ok(tsox)) = (tsc, tsox) else {
        eprintln!("could not start tsc or tsox (set TSOX_BIN, run npm ci in scripts/ts-diag-tool)");
        return 2;
    };
    let tsc_re = Regex::new(r"([^/\\\s(]+\.ts)\((\d+),\d+\): error TS(\d+):").unwrap();
    let tsox_re = Regex::new(r"([^/\\\s:]+\.ts):(\d+):\d+: error: TS(\d+) ").unwrap();
    let count = |text: &str, re: &Regex| {
        let mut m: BTreeMap<(String, usize, String), usize> = BTreeMap::new();
        for l in text.lines() {
            if let Some(c) = re.captures(l) {
                *m.entry((
                    c[1].to_string(),
                    c[2].parse().unwrap_or(0),
                    c[3].to_string(),
                ))
                .or_default() += 1;
            }
        }
        m
    };
    let a = count(&String::from_utf8_lossy(&tsox.stdout).to_string(), &tsox_re);
    let a = if a.is_empty() {
        count(&String::from_utf8_lossy(&tsox.stderr), &tsox_re)
    } else {
        a
    };
    let b = count(&String::from_utf8_lossy(&tsc.stdout), &tsc_re);
    let keys: BTreeSet<_> = a.keys().chain(b.keys()).cloned().collect();
    let (mut agree, mut differ) = (
        BTreeMap::<String, usize>::new(),
        BTreeMap::<String, usize>::new(),
    );
    let mut bad = Vec::new();
    for key in keys {
        if !only.is_empty() && !only.contains(&key.2) {
            continue;
        }
        let (x, y) = (
            a.get(&key).copied().unwrap_or(0),
            b.get(&key).copied().unwrap_or(0),
        );
        if x == y {
            *agree.entry(key.2.clone()).or_default() += 1;
        } else {
            *differ.entry(key.2.clone()).or_default() += 1;
            bad.push((key, x, y));
        }
    }
    println!("{:6} {:>7} {:>7}", "code", "agree", "differ");
    let codes: BTreeSet<_> = agree.keys().chain(differ.keys()).collect();
    for c in codes {
        println!(
            "TS{c:4} {:7} {:7}",
            agree.get(c).unwrap_or(&0),
            differ.get(c).unwrap_or(&0)
        );
    }
    println!("\nfiles compared: {files}   differing lines: {}", bad.len());
    for ((file, line, code), x, y) in bad.iter().take(8) {
        let kind = if x > y {
            "FALSE POSITIVE (tsox only)"
        } else {
            "GAP (tsc only)"
        };
        println!("\n--- {file}:{line} TS{code} {kind}");
        println!("{}", context(&dir.join(file), *line, 5, 1));
    }
    u8::from(!bad.is_empty())
}

const TYPES_JS: &str = r#"// type tsc gives each statement-level read of u, w or k: file:line:col type
const ts = require(process.argv[3]);
const fs = require("fs"), path = require("path");
const dir = process.argv[2];
const files = fs.readdirSync(dir).filter((f) => f.endsWith(".ts")).map((f) => path.join(dir, f));
const program = ts.createProgram(files, { strict: true, noEmit: true, skipLibCheck: true,
  target: ts.ScriptTarget.ES2020, module: ts.ModuleKind.CommonJS });
const checker = program.getTypeChecker();
const norm = (t) => {
  const parts = t.isUnion() ? t.types.map((m) => checker.typeToString(m)) : [checker.typeToString(t)];
  return parts.sort().join(" | ");
};
for (const file of files) {
  const sf = program.getSourceFile(file);
  const visit = (node) => {
    if (ts.isExpressionStatement(node) && ts.isIdentifier(node.expression) &&
        ["u", "w", "k"].includes(node.expression.text)) {
      const id = node.expression;
      const { line, character } = sf.getLineAndCharacterOfPosition(id.getStart());
      console.log(`${file}:${line + 1}:${character + 1} ${norm(checker.getTypeAtLocation(id))}`);
    }
    ts.forEachChild(node, visit);
  };
  visit(sf);
}
"#;

fn norm_union(t: &str) -> String {
    let mut parts: Vec<&str> = t.split('|').map(str::trim).collect();
    parts.sort_unstable();
    parts.join(" | ")
}

fn shadow(args: &[String]) -> u8 {
    let seed = number(args, "--seed", 1) as u64;
    let files = number(args, "--files", 100);
    let mode = flag(args, "--mode").unwrap_or_else(|| s("narrow"));
    let show = number(args, "--show", 6);
    let dir = temp_dir(None);
    if let Err(e) = generate(&dir, seed, files, &mode) {
        eprintln!("generate: {e}");
        return 2;
    }
    let _ = std::fs::write(
        dir.join("tsconfig.json"),
        r#"{"compilerOptions":{"strict":true}}"#,
    );
    let out = Command::new(tsox_bin())
        .arg("--project")
        .arg(dir.join("tsconfig.json"))
        .env("TSOX_FLOW_SHADOW", "all")
        .output();
    let Ok(out) = out else {
        eprintln!("could not start tsox (set TSOX_BIN)");
        return 2;
    };
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let total_re =
        Regex::new(r"flow shadow: (\d+) agreed, (\d+) disagreed, (\d+) unknown, (\d+) unreachable")
            .unwrap();
    let diff_re = Regex::new(r"^(\S+):(\d+):(\d+): warning: TSR9201 flow shadow: '(\w+)' is '(.*)' by the forward pass and '(.*)' by the flow walk").unwrap();
    let both_re =
        Regex::new(r"^(\S+):(\d+):(\d+): warning: TSR9202 flow shadow: '(\w+)' is '(.*)' by both")
            .unwrap();
    let (mut agreed, mut disagreed, mut unknown, mut unreachable) =
        (0usize, 0usize, 0usize, 0usize);
    let mut diffs = Vec::new();
    let mut reads: BTreeMap<(String, usize, usize), (String, String, String)> = BTreeMap::new();
    for l in text.lines() {
        if let Some(c) = total_re.captures(l) {
            agreed += c[1].parse::<usize>().unwrap_or(0);
            disagreed += c[2].parse::<usize>().unwrap_or(0);
            unknown += c[3].parse::<usize>().unwrap_or(0);
            unreachable += c[4].parse::<usize>().unwrap_or(0);
        }
        if let Some(c) = diff_re.captures(l) {
            let key = (
                c[1].to_string(),
                c[2].parse().unwrap_or(0),
                c[3].parse().unwrap_or(0),
            );
            reads.insert(
                key.clone(),
                (c[4].to_string(), norm_union(&c[5]), norm_union(&c[6])),
            );
            diffs.push((key, c[4].to_string(), c[5].to_string(), c[6].to_string()));
        } else if let Some(c) = both_re.captures(l) {
            let key = (
                c[1].to_string(),
                c[2].parse().unwrap_or(0),
                c[3].parse().unwrap_or(0),
            );
            let t = norm_union(&c[5]);
            reads.insert(key, (c[4].to_string(), t.clone(), t));
        }
    }
    println!(
        "reads answered by the walk: {}   agreed: {agreed}   disagreed: {disagreed}   (unknown: {unknown}, unreachable: {unreachable})",
        agreed + disagreed
    );
    let mut shapes: BTreeMap<(String, String), usize> = BTreeMap::new();
    for (_, _, o, f) in &diffs {
        *shapes.entry((o.clone(), f.clone())).or_default() += 1;
    }
    let mut shapes: Vec<_> = shapes.into_iter().collect();
    shapes.sort_by(|a, b| b.1.cmp(&a.1));
    for ((o, f), n) in shapes.iter().take(8) {
        println!("{n:4}  forward {o:?} flow {f:?}");
    }
    for ((file, line, col), name, o, f) in diffs.iter().take(show) {
        println!(
            "\n--- {}:{line}:{col} {name}: forward {o:?} flow {f:?}",
            file.rsplit('/').next().unwrap_or(file)
        );
        println!("{}", context(Path::new(file), *line, 5, 0));
    }
    // Join with tsc's own types for each statement-level read.
    let js = dir.join("types.js");
    let ts_module = crate::root().join("scripts/ts-diag-tool/node_modules/typescript");
    let _ = std::fs::write(&js, TYPES_JS);
    if let Ok(o) = Command::new("node")
        .arg(&js)
        .arg(&dir)
        .arg(&ts_module)
        .output()
    {
        let re = Regex::new(r"^(\S+):(\d+):(\d+) (.*)$").unwrap();
        let tsc: BTreeMap<(String, usize, usize), String> = String::from_utf8_lossy(&o.stdout)
            .lines()
            .filter_map(|l| re.captures(l))
            .map(|c| {
                (
                    (
                        c[1].to_string(),
                        c[2].parse().unwrap_or(0),
                        c[3].parse().unwrap_or(0),
                    ),
                    c[4].to_string(),
                )
            })
            .collect();
        let mut cat: BTreeMap<&str, usize> = BTreeMap::new();
        let mut examples: BTreeMap<&str, Vec<String>> = BTreeMap::new();
        for (key, (name, o, f)) in &reads {
            let Some(t) = tsc.get(key).map(|t| norm_union(t)) else {
                continue;
            };
            let kind = if *o == t && *f == t {
                "both match tsc"
            } else if *o == t {
                "overlay matches tsc, flow does not"
            } else if *f == t {
                "flow matches tsc, overlay does not"
            } else if o != f {
                "neither matches tsc"
            } else {
                "both agree, tsc differs"
            };
            *cat.entry(kind).or_default() += 1;
            let list = examples.entry(kind).or_default();
            if list.len() < show {
                list.push(format!(
                    "\n--- {kind}: {}:{}:{} {name}: overlay {o:?} flow {f:?} tsc {t:?}\n{}",
                    key.0.rsplit('/').next().unwrap_or(&key.0),
                    key.1,
                    key.2,
                    context(Path::new(&key.0), key.1, 4, 0)
                ));
            }
        }
        println!(
            "\nstatement-level reads compared with tsc: {}",
            cat.values().sum::<usize>()
        );
        let mut ordered: Vec<_> = cat.iter().collect();
        ordered.sort_by(|a, b| b.1.cmp(a.1));
        for (kind, n) in ordered {
            println!("  {n:6}  {kind}");
        }
        for kind in [
            "overlay matches tsc, flow does not",
            "flow matches tsc, overlay does not",
            "neither matches tsc",
        ] {
            for e in examples.get(kind).into_iter().flatten() {
                println!("{e}");
            }
        }
    }
    u8::from(disagreed > 0)
}

pub fn run_command(args: &[String]) -> u8 {
    match args.first().map(String::as_str) {
        Some("run") => run(&args[1..]),
        Some("shadow") => shadow(&args[1..]),
        _ => {
            eprintln!(
                "usage: cargo xtask flow-stress run|shadow [--seed N] [--files N] [--mode M] ..."
            );
            2
        }
    }
}
