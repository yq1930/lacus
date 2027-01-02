//! `git.*` management methods: what Git says about a Session's directory
//! (its repository, main worktree, branch, pull request or GitLab merge
//! request and checks), and the worktrees the Web workspace starts Sessions
//! in ([web workspace §4.5](../../../docs/design/web-workspace.md#45-git)).
//! Worktrees are created under `<product home>/worktrees`; only those can be
//! removed here.
mod gitlab;

use crate::methods::ManagementMethods;
use crate::settings::SettingsService;
use futures_util::StreamExt;
use lacus_agent_capabilities::methods::{Interruption, MethodDecl, RpcError, params, reply};
use lacus_agent_runtime::Names;
use rutis::Ctx;
use rutis::host::{BoxFuture, CtxHost, DynPlugin, Effect, Key, TypeKey};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    ffi::OsString,
    path::{Component, Path, PathBuf},
    process::Stdio,
    sync::Arc,
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    process::Command,
};
use tokio_util::sync::CancellationToken;

const NAMESPACE: &str = "git";
const INSPECT: &str = "git.inspect";
const STATUS: &str = "git.status";
const CHANGES: &str = "git.changes";
const DIFF: &str = "git.diff";
const STAGE: &str = "git.stage";
const UNSTAGE: &str = "git.unstage";
const APPLY_PATCH: &str = "git.applyPatch";
const COMMIT: &str = "git.commit";
const DISCARD: &str = "git.discard";
const LOG: &str = "git.log";
const SHOW: &str = "git.show";
const PULL_REQUEST: &str = "git.pr";
const PULL_REQUEST_LOGS: &str = "git.pr.logs";
const WORKTREE_CREATE: &str = "git.worktree.create";
const WORKTREE_REMOVE: &str = "git.worktree.remove";
pub(crate) const GIT_TIMEOUT: Duration = Duration::from_secs(10);
const COMMIT_TIMEOUT: Duration = Duration::from_secs(30);
const GH_TIMEOUT: Duration = Duration::from_secs(20);
/// Adding a worktree checks out every file and removing one deletes them,
/// ignored builds included, which takes far longer than a query in a large
/// repository; a git killed half-way leaves a half-written worktree behind.
const WORKTREE_TIMEOUT: Duration = Duration::from_secs(120);
const MAX_PATHS: usize = 200;
const MAX_CHANGED_FILES: usize = 500;
const MAX_DIFF_BYTES: usize = 256 * 1024;
const MAX_RUN_OUTPUT_BYTES: usize = 1024 * 1024;
const MAX_COMMIT_MESSAGE_BYTES: usize = 64 * 1024;
const MAX_APPLY_PATCH_BYTES: usize = 2 * 1024 * 1024;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct InspectRequest {
    paths: Vec<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct CwdRequest {
    cwd: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct DiffRequest {
    cwd: String,
    path: String,
    #[serde(default)]
    staged: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct PathsRequest {
    cwd: String,
    #[serde(default)]
    paths: Vec<String>,
    #[serde(default)]
    all: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct CommitRequest {
    cwd: String,
    message: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct DiscardRequest {
    cwd: String,
    #[serde(default)]
    paths: Vec<String>,
    #[serde(default)]
    all: bool,
    #[serde(default)]
    include_untracked: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ApplyPatchRequest {
    cwd: String,
    path: String,
    patch: String,
    mode: ApplyPatchMode,
}

#[derive(Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum ApplyPatchMode {
    Stage,
    Unstage,
    Discard,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct LogRequest {
    cwd: String,
    #[serde(default)]
    limit: Option<u32>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ShowRequest {
    cwd: String,
    commit: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct GitCommitEntry {
    hash: String,
    short_hash: String,
    subject: String,
    author: String,
    date: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct CreateRequest {
    cwd: String,
    branch: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RemoveRequest {
    path: String,
}

/// Where a directory lies in Git: the worktree containing it, the
/// repository's main worktree, and the checked-out branch.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Place {
    path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) root: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) main: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) branch: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Check {
    name: String,
    state: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    url: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct GitChangedFile {
    path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    old_path: Option<String>,
    status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    added: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    removed: Option<u64>,
    binary: bool,
}

pub(crate) fn git(cwd: &Path) -> Command {
    let mut command = Command::new("git");
    command
        .arg("-C")
        .arg(cwd)
        .args(["-c", "core.fsmonitor=false", "-c", "core.pager=cat"])
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_LITERAL_PATHSPECS", "1")
        .env_remove("GIT_DIR")
        .env_remove("GIT_COMMON_DIR")
        .env_remove("GIT_WORK_TREE")
        .stdin(Stdio::null())
        .kill_on_drop(true);
    command
}

/// Returns `-c key=value` overrides that disable repository hooks, recursive
/// submodules, and configured `filter.*` drivers during `git worktree add` so
/// checking out an untrusted repository cannot execute arbitrary host commands.
pub(crate) async fn worktree_checkout_safety_args(root: &Path) -> Vec<String> {
    let hooks_null = if cfg!(windows) { "NUL" } else { "/dev/null" };
    let mut args = vec![
        "-c".to_owned(),
        format!("core.hooksPath={hooks_null}"),
        "-c".to_owned(),
        "submodule.recurse=false".to_owned(),
        "-c".to_owned(),
        "filter.lfs.smudge=".to_owned(),
        "-c".to_owned(),
        "filter.lfs.process=".to_owned(),
        "-c".to_owned(),
        "filter.lfs.required=false".to_owned(),
    ];
    let mut query = git(root);
    query.args([
        "config",
        "--includes",
        "--name-only",
        "--get-regexp",
        "^filter\\.",
    ]);
    if let Ok(output) = run(query, GIT_TIMEOUT).await {
        let mut drivers = std::collections::BTreeSet::new();
        for line in output.lines() {
            let key = line.trim();
            if key.is_empty() {
                continue;
            }
            if let Some(rest) = key.strip_prefix("filter.")
                && let Some((driver, field)) = rest.rsplit_once('.')
                && !driver.is_empty()
                && matches!(
                    field.to_ascii_lowercase().as_str(),
                    "smudge" | "process" | "clean"
                )
            {
                args.push("-c".to_owned());
                args.push(format!("{key}="));
                drivers.insert(driver.to_owned());
            }
        }
        for driver in drivers {
            args.push("-c".to_owned());
            args.push(format!("filter.{driver}.required=false"));
        }
    }
    args
}

/// The command's stdout, or why it failed: stderr, or the spawn error.
pub(crate) async fn run(command: Command, limit: Duration) -> Result<String, Failure> {
    run_inner(command, limit, None).await
}

pub(crate) async fn run_cancelled(
    command: Command,
    limit: Duration,
    cancel: &CancellationToken,
) -> Result<String, Failure> {
    run_inner(command, limit, Some(cancel)).await
}

async fn run_inner(
    command: Command,
    limit: Duration,
    cancel: Option<&CancellationToken>,
) -> Result<String, Failure> {
    let bounded =
        run_bounded_input(command, limit, MAX_RUN_OUTPUT_BYTES, None, cancel, false).await?;
    match bounded.code {
        Some(0) if bounded.truncated => Err(Failure::Failed(
            "Git command output exceeded the maximum allowed size".to_owned(),
        )),
        Some(0) => Ok(String::from_utf8_lossy(&bounded.stdout).into_owned()),
        _ => Err(Failure::Failed(
            String::from_utf8_lossy(&bounded.stderr).trim().to_owned(),
        )),
    }
}

pub(crate) enum Failure {
    Missing,
    Failed(String),
}

impl std::fmt::Display for Failure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Missing => f.write_str("Git is not installed"),
            Self::Failed(message) => f.write_str(message),
        }
    }
}

/// Trims up to 3 trailing bytes belonging to an incomplete UTF-8 multi-byte
/// sequence split across a hard byte-limit truncation boundary, even when
/// earlier bytes in the buffer are non-UTF-8.
fn trim_truncated_utf8_tail(bytes: &[u8]) -> &[u8] {
    let len = bytes.len();
    if len == 0 {
        return bytes;
    }
    let mut start = len;
    let floor = len.saturating_sub(3);
    while start > floor && (bytes[start - 1] & 0xC0) == 0x80 {
        start -= 1;
    }
    if start == 0 {
        return bytes;
    }
    let lead = bytes[start - 1];
    let expected = if lead & 0x80 == 0 {
        1
    } else if lead & 0xE0 == 0xC0 {
        2
    } else if lead & 0xF0 == 0xE0 {
        3
    } else if lead & 0xF8 == 0xF0 {
        4
    } else {
        return bytes;
    };
    let available = len - (start - 1);
    if available < expected {
        &bytes[..start - 1]
    } else {
        bytes
    }
}

struct Bounded {
    stdout: Vec<u8>,
    stderr: Vec<u8>,
    code: Option<i32>,
    truncated: bool,
}

async fn run_bounded(
    command: Command,
    limit: Duration,
    max_bytes: usize,
    cancel: Option<&CancellationToken>,
) -> Result<Bounded, Failure> {
    run_bounded_input(command, limit, max_bytes, None, cancel, true).await
}

async fn read_pipe_bounded<R: tokio::io::AsyncRead + Unpin>(
    mut reader: R,
    max_bytes: usize,
    kill_on_truncate: bool,
    cancel: &CancellationToken,
) -> Result<(Vec<u8>, bool), Failure> {
    let mut captured = Vec::new();
    let mut truncated = false;
    let mut buf = [0u8; 8192];
    loop {
        let read = tokio::select! {
            biased;
            _ = cancel.cancelled(), if kill_on_truncate => return Ok((captured, truncated)),
            result = reader.read(&mut buf) => result.map_err(|error| {
                if kill_on_truncate {
                    cancel.cancel();
                }
                Failure::Failed(error.to_string())
            })?,
        };
        if read == 0 {
            return Ok((captured, truncated));
        }
        let remaining = max_bytes.saturating_sub(captured.len());
        let take = remaining.min(read);
        if take > 0 {
            captured.extend_from_slice(&buf[..take]);
        }
        if read > take {
            truncated = true;
            if kill_on_truncate {
                cancel.cancel();
                return Ok((captured, true));
            }
        }
    }
}

async fn run_bounded_input(
    mut command: Command,
    limit: Duration,
    max_bytes: usize,
    input: Option<&[u8]>,
    cancel: Option<&CancellationToken>,
    kill_on_truncate: bool,
) -> Result<Bounded, Failure> {
    command
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    if input.is_some() {
        command.stdin(Stdio::piped());
    } else {
        command.stdin(Stdio::null());
    }
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Err(Failure::Missing);
        }
        Err(error) => return Err(Failure::Failed(error.to_string())),
    };
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let stdin = child.stdin.take();
    let operation = async {
        let cancel = CancellationToken::new();
        let write = async {
            if let (Some(mut stdin), Some(input)) = (stdin, input) {
                let result = tokio::select! {
                    biased;
                    _ = cancel.cancelled(), if kill_on_truncate => None,
                    result = stdin.write_all(input) => result.err(),
                };
                if let Some(error) = result {
                    return Ok::<_, Failure>(Some(error));
                }
            }
            Ok::<Option<std::io::Error>, Failure>(None)
        };
        let read_stdout = async {
            match stdout {
                Some(stdout) => {
                    read_pipe_bounded(stdout, max_bytes, kill_on_truncate, &cancel).await
                }
                None => Ok((Vec::new(), false)),
            }
        };
        let read_stderr = async {
            match stderr {
                Some(stderr) => {
                    read_pipe_bounded(stderr, max_bytes, kill_on_truncate, &cancel).await
                }
                None => Ok((Vec::new(), false)),
            }
        };
        let (written, out_read, err_read) = tokio::join!(write, read_stdout, read_stderr);
        let (out, out_truncated) = out_read?;
        let (err, err_truncated) = err_read?;
        let truncated = out_truncated || err_truncated;
        if truncated && kill_on_truncate {
            let _ = child.kill().await;
            let _ = child.wait().await;
            return Ok(Bounded {
                stdout: out,
                stderr: err,
                code: None,
                truncated: true,
            });
        }
        let written = written?;
        let code = child
            .wait()
            .await
            .map_err(|error| Failure::Failed(error.to_string()))?
            .code();
        if let Some(error) = written
            && (error.kind() != std::io::ErrorKind::BrokenPipe || code == Some(0))
        {
            return Err(Failure::Failed(error.to_string()));
        }
        Ok(Bounded {
            stdout: out,
            stderr: err,
            code,
            truncated,
        })
    };
    let outcome = {
        let mut operation = Box::pin(operation);
        let cancelled = async {
            match cancel {
                Some(cancel) => cancel.cancelled().await,
                None => std::future::pending::<()>().await,
            }
        };
        tokio::select! {
            biased;
            () = cancelled => None,
            result = tokio::time::timeout(limit, &mut operation) => Some(result),
        }
    };
    match outcome {
        None => {
            let _ = child.kill().await;
            let _ = child.wait().await;
            Err(Failure::Failed("cancelled".into()))
        }
        Some(Err(_)) => {
            let _ = child.kill().await;
            let _ = child.wait().await;
            Err(Failure::Failed("timed out".into()))
        }
        Some(Ok(result)) => result,
    }
}

fn invalid_path(path: &str) -> RpcError {
    RpcError::invalid(format!("{path:?} is not a valid repository path"))
}

fn canonical_target(target: &Path) -> Result<PathBuf, RpcError> {
    let mut current = target.to_path_buf();
    let mut suffix: Vec<OsString> = Vec::new();
    loop {
        if let Ok(canonical) = std::fs::canonicalize(&current) {
            let mut resolved = canonical;
            for component in suffix.iter().rev() {
                resolved.push(component);
            }
            return Ok(resolved);
        }
        let name = current.file_name().map(|name| name.to_os_string());
        let Some(parent) = current.parent() else {
            return Err(RpcError::app(
                -32000,
                "git_failed",
                format!("Cannot resolve {}", target.display()),
            ));
        };
        let Some(name) = name else {
            return Err(RpcError::app(
                -32000,
                "git_failed",
                format!("Cannot resolve {}", target.display()),
            ));
        };
        suffix.push(name);
        current = parent.to_path_buf();
    }
}

fn has_git_dir_component(path: &Path) -> bool {
    path.components().any(|component| {
        matches!(
            component,
            Component::Normal(name) if name.to_string_lossy().eq_ignore_ascii_case(".git")
        )
    })
}

/// A repository-relative path whose components stay inside `root`, including
/// through symlinks: only `Normal` components are allowed and the resolved
/// target (or nearest existing ancestor for a deleted file) must remain under
/// the canonical repository root.
fn validate_repo_path_blocking(root: &str, path: &str) -> Result<PathBuf, RpcError> {
    if path.is_empty()
        || path.contains('\0')
        || path.starts_with('-')
        || Path::new(path).is_absolute()
    {
        return Err(invalid_path(path));
    }
    let relative = Path::new(path);
    if relative
        .components()
        .any(|component| !matches!(component, Component::Normal(_)))
        || has_git_dir_component(relative)
    {
        return Err(invalid_path(path));
    }
    let canonical_root = std::fs::canonicalize(root)
        .map_err(|error| RpcError::app(-32000, "git_failed", error.to_string()))?;
    let resolved = canonical_target(&Path::new(root).join(relative))?;
    let Ok(resolved_rel) = resolved.strip_prefix(&canonical_root) else {
        return Err(RpcError::invalid(format!(
            "{path:?} escapes the repository"
        )));
    };
    if has_git_dir_component(resolved_rel) {
        return Err(invalid_path(path));
    }
    Ok(relative.to_path_buf())
}

async fn validate_repo_path(root: &str, path: &str) -> Result<PathBuf, RpcError> {
    let (root, path) = (root.to_owned(), path.to_owned());
    tokio::task::spawn_blocking(move || validate_repo_path_blocking(&root, &path))
        .await
        .map_err(|error| RpcError::app(-32000, "git_failed", error.to_string()))?
}

fn escape_git_apply_glob(path: &str) -> String {
    let mut escaped = String::with_capacity(path.len());
    for ch in path.chars() {
        if matches!(ch, '*' | '?' | '[' | ']' | '\\') {
            escaped.push('\\');
        }
        escaped.push(ch);
    }
    escaped
}

/// A single-file unified diff may only name `target` in every file header.
fn validate_patch_targets(patch: &str, target: &str) -> Result<(), RpcError> {
    let invalid = |message: String| RpcError::invalid(message);
    let mut old_remaining = 0usize;
    let mut new_remaining = 0usize;
    let mut in_hunk = false;
    let mut saw_header = false;
    let mut saw_target = false;
    let mut lines = patch.lines().peekable();
    while let Some(line) = lines.next() {
        if line.starts_with("@@") {
            let (old, new) = parse_hunk_counts(line)
                .ok_or_else(|| invalid("patch contains a malformed hunk header".into()))?;
            old_remaining = old;
            new_remaining = new;
            in_hunk = old > 0 || new > 0;
            continue;
        }
        if let Some(rest) = line.strip_prefix("diff --git ") {
            saw_header = true;
            in_hunk = false;
            old_remaining = 0;
            new_remaining = 0;
            if !diff_header_matches(rest, target) {
                return Err(invalid(format!("patch may only modify {target}")));
            }
            saw_target = true;
            continue;
        }
        // Even inside an overcounted hunk (`--recount` ignores declared counts),
        // a `--- ` line immediately followed by `+++ ` starts a new file header
        // in `git apply` and must be validated against `target`.
        if in_hunk
            && line.starts_with("--- ")
            && lines.peek().is_some_and(|next| next.starts_with("+++ "))
        {
            in_hunk = false;
            old_remaining = 0;
            new_remaining = 0;
        }
        if in_hunk {
            match line.as_bytes().first().copied() {
                None => {
                    old_remaining = old_remaining.saturating_sub(1);
                    new_remaining = new_remaining.saturating_sub(1);
                }
                Some(b' ') => {
                    old_remaining = old_remaining.saturating_sub(1);
                    new_remaining = new_remaining.saturating_sub(1);
                }
                Some(b'-') => old_remaining = old_remaining.saturating_sub(1),
                Some(b'+') => new_remaining = new_remaining.saturating_sub(1),
                Some(b'\\') => {}
                Some(_) => {
                    in_hunk = false;
                }
            }
            if in_hunk {
                if old_remaining == 0 && new_remaining == 0 {
                    in_hunk = false;
                }
                continue;
            }
        }
        if !in_hunk {
            let first = line.as_bytes().first().copied();
            if matches!(first, Some(b' ') | Some(b'+') | Some(b'-') | Some(b'\\'))
                && !line.starts_with("--- ")
                && !line.starts_with("+++ ")
            {
                // A hunk whose header undercounts its lines (tolerated by
                // `--recount`) continues here.
                continue;
            }
        }
        if let Some(rest) = line.strip_prefix("--- ") {
            saw_header = true;
            if !patch_token_is_null(rest) {
                if !patch_file_path_matches(rest, "a/", target) {
                    return Err(invalid(format!("patch may only modify {target}")));
                }
                saw_target = true;
            }
            continue;
        }
        if let Some(rest) = line.strip_prefix("+++ ") {
            saw_header = true;
            if !patch_token_is_null(rest) {
                if !patch_file_path_matches(rest, "b/", target) {
                    return Err(invalid(format!("patch may only modify {target}")));
                }
                saw_target = true;
            }
            continue;
        }
        if let Some(mode) = line
            .strip_prefix("old mode ")
            .or_else(|| line.strip_prefix("new mode "))
            .or_else(|| line.strip_prefix("deleted file mode "))
            .or_else(|| line.strip_prefix("new file mode "))
        {
            if !matches!(mode.trim(), "100644" | "100755") {
                return Err(invalid(format!(
                    "patch contains an unsupported file mode ({})",
                    mode.trim()
                )));
            }
            continue;
        }
        if let Some(rest) = line.strip_prefix("index ") {
            let mut parts = rest.trim().split_whitespace();
            let Some(_range) = parts.next() else {
                return Err(invalid("patch contains an unsupported index header".into()));
            };
            if let Some(mode) = parts.next() {
                if !matches!(mode, "100644" | "100755") {
                    return Err(invalid(format!(
                        "patch contains an unsupported file mode ({mode})"
                    )));
                }
            }
            if parts.next().is_some() {
                return Err(invalid("patch contains an unsupported index header".into()));
            }
            continue;
        }
        if line.is_empty()
            || line.starts_with('\\')
            || line.starts_with("similarity index ")
            || line.starts_with("dissimilarity index ")
        {
            continue;
        }
        if let Some(rest) = line
            .strip_prefix("rename from ")
            .or_else(|| line.strip_prefix("rename to "))
            .or_else(|| line.strip_prefix("copy from "))
            .or_else(|| line.strip_prefix("copy to "))
        {
            saw_header = true;
            let trimmed = rest.trim();
            if trimmed.starts_with('"') && trimmed.contains('\\') {
                return Err(invalid("patch contains an unsupported quoted path".into()));
            }
            let path = trimmed
                .strip_prefix('"')
                .and_then(|s| s.strip_suffix('"'))
                .unwrap_or(trimmed);
            if path != target {
                return Err(invalid(format!("patch may only modify {target}")));
            }
            saw_target = true;
            continue;
        }
        if line.starts_with("Binary files ") || line == "GIT binary patch" {
            return Err(invalid("binary patches are not supported".into()));
        }
        return Err(invalid("patch contains an unsupported header".into()));
    }
    if !saw_header || !saw_target {
        return Err(invalid(format!("patch does not target {target}")));
    }
    Ok(())
}

fn parse_hunk_counts(line: &str) -> Option<(usize, usize)> {
    let rest = line.strip_prefix("@@ ")?;
    let end = rest.find(" @@")?;
    let mut parts = rest[..end].split_whitespace();
    let old = parts.next()?.strip_prefix('-')?;
    let new = parts.next()?.strip_prefix('+')?;
    Some((hunk_range_count(old)?, hunk_range_count(new)?))
}

fn hunk_range_count(range: &str) -> Option<usize> {
    let (start, count) = match range.split_once(',') {
        Some((start, count)) => (start, count.parse::<usize>().ok()?),
        None => (range, 1),
    };
    start.parse::<u64>().ok()?;
    Some(count)
}

fn patch_file_path_matches(raw: &str, prefix: &str, target: &str) -> bool {
    let token = raw.split('\t').next().unwrap_or(raw).trim();
    if token == "/dev/null" {
        return true;
    }
    let unquoted = if let Some(inner) = token.strip_prefix('"').and_then(|s| s.strip_suffix('"')) {
        // Reject C-escaped quoted paths (`\"`, octal escapes, etc.) so git apply
        // cannot decode a different repository path than the validated target.
        if inner.contains('\\') {
            return false;
        }
        inner
    } else if token.contains('"') {
        return false;
    } else {
        token
    };
    let Some(path) = unquoted.strip_prefix(prefix) else {
        return false;
    };
    path == target
}

fn patch_token_is_null(raw: &str) -> bool {
    raw.split('\t')
        .next()
        .unwrap_or(raw)
        .trim()
        .trim_matches('"')
        == "/dev/null"
}

fn diff_header_matches(rest: &str, target: &str) -> bool {
    let rest = rest.trim();
    let (a, b) = (format!("a/{target}"), format!("b/{target}"));
    rest == format!("{a} {b}") || rest == format!("\"{a}\" \"{b}\"")
}

async fn validate_paths(root: &str, paths: &[String]) -> Result<Vec<PathBuf>, RpcError> {
    if paths.is_empty() {
        return Err(RpcError::invalid("At least one path is required"));
    }
    if paths.len() > MAX_PATHS {
        return Err(RpcError::invalid(format!(
            "at most {MAX_PATHS} paths at a time"
        )));
    }
    let (root, paths) = (root.to_owned(), paths.to_vec());
    tokio::task::spawn_blocking(move || {
        paths
            .iter()
            .map(|path| validate_repo_path_blocking(&root, path))
            .collect()
    })
    .await
    .map_err(|error| RpcError::app(-32000, "git_failed", error.to_string()))?
}

type Numstat = HashMap<String, (Option<u64>, Option<u64>, bool)>;

fn parse_numstat(output: &str) -> Numstat {
    let mut stats = HashMap::new();
    let mut fields = output.split('\0');
    while let Some(entry) = fields.next() {
        if entry.is_empty() {
            continue;
        }
        let mut parts = entry.splitn(3, '\t');
        let added = parts.next().unwrap_or_default();
        let removed = parts.next().unwrap_or_default();
        let path = parts.next().unwrap_or_default();
        let path = if path.is_empty() {
            let _old = fields.next();
            fields.next().unwrap_or_default().to_owned()
        } else {
            path.to_owned()
        };
        if path.is_empty() {
            continue;
        }
        let binary = added == "-" || removed == "-";
        let added = if binary { None } else { added.parse().ok() };
        let removed = if binary { None } else { removed.parse().ok() };
        stats.insert(path, (added, removed, binary));
    }
    stats
}

fn is_conflict(x: char, y: char) -> bool {
    matches!(
        (x, y),
        ('D', 'D') | ('A', 'U') | ('U', 'D') | ('U', 'A') | ('D', 'U') | ('A', 'A') | ('U', 'U')
    )
}

fn status_code(code: char, conflict: bool) -> &'static str {
    if conflict {
        return "U";
    }
    match code {
        'M' | 'T' => "M",
        'A' => "A",
        'D' => "D",
        'R' => "R",
        'C' => "C",
        'U' => "U",
        '?' => "?",
        _ => "M",
    }
}

fn changed_file(
    path: String,
    old_path: Option<String>,
    status: &str,
    stats: Option<&(Option<u64>, Option<u64>, bool)>,
) -> GitChangedFile {
    let (added, removed, binary) = match stats {
        Some((added, removed, binary)) => (*added, *removed, *binary),
        None => (None, None, false),
    };
    GitChangedFile {
        path,
        old_path,
        status: status.to_owned(),
        added,
        removed,
        binary,
    }
}

fn push_capped(files: &mut Vec<GitChangedFile>, file: GitChangedFile, truncated: &mut bool) {
    if files.len() < MAX_CHANGED_FILES {
        files.push(file);
    } else {
        *truncated = true;
    }
}

struct StatusRecord {
    x: char,
    y: char,
    path: String,
    old_path: Option<String>,
}

/// Streams `git status --porcelain=v1 -z` records so a large tree cannot
/// allocate its whole status output; a record past `MAX_CHANGED_FILES` marks
/// the response truncated and stops the child.
async fn read_status_records(
    mut command: Command,
    limit: Duration,
    cancel: &CancellationToken,
) -> Result<(Vec<StatusRecord>, bool), Failure> {
    command
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .stdin(Stdio::null())
        .kill_on_drop(true);
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Err(Failure::Missing);
        }
        Err(error) => return Err(Failure::Failed(error.to_string())),
    };
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let stderr_task = tokio::spawn(async move {
        let mut collected = Vec::new();
        if let Some(mut stderr) = stderr {
            let mut buffer = [0u8; 8192];
            loop {
                match stderr.read(&mut buffer).await {
                    Ok(0) | Err(_) => break,
                    Ok(read) => {
                        if collected.len() < MAX_RUN_OUTPUT_BYTES {
                            let take = (MAX_RUN_OUTPUT_BYTES - collected.len()).min(read);
                            collected.extend_from_slice(&buffer[..take]);
                        }
                    }
                }
            }
        }
        collected
    });
    let operation = async {
        let Some(stdout) = stdout else {
            return Ok::<_, Failure>((Vec::new(), false));
        };
        const MAX_STATUS_RECORD_BYTES: usize = 64 * 1024;
        async fn read_nul_record<R: tokio::io::AsyncBufRead + Unpin>(
            reader: &mut R,
            out: &mut Vec<u8>,
        ) -> Result<usize, Failure> {
            use tokio::io::AsyncReadExt as _;
            out.clear();
            let read = reader
                .take((MAX_STATUS_RECORD_BYTES + 1) as u64)
                .read_until(b'\0', out)
                .await
                .map_err(|error| Failure::Failed(error.to_string()))?;
            if read == 0 {
                return Ok(0);
            }
            if out.len() > MAX_STATUS_RECORD_BYTES && out.last() != Some(&b'\0') {
                return Err(Failure::Failed(
                    "git status output record exceeded 64 KiB limit".into(),
                ));
            }
            if out.last() == Some(&b'\0') {
                out.pop();
            }
            Ok(read)
        }
        let mut reader = BufReader::new(stdout);
        let mut records = Vec::new();
        let mut truncated = false;
        let mut record = Vec::new();
        loop {
            let read = read_nul_record(&mut reader, &mut record).await?;
            if read == 0 {
                break;
            }
            if record.is_empty() {
                continue;
            }
            let raw = record.as_slice();
            if raw.len() < 3 || raw[2] != b' ' {
                continue;
            }
            let x = raw[0] as char;
            let y = raw[1] as char;
            let renamed = matches!(x, 'R' | 'C') || matches!(y, 'R' | 'C');
            let path = String::from_utf8_lossy(&raw[3..]).into_owned();
            let old_path = if renamed {
                let mut old = Vec::new();
                read_nul_record(&mut reader, &mut old).await?;
                (!old.is_empty()).then(|| String::from_utf8_lossy(&old).into_owned())
            } else {
                None
            };
            if x == '!' || y == '!' || ((x == '?' || y == '?') && !(x == '?' && y == '?')) {
                continue;
            }
            if records.len() >= MAX_CHANGED_FILES {
                truncated = true;
                break;
            }
            records.push(StatusRecord {
                x,
                y,
                path,
                old_path,
            });
        }
        Ok::<_, Failure>((records, truncated))
    };
    let outcome = {
        let mut operation = Box::pin(operation);
        let cancelled = async {
            cancel.cancelled().await;
        };
        tokio::select! {
            biased;
            () = cancelled => None,
            result = tokio::time::timeout(limit, &mut operation) => Some(result),
        }
    };
    let (records, truncated) = match outcome {
        None => {
            let _ = child.kill().await;
            let _ = child.wait().await;
            let _ = stderr_task.await;
            return Err(Failure::Failed("cancelled".into()));
        }
        Some(Err(_)) => {
            let _ = child.kill().await;
            let _ = child.wait().await;
            let _ = stderr_task.await;
            return Err(Failure::Failed("timed out".into()));
        }
        Some(Ok(Err(error))) => {
            let _ = child.kill().await;
            let _ = child.wait().await;
            let _ = stderr_task.await;
            return Err(error);
        }
        Some(Ok(Ok((records, truncated)))) => (records, truncated),
    };
    if truncated {
        let _ = child.kill().await;
        let _ = child.wait().await;
        let _ = stderr_task.await;
        return Ok((records, true));
    }
    let status = match child.wait().await {
        Ok(status) => status,
        Err(error) => {
            let _ = stderr_task.await;
            return Err(Failure::Failed(error.to_string()));
        }
    };
    let stderr = stderr_task.await.unwrap_or_default();
    if status.success() {
        Ok((records, false))
    } else {
        Err(Failure::Failed(
            String::from_utf8_lossy(&stderr).trim().to_owned(),
        ))
    }
}

