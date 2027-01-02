//! One language server process for a Session workspace: stdio JSON-RPC, the
//! `initialize` handshake, and queries that open their document only for
//! their own request.
use super::{LspError, Operation};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
#[cfg(unix)]
use std::sync::atomic::AtomicU32;
use std::{
    collections::{BTreeMap, HashMap},
    path::PathBuf,
    process::Stdio,
    sync::{
        Arc, Mutex, Weak,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    process::{Child, ChildStderr, ChildStdin, ChildStdout, Command},
    sync::{oneshot, watch},
    time::{Instant, sleep_until, timeout},
};
use tokio_util::{sync::CancellationToken, task::TaskTracker};
use url::Url;

const MAX_MESSAGE_BYTES: usize = 16 * 1024 * 1024;
const MAX_HEADER_BYTES: u64 = 8 * 1024;
const STDERR_TAIL_BYTES: usize = 2 * 1024;
const INITIALIZE_TIMEOUT: Duration = Duration::from_secs(60);
const CANCEL_GRACE: Duration = Duration::from_secs(2);
const SHUTDOWN_GRACE: Duration = Duration::from_secs(2);
/// A message fits the pipe at once while the server reads its input; one
/// that still waits this long means the server stopped reading, and a
/// write that waited on would hold the input, and every later query and
/// the shutdown, forever.
const WRITE_LIMIT: Duration = Duration::from_secs(10);
const MAX_OPEN_DOCS: usize = 32;

/// What a server process runs with; a call whose launch differs replaces it.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Launch {
    pub id: String,
    pub command: String,
    pub args: Vec<String>,
    pub env: BTreeMap<String, String>,
    pub initialization_options: Option<Value>,
    /// The canonical workspace, the server's only workspace folder.
    pub root: PathBuf,
}

/// One query. The document goes to the server as `text`, so the answer is
/// for the file as it is on disk now.
pub(super) struct Query<'a> {
    pub operation: Operation,
    pub uri: &'a str,
    pub language: &'a str,
    pub text: &'a str,
    /// Zero-based line and UTF-16 character.
    pub position: (u64, u64),
}

pub(super) enum Answer {
    Locations(Vec<Location>),
    Hover(Option<String>),
    DocumentSymbols(Vec<Symbol>),
    Diagnostics(Vec<Diagnostic>),
    DiagnosticsPending,
    WorkspaceSymbols(Vec<WorkspaceSymbol>),
    CallHierarchy(Vec<CallHierarchyEdge>),
}

/// One caller (`incomingCalls`) or callee (`outgoingCalls`) edge.
pub(super) struct CallHierarchyEdge {
    pub name: String,
    pub kind: u64,
    pub detail: Option<String>,
    pub uri: String,
    pub line: u64,
    pub character: u64,
    pub call_sites: Vec<(u64, u64)>,
}

/// A workspace-wide symbol returned by `workspace/symbol`.
pub(super) struct WorkspaceSymbol {
    pub name: String,
    pub kind: u64,
    pub uri: String,
    pub line: u64,
    pub container_name: Option<String>,
}

/// The start of a result range, zero-based as the server sent it.
pub(super) struct Location {
    pub uri: String,
    pub line: u64,
    pub character: u64,
}

/// A document symbol reduced to what the compact outline prints.
pub(super) struct Symbol {
    pub name: String,
    pub kind: u64,
    pub start_line: u64,
    pub end_line: u64,
    pub selection_line: u64,
    pub selection_character: u64,
    pub children: Vec<Symbol>,
}

/// One diagnostic reduced to its position, severity, code, related context and message.
#[derive(Clone)]
pub(super) struct Diagnostic {
    pub line: u64,
    pub character: u64,
    pub severity: &'static str,
    pub code: Option<String>,
    pub source: Option<String>,
    pub related: Vec<(String, u64, String)>,
    pub message: String,
}

struct CachedDiagnostics {
    revision: u64,
    version: Option<u64>,
    received_at: Instant,
    items: Vec<Diagnostic>,
}

#[derive(Clone, Default)]
struct State {
    initialized: Option<Result<Initialized, LspError>>,
    report: Option<Report>,
    /// Why the transport ended, such as `exited (exit status: 1): <stderr>`.
    ended: Option<String>,
}

impl State {
    fn settled(&self) -> bool {
        self.ended.is_some()
            || match &self.initialized {
                None => false,
                Some(Err(_)) => true,
                Some(Ok(initialized)) => {
                    !initialized.waits_for_quiescence
                        || self.report.as_ref().is_some_and(|report| report.quiescent)
                }
            }
    }
}

#[derive(Clone)]
struct Initialized {
    capabilities: Value,
    waits_for_quiescence: bool,
}

/// The last `experimental/serverStatus` notification.
#[derive(Clone)]
struct Report {
    quiescent: bool,
    health: String,
    message: Option<String>,
}

enum Fault {
    /// The transport ended; the reason as in [`State::ended`].
    Ended(String),
    /// The send deadline expired before any bytes were written to stdin.
    Timeout,
    /// The server answered with a JSON-RPC error.
    Error { code: Option<i64>, message: String },
}

enum ExchangeFailure {
    Fault(Fault),
    Error(LspError),
}

type Reply = Result<Value, Fault>;

struct OpenDoc {
    version: i32,
    hash: [u8; 32],
    last_used: u64,
    synced_at_rev: u64,
    synced_at_time: Instant,
    disk_len: Option<u64>,
    disk_mtime: Option<std::time::SystemTime>,
}

struct DocGuard<'a> {
    server: &'a Server,
    uri: String,
}

impl Drop for DocGuard<'_> {
    fn drop(&mut self) {
        let mut in_flight = self.server.in_flight.lock().unwrap();
        if let Some(count) = in_flight.get_mut(&self.uri) {
            *count -= 1;
            if *count == 0 {
                in_flight.remove(&self.uri);
            }
        }
    }
}

pub(super) struct Server {
    pub launch: Launch,
    folder: Value,
    stdin: tokio::sync::Mutex<Option<ChildStdin>>,
    child: tokio::sync::Mutex<Child>,
    #[cfg(unix)]
    pid: AtomicU32,
    pending: Mutex<HashMap<u64, oneshot::Sender<Reply>>>,
    next_id: AtomicU64,
    state: watch::Sender<State>,
    stderr: Arc<Mutex<Vec<u8>>>,
    stderr_done: Mutex<Option<oneshot::Receiver<()>>>,
    documents: tokio::sync::Mutex<HashMap<String, OpenDoc>>,
    in_flight: Mutex<HashMap<String, usize>>,
    document_clock: AtomicU64,
    /// Latest pushed `textDocument/publishDiagnostics` per normalized URI key.
    diagnostics: Mutex<HashMap<String, CachedDiagnostics>>,
    diagnostics_clock: AtomicU64,
    diagnostics_changed: watch::Sender<u64>,
    /// Queries hold a read guard; `retire` waits with the write guard.
    turn: tokio::sync::RwLock<()>,
    stop_notify: tokio::sync::Notify,
    tasks: TaskTracker,
}

