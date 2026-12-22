//! The language server: the tower service that speaks LSP and drives the worker.
//!
//! Ordering is the property everything else rests on. The transport may run up to four
//! handlers at once, so the notification handlers here (`didOpen`, `didChange`, `didClose`)
//! do all their work before their first await: they are plain synchronous code in an async
//! signature, and a future that never yields finishes on its first poll, in arrival order.
//! Nothing is ever sent to the client from a handler directly. Every message that goes out
//! (diagnostics, logs) is pushed onto one queue, under the lock that guards the documents,
//! and a single task sends them. The order of the queue is then the order in which the
//! document state changed, so a late diagnostic can never overtake the clearing of a
//! closed document.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};
use tower_lsp_server::jsonrpc::Result;
use tower_lsp_server::ls_types::{
    DidChangeTextDocumentParams, DidChangeWatchedFilesParams,
    DidChangeWatchedFilesRegistrationOptions, DidCloseTextDocumentParams,
    DidOpenTextDocumentParams, FileSystemWatcher, GlobPattern, InitializeParams, InitializeResult,
    InitializedParams, MessageType, Registration, ServerCapabilities, ServerInfo,
    TextDocumentSyncCapability, TextDocumentSyncKind, TextDocumentSyncOptions, Uri,
};
use tower_lsp_server::ls_types::{
    DocumentSymbolParams, DocumentSymbolResponse, GotoDefinitionParams, GotoDefinitionResponse,
    Hover, HoverContents, HoverParams, HoverProviderCapability, Location, MarkupContent,
    MarkupKind, OneOf, Position, Range, ReferenceParams,
};
use tower_lsp_server::{Client, LanguageServer, LspService};

use std::str::FromStr;
use tower_lsp_server::ls_types::DiagnosticSeverity;
use tower_lsp_server::ls_types::{
    CodeLens, CodeLensOptions, CodeLensParams, Command as LspCommand, ExecuteCommandOptions,
    ExecuteCommandParams,
};
#[cfg(feature = "experimental")]
use tower_lsp_server::ls_types::{InlayHint, InlayHintLabel, InlayHintParams};

/// The command a code lens runs to list the files a function reaches.
const AFFECTED_COMMAND: &str = "tsox.affectedFiles";

use crate::completion::{self, Kind as CompletionKind};
use crate::hover as hover_text;
use crate::navigate::{self, Access, Hit, Host, RenameError, Snapshot};
use crate::paths::{path_to_uri, uri_to_path};
use crate::signature;
use crate::structure::{self, FoldKind};
use crate::symbols;
use crate::text::{Document, LineMap};
use crate::worker::{Command, Event, FileUpdate, Queries, Worker, find_tsconfig};
use tower_lsp_server::ls_types::{
    CompletionItem, CompletionItemKind, CompletionList, CompletionOptions, CompletionParams,
    CompletionResponse, Documentation, ParameterInformation, ParameterLabel, SignatureHelp,
    SignatureHelpOptions, SignatureHelpParams, SignatureInformation,
};
use tower_lsp_server::ls_types::{
    DocumentHighlight, DocumentHighlightKind, DocumentHighlightParams, FoldingRange,
    FoldingRangeKind, FoldingRangeParams, FoldingRangeProviderCapability, PrepareRenameResponse,
    RenameOptions, RenameParams, SelectionRange, SelectionRangeParams,
    SelectionRangeProviderCapability, TextDocumentPositionParams, TextEdit, WorkspaceEdit,
    WorkspaceSymbolParams, WorkspaceSymbolResponse,
};

/// What goes to the client, in the order it goes.
enum Outgoing {
    Diagnostics {
        uri: Uri,
        diagnostics: Vec<tower_lsp_server::ls_types::Diagnostic>,
        version: Option<i32>,
    },
    Log {
        kind: MessageType,
        message: String,
    },
}

struct Open {
    uri: Uri,
    document: Document,
}

struct Inner {
    /// The open documents, by the path the project knows them by.
    documents: Mutex<HashMap<PathBuf, Open>>,
    worker: Mutex<Option<Worker>>,
    outbox: UnboundedSender<Outgoing>,
    /// The workspace folder, as the project finds its `tsconfig.json`.
    root: Mutex<Option<PathBuf>>,
    /// Resolvers of import specifiers, one per `tsconfig.json` (or none). They cache what
    /// they read from disk, so they are kept until a watched file changes.
    resolvers: Mutex<HashMap<Option<PathBuf>, Arc<tsox::ModuleResolver>>>,
    /// The loaded module graph of each project, by its tsconfig. Kept until a watched file changes.
    projects: Mutex<HashMap<PathBuf, Arc<crate::impact::Project>>>,
    /// The error count of each file as the worker last reported it.
    error_ranges: Mutex<HashMap<PathBuf, Vec<Range>>>,
}

impl Inner {
    /// The module graph of the project that owns `file`, loaded once and kept until a watched
    /// file changes.
    fn project_for(&self, file: &Path) -> Option<Arc<crate::impact::Project>> {
        let config = find_tsconfig(file.parent().unwrap_or(Path::new(".")))?;
        let mut projects = self.projects.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(project) = projects.get(&config) {
            return Some(Arc::clone(project));
        }
        let project = Arc::new(crate::impact::Project::load(&config).ok()?);
        projects.insert(config, Arc::clone(&project));
        Some(project)
    }

    /// The files a change to the top-level function `name` in `file` reaches, with the errors the
    /// worker last reported inside the code the change affects in each of them. An error elsewhere
    /// in a reached file has nothing to do with the change, so it is not counted.
    fn reach_with_errors(&self, file: &Path, name: &str) -> Vec<(PathBuf, Vec<String>, usize)> {
        let Some(project) = self.project_for(file) else {
            return Vec::new();
        };
        let ranges = self.error_ranges.lock().unwrap_or_else(|e| e.into_inner());
        project
            .reach(file, name)
            .into_iter()
            .map(|(path, names)| {
                let errors = match (std::fs::read_to_string(&path), ranges.get(&path)) {
                    (Ok(text), Some(found)) => affected_spans(&text, &path, &names)
                        .into_iter()
                        .map(|span| errors_inside(found, span))
                        .sum(),
                    _ => 0,
                };
                (path, names, errors)
            })
            .collect()
    }

    fn documents(&self) -> MutexGuard<'_, HashMap<PathBuf, Open>> {
        self.documents.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn send(&self, command: Command) {
        if let Some(worker) = self
            .worker
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
        {
            worker.send(command);
        }
    }

