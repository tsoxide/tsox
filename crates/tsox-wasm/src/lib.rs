use wasm_bindgen::prelude::*;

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
    fn rename(&mut self, from: &str, to: &str) {
        if let Some(rest) = self.text.strip_prefix(from) {
            self.text = format!("{to}{rest}");
        }
        if self.file_name == from {
            self.file_name = to.to_string();
        }
    }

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

#[wasm_bindgen(start)]
pub fn init_panic_hook() {
    console_error_panic_hook::set_once();
}

// The compiler options a browser caller of `checkSource` may set, with tsconfig's names. They are
// handed to the project as a `compilerOptions` object, so they mean what they mean there. A key
// that is not one of these is an error, so a typo does not silently check under other options.
const OPTION_NAMES: &[&str] = &[
    "strict",
    "noImplicitAny",
    "strictNullChecks",
    "strictFunctionTypes",
    "strictBindCallApply",
    "strictPropertyInitialization",
    "useUnknownInCatchVariables",
    "noUncheckedIndexedAccess",
    "exactOptionalPropertyTypes",
    "noImplicitOverride",
    "noImplicitReturns",
    "noFallthroughCasesInSwitch",
    "noPropertyAccessFromIndexSignature",
    "experimentalDecorators",
];

fn check_option_names(map: &std::collections::BTreeMap<String, bool>) -> Result<(), String> {
    match map.keys().find(|key| !OPTION_NAMES.contains(&key.as_str())) {
        Some(unknown) => Err(format!(
            "unknown compiler option `{unknown}`; known options: {}",
            OPTION_NAMES.join(", ")
        )),
        None => Ok(()),
    }
}

#[wasm_bindgen]
pub struct TsoxChecker {
    single: std::cell::RefCell<project::SingleFile>,
}

#[wasm_bindgen]
impl TsoxChecker {
    // `new TsoxChecker()` keeps the historical default options. `new TsoxChecker({ strict: true,
    // ... })` checks under the given compiler options, as tsconfig would set them.
    #[wasm_bindgen(constructor)]
    pub fn new(options: JsValue) -> Result<TsoxChecker, JsValue> {
        let map = if options.is_undefined() || options.is_null() {
            None
        } else {
            // Every value must be a boolean, so the map is read as one; a key outside the known
            // set is refused by `check_option_names`.
            let map: std::collections::BTreeMap<String, bool> =
                serde_wasm_bindgen::from_value(options).map_err(|e| {
                    JsValue::from_str(&format!(
                        "invalid compiler options (an object of booleans): {e}"
                    ))
                })?;
            check_option_names(&map)
                .map_err(|e| JsValue::from_str(&format!("invalid compiler options: {e}")))?;
            Some(map)
        };
        Ok(Self {
            single: std::cell::RefCell::new(project::SingleFile::new(map.as_ref())),
        })
    }

    #[wasm_bindgen(js_name = checkSource)]
    pub fn check_source(&self, source: &str, file_name: &str) -> Result<JsValue, JsValue> {
        let list = self
            .single
            .borrow_mut()
            .check(source, file_name)
            .map_err(|e| JsValue::from_str(&e))?;
        serde_wasm_bindgen::to_value(&list).map_err(|e| JsValue::from_str(&e.to_string()))
    }
}

impl Default for TsoxChecker {
    fn default() -> Self {
        Self {
            single: std::cell::RefCell::new(project::SingleFile::new(None)),
        }
    }
}

// A project of files held in memory, checked incrementally. `files` maps absolute paths to text;
// `options` may hold `root` (default `/project`), `tsconfig` (the path of a config file in
// `files`) and `compilerOptions` (an object, tsconfig's names and values). With no `tsconfig`,
// one is made from `compilerOptions`. `availableMemory` (bytes) bounds the reported memory
// budget (`stats().budget_bytes`).
//
// The first `diagnostics` call opens the project and checks what it needs. `setFile` and
// `removeFile` record a change and do no work; the next `diagnostics` call applies the batch,
// rechecks only the units the change reaches, and rebuilds the graph only when a file is added
// or removed. With `cold: true` a change drops everything, and the next call checks from nothing.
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
];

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
        let mut compiler_options = "{}".to_string();
        let mut cold = false;
        let mut available_memory = None;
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
            let value = get("compilerOptions")?;
            if !value.is_undefined() && !value.is_null() {
                compiler_options = js_sys::JSON::stringify(&value)
                    .map_err(|_| JsValue::from_str("`compilerOptions` must be JSON-serializable"))?
                    .into();
            }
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
        serde_wasm_bindgen::to_value(&self.engine.stats())
            .map_err(|e| JsValue::from_str(&e.to_string()))
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn an_unknown_key_is_refused_and_a_known_one_is_read() {
        let mut map = std::collections::BTreeMap::new();
        map.insert("strcit".to_string(), true);
        let error = super::check_option_names(&map).expect_err("a typo is refused");
        assert!(error.contains("strcit") && error.contains("noUncheckedIndexedAccess"));

        map.clear();
        map.insert("noUncheckedIndexedAccess".to_string(), true);
        assert!(super::check_option_names(&map).is_ok());
    }

    #[test]
    fn a_diagnostic_carries_its_codes_and_the_command_line_text() {
        let checker = tsox::TypeChecker::new();
        let source = "let y: string = 1;\n";
        let result = checker.check_source(source, "a.ts").unwrap();
        let line_index = tsox::LineIndex::new(source);
        let diagnostic = result
            .diagnostics
            .iter()
            .find(|d| d.message.contains("not assignable"))
            .expect("the assignment is an error");
        let wasm = super::WasmDiagnostic::from_diagnostic(diagnostic, &line_index, source);
        assert!(wasm.code.starts_with("TSR"), "{}", wasm.code);
        assert_eq!(wasm.tsc_code.as_deref(), Some("TS2322"));
        assert_eq!(
            wasm.text,
            "a.ts:1:5: error: TS2322 Type 'number' is not assignable to type 'string'."
        );
    }
}
