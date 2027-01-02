//! A member's own Git worktree ([Collaboration §8](../../../../docs/design/plugins/Collaboration.md#8-a-members-own-worktree)):
//! made on a new branch from the leader's HEAD when a request asks for
//! isolation, named in the member's task, described in its report, and
//! removed once it holds nothing its leader's HEAD lacks.
//!
//! The worktrees live where the Web workspace makes its own
//! (`<product home>/worktrees`, [`worktree_path`]), so the workspace treats
//! them as the worktrees it manages.

use crate::git_workspace::{Failure, git, run, worktree_path};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex as StdMutex, Weak};
use std::time::Duration;
use tokio::sync::Mutex as AsyncMutex;

/// A checkout or removal of a large repository takes a while.
const ADD_TIMEOUT: Duration = Duration::from_secs(120);
const REMOVE_TIMEOUT: Duration = Duration::from_secs(120);
const GIT_TIMEOUT: Duration = Duration::from_secs(20);
/// The branch prefix the Web workspace's worktrees use too.
const PREFIX: &str = "lacus/";
const SLUG_LIMIT: usize = 24;

/// `<product home>/worktrees`, where members' worktrees are made.
pub(super) struct MemberWorktrees {
    dir: PathBuf,
    /// Per-worktree lock serializing `settle`, `restore`, and `discard` on the
    /// same worktree root so concurrent lifecycle paths cannot race `git worktree`.
    locks: StdMutex<HashMap<PathBuf, Weak<AsyncMutex<()>>>>,
}

/// A worktree made for a member.
pub(super) struct Made {
    /// The worktree's root.
    pub root: PathBuf,
    /// The member's directory: the leader's directory's place in its own
    /// worktree, or the root when the worktree lacks it.
    pub cwd: PathBuf,
    pub branch: String,
    /// The leader's commit it was made from.
    pub base: String,
}

/// A member's worktree when its work is reported or the member is closed.
pub(super) enum Settled {
    /// It held nothing the leader's HEAD lacks, so it is gone, and its
    /// branch too unless Git kept it.
    Removed { branch: String, branch_kept: bool },
    /// It holds commits the leader's HEAD lacks or uncommitted files.
    Kept {
        root: PathBuf,
        branch: String,
        commits: u64,
        uncommitted: u64,
        changed_files: Vec<String>,
        extra_changed_files: usize,
    },
    /// Git could not say what it holds.
    Unreadable {
        root: PathBuf,
        branch: String,
        error: String,
    },
}

impl MemberWorktrees {
    pub fn new(dir: PathBuf) -> Self {
        Self {
            dir,
            locks: StdMutex::new(HashMap::new()),
        }
    }

    fn lock_for(&self, root: &Path) -> Arc<AsyncMutex<()>> {
        let mut locks = self.locks.lock().unwrap_or_else(|e| e.into_inner());
        locks.retain(|_, weak| weak.strong_count() > 0);
        if let Some(existing) = locks.get(root).and_then(Weak::upgrade) {
            return existing;
        }
        let lock = Arc::new(AsyncMutex::new(()));
        locks.insert(root.to_path_buf(), Arc::downgrade(&lock));
        lock
    }

    async fn dir(&self) -> PathBuf {
        tokio::fs::canonicalize(&self.dir)
            .await
            .unwrap_or_else(|_| self.dir.clone())
    }

    /// Makes a worktree on a new branch `lacus/<name>-<6 hex>` from the HEAD
    /// of the worktree `leader` is in.
    pub async fn create(&self, leader: &Path, name: &str) -> Result<Made, String> {
        let (root, main) = toplevel(leader).await?;
        let base = head(&root)
            .await
            .map_err(|error| format!("the repository has no commit to start from ({error})"))?;
        let suffix = uuid::Uuid::new_v4().simple().to_string();
        let branch = format!("{PREFIX}{}-{}", slug(name), &suffix[..6]);
        let path = worktree_path(&self.dir, &main, &branch);
        if tokio::fs::try_exists(&path).await.unwrap_or(false) {
            return Err(format!("{} already exists", path.display()));
        }
        if let Some(parent) = path.parent() {
            tokio::fs::create_dir_all(parent)
                .await
                .map_err(|error| error.to_string())?;
        }
        let safety = crate::git_workspace::worktree_checkout_safety_args(&root).await;
        let mut command = git(&root);
        command
            .args(&safety)
            .args(["worktree", "add", "-b", &branch, "--"])
            .arg(&path)
            .arg(&base);
        if let Err(error) = run(command, ADD_TIMEOUT).await {
            if let Some(parent) = path.parent() {
                let _ = tokio::fs::remove_dir(parent).await;
            }
            return Err(error.to_string());
        }
        let path = tokio::fs::canonicalize(&path).await.unwrap_or(path);
        let cwd = place_in(&path, &root, leader).await;
        Ok(Made {
            cwd,
            root: path,
            branch,
            base,
        })
    }

