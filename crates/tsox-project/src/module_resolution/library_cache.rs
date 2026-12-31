//! An opt-in cache of checked bundled library files.
//!
//! Checking the ES library files is most of what a small project costs once the DOM files are
//! deferred. Their unit outputs are small, arena-free data (see `UnitSnapshot`), so a run can
//! store them and a later run read them back instead of checking the files again.
//!
//! What may be stored is decided in `check_file`, and the rule is narrow on purpose: only a
//! library file, and only one whose unit asked nothing of the rest of the project. Its
//! diagnostics are stored with it, so a cache hit gives the unit exactly as it was checked. A
//! unit that asked nothing cannot have been influenced by what the project declares, so its output depends on its text and the settings below alone. The key
//! is a hash of all of those and of the running program, so a rebuilt checker never reads what
//! an older one wrote. Anything that does not decode is checked as usual and written again.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

/// Entries not written for this long are removed when a cache is swept. A rebuilt checker
/// keys its entries differently, so the old ones are never read again and would pile up.
const MAX_ENTRY_AGE: Duration = Duration::from_secs(30 * 24 * 60 * 60);

/// What a sweep leaves behind at most. When the entries that are left come to more, the
/// oldest are removed first. A cache that is on by default must not grow without bound, and
/// a developer who rebuilds the checker all day leaves a new set of entries after each build.
const MAX_TOTAL_BYTES: u64 = 256 * 1024 * 1024;

/// A sweep reads the metadata of every entry, which for a full cache costs more than a small
/// project's whole check. So a cache is swept at most this often, and the time of the last
/// sweep is the modification time of a marker file in the directory.
const SWEEP_INTERVAL: Duration = Duration::from_secs(60 * 60);
const SWEEP_MARKER: &str = ".swept";

/// A file left by a process that stopped between writing an entry and renaming it into place.
const ABANDONED_TEMPORARY_AGE: Duration = Duration::from_secs(60 * 60);
use std::sync::OnceLock;

use tsox_base::keys::ENC_VERSION;
use tsox_base::standard_lib::TYPESCRIPT_LIB_VERSION;
use tsox_checker::unit_snapshot::SNAPSHOT_FORMAT;
use xxhash_rust::xxh3::Xxh3;

/// Where checked library files are kept. Implementations must be safe to call from the
/// threads that check units at the same time.
pub trait LibraryUnitCache: Send + Sync {
    /// The bytes stored under `key`, if any.
    fn load(&self, key: u128) -> Option<Vec<u8>>;
    /// Stores `bytes` under `key`. A failure is not an error: the file is checked next time.
    fn store(&self, key: u128, bytes: &[u8]);
    /// Identity of the program that writes and reads entries: a different value means the
    /// checker may behave differently, so no entry of the other value may be read.
    fn fingerprint(&self) -> u128;
    /// Whether project files (not only library declarations) are stored too. A stored result
    /// is used only when every question it asked of the project gets the same answer,
    /// which is what makes it safe to keep past the instance that checked it. Off by default:
    /// a disk cache keeps library files only.
    fn stores_project_units(&self) -> bool {
        false
    }
}

static CACHE: OnceLock<Box<dyn LibraryUnitCache>> = OnceLock::new();

/// Installs the process-wide cache. False if one is installed already.
pub fn install_library_unit_cache(cache: Box<dyn LibraryUnitCache>) -> bool {
    CACHE.set(EmbeddedLibraryUnitCache::over(cache)).is_ok()
}

/// The installed cache, or the checked libraries built into the program when a front end
/// installed none.
pub(super) fn installed() -> Option<&'static dyn LibraryUnitCache> {
    static BUILT_IN: OnceLock<EmbeddedLibraryUnitCache> = OnceLock::new();
    match CACHE.get() {
        Some(cache) => Some(&**cache),
        None if EMBEDDED_UNITS.is_empty() => None,
        None => Some(BUILT_IN.get_or_init(|| EmbeddedLibraryUnitCache {
            inner: Box::new(NoCache),
        })),
    }
}

