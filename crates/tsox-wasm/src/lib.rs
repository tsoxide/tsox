use wasm_bindgen::prelude::*;

mod project;

use tsox::{CheckOptions, Diagnostic, LineIndex, Severity, TypeChecker as CoreChecker};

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

// The compiler options a browser caller may set, with tsconfig's names. Each field is optional,
// and an unset one follows what tsconfig does: a `strict` flag turns on the strict family unless
// that family member is set explicitly, and the flags that `strict` does not imply stay off
// unless set. A key that is not one of these, or a value that is not a boolean, is an error, so a
// typo does not silently check under other options.
#[derive(Default)]
pub struct WasmCompilerOptions {
    strict: Option<bool>,
    no_implicit_any: Option<bool>,
    strict_null_checks: Option<bool>,
    strict_function_types: Option<bool>,
    strict_bind_call_apply: Option<bool>,
    strict_property_initialization: Option<bool>,
    use_unknown_in_catch_variables: Option<bool>,
    no_unchecked_indexed_access: Option<bool>,
    exact_optional_property_types: Option<bool>,
    no_implicit_override: Option<bool>,
    no_implicit_returns: Option<bool>,
    no_fallthrough_cases_in_switch: Option<bool>,
    no_property_access_from_index_signature: Option<bool>,
    experimental_decorators: Option<bool>,
}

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

impl WasmCompilerOptions {
    fn from_map(map: &std::collections::BTreeMap<String, bool>) -> Result<Self, String> {
        if let Some(unknown) = map.keys().find(|key| !OPTION_NAMES.contains(&key.as_str())) {
            return Err(format!(
                "unknown compiler option `{unknown}`; known options: {}",
                OPTION_NAMES.join(", ")
            ));
        }
        let get = |name: &str| map.get(name).copied();
        Ok(Self {
            strict: get("strict"),
            no_implicit_any: get("noImplicitAny"),
            strict_null_checks: get("strictNullChecks"),
            strict_function_types: get("strictFunctionTypes"),
            strict_bind_call_apply: get("strictBindCallApply"),
            strict_property_initialization: get("strictPropertyInitialization"),
            use_unknown_in_catch_variables: get("useUnknownInCatchVariables"),
            no_unchecked_indexed_access: get("noUncheckedIndexedAccess"),
            exact_optional_property_types: get("exactOptionalPropertyTypes"),
            no_implicit_override: get("noImplicitOverride"),
            no_implicit_returns: get("noImplicitReturns"),
            no_fallthrough_cases_in_switch: get("noFallthroughCasesInSwitch"),
            no_property_access_from_index_signature: get("noPropertyAccessFromIndexSignature"),
            experimental_decorators: get("experimentalDecorators"),
        })
    }

    fn to_check_options(&self) -> CheckOptions {
        let strict = self.strict.unwrap_or(false);
        let family = |set: Option<bool>| set.unwrap_or(strict);
        CheckOptions {
            strict,
            no_implicit_any: family(self.no_implicit_any),
            no_implicit_this: strict,
            strict_null_checks: family(self.strict_null_checks),
            strict_function_types: family(self.strict_function_types),
            strict_bind_call_apply: family(self.strict_bind_call_apply),
            strict_property_initialization: family(self.strict_property_initialization),
            always_strict: strict,
            strict_builtin_iterator_return: strict,
            use_unknown_in_catch_variables: family(self.use_unknown_in_catch_variables),
            no_unchecked_indexed_access: self.no_unchecked_indexed_access.unwrap_or(false),
            exact_optional_property_types: self.exact_optional_property_types.unwrap_or(false),
            no_implicit_override: self.no_implicit_override.unwrap_or(false),
            no_implicit_returns: self.no_implicit_returns.unwrap_or(false),
            no_fallthrough_cases_in_switch: self.no_fallthrough_cases_in_switch.unwrap_or(false),
            no_property_access_from_index_signature: self
                .no_property_access_from_index_signature
                .unwrap_or(false),
            experimental_decorators: self.experimental_decorators.unwrap_or(false),
            ..CheckOptions::typescript_defaults()
        }
    }
}

#[wasm_bindgen]
pub struct TsoxChecker {
    inner: CoreChecker,
    // `None` keeps the historical default options, so existing callers see no change.
    options: Option<CheckOptions>,
}

