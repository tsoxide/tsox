//! `cargo xtask coverage [--tsox PATH] [--tsc PATH] [--markdown] [--json FILE]`
//!
//! Compares tsox with tsc on the small probe programs in `probes_data.rs` and prints what each
//! shows. A probe MATCHES when tsox reports the same codes in the same files, is a GAP when tsox
//! reports only some of what tsc does, a FALSE-POS when tsox reports a code tsc does not, and a
//! DIFF when both report and the codes differ. `docs/language-coverage.md` is generated from the
//! `--markdown` output.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::Command;

use regex::Regex;

use crate::probes_data::PROBES;

const CONFIG: &str = r#"{"compilerOptions":{"strict":true,"noEmit":true,"target":"es2022","module":"esnext","moduleResolution":"bundler","lib":["es2022"],"types":[]},"include":["*.ts"]}"#;

struct Row {
    area: &'static str,
    name: &'static str,
    verdict: &'static str,
    warnings: usize,
    tsc: Vec<String>,
    tsox: Vec<String>,
}

fn file_name(path: &str) -> String {
    path.rsplit(['/', '\\']).next().unwrap_or(path).to_string()
}

fn find_tsox(arg: Option<String>) -> Result<PathBuf, String> {
    if let Ok(env) = std::env::var("TSOX_BIN") {
        return Ok(PathBuf::from(env));
    }
    let root = crate::root();
    let candidates = arg
        .into_iter()
        .map(PathBuf::from)
        .chain(["release", "debug", "corpus"].map(|k| root.join("target").join(k).join("tsox")));
    candidates
        .into_iter()
        .find(|c| c.exists())
        .ok_or_else(|| "no tsox binary: build one or pass --tsox / set TSOX_BIN".to_string())
}

fn find_tsc(arg: Option<String>) -> Result<PathBuf, String> {
    let local = crate::root().join("scripts/ts-diag-tool/node_modules/.bin/tsc");
    let candidate = arg.map(PathBuf::from).unwrap_or(local);
    if candidate.exists() {
        return Ok(candidate);
    }
    Ok(PathBuf::from("tsc")) // from PATH
}

fn tsc_codes(out: &str) -> BTreeSet<(String, String)> {
    let re = Regex::new(r"(\S+?)\((\d+),\d+\): error (TS\d+):").unwrap();
    out.lines()
        .filter_map(|l| re.captures(l).map(|c| (file_name(&c[1]), c[3].to_string())))
        .collect()
}

fn tsox_codes(out: &str) -> (BTreeSet<(String, String)>, usize) {
    let re = Regex::new(r".*?([^/\s:]+\.ts):(\d+):\d+: error: (TS\d+) ").unwrap();
    let mut warnings = 0;
    let found = out
        .lines()
        .filter_map(|l| {
            if l.contains(": warning:") {
                warnings += 1;
            }
            re.captures(l).map(|c| (c[1].to_string(), c[3].to_string()))
        })
        .collect();
    (found, warnings)
}