    /// The resolver for files under the `tsconfig.json` the project uses for `from`: the
    /// workspace's, else the nearest one above it.
    fn resolver_for(&self, from: &Path) -> Arc<tsox::ModuleResolver> {
        let root = self.root.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let config = root
            .map(|root| root.join("tsconfig.json"))
            .filter(|candidate| candidate.is_file())
            .or_else(|| from.parent().and_then(find_tsconfig));
        self.projects
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
        let mut resolvers = self.resolvers.lock().unwrap_or_else(|e| e.into_inner());
        Arc::clone(resolvers.entry(config.clone()).or_insert_with(|| {
            Arc::new(match config {
                Some(config) => tsox::ModuleResolver::with_tsconfig(config),
                None => tsox::ModuleResolver::new(),
            })
        }))
    }

    /// The URI to give a client for a file: the one the document was opened with, else one
    /// made from the path.
    fn uri_for(&self, path: &Path) -> Option<Uri> {
        match self.documents().get(path) {
            Some(open) => Some(open.uri.clone()),
            None => path_to_uri(path),
        }
    }

    /// The project's files and every open document: the places a search looks in.
    fn search_files(&self) -> Vec<PathBuf> {
        let mut files = self
            .queries()
            .and_then(|queries| queries.project_files())
            .unwrap_or_default();
        files.extend(self.documents().keys().cloned());
        files.sort();
        files.dedup();
        files
    }

    fn queries(&self) -> Option<Queries> {
        self.worker
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .map(Worker::queries)
    }

    fn log(&self, kind: MessageType, message: impl Into<String>) {
        let _ = self.outbox.send(Outgoing::Log {
            kind,
            message: message.into(),
        });
    }

    /// Turns what a check found into what the client is told. An update for a document that
    /// was closed is dropped. One for a document that has changed since is dropped too, and
    /// the worker is told to report that document afresh, because it has recorded the update
    /// as sent.
    fn apply_event(&self, event: Event) {
        match event {
            Event::Error(message) => self.log(MessageType::ERROR, message),
            Event::Diagnostics { files, stats } => {
                tracing::debug!(
                    checked = stats.units_checked,
                    reused = stats.units_reused,
                    reported = files.len(),
                    "check finished"
                );
                let documents = self.documents();
                let mut stale = Vec::new();
                for FileUpdate {
                    path,
                    version,
                    diagnostics,
                } in files
                {
                    let errors: Vec<Range> = diagnostics
                        .iter()
                        .filter(|d| d.severity == Some(DiagnosticSeverity::ERROR))
                        .map(|d| d.range)
                        .collect();
                    self.error_ranges
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .insert(path.clone(), errors);
                    let Some(open) = documents.get(&path) else {
                        continue;
                    };
                    if open.document.version != version {
                        stale.push(path);
                        continue;
                    }
                    let _ = self.outbox.send(Outgoing::Diagnostics {
                        uri: open.uri.clone(),
                        diagnostics,
                        version: Some(version),
                    });
                }
                drop(documents);
                for path in stale {
                    self.send(Command::Forget { path });
                }
            }
        }
    }
}

/// Files as navigation reads them: open documents as they are now, the rest from disk, and
/// specifiers resolved as the project resolves them.
struct ServerHost(Arc<Inner>);

impl Host for ServerHost {
    fn text(&self, path: &Path) -> Option<Arc<str>> {
        if let Some(open) = self.0.documents().get(path) {
            return Some(Arc::from(open.document.text.as_str()));
        }
        std::fs::read_to_string(path).ok().map(Arc::from)
    }

    fn resolve(&self, from: &Path, specifier: &str) -> Option<PathBuf> {
        let resolver = self.0.resolver_for(from);
        // Declaration files first: a jump into a package should land on its types.
        resolver
            .resolve_dts_from_file(from, specifier)
            .or_else(|_| resolver.resolve_from_file(from, specifier))
            .ok()
    }
}

/// Stops a search when the request that asked for it is dropped (the client cancelled).
struct CancelOnDrop(Arc<AtomicBool>);

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

/// The places a set of hits are, as the client reads them.
fn locations(inner: &Inner, host: &dyn Host, hits: Vec<Hit>) -> Vec<Location> {
    let mut maps: HashMap<PathBuf, Option<(Arc<str>, LineMap)>> = HashMap::new();
    let mut out = Vec::new();
    for hit in hits {
        let entry = maps.entry(hit.path.clone()).or_insert_with(|| {
            let text = host.text(&hit.path)?;
            let map = LineMap::new(&text);
            Some((text, map))
        });
        let Some((text, map)) = entry else {
            continue;
        };
        let Some(uri) = inner.uri_for(&hit.path) else {
            continue;
        };
        out.push(Location {
            uri,
            range: map.range(text, hit.span.0 as usize, hit.span.1 as usize),
        });
    }
    out
}

pub struct Backend {
    inner: Arc<Inner>,
    client: Client,
    // Taken by `initialize`, which starts the tasks that use it.
    outbox_rx: Mutex<Option<UnboundedReceiver<Outgoing>>>,
    // Whether the client said it takes file watchers registered after startup. A server
    // must not ask for a registration the client did not declare support for.
    dynamic_watchers: AtomicBool,
    // Whether the client reads the nested form of an outline; if not, the flat one is sent.
    hierarchical_symbols: AtomicBool,
}

impl Backend {
    pub fn new(client: Client) -> Self {
        let (outbox, outbox_rx) = unbounded_channel();
        Self {
            inner: Arc::new(Inner {
                documents: Mutex::new(HashMap::new()),
                worker: Mutex::new(None),
                outbox,
                root: Mutex::new(None),
                resolvers: Mutex::new(HashMap::new()),
                projects: Mutex::new(HashMap::new()),
                error_ranges: Mutex::new(HashMap::new()),
            }),
            client,
            outbox_rx: Mutex::new(Some(outbox_rx)),
            dynamic_watchers: AtomicBool::new(false),
            hierarchical_symbols: AtomicBool::new(false),
        }
    }
}

/// The service and the socket to serve it on.
pub fn service() -> (LspService<Backend>, tower_lsp_server::ClientSocket) {
    LspService::new(Backend::new)
}