struct NoCache;

impl LibraryUnitCache for NoCache {
    fn load(&self, _key: u128) -> Option<Vec<u8>> {
        None
    }
    fn store(&self, _key: u128, _bytes: &[u8]) {}
    fn fingerprint(&self) -> u128 {
        SOURCE_FINGERPRINT
    }
}

/// What an entry is stored under: everything about a unit that is not an answer from the rest
/// of the project (those are the probes stored inside the entry and checked on every read).
pub(super) fn key(
    cache: &dyn LibraryUnitCache,
    file_name: &str,
    source: &str,
    module: Option<u128>,
) -> u128 {
    let mut hasher = Xxh3::new();
    hasher.update(&cache.fingerprint().to_le_bytes());
    hasher.update(&SNAPSHOT_FORMAT.to_le_bytes());
    hasher.update(&[ENC_VERSION]);
    // Revision of what an exported object carries: 1 = index signatures travel with it. The
    // checking options are not in the key: each stored variant names the ones it read.
    hasher.update(b"object-shape-rev-1;options-per-variant");
    hasher.update(TYPESCRIPT_LIB_VERSION.as_bytes());
    hasher.update(&module.unwrap_or(0).to_le_bytes());
    // Settings that are not options but change the answer (the flow engine's mode).
    hasher.update(&(file_name.len() as u64).to_le_bytes());
    hasher.update(file_name.as_bytes());
    hasher.update(&(source.len() as u64).to_le_bytes());
    hasher.update(source.as_bytes());
    hasher.digest128()
}

/// One file per key under a directory. The fingerprint is the size and modification time of
/// the running executable, so rebuilding the program starts a new cache.
pub struct DiskLibraryUnitCache {
    dir: PathBuf,
    fingerprint: u128,
    /// A read-only directory of entries made by this same program (see `with_prebuilt`).
    prebuilt: Option<PathBuf>,
}

/// The file in a prebuilt directory that says which program made it.
const IDENTITY_FILE: &str = "identity";

/// What names a program for a prebuilt cache: its size and a hash of every byte. A rebuilt
/// program with the same bytes is the same program; any other is not, however its file looks.
fn executable_content_identity() -> Option<(u64, u128)> {
    let path = std::env::current_exe().ok()?;
    let bytes = fs::read(path).ok()?;
    Some((bytes.len() as u64, xxhash_rust::xxh3::xxh3_128(&bytes)))
}

impl DiskLibraryUnitCache {
    /// A cache in `dir`, which is created if it is missing.
    pub fn new(dir: impl Into<PathBuf>) -> std::io::Result<Self> {
        let dir = dir.into();
        fs::create_dir_all(&dir)?;
        sweep_if_due(&dir, SystemTime::now());
        Ok(Self {
            dir,
            fingerprint: executable_fingerprint(),
            prebuilt: None,
        })
    }

    /// Entries are keyed by the program's content, not its file's time and path, so that a
    /// directory made by one build can be read by the same bytes installed elsewhere. Used to
    /// make a prebuilt directory (`tsox cache-build`).
    pub fn for_prebuilt_build(dir: impl Into<PathBuf>) -> std::io::Result<Self> {
        let dir = dir.into();
        fs::create_dir_all(&dir)?;
        let (_, hash) = executable_content_identity()
            .ok_or_else(|| std::io::Error::other("cannot read the running program"))?;
        Ok(Self {
            dir,
            fingerprint: hash,
            prebuilt: None,
        })
    }

    /// Records in the directory which program made it, once its entries are written.
    pub fn write_identity(&self) -> std::io::Result<()> {
        let (len, hash) = executable_content_identity()
            .ok_or_else(|| std::io::Error::other("cannot read the running program"))?;
        fs::write(self.dir.join(IDENTITY_FILE), format!("{len} {hash:032x}\n"))
    }