impl Server {
    /// Starts the process and its `initialize` handshake; queries wait for it.
    pub fn start(launch: Launch) -> Result<Arc<Self>, LspError> {
        let uri = Url::from_file_path(&launch.root).expect("a canonical workspace is absolute");
        let mut command = Command::new(&launch.command);
        command
            .args(&launch.args)
            .envs(&launch.env)
            .current_dir(&launch.root)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        #[cfg(unix)]
        command.process_group(0);
        let mut child = command.spawn().map_err(|error| {
            LspError::unavailable(if error.kind() == std::io::ErrorKind::NotFound {
                format!(
                    "{} is not installed: `{}` was not found.",
                    launch.id, launch.command
                )
            } else {
                format!(
                    "{} could not start `{}`: {error}.",
                    launch.id, launch.command
                )
            })
        })?;
        #[cfg(unix)]
        let pid = child.id().unwrap_or(0);
        let stdin = child.stdin.take().expect("piped stdin");
        let stdout = child.stdout.take().expect("piped stdout");
        let stderr = child.stderr.take().expect("piped stderr");
        let (drained, stderr_done) = oneshot::channel();
        let name = launch.root.file_name().map_or_else(
            || uri.to_string(),
            |name| name.to_string_lossy().into_owned(),
        );
        let server = Arc::new(Self {
            folder: json!({ "uri": uri.as_str(), "name": name }),
            launch,
            stdin: tokio::sync::Mutex::new(Some(stdin)),
            child: tokio::sync::Mutex::new(child),
            #[cfg(unix)]
            pid: AtomicU32::new(pid),
            pending: Mutex::default(),
            next_id: AtomicU64::new(1),
            state: watch::Sender::new(State::default()),
            stderr: Arc::default(),
            stderr_done: Mutex::new(Some(stderr_done)),
            documents: tokio::sync::Mutex::new(HashMap::new()),
            in_flight: Mutex::default(),
            document_clock: AtomicU64::new(0),
            diagnostics: Mutex::default(),
            diagnostics_clock: AtomicU64::new(0),
            diagnostics_changed: watch::Sender::new(0),
            turn: tokio::sync::RwLock::new(()),
            stop_notify: tokio::sync::Notify::new(),
            tasks: TaskTracker::new(),
        });
        server
            .tasks
            .spawn(drain(stderr, server.stderr.clone(), drained));
        server.tasks.spawn(read(Arc::downgrade(&server), stdout));
        server.tasks.spawn(server.clone().initialize());
        Ok(server)
    }

    /// Whether the process ended or never started; the next call replaces it.
    pub fn failed(&self) -> bool {
        let state = self.state.borrow();
        state.ended.is_some() || matches!(state.initialized, Some(Err(_)))
    }

    /// Whether the server has finished initializing (and reached quiescence if
    /// required) without ending or failing.
    pub fn is_ready(&self) -> bool {
        let state = self.state.borrow();
        state.settled() && state.ended.is_none() && matches!(state.initialized, Some(Ok(_)))
    }

    /// What a server that reports its health says while it is not `ok`.
    pub fn health(&self) -> Option<String> {
        let state = self.state.borrow();
        let report = state.report.as_ref()?;
        let message = report.message.as_deref()?;
        (report.health != "ok").then(|| format!("{}: {message}", self.launch.id))
    }

    pub async fn query(
        &self,
        query: &Query<'_>,
        deadline: Instant,
        cancel: &CancellationToken,
    ) -> Result<Answer, LspError> {
        let id = &self.launch.id;
        let _turn = tokio::select! {
            turn = self.turn.read() => turn,
            () = sleep_until(deadline) => {
                return Err(LspError::timeout(format!("{id} is still busy with an earlier query.")));
            }
            () = cancel.cancelled() => return Err(LspError::cancelled()),
        };
        let initialized = self.ready(deadline, cancel).await?;
        let operation = query.operation;
        if matches!(
            initialized.capabilities.get(operation.capability()),
            None | Some(Value::Null | Value::Bool(false))
        ) {
            return Err(LspError::unsupported(format!(
                "{id} does not support {}.",
                operation.name()
            )));
        }
        let (_doc_guard, _, _, _, _) = self.sync_document(query, deadline, cancel).await?;
        let document = json!({ "uri": query.uri });
        let mut params = json!({ "textDocument": document });
        if operation.needs_position() {
            params["position"] = json!({ "line": query.position.0, "character": query.position.1 });
        }
        if operation == Operation::FindReferences {
            params["context"] = json!({ "includeDeclaration": true });
        }
        if matches!(operation, Operation::IncomingCalls | Operation::OutgoingCalls) {
            let prepared = self
                .exchange("textDocument/prepareCallHierarchy", params, deadline, cancel)
                .await?;
            let first_item = match prepared {
                Value::Array(mut items) if !items.is_empty() => items.remove(0),
                Value::Object(_) => prepared,
                Value::Null | Value::Array(_) => return Ok(Answer::CallHierarchy(Vec::new())),
                _ => {
                    return Err(LspError::failed(format!(
                        "{id} sent a malformed prepareCallHierarchy result."
                    )));
                }
            };
            let calls = self
                .exchange(
                    operation.method(),
                    json!({ "item": first_item }),
                    deadline,
                    cancel,
                )
                .await?;
            let edges = parse_call_hierarchy_edges(operation, calls).ok_or_else(|| {
                LspError::failed(format!(
                    "{id} sent a malformed {} result.",
                    operation.name()
                ))
            })?;
            return Ok(Answer::CallHierarchy(edges));
        }
        let outcome = self
            .exchange(operation.method(), params, deadline, cancel)
            .await;
        normalize(operation, outcome?).ok_or_else(|| {
            LspError::failed(format!(
                "{id} sent a malformed {} result.",
                operation.name()
            ))
        })
    }

    pub async fn query_or_diagnostics(
        &self,
        query: &Query<'_>,
        deadline: Instant,
        cancel: &CancellationToken,
    ) -> Result<Answer, LspError> {
        if query.operation == Operation::Diagnostics {
            self.diagnostics(query, deadline, cancel).await
        } else {
            self.query(query, deadline, cancel).await
        }
    }

    /// Current diagnostics for the query's document: pulls directly when the
    /// server declares `diagnosticProvider`, otherwise waits for a fresh
    /// `textDocument/publishDiagnostics` matching the document's version.
    pub async fn diagnostics(
        &self,
        query: &Query<'_>,
        deadline: Instant,
        cancel: &CancellationToken,
    ) -> Result<Answer, LspError> {
        self.diagnostics_inner(query, deadline, cancel, true).await
    }

    /// Best-effort diagnostics (e.g. post-edit hooks): on timeout, cancels the
    /// pull request without tearing down a warm, healthy language server.
    pub async fn diagnostics_best_effort(
        &self,
        query: &Query<'_>,
        deadline: Instant,
        cancel: &CancellationToken,
    ) -> Result<Answer, LspError> {
        self.diagnostics_inner(query, deadline, cancel, false).await
    }