/// Where a worktree on `branch` of the repository whose main worktree is
/// `main` goes under `worktrees`: one directory per repository, named after
/// it and a hash of its path, holding one directory per branch.
pub(crate) fn worktree_path(worktrees: &Path, main: &str, branch: &str) -> PathBuf {
    let repository = Path::new(main)
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "repository".into());
    let digest = Sha256::digest(main.as_bytes());
    let group = format!("{repository}-{}", hex(&digest[..4]));
    let leaf: String = branch
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || c == '-' || c == '_' || c == '.' {
                c
            } else {
                '-'
            }
        })
        .collect();
    worktrees.join(group).join(leaf)
}

fn git_failed(failure: Failure) -> RpcError {
    match failure {
        Failure::Missing => RpcError::app(-32000, "git_missing", "Git is not installed"),
        Failure::Failed(message) => RpcError::app(-32000, "git_failed", message),
    }
}

pub(crate) async fn place_root(path: &str) -> Place {
    place_root_with_cancel(path, None).await
}

async fn place_root_with_cancel(path: &str, cancel: Option<&CancellationToken>) -> Place {
    let dir = Path::new(path);
    let mut place = Place {
        path: path.to_owned(),
        root: None,
        main: None,
        branch: None,
    };
    if !dir.is_absolute() {
        return place;
    }
    let mut command = git(dir);
    command.args([
        "rev-parse",
        "--path-format=absolute",
        "--show-toplevel",
        "--git-common-dir",
    ]);
    let Ok(found) = run_inner(command, GIT_TIMEOUT, cancel).await else {
        return place;
    };
    let mut lines = found.lines();
    let (Some(root), Some(common)) = (lines.next(), lines.next()) else {
        return place;
    };
    let common = Path::new(common);
    let main = match common.file_name() {
        Some(name) if name == ".git" => common.parent().map(Path::to_path_buf),
        _ => None,
    }
    .unwrap_or_else(|| PathBuf::from(root));
    place.root = Some(root.to_owned());
    place.main = Some(main.to_string_lossy().into_owned());
    place
}