fn run_all(tsox: &Path, tsc: &Path) -> Result<Vec<Row>, String> {
    let tmp = std::env::temp_dir().join(format!("tsox-coverage-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    let mut rows = Vec::new();
    for (i, (area, name, files)) in PROBES.iter().enumerate() {
        let dir = tmp.join(format!("{i:03}"));
        std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        std::fs::write(dir.join("tsconfig.json"), CONFIG).map_err(|e| e.to_string())?;
        for (f, src) in files.iter() {
            std::fs::write(dir.join(f), format!("{src}\n")).map_err(|e| e.to_string())?;
        }
        let config = dir.join("tsconfig.json");
        let t = Command::new(tsc)
            .args(["-p"])
            .arg(&config)
            .args(["--pretty", "false"])
            .output()
            .map_err(|e| format!("tsc: {e}"))?;
        let x = Command::new(tsox)
            .arg("--project")
            .arg(&config)
            .arg("--tsc-codes")
            .output()
            .map_err(|e| format!("tsox: {e}"))?;
        let tc = tsc_codes(&String::from_utf8_lossy(&t.stdout));
        let xo = format!(
            "{}{}",
            String::from_utf8_lossy(&x.stdout),
            String::from_utf8_lossy(&x.stderr)
        );
        let (xc, warnings) = tsox_codes(&xo);
        let verdict = if tc == xc {
            "MATCH"
        } else if xc.is_subset(&tc) {
            "GAP"
        } else if tc.is_subset(&xc) {
            "FALSE-POS"
        } else {
            "DIFF"
        };
        let codes = |s: &BTreeSet<(String, String)>| -> Vec<String> {
            s.iter()
                .map(|(_, c)| c.clone())
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect()
        };
        rows.push(Row {
            area,
            name,
            verdict,
            warnings,
            tsc: codes(&tc),
            tsox: codes(&xc),
        });
    }
    let _ = std::fs::remove_dir_all(&tmp);
    Ok(rows)
}

fn count(rows: &[&Row], verdict: &str) -> usize {
    rows.iter().filter(|r| r.verdict == verdict).count()
}

fn markdown(rows: &[Row]) -> String {
    let mut by: Vec<(&str, Vec<&Row>)> = Vec::new();
    for r in rows {
        match by.iter_mut().find(|(a, _)| *a == r.area) {
            Some((_, v)) => v.push(r),
            None => by.push((r.area, vec![r])),
        }
    }
    let all: Vec<&Row> = rows.iter().collect();
    let mut out = vec![
        "| Result | Probes |".to_string(),
        "| --- | --- |".to_string(),
    ];
    for v in ["MATCH", "GAP", "DIFF", "FALSE-POS", "HANG"] {
        let n = count(&all, v);
        if n > 0 {
            out.push(format!("| {v} | {n} |"));
        }
    }
    out.push(String::new());
    out.push("| Area | Probes | Match | Gap | Diff | False positive |".into());
    out.push("| --- | --- | --- | --- | --- | --- |".into());
    for (area, rs) in &by {
        out.push(format!(
            "| {area} | {} | {} | {} | {} | {} |",
            rs.len(),
            count(rs, "MATCH"),
            count(rs, "GAP"),
            count(rs, "DIFF"),
            count(rs, "FALSE-POS")
        ));
    }
    for (area, rs) in &by {
        out.push(String::new());
        out.push(format!("### {area}"));
        out.push(String::new());
        out.push("| Probe | tsc | tsox | Result |".into());
        out.push("| --- | --- | --- | --- |".into());
        for r in rs {
            let tsc = if r.tsc.is_empty() {
                "none".to_string()
            } else {
                r.tsc.join(", ")
            };
            let mut tsox = if r.tsox.is_empty() {
                "none".to_string()
            } else {
                r.tsox.join(", ")
            };
            if r.tsox.is_empty() && r.warnings > 0 {
                tsox.push_str(" (warns: not checked)");
            }
            out.push(format!("| {} | {tsc} | {tsox} | {} |", r.name, r.verdict));
        }
    }
    out.join("\n")
}

pub fn run(args: &[String]) -> u8 {
    let value = |flag: &str| {
        args.iter()
            .position(|a| a == flag)
            .and_then(|i| args.get(i + 1))
            .cloned()
    };
    let (tsox, tsc) = match (find_tsox(value("--tsox")), find_tsc(value("--tsc"))) {
        (Ok(a), Ok(b)) => (a, b),
        (Err(e), _) | (_, Err(e)) => {
            eprintln!("{e}");
            return 2;
        }
    };
    let rows = match run_all(&tsox, &tsc) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("{e}");
            return 2;
        }
    };
    if let Some(path) = value("--json") {
        let json: Vec<_> = rows
            .iter()
            .map(|r| {
                serde_json::json!({"area": r.area, "name": r.name, "verdict": r.verdict,
                "warnings": r.warnings, "tsc": r.tsc, "tsox": r.tsox})
            })
            .collect();
        let _ = std::fs::write(
            path,
            serde_json::to_string_pretty(&json).unwrap_or_default(),
        );
    }
    if args.iter().any(|a| a == "--markdown") {
        println!("{}", markdown(&rows));
    } else {
        let mut totals: BTreeMap<&str, usize> = BTreeMap::new();
        for r in &rows {
            *totals.entry(r.verdict).or_default() += 1;
        }
        println!("{} probes {totals:?}", rows.len());
        for r in rows.iter().filter(|r| r.verdict != "MATCH") {
            println!(
                "{:<9} {:<14} {:<34} tsc={:?} tsox={:?} warnings={}",
                r.verdict, r.area, r.name, r.tsc, r.tsox, r.warnings
            );
        }
    }
    0
}