    async fn diagnostics_inner(
        &self,
        query: &Query<'_>,
        deadline: Instant,
        cancel: &CancellationToken,
        stop_on_cancel_timeout: bool,
    ) -> Result<Answer, LspError> {
        let id = &self.launch.id;
        let _turn = tokio::select! {
            turn = self.turn.read() => turn,
            () = sleep_until(deadline) => {
                return Err(LspError::timeout(format!("{id} is still busy with an earlier query.")));
            }
            () = cancel.cancelled() => return Err(LspError::cancelled()),
        };
        let initialized = self.ready(deadline, cancel).await?;
        let key = diagnostics_key(query.uri);
        let mut changed = self.diagnostics_changed.subscribe();
        let (_doc_guard, doc_changed, doc_version, synced_at_rev, synced_at_time) =
            self.sync_document(query, deadline, cancel).await?;
        let supports_pull = !matches!(
            initialized.capabilities.get("diagnosticProvider"),
            None | Some(Value::Null | Value::Bool(false))
        );
        if supports_pull {
            let mut attempt = 0u8;
            let outcome = loop {
                match self
                    .exchange_raw(
                        "textDocument/diagnostic",
                        json!({ "textDocument": { "uri": query.uri } }),
                        deadline,
                        cancel,
                        stop_on_cancel_timeout,
                    )
                    .await
                {
                    Ok(value) => break value,
                    Err(ExchangeFailure::Fault(Fault::Error {
                        code: Some(-32801 | -32802),
                        ..
                    })) => {
                        let backoff = Duration::from_millis(150 * u64::from(attempt + 1));
                        if attempt >= 2 || Instant::now() + backoff >= deadline {
                            return Ok(Answer::DiagnosticsPending);
                        }
                        attempt += 1;
                        tokio::select! {
                            () = tokio::time::sleep(backoff) => {}
                            () = sleep_until(deadline) => return Ok(Answer::DiagnosticsPending),
                            () = cancel.cancelled() => return Err(LspError::cancelled()),
                        }
                    }
                    Err(ExchangeFailure::Fault(fault)) => return Err(self.failure(fault)),
                    Err(ExchangeFailure::Error(error)) => return Err(error),
                }
            };
            let mut diagnostics = if outcome.get("kind").and_then(Value::as_str) == Some("unchanged")
            {
                self.fresh_diagnostics(&key, synced_at_rev, doc_version, synced_at_time)
                    .unwrap_or_default()
            } else {
                let parsed = report_diagnostics(&outcome).ok_or_else(|| {
                    LspError::failed(format!("{id} sent a malformed diagnostics result."))
                })?;
                let mut merged = parsed;
                if let Some(pushed) =
                    self.fresh_diagnostics(&key, synced_at_rev, doc_version, synced_at_time)
                {
                    merge_diagnostics(&mut merged, pushed);
                }
                merged
            };
            // `rust-analyzer` advertises pull diagnostics (fast syntax/native
            // checks) while checkOnSave (`cargo check`) arrives asynchronously
            // via `publishDiagnostics`. When the document changed and pull
            // found no errors, wait briefly for pushed compiler diagnostics.
            if doc_changed
                && self.launch.id == "rust-analyzer"
                && !diagnostics.iter().any(|d| d.severity == "error")
            {
                let push_wait = (Instant::now() + Duration::from_millis(1_200)).min(deadline);
                let mut before = *changed.borrow();
                loop {
                    if let Some(pushed) =
                        self.fresh_diagnostics(&key, synced_at_rev, doc_version, synced_at_time)
                    {
                        merge_diagnostics(&mut diagnostics, pushed);
                        break;
                    }
                    if Instant::now() >= push_wait {
                        break;
                    }
                    let waited = tokio::select! {
                        biased;
                        () = cancel.cancelled() => return Err(LspError::cancelled()),
                        waited = changed.wait_for(|revision| *revision != before) => waited,
                        () = sleep_until(push_wait) => break,
                    };
                    let Ok(revision) = waited else {
                        break;
                    };
                    before = *revision;
                }
            }
            return Ok(Answer::Diagnostics(diagnostics));
        }
        if let Some(diagnostics) =
            self.fresh_diagnostics(&key, synced_at_rev, doc_version, synced_at_time)
        {
            return Ok(Answer::Diagnostics(diagnostics));
        }
        // Push-only servers publish asynchronously after didOpen/didChange.
        // Wait up to 2.2s for a fresh notification whose version is at least
        // `doc_version` and whose revision is strictly newer than sync time.
        let wait_until = (Instant::now() + Duration::from_millis(2_200)).min(deadline);
        let mut before = *changed.borrow();
        loop {
            if let Some(diagnostics) =
                self.fresh_diagnostics(&key, synced_at_rev, doc_version, synced_at_time)
            {
                return Ok(Answer::Diagnostics(diagnostics));
            }
            if Instant::now() >= wait_until {
                break;
            }
            let waited = tokio::select! {
                biased;
                () = cancel.cancelled() => return Err(LspError::cancelled()),
                waited = changed.wait_for(|revision| *revision != before) => waited,
                () = sleep_until(wait_until) => break,
            };
            let Ok(revision) = waited else {
                break;
            };
            before = *revision;
        }
        Ok(Answer::DiagnosticsPending)
    }

    /// Warms up the server by completing `initialize` and sending `didOpen`+`didSave`
    /// for the triggering file so tsserver/rust-analyzer immediately index the project.
    pub async fn warm_open(
        &self,
        uri: &str,
        language: &str,
        text: &str,
        deadline: Instant,
        cancel: &CancellationToken,
    ) {
        let _turn = tokio::select! {
            turn = self.turn.read() => turn,
            () = sleep_until(deadline) => return,
            () = cancel.cancelled() => return,
        };
        if self.ready(deadline, cancel).await.is_err() {
            return;
        }
        let query = Query {
            operation: Operation::Diagnostics,
            uri,
            language,
            text,
            position: (0, 0),
        };
        let _ = self.sync_document(&query, deadline, cancel).await;
    }

    /// Queries `workspace/symbol` across this already-running server.
    pub async fn workspace_symbols(
        &self,
        query: &str,
        deadline: Instant,
        cancel: &CancellationToken,
    ) -> Result<Answer, LspError> {
        let id = &self.launch.id;
        let _turn = tokio::select! {
            turn = self.turn.read() => turn,
            () = sleep_until(deadline) => {
                return Err(LspError::timeout(format!("{id} is still busy with an earlier query.")));
            }
            () = cancel.cancelled() => return Err(LspError::cancelled()),
        };
        let initialized = self.ready(deadline, cancel).await?;
        let supported = !matches!(
            initialized.capabilities.get("workspaceSymbolProvider"),
            None | Some(Value::Null | Value::Bool(false))
        );
        if !supported {
            return Err(LspError::unavailable(format!(
                "{id} does not advertise workspaceSymbol."
            )));
        }
        let outcome = self
            .exchange(
                "workspace/symbol",
                json!({ "query": query }),
                deadline,
                cancel,
            )
            .await?;
        let parsed = parse_workspace_symbols(outcome).ok_or_else(|| {
            LspError::failed(format!("{id} sent a malformed workspaceSymbol result."))
        })?;
        Ok(Answer::WorkspaceSymbols(parsed))
    }

    fn store_diagnostics(&self, key: String, version: Option<u64>, items: Vec<Diagnostic>) {
        const MAX_DIAGNOSTICS_URIS: usize = 512;
        let revision = self.diagnostics_clock.fetch_add(1, Ordering::Relaxed) + 1;
        let mut diagnostics = self
            .diagnostics
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        diagnostics.insert(
            key,
            CachedDiagnostics {
                revision,
                version,
                received_at: Instant::now(),
                items,
            },
        );
        if diagnostics.len() > MAX_DIAGNOSTICS_URIS {
            let open_keys: std::collections::HashSet<String> = self
                .documents
                .try_lock()
                .map(|docs| docs.keys().map(|uri| diagnostics_key(uri)).collect())
                .unwrap_or_default();
            let over = diagnostics.len() - MAX_DIAGNOSTICS_URIS;
            let mut candidates: Vec<(bool, u64, String)> = diagnostics
                .iter()
                .map(|(k, v)| (open_keys.contains(k), v.revision, k.clone()))
                .collect();
            candidates.sort_by_key(|(is_open, rev, _)| (*is_open, *rev));
            for (_, _, evict_key) in candidates.into_iter().take(over) {
                diagnostics.remove(&evict_key);
            }
        }
        drop(diagnostics);
        self.diagnostics_changed
            .send_modify(|revision| *revision = revision.wrapping_add(1));
    }

    fn fresh_diagnostics(
        &self,
        key: &str,
        after_rev: u64,
        min_doc_version: u64,
        synced_at_time: Instant,
    ) -> Option<Vec<Diagnostic>> {
        let diagnostics = self
            .diagnostics
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let entry = diagnostics.get(key)?;
        if entry.revision <= after_rev {
            return None;
        }
        if entry
            .version
            .is_some_and(|version| version < min_doc_version)
        {
            return None;
        }
        // Unversioned pushes from rust-analyzer flycheck that arrive within
        // 120ms of a document edit are almost always from the previous check.
        if entry.version.is_none()
            && self.launch.id == "rust-analyzer"
            && entry.received_at.saturating_duration_since(synced_at_time)
                < Duration::from_millis(120)
        {
            return None;
        }
        Some(entry.items.clone())
    }

    fn cached_diagnostics_rev(&self, key: &str) -> u64 {
        let diagnostics = self
            .diagnostics
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        diagnostics.get(key).map_or(0, |entry| entry.revision)
    }

