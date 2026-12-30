//! The TypeScript standard-library declarations, served from the binary.
//!
//! A project check reads the library files by path, through a [`Host`], like any other file
//! (see `tsox-project`'s module graph). Every build carries them, so no front end reads the
//! library directory from disk: a native host asks [`library_file`], and [`EmbeddedLibraries`]
//! wraps a host that has no such files of its own.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::host::{Host, HostStat};
use crate::standard_lib::library_directory;

#[path = "embedded_libs_table.rs"]
mod table;

/// The text of one library file by its file name (`lib.es5.d.ts`), or `None`.
pub fn library_text(name: &str) -> Option<&'static str> {
    table::LIBRARY_FILES
        .binary_search_by_key(&name, |(file, _)| *file)
        .ok()
        .map(|index| table::LIBRARY_FILES[index].1)
}

/// The library file at `path`, when it is one directly under the library directory:
/// `Some(None)` for a name there that no library has, `None` for any other path.
pub fn library_file(path: &Path) -> Option<Option<&'static str>> {
    let name = path
        .strip_prefix(library_directory())
        .ok()?
        .to_str()
        .filter(|name| !name.is_empty() && !name.contains(['/', '\\']))?;
    Some(library_text(name))
}

/// The file names of every embedded library file, in file-name order.
pub fn library_names() -> impl Iterator<Item = &'static str> {
    table::LIBRARY_FILES.iter().map(|(name, _)| *name)
}

/// A host that serves the library directory from the table and everything else from `inner`.
#[derive(Clone)]
pub struct EmbeddedLibraries {
    inner: Arc<dyn Host>,
    root: PathBuf,
}

impl EmbeddedLibraries {
    pub fn new(inner: Arc<dyn Host>) -> Self {
        Self {
            inner,
            root: library_directory(),
        }
    }

    // The file name when `path` is a file directly under the library directory.
    fn name<'a>(&self, path: &'a Path) -> Option<&'a str> {
        let name = path.strip_prefix(&self.root).ok()?.to_str()?;
        (!name.is_empty() && !name.contains(['/', '\\'])).then_some(name)
    }

    fn not_found(path: &Path) -> io::Error {
        io::Error::new(io::ErrorKind::NotFound, path.display().to_string())
    }
}

impl Host for EmbeddedLibraries {
    fn read_to_string(&self, path: &Path) -> io::Result<String> {
        match self.name(path) {
            Some(name) => library_text(name)
                .map(str::to_owned)
                .ok_or_else(|| Self::not_found(path)),
            None => self.inner.read_to_string(path),
        }
    }

    fn read(&self, path: &Path) -> io::Result<Vec<u8>> {
        match self.name(path) {
            Some(name) => library_text(name)
                .map(|text| text.as_bytes().to_vec())
                .ok_or_else(|| Self::not_found(path)),
            None => self.inner.read(path),
        }
    }

    fn stat(&self, path: &Path) -> io::Result<HostStat> {
        match self.name(path) {
            Some(name) => library_text(name)
                .map(|text| HostStat {
                    len: text.len() as u64,
                    modified: None,
                })
                .ok_or_else(|| Self::not_found(path)),
            None => self.inner.stat(path),
        }
    }

    fn now(&self) -> Option<std::time::SystemTime> {
        self.inner.now()
    }

    fn is_file(&self, path: &Path) -> bool {
        match self.name(path) {
            Some(name) => library_text(name).is_some(),
            None => self.inner.is_file(path),
        }
    }

    fn is_dir(&self, path: &Path) -> bool {
        path == self.root || self.inner.is_dir(path)
    }

    fn read_dir(&self, path: &Path) -> io::Result<Vec<PathBuf>> {
        if path == self.root {
            return Ok(library_names().map(|name| self.root.join(name)).collect());
        }
        self.inner.read_dir(path)
    }

    fn real_path(&self, path: &Path) -> PathBuf {
        if self.name(path).is_some() || path == self.root {
            return path.to_path_buf();
        }
        self.inner.real_path(path)
    }

    fn cache_get(&self, key: &str) -> Option<Arc<[u8]>> {
        self.inner.cache_get(key)
    }

    fn cache_put(&self, key: &str, bytes: Arc<[u8]>) {
        self.inner.cache_put(key, bytes);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::MemoryHost;

    #[test]
    fn the_table_is_the_directory() {
        let mut on_disk: Vec<String> = std::fs::read_dir(library_directory())
            .unwrap()
            .flatten()
            .filter(|entry| entry.path().is_file())
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect();
        on_disk.sort();
        let embedded: Vec<&str> = library_names().collect();
        assert_eq!(on_disk, embedded, "regenerate src/embedded_libs_table.rs");
        for name in embedded {
            let text = std::fs::read_to_string(library_directory().join(name)).unwrap();
            assert_eq!(library_text(name), Some(text.as_str()), "{name} differs");
        }
    }

    #[test]
    fn the_library_directory_is_served_and_other_paths_go_to_the_inner_host() {
        let inner = Arc::new(MemoryHost::default());
        inner.set("/project/a.ts", "export const a = 1;\n");
        let host = EmbeddedLibraries::new(inner);
        let es5 = library_directory().join("lib.es5.d.ts");

        assert!(host.is_file(&es5));
        assert!(
            host.read_to_string(&es5)
                .unwrap()
                .contains("interface Array<T>")
        );
        assert_eq!(
            host.stat(&es5).unwrap().len as usize,
            library_text("lib.es5.d.ts").unwrap().len()
        );
        assert!(host.is_dir(&library_directory()));
        assert_eq!(host.read_dir(&library_directory()).unwrap().len(), 108);
        assert_eq!(host.real_path(&es5), es5);
        assert!(
            host.read_to_string(&library_directory().join("nope.d.ts"))
                .is_err()
        );

        assert_eq!(
            host.read_to_string(Path::new("/project/a.ts")).unwrap(),
            "export const a = 1;\n"
        );
        assert!(!host.is_file(Path::new("/project/missing.ts")));
    }
}
