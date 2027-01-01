//! The file tools `read`, `write`, `edit`, `glob` and `grep`.
//!
//! Behavior, texts, error codes and limits follow the TS tools
//! (`packages/agent/src/tool/builtin/` and `packages/plugin/src/builtin/grep-glob/`).
//! Workspace I/O runs on blocking threads with `std::fs`.

#![allow(clippy::result_large_err)]

mod codec;
mod edit;
mod office;
pub use office::office_extension;
pub(super) mod present;
mod read;
pub mod rewind;
mod save;
mod search;
pub(crate) mod tree;
pub(crate) mod view;
mod write;

use super::file_reads::FileReads;
use crate::host::{HostError, SessionFileErrorCode, SessionFilesHost};
pub(crate) use codec::requested_encoding_matches;
use lacus_agent_types::{JsonObject, ToolCall, ToolDefinition, ToolEffect, ToolResult};
use serde_json::{Value, json};
use sha2::Digest;
use std::{
    collections::HashMap,
    path::{Component, Path, PathBuf},
    sync::{Arc, Mutex},
};
use tokio::sync::OwnedMutexGuard;
use tokio_util::sync::CancellationToken;

const TOOL_NAMES: [&str; 5] = ["read", "write", "edit", "glob", "grep"];

/// The process umask as [`install_process_umask`] read it.
#[cfg(unix)]
static PROCESS_UMASK: std::sync::OnceLock<u32> = std::sync::OnceLock::new();

/// Records the process umask for the new files `write` creates.
///
/// POSIX has no portable `getumask`, so each product entry calls this once
/// from `main`, before any thread starts: reading the umask briefly sets it.
/// A caller that never calls it keeps the 0600 staging mode for new files.
#[cfg(unix)]
pub fn install_process_umask() {
    // SAFETY: `umask` has no preconditions; the value is restored at once.
    let umask = unsafe {
        let current = libc::umask(0o077);
        libc::umask(current);
        current
    };
    let _ = PROCESS_UMASK.set(umask as u32);
}

/// The mode a direct creation would give a new file: `0o666` less the umask
/// recorded at startup.
#[cfg(unix)]
fn new_file_mode() -> Option<u32> {
    PROCESS_UMASK.get().map(|umask| 0o666 & !umask)
}
const CANCELLED: &str = "Tool execution cancelled.";
/// The name of every Session file that keeps replaced content; each lives in
/// its own file directory.
const KEPT_NAME: &str = "before";

/// Session-level executor of the file tools. Bindings belong to the calling
/// branch and are passed per call. Product Sessions share a process-owned
/// coordinator; standalone callers may use an isolated coordinator.
pub struct FileTools {
    cwd: PathBuf,
    home: PathBuf,
    /// Session output directory; large `read` results are written here.
    output_dir: PathBuf,
    locks: Arc<FileWriteCoordinator>,
    /// Where `write` and `edit` keep the content they replace; absent in
    /// hosts without Session storage.
    keep: Option<Keep>,
    #[cfg(test)]
    /// Runs after a complete sibling is synced and before commit verification;
    /// no sleeps, production hooks or global test locks.
    before_commit: Option<CommitHook>,
}

#[cfg(test)]
type CommitHook = Arc<dyn Fn(&Path) + Send + Sync>;

/// The Session storage replaced content is kept in.
struct Keep {
    files: Arc<SessionFilesHost>,
    session_id: String,
}

/// What a `write` or `edit` replaced, recorded on its result as `before`
/// (file rewind §4.1).
enum Before {
    /// The file did not exist.
    Absent,
    /// The replaced bytes are the Session file at `path`.
    Kept { path: String, revision: [u8; 32] },
    /// The replaced bytes were not kept.
    NotKept,
}

impl Before {
    fn record(&self, fields: &mut JsonObject) {
        let before = match self {
            Self::Absent => json!({ "kind": "absent" }),
            Self::Kept { path, revision } => {
                json!({ "kind": "kept", "path": path, "revision": hex(revision) })
            }
            Self::NotKept => return,
        };
        fields.insert("before".into(), before);
    }
}

impl FileTools {
    pub fn new(cwd: PathBuf, home: PathBuf, output_dir: PathBuf) -> Self {
        Self::with_coordinator(cwd, home, output_dir, Arc::default())
    }

