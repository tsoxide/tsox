// The checker's library unit cache, held by this module instance.
//
// A bundled library file the checker has checked is stored as arena-free bytes under a key that
// includes the fingerprint the host gives, so an entry made by another build is never read. The
// host takes new entries out with `takeLibraryEntries` and passes them back in the `libraryCache`
// option of a later instance; that is how a checked library outlives the instance that checked it.
// Nothing here reaches the host's storage. A key is only ever looked up in the store of the
// instance that holds it.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};

#[derive(Default)]
struct Store {
    entries: BTreeMap<u128, Vec<u8>>,
    // The keys stored here since the host last took them.
    fresh: BTreeSet<u128>,
}

fn lock(store: &Mutex<Store>) -> MutexGuard<'_, Store> {
    store.lock().unwrap_or_else(|e| e.into_inner())
}

struct WasmLibraryCache {
    fingerprint: u128,
    store: Arc<Mutex<Store>>,
}

impl tsox::LibraryUnitCache for WasmLibraryCache {
    fn load(&self, key: u128) -> Option<Vec<u8>> {
        lock(&self.store).entries.get(&key).cloned()
    }

    fn store(&self, key: u128, bytes: &[u8]) {
        let mut store = lock(&self.store);
        store.entries.insert(key, bytes.to_vec());
        store.fresh.insert(key);
    }

    fn fingerprint(&self) -> u128 {
        self.fingerprint
    }

    // A host that keeps entries across instances keeps the project's own units too: each one is
    // used only when its recorded answers hold (see `UnitSnapshot`).
    fn stores_project_units(&self) -> bool {
        true
    }
}

static FINGERPRINT: OnceLock<u128> = OnceLock::new();
static STORE: OnceLock<Arc<Mutex<Store>>> = OnceLock::new();

const OTHER_BUILD: &str = "this module instance caches library units for another build; \
create a new instance to use this one";

/// The fingerprint a host's text names: a stable digest of it.
pub fn fingerprint_of(text: &str) -> u128 {
    xxhash_rust::xxh3::xxh3_128(text.as_bytes())
}

/// Installs the cache for `fingerprint`, once per instance. A second install with another
/// fingerprint is refused, since the checker keeps one cache per process.
pub fn install(fingerprint: u128) -> Result<(), String> {
    if let Some(held) = FINGERPRINT.get() {
        return if *held == fingerprint {
            Ok(())
        } else {
            Err(OTHER_BUILD.to_string())
        };
    }
    let store = Arc::new(Mutex::new(Store::default()));
    let installed = tsox::install_library_unit_cache(Box::new(WasmLibraryCache {
        fingerprint,
        store: store.clone(),
    }));
    if !installed {
        return Err("a library cache is already installed in this module instance".to_string());
    }
    let _ = STORE.set(store);
    let _ = FINGERPRINT.set(fingerprint);
    Ok(())
}

/// Puts entries the host kept back into the installed store. They are not "fresh". The host
/// keeps them.
pub fn restore(entries: Vec<(u128, Vec<u8>)>) {
    if let Some(store) = STORE.get() {
        let mut store = lock(store);
        for (key, bytes) in entries {
            store.entries.entry(key).or_insert(bytes);
        }
    }
}

/// The entries stored since the last call, which the host should keep.
pub fn take() -> Vec<(u128, Vec<u8>)> {
    let Some(store) = STORE.get() else {
        return Vec::new();
    };
    let mut store = lock(store);
    let fresh = std::mem::take(&mut store.fresh);
    fresh
        .into_iter()
        .filter_map(|key| store.entries.get(&key).map(|bytes| (key, bytes.clone())))
        .collect()
}