/// The workspace folder: the first folder the client gave, else its root URI.
#[allow(deprecated)]
fn workspace_root(params: &InitializeParams) -> Option<PathBuf> {
    params
        .workspace_folders
        .as_ref()
        .and_then(|folders| folders.first())
        .map(|folder| &folder.uri)
        .or(params.root_uri.as_ref())
        .and_then(uri_to_path)
}

/// The files whose changes on disk can change a check.
const WATCHED: &[&str] = &[
    "**/*.{ts,tsx,mts,cts,js,jsx,mjs,cjs}",
    "**/tsconfig*.json",
    "**/jsconfig*.json",
    "**/package.json",
];

/// A change the watchers report that cannot change a check: anything inside `.git`, and the
/// sources and build output of installed packages. Their declaration files and
/// `package.json` do count, because they are what an import resolves to.
fn is_watch_noise(path: &Path) -> bool {
    let mut in_packages = false;
    for component in path.components() {
        match component.as_os_str().to_str() {
            Some(".git") => return true,
            Some("node_modules") => in_packages = true,
            _ => {}
        }
    }
    if !in_packages {
        return false;
    }
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
    !(name == "package.json"
        || name.ends_with(".d.ts")
        || name.ends_with(".d.mts")
        || name.ends_with(".d.cts"))
}

fn is_config_file(path: &Path) -> bool {
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
    (name.starts_with("tsconfig") || name.starts_with("jsconfig")) && name.ends_with(".json")
}

impl LanguageServer for Backend {
    async fn initialize(&self, params: InitializeParams) -> Result<InitializeResult> {
        let root = workspace_root(&params);
        *self.inner.root.lock().unwrap_or_else(|e| e.into_inner()) = root.clone();
        let dynamic = params
            .capabilities
            .workspace
            .as_ref()
            .and_then(|workspace| workspace.did_change_watched_files.as_ref())
            .and_then(|watched| watched.dynamic_registration)
            .unwrap_or(false);
        self.dynamic_watchers.store(dynamic, Ordering::Relaxed);
        let hierarchical = params
            .capabilities
            .text_document
            .as_ref()
            .and_then(|document| document.document_symbol.as_ref())
            .and_then(|symbols| symbols.hierarchical_document_symbol_support)
            .unwrap_or(false);
        self.hierarchical_symbols
            .store(hierarchical, Ordering::Relaxed);

        let (events_tx, mut events_rx) = unbounded_channel();
        let worker = Worker::spawn(root, events_tx).map_err(|error| {
            let mut failure = tower_lsp_server::jsonrpc::Error::internal_error();
            failure.message = format!("could not start the checker thread: {error}").into();
            failure
        })?;
        *self.inner.worker.lock().unwrap_or_else(|e| e.into_inner()) = Some(worker);

        // Worker events become outgoing messages.
        let inner = Arc::clone(&self.inner);
        tokio::spawn(async move {
            while let Some(event) = events_rx.recv().await {
                inner.apply_event(event);
            }
        });

        // The one task that talks to the client.
        let outbox_rx = self
            .outbox_rx
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        if let Some(mut outbox_rx) = outbox_rx {
            let client = self.client.clone();
            tokio::spawn(async move {
                while let Some(message) = outbox_rx.recv().await {
                    match message {
                        Outgoing::Diagnostics {
                            uri,
                            diagnostics,
                            version,
                        } => client.publish_diagnostics(uri, diagnostics, version).await,
                        Outgoing::Log { kind, message } => client.log_message(kind, message).await,
                    }
                }
            });
        }

        Ok(InitializeResult {
            capabilities: ServerCapabilities {
                text_document_sync: Some(TextDocumentSyncCapability::Options(
                    TextDocumentSyncOptions {
                        open_close: Some(true),
                        change: Some(TextDocumentSyncKind::INCREMENTAL),
                        ..Default::default()
                    },
                )),
                document_symbol_provider: Some(OneOf::Left(true)),
                hover_provider: Some(HoverProviderCapability::Simple(true)),
                code_lens_provider: Some(CodeLensOptions {
                    resolve_provider: Some(false),
                }),
                execute_command_provider: Some(ExecuteCommandOptions {
                    commands: vec![AFFECTED_COMMAND.to_owned()],
                    work_done_progress_options: Default::default(),
                }),
                #[cfg(feature = "experimental")]
                inlay_hint_provider: Some(OneOf::Left(true)),
                completion_provider: Some(CompletionOptions {
                    trigger_characters: Some(
                        [".", "\"", "'", "/"]
                            .iter()
                            .map(|c| (*c).to_owned())
                            .collect(),
                    ),
                    resolve_provider: Some(false),
                    ..Default::default()
                }),
                signature_help_provider: Some(SignatureHelpOptions {
                    trigger_characters: Some(vec!["(".to_owned(), ",".to_owned()]),
                    retrigger_characters: None,
                    work_done_progress_options: Default::default(),
                }),
                document_highlight_provider: Some(OneOf::Left(true)),
                folding_range_provider: Some(FoldingRangeProviderCapability::Simple(true)),
                selection_range_provider: Some(SelectionRangeProviderCapability::Simple(true)),
                workspace_symbol_provider: Some(OneOf::Left(true)),
                rename_provider: Some(OneOf::Right(RenameOptions {
                    prepare_provider: Some(true),
                    work_done_progress_options: Default::default(),
                })),
                definition_provider: Some(OneOf::Left(true)),
                references_provider: Some(OneOf::Left(true)),
                ..Default::default()
            },
            server_info: Some(ServerInfo {
                name: "tsox-lsp".to_owned(),
                version: Some(env!("CARGO_PKG_VERSION").to_owned()),
            }),
            ..Default::default()
        })
    }

    async fn initialized(&self, _: InitializedParams) {
        // Files that change on disk are the client's to watch. A client that cannot register
        // watchers still works; a file added outside the editor is found at the next change
        // of a document.
        if !self.dynamic_watchers.load(Ordering::Relaxed) {
            return;
        }
        let options = DidChangeWatchedFilesRegistrationOptions {
            watchers: WATCHED
                .iter()
                .map(|pattern| FileSystemWatcher {
                    glob_pattern: GlobPattern::String((*pattern).to_owned()),
                    kind: None,
                })
                .collect(),
        };
        let registration = Registration {
            id: "tsox-watched-files".to_owned(),
            method: "workspace/didChangeWatchedFiles".to_owned(),
            register_options: serde_json::to_value(options).ok(),
        };
        // Not awaited here: the client answers when it likes, and a handler that waits on
        // that answer would hold up `exit` for as long as the client takes.
        let client = self.client.clone();
        tokio::spawn(async move {
            if let Err(error) = client.register_capability(vec![registration]).await {
                tracing::debug!(%error, "the client did not take the file watchers");
            }
        });
    }