    /// Also reads entries from `prebuilt`, which was made by `for_prebuilt_build` and is never
    /// written to here. It is used only if its identity file names this very program (same size
    /// and same content hash); otherwise nothing changes. When it is used, the fingerprint is
    /// the content hash, which is what its entries were keyed with.
    pub fn with_prebuilt(mut self, prebuilt: &Path) -> Self {
        let Ok(text) = fs::read_to_string(prebuilt.join(IDENTITY_FILE)) else {
            return self;
        };
        let mut parts = text.split_whitespace();
        let (Some(len), Some(hash)) = (
            parts.next().and_then(|p| p.parse::<u64>().ok()),
            parts.next().and_then(|p| u128::from_str_radix(p, 16).ok()),
        ) else {
            return self;
        };
        // The size is checked first: a different program usually differs in size, and hashing
        // the program costs a read of all of it.
        let same_size = std::env::current_exe()
            .ok()
            .and_then(|p| fs::metadata(p).ok())
            .is_some_and(|meta| meta.len() == len);
        if same_size && executable_content_identity() == Some((len, hash)) {
            self.fingerprint = hash;
            self.prebuilt = Some(prebuilt.to_path_buf());
        }
        self
    }

    fn path(&self, key: u128) -> PathBuf {
        self.dir.join(format!("{key:032x}.unit"))
    }
}