    /// Undoes [`create`](Self::create) for a member that never started:
    /// nothing in the worktree is the member's. `leader` is the directory
    /// it was made from.
    pub async fn discard(&self, made: &Made, leader: &Path) {
        let lock = self.lock_for(&made.root);
        let _guard = lock.lock().await;
        let mut command = git(leader);
        command
            .args(["worktree", "remove", "--force", "--"])
            .arg(&made.root);
        if let Err(error) = run(command, REMOVE_TIMEOUT).await {
            tracing::warn!(%error, root = %made.root.display(), "Member worktree cleanup failed");
            let mut prune = git(leader);
            prune.args(["worktree", "prune"]);
            let _ = run(prune, GIT_TIMEOUT).await;
        }
        if let Some(parent) = made.root.parent() {
            let _ = tokio::fs::remove_dir(parent).await;
        }
        let mut command = git(leader);
        command.args(["branch", "-D", "--", &made.branch]);
        let _ = run(command, GIT_TIMEOUT).await;
    }

    /// The root of the member worktree `member` works in: one made under
    /// [`dir`](Self::dir), and not the worktree `leader` works in, which a
    /// member sharing its leader's directory shares too.
    async fn root_of(&self, member: &Path, leader: &Path) -> Option<PathBuf> {
        let dir = self.dir().await;
        let canonical_member = canonicalize_existing(member).await;
        let mut parts = canonical_member.strip_prefix(&dir).ok()?.components();
        let root = dir.join(parts.next()?).join(parts.next()?);
        let leader = tokio::fs::canonicalize(leader)
            .await
            .unwrap_or_else(|_| leader.to_path_buf());
        (!leader.starts_with(&root)).then_some(root)
    }

    /// The branch and root of the member worktree `member` works in, while
    /// it exists.
    pub async fn describe(&self, member: &Path, leader: &Path) -> Option<(String, PathBuf)> {
        let (branch, _, root) = self.checkout(member, leader).await?;
        Some((branch, root))
    }

    /// Read-only inspection of `(branch, commits_ahead, uncommitted_files)`
    /// without mutating or removing the worktree, used to record structured
    /// activity on `collaboration/result`.
    pub async fn inspect_summary(&self, member: &Path, leader: &Path) -> Option<(String, u64, u64)> {
        let (branch, _, root) = self.checkout(member, leader).await?;
        let leader_head = head(leader).await.ok()?;
        let mut status = git(&root);
        status.args(["status", "--porcelain"]);
        let status_text = run(status, GIT_TIMEOUT).await.ok()?;
        let uncommitted = status_text.lines().filter(|line| !line.is_empty()).count() as u64;
        let mut count = git(&root);
        count.args(["rev-list", "--count"]);
        count.arg(format!("{leader_head}..HEAD"));
        let commits = run(count, GIT_TIMEOUT)
            .await
            .ok()
            .and_then(|text| text.trim().parse::<u64>().ok())
            .unwrap_or(0);
        Some((branch, commits, uncommitted))
    }

    /// The branch or short detached commit, whether HEAD is detached, and
    /// the root of the member worktree `member` works in, while it exists.
    async fn checkout(&self, member: &Path, leader: &Path) -> Option<(String, bool, PathBuf)> {
        let root = self.root_of(member, leader).await?;
        let (branch, detached) = worktree_branch(&root).await?;
        Some((branch, detached, root))
    }

    /// Whether `member` lives in a managed worktree whose directory has been
    /// removed and would need `git worktree add` to recreate.
    pub async fn needs_restore(&self, member: &Path, leader: &Path) -> bool {
        let Some(root) = self.root_of(member, leader).await else {
            return false;
        };
        !tokio::fs::try_exists(&root).await.unwrap_or(false)
    }