    pub fn with_coordinator(
        cwd: PathBuf,
        home: PathBuf,
        output_dir: PathBuf,
        locks: Arc<FileWriteCoordinator>,
    ) -> Self {
        Self {
            cwd,
            home,
            output_dir,
            locks,
            keep: None,
            #[cfg(test)]
            before_commit: None,
        }
    }

    /// Keeps the content `write` and `edit` replace as Session files owned
    /// by `session_id`, so a turn's changes can be undone.
    pub fn keeping(mut self, files: Arc<SessionFilesHost>, session_id: String) -> Self {
        self.keep = Some(Keep { files, session_id });
        self
    }

    /// Keeps `replaced`, the bytes a mutation of `display` is about to
    /// replace (`None`: the file does not exist), before it publishes. A
    /// failure to store them fails the call with the file unchanged; content
    /// larger than a Session file may be is not kept.
    async fn keep(
        &self,
        display: &str,
        replaced: Option<Vec<u8>>,
        cancel: &CancellationToken,
    ) -> Result<Result<Before, ToolResult>, HostError> {
        let Some(bytes) = replaced else {
            return Ok(Ok(Before::Absent));
        };
        let Some(keep) = &self.keep else {
            return Ok(Ok(Before::NotKept));
        };
        let revision = revision(&bytes);
        let stored = keep
            .files
            .0
            .put(
                keep.session_id.clone(),
                KEPT_NAME.into(),
                bytes,
                cancel.clone(),
            )
            .await;
        match stored {
            Ok(stored) => Ok(Ok(stored.path.to_str().map_or(Before::NotKept, |path| {
                Before::Kept {
                    path: path.to_owned(),
                    revision,
                }
            }))),
            Err(error) if error.code == SessionFileErrorCode::TooLarge => Ok(Ok(Before::NotKept)),
            Err(_) if cancel.is_cancelled() => Err(cancelled()),
            Err(error) => Ok(Err(failed(
                format!(
                    "Could not keep a copy of {display} before changing it: {error}. The file was not changed."
                ),
                json!({ "code": "checkpoint_failed" }),
            ))),
        }
    }

    pub fn definitions() -> Vec<ToolDefinition> {
        [
            read::definition(),
            write::definition(),
            edit::definition(),
            search::glob_definition(),
            search::grep_definition(),
        ]
        .into_iter()
        .map(|value| serde_json::from_value(value).expect("built-in tool definition is valid"))
        .collect()
    }

    pub fn handles(name: &str) -> bool {
        TOOL_NAMES.contains(&name)
    }