    async fn shutdown(&self) -> Result<()> {
        let worker = self
            .inner
            .worker
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        if let Some(worker) = worker {
            // Stopping joins the thread, which may be inside a check.
            let _ = tokio::task::spawn_blocking(move || worker.shutdown()).await;
        }
        self.inner.documents().clear();
        Ok(())
    }

    async fn did_open(&self, params: DidOpenTextDocumentParams) {
        let item = params.text_document;
        let Some(path) = uri_to_path(&item.uri) else {
            tracing::debug!(uri = item.uri.as_str(), "not a file document; ignored");
            return;
        };
        let text: Arc<str> = Arc::from(item.text.as_str());
        let document = Document::new(item.version, item.text);
        self.inner.documents().insert(
            path.clone(),
            Open {
                uri: item.uri,
                document,
            },
        );
        self.inner.send(Command::Buffer {
            path,
            version: item.version,
            text,
        });
    }

    async fn did_change(&self, params: DidChangeTextDocumentParams) {
        let identifier = params.text_document;
        let Some(path) = uri_to_path(&identifier.uri) else {
            return;
        };
        let (version, text) = {
            let mut documents = self.inner.documents();
            let Some(open) = documents.get_mut(&path) else {
                drop(documents);
                self.inner.log(
                    MessageType::WARNING,
                    format!(
                        "change for a document that is not open: {}",
                        identifier.uri.as_str()
                    ),
                );
                return;
            };
            open.document
                .apply_changes(identifier.version, params.content_changes);
            (
                open.document.version,
                Arc::<str>::from(open.document.text.as_str()),
            )
        };
        self.inner.send(Command::Buffer {
            path,
            version,
            text,
        });
    }

    async fn did_close(&self, params: DidCloseTextDocumentParams) {
        let Some(path) = uri_to_path(&params.text_document.uri) else {
            return;
        };
        // The client keeps showing the last diagnostics of a closed document until told
        // otherwise. Queued under the lock, so no report of the document can follow it.
        let mut documents = self.inner.documents();
        let Some(open) = documents.remove(&path) else {
            return;
        };
        let _ = self.inner.outbox.send(Outgoing::Diagnostics {
            uri: open.uri,
            diagnostics: Vec::new(),
            version: None,
        });
        drop(documents);
        self.inner.send(Command::Close { path });
    }

    async fn did_change_watched_files(&self, params: DidChangeWatchedFilesParams) {
        let paths: Vec<PathBuf> = params
            .changes
            .iter()
            .filter_map(|change| uri_to_path(&change.uri))
            .filter(|path| !is_watch_noise(path))
            .collect();
        if paths.is_empty() {
            return;
        }
        let config = paths.iter().any(|path| is_config_file(path));
        // A changed `tsconfig.json`, `package.json` or added file changes what a specifier
        // names; the resolvers' caches are not to be trusted past it.
        self.inner
            .resolvers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
        if config {
            self.inner.send(Command::ConfigChanged);
        }
        self.inner.send(Command::FilesChanged);
    }

    async fn document_symbol(
        &self,
        params: DocumentSymbolParams,
    ) -> Result<Option<DocumentSymbolResponse>> {
        let uri = params.text_document.uri;
        let Some(path) = uri_to_path(&uri) else {
            return Ok(None);
        };
        // The text as it is now; the outline is read from this copy, off the lock and off
        // the async threads. The file name picks the dialect (`.tsx`, `.js`, ...).
        let Some(text) = self
            .inner
            .documents()
            .get(&path)
            .map(|open| open.document.text.clone())
        else {
            return Ok(None);
        };
        let name = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        let hierarchical = self.hierarchical_symbols.load(Ordering::Relaxed);
        let answer = tokio::task::spawn_blocking(move || {
            // The parser recurses; the checker's deep stack is the one that is safe for it.
            tsox::with_deep_stack(move || {
                let found = symbols::outline(&text, &name)?;
                let map = LineMap::new(&text);
                Some(if hierarchical {
                    DocumentSymbolResponse::Nested(symbols::to_nested(&found, &text, &map))
                } else {
                    DocumentSymbolResponse::Flat(symbols::to_flat(&found, &text, &map, &uri))
                })
            })
        })
        .await;
        match answer {
            Ok(response) => Ok(response),
            Err(error) => {
                tracing::error!(%error, "the outline failed");
                Err(tower_lsp_server::jsonrpc::Error::internal_error())
            }
        }
    }

    async fn goto_definition(
        &self,
        params: GotoDefinitionParams,
    ) -> Result<Option<GotoDefinitionResponse>> {
        let position = params.text_document_position_params;
        let Some((path, text, offset, _version)) =
            self.cursor(&position.text_document.uri, position.position)
        else {
            return Ok(None);
        };
        let inner = Arc::clone(&self.inner);
        let answer = tokio::task::spawn_blocking(move || {
            tsox::with_deep_stack(move || {
                let host = ServerHost(Arc::clone(&inner));
                let snapshot = Snapshot::new(&host);
                let hits = navigate::definition(&snapshot, &path, &text, offset);
                locations(&inner, &snapshot, hits)
            })
        })
        .await;
        match answer {
            Ok(found) if found.is_empty() => Ok(None),
            Ok(found) => Ok(Some(GotoDefinitionResponse::Array(found))),
            Err(error) => {
                tracing::error!(%error, "definition failed");
                Err(tower_lsp_server::jsonrpc::Error::internal_error())
            }
        }
    }