    /// Makes the member worktree `member` worked in again when it was
    /// removed: on its old branch when Git kept it, else on that branch made
    /// anew from the HEAD of the worktree `leader` is in. `None` when the
    /// member has no worktree of its own or it is still there.
    pub async fn restore(&self, member: &Path, leader: &Path) -> Result<Option<Made>, String> {
        let Some(root) = self.root_of(member, leader).await else {
            return Ok(None);
        };
        let lock = self.lock_for(&root);
        let _guard = lock.lock().await;
        if tokio::fs::try_exists(&root).await.unwrap_or(false) {
            return Ok(None);
        }
        let leaf = root
            .file_name()
            .map(|leaf| leaf.to_string_lossy().into_owned())
            .unwrap_or_default();
        let Some(name) = leaf.strip_prefix("lacus-") else {
            return Err(format!("{} is gone", root.display()));
        };
        let branch = format!("{PREFIX}{name}");
        let (leader_root, _) = toplevel(leader).await?;
        let base = head(&leader_root).await?;
        let mut prune = git(&leader_root);
        prune.args(["worktree", "prune"]);
        let _ = run(prune, GIT_TIMEOUT).await;
        if let Some(parent) = root.parent() {
            tokio::fs::create_dir_all(parent)
                .await
                .map_err(|error| error.to_string())?;
        }
        let mut exists = git(&leader_root);
        exists.args(["rev-parse", "--verify", "--quiet"]);
        exists.arg(format!("refs/heads/{branch}"));
        let kept = run(exists, GIT_TIMEOUT).await.is_ok();
        let safety = crate::git_workspace::worktree_checkout_safety_args(&leader_root).await;
        let mut command = git(&leader_root);
        command.args(&safety).args(["worktree", "add"]);
        if kept {
            command.arg("--").arg(&root).arg(&branch);
        } else {
            command.args(["-b", &branch, "--"]).arg(&root).arg(&base);
        }
        run(command, ADD_TIMEOUT)
            .await
            .map_err(|error| error.to_string())?;
        let base = match kept {
            true => head(&root).await.unwrap_or(base),
            false => base,
        };
        let cwd = place_in(&root, &leader_root, leader).await;
        Ok(Some(Made {
            cwd,
            root,
            branch,
            base,
        }))
    }

    /// What the member worktree `member` works in holds against the HEAD of
    /// the worktree `leader` is in; a worktree that holds nothing more is
    /// removed, with its branch. `None` when the member has no worktree of
    /// its own or it is gone.
    pub async fn settle(&self, member: &Path, leader: &Path) -> Option<Settled> {
        let root = self.root_of(member, leader).await?;
        let lock = self.lock_for(&root);
        let _guard = lock.lock().await;
        let (branch, detached) = worktree_branch(&root).await?;
        let unreadable = |error: String| Settled::Unreadable {
            root: root.clone(),
            branch: branch.clone(),
            error,
        };
        let leader_head = match head(leader).await {
            Ok(head) => head,
            Err(error) => return Some(unreadable(error)),
        };
        let mut status = git(&root);
        status.args(["status", "--porcelain"]);
        let status_text = match run(status, GIT_TIMEOUT).await {
            Ok(text) => text,
            Err(error) => return Some(unreadable(error.to_string())),
        };
        let uncommitted = status_text.lines().filter(|line| !line.is_empty()).count() as u64;
        let mut count = git(&root);
        count.args(["rev-list", "--count"]);
        count.arg(format!("{leader_head}..HEAD"));
        let commits = match run(count, GIT_TIMEOUT).await {
            Ok(text) => match text.trim().parse::<u64>() {
                Ok(commits) => commits,
                Err(error) => {
                    return Some(unreadable(format!(
                        "git rev-list returned an unreadable commit count: {error} ({text:?})"
                    )));
                }
            },
            Err(error) => return Some(unreadable(error.to_string())),
        };
        if commits > 0 || uncommitted > 0 {
            let mut paths = std::collections::BTreeSet::new();
            for line in status_text.lines() {
                if line.len() > 3 {
                    let raw = line[3..].trim();
                    let path = raw
                        .rsplit_once(" -> ")
                        .map(|(_, dest)| dest)
                        .unwrap_or(raw)
                        .trim_matches('"');
                    if !path.is_empty() {
                        paths.insert(path.to_owned());
                    }
                }
            }
            if commits > 0 {
                let mut diff = git(&root);
                diff.args(["diff", "--name-only"]);
                // Three-dot diff reports only files changed on this member's
                // branch since its merge-base with `leader_head`, avoiding
                // attributing unrelated commits merged into the leader earlier.
                diff.arg(format!("{leader_head}...HEAD"));
                if let Ok(diff_text) = run(diff, GIT_TIMEOUT).await {
                    for line in diff_text.lines() {
                        let path = line.trim();
                        if !path.is_empty() {
                            paths.insert(path.to_owned());
                        }
                    }
                }
            }
            let total = paths.len();
            let changed_files: Vec<String> = paths.into_iter().take(12).collect();
            let extra_changed_files = total.saturating_sub(changed_files.len());
            return Some(Settled::Kept {
                root,
                branch,
                commits,
                uncommitted,
                changed_files,
                extra_changed_files,
            });
        }
        let mut remove = git(leader);
        // Cleanliness (`commits == 0 && uncommitted == 0`) was verified above;
        // `--force` is needed for clean worktrees containing initialized git
        // submodules (which Git refuses to remove without `--force`).
        remove.args(["worktree", "remove", "--force", "--"]).arg(&root);
        if let Err(error) = run(remove, REMOVE_TIMEOUT).await {
            return Some(unreadable(error.to_string()));
        }
        if let Some(parent) = root.parent() {
            let _ = tokio::fs::remove_dir(parent).await;
        }
        let branch_kept = if detached {
            false
        } else if branch.starts_with(PREFIX) {
            let mut delete = git(leader);
            delete.args(["branch", "-d", "--", &branch]);
            run(delete, GIT_TIMEOUT).await.is_err()
        } else {
            true
        };
        if let Some(name) = root
            .file_name()
            .and_then(|leaf| leaf.to_str())
            .and_then(|leaf| leaf.strip_prefix("lacus-"))
        {
            let managed = format!("{PREFIX}{name}");
            if detached || managed != branch {
                let mut delete = git(leader);
                delete.args(["branch", "-d", "--", &managed]);
                let _ = run(delete, GIT_TIMEOUT).await;
            }
        }
        Some(Settled::Removed {
            branch,
            branch_kept,
        })
    }
}