    /// `session.files.grep`: the lines of the workspace's files that contain
    /// `query`, as `grep` finds them with `literal` and smart case: at most 5
    /// per file and 100 in all, paths relative to the workspace.
    pub(crate) async fn find_text(
        &self,
        query: &str,
        cancel: CancellationToken,
    ) -> Result<Value, crate::methods::RpcError> {
        let failed =
            |message: String| crate::methods::RpcError::app(-32000, "file_search_failed", message);
        let mut input = JsonObject::new();
        input.insert("pattern".into(), json!(query));
        input.insert("literal".into(), json!(true));
        input.insert("limit".into(), json!(100));
        let result = search::grep(self, "find", &input, cancel, false)
            .await
            .map_err(|error| failed(error.to_string()))?;
        let fields = result.structured_content.unwrap_or_default();
        if result.is_error == Some(true) {
            return Err(failed(match result.content {
                lacus_agent_types::ToolContent::Text(text) => text,
                _ => "The search failed".into(),
            }));
        }
        let matches = fields
            .get("matches")
            .and_then(Value::as_array)
            .map(|matches| {
                matches
                    .iter()
                    .map(|found| {
                        json!({
                            "path": found.get("file"),
                            "line": found.get("line"),
                            "column": found.get("column"),
                            "text": found.get("content"),
                        })
                    })
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        Ok(
            json!({ "matches": matches, "truncated": fields.get("truncated").and_then(Value::as_bool).unwrap_or(false) }),
        )
    }

    pub async fn execute(
        &self,
        call: &ToolCall,
        reads: &FileReads,
        cancel: CancellationToken,
    ) -> Result<ToolResult, HostError> {
        if cancel.is_cancelled() {
            return Err(cancelled());
        }
        let input = &call.input;
        match call.name.as_str() {
            "read" => read::run(self, &call.id, input, reads, cancel).await,
            "write" => write::run(self, &call.id, input, reads, cancel).await,
            "edit" => edit::run(self, &call.id, input, reads, cancel).await,
            "glob" => search::glob(self, input, cancel).await,
            "grep" => search::grep(self, &call.id, input, cancel, true).await,
            name => Err(HostError::failed(format!("unknown file tool: {name}"))),
        }
    }
}

pub(crate) fn cancelled() -> HostError {
    HostError::Cancelled(CANCELLED.into())
}

/// Cancellation observed on a blocking thread before any write began.
struct Cancelled;
impl Cancelled {
    fn check(cancel: &CancellationToken) -> Result<(), Cancelled> {
        if cancel.is_cancelled() {
            Err(Cancelled)
        } else {
            Ok(())
        }
    }
}

/// Resolves a model-supplied file path (TS `path.ts`, design §7.2): `~`
/// expansion, Windows corrections, join onto cwd, lexical `.`/`..`
/// removal, then realpath of the longest existing prefix.
pub(crate) fn resolve_path(cwd: &Path, home: &Path, input: &str) -> Result<PathBuf, String> {
    let expanded = if input == "~" {
        home.to_owned()
    } else if let Some(rest) = input.strip_prefix("~/").or(input.strip_prefix("~\\")) {
        home.join(rest)
    } else {
        windows_path(input)?
    };
    canonical_prefix(lexical(&cwd.join(expanded)))
}

/// Resolves a path without following symlinks in the target file or any
/// subdirectories beneath `cwd`/`home`. Used by file rewind so replacing a
/// previously written file or directory with a symlink cannot redirect a
/// restore or delete onto a file outside the workspace.
pub(crate) fn resolve_path_nofollow(
    cwd: &Path,
    home: &Path,
    input: &str,
) -> Result<PathBuf, String> {
    let expanded = if input == "~" {
        home.to_owned()
    } else if let Some(rest) = input.strip_prefix("~/").or(input.strip_prefix("~\\")) {
        home.join(rest)
    } else {
        windows_path(input)?
    };
    let joined = lexical(&cwd.join(expanded));
    let lex_cwd = lexical(cwd);
    let canon_cwd = canonical_prefix(lex_cwd.clone()).unwrap_or_else(|_| lex_cwd.clone());
    if let Ok(rel) = joined
        .strip_prefix(&lex_cwd)
        .or_else(|_| joined.strip_prefix(&canon_cwd))
    {
        return Ok(if rel.as_os_str().is_empty() {
            canon_cwd
        } else {
            canon_cwd.join(rel)
        });
    }
    let lex_home = lexical(home);
    let canon_home = canonical_prefix(lex_home.clone()).unwrap_or_else(|_| lex_home.clone());
    if let Ok(rel) = joined
        .strip_prefix(&lex_home)
        .or_else(|_| joined.strip_prefix(&canon_home))
    {
        return Ok(if rel.as_os_str().is_empty() {
            canon_home
        } else {
            canon_home.join(rel)
        });
    }
    // Check if an ancestor prefix is an OS alias for `canon_cwd` or `canon_home`
    // (e.g. `/var/...` vs `/private/var/...` on macOS) without following symlinks
    // beneath those roots.
    for ancestor in joined.ancestors().skip(1) {
        if ancestor.as_os_str().is_empty() {
            break;
        }
        let Ok(canon_anc) = std::fs::canonicalize(ancestor) else {
            continue;
        };
        if canon_anc == canon_cwd || canon_anc == canon_home {
            if let Ok(rel) = joined.strip_prefix(ancestor) {
                return Ok(if rel.as_os_str().is_empty() {
                    canon_anc
                } else {
                    canon_anc.join(rel)
                });
            }
        }
    }
    // Path lies outside `cwd` and `home`: canonicalize only the parent prefix
    // (e.g. `/tmp` -> `/private/tmp`) and never follow a leaf symlink.
    if let (Some(parent), Some(name)) = (joined.parent(), joined.file_name()) {
        if !parent.as_os_str().is_empty() {
            if let Ok(canon_parent) = canonical_prefix(parent.to_path_buf()) {
                return Ok(canon_parent.join(name));
            }
        }
    }
    Ok(joined)
}

/// SHA-256 of raw file bytes.
fn revision(bytes: &[u8]) -> [u8; 32] {
    sha2::Sha256::digest(bytes).into()
}

/// Size of one read when hashing a file in place.
const REVISION_CHUNK_BYTES: usize = 64 * 1024;

/// SHA-256 of `file` read in 64 KiB chunks, checking cancellation between
/// chunks; `None` when cancelled before the end. The file's bytes are never
/// held in memory.
pub(super) fn stream_revision(
    mut file: std::fs::File,
    cancel: &CancellationToken,
) -> Result<Option<[u8; 32]>, std::io::Error> {
    use std::io::Read as _;
    let mut hasher = sha2::Sha256::new();
    let mut chunk = [0u8; REVISION_CHUNK_BYTES];
    loop {
        if cancel.is_cancelled() {
            return Ok(None);
        }
        match file.read(&mut chunk) {
            Ok(0) => break,
            Ok(count) => hasher.update(&chunk[..count]),
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
    Ok(Some(hasher.finalize().into()))
}

/// Runs blocking file-system work off the async runtime.
async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
) -> Result<T, HostError> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|error| HostError::failed(format!("file tool task failed: {error}")))
}

/// TS `failedResult`: the message is the model-visible content, the code is
/// structured.
fn failed(message: impl Into<String>, structured: Value) -> ToolResult {
    ToolResult {
        is_error: Some(true),
        structured_content: Some(object(structured)),
        ..ToolResult::text(message)
    }
}

fn invalid_input(message: impl Into<String>) -> ToolResult {
    failed(message, json!({ "code": "invalid_input" }))
}

fn succeeded(content: impl Into<String>, structured: Value) -> ToolResult {
    ToolResult {
        structured_content: Some(object(structured)),
        ..ToolResult::text(content)
    }
}

/// A successful `write` or `edit` result: the published file is the call's
/// `fileWritten` effect (session boundary A.6), recorded with what it
/// replaced.
fn wrote(content: impl Into<String>, structured: Value, path: &str, before: &Before) -> ToolResult {
    let mut fields = object(structured);
    before.record(&mut fields);
    ToolResult {
        structured_content: Some(fields),
        effects: Some(vec![ToolEffect::FileWritten {
            path: path.to_owned(),
        }]),
        ..ToolResult::text(content)
    }
}

/// A failed result whose replacement was published anyway, its parent sync
/// failing afterwards, records the change as a successful result does.
fn record_published(result: &mut ToolResult, before: &Before, written: &[u8; 32]) {
    if result.effects.is_none() {
        return;
    }
    if let Some(fields) = result.structured_content.as_mut() {
        fields.insert("revision".into(), json!(hex(written)));
        before.record(fields);
    }
}

fn object(value: Value) -> JsonObject {
    match value {
        Value::Object(map) => map,
        _ => unreachable!("structured content is an object"),
    }
}

/// A present, non-null input field.
fn field<'a>(input: &'a JsonObject, key: &str) -> Option<&'a Value> {
    input.get(key).filter(|value| !value.is_null())
}

