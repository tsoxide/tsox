use wasm_bindgen::JsCast;
use wasm_bindgen::prelude::*;

mod library_cache;
mod project;

use tsox::{Diagnostic, LineIndex, Severity};

// Positions here are converted with line_col_utf16, not the utf8 variant used for
// CLI output, since this struct is serialized to JavaScript, and JS strings (and
// the LSP position spec editors expect) are UTF-16 code units, not Rust's own
// Unicode scalar value count.
#[derive(Debug, serde::Serialize)]
pub struct WasmDiagnostic {
    severity: Severity,
    message: String,
    // The file the diagnostic is in, as the project keys it (an absolute path).
    file_name: String,
    start_line: u32,
    start_column: u32,
    end_line: u32,
    end_column: u32,
    // tsox's own code (`TSR1002`), always present.
    code: String,
    // The tsc code the diagnostic maps to (`TS2345`), when there is one. A "not yet checked"
    // marker has none.
    tsc_code: Option<String>,
    // The line the command line prints for this diagnostic, with the tsc code where there is
    // one: `file:line:column: error: TS2322 message`. Columns here count UTF-8 bytes, as the
    // command line does; the numeric fields above count UTF-16 units, as editors do.
    text: String,
}

impl WasmDiagnostic {
    #[cfg(test)]
    fn message(&self) -> &str {
        &self.message
    }

    // One diagnostic as a JSON array: severity, start line and column, end line and column, text.
    #[cfg(test)]
    fn json_row(&self) -> String {
        format!(
            "[{:?},{},{},{},{},{:?}]",
            format!("{:?}", self.severity),
            self.start_line,
            self.start_column,
            self.end_line,
            self.end_column,
            self.message
        )
    }

    fn from_diagnostic(diagnostic: &Diagnostic, line_index: &LineIndex, source: &str) -> Self {
        let (start_line, start_column) = line_index.line_col_utf16(diagnostic.start, source);
        let (end_line, end_column) = line_index.line_col_utf16(diagnostic.end, source);
        Self {
            severity: diagnostic.severity,
            message: diagnostic.message.clone(),
            file_name: diagnostic.file_name.clone(),
            start_line,
            start_column,
            end_line,
            end_column,
            code: diagnostic.code.to_string(),
            tsc_code: diagnostic.code.tsc_str(),
            text: diagnostic.format_with_code(line_index, source, true),
        }
    }
}

// The module's linear memory, in bytes. Linear memory never shrinks, so this is also its peak.
fn wasm_memory_bytes() -> f64 {
    let memory: js_sys::WebAssembly::Memory = wasm_bindgen::memory().unchecked_into();
    let buffer: js_sys::ArrayBuffer = memory.buffer().unchecked_into();
    buffer.byte_length() as f64
}

#[wasm_bindgen(start)]
pub fn init_panic_hook() {
    console_error_panic_hook::set_once();
}

// A project of files held in memory, checked incrementally. `files` maps absolute paths to text;
// `options` may hold `root` (default `/project`), `tsconfig` (the path of a config file in
// `files`), `compilerOptions` (an object, tsconfig's names and values), `cold` and
// `availableMemory` (bytes, which bounds the reported memory budget in `stats()`). With no
// `tsconfig`, one is made from `compilerOptions`.
//
// The first `diagnostics` call opens the project and checks what it needs. `setFile` and
// `removeFile` write the file map and do no work; the next `diagnostics` call refreshes the
// project from it and rechecks only the units the change reaches. With `cold: true` a change
// drops everything, and the next call checks from nothing.
//
// After any call throws a `RuntimeError` or a `RangeError` (the host's stack ran out), discard
// the module instance: a trap leaves its stack unusable.
#[wasm_bindgen]
pub struct TsoxProject {
    engine: project::Engine,
}

const PROJECT_OPTION_NAMES: &[&str] = &[
    "root",
    "tsconfig",
    "compilerOptions",
    "cold",
    "availableMemory",
    "libraryCache",
];

// The build id this module was built with (see scripts/build-wasm.sh). A build without one says so.
const UNVERSIONED: &str = "unversioned";

/// The build this module was made from: the commit and the content of the checker sources.
/// `unversioned` when it was built without `scripts/build-wasm.sh`.
#[wasm_bindgen(js_name = buildId)]
pub fn build_id() -> String {
    option_env!("TSOX_WASM_BUILD_ID")
        .filter(|id| !id.is_empty())
        .unwrap_or(UNVERSIONED)
        .to_string()
}

/// The files this module instance checked since the last call, as `[key, bytes]` pairs.
/// The host keeps them and passes them back in `libraryCache.entries` of a later instance.
#[wasm_bindgen(js_name = takeLibraryEntries)]
pub fn take_library_entries() -> JsValue {
    let out = js_sys::Array::new();
    for (key, bytes) in library_cache::take() {
        let pair = js_sys::Array::of2(
            &JsValue::from_str(&format!("{key:032x}")),
            &js_sys::Uint8Array::from(bytes.as_slice()),
        );
        out.push(&pair);
    }
    out.into()
}