pub(crate) async fn place(path: &str) -> Place {
    place_with_cancel(path, None).await
}

pub(crate) async fn place_with_cancel(path: &str, cancel: Option<&CancellationToken>) -> Place {
    let dir = Path::new(path);
    let mut place = Place {
        path: path.to_owned(),
        root: None,
        main: None,
        branch: None,
    };
    if !dir.is_absolute() {
        return place;
    }
    let mut command = git(dir);
    command.args([
        "rev-parse",
        "--path-format=absolute",
        "--show-toplevel",
        "--git-common-dir",
        "--git-dir",
    ]);
    let Ok(found) = run_inner(command, GIT_TIMEOUT, cancel).await else {
        return place;
    };
    let mut lines = found.lines();
    let (Some(root), Some(common), Some(git_dir)) = (lines.next(), lines.next(), lines.next())
    else {
        return place;
    };
    let common = Path::new(common);
    let main = match common.file_name() {
        Some(name) if name == ".git" => common.parent().map(Path::to_path_buf),
        _ => None,
    }
    .unwrap_or_else(|| PathBuf::from(root));
    place.branch = branch_from_head(Path::new(git_dir), dir, cancel).await;
    place.root = Some(root.to_owned());
    place.main = Some(main.to_string_lossy().into_owned());
    place
}