    async fn sync_document(
        &self,
        query: &Query<'_>,
        deadline: Instant,
        cancel: &CancellationToken,
    ) -> Result<(DocGuard<'_>, bool, u64, u64, Instant), LspError> {
        let hash: [u8; 32] = Sha256::digest(query.text.as_bytes()).into();
        let (disk_len, disk_mtime) = Url::parse(query.uri)
            .ok()
            .and_then(|u| u.to_file_path().ok())
            .and_then(|p| std::fs::metadata(p).ok())
            .map(|m| (Some(m.len()), m.modified().ok()))
            .unwrap_or((None, None));
        let key = diagnostics_key(query.uri);
        let mut documents = tokio::select! {
            biased;
            () = cancel.cancelled() => return Err(LspError::cancelled()),
            () = sleep_until(deadline) => {
                return Err(LspError::timeout(format!(
                    "{} is still busy updating its documents.",
                    self.launch.id
                )));
            }
            documents = self.documents.lock() => documents,
        };
        // Reconcile other open documents whose disk contents changed outside
        // this query (e.g. via `exec`, formatter, or git) so the language
        // server never type-checks against stale in-memory buffers.
        let other_uris: Vec<(String, Option<u64>, Option<std::time::SystemTime>, [u8; 32], i32)> = {
            let in_flight = self.in_flight.lock().unwrap();
            documents
                .iter()
                .filter(|(uri, _)| {
                    uri.as_str() != query.uri && in_flight.get(*uri).copied().unwrap_or(0) == 0
                })
                .map(|(uri, doc)| (uri.clone(), doc.disk_len, doc.disk_mtime, doc.hash, doc.version))
                .collect()
        };
        // Snapshot diagnostics baseline for `query.uri` BEFORE syncing other
        // documents so a fast LSP that publishes updated diagnostics while
        // `other_uri`'s didChange/didSave is in flight is still treated as fresh.
        let pre_workspace_rev = self.cached_diagnostics_rev(&key);
        let pre_workspace_time = Instant::now();
        let mut workspace_changed = false;
        for (other_uri, prev_len, prev_mtime, prev_hash, prev_version) in other_uris {
            if cancel.is_cancelled() {
                return Err(LspError::cancelled());
            }
            if Instant::now() >= deadline {
                break;
            }
            let Some(other_path) = Url::parse(&other_uri).ok().and_then(|u| u.to_file_path().ok())
            else {
                continue;
            };
            enum ReconcileDisk {
                Close,
                Skip,
                Unchanged {
                    len: Option<u64>,
                    mtime: Option<std::time::SystemTime>,
                },
                Changed {
                    text: String,
                    hash: [u8; 32],
                    len: Option<u64>,
                    mtime: Option<std::time::SystemTime>,
                },
            }
            let root = self.launch.root.clone();
            let handle = tokio::task::spawn_blocking(move || {
                use std::io::{ErrorKind, Read as _};
                let canon_root = std::fs::canonicalize(&root).unwrap_or(root);
                let canon_path = match std::fs::canonicalize(&other_path) {
                    Ok(path) => path,
                    Err(err) if err.kind() == ErrorKind::NotFound => return ReconcileDisk::Close,
                    Err(_) => return ReconcileDisk::Skip,
                };
                if !canon_path.starts_with(&canon_root) {
                    return ReconcileDisk::Close;
                }
                let meta = match std::fs::metadata(&canon_path) {
                    Ok(meta) => meta,
                    Err(err) if err.kind() == ErrorKind::NotFound => return ReconcileDisk::Close,
                    Err(_) => return ReconcileDisk::Skip,
                };
                if !meta.is_file() || meta.len() > super::MAX_DOCUMENT_BYTES {
                    return ReconcileDisk::Close;
                }
                let cur_len = Some(meta.len());
                let cur_mtime = meta.modified().ok();
                if cur_len == prev_len && cur_mtime == prev_mtime {
                    return ReconcileDisk::Unchanged {
                        len: cur_len,
                        mtime: cur_mtime,
                    };
                }
                let file = match std::fs::File::open(&canon_path) {
                    Ok(file) => file,
                    Err(err) if err.kind() == ErrorKind::NotFound => return ReconcileDisk::Close,
                    Err(_) => return ReconcileDisk::Skip,
                };
                let mut bytes = Vec::with_capacity(
                    (meta.len().min(super::MAX_DOCUMENT_BYTES) as usize).min(256 * 1024),
                );
                if file
                    .take(super::MAX_DOCUMENT_BYTES + 1)
                    .read_to_end(&mut bytes)
                    .is_err()
                {
                    return ReconcileDisk::Skip;
                }
                if bytes.len() as u64 > super::MAX_DOCUMENT_BYTES {
                    return ReconcileDisk::Close;
                }
                let Ok(text) = String::from_utf8(bytes) else {
                    return ReconcileDisk::Close;
                };
                let new_hash: [u8; 32] = Sha256::digest(text.as_bytes()).into();
                if new_hash == prev_hash {
                    ReconcileDisk::Unchanged {
                        len: cur_len,
                        mtime: cur_mtime,
                    }
                } else {
                    ReconcileDisk::Changed {
                        text,
                        hash: new_hash,
                        len: cur_len,
                        mtime: cur_mtime,
                    }
                }
            });
            let disk = tokio::select! {
                biased;
                () = cancel.cancelled() => return Err(LspError::cancelled()),
                () = sleep_until(deadline) => break,
                res = handle => res.unwrap_or(ReconcileDisk::Skip),
            };
            match disk {
                ReconcileDisk::Skip => {}
                ReconcileDisk::Close => {
                    if self
                        .notify_before(
                            "textDocument/didClose",
                            json!({ "textDocument": { "uri": other_uri } }),
                            Some(deadline),
                        )
                        .await
                        .is_ok()
                    {
                        documents.remove(&other_uri);
                        self.diagnostics
                            .lock()
                            .unwrap_or_else(|error| error.into_inner())
                            .remove(&diagnostics_key(&other_uri));
                        workspace_changed = true;
                    }
                }
                ReconcileDisk::Unchanged { len, mtime } => {
                    if let Some(doc) = documents.get_mut(&other_uri) {
                        doc.disk_len = len;
                        doc.disk_mtime = mtime;
                    }
                }
                ReconcileDisk::Changed {
                    text,
                    hash: new_hash,
                    len: cur_len,
                    mtime: cur_mtime,
                } => {
                    let next_version = prev_version.saturating_add(1);
                    let other_key = diagnostics_key(&other_uri);
                    let rev = self.cached_diagnostics_rev(&other_key);
                    let sync_time = Instant::now();
                    if self
                        .notify_before(
                            "textDocument/didChange",
                            json!({
                                "textDocument": { "uri": other_uri, "version": next_version },
                                "contentChanges": [{ "text": text }],
                            }),
                            Some(deadline),
                        )
                        .await
                        .is_ok()
                    {
                        // Notify didSave too so checkOnSave servers
                        // (e.g. rust-analyzer) re-run cross-file checks.
                        let _ = self
                            .notify_before(
                                "textDocument/didSave",
                                json!({
                                    "textDocument": { "uri": other_uri },
                                    "text": text,
                                }),
                                Some(deadline),
                            )
                            .await;
                        if let Some(doc) = documents.get_mut(&other_uri) {
                            doc.version = next_version;
                            doc.hash = new_hash;
                            doc.synced_at_rev = rev;
                            doc.synced_at_time = sync_time;
                            doc.disk_len = cur_len;
                            doc.disk_mtime = cur_mtime;
                        }
                        workspace_changed = true;
                    }
                }
            }
        }
        let guard = {
            let mut in_flight = self.in_flight.lock().unwrap();
            *in_flight.entry(query.uri.to_owned()).or_insert(0) += 1;
            DocGuard {
                server: self,
                uri: query.uri.to_owned(),
            }
        };
        let last_used = self.document_clock.fetch_add(1, Ordering::Relaxed) + 1;
        if let Some(document) = documents.get_mut(query.uri) {
            document.last_used = last_used;
            document.disk_len = disk_len;
            document.disk_mtime = disk_mtime;
            if document.hash == hash {
                if workspace_changed {
                    document.synced_at_rev = pre_workspace_rev;
                    document.synced_at_time = pre_workspace_time;
                    return Ok((
                        guard,
                        true,
                        u64::try_from(document.version).unwrap_or(0),
                        pre_workspace_rev,
                        pre_workspace_time,
                    ));
                }
                return Ok((
                    guard,
                    false,
                    u64::try_from(document.version).unwrap_or(0),
                    document.synced_at_rev,
                    document.synced_at_time,
                ));
            }
            let version = document
                .version
                .checked_add(1)
                .expect("document version overflow");
            let synced_at_rev = self.cached_diagnostics_rev(&key);
            let synced_at_time = Instant::now();
            self.notify_before(
                "textDocument/didChange",
                json!({
                    "textDocument": { "uri": query.uri, "version": version },
                    "contentChanges": [{ "text": query.text }],
                }),
                Some(deadline),
            )
            .await
            .map_err(|fault| self.failure(fault))?;
            // Synced text changed on disk; send didSave so servers like
            // rust-analyzer (`checkOnSave: true`) run real checks.
            let _ = self
                .notify_before(
                    "textDocument/didSave",
                    json!({
                        "textDocument": { "uri": query.uri },
                        "text": query.text,
                    }),
                    Some(deadline),
                )
                .await;
            document.version = version;
            document.hash = hash;
            document.synced_at_rev = synced_at_rev;
            document.synced_at_time = synced_at_time;
            return Ok((
                guard,
                true,
                u64::try_from(version).unwrap_or(0),
                synced_at_rev,
                synced_at_time,
            ));
        }
        if documents.len() >= MAX_OPEN_DOCS {
            let oldest = {
                let in_flight = self.in_flight.lock().unwrap();
                documents
                    .iter()
                    .filter(|(uri, _)| in_flight.get(*uri).copied().unwrap_or(0) == 0)
                    .min_by_key(|(_, document)| document.last_used)
                    .map(|(uri, _)| uri.clone())
            };
            if let Some(oldest) = oldest {
                self.notify_before(
                    "textDocument/didClose",
                    json!({ "textDocument": { "uri": oldest } }),
                    Some(deadline),
                )
                .await
                .map_err(|fault| self.failure(fault))?;
                documents.remove(&oldest);
                self.diagnostics
                    .lock()
                    .unwrap_or_else(|error| error.into_inner())
                    .remove(&diagnostics_key(&oldest));
            }
        }
        let synced_at_rev = self.cached_diagnostics_rev(&key);
        let synced_at_time = Instant::now();
        self.notify_before(
            "textDocument/didOpen",
            json!({ "textDocument": {
                "uri": query.uri,
                "languageId": query.language,
                "version": 1,
                "text": query.text,
            }}),
            Some(deadline),
        )
        .await
        .map_err(|fault| self.failure(fault))?;
        if matches!(query.operation, Operation::Diagnostics) {
            let _ = self
                .notify_before(
                    "textDocument/didSave",
                    json!({
                        "textDocument": { "uri": query.uri },
                        "text": query.text,
                    }),
                    Some(deadline),
                )
                .await;
        }
        documents.insert(
            query.uri.to_owned(),
            OpenDoc {
                version: 1,
                hash,
                last_used,
                synced_at_rev,
                synced_at_time,
                disk_len,
                disk_mtime,
            },
        );
        Ok((guard, true, 1, synced_at_rev, synced_at_time))
    }