/// Length in UTF-16 code units, the unit of every TS character limit.
fn js_len(text: &str) -> usize {
    text.encode_utf16().count()
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn file_safe(id: &str) -> String {
    id.chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' {
                ch
            } else {
                '_'
            }
        })
        .take(64)
        .collect()
}

/// Writes one tool's full output into the Session output directory and
/// returns the file's path.
pub(super) fn write_output(
    dir: &Path,
    prefix: &str,
    call_id: &str,
    text: &str,
) -> std::io::Result<PathBuf> {
    let path = dir.join(format!(
        "{prefix}-{}-{}.txt",
        file_safe(call_id),
        uuid::Uuid::new_v4()
    ));
    let mut directory = std::fs::DirBuilder::new();
    directory.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut directory, 0o700);
    directory.create(dir)?;
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    std::io::Write::write_all(&mut options.open(&path)?, text.as_bytes())?;
    Ok(path)
}

/// TS `correctWindowsPath`, plus the ADR agent-020 rejection of
/// drive-relative paths.
#[cfg(windows)]
fn windows_path(input: &str) -> Result<PathBuf, String> {
    let corrected = if let Some(rest) = input.strip_prefix("/cygdrive/")
        && let Some(drive) = rest.chars().next().filter(char::is_ascii_alphabetic)
        && (rest.len() == 1 || rest.as_bytes()[1] == b'/')
    {
        let tail = rest.get(2..).unwrap_or("");
        format!(
            "{}:\\{}",
            drive.to_ascii_uppercase(),
            tail.replace('/', "\\")
        )
    } else if input.len() >= 3
        && input.as_bytes()[0] == b'/'
        && input.as_bytes()[1].is_ascii_alphabetic()
        && input.as_bytes()[2] == b':'
    {
        format!("{}{}", &input[1..3], input[3..].replace('/', "\\"))
    } else {
        input.to_owned()
    };
    let path = PathBuf::from(corrected);
    if matches!(path.components().next(), Some(Component::Prefix(_))) && !path.has_root() {
        return Err(format!(
            "Drive-relative path is not supported: {input}. Use an absolute path such as C:\\dir\\file."
        ));
    }
    Ok(path)
}
#[cfg(not(windows))]
fn windows_path(input: &str) -> Result<PathBuf, String> {
    Ok(PathBuf::from(input))
}