impl Settled {
    /// The report's line about the worktree, for the leader's model.
    pub fn report_line(&self) -> String {
        match self {
            Self::Removed {
                branch,
                branch_kept: false,
            } => format!(
                "Worktree: the member changed nothing, so its worktree and branch \"{branch}\" were removed."
            ),
            Self::Removed {
                branch,
                branch_kept: true,
            } => format!(
                "Worktree: the member changed nothing, so its worktree was removed; Git kept branch \"{branch}\"."
            ),
            Self::Kept {
                root,
                branch,
                commits,
                uncommitted,
                changed_files,
                extra_changed_files,
            } => {
                let mut line = format!(
                    "Worktree: branch \"{branch}\" at \"{}\" holds {} your HEAD lacks and {}.",
                    root.display(),
                    counted(*commits, "commit"),
                    counted(*uncommitted, "uncommitted file"),
                );
                if !changed_files.is_empty() {
                    line.push_str(" Changed files: ");
                    line.push_str(&changed_files.join(", "));
                    if *extra_changed_files > 0 {
                        line.push_str(&format!(" (+{extra_changed_files} more)"));
                    }
                    line.push('.');
                }
                if *uncommitted > 0 {
                    line.push_str(
                        " Uncommitted files reach the branch only once the member commits them.",
                    );
                }
                if *commits > 0 {
                    line.push_str(" Merge the branch to take its commits.");
                }
                line.push_str(" Closing the member removes the worktree only when your HEAD has all its commits and nothing is uncommitted; otherwise the worktree stays.");
                line
            }
            Self::Unreadable {
                root,
                branch,
                error,
            } => format!(
                "Worktree: branch \"{branch}\" at \"{}\"; what it holds could not be read: {error}",
                root.display()
            ),
        }
    }

    /// The `worktree` field of a `close` result.
    pub fn close_field(&self) -> Value {
        match self {
            Self::Removed {
                branch,
                branch_kept,
            } => json!({"branch": branch, "removed": true, "branchKept": branch_kept}),
            Self::Kept {
                root,
                branch,
                commits,
                uncommitted,
                ..
            } => json!({
                "branch": branch,
                "path": root,
                "removed": false,
                "commits": commits,
                "uncommitted": uncommitted,
            }),
            Self::Unreadable {
                root,
                branch,
                error,
            } => json!({"branch": branch, "path": root, "removed": false, "error": error}),
        }
    }
}

fn counted(count: u64, noun: &str) -> String {
    match count {
        0 => format!("no {noun}"),
        1 => format!("1 {noun}"),
        count => format!("{count} {noun}s"),
    }
}