    /// Asks the server to shut down and exit, then stops the process if it
    /// does not.
    pub async fn shutdown(&self) {
        if !self.failed() {
            let open: Vec<String> = {
                let mut documents = self.documents.lock().await;
                documents.drain().map(|(uri, _)| uri).collect()
            };
            for uri in open {
                let _ = self
                    .notify(
                        "textDocument/didClose",
                        json!({ "textDocument": { "uri": uri } }),
                    )
                    .await;
            }
            if let Ok((_, reply)) = self.request("shutdown", Value::Null, None).await
                && timeout(SHUTDOWN_GRACE, reply).await.is_ok()
            {
                let _ = self.notify("exit", Value::Null).await;
            }
        }
        self.stdin.lock().await.take();
        {
            let mut child = self.child.lock().await;
            let exited = tokio::select! {
                res = timeout(SHUTDOWN_GRACE, child.wait()) => res.is_ok(),
                _ = self.stop_notify.notified() => false,
            };
            if exited {
                #[cfg(unix)]
                let _ = self.take_pid();
            } else {
                self.kill_unreaped_child(&mut child);
                let _ = child.kill().await;
            }
        }
        self.tasks.close();
        let _ = timeout(SHUTDOWN_GRACE, self.tasks.wait()).await;
    }

    /// [`Self::shutdown`] after the query in progress, if any.
    pub async fn retire(&self) {
        let _turn = self.turn.write().await;
        self.shutdown().await;
    }

    async fn initialize(self: Arc<Self>) {
        let params = json!({
            "processId": std::process::id(),
            "clientInfo": { "name": "lacus", "version": env!("CARGO_PKG_VERSION") },
            "rootUri": self.folder["uri"],
            "workspaceFolders": [self.folder],
            "capabilities": client_capabilities(),
            "initializationOptions": self.launch.initialization_options,
        });
        let outcome = match timeout(INITIALIZE_TIMEOUT, self.call("initialize", params)).await {
            Ok(Ok(result)) => self.initialized(result).await,
            Ok(Err(Fault::Ended(reason))) => Err(reason),
            Ok(Err(Fault::Timeout)) => Err("timed out sending initialize".into()),
            Ok(Err(Fault::Error { message, .. })) => Err(format!("refused to initialize: {message}")),
            Err(_) => Err(format!(
                "did not answer initialize within {} seconds",
                INITIALIZE_TIMEOUT.as_secs()
            )),
        };
        let outcome = outcome.map_err(|reason| {
            LspError::unavailable(format!("{} could not start: {reason}", self.launch.id))
        });
        self.state
            .send_modify(|state| state.initialized = Some(outcome));
    }

    async fn initialized(&self, result: Value) -> Result<Initialized, String> {
        let capabilities = result
            .get("capabilities")
            .filter(|capabilities| capabilities.is_object())
            .cloned()
            .ok_or("answered initialize without capabilities")?;
        if let Some(encoding) = capabilities.get("positionEncoding").and_then(Value::as_str)
            && encoding != "utf-16"
        {
            return Err(format!(
                "chose the {encoding} position encoding, and Lacus sends utf-16"
            ));
        }
        self.notify("initialized", json!({}))
            .await
            .map_err(|fault| match fault {
                Fault::Ended(reason) | Fault::Error { message: reason, .. } => reason,
                Fault::Timeout => "timed out sending initialized".into(),
            })?;
        Ok(Initialized {
            capabilities,
            waits_for_quiescence: result.pointer("/serverInfo/name").and_then(Value::as_str)
                == Some("rust-analyzer"),
        })
    }

    async fn ready(
        &self,
        deadline: Instant,
        cancel: &CancellationToken,
    ) -> Result<Initialized, LspError> {
        let id = &self.launch.id;
        let mut state = self.state.subscribe();
        let state = tokio::select! {
            state = state.wait_for(State::settled) => {
                state.expect("the server keeps its state sender").clone()
            }
            () = sleep_until(deadline) => {
                let starting = self.state.borrow().initialized.is_none();
                return Err(LspError::timeout(if starting {
                    format!("{id} is still starting; try again shortly.")
                } else {
                    format!("{id} is still loading the workspace; try again shortly.")
                }));
            }
            () = cancel.cancelled() => return Err(LspError::cancelled()),
        };
        match (state.initialized, state.ended) {
            (Some(Err(error)), _) => Err(error),
            (None, Some(reason)) => Err(LspError::unavailable(format!(
                "{id} could not start: {reason}"
            ))),
            (Some(Ok(_)), Some(reason)) => Err(LspError::failed(format!("{id} {reason}"))),
            (Some(Ok(initialized)), None) => Ok(initialized),
            (None, None) => unreachable!("a settled state is initialized or ended"),
        }
    }

    /// Sends one request and waits for its reply; on cancellation or the
    /// deadline it cancels the request and stops a server that keeps working
    /// on it, so a later query never overlaps it.
    async fn exchange(
        &self,
        method: &str,
        params: Value,
        deadline: Instant,
        cancel: &CancellationToken,
    ) -> Result<Value, LspError> {
        self.exchange_inner(method, params, deadline, cancel, true)
            .await
    }