async fn place_owned(path: String, cancel: Option<&CancellationToken>) -> Place {
    place_with_cancel(&path, cancel).await
}

/// The branch from `git_dir/HEAD`; none for a detached HEAD. Falls back to
/// `symbolic-ref` for a reftable repository or an unreadable HEAD.
async fn branch_from_head(
    git_dir: &Path,
    dir: &Path,
    cancel: Option<&CancellationToken>,
) -> Option<String> {
    if let Ok(head) = tokio::fs::read_to_string(git_dir.join("HEAD")).await {
        let trimmed = head.trim();
        if let Some(branch) = trimmed
            .strip_prefix("ref: refs/heads/")
            .filter(|branch| !branch.is_empty() && *branch != ".invalid")
        {
            return Some(branch.to_owned());
        }
        if (trimmed.len() == 40 || trimmed.len() == 64)
            && trimmed.bytes().all(|byte| byte.is_ascii_hexdigit())
        {
            return None;
        }
    }
    branch(dir, cancel).await
}

/// The branch checked out in `dir`; none on a detached HEAD.
async fn branch(dir: &Path, cancel: Option<&CancellationToken>) -> Option<String> {
    let mut command = git(dir);
    command.args(["symbolic-ref", "--short", "-q", "HEAD"]);
    run_inner(command, GIT_TIMEOUT, cancel)
        .await
        .ok()
        .map(|branch| branch.trim().to_owned())
        .filter(|branch| !branch.is_empty())
}

struct GitWorkspace {
    /// `<product home>/worktrees`; absent without a product home.
    worktrees: Option<PathBuf>,
    settings: Arc<SettingsService>,
}

impl GitWorkspace {
    async fn inspect(
        &self,
        request: InspectRequest,
        cancel: &CancellationToken,
    ) -> Result<Value, RpcError> {
        if request.paths.len() > MAX_PATHS {
            return Err(RpcError::invalid(format!(
                "at most {MAX_PATHS} paths at a time"
            )));
        }
        let places = futures_util::stream::iter(
            request
                .paths
                .into_iter()
                .map(|path| place_owned(path, Some(cancel))),
        )
        .buffered(8)
        .collect::<Vec<_>>()
        .await;
        reply(json!({ "places": places }))
    }

    async fn managed(&self, root: &Path) -> bool {
        let Some(worktrees) = self.worktrees.as_deref() else {
            return false;
        };
        let Ok(worktrees) = tokio::fs::canonicalize(worktrees).await else {
            return false;
        };
        let root_canon = tokio::fs::canonicalize(root)
            .await
            .unwrap_or_else(|_| root.to_path_buf());
        // Managed worktrees always live at exact depth 2: `<worktrees>/<repo>/<branch>`.
        root_canon.parent().and_then(Path::parent) == Some(worktrees.as_path())
    }