// `libraryCache`: `{ fingerprint?, entries? }`. The fingerprint names the build whose entries these
// are; with none, the build id is used, and a build without one must be given a fingerprint.
// The checked library units a host keeps: each key with the bytes stored under it.
type LibraryEntries = Vec<(u128, Vec<u8>)>;

fn parse_library_cache(value: &JsValue) -> Result<(u128, LibraryEntries), JsValue> {
    let object: &js_sys::Object = value
        .dyn_ref()
        .ok_or_else(|| JsValue::from_str("`libraryCache` must be an object"))?;
    for key in js_sys::Object::keys(object).iter() {
        let key = key.as_string().unwrap_or_default();
        if key != "fingerprint" && key != "entries" {
            return Err(JsValue::from_str(&format!(
                "unknown libraryCache option `{key}`; known options: fingerprint, entries"
            )));
        }
    }
    let given = js_sys::Reflect::get(value, &JsValue::from_str("fingerprint"))?;
    let text = if given.is_undefined() || given.is_null() {
        let build = build_id();
        if build == UNVERSIONED {
            return Err(JsValue::from_str(
                "`libraryCache` needs a fingerprint: this build has no build id (build with \
                 scripts/build-wasm.sh, or pass `libraryCache.fingerprint`)",
            ));
        }
        build
    } else {
        given
            .as_string()
            .ok_or_else(|| JsValue::from_str("`libraryCache.fingerprint` must be a string"))?
    };
    let mut entries = Vec::new();
    let given_entries = js_sys::Reflect::get(value, &JsValue::from_str("entries"))?;
    if !given_entries.is_undefined() && !given_entries.is_null() {
        let array: js_sys::Array = given_entries
            .dyn_into()
            .map_err(|_| JsValue::from_str("`libraryCache.entries` must be an array"))?;
        for item in array.iter() {
            let pair: js_sys::Array = item
                .dyn_into()
                .map_err(|_| JsValue::from_str("each entry must be a [key, bytes] pair"))?;
            let key = pair
                .get(0)
                .as_string()
                .ok_or_else(|| JsValue::from_str("an entry's key must be a hex string"))?;
            let key = u128::from_str_radix(&key, 16)
                .map_err(|_| JsValue::from_str("an entry's key must be a hex string"))?;
            let bytes: js_sys::Uint8Array = pair
                .get(1)
                .dyn_into()
                .map_err(|_| JsValue::from_str("an entry's bytes must be a Uint8Array"))?;
            entries.push((key, bytes.to_vec()));
        }
    }
    Ok((library_cache::fingerprint_of(&text), entries))
}

#[wasm_bindgen]
impl TsoxProject {
    #[wasm_bindgen(constructor)]
    pub fn new(files: JsValue, options: JsValue) -> Result<TsoxProject, JsValue> {
        let files: std::collections::BTreeMap<String, String> =
            serde_wasm_bindgen::from_value(files).map_err(|e| {
                JsValue::from_str(&format!("`files` must be an object of path to text: {e}"))
            })?;
        let mut root = "/project".to_string();
        let mut tsconfig: Option<String> = None;
        let mut compiler_options = project::DEFAULT_COMPILER_OPTIONS.to_string();
        let mut cold = false;
        let mut available_memory = None;
        let mut library = None;
        if !options.is_undefined() && !options.is_null() {
            let object: &js_sys::Object = options
                .dyn_ref()
                .ok_or_else(|| JsValue::from_str("`options` must be an object"))?;
            for key in js_sys::Object::keys(object).iter() {
                let key = key.as_string().unwrap_or_default();
                if !PROJECT_OPTION_NAMES.contains(&key.as_str()) {
                    return Err(JsValue::from_str(&format!(
                        "unknown project option `{key}`; known options: {}",
                        PROJECT_OPTION_NAMES.join(", ")
                    )));
                }
            }
            let get = |name: &str| js_sys::Reflect::get(&options, &JsValue::from_str(name));
            let text = |name: &str| -> Result<Option<String>, JsValue> {
                let value = get(name)?;
                if value.is_undefined() || value.is_null() {
                    return Ok(None);
                }
                value
                    .as_string()
                    .map(Some)
                    .ok_or_else(|| JsValue::from_str(&format!("`{name}` must be a string")))
            };
            if let Some(value) = text("root")? {
                root = value;
            }
            tsconfig = text("tsconfig")?;
            let value = get("cold")?;
            if !value.is_undefined() && !value.is_null() {
                cold = value
                    .as_bool()
                    .ok_or_else(|| JsValue::from_str("`cold` must be true or false"))?;
            }
            let value = get("availableMemory")?;
            if !value.is_undefined() && !value.is_null() {
                let bytes = value.as_f64().filter(|n| n.is_finite() && *n >= 0.0);
                available_memory = Some(bytes.ok_or_else(|| {
                    JsValue::from_str("`availableMemory` must be a number of bytes")
                })? as u64);
            }
            let value = get("libraryCache")?;
            if !value.is_undefined() && !value.is_null() {
                library = Some(parse_library_cache(&value)?);
            }
            let value = get("compilerOptions")?;
            if !value.is_undefined() && !value.is_null() {
                compiler_options = js_sys::JSON::stringify(&value)
                    .map_err(|_| JsValue::from_str("`compilerOptions` must be JSON-serializable"))?
                    .into();
            }
        }
        if let Some((fingerprint, entries)) = library {
            library_cache::install(fingerprint).map_err(|e| JsValue::from_str(&e))?;
            library_cache::restore(entries);
        }
        let mut engine =
            project::Engine::new(files, &root, tsconfig.as_deref(), &compiler_options, cold)
                .map_err(|e| JsValue::from_str(&e))?;
        if let Some(bytes) = available_memory {
            engine.set_available_memory(bytes);
        }
        Ok(Self { engine })
    }