/// Node `path.resolve` normalization: drops `.` and folds `..`.
pub(crate) fn lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                if matches!(out.components().next_back(), Some(Component::Normal(_))) {
                    out.pop();
                }
            }
            other => out.push(other),
        }
    }
    out
}

/// Realpath of the longest existing prefix with the missing rest appended.
pub(crate) fn canonical_prefix(path: PathBuf) -> Result<PathBuf, String> {
    let mut existing = path.as_path();
    let mut missing = Vec::new();
    loop {
        match std::fs::canonicalize(existing) {
            Ok(mut canonical) => {
                canonical.extend(missing.iter().rev());
                return Ok(canonical);
            }
            Err(error)
                if error.kind() == std::io::ErrorKind::NotFound
                    && std::fs::symlink_metadata(existing)
                        .is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound) => {}
            Err(error) => return Err(format!("Failed to resolve {}: {error}", existing.display())),
        }
        match (existing.parent(), existing.file_name()) {
            (Some(parent), Some(name)) => {
                missing.push(name.to_owned());
                existing = parent;
            }
            _ => return Err(format!("Cannot resolve {}", path.display())),
        }
    }
}

/// Opens an existing target without following a final symlink.
fn open_options() -> std::fs::OpenOptions {
    #[allow(unused_mut)]
    let mut options = std::fs::OpenOptions::new();
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::custom_flags(&mut options, libc::O_NOFOLLOW);
    options
}

/// The target exists but is not a regular file (a FIFO, device or socket).
struct NotRegular;

/// Opens an existing regular file for reading. The open never blocks (a FIFO
/// without a writer would block it, uncancellably), and the type is checked
/// on the opened handle, so a swap after a path check cannot slip through.
fn open_regular(path: &Path) -> std::io::Result<Result<std::fs::File, NotRegular>> {
    #[allow(unused_mut)]
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::custom_flags(
        &mut options,
        libc::O_NOFOLLOW | libc::O_NONBLOCK,
    );
    let file = options.open(path)?;
    Ok(if file.metadata()?.is_file() {
        Ok(file)
    } else {
        Err(NotRegular)
    })
}

fn not_regular(display: &str) -> ToolResult {
    failed(
        format!("Not a regular file: {display}"),
        json!({ "code": "not_regular_file" }),
    )
}

/// Per-path FIFO mutation locks shared by `write` and `edit` (TS `locks.ts`).
#[derive(Default)]
pub struct FileWriteCoordinator {
    entries: Mutex<HashMap<PathBuf, Arc<tokio::sync::Mutex<()>>>>,
}

#[cfg(any(target_os = "macos", windows))]
pub(crate) fn normalized_write_key(path: &Path) -> PathBuf {
    PathBuf::from(path.to_string_lossy().to_lowercase())
}
#[cfg(not(any(target_os = "macos", windows)))]
pub(crate) fn normalized_write_key(path: &Path) -> PathBuf {
    path.to_path_buf()
}

