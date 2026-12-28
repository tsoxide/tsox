use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use oxc_resolver::{
    FileMetadata, FileSystem, FileSystemOs, ResolveError as OxcResolveError, ResolveOptions,
    ResolverGeneric, TsconfigDiscovery, TsconfigOptions, TsconfigReferences,
};
use tsox_base::host::Host;

// The file system a resolver reads. `Os` is the native default, unchanged. `Host` routes every
// read through `tsox_base::host::Host`, so a browser or a test resolves from memory. The two
// differ in one place: `Os` reports symbolic links, `Host` has none (a host that has links
// answers the native way through `Os`, which is what `FsHost` uses).
pub enum ResolverFs {
    Os(FileSystemOs),
    Host(Arc<dyn Host>),
}

// What a host can tell about a path: a file, a directory, or nothing.
fn host_metadata(host: &dyn Host, path: &Path) -> io::Result<FileMetadata> {
    if host.is_file(path) {
        Ok(FileMetadata::new(true, false, false))
    } else if host.is_dir(path) {
        Ok(FileMetadata::new(false, true, false))
    } else {
        Err(io::Error::from(io::ErrorKind::NotFound))
    }
}

impl FileSystem for ResolverFs {
    fn new() -> Self {
        ResolverFs::Os(FileSystemOs::new())
    }

    fn read(&self, path: &Path) -> io::Result<Vec<u8>> {
        match self {
            ResolverFs::Os(fs) => fs.read(path),
            ResolverFs::Host(host) => host.read_to_string(path).map(String::into_bytes),
        }
    }

    fn read_to_string(&self, path: &Path) -> io::Result<String> {
        match self {
            ResolverFs::Os(fs) => fs.read_to_string(path),
            ResolverFs::Host(host) => host.read_to_string(path),
        }
    }

    fn metadata(&self, path: &Path) -> io::Result<FileMetadata> {
        match self {
            ResolverFs::Os(fs) => fs.metadata(path),
            ResolverFs::Host(host) => host_metadata(&**host, path),
        }
    }

    fn symlink_metadata(&self, path: &Path) -> io::Result<FileMetadata> {
        match self {
            ResolverFs::Os(fs) => fs.symlink_metadata(path),
            ResolverFs::Host(host) => host_metadata(&**host, path),
        }
    }

    fn read_link(&self, path: &Path) -> Result<PathBuf, OxcResolveError> {
        match self {
            ResolverFs::Os(fs) => fs.read_link(path),
            ResolverFs::Host(_) => Err(OxcResolveError::from(io::Error::new(
                io::ErrorKind::NotFound,
                format!("{}: a host has no symbolic links", path.display()),
            ))),
        }
    }

    fn canonicalize(&self, path: &Path) -> io::Result<PathBuf> {
        match self {
            ResolverFs::Os(fs) => fs.canonicalize(path),
            ResolverFs::Host(host) => Ok(host.real_path(path)),
        }
    }
}

type Resolver = ResolverGeneric<ResolverFs>;

// One oxc resolver over `fs`, with the options for `mode` and, when a tsconfig is given, the
// `paths`/`baseUrl`/`extends` it sets.
fn build_resolver(mode: ResolveMode, tsconfig: Option<&Path>, fs: ResolverFs) -> Resolver {
    let mut options = options(mode);
    if let Some(config_file) = tsconfig {
        options.tsconfig = Some(TsconfigDiscovery::Manual(TsconfigOptions {
            config_file: config_file.to_path_buf(),
            references: TsconfigReferences::Auto,
        }));
    }
    Resolver::new_with_file_system(fs, options)
}

use super::error::ModuleError;

// oxc_resolver with the options a TypeScript project needs, and its error type turned
// into ModuleError so the dependency does not appear in the public API.
//
// The resolver caches directory listings and package.json reads, so one instance is
// built per project and shared by reference, including across the threads that
// check_project uses.
pub struct ModuleResolver {
    // The tsconfig the resolvers were built with, kept so `with_host` can rebuild them over a
    // different file system with the same configuration.
    tsconfig: Option<PathBuf>,
    resolver: Resolver,
    // The same options with the `require` condition where `resolver` has `import`, for a
    // request that is a `require` call. See `ResolveMode`.
    require_resolver: Resolver,
    reads_tsconfig: bool,
    // Under NodeNext a `.ts` file's module format comes from the nearest package.json `type`.
    // Off by default: bundler-style projects read every import under `import`.
    node_next: bool,
    // `moduleDetection: force`: every non-declaration file is a module.
    forced_modules: bool,
    classic: bool,
    // `noLib` suppresses automatic library inclusion, including `/// <reference lib>` edges.
    no_lib: bool,
    // Directory -> whether the nearest package.json at or above it says "type": "module".
    package_types: Mutex<HashMap<PathBuf, bool>>,
    // Where the `package.json` lookups for module format read from. `oxc_resolver` still reads
    // the disk itself, so this is the part of resolution that can already be redirected.
    host: Arc<dyn tsox_base::host::Host>,
}