    async fn exchange_inner(
        &self,
        method: &str,
        params: Value,
        deadline: Instant,
        cancel: &CancellationToken,
        stop_on_cancel_timeout: bool,
    ) -> Result<Value, LspError> {
        self.exchange_raw(method, params, deadline, cancel, stop_on_cancel_timeout)
            .await
            .map_err(|failure| match failure {
                ExchangeFailure::Fault(fault) => self.failure(fault),
                ExchangeFailure::Error(error) => error,
            })
    }

    async fn exchange_raw(
        &self,
        method: &str,
        params: Value,
        deadline: Instant,
        cancel: &CancellationToken,
        stop_on_cancel_timeout: bool,
    ) -> Result<Value, ExchangeFailure> {
        let (request, mut reply) = self
            .request(method, params, Some(deadline))
            .await
            .map_err(ExchangeFailure::Fault)?;
        let stopped = tokio::select! {
            reply = &mut reply => {
                return reply
                    .unwrap_or_else(|_| Err(self.fault()))
                    .map_err(ExchangeFailure::Fault);
            }
            () = sleep_until(deadline) => {
                LspError::timeout(format!("{} did not answer in time.", self.launch.id))
            }
            () = cancel.cancelled() => LspError::cancelled(),
        };
        // Use a fresh cancel grace window rather than the already-expired query
        // deadline; otherwise `send` sees `limit == 0` and immediately kills a
        // warm language server on every timed-out request.
        let cancel_deadline = Instant::now() + CANCEL_GRACE;
        let _ = self
            .notify_before(
                "$/cancelRequest",
                json!({ "id": request }),
                Some(cancel_deadline),
            )
            .await;
        if stop_on_cancel_timeout {
            if timeout(CANCEL_GRACE, reply).await.is_err() {
                self.pending.lock().unwrap().remove(&request);
                self.stop("stopped answering a cancelled request");
            }
        } else {
            self.pending.lock().unwrap().remove(&request);
        }
        Err(ExchangeFailure::Error(stopped))
    }

    async fn call(&self, method: &str, params: Value) -> Reply {
        let (_, reply) = self.request(method, params, None).await?;
        reply.await.unwrap_or_else(|_| Err(self.fault()))
    }

    async fn request(
        &self,
        method: &str,
        params: Value,
        deadline: Option<Instant>,
    ) -> Result<(u64, oneshot::Receiver<Reply>), Fault> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (sender, reply) = oneshot::channel();
        self.pending.lock().unwrap().insert(id, sender);
        let mut message = json!({ "jsonrpc": "2.0", "id": id, "method": method });
        if !params.is_null() {
            message["params"] = params;
        }
        if let Err(fault) = self.send(&message, deadline).await {
            self.pending.lock().unwrap().remove(&id);
            return Err(fault);
        }
        Ok((id, reply))
    }

    async fn notify(&self, method: &str, params: Value) -> Result<(), Fault> {
        self.notify_before(method, params, None).await
    }

    async fn notify_before(
        &self,
        method: &str,
        params: Value,
        deadline: Option<Instant>,
    ) -> Result<(), Fault> {
        let mut message = json!({ "jsonrpc": "2.0", "method": method });
        if !params.is_null() {
            message["params"] = params;
        }
        self.send(&message, deadline).await
    }

    async fn send(&self, message: &Value, deadline: Option<Instant>) -> Result<(), Fault> {
        let body = serde_json::to_vec(message).expect("JSON values serialize");
        let mut stdin = self.stdin.lock().await;
        let Some(pipe) = stdin.as_mut() else {
            return Err(self.fault());
        };
        let limit = deadline.map_or(WRITE_LIMIT, |deadline| {
            WRITE_LIMIT.min(deadline.saturating_duration_since(Instant::now()))
        });
        if limit.is_zero() {
            return Err(Fault::Timeout);
        }
        let written = timeout(limit, async {
            pipe.write_all(format!("Content-Length: {}\r\n\r\n", body.len()).as_bytes())
                .await?;
            pipe.write_all(&body).await?;
            pipe.flush().await
        })
        .await
        .map_err(|_| ());
        match written {
            Ok(Ok(())) => Ok(()),
            Ok(Err(error)) => {
                stdin.take();
                drop(stdin);
                self.stop(&format!("stopped reading its input ({error})"));
                Err(self.fault())
            }
            Err(()) => {
                // A half-written message leaves the stream unusable.
                stdin.take();
                drop(stdin);
                self.stop("stopped reading its input");
                Err(self.fault())
            }
        }
    }

    fn receive(self: Arc<Self>, message: Value) {
        match (
            message.get("method").and_then(Value::as_str),
            message.get("id"),
        ) {
            (Some(method), Some(id)) => {
                let reply = match self.answer(method, message.get("params")) {
                    Some(result) => json!({ "jsonrpc": "2.0", "id": id, "result": result }),
                    None => json!({ "jsonrpc": "2.0", "id": id, "error": {
                        "code": -32601,
                        "message": format!("Lacus does not handle {method}"),
                    }}),
                };
                let server = self.clone();
                self.tasks.spawn(async move {
                    let _ = server.send(&reply, None).await;
                });
            }
            (Some("experimental/serverStatus"), None) => {
                let params = message.get("params");
                let field = |name: &str| params.and_then(|params| params.get(name));
                let report = Report {
                    quiescent: field("quiescent").and_then(Value::as_bool) == Some(true),
                    health: field("health")
                        .and_then(Value::as_str)
                        .unwrap_or("ok")
                        .to_owned(),
                    message: field("message").and_then(Value::as_str).map(str::to_owned),
                };
                self.state.send_modify(|state| state.report = Some(report));
            }
            (Some("textDocument/publishDiagnostics"), None) => {
                let params = message.get("params");
                let uri = params
                    .and_then(|params| params.get("uri"))
                    .and_then(Value::as_str);
                let items = params
                    .and_then(|params| params.get("diagnostics"))
                    .and_then(Value::as_array);
                let version = params
                    .and_then(|params| params.get("version"))
                    .and_then(Value::as_u64);
                if let (Some(uri), Some(items)) = (uri, items) {
                    let diagnostics: Vec<Diagnostic> =
                        items.iter().filter_map(parse_diagnostic).collect();
                    self.store_diagnostics(diagnostics_key(uri), version, diagnostics);
                }
            }
            (None, Some(id)) => {
                let Some(sender) = id
                    .as_u64()
                    .and_then(|id| self.pending.lock().unwrap().remove(&id))
                else {
                    return;
                };
                let _ = sender.send(match message.get("error") {
                    Some(error) => Err(Fault::Error {
                        code: error.get("code").and_then(Value::as_i64),
                        message: error
                            .get("message")
                            .and_then(Value::as_str)
                            .unwrap_or("unknown error")
                            .to_owned(),
                    }),
                    None => Ok(message.get("result").cloned().unwrap_or(Value::Null)),
                });
            }
            _ => {}
        }
    }

    /// The result for a request the server sends; `None` is "method not
    /// found". Nothing the server asks changes a file.
    fn answer(&self, method: &str, params: Option<&Value>) -> Option<Value> {
        match method {
            "workspace/configuration" => Some(Value::Array(vec![
                Value::Null;
                params
                    .and_then(|params| params.get("items"))
                    .and_then(Value::as_array)
                    .map_or(0, Vec::len)
            ])),
            "workspace/workspaceFolders" => Some(json!([self.folder])),
            "workspace/applyEdit" => Some(json!({
                "applied": false,
                "failureReason": "Lacus's lsp tool is read-only.",
            })),
            "window/workDoneProgress/create"
            | "window/showMessageRequest"
            | "client/registerCapability"
            | "client/unregisterCapability" => Some(Value::Null),
            method if method.starts_with("workspace/") && method.ends_with("/refresh") => {
                Some(Value::Null)
            }
            _ => None,
        }
    }

    #[cfg(unix)]
    fn take_pid(&self) -> Option<u32> {
        let pid = self.pid.swap(0, Ordering::AcqRel);
        (pid > 0).then_some(pid)
    }

    /// Sends `SIGKILL` to the child process group only if the child has not yet
    /// been reaped (preventing PID/PGID reuse kills). Caller must hold `self.child`.
    fn kill_unreaped_child(&self, child: &mut Child) {
        let already_reaped = child.id().is_none() || matches!(child.try_wait(), Ok(Some(_)));
        #[cfg(unix)]
        if already_reaped {
            let _ = self.take_pid();
        } else {
            kill_process_group(self.take_pid());
        }
        if !already_reaped {
            let _ = child.start_kill();
        }
    }

    /// Marks the transport ended and stops the process; the pool replaces
    /// the server at the next call.
    fn stop(&self, reason: &str) {
        self.state.send_modify(|state| {
            state.ended.get_or_insert_with(|| reason.to_owned());
        });
        let fault = self
            .state
            .borrow()
            .ended
            .clone()
            .unwrap_or_else(|| reason.to_owned());
        for (_, sender) in self.pending.lock().unwrap().drain() {
            let _ = sender.send(Err(Fault::Ended(fault.clone())));
        }
        if let Ok(mut child) = self.child.try_lock() {
            self.kill_unreaped_child(&mut child);
        } else {
            // `shutdown()` or `end()` currently holds `self.child`; wake it so it
            // kills the unreaped child under the lock without a PID-reuse race.
            self.stop_notify.notify_one();
        }
    }

    async fn end(&self, how: String) {
        self.stdin.lock().await.take();
        let status = match self.child.try_lock() {
            Ok(mut child) => {
                let waited = tokio::select! {
                    res = timeout(Duration::from_millis(500), child.wait()) => res.ok().and_then(Result::ok),
                    _ = self.stop_notify.notified() => None,
                };
                if waited.is_none() {
                    self.kill_unreaped_child(&mut child);
                } else {
                    #[cfg(unix)]
                    let _ = self.take_pid();
                }
                waited
            }
            Err(_) => None,
        };
        let stderr_done = self.stderr_done.lock().unwrap().take();
        if let Some(done) = stderr_done {
            let _ = timeout(Duration::from_millis(500), done).await;
        }
        let tail = String::from_utf8_lossy(&self.stderr.lock().unwrap())
            .trim()
            .to_owned();
        let mut reason = status.map_or(how, |status| format!("exited ({status})"));
        if !tail.is_empty() {
            reason = format!("{reason}: {tail}");
        }
        self.state.send_modify(|state| {
            state.ended.get_or_insert(reason);
        });
        let fault = self.state.borrow().ended.clone().unwrap_or_default();
        for (_, sender) in self.pending.lock().unwrap().drain() {
            let _ = sender.send(Err(Fault::Ended(fault.clone())));
        }
    }

    fn fault(&self) -> Fault {
        Fault::Ended(
            self.state
                .borrow()
                .ended
                .clone()
                .unwrap_or_else(|| "stopped".into()),
        )
    }

    fn failure(&self, fault: Fault) -> LspError {
        match fault {
            Fault::Ended(reason) => LspError::failed(format!("{} {reason}", self.launch.id)),
            Fault::Timeout => {
                LspError::timeout(format!("{} did not accept the request in time.", self.launch.id))
            }
            Fault::Error { message, .. } => LspError::failed(format!(
                "{} answered with an error: {message}",
                self.launch.id
            )),
        }
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let already_reaped = {
            let child = self.child.get_mut();
            child.id().is_none() || matches!(child.try_wait(), Ok(Some(_)))
        };
        #[cfg(unix)]
        if already_reaped {
            let _ = self.take_pid();
        } else {
            kill_process_group(self.take_pid());
        }
        if !already_reaped {
            let _ = self.child.get_mut().start_kill();
        }
    }
}