#[wasm_bindgen]
impl TsoxChecker {
    // `new TsoxChecker()` keeps the historical default options. `new TsoxChecker({ strict: true,
    // ... })` checks under the given compiler options, as tsconfig would set them.
    #[wasm_bindgen(constructor)]
    pub fn new(options: JsValue) -> Result<TsoxChecker, JsValue> {
        let options = if options.is_undefined() || options.is_null() {
            None
        } else {
            // Every value must be a boolean, so the map is read as one; a key outside the known
            // set is refused by `from_map`.
            let map: std::collections::BTreeMap<String, bool> =
                serde_wasm_bindgen::from_value(options).map_err(|e| {
                    JsValue::from_str(&format!(
                        "invalid compiler options (an object of booleans): {e}"
                    ))
                })?;
            let parsed = WasmCompilerOptions::from_map(&map)
                .map_err(|e| JsValue::from_str(&format!("invalid compiler options: {e}")))?;
            Some(parsed.to_check_options())
        };
        Ok(Self {
            inner: CoreChecker::new(),
            options,
        })
    }

    #[wasm_bindgen(js_name = checkSource)]
    pub fn check_source(&self, source: &str, file_name: &str) -> Result<JsValue, JsValue> {
        let result = match self.options {
            Some(options) => self
                .inner
                .check_source_with_options(source, file_name, options),
            None => self.inner.check_source(source, file_name),
        }
        .map_err(|e| JsValue::from_str(&e.to_string()))?;

        let line_index = LineIndex::new(source);
        let wasm_diagnostics: Vec<WasmDiagnostic> = result
            .diagnostics
            .iter()
            .map(|diagnostic| WasmDiagnostic::from_diagnostic(diagnostic, &line_index, source))
            .collect();

        serde_wasm_bindgen::to_value(&wasm_diagnostics)
            .map_err(|e| JsValue::from_str(&e.to_string()))
    }
}

impl Default for TsoxChecker {
    fn default() -> Self {
        Self {
            inner: CoreChecker::new(),
            options: None,
        }
    }
}

// A project of files held in memory, checked incrementally. `files` maps absolute paths to text;
// `options` may hold `root` (default `/project`), `tsconfig` (the path of a config file in
// `files`) and `compilerOptions` (an object, tsconfig's names and values). With no `tsconfig`,
// one is made from `compilerOptions`.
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

const PROJECT_OPTION_NAMES: &[&str] = &["root", "tsconfig", "compilerOptions", "cold"];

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
            let value = get("compilerOptions")?;
            if !value.is_undefined() && !value.is_null() {
                compiler_options = js_sys::JSON::stringify(&value)
                    .map_err(|_| JsValue::from_str("`compilerOptions` must be JSON-serializable"))?
                    .into();
            }
        }
        let engine =
            project::Engine::new(files, &root, tsconfig.as_deref(), &compiler_options, cold)
                .map_err(|e| JsValue::from_str(&e))?;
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
    use super::WasmCompilerOptions;

    // These run natively: they touch only the option mapping, not the JavaScript boundary.
    #[test]
    fn strict_turns_on_the_family_and_explicit_flags_win() {
        let options = WasmCompilerOptions {
            strict: Some(true),
            strict_null_checks: Some(false),
            ..Default::default()
        }
        .to_check_options();
        assert!(options.strict && options.no_implicit_any);
        assert!(!options.strict_null_checks);
        assert!(!options.no_unchecked_indexed_access);
    }

    #[test]
    fn an_unknown_key_is_refused_and_a_known_one_is_read() {
        let mut map = std::collections::BTreeMap::new();
        map.insert("strcit".to_string(), true);
        let error = WasmCompilerOptions::from_map(&map)
            .err()
            .expect("a typo is refused");
        assert!(error.contains("strcit") && error.contains("noUncheckedIndexedAccess"));

        map.clear();
        map.insert("noUncheckedIndexedAccess".to_string(), true);
        let options = WasmCompilerOptions::from_map(&map)
            .unwrap()
            .to_check_options();
        assert!(options.no_unchecked_indexed_access);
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

    #[test]
    fn unset_options_follow_typescript_defaults() {
        let options = WasmCompilerOptions::default().to_check_options();
        assert!(!options.strict && !options.no_implicit_any);
        assert!(!options.no_unchecked_indexed_access);
    }
}