struct PathLock {
    locks: Arc<FileWriteCoordinator>,
    path: PathBuf,
    entry: Option<Arc<tokio::sync::Mutex<()>>>,
    guard: Option<OwnedMutexGuard<()>>,
}
impl FileWriteCoordinator {
    /// Waits in FIFO order; a cancelled waiter returns at once.
    async fn lock(
        self: &Arc<Self>,
        path: &Path,
        cancel: &CancellationToken,
    ) -> Result<PathLock, HostError> {
        let key = normalized_write_key(path);
        let entry = self
            .entries
            .lock()
            .unwrap()
            .entry(key.clone())
            .or_default()
            .clone();
        let mut lock = PathLock {
            locks: self.clone(),
            path: key,
            entry: Some(entry),
            guard: None,
        };
        let acquire = lock.entry.as_ref().unwrap().clone().lock_owned();
        lock.guard = tokio::select! {
            biased;
            _ = cancel.cancelled() => None,
            guard = acquire => Some(guard),
        };
        if lock.guard.is_none() {
            return Err(cancelled());
        }
        Ok(lock)
    }
}
impl Drop for PathLock {
    fn drop(&mut self) {
        let mut entries = self.locks.entries.lock().unwrap();
        self.guard.take();
        self.entry.take();
        if entries
            .get(&self.path)
            .is_some_and(|entry| Arc::strong_count(entry) == 1)
        {
            entries.remove(&self.path);
        }
    }
}

#[cfg(all(test, unix))]
mod mutation_tests {
    use super::*;
    use lacus_agent_runtime::{MemoryTimelineStore, Timeline, TimelineKey};
    use rutis::host::CtxHost;

    /// One branch with its own empty Timeline.
    fn branch() -> FileReads {
        FileReads::new(Arc::new(Timeline::new(
            rutis::Ctx::root().unwrap(),
            TimelineKey {
                session_id: "mutation".into(),
                branch_id: "main".into(),
            },
            Vec::new(),
            Arc::new(MemoryTimelineStore::default()),
        )))
    }

    async fn call(
        tools: &FileTools,
        reads: &FileReads,
        name: &str,
        input: Value,
        cancel: CancellationToken,
    ) -> Result<ToolResult, HostError> {
        tools
            .execute(
                &ToolCall {
                    id: "mutation".into(),
                    name: name.into(),
                    input: input.as_object().unwrap().clone(),
                },
                reads,
                cancel,
            )
            .await
    }