/// A digest of an entry's bytes, written in front of them. A reader compares it before trusting
/// the entry, so a damaged file that still deserializes is treated as a miss.
fn body_digest(bytes: &[u8]) -> [u8; 8] {
    // FNV-1a, 64 bits: stable across builds and toolchains, unlike the std hasher.
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for &byte in bytes {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash.to_le_bytes()
}

/// The entry with its digest, or None when the digest does not match.
fn verified(bytes: Vec<u8>) -> Option<Vec<u8>> {
    let (digest, body) = bytes.split_first_chunk::<8>()?;
    (*digest == body_digest(body)).then(|| body.to_vec())
}

// Every store gets a name of its own, so two threads storing the same key never share a
// temporary file, even within one process.
static TEMPORARY_SERIAL: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

impl LibraryUnitCache for DiskLibraryUnitCache {
    fn load(&self, key: u128) -> Option<Vec<u8>> {
        fs::read(self.path(key))
            .ok()
            .and_then(verified)
            .or_else(|| {
                let prebuilt = self.prebuilt.as_ref()?;
                fs::read(prebuilt.join(format!("{key:032x}.unit")))
                    .ok()
                    .and_then(verified)
            })
    }

    fn store(&self, key: u128, bytes: &[u8]) {
        // Written beside the final name and renamed into place, so a reader on another
        // thread or in another process sees all of an entry or none of it.
        let path = self.path(key);
        let serial = TEMPORARY_SERIAL.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let temporary = path.with_extension(format!("tmp{}-{serial}", std::process::id()));
        let written = fs::File::create(&temporary).and_then(|mut file| {
            file.write_all(&body_digest(bytes))?;
            file.write_all(bytes)
        });
        if written.is_ok() && fs::rename(&temporary, &path).is_ok() {
            return;
        }
        let _ = fs::remove_file(&temporary);
    }

    fn fingerprint(&self) -> u128 {
        self.fingerprint
    }
}

/// A library cache that keeps its entries in the host's own cache (`Host::cache_get` and
/// `cache_put`): in memory for a test or a browser worker, wherever the host decides otherwise.
/// `fingerprint` names the program that writes entries, as the executable's identity does for
/// the disk cache; a host with no executable passes its build identity.
pub struct HostLibraryUnitCache {
    host: std::sync::Arc<dyn tsox_base::host::Host>,
    fingerprint: u128,
}

impl HostLibraryUnitCache {
    pub fn new(host: std::sync::Arc<dyn tsox_base::host::Host>, fingerprint: u128) -> Self {
        Self { host, fingerprint }
    }
}

impl LibraryUnitCache for HostLibraryUnitCache {
    fn load(&self, key: u128) -> Option<Vec<u8>> {
        self.host
            .cache_get(&format!("library-unit:{key:032x}"))
            .map(|bytes| bytes.to_vec())
    }

    fn store(&self, key: u128, bytes: &[u8]) {
        self.host
            .cache_put(&format!("library-unit:{key:032x}"), bytes.into());
    }

    fn fingerprint(&self) -> u128 {
        self.fingerprint
    }
}

include!(concat!(env!("OUT_DIR"), "/embedded_units.rs"));

/// The checked library files built into the program, in front of another cache. Entries are
/// kept by the program's sources, so the ones built in and the ones `inner` writes agree.
struct EmbeddedLibraryUnitCache {
    inner: Box<dyn LibraryUnitCache>,
}

impl EmbeddedLibraryUnitCache {
    /// `inner` unchanged when this build carries no checked libraries.
    fn over(inner: Box<dyn LibraryUnitCache>) -> Box<dyn LibraryUnitCache> {
        if EMBEDDED_UNITS.is_empty() && std::env::var_os("TSOX_CACHE_SOURCE_KEYED").is_none() {
            return inner;
        }
        Box::new(Self { inner })
    }
}

impl LibraryUnitCache for EmbeddedLibraryUnitCache {
    // What `inner` holds wins: it starts from the built-in entry and adds the variants this
    // machine's options needed.
    fn load(&self, key: u128) -> Option<Vec<u8>> {
        self.inner.load(key).or_else(|| {
            let at = EMBEDDED_UNITS
                .binary_search_by_key(&key, |(k, _)| *k)
                .ok()?;
            // The stored file is the entry behind its digest.
            miniz_oxide::inflate::decompress_to_vec(EMBEDDED_UNITS[at].1)
                .ok()
                .and_then(verified)
        })
    }

    fn store(&self, key: u128, bytes: &[u8]) {
        self.inner.store(key, bytes);
    }

    fn fingerprint(&self) -> u128 {
        SOURCE_FINGERPRINT
    }

    fn stores_project_units(&self) -> bool {
        self.inner.stores_project_units()
    }
}

/// Sweeps `dir` unless it was swept less than `SWEEP_INTERVAL` before `now`.
fn sweep_if_due(dir: &Path, now: SystemTime) {
    let marker = dir.join(SWEEP_MARKER);
    let last = fs::metadata(&marker).and_then(|meta| meta.modified()).ok();
    // A marker dated in the future (the clock was set back) counts as due: better one sweep
    // too many than a cache that is never swept.
    let due = last
        .and_then(|last| now.duration_since(last).ok())
        .is_none_or(|age| age >= SWEEP_INTERVAL);
    if due {
        remove_stale_entries(dir, now, MAX_TOTAL_BYTES);
        let _ = fs::write(&marker, b"");
    }
}

/// Removes from `dir`:
/// - `.unit` files last written more than `MAX_ENTRY_AGE` before `now`,
/// - then, if the rest come to more than `max_total` bytes, the oldest of them until they do not,
/// - and the temporary files of writers that stopped before finishing.
///
/// Failures are ignored: a file that stays only costs disk space, and one removed while another
/// process reads it is a miss for that process and checked again.
fn remove_stale_entries(dir: &Path, now: SystemTime, max_total: u64) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut kept: Vec<(SystemTime, u64, PathBuf)> = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        let extension = path.extension().and_then(|ext| ext.to_str()).unwrap_or("");
        let is_unit = extension == "unit";
        let is_temporary = extension.starts_with("tmp");
        if !is_unit && !is_temporary {
            continue;
        }
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        let written = meta.modified().ok();
        let age = written.and_then(|written| now.duration_since(written).ok());
        let limit = if is_unit {
            MAX_ENTRY_AGE
        } else {
            ABANDONED_TEMPORARY_AGE
        };
        if age.is_some_and(|age| age > limit) {
            let _ = fs::remove_file(&path);
        } else if is_unit {
            kept.push((written.unwrap_or(now), meta.len(), path));
        }
    }
    let mut total: u64 = kept.iter().map(|(_, size, _)| size).sum();
    if total > max_total {
        kept.sort_by_key(|(written, _, _)| *written);
        for (_, size, path) in kept {
            if total <= max_total {
                break;
            }
            if fs::remove_file(&path).is_ok() {
                total -= size;
            }
        }
    }
}