/// Which condition a package's `exports` map is read under. An `import` statement matches
/// the `import` condition; a `require` call and `import x = require()` match `require`.
/// Under NodeNext a `.cts` file is CommonJS, so its imports are `Require` too, and so is a
/// `.ts` file whose nearest `package.json` is not `"type": "module"` (see `with_node_next`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResolveMode {
    Import,
    Require,
}

impl ModuleResolver {
    pub fn new() -> Self {
        Self {
            tsconfig: None,
            resolver: build_resolver(ResolveMode::Import, None, ResolverFs::new()),
            require_resolver: build_resolver(ResolveMode::Require, None, ResolverFs::new()),
            reads_tsconfig: false,
            node_next: false,
            forced_modules: false,
            classic: false,
            no_lib: false,
            package_types: Mutex::new(HashMap::new()),
            host: Arc::new(crate::host::FsHost),
        }
    }

    /// Like `new`, and also reads the project's `tsconfig.json`, so `paths`, `baseUrl`,
    /// `extends` chains and project `references` decide where a specifier points, as they
    /// do for TypeScript. `config_file` should be an absolute path. A specifier the
    /// configuration does not map is resolved exactly as `new` would resolve it.
    pub fn with_tsconfig(config_file: impl Into<PathBuf>) -> Self {
        let config_file = config_file.into();
        Self {
            tsconfig: Some(config_file.clone()),
            resolver: build_resolver(ResolveMode::Import, Some(&config_file), ResolverFs::new()),
            require_resolver: build_resolver(
                ResolveMode::Require,
                Some(&config_file),
                ResolverFs::new(),
            ),
            reads_tsconfig: true,
            node_next: false,
            forced_modules: false,
            classic: false,
            no_lib: false,
            package_types: Mutex::new(HashMap::new()),
            host: Arc::new(crate::host::FsHost),
        }
    }

    /// Makes the module format of a `.ts`, `.tsx`, `.js` or `.jsx` file follow the nearest
    /// `package.json`'s `type`, as `moduleResolution`/`module` `node16` and `nodenext` do.
    /// Resolves under classic rules (see `classic_candidate`) instead of the Node rules.
    /// `ProjectConfig::uses_classic` says whether the project asks for that.
    pub fn with_classic(mut self, on: bool) -> Self {
        self.classic = on;
        self
    }

    /// `ProjectConfig::uses_node_next` says whether the project asks for that.
    pub fn with_node_next(mut self, on: bool) -> Self {
        self.node_next = on;
        self
    }

    /// `ProjectConfig::forces_modules` says whether the project asks for that.
    pub fn with_forced_modules(mut self, on: bool) -> Self {
        self.forced_modules = on;
        self
    }

    pub fn forces_modules(&self) -> bool {
        self.forced_modules
    }

    pub fn host(&self) -> &dyn tsox_base::host::Host {
        &*self.host
    }

    /// Reads the project through `host` instead of the disk: the resolver's directory and file
    /// lookups, and the `package.json` reads for module format. Rebuilds the resolvers, so
    /// call it before resolving anything.
    pub fn with_host(mut self, host: Arc<dyn tsox_base::host::Host>) -> Self {
        let tsconfig = self.tsconfig.clone();
        self.resolver = build_resolver(
            ResolveMode::Import,
            tsconfig.as_deref(),
            ResolverFs::Host(host.clone()),
        );
        self.require_resolver = build_resolver(
            ResolveMode::Require,
            tsconfig.as_deref(),
            ResolverFs::Host(host.clone()),
        );
        self.host = host;
        self
    }

    /// Whether imports are read under the NodeNext rule set (see `with_node_next`).
    pub fn is_node_next(&self) -> bool {
        self.node_next
    }