    async fn hover(&self, params: HoverParams) -> Result<Option<Hover>> {
        let position = params.text_document_position_params;
        let Some((path, text, offset, version)) =
            self.cursor(&position.text_document.uri, position.position)
        else {
            return Ok(None);
        };
        let inner = Arc::clone(&self.inner);
        let answer = tokio::task::spawn_blocking(move || {
            tsox::with_deep_stack(move || {
                let host = ServerHost(Arc::clone(&inner));
                let snapshot = Snapshot::new(&host);
                // The checker's type at a place, from the project as the worker last
                // finished checking it. Nothing is waited for beyond that check.
                let queries = inner.queries();
                let type_at = |at: u32| {
                    queries
                        .as_ref()
                        .and_then(|q| q.type_at(&path, at, Some(version)))
                };
                let found = hover_text::hover(&snapshot, &path, &text, offset, &type_at);
                let affected = affected_section(&inner, &path, &text, offset as usize);
                let map = LineMap::new(&text);
                match (found, affected) {
                    (Some(found), Some(section)) => Some(Hover {
                        contents: HoverContents::Markup(MarkupContent {
                            kind: MarkupKind::Markdown,
                            value: format!("{}\n\n{}", found.markdown, section.0),
                        }),
                        range: Some(map.range(
                            &text,
                            found.range.0 as usize,
                            found.range.1 as usize,
                        )),
                    }),
                    (Some(found), None) => Some(Hover {
                        contents: HoverContents::Markup(MarkupContent {
                            kind: MarkupKind::Markdown,
                            value: found.markdown,
                        }),
                        range: Some(map.range(
                            &text,
                            found.range.0 as usize,
                            found.range.1 as usize,
                        )),
                    }),
                    (None, Some(section)) => Some(Hover {
                        contents: HoverContents::Markup(MarkupContent {
                            kind: MarkupKind::Markdown,
                            value: section.0,
                        }),
                        range: Some(map.range(&text, section.1.0 as usize, section.1.1 as usize)),
                    }),
                    (None, None) => None,
                }
            })
        })
        .await;
        match answer {
            Ok(found) => Ok(found),
            Err(error) => {
                tracing::error!(%error, "hover failed");
                Err(tower_lsp_server::jsonrpc::Error::internal_error())
            }
        }
    }

    /// Each function's verdict, shown after its name. The verdict is the one the project's last
    /// check gave, so a call into another file is judged by what that file does.
    #[cfg(feature = "experimental")]
    async fn inlay_hint(&self, params: InlayHintParams) -> Result<Option<Vec<InlayHint>>> {
        let Some((path, text)) = self.document(&params.text_document.uri) else {
            return Ok(None);
        };
        let inner = Arc::clone(&self.inner);
        let hints = tokio::task::spawn_blocking(move || inlay_hints(&inner, &path, &text))
            .await
            .unwrap_or(None);
        Ok(hints)
    }

    /// Each top-level function gets a lens: how many files a change to it reaches, and the errors
    /// the worker last reported in them.
    async fn code_lens(&self, params: CodeLensParams) -> Result<Option<Vec<CodeLens>>> {
        let Some((path, text)) = self.document(&params.text_document.uri) else {
            return Ok(None);
        };
        let uri = params.text_document.uri.as_str().to_owned();
        let inner = Arc::clone(&self.inner);
        let lenses = tokio::task::spawn_blocking(move || file_lenses(&inner, &path, &text, &uri))
            .await
            .unwrap_or(None);
        Ok(lenses)
    }

    /// The files a function's change reaches, with the names each must check again.
    async fn execute_command(
        &self,
        params: ExecuteCommandParams,
    ) -> Result<Option<serde_json::Value>> {
        if params.command != AFFECTED_COMMAND {
            return Ok(None);
        }
        let (Some(uri), Some(name)) = (
            params.arguments.first().and_then(|value| value.as_str()),
            params.arguments.get(1).and_then(|value| value.as_str()),
        ) else {
            return Ok(None);
        };
        let Some(path) = Uri::from_str(uri).ok().and_then(|uri| uri_to_path(&uri)) else {
            return Ok(None);
        };
        let inner = Arc::clone(&self.inner);
        let name = name.to_owned();
        let list = tokio::task::spawn_blocking(move || {
            inner
                .reach_with_errors(&path, &name)
                .into_iter()
                .map(|(file, names, errors)| {
                    serde_json::json!({
                        "file": file.display().to_string(),
                        "names": names,
                        "errors": errors,
                    })
                })
                .collect::<Vec<serde_json::Value>>()
        })
        .await
        .unwrap_or_default();
        Ok(Some(serde_json::Value::Array(list)))
    }

    async fn references(&self, params: ReferenceParams) -> Result<Option<Vec<Location>>> {
        let position = params.text_document_position;
        let include_declaration = params.context.include_declaration;
        let Some((path, text, offset, _version)) =
            self.cursor(&position.text_document.uri, position.position)
        else {
            return Ok(None);
        };
        let inner = Arc::clone(&self.inner);
        // The search reads other files; a client that cancels the request stops it.
        let cancel = Arc::new(AtomicBool::new(false));
        let _stop = CancelOnDrop(Arc::clone(&cancel));
        let answer = tokio::task::spawn_blocking(move || {
            tsox::with_deep_stack(move || {
                // The project's files, and every open document: one may not be part of the
                // project yet.
                let mut files = inner
                    .queries()
                    .and_then(|queries| queries.project_files())
                    .unwrap_or_default();
                files.extend(inner.documents().keys().cloned());
                files.sort();
                files.dedup();
                let host = ServerHost(Arc::clone(&inner));
                let snapshot = Snapshot::new(&host);
                let hits = navigate::references(
                    &snapshot,
                    &files,
                    &path,
                    &text,
                    offset,
                    include_declaration,
                    &cancel,
                );
                locations(&inner, &snapshot, hits)
            })
        })
        .await;
        match answer {
            Ok(found) if found.is_empty() => Ok(None),
            Ok(found) => Ok(Some(found)),
            Err(error) => {
                tracing::error!(%error, "references failed");
                Err(tower_lsp_server::jsonrpc::Error::internal_error())
            }
        }
    }

    async fn completion(&self, params: CompletionParams) -> Result<Option<CompletionResponse>> {
        let position = params.text_document_position;
        let Some((path, text, offset, _version)) =
            self.cursor(&position.text_document.uri, position.position)
        else {
            return Ok(None);
        };
        let items = self
            .blocking(move |inner| {
                let host = ServerHost(inner);
                let snapshot = Snapshot::new(&host);
                completion::completion(&snapshot, &path, &text, offset)
                    .into_iter()
                    .map(|item| CompletionItem {
                        label: item.label,
                        kind: Some(match item.kind {
                            CompletionKind::Function => CompletionItemKind::FUNCTION,
                            CompletionKind::Class => CompletionItemKind::CLASS,
                            CompletionKind::Interface => CompletionItemKind::INTERFACE,
                            CompletionKind::TypeAlias => CompletionItemKind::TYPE_PARAMETER,
                            CompletionKind::Enum => CompletionItemKind::ENUM,
                            CompletionKind::EnumMember => CompletionItemKind::ENUM_MEMBER,
                            CompletionKind::Variable => CompletionItemKind::VARIABLE,
                            CompletionKind::Constant => CompletionItemKind::CONSTANT,
                            CompletionKind::Namespace | CompletionKind::Module => {
                                CompletionItemKind::MODULE
                            }
                            CompletionKind::Property => CompletionItemKind::PROPERTY,
                            CompletionKind::Keyword => CompletionItemKind::KEYWORD,
                            CompletionKind::File => CompletionItemKind::FILE,
                            CompletionKind::Folder => CompletionItemKind::FOLDER,
                        }),
                        detail: item.detail,
                        sort_text: Some(item.sort),
                        ..Default::default()
                    })
                    .collect::<Vec<_>>()
            })
            .await?;
        Ok(Some(CompletionResponse::List(CompletionList {
            is_incomplete: false,
            items,
        })))
    }

