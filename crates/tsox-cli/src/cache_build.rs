//! `tsox cache-build <dir>`: fill a directory with the checked standard library, to ship beside
//! the program so that a first run does not pay for it.
//!
//! The directory is made by running this program over small projects that cover the library
//! sets people use (each target, with and without the DOM files, strict on and off), with the
//! cache keyed by the program's content. An `identity` file then names the program, and a run of
//! any other program ignores the directory (see `DiskLibraryUnitCache::with_prebuilt`), so a
//! prebuilt directory can be late or missing but never wrong.

use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

const TARGETS: [&str; 12] = [
    "es5", "es2015", "es2016", "es2017", "es2018", "es2019", "es2020", "es2021", "es2022",
    "es2023", "es2024", "esnext",
];

/// The options a library unit can read that differ between projects: strictness, whether files
/// are modules by force, and whether the module system is ES.
const OPTION_SETS: [(bool, &str, &str); 8] = [
    (true, "force", "esnext"),
    (true, "force", "commonjs"),
    (true, "auto", "esnext"),
    (true, "auto", "commonjs"),
    (false, "force", "esnext"),
    (false, "force", "commonjs"),
    (false, "auto", "esnext"),
    (false, "auto", "commonjs"),
];

/// The `lib` lists people write, `@` standing for the target; empty is the target's default.
const LIB_SETS: [&[&str]; 5] = [
    &[],
    &["@"],
    &["@", "dom"],
    &["@", "dom", "dom.iterable"],
    &["@", "dom", "dom.iterable", "dom.asynciterable"],
];

/// The environment variable that makes a run key its cache by the program's content.
pub const CONTENT_KEYED: &str = "TSOX_CACHE_CONTENT_KEYED";

pub fn run(args: &[String]) -> ExitCode {
    let Some(out) = args.first().map(PathBuf::from) else {
        eprintln!("usage: tsox cache-build <directory>");
        return ExitCode::from(2);
    };
    match build(&out) {
        Ok(entries) => {
            println!("{entries} entries in {}", out.display());
            ExitCode::SUCCESS
        }
        Err(message) => {
            eprintln!("error: {message}");
            ExitCode::from(2)
        }
    }
}

fn build(out: &Path) -> Result<usize, String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let work = std::env::temp_dir().join(format!("tsox-cache-build-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&work);
    std::fs::create_dir_all(&work).map_err(|e| e.to_string())?;
    let _ = std::fs::remove_dir_all(out);
    std::fs::create_dir_all(out).map_err(|e| e.to_string())?;
    std::fs::write(work.join("a.ts"), "export const x: number = 1;\n")
        .map_err(|e| e.to_string())?;
    for target in TARGETS {
        for (strict, force, module) in OPTION_SETS {
            for libs in LIB_SETS {
                let lib = if libs.is_empty() {
                    String::new()
                } else {
                    let names: Vec<String> = libs
                        .iter()
                        .map(|name| format!("\"{}\"", name.replace("@", target)))
                        .collect();
                    format!(r#","lib":[{}]"#, names.join(","))
                };
                let config = format!(
                    r#"{{"compilerOptions":{{"target":"{target}","strict":{strict},"moduleDetection":"{force}","module":"{module}"{lib}}},"include":["a.ts"]}}"#
                );
                std::fs::write(work.join("tsconfig.json"), config).map_err(|e| e.to_string())?;
                let status = Command::new(&exe)
                    .args(["--project"])
                    .arg(work.join("tsconfig.json"))
                    .arg("--lib-cache")
                    .arg(out)
                    .arg("--eager-libs")
                    .env(CONTENT_KEYED, "1")
                    .env("TSOX_PREBUILT_CACHE", "off")
                    .status()
                    .map_err(|e| e.to_string())?;
                // Diagnostics make a non-zero status; only a crash is a failure here.
                if status.code().is_none() {
                    return Err(format!("the checker stopped on {target}"));
                }
            }
        }
    }
    let _ = std::fs::remove_dir_all(&work);
    write_identity(out)?;
    Ok(std::fs::read_dir(out)
        .map(|dir| {
            dir.flatten()
                .filter(|e| e.path().extension().is_some_and(|x| x == "unit"))
                .count()
        })
        .unwrap_or(0))
}

#[cfg(feature = "snapshot")]
fn write_identity(out: &Path) -> Result<(), String> {
    tsox::DiskLibraryUnitCache::for_prebuilt_build(out)
        .and_then(|cache| cache.write_identity())
        .map_err(|e| e.to_string())
}

#[cfg(not(feature = "snapshot"))]
fn write_identity(_out: &Path) -> Result<(), String> {
    Err("this build has no library cache; build with --features snapshot".to_string())
}