    /// Makes `noLib` suppress both automatic standard-library entries and explicit
    /// `/// <reference lib="..." />` edges, matching TypeScript's no-library mode.
    pub fn with_no_lib(mut self, on: bool) -> Self {
        self.no_lib = on;
        self
    }

    /// Whether this resolver is operating with `noLib` enabled.
    pub fn no_lib(&self) -> bool {
        self.no_lib
    }

    /// Whether the nearest `package.json` at or above `from`'s directory declares
    /// `"type": "module"`. No `package.json`, or one without that value, is CommonJS.
    pub fn nearest_package_is_module(&self, from: &Path) -> bool {
        let mut visited = Vec::new();
        let mut answer = false;
        let mut dir = from.parent();
        let mut cache = self.package_types.lock().unwrap_or_else(|e| e.into_inner());
        while let Some(current) = dir {
            if let Some(&cached) = cache.get(current) {
                answer = cached;
                break;
            }
            visited.push(current.to_path_buf());
            if let Ok(text) = self.host.read_to_string(&current.join("package.json")) {
                answer = package_type_is_module(&text);
                break;
            }
            dir = current.parent();
        }
        for seen in visited {
            cache.insert(seen, answer);
        }
        answer
    }

    /// Whether this resolver applies a `tsconfig.json`, that is, was made by `with_tsconfig`.
    pub fn reads_tsconfig(&self) -> bool {
        self.reads_tsconfig
    }

    /// Resolves `specifier` as written in `from`, the importing file.
    pub fn resolve_from_file(&self, from: &Path, specifier: &str) -> Result<PathBuf, ModuleError> {
        self.resolve_from_file_as(ResolveMode::Import, from, specifier)
    }

    /// Like `resolve_from_file`, reading a package's `exports` under `mode`.
    pub fn resolve_from_file_as(
        &self,
        mode: ResolveMode,
        from: &Path,
        specifier: &str,
    ) -> Result<PathBuf, ModuleError> {
        if self.classic {
            return self.classic_or_error(from, specifier);
        }
        let resolver = self.for_mode(mode);
        let found = resolver
            .resolve_file(from, specifier)
            .map(|resolution| resolution.path().to_path_buf());
        self.with_types_fallback(resolver, from, specifier, found)
    }

    fn classic_or_error(&self, from: &Path, specifier: &str) -> Result<PathBuf, ModuleError> {
        self.classic_candidate(from, specifier)
            .ok_or_else(|| ModuleError::Unresolved {
                specifier: specifier.to_owned(),
                from: from.to_path_buf(),
                reason: "no file under classic module resolution".to_owned(),
            })
    }

    /// Classic resolution, TypeScript's rule before Node. A relative name is a file beside the
    /// importing file. Any other name is looked for in the importing file's folder and then each
    /// folder above it, as `name.ts`, `name.tsx` or `name.d.ts`. No `node_modules` and no
    /// `package.json` are consulted.
    /// The path with `.` and `..` removed, so a relative name's file has one spelling.
    fn lexically_normalized(path: PathBuf) -> PathBuf {
        use std::path::Component;
        let mut out = PathBuf::new();
        for component in path.components() {
            match component {
                Component::CurDir => {}
                Component::ParentDir => {
                    out.pop();
                }
                other => out.push(other.as_os_str()),
            }
        }
        out
    }

    fn classic_candidate(&self, from: &Path, specifier: &str) -> Option<PathBuf> {
        let in_folder = |folder: &Path| {
            let base = folder.join(specifier);
            ["ts", "tsx", "d.ts"]
                .iter()
                .map(|ext| PathBuf::from(format!("{}.{ext}", base.display())))
                .find(|candidate| self.host().read_to_string(candidate).is_ok())
        };
        if specifier.starts_with("./") || specifier.starts_with("../") || specifier.starts_with('/')
        {
            return in_folder(from.parent()?).map(Self::lexically_normalized);
        }
        let mut folder = from.parent();
        while let Some(current) = folder {
            if let Some(found) = in_folder(current) {
                return Some(found);
            }
            folder = current.parent();
        }
        None
    }

    fn for_mode(&self, mode: ResolveMode) -> &Resolver {
        match mode {
            ResolveMode::Import => &self.resolver,
            ResolveMode::Require => &self.require_resolver,
        }
    }

    /// Like `resolve_from_file`, but looks for declaration files, which is what an
    /// `import type` needs: a package that ships only types has no JavaScript entry for
    /// the plain resolver to find.
    pub fn resolve_dts_from_file(
        &self,
        from: &Path,
        specifier: &str,
    ) -> Result<PathBuf, ModuleError> {
        self.resolve_dts_from_file_as(ResolveMode::Import, from, specifier)
    }