    async fn signature_help(&self, params: SignatureHelpParams) -> Result<Option<SignatureHelp>> {
        let position = params.text_document_position_params;
        let Some((path, text, offset, version)) =
            self.cursor(&position.text_document.uri, position.position)
        else {
            return Ok(None);
        };
        let found = self
            .blocking(move |inner| {
                let host = ServerHost(Arc::clone(&inner));
                let snapshot = Snapshot::new(&host);
                let queries = inner.queries();
                let type_at = |at: u32| {
                    queries
                        .as_ref()
                        .and_then(|q| q.type_at(&path, at, Some(version)))
                };
                signature::signature_help(&snapshot, &path, &text, offset, &type_at)
            })
            .await?;
        Ok(found.map(|signature| {
            let label = signature.label;
            let parameters: Vec<ParameterInformation> = signature
                .parameters
                .iter()
                .map(|(start, end)| ParameterInformation {
                    label: ParameterLabel::LabelOffsets([*start, *end]),
                    documentation: None,
                })
                .collect();
            SignatureHelp {
                signatures: vec![SignatureInformation {
                    label,
                    documentation: signature.documentation.map(|value| {
                        Documentation::MarkupContent(MarkupContent {
                            kind: MarkupKind::Markdown,
                            value,
                        })
                    }),
                    parameters: Some(parameters),
                    active_parameter: Some(signature.active_parameter),
                }],
                active_signature: Some(0),
                active_parameter: Some(signature.active_parameter),
            }
        }))
    }

    async fn document_highlight(
        &self,
        params: DocumentHighlightParams,
    ) -> Result<Option<Vec<DocumentHighlight>>> {
        let position = params.text_document_position_params;
        let Some((path, text, offset, _version)) =
            self.cursor(&position.text_document.uri, position.position)
        else {
            return Ok(None);
        };
        let found = self
            .blocking(move |_| {
                let map = LineMap::new(&text);
                navigate::highlights(&path, &text, offset)
                    .into_iter()
                    .map(|((start, end), access)| DocumentHighlight {
                        range: map.range(&text, start as usize, end as usize),
                        kind: Some(match access {
                            Access::Read => DocumentHighlightKind::READ,
                            Access::Write => DocumentHighlightKind::WRITE,
                        }),
                    })
                    .collect::<Vec<_>>()
            })
            .await?;
        Ok((!found.is_empty()).then_some(found))
    }

    async fn folding_range(&self, params: FoldingRangeParams) -> Result<Option<Vec<FoldingRange>>> {
        let Some((path, text)) = self.document(&params.text_document.uri) else {
            return Ok(None);
        };
        let name = file_name_of(&path);
        let folds = self
            .blocking(move |_| structure::folding(&text, &name))
            .await?;
        Ok(Some(
            folds
                .into_iter()
                .map(|fold| FoldingRange {
                    start_line: fold.start_line,
                    start_character: None,
                    end_line: fold.end_line,
                    end_character: None,
                    kind: match fold.kind {
                        FoldKind::Comment => Some(FoldingRangeKind::Comment),
                        FoldKind::Imports => Some(FoldingRangeKind::Imports),
                        FoldKind::Region => Some(FoldingRangeKind::Region),
                        FoldKind::Code => None,
                    },
                    collapsed_text: None,
                })
                .collect(),
        ))
    }

    async fn selection_range(
        &self,
        params: SelectionRangeParams,
    ) -> Result<Option<Vec<SelectionRange>>> {
        let Some((path, text)) = self.document(&params.text_document.uri) else {
            return Ok(None);
        };
        let name = file_name_of(&path);
        let positions = params.positions;
        let ranges = self
            .blocking(move |_| {
                let map = LineMap::new(&text);
                positions
                    .iter()
                    .map(|position| {
                        let offset = map.offset(&text, *position);
                        let chain = structure::selection_chain(&text, &name, offset);
                        // The whole file is the outermost; each smaller range's parent is
                        // the next larger.
                        let mut parent: Option<Box<SelectionRange>> = None;
                        for (start, end) in chain.into_iter().rev() {
                            parent = Some(Box::new(SelectionRange {
                                range: map.range(&text, start as usize, end as usize),
                                parent,
                            }));
                        }
                        *parent.expect("a chain always ends with the whole file")
                    })
                    .collect::<Vec<_>>()
            })
            .await?;
        Ok(Some(ranges))
    }

    async fn symbol(
        &self,
        params: WorkspaceSymbolParams,
    ) -> Result<Option<WorkspaceSymbolResponse>> {
        let cancel = Arc::new(AtomicBool::new(false));
        let _stop = CancelOnDrop(Arc::clone(&cancel));
        let query = params.query;
        let found = self
            .blocking(move |inner| {
                let files = inner.search_files();
                let host = ServerHost(Arc::clone(&inner));
                let snapshot = Snapshot::new(&host);
                let found = symbols::workspace_symbols(&snapshot, &files, &query, 500, &cancel);
                let mut maps: HashMap<PathBuf, Option<(Arc<str>, LineMap)>> = HashMap::new();
                let mut out = Vec::new();
                for item in found {
                    let entry = maps.entry(item.path.clone()).or_insert_with(|| {
                        let text = snapshot.text(&item.path)?;
                        let map = LineMap::new(&text);
                        Some((text, map))
                    });
                    let (Some((text, map)), Some(uri)) = (entry, inner.uri_for(&item.path)) else {
                        continue;
                    };
                    let start = item.symbol.range.0.min(item.symbol.selection.0);
                    let end = item.symbol.range.1.max(item.symbol.selection.1);
                    #[allow(deprecated)]
                    out.push(tower_lsp_server::ls_types::SymbolInformation {
                        name: item.symbol.name.clone(),
                        kind: item.symbol.kind,
                        tags: None,
                        deprecated: None,
                        location: Location {
                            uri,
                            range: map.range(text, start as usize, end as usize),
                        },
                        container_name: item.container.clone(),
                    });
                }
                out
            })
            .await?;
        Ok(Some(WorkspaceSymbolResponse::Flat(found)))
    }