#[cfg(unix)]
fn kill_process_group(pid: Option<u32>) {
    if let Some(pgid) = pid.and_then(|pid| libc::pid_t::try_from(pid).ok()).filter(|&p| p > 0) {
        // SAFETY: `Server::start` puts the child in its own process group
        // (`process_group(0)`), and `pgid > 0` targets only that group.
        unsafe {
            libc::kill(-pgid, libc::SIGKILL);
        }
    }
}

async fn read(server: Weak<Server>, stdout: ChildStdout) {
    let mut reader = BufReader::new(stdout);
    let how = loop {
        match next_message(&mut reader).await {
            Ok(message) => match server.upgrade() {
                Some(server) => server.receive(message),
                None => return,
            },
            Err(how) => break how,
        }
    };
    if let Some(server) = server.upgrade() {
        server.end(how).await;
    }
}

async fn next_message(reader: &mut BufReader<ChildStdout>) -> Result<Value, String> {
    const MAX_HEADER_LINES: usize = 64;
    let mut length = None;
    let mut total_header_bytes: u64 = 0;
    let mut header_lines: usize = 0;
    loop {
        let mut line = String::new();
        let remaining = MAX_HEADER_BYTES.saturating_sub(total_header_bytes);
        if remaining == 0 {
            return Err("sent oversized message headers".into());
        }
        let read = (&mut *reader)
            .take(remaining)
            .read_line(&mut line)
            .await
            .map_err(|error| format!("sent unreadable output ({error})"))?;
        if read == 0 {
            return Err("closed its output".into());
        }
        total_header_bytes = total_header_bytes.saturating_add(read as u64);
        header_lines += 1;
        if header_lines > MAX_HEADER_LINES {
            return Err("sent too many message headers".into());
        }
        if !line.ends_with('\n') {
            return Err("sent a malformed message header".into());
        }
        let header = line.trim_end();
        if header.is_empty() {
            break;
        }
        if let Some((name, value)) = header.split_once(':')
            && name.eq_ignore_ascii_case("content-length")
        {
            if length.is_some() {
                return Err("sent duplicate Content-Length headers".into());
            }
            let parsed = value
                .trim()
                .parse::<usize>()
                .map_err(|_| "sent a malformed Content-Length header".to_owned())?;
            length = Some(parsed);
        }
    }
    let length = length.ok_or("sent a message without Content-Length")?;
    if length > MAX_MESSAGE_BYTES {
        return Err(format!("sent a message over {MAX_MESSAGE_BYTES} bytes"));
    }
    let mut body = vec![0; length];
    reader
        .read_exact(&mut body)
        .await
        .map_err(|_| "closed its output".to_owned())?;
    serde_json::from_slice(&body).map_err(|_| "sent a message that is not JSON".to_owned())
}

async fn drain(mut stderr: ChildStderr, tail: Arc<Mutex<Vec<u8>>>, done: oneshot::Sender<()>) {
    let mut chunk = [0; 1024];
    while let Ok(read) = stderr.read(&mut chunk).await
        && read > 0
    {
        let mut tail = tail.lock().unwrap();
        tail.extend_from_slice(&chunk[..read]);
        let excess = tail.len().saturating_sub(STDERR_TAIL_BYTES);
        tail.drain(..excess);
    }
    let _ = done.send(());
}

fn client_capabilities() -> Value {
    json!({
        "general": { "positionEncodings": ["utf-16"] },
        "workspace": {
            "workspaceFolders": true,
            "symbol": { "dynamicRegistration": false },
        },
        "textDocument": {
            "synchronization": { "dynamicRegistration": false, "didSave": true },
            "publishDiagnostics": { "versionSupport": true, "relatedInformation": true },
            "hover": { "contentFormat": ["markdown", "plaintext"] },
            "definition": { "linkSupport": true },
            "implementation": { "linkSupport": true },
            "references": {},
            "documentSymbol": { "hierarchicalDocumentSymbolSupport": true },
            "callHierarchy": { "dynamicRegistration": false },
            "diagnostic": { "dynamicRegistration": false, "relatedDocumentSupport": false },
        },
        "experimental": { "serverStatusNotification": true },
    })
}