    /// Like `resolve_dts_from_file`, reading a package's `exports` under `mode`.
    pub fn resolve_dts_from_file_as(
        &self,
        mode: ResolveMode,
        from: &Path,
        specifier: &str,
    ) -> Result<PathBuf, ModuleError> {
        if self.classic {
            return self.classic_or_error(from, specifier);
        }
        let resolver = self.for_mode(mode);
        let found = resolver
            .resolve_dts(from, specifier)
            .map(|resolution| resolution.path().to_path_buf());
        self.with_types_fallback(resolver, from, specifier, found)
    }

    // A package that ships JavaScript and no declarations of its own is typed by
    // `@types/<name>`, which is where TypeScript looks next. So a package specifier that
    // resolved to a JavaScript file, or to nothing, is tried as its `@types` package, and
    // that wins when it exists. A relative specifier never is.
    fn with_types_fallback(
        &self,
        resolver: &Resolver,
        from: &Path,
        specifier: &str,
        found: Result<PathBuf, oxc_resolver::ResolveError>,
    ) -> Result<PathBuf, ModuleError> {
        let wants_types = match &found {
            Ok(path) => is_javascript(path),
            Err(_) => true,
        };
        if wants_types {
            if let Some(types) = types_specifier(specifier) {
                if let Ok(resolution) = resolver.resolve_dts(from, &types) {
                    return Ok(resolution.path().to_path_buf());
                }
            }
        }
        if found.is_err() {
            if let Some(source) = self.output_source_for(from, specifier) {
                return Ok(source);
            }
        }
        found.map_err(|error| unresolved(from, specifier, &error))
    }

    /// The source file a specifier names when it is the package's own name and the package's
    /// `exports` entry points at an output file under `outDir`. A package importing itself
    /// before it is built resolves to its output; tsc maps that output back to the source it
    /// was built from, so the source is what the import means. The source is looked for next
    /// to the configuration's root, with the usual TypeScript extensions.
    fn output_source_for(&self, from: &Path, specifier: &str) -> Option<PathBuf> {
        use super::config::{Json, ProjectConfig, parse_jsonc};
        let config_file = self.tsconfig.as_ref()?;
        let config = ProjectConfig::load_with_host(self.host(), config_file).ok()?;
        let out_dir = config.out_dir()?.to_path_buf();
        let root = config_file.parent()?;
        let mut dir = from.parent();
        let (package_dir, text) = loop {
            let current = dir?;
            if let Ok(text) = self.host().read_to_string(&current.join("package.json")) {
                break (current, text);
            }
            dir = current.parent();
        };
        let json = parse_jsonc(&text).ok()?;
        if json.get("name").and_then(Json::as_str)? != specifier {
            return None;
        }
        let exports = json.get("exports")?;
        let target = match exports {
            Json::String(_) => exports.as_str()?,
            _ => {
                let entry = exports.get(".")?;
                match entry {
                    Json::String(_) => entry.as_str()?,
                    _ => entry
                        .get("import")
                        .or_else(|| entry.get("default"))?
                        .as_str()?,
                }
            }
        };
        let output = package_dir.join(target.trim_start_matches("./"));
        let inside = output
            .strip_prefix(&out_dir)
            .ok()?
            .to_string_lossy()
            .into_owned();
        let stem = ["d.ts", "js", "mjs", "cjs", "jsx"]
            .iter()
            .find_map(|suffix| inside.strip_suffix(&format!(".{suffix}")))?;
        ["ts", "tsx", "mts", "cts"]
            .iter()
            .map(|ext| root.join(format!("{stem}.{ext}")))
            .find(|candidate| self.host().read_to_string(candidate).is_ok())
    }
}

fn is_javascript(path: &Path) -> bool {
    matches!(
        path.extension().and_then(|e| e.to_str()),
        Some("js" | "mjs" | "cjs" | "jsx")
    )
}

