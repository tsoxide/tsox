// The native host: the one place in this crate's public surface that stands for the file
// system. Code that is moved onto `tsox_base::host::Host` takes this in a terminal and an
// editor, and `MemoryHost` in a test or a browser.

use std::io;
use std::path::Path;

use tsox_base::embedded_libs::library_file;
use tsox_base::host::{Host, HostStat};

fn not_found(path: &Path) -> io::Error {
    io::Error::new(io::ErrorKind::NotFound, path.display().to_string())
}

/// Reads the real file system, except for the standard library, which is embedded. It keeps no cache of its own; the CLI's disk cache is a
/// separate `Host` wrapper that is added when the CLI is moved onto this trait.
#[derive(Clone, Copy, Debug, Default)]
pub struct FsHost;

impl Host for FsHost {
    fn read_to_string(&self, path: &Path) -> io::Result<String> {
        match library_file(path) {
            Some(text) => text.map(str::to_owned).ok_or_else(|| not_found(path)),
            None => std::fs::read_to_string(path),
        }
    }

    fn read(&self, path: &Path) -> io::Result<Vec<u8>> {
        match library_file(path) {
            Some(text) => text
                .map(|text| text.as_bytes().to_vec())
                .ok_or_else(|| not_found(path)),
            None => std::fs::read(path),
        }
    }

    fn stat(&self, path: &Path) -> io::Result<HostStat> {
        if let Some(text) = library_file(path) {
            let len = text.ok_or_else(|| not_found(path))?.len() as u64;
            return Ok(HostStat {
                len,
                modified: None,
            });
        }
        let metadata = std::fs::metadata(path)?;
        Ok(HostStat {
            len: metadata.len(),
            modified: metadata.modified().ok(),
        })
    }

    fn now(&self) -> Option<std::time::SystemTime> {
        Some(std::time::SystemTime::now())
    }

    fn is_file(&self, path: &Path) -> bool {
        library_file(path).map_or_else(|| path.is_file(), |text| text.is_some())
    }

    fn is_dir(&self, path: &Path) -> bool {
        path.is_dir()
    }

    fn read_dir(&self, path: &Path) -> io::Result<Vec<std::path::PathBuf>> {
        Ok(std::fs::read_dir(path)?
            .filter_map(|entry| entry.ok())
            .map(|entry| entry.path())
            .collect())
    }

    fn list_dir(&self, path: &Path) -> io::Result<Vec<(std::path::PathBuf, bool)>> {
        Ok(std::fs::read_dir(path)?
            .filter_map(|entry| entry.ok())
            .filter_map(|entry| {
                // The kind comes from the listing, and a link is not followed: the same as
                // asking the entry for its file type.
                let is_dir = entry.file_type().ok()?.is_dir();
                Some((entry.path(), is_dir))
            })
            .collect())
    }

    fn real_path(&self, path: &Path) -> std::path::PathBuf {
        if library_file(path).is_some() {
            return path.to_path_buf();
        }
        std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_reads_a_real_file_and_reports_a_missing_one() {
        let dir = std::env::temp_dir().join(format!("tsox-host-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("a.ts");
        std::fs::write(&file, "let a = 1;").unwrap();
        let host = FsHost;
        assert_eq!(host.read_to_string(&file).unwrap(), "let a = 1;");
        assert!(host.is_file(&file) && host.is_dir(&dir));
        assert!(host.read_to_string(&dir.join("missing.ts")).is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