fn parse_call_hierarchy_edges(
    operation: Operation,
    payload: Value,
) -> Option<Vec<CallHierarchyEdge>> {
    let field = match operation {
        Operation::IncomingCalls => "from",
        Operation::OutgoingCalls => "to",
        _ => return None,
    };
    let items = match payload {
        Value::Null => return Some(Vec::new()),
        Value::Array(items) => items,
        _ => return None,
    };
    let mut edges = Vec::with_capacity(items.len());
    for entry in items {
        let Some(item) = entry.get(field) else {
            continue;
        };
        let Some(name) = item.get("name").and_then(Value::as_str) else {
            continue;
        };
        let kind = item.get("kind").and_then(Value::as_u64).unwrap_or(12);
        let detail = item
            .get("detail")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let Some(uri) = item.get("uri").and_then(Value::as_str) else {
            continue;
        };
        let range = item
            .get("selectionRange")
            .or_else(|| item.get("range"));
        let line = range
            .and_then(|r| r.pointer("/start/line"))
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let character = range
            .and_then(|r| r.pointer("/start/character"))
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let call_sites = entry
            .get("fromRanges")
            .and_then(Value::as_array)
            .map(|ranges| {
                ranges
                    .iter()
                    .filter_map(|r| {
                        Some((
                            r.pointer("/start/line")?.as_u64()?,
                            r.pointer("/start/character")?.as_u64()?,
                        ))
                    })
                    .take(8)
                    .collect()
            })
            .unwrap_or_default();
        edges.push(CallHierarchyEdge {
            name: name.to_owned(),
            kind,
            detail,
            uri: uri.to_owned(),
            line,
            character,
            call_sites,
        });
    }
    Some(edges)
}

fn normalize(operation: Operation, payload: Value) -> Option<Answer> {
    match operation {
        Operation::Hover => hover(&payload).map(Answer::Hover),
        Operation::DocumentSymbol => symbols(payload).map(Answer::DocumentSymbols),
        _ => locations(payload).map(Answer::Locations),
    }
}

fn symbols(payload: Value) -> Option<Vec<Symbol>> {
    match payload {
        Value::Null => Some(Vec::new()),
        Value::Array(items) => items.iter().map(parse_symbol).collect(),
        item => parse_symbol(&item).map(|symbol| vec![symbol]),
    }
}

fn parse_symbol(item: &Value) -> Option<Symbol> {
    let name = item.get("name")?.as_str()?.to_owned();
    let kind = item.get("kind")?.as_u64()?;
    let range = item
        .get("range")
        .or_else(|| item.pointer("/location/range"))?;
    let start_line = range.pointer("/start/line")?.as_u64()?;
    let end_line = range.pointer("/end/line")?.as_u64()?;
    let sel = item.get("selectionRange").unwrap_or(range);
    let selection_line = sel
        .pointer("/start/line")
        .and_then(Value::as_u64)
        .unwrap_or(start_line);
    let selection_character = sel
        .pointer("/start/character")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let children = match item.get("children") {
        Some(Value::Array(children)) => children
            .iter()
            .map(parse_symbol)
            .collect::<Option<Vec<_>>>()?,
        _ => Vec::new(),
    };
    Some(Symbol {
        name,
        kind,
        start_line,
        end_line,
        selection_line,
        selection_character,
        children,
    })
}

fn merge_diagnostics(merged: &mut Vec<Diagnostic>, pushed: Vec<Diagnostic>) {
    for item in pushed {
        let duplicate = merged.iter().any(|existing| {
            existing.line == item.line
                && existing.character == item.character
                && existing.severity == item.severity
                && existing.message == item.message
        });
        if !duplicate {
            merged.push(item);
        }
    }
}

fn parse_diagnostic(item: &Value) -> Option<Diagnostic> {
    let range = item.get("range")?;
    let line = range.pointer("/start/line")?.as_u64()?;
    let character = range.pointer("/start/character")?.as_u64()?;
    let severity = match item.get("severity").and_then(Value::as_u64) {
        Some(2) => "warning",
        Some(3) => "info",
        Some(4) => "hint",
        _ => "error",
    };
    let code = item.get("code").and_then(|v| match v {
        Value::String(s) if !s.trim().is_empty() => Some(s.trim().to_owned()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    });
    let source = item
        .get("source")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let related = item
        .get("relatedInformation")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|rel| {
                    let uri = rel.pointer("/location/uri")?.as_str()?.to_owned();
                    let rel_line = rel
                        .pointer("/location/range/start/line")
                        .and_then(Value::as_u64)
                        .unwrap_or(0);
                    let msg = rel.get("message")?.as_str()?.trim().to_owned();
                    (!msg.is_empty()).then_some((uri, rel_line, msg))
                })
                .take(2)
                .collect()
        })
        .unwrap_or_default();
    let message = item.get("message")?.as_str()?.to_owned();
    Some(Diagnostic {
        line,
        character,
        severity,
        code,
        source,
        related,
        message,
    })
}

fn report_diagnostics(payload: &Value) -> Option<Vec<Diagnostic>> {
    let items = payload.get("items")?.as_array()?;
    items.iter().map(parse_diagnostic).collect()
}

fn parse_workspace_symbols(payload: Value) -> Option<Vec<WorkspaceSymbol>> {
    match payload {
        Value::Null => Some(Vec::new()),
        Value::Array(items) => items.iter().map(parse_workspace_symbol).collect(),
        _ => None,
    }
}

fn parse_workspace_symbol(item: &Value) -> Option<WorkspaceSymbol> {
    let name = item.get("name")?.as_str()?.to_owned();
    let kind = item.get("kind")?.as_u64()?;
    let location = item.get("location")?;
    let uri = location.get("uri")?.as_str()?.to_owned();
    let line = location
        .pointer("/range/start/line")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let container_name = item
        .get("containerName")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(str::to_owned);
    Some(WorkspaceSymbol {
        name,
        kind,
        uri,
        line,
        container_name,
    })
}

/// Normalizes a file URI to a canonical string key so percent-encoding case
/// differences (`%E4` from Rust's `url` vs `%e4` from `vscode-uri` servers)
/// and Windows drive-letter casing / `\\?\` verbatim prefixes always match.
fn diagnostics_key(uri: &str) -> String {
    if let Ok(parsed) = Url::parse(uri)
        && let Ok(path) = parsed.to_file_path()
    {
        let raw = path.to_string_lossy();
        let trimmed = raw
            .strip_prefix(r"\\?\UNC\")
            .map(|rest| format!(r"\\{rest}"))
            .or_else(|| raw.strip_prefix(r"\\?\").map(str::to_owned))
            .unwrap_or_else(|| raw.into_owned());
        #[cfg(any(windows, target_os = "macos"))]
        {
            return trimmed.to_lowercase();
        }
        #[cfg(not(any(windows, target_os = "macos")))]
        {
            return trimmed;
        }
    }
    uri.to_owned()
}

/// `Location`, `Location[]` or `LocationLink[]`; a link's target is its
/// selection range.
fn locations(payload: Value) -> Option<Vec<Location>> {
    let items = match payload {
        Value::Null => Vec::new(),
        Value::Array(items) => items,
        item => vec![item],
    };
    items
        .iter()
        .map(|item| {
            let (uri, range) = match item.get("targetUri") {
                Some(uri) => (uri, item.get("targetSelectionRange")?),
                None => (item.get("uri")?, item.get("range")?),
            };
            Some(Location {
                uri: uri.as_str()?.to_owned(),
                line: range.pointer("/start/line")?.as_u64()?,
                character: range.pointer("/start/character")?.as_u64()?,
            })
        })
        .collect()
}

/// `MarkupContent`, a `MarkedString` or an array of them; a language-tagged
/// string becomes a fenced block.
fn hover(payload: &Value) -> Option<Option<String>> {
    if payload.is_null() {
        return Some(None);
    }
    let text = marked(payload.get("contents")?)?;
    let text = text.trim();
    Some((!text.is_empty()).then(|| text.to_owned()))
}

fn marked(contents: &Value) -> Option<String> {
    match contents {
        Value::String(text) => Some(text.clone()),
        Value::Array(parts) => parts
            .iter()
            .map(marked)
            .collect::<Option<Vec<_>>>()
            .map(|parts| parts.join("\n\n")),
        Value::Object(object) => {
            let value = object.get("value")?.as_str()?;
            if object.contains_key("kind") {
                Some(value.to_owned())
            } else {
                let language = object.get("language")?.as_str()?;
                Some(format!("```{language}\n{value}\n```"))
            }
        }
        _ => None,
    }
}