    #[tokio::test]
    async fn staged_mutations_fail_closed() {
        for name in ["write", "edit"] {
            for scenario in [
                "external",
                "replacement",
                "cancel",
                "absent",
                "commit_failure",
                "permissions",
                "temp_swap",
                #[cfg(target_os = "macos")]
                "metadata",
            ] {
                if name == "edit" && scenario == "absent" {
                    continue;
                }
                let root =
                    std::env::temp_dir().join(format!("lacus-stage-{}", uuid::Uuid::new_v4()));
                std::fs::create_dir(&root).unwrap();
                let root = root.canonicalize().unwrap();
                let target = root.join("file");
                let mut tools = FileTools::new(root.clone(), root.clone(), root.join("out"));
                let reads = branch();
                if scenario != "absent" {
                    std::fs::write(&target, b"before\r\n").unwrap();
                    call(
                        &tools,
                        &reads,
                        "read",
                        json!({"path": "file"}),
                        CancellationToken::new(),
                    )
                    .await
                    .unwrap();
                }
                let cancel = CancellationToken::new();
                let cancellation = cancel.clone();
                tools.before_commit = Some(Arc::new(move |path| match scenario {
                    "external" | "absent" => std::fs::write(path, b"external").unwrap(),
                    "replacement" => {
                        let replacement = path.with_file_name("replacement");
                        std::fs::write(&replacement, b"before\r\n").unwrap();
                        std::fs::rename(replacement, path).unwrap();
                    }
                    "cancel" => cancellation.cancel(),
                    "permissions" => {
                        use std::os::unix::fs::PermissionsExt;
                        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o400))
                            .unwrap();
                    }
                    #[cfg(target_os = "macos")]
                    "metadata" => {
                        assert!(
                            std::process::Command::new("xattr")
                                .args(["-w", "com.lacus.concurrent", "changed"])
                                .arg(path)
                                .status()
                                .unwrap()
                                .success()
                        );
                    }
                    "temp_swap" => {
                        for entry in std::fs::read_dir(path.parent().unwrap()).unwrap() {
                            let entry = entry.unwrap();
                            if entry
                                .file_name()
                                .to_string_lossy()
                                .starts_with(".lacus-write-")
                            {
                                std::fs::remove_file(entry.path()).unwrap();
                                std::fs::write(entry.path(), b"foreign").unwrap();
                            }
                        }
                    }
                    "commit_failure" => {
                        for entry in std::fs::read_dir(path.parent().unwrap()).unwrap() {
                            let entry = entry.unwrap();
                            if entry
                                .file_name()
                                .to_string_lossy()
                                .starts_with(".lacus-write-")
                            {
                                std::fs::remove_file(entry.path()).unwrap();
                            }
                        }
                    }
                    _ => unreachable!(),
                }));
                let input = if name == "write" {
                    json!({"path": "file", "content": "after\n"})
                } else {
                    json!({"path": "file", "oldText": "before", "newText": "after"})
                };
                let result = call(&tools, &reads, name, input, cancel).await;
                if scenario == "cancel" {
                    assert!(matches!(result, Err(HostError::Cancelled(_))));
                } else {
                    let result = result.unwrap();
                    assert_eq!(result.is_error, Some(true));
                    assert_eq!(
                        result.structured_content.unwrap()["code"],
                        if scenario == "absent" {
                            "text_binding_required"
                        } else if matches!(scenario, "commit_failure" | "temp_swap") {
                            "write_error"
                        } else {
                            "file_modified_since_read"
                        }
                    );
                }
                assert_eq!(
                    std::fs::read(&target).unwrap(),
                    if matches!(scenario, "external" | "absent") {
                        b"external".as_slice()
                    } else {
                        b"before\r\n".as_slice()
                    }
                );
                assert_eq!(
                    std::fs::read_dir(&root).unwrap().count(),
                    if scenario == "temp_swap" { 2 } else { 1 },
                    "temporary artifact in {scenario}"
                );
                if scenario == "temp_swap" {
                    let foreign = std::fs::read_dir(&root)
                        .unwrap()
                        .map(Result::unwrap)
                        .find(|entry| {
                            entry
                                .file_name()
                                .to_string_lossy()
                                .starts_with(".lacus-write-")
                        })
                        .unwrap();
                    assert_eq!(std::fs::read(foreign.path()).unwrap(), b"foreign");
                }
                std::fs::remove_dir_all(root).unwrap();
            }
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn coordinated_sessions_wait_through_preparation() {
        let root = std::env::temp_dir().join(format!("lacus-coordinate-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&root).unwrap();
        let root = root.canonicalize().unwrap();
        std::fs::write(root.join("file"), b"before").unwrap();
        let coordinator: Arc<FileWriteCoordinator> = Arc::default();
        let mut first = FileTools::with_coordinator(
            root.clone(),
            root.clone(),
            root.join("out"),
            coordinator.clone(),
        );
        let second =
            FileTools::with_coordinator(root.clone(), root.clone(), root.join("out"), coordinator);
        let (a, b) = (branch(), branch());
        for (tools, reads) in [(&first, &a), (&second, &b)] {
            call(
                tools,
                reads,
                "read",
                json!({"path": "file"}),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        }
        let barrier = Arc::new(std::sync::Barrier::new(2));
        let release = barrier.clone();
        let (ready, prepared) = tokio::sync::oneshot::channel();
        let ready = Mutex::new(Some(ready));
        first.before_commit = Some(Arc::new(move |_| {
            ready.lock().unwrap().take().unwrap().send(()).unwrap();
            release.wait();
        }));
        let first = tokio::spawn(async move {
            call(
                &first,
                &a,
                "write",
                json!({"path": "file", "content": "one"}),
                CancellationToken::new(),
            )
            .await
        });
        prepared.await.unwrap();
        let second_result = tokio::time::timeout(
            std::time::Duration::from_millis(100),
            call(
                &second,
                &b,
                "write",
                json!({"path": "file", "content": "two"}),
                CancellationToken::new(),
            ),
        )
        .await;
        barrier.wait();
        let first_result = first.await.unwrap().unwrap();
        std::fs::remove_dir_all(root).unwrap();
        assert!(
            second_result.is_err(),
            "another Session entered during preparation"
        );
        assert_eq!(first_result.is_error, None);
    }
}