    #[wasm_bindgen(js_name = setFile)]
    pub fn set_file(&mut self, path: &str, text: &str) {
        self.engine.set_file(path, text.to_string());
    }

    #[wasm_bindgen(js_name = removeFile)]
    pub fn remove_file(&mut self, path: &str) {
        self.engine.remove_file(path);
    }

    pub fn diagnostics(&mut self, path: &str) -> Result<JsValue, JsValue> {
        let list = self
            .engine
            .diagnostics(path)
            .map_err(|e| JsValue::from_str(&e))?;
        serde_wasm_bindgen::to_value(&list).map_err(|e| JsValue::from_str(&e.to_string()))
    }

    pub fn stats(&self) -> Result<JsValue, JsValue> {
        let stats = serde_wasm_bindgen::to_value(&self.engine.stats())
            .map_err(|e| JsValue::from_str(&e.to_string()))?;
        js_sys::Reflect::set(
            &stats,
            &JsValue::from_str("wasm_memory_bytes"),
            &JsValue::from_f64(wasm_memory_bytes()),
        )?;
        Ok(stats)
    }
}

// A counting allocator for the native test binary: the live heap and its peak, so a phase's memory
// can be read apart from the rest. Only the profiling test reads it, run on its own.
#[cfg(test)]
pub mod counting_alloc {
    use std::alloc::{GlobalAlloc, Layout, System};
    use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

    pub static LIVE: AtomicUsize = AtomicUsize::new(0);
    pub static PEAK: AtomicUsize = AtomicUsize::new(0);

    pub struct Counting;

    unsafe impl GlobalAlloc for Counting {
        unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
            let ptr = unsafe { System.alloc(layout) };
            if !ptr.is_null() {
                let live = LIVE.fetch_add(layout.size(), Relaxed) + layout.size();
                PEAK.fetch_max(live, Relaxed);
            }
            ptr
        }
        unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
            unsafe { System.dealloc(ptr, layout) };
            LIVE.fetch_sub(layout.size(), Relaxed);
        }
        unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
            let new = unsafe { System.realloc(ptr, layout, new_size) };
            if !new.is_null() {
                if new_size >= layout.size() {
                    let live = LIVE.fetch_add(new_size - layout.size(), Relaxed)
                        + (new_size - layout.size());
                    PEAK.fetch_max(live, Relaxed);
                } else {
                    LIVE.fetch_sub(layout.size() - new_size, Relaxed);
                }
            }
            new
        }
    }

    #[global_allocator]
    static GLOBAL: Counting = Counting;

    /// Starts a phase: the peak is measured from the live heap at this point.
    pub fn begin() -> usize {
        let live = LIVE.load(Relaxed);
        PEAK.store(live, Relaxed);
        live
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    #[test]
    fn a_diagnostic_carries_its_codes_and_the_command_line_text() {
        let source = "let y: string = 1;\n";
        let mut engine = super::project::Engine::new(
            BTreeMap::from([("/project/a.ts".to_string(), source.to_string())]),
            "/project",
            None,
            "{}",
            false,
        )
        .unwrap();
        let list = engine.diagnostics("/project/a.ts").unwrap();
        let wasm = list
            .iter()
            .find(|d| d.message().contains("not assignable"))
            .expect("the assignment is an error");
        assert!(wasm.code.starts_with("TSR"), "{}", wasm.code);
        assert_eq!(wasm.tsc_code.as_deref(), Some("TS2322"));
        assert_eq!(wasm.file_name, "/project/a.ts");
        assert_eq!(
            wasm.text,
            "/project/a.ts:1:5: error: TS2322 Type 'number' is not assignable to type 'string'."
        );
    }
}
