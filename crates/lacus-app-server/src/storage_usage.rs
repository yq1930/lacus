//! `storage.*` management methods: what Lacus keeps on this computer and the
//! cleanup of what it no longer needs, as Claude Code's Storage settings
//! ([web workspace §4.25](../../../docs/design/web-workspace.md#425-storage)).
//! `storage.usage` measures the product home by part, lists the worktrees
//! the Web workspace created under `<product home>/worktrees` with their
//! Sessions and uncommitted changes, the folders of the Sessions started
//! without one, and the largest Sessions; `storage.worktrees.remove` removes
//! one of those worktrees and `storage.scratch.remove` a folder no Session
//! runs in any more.
use crate::git_workspace::{self, GIT_TIMEOUT};
use crate::methods::ManagementMethods;
use crate::storage::{COMMAND_OUTPUT_DIRECTORY, SessionFootprint, SessionStore};
use futures_util::StreamExt;
use lacus_agent_capabilities::methods::{Interruption, MethodDecl, RpcError, params, reply};
use lacus_agent_runtime::Names;
use rutis::Ctx;
use rutis::host::{BoxFuture, CtxHost, DynPlugin, Effect, Key, TypeKey};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    cmp::Reverse,
    collections::{HashMap, HashSet},
    fs::Metadata,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use tokio_util::sync::CancellationToken;

const NAMESPACE: &str = "storage";
const USAGE: &str = "storage.usage";
const REMOVE_WORKTREE: &str = "storage.worktrees.remove";
const REMOVE_SCRATCH: &str = "storage.scratch.remove";
/// How long a measurement walks before it reports what it counted so far.
const WALK_LIMIT: Duration = Duration::from_secs(20);
/// Removing a worktree deletes its files, which can be many.
const REMOVE_LIMIT: Duration = Duration::from_secs(120);
/// How many of the largest Sessions are listed.
const LARGEST: usize = 8;
/// The CLI's link to the executable that runs the daemon, in the execution
/// home: a hard link to the app's own file unless that has gone.
const SERVER_LINK: &str = if cfg!(windows) {
    "lacus-server.exe"
} else {
    "lacus-server"
};

/// Where a product home's parts lie: the database and the execution home
/// (`--home`) are elsewhere when the host was started with them there.
pub(crate) struct Layout {
    pub(crate) home: PathBuf,
    pub(crate) database: PathBuf,
    pub(crate) native: PathBuf,
}

#[derive(Clone, Copy)]
enum Part {
    Worktrees,
    History,
    Files,
    Output,
    Scratch,
    Program,
    Logs,
    Other,
}