    async fn prepare_rename(
        &self,
        params: TextDocumentPositionParams,
    ) -> Result<Option<PrepareRenameResponse>> {
        let Some((path, text, offset, _version)) =
            self.cursor(&params.text_document.uri, params.position)
        else {
            return Ok(None);
        };
        let outcome = self
            .blocking(move |inner| {
                let host = ServerHost(inner);
                let snapshot = Snapshot::new(&host);
                navigate::prepare_rename(&snapshot, &path, &text, offset).map(|prepared| {
                    let map = LineMap::new(&text);
                    PrepareRenameResponse::RangeWithPlaceholder {
                        range: map.range(&text, prepared.span.0 as usize, prepared.span.1 as usize),
                        placeholder: prepared.name,
                    }
                })
            })
            .await?;
        match outcome {
            Ok(response) => Ok(Some(response)),
            // Nothing there to rename is an empty answer, not a failure.
            Err(RenameError::Nothing) => Ok(None),
            Err(error) => Err(tower_lsp_server::jsonrpc::Error::invalid_params(
                error.to_string(),
            )),
        }
    }

    async fn rename(&self, params: RenameParams) -> Result<Option<WorkspaceEdit>> {
        let position = params.text_document_position;
        let Some((path, text, offset, _version)) =
            self.cursor(&position.text_document.uri, position.position)
        else {
            return Ok(None);
        };
        let new_name = params.new_name;
        let cancel = Arc::new(AtomicBool::new(false));
        let _stop = CancelOnDrop(Arc::clone(&cancel));
        let outcome = self
            .blocking(move |inner| {
                let files = inner.search_files();
                let host = ServerHost(Arc::clone(&inner));
                let snapshot = Snapshot::new(&host);
                let edits =
                    navigate::rename(&snapshot, &files, &path, &text, offset, &new_name, &cancel)?;
                let mut changes: HashMap<Uri, Vec<TextEdit>> = HashMap::new();
                let mut maps: HashMap<PathBuf, Option<(Arc<str>, LineMap)>> = HashMap::new();
                for edit in edits {
                    let entry = maps.entry(edit.path.clone()).or_insert_with(|| {
                        let text = snapshot.text(&edit.path)?;
                        let map = LineMap::new(&text);
                        Some((text, map))
                    });
                    let (Some((file_text, map)), Some(uri)) = (entry, inner.uri_for(&edit.path))
                    else {
                        continue;
                    };
                    changes.entry(uri).or_default().push(TextEdit {
                        range: map.range(file_text, edit.span.0 as usize, edit.span.1 as usize),
                        new_text: edit.new_text,
                    });
                }
                Ok::<_, RenameError>(changes)
            })
            .await?;
        match outcome {
            // Nothing there to rename is an empty answer, as it is for `prepareRename`.
            Err(RenameError::Nothing) => Ok(None),
            Ok(changes) if changes.is_empty() => Ok(None),
            Ok(changes) => Ok(Some(WorkspaceEdit {
                changes: Some(changes),
                ..Default::default()
            })),
            Err(error) => Err(tower_lsp_server::jsonrpc::Error::invalid_params(
                error.to_string(),
            )),
        }
    }
}

/// The file name of a path, which decides the dialect.
/// The inlay hints of a file: one per named function that the project's last check has a record for.
#[cfg(feature = "experimental")]
fn inlay_hints(inner: &Inner, path: &Path, text: &str) -> Option<Vec<InlayHint>> {
    let records = inner.queries()?.function_records(path)?;
    let items = tsox::inspect::items_of_source(text, &file_name_of(path)).ok()?;
    let index = LineMap::new(text);
    Some(
        records
            .into_iter()
            .filter_map(|(name, record)| {
                let item = items.iter().find(|item| {
                    matches!(item.kind, tsox::inspect::ItemKind::Function)
                        && item.path.len() == 1
                        && item.path[0].as_ref() == name
                })?;
                let start = item.span.0 as usize;
                let at = text.get(start..)?.find(&name)? + start + name.len();
                Some(InlayHint {
                    position: index.position(text, at),
                    label: InlayHintLabel::String(format!(": {}", record_label(record.verdict))),
                    kind: None,
                    text_edits: None,
                    tooltip: None,
                    padding_left: Some(true),
                    padding_right: None,
                    data: None,
                })
            })
            .collect(),
    )
}

/// The words of a record's verdict, as a reader sees them.
#[cfg(feature = "experimental")]
fn record_label(verdict: tsox::EffectVerdict) -> &'static str {
    match verdict {
        tsox::EffectVerdict::Effectful => "has side effects",
        tsox::EffectVerdict::NoKnownEffects => "no known side effects",
        tsox::EffectVerdict::Unknown => "side effects unknown",
    }
}

/// The ranges of the top-level items of a file whose labels are in `names`: the code a change
/// reaches in that file.
fn affected_spans(text: &str, path: &Path, names: &[String]) -> Vec<Range> {
    let Ok(items) = tsox::inspect::items_of_source(text, &file_name_of(path)) else {
        return Vec::new();
    };
    let map = LineMap::new(text);
    items
        .iter()
        .filter(|item| names.contains(&item.label()))
        .map(|item| map.range(text, item.span.0 as usize, item.span.1 as usize))
        .collect()
}

/// How many of the error ranges lie entirely inside `span`.
fn errors_inside(found: &[Range], span: Range) -> usize {
    found
        .iter()
        .filter(|error| within(error.start, span) && within(error.end, span))
        .count()
}

fn within(point: Position, span: Range) -> bool {
    (span.start.line, span.start.character) <= (point.line, point.character)
        && (point.line, point.character) <= (span.end.line, span.end.character)
}

