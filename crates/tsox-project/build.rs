// Embeds checked library units, when `TSOX_LIB_SNAPSHOT` names a directory of them (made by
// `scripts/build-embedded-libs.sh`). Entries are keyed by a hash of the checker's sources, so
// a directory made by other sources is never read.
use std::path::{Path, PathBuf};
use std::{env, fs};

fn sources(dir: &Path, found: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        if path.is_dir() {
            sources(&path, found);
        } else {
            found.push(path);
        }
    }
}

fn main() {
    let manifest = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let mut files = vec![manifest.join("../../Cargo.lock")];
    for name in [
        "tsox-base",
        "tsox-types",
        "tsox-model",
        "tsox-checker",
        "tsox-project",
    ] {
        let dir = manifest.join("..").join(name).join("src");
        println!("cargo:rerun-if-changed={}", dir.display());
        sources(&dir, &mut files);
    }
    files.sort();
    // FNV-1a over each file's name and bytes.
    let mut hash: u128 = 0x6c62_272e_07bb_0142_62b8_2175_6295_c58d;
    for file in files {
        let name = file.file_name().map(|n| n.to_string_lossy().into_owned());
        let bytes = fs::read(&file).unwrap_or_default();
        for &byte in name.unwrap_or_default().as_bytes().iter().chain(&bytes) {
            hash ^= u128::from(byte);
            hash = hash.wrapping_mul(0x0000_0000_0100_0000_0000_0000_0000_013b);
        }
    }

    println!("cargo:rerun-if-env-changed=TSOX_LIB_SNAPSHOT");
    let mut table = Vec::new();
    let out = PathBuf::from(env::var("OUT_DIR").unwrap());
    if env::var_os("CARGO_FEATURE_SNAPSHOT").is_some()
        && let Some(dir) = env::var_os("TSOX_LIB_SNAPSHOT")
    {
        let dir = fs::canonicalize(dir).expect("TSOX_LIB_SNAPSHOT is not a directory");
        println!("cargo:rerun-if-changed={}", dir.display());
        let mut units = Vec::new();
        sources(&dir, &mut units);
        units.sort();
        for unit in units {
            let key = unit
                .file_stem()
                .and_then(|stem| u128::from_str_radix(&stem.to_string_lossy(), 16).ok());
            let is_unit = unit.extension().is_some_and(|x| x == "unit");
            if let (Some(key), true) = (key, is_unit) {
                let packed = out.join(format!("{key:032x}.z"));
                let bytes = fs::read(&unit).unwrap();
                fs::write(&packed, miniz_oxide::deflate::compress_to_vec(&bytes, 8)).unwrap();
                table.push(format!("({key:#x}, include_bytes!({packed:?}))"));
            }
        }
    }
    let code = format!(
        "const SOURCE_FINGERPRINT: u128 = {hash:#x};\n\
         static EMBEDDED_UNITS: &[(u128, &[u8])] = &[{}];\n",
        table.join(",")
    );
    fs::write(out.join("embedded_units.rs"), code).unwrap();
}