const PARTS: [(Part, &str); 8] = [
    (Part::Worktrees, "worktrees"),
    (Part::History, "history"),
    (Part::Files, "files"),
    (Part::Output, "output"),
    (Part::Scratch, "scratch"),
    (Part::Program, "program"),
    (Part::Logs, "logs"),
    (Part::Other, "other"),
];

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RemoveWorktree {
    path: String,
    /// Also removes a worktree with uncommitted changes, or a folder that is
    /// no longer a worktree, losing what it holds.
    #[serde(default)]
    discard_changes: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RemoveFolder {
    path: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SessionRef {
    session_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    title: Option<String>,
    archived: bool,
    updated_at: u64,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct WorktreeRow {
    path: String,
    /// The main worktree; absent once the folder is no longer a worktree.
    #[serde(skip_serializing_if = "Option::is_none")]
    repository: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    branch: Option<String>,
    bytes: u64,
    /// Uncommitted entries, untracked ones included; absent when unknown.
    #[serde(skip_serializing_if = "Option::is_none")]
    changed: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    modified_at: Option<u64>,
    sessions: Vec<SessionRef>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct FolderRow {
    path: String,
    bytes: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    modified_at: Option<u64>,
    sessions: Vec<SessionRef>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct LargeSession {
    session_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    title: Option<String>,
    cwd: String,
    archived: bool,
    updated_at: u64,
    bytes: u64,
}

/// One measurement's buckets: the parts first, then one per listed folder.
struct Counter {
    bytes: Vec<u64>,
    modified: Vec<Option<SystemTime>>,
    /// Files with more than one link, so each counts once.
    linked: HashSet<(u64, u64)>,
    deadline: Instant,
    cancel: CancellationToken,
    partial: bool,
}

impl Counter {
    fn new(deadline: Instant, cancel: CancellationToken) -> Self {
        Self {
            bytes: vec![0; PARTS.len()],
            modified: vec![None; PARTS.len()],
            linked: HashSet::new(),
            deadline,
            cancel,
            partial: false,
        }
    }

    fn bucket(&mut self) -> usize {
        self.bytes.push(0);
        self.modified.push(None);
        self.bytes.len() - 1
    }

    /// Adds what `path`, whose metadata is `metadata`, takes on disk to
    /// `bucket`. The daemon's link to the app's executable takes nothing of
    /// its own.
    fn count(&mut self, bucket: usize, metadata: &Metadata, program: bool) {
        #[cfg(unix)]
        let bytes = {
            use std::os::unix::fs::MetadataExt;
            let shared = metadata.is_file() && metadata.nlink() > 1;
            if shared && (program || !self.linked.insert((metadata.dev(), metadata.ino()))) {
                0
            } else {
                metadata.blocks() * 512
            }
        };
        #[cfg(not(unix))]
        let bytes = {
            let _ = program;
            metadata.len()
        };
        self.bytes[bucket] += bytes;
        if let Ok(time) = metadata.modified() {
            let newest = &mut self.modified[bucket];
            if newest.is_none_or(|newest| time > newest) {
                *newest = Some(time);
            }
        }
    }

    fn stopped(&mut self) -> bool {
        if !self.partial && (self.cancel.is_cancelled() || Instant::now() > self.deadline) {
            self.partial = true;
        }
        self.partial
    }

    /// Counts `root` and everything below it into `bucket`, except the
    /// `special` paths, which go to their own buckets. Links are not followed.
    fn walk(
        &mut self,
        root: &Path,
        bucket: usize,
        special: &HashMap<PathBuf, usize>,
        program: &Path,
    ) {
        let mut stack = vec![(root.to_path_buf(), bucket)];
        while let Some((path, bucket)) = stack.pop() {
            if self.stopped() {
                return;
            }
            let Ok(metadata) = std::fs::symlink_metadata(&path) else {
                continue;
            };
            self.count(bucket, &metadata, path == program);
            if !metadata.is_dir() {
                continue;
            }
            let Ok(entries) = std::fs::read_dir(&path) else {
                continue;
            };
            for entry in entries.flatten() {
                let child = entry.path();
                let bucket = special.get(&child).copied().unwrap_or(bucket);
                stack.push((child, bucket));
            }
        }
    }
}

/// What a walk of the product home found: bytes by part, and each listed
/// folder's bytes and newest change.
struct Measured {
    parts: Vec<u64>,
    worktrees: Vec<(PathBuf, u64, Option<SystemTime>)>,
    scratch: Vec<(PathBuf, u64, Option<SystemTime>)>,
    partial: bool,
}

fn canonical(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

fn suffixed(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(suffix);
    PathBuf::from(name)
}

/// The directories directly inside `directory`.
fn directories(directory: &Path) -> Vec<PathBuf> {
    let mut found: Vec<PathBuf> = std::fs::read_dir(directory)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
        .map(|entry| entry.path())
        .collect();
    found.sort();
    found
}

fn measure(layout: &Layout, cancel: CancellationToken) -> Measured {
    let home = canonical(&layout.home);
    let database = canonical(&layout.database);
    let native = canonical(&layout.native);
    let worktrees = home.join("worktrees");
    let scratch = home.join("scratch");
    let program = native.join(SERVER_LINK);
    let mut special: HashMap<PathBuf, usize> = HashMap::new();
    special.insert(worktrees.clone(), Part::Worktrees as usize);
    special.insert(scratch.clone(), Part::Scratch as usize);
    for suffix in ["", "-wal", "-shm", "-journal"] {
        special.insert(suffixed(&database, suffix), Part::History as usize);
    }
    special.insert(suffixed(&database, ".session-files"), Part::Files as usize);
    special.insert(native.join(COMMAND_OUTPUT_DIRECTORY), Part::Output as usize);
    special.insert(program.clone(), Part::Program as usize);
    special.insert(native.join("daemon.log"), Part::Logs as usize);
    special.insert(native.join("daemon.log.1"), Part::Logs as usize);
    special.insert(native.join("model-log"), Part::Logs as usize);
    special.insert(home.join("diagnostics"), Part::Logs as usize);
    let mut counter = Counter::new(Instant::now() + WALK_LIMIT, cancel);
    // `<product home>/worktrees/<repository>/<branch>`: one bucket each.
    let mut worktree_rows = Vec::new();
    for group in directories(&worktrees) {
        for leaf in directories(&group) {
            let bucket = counter.bucket();
            special.insert(leaf.clone(), bucket);
            worktree_rows.push((leaf, bucket));
        }
    }
    let mut scratch_rows = Vec::new();
    for folder in directories(&scratch) {
        let bucket = counter.bucket();
        special.insert(folder.clone(), bucket);
        scratch_rows.push((folder, bucket));
    }
    counter.walk(&home, Part::Other as usize, &special, &program);
    // A part kept outside the product home is walked on its own.
    let outside: Vec<(PathBuf, usize)> = special
        .iter()
        .filter(|(path, _)| !path.starts_with(&home))
        .map(|(path, bucket)| (path.clone(), *bucket))
        .collect();
    for (path, bucket) in outside {
        counter.walk(&path, bucket, &special, &program);
    }
    let mut parts = counter.bytes[..PARTS.len()].to_vec();
    let rows = |rows: Vec<(PathBuf, usize)>, part: Part, parts: &mut Vec<u64>| {
        rows.into_iter()
            .map(|(path, bucket)| {
                parts[part as usize] += counter.bytes[bucket];
                (path, counter.bytes[bucket], counter.modified[bucket])
            })
            .collect()
    };
    let worktrees = rows(worktree_rows, Part::Worktrees, &mut parts);
    let scratch = rows(scratch_rows, Part::Scratch, &mut parts);
    Measured {
        parts,
        worktrees,
        scratch,
        partial: counter.partial,
    }
}

/// The free and total bytes of the volume holding `path`.
#[cfg(unix)]
#[allow(clippy::unnecessary_cast)]
fn disk(path: &Path) -> Option<(u64, u64)> {
    use std::os::unix::ffi::OsStrExt;
    let path = std::ffi::CString::new(path.as_os_str().as_bytes()).ok()?;
    // SAFETY: `statvfs` only writes the struct it is given, and `path` is a
    // NUL-terminated string that outlives the call.
    let mut stat: libc::statvfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statvfs(path.as_ptr(), &mut stat) } != 0 {
        return None;
    }
    let unit = stat.f_frsize as u64;
    Some((stat.f_bavail as u64 * unit, stat.f_blocks as u64 * unit))
}

#[cfg(not(unix))]
fn disk(_: &Path) -> Option<(u64, u64)> {
    None
}

fn millis(time: Option<SystemTime>) -> Option<u64> {
    time.and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map(|elapsed| elapsed.as_millis() as u64)
}

fn text(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

/// The main worktree, branch and uncommitted entries of `path` when it is
/// still the root of a linked worktree.
async fn worktree_facts(
    path: &Path,
    cancel: &CancellationToken,
) -> (Option<String>, Option<String>, Option<u64>) {
    if cancel.is_cancelled() {
        return (None, None, None);
    }
    let found = git_workspace::place_with_cancel(&text(path), Some(cancel)).await;
    match (found.root, found.main) {
        (Some(root), Some(main)) => {
            let root_canon = canonical(Path::new(&root));
            let main_canon = canonical(Path::new(&main));
            if root_canon == path && root_canon != main_canon {
                let mut command = git_workspace::git(Path::new(&root));
                command.args(["status", "--porcelain"]);
                let changed = git_workspace::run_cancelled(command, GIT_TIMEOUT, cancel)
                    .await
                    .ok()
                    .map(|status| status.lines().filter(|line| !line.is_empty()).count() as u64);
                (Some(main), found.branch, changed)
            } else {
                (None, None, None)
            }
        }
        _ => (None, None, None),
    }
}

/// The Sessions, Lacus's own aside, that run in `folder` or below it.
fn sessions_in(folder: &Path, places: &[(PathBuf, &SessionFootprint)]) -> Vec<SessionRef> {
    let mut sessions: Vec<SessionRef> = places
        .iter()
        .filter(|(cwd, _)| cwd.starts_with(folder))
        .map(|(_, session)| SessionRef {
            session_id: session.session_id.clone(),
            title: session.title.clone(),
            archived: session.archived,
            updated_at: session.updated_at,
        })
        .collect();
    sessions.sort_by_key(|session| Reverse(session.updated_at));
    sessions
}

async fn usage(
    layout: Arc<Layout>,
    store: Arc<SessionStore>,
    cancel: CancellationToken,
) -> Result<Value, RpcError> {
    let footprints = match store.footprints(cancel.clone()).await {
        Ok(footprints) => footprints,
        Err(_) if cancel.is_cancelled() => return Err(RpcError::interrupted()),
        Err(error) => return Err(failed(error)),
    };
    let walk_cancel = cancel.clone();
    let (home, measured, disk, footprints, cwds) = tokio::task::spawn_blocking(move || {
        let home = canonical(&layout.home);
        let measured = measure(&layout, walk_cancel);
        let disk = disk(&home);
        // Each Session's folder as a real path, so `/tmp` and `/private/tmp` meet.
        let cwds: Vec<PathBuf> = footprints
            .iter()
            .map(|session| canonical(Path::new(&session.cwd)))
            .collect();
        (home, measured, disk, footprints, cwds)
    })
    .await
    .map_err(|error| RpcError::app(-32000, "storage_failed", error.to_string()))?;
    if cancel.is_cancelled() {
        return Err(RpcError::interrupted());
    }
    let every: Vec<(PathBuf, &SessionFootprint)> =
        cwds.into_iter().zip(footprints.iter()).collect();
    let places: Vec<(PathBuf, &SessionFootprint)> = every
        .iter()
        .filter(|(_, session)| !session.internal)
        .map(|(cwd, session)| (cwd.clone(), *session))
        .collect();
    let worktree_paths: Vec<_> = measured
        .worktrees
        .iter()
        .enumerate()
        .map(|(index, (path, _, _))| (index, path.clone(), cancel.clone()))
        .collect();
    let mut facts: Vec<_> = futures_util::stream::iter(worktree_paths)
        .map(|(index, path, cancel)| async move { (index, worktree_facts(&path, &cancel).await) })
        .buffer_unordered(8)
        .collect()
        .await;
    if cancel.is_cancelled() {
        return Err(RpcError::interrupted());
    }
    facts.sort_by_key(|(index, _)| *index);
    let mut worktrees: Vec<WorktreeRow> = measured
        .worktrees
        .iter()
        .zip(facts.into_iter().map(|(_, facts)| facts))
        .map(
            |((path, bytes, modified), (repository, branch, changed))| WorktreeRow {
                path: text(path),
                repository,
                branch,
                bytes: *bytes,
                changed,
                modified_at: millis(*modified),
                sessions: sessions_in(path, &places),
            },
        )
        .collect();
    worktrees.sort_by_key(|worktree| Reverse(worktree.bytes));
    // A folder an internal Session still runs in is no deleted chat's: its
    // removal is refused (`storage.scratch.remove`), so the page counts it too.
    let mut scratch: Vec<FolderRow> = measured
        .scratch
        .iter()
        .map(|(path, bytes, modified)| FolderRow {
            path: text(path),
            bytes: *bytes,
            modified_at: millis(*modified),
            sessions: sessions_in(path, &every),
        })
        .collect();
    scratch.sort_by_key(|folder| Reverse(folder.bytes));
    let mut listed: Vec<&SessionFootprint> = footprints
        .iter()
        .filter(|session| !session.internal)
        .collect();
    let archived = listed.iter().filter(|session| session.archived).count();
    let count = listed.len();
    listed.sort_by_key(|session| Reverse(session.bytes));
    let largest: Vec<LargeSession> = listed
        .into_iter()
        .take(LARGEST)
        .map(|session| LargeSession {
            session_id: session.session_id.clone(),
            title: session.title.clone(),
            cwd: session.cwd.clone(),
            archived: session.archived,
            updated_at: session.updated_at,
            bytes: session.bytes,
        })
        .collect();
    let parts: serde_json::Map<String, Value> = PARTS
        .iter()
        .map(|(part, name)| ((*name).to_owned(), json!(measured.parts[*part as usize])))
        .collect();
    reply(json!({
        "home": text(&home),
        "partial": measured.partial,
        "disk": disk.map(|(available, total)| json!({ "available": available, "total": total })),
        "parts": parts,
        "worktrees": worktrees,
        "scratch": scratch,
        "sessions": { "count": count, "archived": archived, "largest": largest },
    }))
}

/// Removes `<product home>/worktrees/<repository>/<branch>` with Git, which
/// keeps the branch and, unless `discardChanges`, refuses uncommitted
/// changes; a folder that is no longer a worktree goes only with
/// `discardChanges`. The repository's folder goes once empty.
async fn remove_worktree(layout: Arc<Layout>, request: RemoveWorktree) -> Result<Value, RpcError> {
    let worktrees = canonical(&layout.home.join("worktrees"));
    let path = tokio::fs::canonicalize(&request.path)
        .await
        .map_err(|_| missing(&request.path))?;
    if path.parent().and_then(Path::parent) != Some(worktrees.as_path()) {
        return Err(RpcError::app(
            -32000,
            "worktree_unmanaged",
            "Only worktrees the Web workspace created can be removed",
        ));
    }
    let found = git_workspace::place(&text(&path)).await;
    let is_linked_worktree = match (&found.root, &found.main) {
        (Some(root), Some(main)) => {
            let root_canon = canonical(Path::new(root));
            let main_canon = canonical(Path::new(main));
            root_canon == path && root_canon != main_canon
        }
        _ => false,
    };
    match (found.root, found.main) {
        (Some(root), Some(main)) if is_linked_worktree => {
            let mut command = git_workspace::git(Path::new(&main));
            command.args(["worktree", "remove"]);
            if request.discard_changes {
                command.arg("--force");
            }
            command.arg("--").arg(&root);
            git_workspace::run(command, REMOVE_LIMIT)
                .await
                .map_err(|failure| RpcError::app(-32000, "git_failed", failure.to_string()))?;
        }
        _ if request.discard_changes => {
            tokio::fs::remove_dir_all(&path).await.map_err(failed)?;
        }
        _ => {
            return Err(RpcError::app(
                -32000,
                "worktree_broken",
                "The folder is no longer a Git worktree; removing it deletes its files, which needs discardChanges",
            ));
        }
    }
    if let Some(group) = path.parent() {
        let _ = tokio::fs::remove_dir(group).await;
    }
    reply(json!({}))
}

/// Removes a folder of `<product home>/scratch` that no Session, archived or
/// not, runs in: one a deleted Session left.
async fn remove_scratch(
    layout: Arc<Layout>,
    store: Arc<SessionStore>,
    request: RemoveFolder,
    cancel: CancellationToken,
) -> Result<Value, RpcError> {
    let scratch = canonical(&layout.home.join("scratch"));
    let path = tokio::fs::canonicalize(&request.path)
        .await
        .map_err(|_| missing(&request.path))?;
    if !path.is_dir() || path.parent() != Some(scratch.as_path()) {
        return Err(RpcError::app(
            -32000,
            "scratch_unmanaged",
            "Only folders of Sessions started without one can be removed",
        ));
    }
    let in_use_exact = store.directory_in_use(text(&path)).await.map_err(failed)?;
    let in_use_canonical = if in_use_exact {
        true
    } else {
        store
            .all_cwds(cancel)
            .await
            .map_err(failed)?
            .into_iter()
            .any(|cwd| !cwd.is_empty() && canonical(Path::new(&cwd)).starts_with(&path))
    };
    if in_use_canonical {
        return Err(RpcError::app(
            -32000,
            "scratch_in_use",
            "A Session still runs in this folder",
        ));
    }
    tokio::fs::remove_dir_all(&path).await.map_err(failed)?;
    reply(json!({}))
}

fn failed(error: impl std::fmt::Display) -> RpcError {
    RpcError::app(-32000, "storage_failed", error.to_string())
}

fn missing(path: &str) -> RpcError {
    RpcError::app(-32000, "storage_missing", format!("{path} does not exist"))
}

pub(crate) struct StorageUsagePlugin {
    methods: Key<ManagementMethods>,
    store: Key<SessionStore>,
    layout: Arc<Layout>,
}

impl StorageUsagePlugin {
    pub(crate) fn new(names: &Names<'_>, layout: Arc<Layout>) -> rutis::Result<Self> {
        Ok(Self {
            methods: names.key()?,
            store: names.key()?,
            layout,
        })
    }
}

impl DynPlugin for StorageUsagePlugin {
    fn name(&self) -> &str {
        "StorageUsage"
    }

    fn injects(&self) -> Vec<TypeKey> {
        vec![self.methods.erase(), self.store.erase()]
    }

    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        Box::pin(async move {
            let methods = ctx.require_at(&self.methods)?;
            let store = ctx.require_at(&self.store)?;
            let layout = self.layout.clone();
            methods.register(
                ctx,
                NAMESPACE,
                vec![
                    MethodDecl::new(USAGE, false, Interruption::Report),
                    MethodDecl::new(REMOVE_WORKTREE, true, Interruption::Drain),
                    MethodDecl::new(REMOVE_SCRATCH, true, Interruption::Drain),
                ],
                Arc::new(move |method, value, cancel, _| {
                    let (layout, store) = (layout.clone(), store.clone());
                    Box::pin(async move {
                        match method.as_str() {
                            USAGE => usage(layout, store, cancel).await,
                            REMOVE_WORKTREE => remove_worktree(layout, params(value)?).await,
                            REMOVE_SCRATCH => {
                                remove_scratch(layout, store, params(value)?, cancel).await
                            }
                            _ => unreachable!("registered storage method"),
                        }
                    })
                }),
            )?;
            Ok(Effect::Done)
        })
    }
}