// `lodash/fp` is `@types/lodash/fp`; `@scope/name` is `@types/scope__name`. None for a
// relative or absolute specifier, which no `@types` package stands for.
fn types_specifier(specifier: &str) -> Option<String> {
    if specifier.starts_with('.') || specifier.starts_with('/') || specifier.starts_with("@types/")
    {
        return None;
    }
    let (name, rest) = match specifier.strip_prefix('@') {
        Some(scoped) => {
            let (scope, tail) = scoped.split_once('/')?;
            let (name, rest) = match tail.split_once('/') {
                Some((name, rest)) => (name, format!("/{rest}")),
                None => (tail, String::new()),
            };
            (format!("{scope}__{name}"), rest)
        }
        None => match specifier.split_once('/') {
            Some((name, rest)) => (name.to_string(), format!("/{rest}")),
            None => (specifier.to_string(), String::new()),
        },
    };
    Some(format!("@types/{name}{rest}"))
}

impl Default for ModuleResolver {
    fn default() -> Self {
        Self::new()
    }
}

fn unresolved(from: &Path, specifier: &str, error: &oxc_resolver::ResolveError) -> ModuleError {
    ModuleError::Unresolved {
        specifier: specifier.to_owned(),
        from: from.to_path_buf(),
        reason: error.to_string(),
    }
}

// `types` comes first among the conditions and main fields so a package's declaration
// entry wins over its JavaScript one. The extension aliases are TypeScript's NodeNext
// rule: `./a.js` in source means `./a.ts` on disk, because the emitted file is the one
// that gets named.
fn options(mode: ResolveMode) -> ResolveOptions {
    let strings =
        |items: &[&str]| -> Vec<String> { items.iter().map(|item| (*item).to_owned()).collect() };
    ResolveOptions {
        extensions: strings(&[".ts", ".tsx", ".mts", ".cts", ".d.ts", ".js", ".jsx"]),
        extension_alias: vec![
            (".js".to_owned(), strings(&[".ts", ".tsx", ".d.ts", ".js"])),
            (".jsx".to_owned(), strings(&[".tsx", ".jsx"])),
            (".mjs".to_owned(), strings(&[".mts", ".d.mts", ".mjs"])),
            (".cjs".to_owned(), strings(&[".cts", ".d.cts", ".cjs"])),
        ],
        condition_names: match mode {
            ResolveMode::Import => strings(&["types", "import", "node"]),
            ResolveMode::Require => strings(&["types", "require", "node"]),
        },
        main_fields: strings(&["types", "typings", "module", "main"]),
        // tsc never reads `NODE_PATH`: a package only a global folder holds is a missing module
        // (TS2307). The resolver reads it by default, which made the answer depend on the machine.
        node_path: false,
        ..ResolveOptions::default()
    }
}

fn package_type_is_module(text: &str) -> bool {
    super::config::package_json_type_is_module(text)
}

#[cfg(test)]
mod host_tests {
    use super::*;
    use tsox_base::host::MemoryHost;

    #[test]
    fn the_package_type_is_read_through_the_host() {
        let host = Arc::new(MemoryHost::default());
        host.set("/p/package.json", r#"{ "type": "module" }"#);
        host.set("/q/package.json", r#"{ "name": "q" }"#);
        let resolver = ModuleResolver::new().with_host(host);
        assert!(resolver.nearest_package_is_module(Path::new("/p/src/a.ts")));
        assert!(!resolver.nearest_package_is_module(Path::new("/q/a.ts")));
        assert!(!resolver.nearest_package_is_module(Path::new("/none/a.ts")));
    }
}

#[cfg(test)]
mod in_memory_resolution_tests {
    use std::path::{Path, PathBuf};
    use std::sync::Arc;

    use tsox_base::host::MemoryHost;

    use super::ModuleResolver;

    // A relative import and a package import, resolved with no disk at all: every file and
    // directory lookup goes through the host.
    #[test]
    fn relative_and_package_imports_resolve_through_a_host() {
        let host = Arc::new(MemoryHost::default());
        host.set("/p/src/a.ts", "import './b';");
        host.set("/p/src/b.ts", "export const b = 1;");
        host.set(
            "/p/node_modules/pkg/package.json",
            r#"{ "name": "pkg", "main": "index.js" }"#,
        );
        host.set("/p/node_modules/pkg/index.js", "module.exports = {};");

        let resolver = ModuleResolver::new().with_host(host);
        assert_eq!(
            resolver
                .resolve_from_file(Path::new("/p/src/a.ts"), "./b")
                .unwrap(),
            PathBuf::from("/p/src/b.ts")
        );
        assert_eq!(
            resolver
                .resolve_from_file(Path::new("/p/src/a.ts"), "pkg")
                .unwrap(),
            PathBuf::from("/p/node_modules/pkg/index.js")
        );
    }
}