fn executable_fingerprint() -> u128 {
    let mut hasher = Xxh3::new();
    if let Ok(path) = std::env::current_exe()
        && let Ok(meta) = fs::metadata(&path)
    {
        hasher.update(&meta.len().to_le_bytes());
        if let Ok(modified) = meta.modified()
            && let Ok(since) = modified.duration_since(std::time::UNIX_EPOCH)
        {
            hasher.update(&since.as_nanos().to_le_bytes());
        }
        hasher.update(path.as_os_str().as_encoded_bytes());
    } else {
        // No way to identify the program: a value no other run shares, so nothing is reused.
        hasher.update(&std::process::id().to_le_bytes());
        hasher.update(
            &std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
                .to_le_bytes(),
        );
    }
    hasher.digest128()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("tsox-cache-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn a_prebuilt_directory_is_used_only_if_it_names_this_program() {
        let own = scratch("own");
        let prebuilt = scratch("prebuilt");

        // Made by this program: its entries are read, and the fingerprint is the content's.
        let maker = DiskLibraryUnitCache::for_prebuilt_build(&prebuilt).unwrap();
        maker.store(7, b"checked");
        maker.write_identity().unwrap();
        let used = DiskLibraryUnitCache::new(&own)
            .unwrap()
            .with_prebuilt(&prebuilt);
        assert_eq!(used.fingerprint(), maker.fingerprint());
        assert_eq!(used.load(7).as_deref(), Some(&b"checked"[..]));
        // It is read only: a store lands in the user's directory, not the prebuilt one.
        used.store(8, b"own");
        assert!(
            prebuilt
                .join(format!("{:032x}.unit", 8u128))
                .metadata()
                .is_err()
        );

        // Made by another program: ignored, and the fingerprint is unchanged.
        let (len, hash) = executable_content_identity().unwrap();
        fs::write(
            prebuilt.join(IDENTITY_FILE),
            format!("{len} {:032x}", hash ^ 1),
        )
        .unwrap();
        let plain = DiskLibraryUnitCache::new(&own).unwrap();
        let before = plain.fingerprint();
        let refused = DiskLibraryUnitCache::new(&own)
            .unwrap()
            .with_prebuilt(&prebuilt);
        assert_eq!(refused.fingerprint(), before);
        assert!(refused.load(7).is_none());

        // A missing or damaged identity is the same as none.
        fs::write(prebuilt.join(IDENTITY_FILE), "garbage").unwrap();
        assert!(
            DiskLibraryUnitCache::new(&own)
                .unwrap()
                .with_prebuilt(&prebuilt)
                .load(7)
                .is_none()
        );
    }

    // A file of `size` bytes last written `age` before `now`.
    fn entry(dir: &Path, name: &str, size: usize, now: SystemTime, age: Duration) {
        let file = fs::File::create(dir.join(name)).unwrap();
        file.set_len(size as u64).unwrap();
        file.set_modified(now - age).unwrap();
    }

    #[test]
    fn old_entries_are_removed_and_recent_ones_kept() {
        let dir = scratch("evict");
        fs::write(dir.join("a.unit"), b"x").unwrap();
        fs::write(dir.join("keep.txt"), b"x").unwrap();

        remove_stale_entries(&dir, SystemTime::now(), u64::MAX);
        assert!(dir.join("a.unit").exists());

        remove_stale_entries(
            &dir,
            SystemTime::now() + MAX_ENTRY_AGE + Duration::from_secs(60),
            u64::MAX,
        );
        assert!(!dir.join("a.unit").exists());
        assert!(dir.join("keep.txt").exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn over_the_size_limit_the_oldest_entries_go_first() {
        let dir = scratch("cap");
        let now = SystemTime::now();
        entry(&dir, "oldest.unit", 400, now, Duration::from_secs(3000));
        entry(&dir, "middle.unit", 400, now, Duration::from_secs(2000));
        entry(&dir, "newest.unit", 400, now, Duration::from_secs(1000));
        fs::write(dir.join("other.txt"), vec![0u8; 5000]).unwrap();

        // 1200 bytes, limit 900: one has to go, and it is the oldest.
        remove_stale_entries(&dir, now, 900);
        assert!(!dir.join("oldest.unit").exists());
        assert!(dir.join("middle.unit").exists());
        assert!(dir.join("newest.unit").exists());

        // 800 bytes left, limit 500: the next oldest goes, and the newest stays.
        remove_stale_entries(&dir, now, 500);
        assert!(!dir.join("middle.unit").exists());
        assert!(dir.join("newest.unit").exists());

        // Under the limit nothing is touched, and files that are not entries never are.
        remove_stale_entries(&dir, now, 500);
        assert!(dir.join("newest.unit").exists());
        assert!(dir.join("other.txt").exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_temporary_file_is_removed_only_once_it_is_clearly_abandoned() {
        let dir = scratch("tmp");
        let now = SystemTime::now();
        entry(&dir, "fresh.tmp123", 10, now, Duration::from_secs(5));
        entry(
            &dir,
            "abandoned.tmp456",
            10,
            now,
            ABANDONED_TEMPORARY_AGE * 2,
        );
        remove_stale_entries(&dir, now, u64::MAX);
        assert!(
            dir.join("fresh.tmp123").exists(),
            "a writer may still be at it"
        );
        assert!(!dir.join("abandoned.tmp456").exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_sweep_runs_at_most_once_per_interval() {
        let dir = scratch("interval");
        let now = SystemTime::now();
        entry(&dir, "old.unit", 10, now, MAX_ENTRY_AGE * 2);

        // No marker yet: due. The marker is written.
        sweep_if_due(&dir, now);
        assert!(!dir.join("old.unit").exists());
        assert!(dir.join(SWEEP_MARKER).exists());

        // Just swept: an old entry added now is left until the interval has passed.
        entry(&dir, "old2.unit", 10, now, MAX_ENTRY_AGE * 2);
        sweep_if_due(&dir, now + Duration::from_secs(60));
        assert!(
            dir.join("old2.unit").exists(),
            "swept a minute ago, so not again"
        );
        sweep_if_due(&dir, now + SWEEP_INTERVAL + Duration::from_secs(60));
        assert!(!dir.join("old2.unit").exists());

        // A marker dated in the future is treated as due.
        entry(&dir, "old3.unit", 10, now, MAX_ENTRY_AGE * 2);
        let marker = fs::File::options()
            .write(true)
            .open(dir.join(SWEEP_MARKER))
            .unwrap();
        marker
            .set_modified(now + Duration::from_secs(86_400))
            .unwrap();
        sweep_if_due(&dir, now);
        assert!(!dir.join("old3.unit").exists());
        let _ = fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod host_cache_tests {
    use super::*;
    use tsox_base::host::MemoryHost;

    #[test]
    fn entries_round_trip_through_the_host_and_keys_are_separate() {
        let cache = HostLibraryUnitCache::new(std::sync::Arc::new(MemoryHost::new()), 7);
        assert!(cache.load(1).is_none());
        cache.store(1, b"one");
        cache.store(2, b"two");
        assert_eq!(cache.load(1).as_deref(), Some(&b"one"[..]));
        assert_eq!(cache.load(2).as_deref(), Some(&b"two"[..]));
        assert_eq!(cache.fingerprint(), 7);
    }
}