/// The lens for each top-level function of a file.
fn file_lenses(inner: &Inner, path: &Path, text: &str, uri: &str) -> Option<Vec<CodeLens>> {
    let items = tsox::inspect::items_of_source(text, &file_name_of(path)).ok()?;
    let lines = LineMap::new(text);
    Some(
        items
            .iter()
            .filter(|item| {
                matches!(item.kind, tsox::inspect::ItemKind::Function) && item.path.len() == 1
            })
            .map(|item| {
                let name = item.path[0].to_string();
                let reached = inner.reach_with_errors(path, &name);
                let files = reached.len();
                let errors: usize = reached.iter().map(|(_, _, errors)| errors).sum();
                let start = item.span.0 as usize;
                CodeLens {
                    range: lines.range(text, start, start),
                    command: Some(LspCommand {
                        title: lens_title(files, errors),
                        command: AFFECTED_COMMAND.to_owned(),
                        arguments: Some(vec![serde_json::json!(uri), serde_json::json!(name)]),
                    }),
                    data: None,
                }
            })
            .collect(),
    )
}

/// The words of a lens. A file count alone is shown when no other file has errors.
fn lens_title(files: usize, errors: usize) -> String {
    let files = match files {
        0 => return "affects no other file".to_owned(),
        1 => "affects 1 file".to_owned(),
        n => format!("affects {n} files"),
    };
    match errors {
        0 => files,
        1 => format!("{files} · 1 error in the affected code"),
        n => format!("{files} · {n} errors in the affected code"),
    }
}

/// The hover section for a top-level function's name: the files its change reaches, with the names
/// each must check again. Its range is the name.
fn affected_section(
    inner: &Inner,
    path: &Path,
    text: &str,
    offset: usize,
) -> Option<(String, (u32, u32))> {
    let items = tsox::inspect::items_of_source(text, &file_name_of(path)).ok()?;
    let item = items.iter().find(|item| {
        matches!(item.kind, tsox::inspect::ItemKind::Function)
            && item.path.len() == 1
            && item.span.0 as usize <= offset
            && offset < item.span.1 as usize
    })?;
    let name = item.path[0].to_string();
    let start = item.span.0 as usize;
    let at = text.get(start..)?.find(&name)? + start;
    let range = (at as u32, (at + name.len()) as u32);
    if !(range.0 as usize..=range.1 as usize).contains(&offset) {
        return None;
    }
    let reached = inner.reach_with_errors(path, &name);
    let title = lens_title(reached.len(), reached.iter().map(|(_, _, e)| e).sum());
    let summary = title.strip_prefix("affects ").unwrap_or(&title);
    let mut section = format!("**Affects** {summary}\n");
    for (file, names, _) in &reached {
        section.push_str(&format!("\n- `{}`: {}", file.display(), names.join(", ")));
    }
    Some((section, range))
}

fn file_name_of(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default()
}

impl Backend {
    /// Runs `work` off the async threads, on the stack the parser and checker need. A panic in
    /// it is an error answer for this request and nothing else.
    async fn blocking<T: Send + 'static>(
        &self,
        work: impl FnOnce(Arc<Inner>) -> T + Send + 'static,
    ) -> Result<T> {
        let inner = Arc::clone(&self.inner);
        tokio::task::spawn_blocking(move || tsox::with_deep_stack(move || work(inner)))
            .await
            .map_err(|error| {
                tracing::error!(%error, "a request failed");
                tower_lsp_server::jsonrpc::Error::internal_error()
            })
    }

    /// The open document a request names: its path and its text as it is now.
    fn document(&self, uri: &Uri) -> Option<(PathBuf, String)> {
        let path = uri_to_path(uri)?;
        let text = self
            .inner
            .documents()
            .get(&path)
            .map(|open| open.document.text.clone())?;
        Some((path, text))
    }

    /// The open document under a request's position: its path, its text as it is now, and
    /// the byte offset of the position in it.
    fn cursor(
        &self,
        uri: &Uri,
        position: tower_lsp_server::ls_types::Position,
    ) -> Option<(PathBuf, String, usize, i32)> {
        let path = uri_to_path(uri)?;
        let (text, version, offset) = self.inner.documents().get(&path).map(|open| {
            let document = &open.document;
            (
                document.text.clone(),
                document.version,
                document.lines.offset(&document.text, position),
            )
        })?;
        Some((path, text, offset, version))
    }
}

#[cfg(test)]
mod watch_tests {
    use super::*;

    #[test]
    fn git_and_package_sources_are_noise_but_declarations_are_not() {
        assert!(is_watch_noise(Path::new("/w/.git/hooks/x.ts")));
        assert!(is_watch_noise(Path::new("/w/node_modules/a/index.js")));
        assert!(!is_watch_noise(Path::new("/w/node_modules/a/index.d.ts")));
        assert!(!is_watch_noise(Path::new("/w/node_modules/a/package.json")));
        assert!(!is_watch_noise(Path::new("/w/src/a.ts")));
        assert!(is_config_file(Path::new("/w/tsconfig.build.json")));
        assert!(!is_config_file(Path::new("/w/package.json")));
    }

    #[cfg(feature = "experimental")]
    #[test]
    fn a_verdict_is_never_labelled_as_having_no_side_effects_unless_nothing_is_known() {
        assert_eq!(
            record_label(tsox::EffectVerdict::Effectful),
            "has side effects"
        );
        assert_eq!(
            record_label(tsox::EffectVerdict::NoKnownEffects),
            "no known side effects"
        );
        assert_eq!(
            record_label(tsox::EffectVerdict::Unknown),
            "side effects unknown"
        );
    }

    #[test]
    fn a_lens_names_the_files_and_the_errors_in_them() {
        assert_eq!(lens_title(0, 0), "affects no other file");
        assert_eq!(lens_title(1, 0), "affects 1 file");
        assert_eq!(lens_title(3, 0), "affects 3 files");
        assert_eq!(
            lens_title(3, 2),
            "affects 3 files · 2 errors in the affected code"
        );
        assert_eq!(
            lens_title(1, 1),
            "affects 1 file · 1 error in the affected code"
        );
    }

    #[test]
    fn only_errors_inside_the_affected_code_are_counted() {
        let at = |line, character| Position { line, character };
        let span = Range {
            start: at(2, 0),
            end: at(4, 1),
        };
        let inside = Range {
            start: at(3, 2),
            end: at(3, 9),
        };
        let elsewhere = Range {
            start: at(9, 2),
            end: at(9, 9),
        };
        assert_eq!(errors_inside(&[inside, elsewhere], span), 1);
        assert_eq!(errors_inside(&[elsewhere], span), 0);
    }
}