/// Canonicalizes `path`, or its deepest existing ancestor plus remaining
/// non-existent tail components, so symlinks such as macOS `/var` -> `/private/var`
/// match even after a member worktree directory has been removed.
async fn canonicalize_existing(path: &Path) -> PathBuf {
    let mut cursor = path;
    let mut tail = Vec::new();
    loop {
        if let Ok(canonical) = tokio::fs::canonicalize(cursor).await {
            let mut result = canonical;
            for segment in tail.into_iter().rev() {
                result.push(segment);
            }
            return result;
        }
        let Some(name) = cursor.file_name() else {
            return path.to_path_buf();
        };
        tail.push(name.to_os_string());
        let Some(parent) = cursor.parent() else {
            return path.to_path_buf();
        };
        cursor = parent;
    }
}

/// The member's directory in its worktree `made`: where `leader` lies in
/// the leader's worktree `leader_root`, when the new worktree has it.
async fn place_in(made: &Path, leader_root: &Path, leader: &Path) -> PathBuf {
    let leader = tokio::fs::canonicalize(leader)
        .await
        .unwrap_or_else(|_| leader.to_path_buf());
    let leader_root = tokio::fs::canonicalize(leader_root)
        .await
        .unwrap_or_else(|_| leader_root.to_path_buf());
    let placed = match leader.strip_prefix(&leader_root) {
        Ok(relative) if !relative.as_os_str().is_empty() => Some(made.join(relative)),
        _ => None,
    };
    match placed {
        Some(placed)
            if tokio::fs::metadata(&placed)
                .await
                .is_ok_and(|metadata| metadata.is_dir()) =>
        {
            placed
        }
        _ => made.to_path_buf(),
    }
}

/// A branch name made of `name`: lowercase ASCII letters and digits joined
/// by single hyphens, at most [`SLUG_LIMIT`] characters, `member` when none
/// is left.
fn slug(name: &str) -> String {
    let mut slug = String::new();
    for c in name.chars() {
        if c.is_ascii_alphanumeric() {
            slug.push(c.to_ascii_lowercase());
        } else if !slug.is_empty() && !slug.ends_with('-') {
            slug.push('-');
        }
        if slug.len() >= SLUG_LIMIT {
            break;
        }
    }
    let slug = slug.trim_end_matches('-');
    match slug.is_empty() {
        true => "member".into(),
        false => slug.into(),
    }
}

/// The root of the worktree `dir` is in, and the repository's main
/// worktree.
async fn toplevel(dir: &Path) -> Result<(PathBuf, String), String> {
    let mut command = git(dir);
    command.args([
        "rev-parse",
        "--path-format=absolute",
        "--show-toplevel",
        "--git-common-dir",
    ]);
    let found = run(command, GIT_TIMEOUT)
        .await
        .map_err(|error| match error {
            Failure::Missing => "Git is not installed".to_owned(),
            Failure::Failed(_) => "the leader's directory is not in a Git repository".to_owned(),
        })?;
    let mut lines = found.lines();
    let (Some(root), Some(common)) = (lines.next(), lines.next()) else {
        return Err("the leader's directory is not in a Git repository".into());
    };
    let common = Path::new(common);
    let main = match common.file_name() {
        Some(name) if name == ".git" => common.parent().map(Path::to_path_buf),
        _ => None,
    }
    .unwrap_or_else(|| PathBuf::from(root));
    Ok((PathBuf::from(root), main.to_string_lossy().into_owned()))
}

async fn head(dir: &Path) -> Result<String, String> {
    let mut command = git(dir);
    command.args(["rev-parse", "--verify", "HEAD"]);
    run(command, GIT_TIMEOUT)
        .await
        .map(|head| head.trim().to_owned())
        .map_err(|error| error.to_string())
}

async fn branch(dir: &Path) -> Option<String> {
    let mut command = git(dir);
    command.args(["symbolic-ref", "--short", "-q", "HEAD"]);
    run(command, GIT_TIMEOUT)
        .await
        .ok()
        .map(|branch| branch.trim().to_owned())
        .filter(|branch| !branch.is_empty())
}

/// The branch checked out in `dir`, or the short HEAD commit with `true`
/// when HEAD is detached.
async fn worktree_branch(dir: &Path) -> Option<(String, bool)> {
    if let Some(branch) = branch(dir).await {
        return Some((branch, false));
    }
    if !tokio::fs::try_exists(dir).await.unwrap_or(false) {
        return None;
    }
    let mut command = git(dir);
    command.args(["rev-parse", "--short", "HEAD"]);
    run(command, GIT_TIMEOUT)
        .await
        .ok()
        .map(|head| head.trim().to_owned())
        .filter(|head| !head.is_empty())
        .map(|head| (head, true))
}