    async fn status(
        &self,
        request: CwdRequest,
        cancel: &CancellationToken,
    ) -> Result<Value, RpcError> {
        let found = place_root_with_cancel(&request.cwd, Some(cancel)).await;
        let (Some(root), Some(main)) = (found.root, found.main) else {
            return Err(not_repository());
        };
        let mut command = git(Path::new(&root));
        command.args(["status", "--porcelain=v2", "--branch", "-z"]);
        command
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        let mut child = command.spawn().map_err(|error| {
            if error.kind() == std::io::ErrorKind::NotFound {
                git_failed(Failure::Missing)
            } else {
                git_failed(Failure::Failed(error.to_string()))
            }
        })?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| git_failed(Failure::Failed("git stdout unavailable".into())))?;
        let stderr = child
            .stderr
            .take()
            .ok_or_else(|| git_failed(Failure::Failed("git stderr unavailable".into())))?;
        let pipe_cancel = CancellationToken::new();
        let read_status = async {
            let parse_stdout = async {
                const MAX_STATUS_RECORD_BYTES: usize = 64 * 1024;
                let mut reader = tokio::io::BufReader::new(stdout);
                let mut buf = Vec::new();
                let mut branch_name = None;
                let mut upstream = None;
                let mut ahead = 0u64;
                let mut behind = 0u64;
                let mut changed = 0u64;
                let mut skip_next = false;
                loop {
                    use tokio::io::AsyncReadExt as _;
                    buf.clear();
                    let read = tokio::io::AsyncBufReadExt::read_until(
                        &mut (&mut reader).take((MAX_STATUS_RECORD_BYTES + 1) as u64),
                        0,
                        &mut buf,
                    )
                    .await
                    .map_err(|error| Failure::Failed(error.to_string()))?;
                    if read == 0 {
                        break;
                    }
                    if buf.len() > MAX_STATUS_RECORD_BYTES && buf.last() != Some(&0) {
                        return Err(Failure::Failed(
                            "git status output record exceeded 64 KiB limit".into(),
                        ));
                    }
                    if buf.last() == Some(&0) {
                        buf.pop();
                    }
                    if skip_next {
                        skip_next = false;
                        continue;
                    }
                    if buf.is_empty() {
                        continue;
                    }
                    if buf[0] == b'#' {
                        let line = String::from_utf8_lossy(&buf);
                        if let Some(name) = line.strip_prefix("# branch.head ") {
                            if name == "(detached)" {
                                branch_name = None;
                            } else {
                                branch_name = Some(name.to_owned());
                            }
                        } else if let Some(name) = line.strip_prefix("# branch.upstream ") {
                            upstream = Some(name.to_owned());
                        } else if let Some(counts) = line.strip_prefix("# branch.ab ") {
                            let mut counts = counts.split(' ');
                            ahead = counts
                                .next()
                                .and_then(|count| count.trim_start_matches('+').parse().ok())
                                .unwrap_or(0);
                            behind = counts
                                .next()
                                .and_then(|count| count.trim_start_matches('-').parse().ok())
                                .unwrap_or(0);
                        }
                    } else if buf[0] != b'!' {
                        changed += 1;
                        // Porcelain v2 `-z` emits a second NUL-delimited path for
                        // renames/copies (`2 ...`).
                        if buf[0] == b'2' {
                            skip_next = true;
                        }
                    }
                }
                Ok::<_, Failure>((branch_name, upstream, ahead, behind, changed))
            };
            let drain_stderr = read_pipe_bounded(stderr, 64 * 1024, false, &pipe_cancel);
            let (parsed, err_bytes) = tokio::try_join!(parse_stdout, drain_stderr)?;
            let exit = child
                .wait()
                .await
                .map_err(|error| Failure::Failed(error.to_string()))?;
            if !exit.success() {
                let detail = String::from_utf8_lossy(&err_bytes.0).trim().to_owned();
                return Err(Failure::Failed(if detail.is_empty() {
                    "git status failed".to_owned()
                } else {
                    detail
                }));
            }
            Ok::<_, Failure>(parsed)
        };
        let (branch_name, upstream, ahead, behind, changed) = tokio::select! {
            biased;
            _ = cancel.cancelled() => {
                let _ = child.kill().await;
                return Err(git_failed(Failure::Failed("git cancelled".into())));
            }
            res = tokio::time::timeout(GIT_TIMEOUT, read_status) => {
                match res {
                    Ok(Ok(parsed)) => parsed,
                    Ok(Err(err)) => return Err(git_failed(err)),
                    Err(_) => {
                        let _ = child.kill().await;
                        return Err(git_failed(Failure::Failed("git status timed out".into())));
                    }
                }
            }
        };
        // An unborn repository reports `# branch.oid (initial)`; `branch.head`
        // still names the checked-out branch.
        let root_canon = tokio::fs::canonicalize(&root)
            .await
            .unwrap_or_else(|_| PathBuf::from(&root));
        let main_canon = tokio::fs::canonicalize(&main)
            .await
            .unwrap_or_else(|_| PathBuf::from(&main));
        let managed = root_canon != main_canon && self.managed(&root_canon).await;
        reply(json!({
            "root": root,
            "main": main,
            "branch": branch_name,
            "upstream": upstream,
            "ahead": ahead,
            "behind": behind,
            "changed": changed,
            "managed": managed,
        }))
    }

    async fn changes(
        &self,
        request: CwdRequest,
        cancel: &CancellationToken,
    ) -> Result<Value, RpcError> {
        let found = place_with_cancel(&request.cwd, Some(cancel)).await;
        let Some(root) = found.root else {
            return Err(not_repository());
        };
        let dir = Path::new(&root);

        let mut command = git(dir);
        command.args([
            "-c",
            "core.quotepath=false",
            "status",
            "--porcelain=v1",
            "-z",
            "-uall",
        ]);
        let status_command = command;

        let mut command = git(dir);
        command.args([
            "-c",
            "core.quotepath=false",
            "diff",
            "--no-ext-diff",
            "--no-textconv",
            "--numstat",
            "-z",
        ]);
        let unstaged_command = command;

        let mut command = git(dir);
        command.args([
            "-c",
            "core.quotepath=false",
            "diff",
            "--cached",
            "--no-ext-diff",
            "--no-textconv",
            "--numstat",
            "-z",
        ]);
        let staged_command = command;
        let (status, unstaged_stats, staged_stats) = tokio::join!(
            read_status_records(status_command, GIT_TIMEOUT, cancel),
            run_cancelled(unstaged_command, GIT_TIMEOUT, cancel),
            run_cancelled(staged_command, GIT_TIMEOUT, cancel),
        );
        let (records, status_truncated) = status.map_err(git_failed)?;
        let unstaged_stats = match unstaged_stats {
            Ok(output) => parse_numstat(&output),
            Err(Failure::Missing) => return Err(git_failed(Failure::Missing)),
            Err(Failure::Failed(_)) => HashMap::new(),
        };
        let staged_stats = match staged_stats {
            Ok(output) => parse_numstat(&output),
            Err(Failure::Missing) => return Err(git_failed(Failure::Missing)),
            Err(Failure::Failed(_)) => HashMap::new(),
        };

        let (mut staged, mut unstaged, mut untracked) = (Vec::new(), Vec::new(), Vec::new());
        let mut truncated = status_truncated;
        for StatusRecord {
            x,
            y,
            path,
            old_path,
        } in records
        {
            if x == '?' || y == '?' {
                if x == '?' && y == '?' {
                    push_capped(
                        &mut untracked,
                        changed_file(path, None, "?", None),
                        &mut truncated,
                    );
                }
                continue;
            }
            if x == '!' || y == '!' {
                continue;
            }
            let conflict = is_conflict(x, y);
            if x != ' ' {
                let status = status_code(x, conflict);
                let old = matches!(x, 'R' | 'C').then(|| old_path.clone()).flatten();
                push_capped(
                    &mut staged,
                    changed_file(path.clone(), old, status, staged_stats.get(&path)),
                    &mut truncated,
                );
            }
            if y != ' ' {
                let status = status_code(y, conflict);
                let old = matches!(y, 'R' | 'C').then(|| old_path.clone()).flatten();
                push_capped(
                    &mut unstaged,
                    changed_file(path.clone(), old, status, unstaged_stats.get(&path)),
                    &mut truncated,
                );
            }
        }
        reply(json!({
            "root": root,
            "branch": found.branch,
            "staged": staged,
            "unstaged": unstaged,
            "untracked": untracked,
            "truncated": truncated,
        }))
    }

    async fn diff(
        &self,
        request: DiffRequest,
        cancel: &CancellationToken,
    ) -> Result<Value, RpcError> {
        let found = place_root_with_cancel(&request.cwd, Some(cancel)).await;
        let Some(root) = found.root else {
            return Err(not_repository());
        };
        let relative = validate_repo_path(&root, &request.path).await?;
        let dir = Path::new(&root);
        let result = if request.staged {
            let mut command = git(dir);
            command
                .args([
                    "-c",
                    "core.quotepath=false",
                    "diff",
                    "--cached",
                    "--no-ext-diff",
                    "--no-textconv",
                    "--no-color",
                    "--",
                ])
                .arg(&relative);
            run_bounded(command, GIT_TIMEOUT, MAX_DIFF_BYTES, Some(cancel))
                .await
                .map_err(git_failed)?
        } else {
            let mut command = git(dir);
            command
                .args([
                    "-c",
                    "core.quotepath=false",
                    "diff",
                    "--no-ext-diff",
                    "--no-textconv",
                    "--no-color",
                    "--",
                ])
                .arg(&relative);
            let tracked = run_bounded(command, GIT_TIMEOUT, MAX_DIFF_BYTES, Some(cancel))
                .await
                .map_err(git_failed)?;
            if tracked.stdout.is_empty() && !tracked.truncated && tracked.code == Some(0) {
                let mut command = git(dir);
                command
                    .args(["ls-files", "--others", "--exclude-standard", "-z", "--"])
                    .arg(&relative);
                let untracked = run_cancelled(command, GIT_TIMEOUT, cancel)
                    .await
                    .map_err(git_failed)?;
                if untracked.is_empty() {
                    tracked
                } else {
                    let mut command = git(dir);
                    command
                        .args([
                            "-c",
                            "core.quotepath=false",
                            "diff",
                            "--no-index",
                            "--no-ext-diff",
                            "--no-textconv",
                            "--no-color",
                            "--",
                            "/dev/null",
                        ])
                        .arg(&relative);
                    run_bounded(command, GIT_TIMEOUT, MAX_DIFF_BYTES, Some(cancel))
                        .await
                        .map_err(git_failed)?
                }
            } else {
                tracked
            }
        };
        let permitted = result.code == Some(0) || (!request.staged && result.code == Some(1));
        if !result.truncated && !permitted {
            let detail = String::from_utf8_lossy(&result.stderr).trim().to_owned();
            let detail = if detail.is_empty() {
                "git diff failed".to_owned()
            } else {
                detail
            };
            return Err(git_failed(Failure::Failed(detail)));
        }
        let stdout = if result.truncated {
            trim_truncated_utf8_tail(&result.stdout)
        } else {
            &result.stdout[..]
        };
        let mut text = String::from_utf8_lossy(stdout).into_owned();
        let binary = stdout.contains(&0)
            || text
                .lines()
                .any(|line| line.starts_with("Binary files ") && line.ends_with(" differ"));
        if binary {
            return reply(json!({
                "path": request.path,
                "diff": "",
                "truncated": false,
                "binary": true,
            }));
        }
        if result.truncated {
            let mut end = text.len().min(MAX_DIFF_BYTES);
            while end > 0 && !text.is_char_boundary(end) {
                end -= 1;
            }
            text.truncate(end);
        }
        reply(json!({
            "path": request.path,
            "diff": text,
            "truncated": result.truncated,
            "binary": false,
        }))
    }

    async fn stage(&self, request: PathsRequest) -> Result<Value, RpcError> {
        let found = place_root(&request.cwd).await;
        let Some(root) = found.root else {
            return Err(not_repository());
        };
        let dir = Path::new(&root);
        if request.all {
            let mut command = git(dir);
            command.args(["add", "-A"]);
            run(command, GIT_TIMEOUT).await.map_err(git_failed)?;
        } else {
            let paths = validate_paths(&root, &request.paths).await?;
            let mut command = git(dir);
            command.arg("add").arg("--").args(&paths);
            run(command, GIT_TIMEOUT).await.map_err(git_failed)?;
        }
        reply(json!({}))
    }

    async fn unstage(&self, request: PathsRequest) -> Result<Value, RpcError> {
        let found = place_root(&request.cwd).await;
        let Some(root) = found.root else {
            return Err(not_repository());
        };
        let dir = Path::new(&root);
        let mut head = git(dir);
        head.args(["rev-parse", "--verify", "HEAD"]);
        let has_head = match run(head, GIT_TIMEOUT).await {
            Ok(_) => true,
            Err(Failure::Missing) => return Err(git_failed(Failure::Missing)),
            Err(Failure::Failed(_)) => false,
        };
        if has_head {
            if request.all {
                let mut command = git(dir);
                command.args(["reset", "-q", "HEAD"]);
                run(command, GIT_TIMEOUT).await.map_err(git_failed)?;
            } else {
                let paths = validate_paths(&root, &request.paths).await?;
                let mut command = git(dir);
                command.args(["restore", "--staged", "--"]).args(&paths);
                match run(command, GIT_TIMEOUT).await {
                    Ok(_) => {}
                    Err(Failure::Missing) => return Err(git_failed(Failure::Missing)),
                    Err(Failure::Failed(_)) => {
                        let mut fallback = git(dir);
                        fallback.args(["reset", "-q", "HEAD", "--"]).args(&paths);
                        run(fallback, GIT_TIMEOUT).await.map_err(git_failed)?;
                    }
                }
            }
        } else if request.all {
            let mut command = git(dir);
            command.args(["rm", "-rf", "--cached", "--ignore-unmatch", "."]);
            run(command, GIT_TIMEOUT).await.map_err(git_failed)?;
        } else {
            let paths = validate_paths(&root, &request.paths).await?;
            let mut command = git(dir);
            command
                .args(["rm", "-f", "--cached", "--ignore-unmatch", "--"])
                .args(&paths);
            run(command, GIT_TIMEOUT).await.map_err(git_failed)?;
        }
        reply(json!({}))
    }

    async fn apply_patch(
        &self,
        request: ApplyPatchRequest,
        cancel: &CancellationToken,
    ) -> Result<Value, RpcError> {
        let found = place_root_with_cancel(&request.cwd, Some(cancel)).await;
        let Some(root) = found.root else {
            return Err(not_repository());
        };
        let relative = validate_repo_path(&root, &request.path).await?;
        if request.patch.is_empty() {
            return Err(RpcError::invalid("patch must not be empty"));
        }
        if request.patch.len() > MAX_APPLY_PATCH_BYTES {
            return Err(RpcError::invalid(format!(
                "patch exceeds {MAX_APPLY_PATCH_BYTES} bytes"
            )));
        }
        if request.patch.contains('\0') {
            return Err(RpcError::invalid("patch must not contain NUL"));
        }
        let relative_text = relative.to_string_lossy().replace('\\', "/");
        validate_patch_targets(&request.patch, &relative_text)?;
        let dir = Path::new(&root);
        let args: &[&str] = match request.mode {
            ApplyPatchMode::Stage => &[
                "apply",
                "-p1",
                "--unidiff-zero",
                "--cached",
                "--recount",
            ],
            ApplyPatchMode::Unstage => &[
                "apply",
                "-p1",
                "--unidiff-zero",
                "--cached",
                "--reverse",
                "--recount",
            ],
            ApplyPatchMode::Discard => &[
                "apply",
                "-p1",
                "--unidiff-zero",
                "--reverse",
                "--recount",
            ],
        };
        let include_glob = escape_git_apply_glob(&relative_text);
        let include_arg = format!("--include={include_glob}");
        let mut command = git(dir);
        command.args(["-c", "core.quotepath=false"]);
        command.args(args);
        command.arg(&include_arg);
        command.arg("-");
        let mut input = request.patch;
        if !input.ends_with('\n') {
            input.push('\n');
        }
        let result = run_bounded_input(
            command,
            GIT_TIMEOUT,
            MAX_RUN_OUTPUT_BYTES,
            Some(input.as_bytes()),
            Some(cancel),
            false,
        )
        .await
        .map_err(git_failed)?;
        if result.code != Some(0) {
            let detail = String::from_utf8_lossy(&result.stderr).trim().to_owned();
            return Err(git_failed(Failure::Failed(if detail.is_empty() {
                "git apply failed".to_owned()
            } else {
                detail
            })));
        }
        reply(json!({ "ok": true }))
    }

    async fn commit(&self, request: CommitRequest) -> Result<Value, RpcError> {
        let message = request.message;
        if message.trim().is_empty() {
            return Err(RpcError::invalid("Commit message must not be empty"));
        }
        if message.contains('\0') {
            return Err(RpcError::invalid("Commit message must not contain NUL"));
        }
        if message.len() > MAX_COMMIT_MESSAGE_BYTES {
            return Err(RpcError::invalid("Commit message is too long"));
        }
        let found = place_root(&request.cwd).await;
        let Some(root) = found.root else {
            return Err(not_repository());
        };
        let dir = Path::new(&root);
        let mut check = git(dir);
        check.args(["diff", "--cached", "--no-ext-diff", "--no-textconv", "--quiet"]);
        let checked = run_bounded_input(check, GIT_TIMEOUT, 64 * 1024, None, None, false)
            .await
            .map_err(git_failed)?;
        match checked.code {
            Some(0) => {
                return Err(RpcError::app(
                    -32000,
                    "git_failed",
                    "No staged changes to commit",
                ));
            }
            Some(1) => {}
            _ => {
                let detail = String::from_utf8_lossy(&checked.stderr).trim().to_owned();
                let detail = if detail.is_empty() {
                    "git diff failed".to_owned()
                } else {
                    detail
                };
                return Err(git_failed(Failure::Failed(detail)));
            }
        }
        let mut command = git(dir);
        command.args(["commit", "-F", "-"]);
        let result = run_bounded_input(
            command,
            COMMIT_TIMEOUT,
            MAX_DIFF_BYTES,
            Some(message.as_bytes()),
            None,
            false,
        )
        .await
        .map_err(git_failed)?;
        if result.code != Some(0) {
            let detail = String::from_utf8_lossy(&result.stderr).trim().to_owned();
            let detail = if detail.is_empty() {
                "git commit failed".to_owned()
            } else {
                detail
            };
            return Err(git_failed(Failure::Failed(detail)));
        }
        let mut command = git(dir);
        command.args(["rev-parse", "--short", "HEAD"]);
        let commit = run(command, GIT_TIMEOUT)
            .await
            .map_err(git_failed)?
            .trim()
            .to_owned();
        let summary = message.lines().next().unwrap_or_default().trim().to_owned();
        reply(json!({ "commit": commit, "summary": summary }))
    }

    async fn discard(&self, request: DiscardRequest) -> Result<Value, RpcError> {
        let found = place_root(&request.cwd).await;
        let Some(root) = found.root else {
            return Err(not_repository());
        };
        if request.all && !request.paths.is_empty() {
            return Err(RpcError::invalid(
                "`all` and `paths` are mutually exclusive",
            ));
        }
        if !request.all && request.paths.is_empty() {
            return Err(RpcError::invalid("At least one path is required"));
        }
        if request.paths.len() > MAX_PATHS {
            return Err(RpcError::invalid(format!(
                "at most {MAX_PATHS} paths at a time"
            )));
        }
        let dir = Path::new(&root);
        if request.all {
            // Check whether the index actually contains any tracked entries
            // (independent of HEAD, since an empty-tree commit or `git rm --cached`
            // has HEAD yet an empty index where `git checkout -- .` fails).
            let mut listed = git(dir);
            listed.args(["ls-files", "-z"]);
            let bounded = run_bounded(listed, GIT_TIMEOUT, 64, None)
                .await
                .map_err(git_failed)?;
            if bounded.code != Some(0) && !(bounded.truncated && !bounded.stdout.is_empty()) {
                let detail = String::from_utf8_lossy(&bounded.stderr).trim().to_owned();
                return Err(git_failed(Failure::Failed(if detail.is_empty() {
                    "git ls-files failed".to_owned()
                } else {
                    detail
                })));
            }
            if !bounded.stdout.is_empty() {
                let mut command = git(dir);
                command.args(["checkout", "--", "."]);
                run(command, GIT_TIMEOUT).await.map_err(git_failed)?;
            }
            if request.include_untracked {
                let mut command = git(dir);
                command.args(["clean", "-fd"]);
                run(command, GIT_TIMEOUT).await.map_err(git_failed)?;
            }
            return reply(json!({}));
        }
        let paths = validate_paths(&root, &request.paths).await?;
        let mut tracked_cmd = git(dir);
        tracked_cmd
            .args(["-c", "core.quotepath=false", "ls-files", "-z", "--"])
            .args(&paths);
        let tracked_output = run(tracked_cmd, GIT_TIMEOUT).await.map_err(git_failed)?;
        let tracked: Vec<PathBuf> = tracked_output
            .split('\0')
            .filter(|path| !path.is_empty())
            .map(PathBuf::from)
            .collect();
        let mut listed = git(dir);
        listed
            .args([
                "-c",
                "core.quotepath=false",
                "ls-files",
                "--others",
                "--exclude-standard",
                "-z",
                "--",
            ])
            .args(&paths);
        let untracked_output = run(listed, GIT_TIMEOUT).await.map_err(git_failed)?;
        let untracked: Vec<PathBuf> = untracked_output
            .split('\0')
            .filter(|path| !path.is_empty())
            .map(PathBuf::from)
            .collect();
        let mut tracked_paths = Vec::new();
        let mut untracked_paths = Vec::new();
        for path in paths {
            let has_tracked = tracked.iter().any(|p| p == &path || p.starts_with(&path));
            let has_untracked = untracked.iter().any(|p| p == &path || p.starts_with(&path));
            if has_tracked {
                tracked_paths.push(path.clone());
                if has_untracked && request.include_untracked {
                    untracked_paths.push(path);
                }
            } else if has_untracked
                || tokio::fs::symlink_metadata(dir.join(&path))
                    .await
                    .is_ok_and(|meta| meta.is_dir())
            {
                untracked_paths.push(path);
            } else {
                tracked_paths.push(path);
            }
        }
        if !untracked_paths.is_empty() && !request.include_untracked {
            return Err(RpcError::invalid(
                "includeUntracked must be true to remove untracked files",
            ));
        }
        if !tracked_paths.is_empty() {
            let mut command = git(dir);
            command.arg("checkout").arg("--").args(&tracked_paths);
            run(command, GIT_TIMEOUT).await.map_err(git_failed)?;
        }
        if !untracked_paths.is_empty() {
            let mut command = git(dir);
            command
                .arg("clean")
                .arg("-fd")
                .arg("--")
                .args(&untracked_paths);
            run(command, GIT_TIMEOUT).await.map_err(git_failed)?;
        }
        reply(json!({}))
    }

    async fn log(
        &self,
        request: LogRequest,
        cancel: &CancellationToken,
    ) -> Result<Value, RpcError> {
        let limit = request.limit.unwrap_or(15);
        if !(1..=50).contains(&limit) {
            return Err(RpcError::invalid("limit must be between 1 and 50"));
        }
        let found = place_root_with_cancel(&request.cwd, Some(cancel)).await;
        let Some(root) = found.root else {
            return Err(not_repository());
        };
        let limit = limit.to_string();
        let mut command = git(Path::new(&root));
        command.args([
            "-c",
            "core.quotepath=false",
            "log",
            "-n",
            &limit,
            "--date=iso-strict",
            "--format=%H%x1f%h%x1f%s%x1f%an%x1f%aI%x1e",
        ]);
        let output = match run_cancelled(command, GIT_TIMEOUT, cancel).await {
            Ok(output) => output,
            Err(Failure::Missing) => return Err(git_failed(Failure::Missing)),
            Err(Failure::Failed(message))
                if message.contains("does not have any commits yet")
                    || message.contains("bad default revision 'HEAD'") =>
            {
                return reply(json!({ "commits": [] }));
            }
            Err(Failure::Failed(message)) => return Err(git_failed(Failure::Failed(message))),
        };
        let mut commits = Vec::new();
        for record in output.split('\x1e') {
            let record = record.trim_matches('\n');
            if record.is_empty() {
                continue;
            }
            let mut fields = record.split('\x1f');
            let (Some(hash), Some(short_hash), Some(subject), Some(author), Some(date), None) = (
                fields.next(),
                fields.next(),
                fields.next(),
                fields.next(),
                fields.next(),
                fields.next(),
            ) else {
                continue;
            };
            commits.push(GitCommitEntry {
                hash: hash.to_owned(),
                short_hash: short_hash.to_owned(),
                subject: subject.to_owned(),
                author: author.to_owned(),
                date: date.to_owned(),
            });
        }
        reply(json!({ "commits": commits }))
    }

    async fn show(
        &self,
        request: ShowRequest,
        cancel: &CancellationToken,
    ) -> Result<Value, RpcError> {
        let commit = request.commit;
        if !(4..=64).contains(&commit.len())
            || !commit
                .chars()
                .all(|character| character.is_ascii_hexdigit())
        {
            return Err(RpcError::invalid(
                "commit must be 4 to 64 hexadecimal characters",
            ));
        }
        let found = place_root_with_cancel(&request.cwd, Some(cancel)).await;
        let Some(root) = found.root else {
            return Err(not_repository());
        };
        let mut command = git(Path::new(&root));
        command.args([
            "-c",
            "core.quotepath=false",
            "show",
            "-m",
            "--first-parent",
            "--patch",
            "--stat",
            "--no-ext-diff",
            "--no-textconv",
            "--no-color",
            &commit,
            "--",
        ]);
        let bounded = run_bounded(command, GIT_TIMEOUT, MAX_DIFF_BYTES, Some(cancel))
            .await
            .map_err(git_failed)?;
        if !bounded.truncated && bounded.code != Some(0) {
            let detail = String::from_utf8_lossy(&bounded.stderr).trim().to_owned();
            let detail = if detail.is_empty() {
                "git show failed".to_owned()
            } else {
                detail
            };
            return Err(git_failed(Failure::Failed(detail)));
        }
        let stdout = if bounded.truncated {
            trim_truncated_utf8_tail(&bounded.stdout)
        } else {
            &bounded.stdout[..]
        };
        let diff = String::from_utf8_lossy(stdout).into_owned();
        reply(json!({
            "commit": commit,
            "diff": diff,
            "truncated": bounded.truncated,
        }))
    }

    /// The GitLab instance in Settings when it hosts `cwd`'s `origin`, and
    /// the project's path there.
    async fn gitlab(
        &self,
        cwd: &str,
        cancel: &CancellationToken,
    ) -> Option<(gitlab::Instance, String)> {
        let dir = Path::new(cwd);
        if !dir.is_absolute() {
            return None;
        }
        let instance = gitlab::Instance::read(&self.settings, cancel).await?;
        let mut command = git(dir);
        command.args(["remote", "get-url", "origin"]);
        let origin = run_cancelled(command, GIT_TIMEOUT, cancel).await.ok()?;
        let project = instance.project(&origin)?;
        Some((instance, project))
    }

    async fn pull_request(
        &self,
        request: CwdRequest,
        cancel: &CancellationToken,
    ) -> Result<Value, RpcError> {
        if let Some((instance, project)) = self.gitlab(&request.cwd, cancel).await {
            let branch = branch(Path::new(&request.cwd), Some(cancel)).await;
            return reply(
                instance
                    .pull_request(&project, branch.as_deref(), cancel)
                    .await,
            );
        }
        // gh runs in the folder: a folder deleted since, such as a removed
        // worktree's, would otherwise fail its start as a missing gh.
        if !Path::new(&request.cwd).is_dir() {
            return reply(json!({
                "available": false,
                "provider": "github",
                "reason": "folder_missing",
                "message": "The folder no longer exists",
            }));
        }
        let mut command = Command::new("gh");
        command
            .current_dir(&request.cwd)
            .args([
                "pr",
                "view",
                "--json",
                "number,title,state,isDraft,url,baseRefName,headRefName,reviewDecision,statusCheckRollup",
            ])
            .env("GH_PROMPT_DISABLED", "1")
            .env("GH_NO_UPDATE_NOTIFIER", "1")
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .stdin(Stdio::null())
            .kill_on_drop(true);
        let unavailable = |reason: &str, message: &str| {
            reply(json!({
                "available": false,
                "provider": "github",
                "reason": reason,
                "message": message,
            }))
        };
        let view = match run_cancelled(command, GH_TIMEOUT, cancel).await {
            Ok(view) => view,
            Err(Failure::Missing) => {
                return unavailable("gh_missing", "GitHub CLI (gh) is not installed");
            }
            Err(Failure::Failed(message)) if message.contains("no pull requests found") => {
                return reply(json!({
                    "available": true,
                    "provider": "github",
                    "pullRequest": null,
                }));
            }
            // gh also suggests `gh auth login` when no remote is on a known host.
            Err(Failure::Failed(message))
                if message.contains("known GitHub host") || message.contains("no git remotes") =>
            {
                return unavailable("no_github_remote", &message);
            }
            Err(Failure::Failed(message)) if message.contains("gh auth login") => {
                return unavailable("gh_auth", &message);
            }
            Err(Failure::Failed(message)) => return unavailable("failed", &message),
        };
        let view: Value = serde_json::from_str(&view)
            .map_err(|error| RpcError::app(-32000, "git_failed", error.to_string()))?;
        let text = |key: &str| view.get(key).and_then(Value::as_str).unwrap_or_default();
        let checks: Vec<Check> = view
            .get("statusCheckRollup")
            .and_then(Value::as_array)
            .map(|items| items.iter().map(check).collect())
            .unwrap_or_default();
        reply(json!({
            "available": true,
            "provider": "github",
            "pullRequest": {
                "number": view.get("number").and_then(Value::as_u64).unwrap_or_default(),
                "title": text("title"),
                "state": text("state").to_ascii_lowercase(),
                "draft": view.get("isDraft").and_then(Value::as_bool).unwrap_or_default(),
                "url": text("url"),
                "base": text("baseRefName"),
                "head": text("headRefName"),
                "review": Some(text("reviewDecision").to_ascii_lowercase()).filter(|review| !review.is_empty()),
                "checks": checks,
            },
        }))
    }

    /// The end of each failed job's log in the head pipeline of the branch's
    /// GitLab merge request, read with the token the agent never sees.
    async fn pull_request_logs(
        &self,
        request: CwdRequest,
        cancel: &CancellationToken,
    ) -> Result<Value, RpcError> {
        let Some((instance, project)) = self.gitlab(&request.cwd, cancel).await else {
            return Err(RpcError::app(
                -32000,
                "gitlab_unconfigured",
                "The directory's origin is not on the GitLab instance in Settings",
            ));
        };
        let branch = branch(Path::new(&request.cwd), Some(cancel)).await;
        instance.logs(&project, branch.as_deref(), cancel).await
    }

    async fn create_worktree(&self, request: CreateRequest) -> Result<Value, RpcError> {
        let Some(worktrees) = &self.worktrees else {
            return Err(unavailable());
        };
        let branch = request.branch.trim();
        if branch.is_empty() || branch.starts_with('-') {
            return Err(RpcError::invalid(format!(
                "{branch:?} is not a valid branch name"
            )));
        }
        let found = place_root(&request.cwd).await;
        let (Some(root), Some(main)) = (found.root, found.main) else {
            return Err(not_repository());
        };
        let mut command = git(Path::new(&root));
        command.args(["check-ref-format", "--branch", branch]);
        let normalized = match run(command, GIT_TIMEOUT).await {
            Ok(out) => out,
            Err(Failure::Missing) => return Err(git_failed(Failure::Missing)),
            Err(Failure::Failed(_)) => {
                return Err(RpcError::invalid(format!(
                    "{branch:?} is not a valid branch name"
                )));
            }
        };
        // Reject shorthand syntax like `@{-1}` whose resolved branch name differs
        // from the literal requested name.
        if normalized.trim() != branch {
            return Err(RpcError::invalid(format!(
                "{branch:?} is not a valid branch name"
            )));
        }
        let path = worktree_path(worktrees, &main, branch);
        if tokio::fs::try_exists(&path).await.unwrap_or(false) {
            return Err(RpcError::app(
                -32000,
                "worktree_exists",
                format!("{} already exists", path.display()),
            ));
        }
        tokio::fs::create_dir_all(path.parent().expect("worktree group"))
            .await
            .map_err(|error| git_failed(Failure::Failed(error.to_string())))?;
        let safety = worktree_checkout_safety_args(Path::new(&root)).await;
        let mut command = git(Path::new(&root));
        command
            .args(&safety)
            .args(["worktree", "add", "-b", branch, "--"])
            .arg(&path);
        run(command, WORKTREE_TIMEOUT).await.map_err(git_failed)?;
        let path = tokio::fs::canonicalize(&path).await.unwrap_or(path);
        reply(json!({ "path": path, "branch": branch }))
    }

    async fn remove_worktree(&self, request: RemoveRequest) -> Result<Value, RpcError> {
        let found = place_root(&request.path).await;
        let (Some(root), Some(main)) = (found.root, found.main) else {
            return Err(not_repository());
        };
        let canonical = tokio::fs::canonicalize(&request.path)
            .await
            .unwrap_or_else(|_| request.path.clone().into());
        let root_canon = tokio::fs::canonicalize(&root)
            .await
            .unwrap_or_else(|_| PathBuf::from(&root));
        let main_canon = tokio::fs::canonicalize(&main)
            .await
            .unwrap_or_else(|_| PathBuf::from(&main));
        if root_canon == main_canon || root_canon != canonical || !self.managed(&root_canon).await {
            return Err(RpcError::app(
                -32000,
                "worktree_unmanaged",
                "Only worktrees the Web workspace created can be removed",
            ));
        }
        let mut command = git(Path::new(&main));
        command.args(["worktree", "remove", "--"]).arg(&root);
        run(command, WORKTREE_TIMEOUT).await.map_err(git_failed)?;
        if let Some(group) = Path::new(&root).parent() {
            let _ = tokio::fs::remove_dir(group).await;
        }
        reply(json!({}))
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn not_repository() -> RpcError {
    RpcError::app(
        -32000,
        "git_not_repository",
        "The directory is not in a Git repository",
    )
}

fn unavailable() -> RpcError {
    RpcError::app(
        -32000,
        "worktrees_unavailable",
        "Worktrees need the product home",
    )
}

/// One entry of `gh`'s `statusCheckRollup`: a check run or a commit status.
fn check(item: &Value) -> Check {
    let text = |key: &str| item.get(key).and_then(Value::as_str).unwrap_or_default();
    let (name, state, url) = if text("__typename") == "StatusContext" {
        let state = match text("state") {
            "SUCCESS" => "success",
            "FAILURE" | "ERROR" => "failure",
            _ => "pending",
        };
        (text("context").to_owned(), state, text("targetUrl"))
    } else {
        let state = if text("status") != "COMPLETED" {
            "pending"
        } else {
            match text("conclusion") {
                "SUCCESS" => "success",
                "SKIPPED" => "skipped",
                "NEUTRAL" | "STALE" => "neutral",
                _ => "failure",
            }
        };
        let name = match text("workflowName") {
            "" => text("name").to_owned(),
            workflow => format!("{workflow} / {}", text("name")),
        };
        (name, state, text("detailsUrl"))
    };
    Check {
        name,
        state,
        url: Some(url.to_owned()).filter(|url| !url.is_empty()),
    }
}

pub(crate) struct GitWorkspacePlugin {
    methods: Key<ManagementMethods>,
    settings: Key<SettingsService>,
    product_home: Option<PathBuf>,
}

impl GitWorkspacePlugin {
    pub(crate) fn new(names: &Names<'_>, product_home: Option<PathBuf>) -> rutis::Result<Self> {
        Ok(Self {
            methods: names.key()?,
            settings: names.key()?,
            product_home,
        })
    }
}

impl DynPlugin for GitWorkspacePlugin {
    fn name(&self) -> &str {
        "GitWorkspace"
    }

    fn injects(&self) -> Vec<TypeKey> {
        vec![self.methods.erase(), self.settings.erase()]
    }

    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        Box::pin(async move {
            let methods = ctx.require_at(&self.methods)?;
            let settings = ctx.require_at(&self.settings)?;
            settings.register_declared(ctx, gitlab::source_declaration())?;
            let workspace = Arc::new(GitWorkspace {
                worktrees: self
                    .product_home
                    .as_ref()
                    .map(|home| home.join("worktrees")),
                settings,
            });
            methods.register(
                ctx,
                NAMESPACE,
                vec![
                    MethodDecl::new(INSPECT, false, Interruption::Report),
                    MethodDecl::new(STATUS, false, Interruption::Report),
                    MethodDecl::new(CHANGES, false, Interruption::Report),
                    MethodDecl::new(DIFF, false, Interruption::Report),
                    MethodDecl::new(PULL_REQUEST, false, Interruption::Report),
                    MethodDecl::new(PULL_REQUEST_LOGS, false, Interruption::Report),
                    MethodDecl::new(WORKTREE_CREATE, true, Interruption::Drain),
                    MethodDecl::new(WORKTREE_REMOVE, true, Interruption::Drain),
                    MethodDecl::new(STAGE, true, Interruption::Drain),
                    MethodDecl::new(UNSTAGE, true, Interruption::Drain),
                    MethodDecl::new(APPLY_PATCH, true, Interruption::Drain),
                    MethodDecl::new(COMMIT, true, Interruption::Drain),
                    MethodDecl::new(DISCARD, true, Interruption::Drain),
                    MethodDecl::new(LOG, false, Interruption::Report),
                    MethodDecl::new(SHOW, false, Interruption::Report),
                ],
                Arc::new(move |method, value, cancel, _| {
                    let workspace = workspace.clone();
                    Box::pin(async move {
                        match method.as_str() {
                            INSPECT => workspace.inspect(params(value)?, &cancel).await,
                            STATUS => workspace.status(params(value)?, &cancel).await,
                            CHANGES => workspace.changes(params(value)?, &cancel).await,
                            DIFF => workspace.diff(params(value)?, &cancel).await,
                            PULL_REQUEST => workspace.pull_request(params(value)?, &cancel).await,
                            PULL_REQUEST_LOGS => {
                                workspace.pull_request_logs(params(value)?, &cancel).await
                            }
                            WORKTREE_CREATE => workspace.create_worktree(params(value)?).await,
                            WORKTREE_REMOVE => workspace.remove_worktree(params(value)?).await,
                            STAGE => workspace.stage(params(value)?).await,
                            UNSTAGE => workspace.unstage(params(value)?).await,
                            APPLY_PATCH => workspace.apply_patch(params(value)?, &cancel).await,
                            COMMIT => workspace.commit(params(value)?).await,
                            DISCARD => workspace.discard(params(value)?).await,
                            LOG => workspace.log(params(value)?, &cancel).await,
                            SHOW => workspace.show(params(value)?, &cancel).await,
                            _ => unreachable!("registered git method"),
                        }
                    })
                }),
            )?;
            Ok(Effect::Done)
        })
    }
}
