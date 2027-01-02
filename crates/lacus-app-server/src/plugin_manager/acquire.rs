//! Acquiring a plugin directory (PluginManager §7): ids, the one path rule
//! under `<home>/plugins`, and Git clones.
use super::PluginError;
use super::record::{Definition, Manifest};
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::process::Command;

const NETWORK_TIMEOUT: Duration = Duration::from_secs(120);
const LOCAL_TIMEOUT: Duration = Duration::from_secs(20);
const MAX_GIT_OUTPUT_BYTES: usize = 64 * 1024;

/// `[a-z0-9_-]{1,64}`, not `builtin` or `default`.
pub fn check_id(id: &str) -> Result<(), PluginError> {
    let valid = (1..=64).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
        && id != "builtin"
        && id != "default";
    if valid {
        Ok(())
    } else {
        Err(PluginError::new(
            "invalid_id",
            format!("{id:?} must match [a-z0-9_-]{{1,64}} and not be builtin or default"),
        ))
    }
}

/// Where marketplace checkouts live under `<home>/plugins` (§3.8). Startup
/// cleanup skips it, as it skips every name starting with a dot.
const MARKETS: &str = ".markets";

/// The directories PluginManager may create, rename or delete. Every one is
/// checked to be exactly `<home>/plugins/.staging/<random>`,
/// `<home>/plugins/<id>`, `<home>/plugins/<id>/<commit>` or a marketplace
/// checkout `<home>/plugins/.markets/<key>/<commit>` before use.
#[derive(Clone, Debug)]
pub struct PluginsDir {
    root: PathBuf,
}

impl PluginsDir {
    /// `home` is canonical.
    pub fn new(home: &Path) -> Self {
        Self {
            root: home.join("plugins"),
        }
    }

    fn staging_root(&self) -> PathBuf {
        self.root.join(".staging")
    }

    pub fn id_dir(&self, id: &str) -> Result<PathBuf, PluginError> {
        check_id(id)?;
        Ok(self.root.join(id))
    }

    pub fn clone_dir(&self, id: &str, commit: &str) -> Result<PathBuf, PluginError> {
        if commit.len() < 7 || !commit.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(outside(commit));
        }
        Ok(self.id_dir(id)?.join(commit))
    }

    /// `<root>/.markets/<key>/<commit>`: the checkout of a marketplace added
    /// from Git (§3.8). `key` follows the id rule.
    pub fn market_dir(&self, key: &str, commit: &str) -> Result<PathBuf, PluginError> {
        check_id(key)?;
        if commit.len() < 7 || !commit.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(outside(commit));
        }
        Ok(self.root.join(MARKETS).join(key).join(commit))
    }

    /// Whether `dir` is one of the shapes PluginManager owns, read lexically
    /// and then after resolving what exists of it.
    pub fn check(&self, dir: &Path) -> Result<(), PluginError> {
        let relative = dir.strip_prefix(&self.root).map_err(|_| outside(dir))?;
        let parts: Vec<_> = relative
            .components()
            .map(|component| match component {
                std::path::Component::Normal(part) => part.to_str().ok_or_else(|| outside(dir)),
                _ => Err(outside(dir)),
            })
            .collect::<Result<_, _>>()?;
        let shaped = match parts.as_slice() {
            [".staging", random] => !random.is_empty(),
            [".python"] | [MARKETS] => true,
            [MARKETS, key] => check_id(key).is_ok(),
            [MARKETS, key, commit] => self.market_dir(key, commit).is_ok(),
            [id] => check_id(id).is_ok(),
            [id, commit] => self.clone_dir(id, commit).is_ok(),
            _ => false,
        };
        if !shaped {
            return Err(outside(dir));
        }
        self.real_dirs(dir)
    }

    /// Every component from the root down to `dir` that exists is a
    /// directory and not a symbolic link, so nothing created or deleted at
    /// `dir` lands outside the root. The root's parent, the home, is
    /// canonical.
    fn real_dirs(&self, dir: &Path) -> Result<(), PluginError> {
        let relative = dir.strip_prefix(&self.root).map_err(|_| outside(dir))?;
        let mut path = self.root.clone();
        for part in std::iter::once(None).chain(relative.components().map(Some)) {
            if let Some(part) = part {
                path.push(part);
            }
            match std::fs::symlink_metadata(&path) {
                Ok(meta) if meta.is_dir() && !meta.file_type().is_symlink() => {}
                Ok(_) => return Err(outside(&path)),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
                Err(error) => return Err(acquire_failed(error)),
            }
        }
        Ok(())
    }

    /// Creates `dir` one component at a time from the root, each a new or an
    /// existing real directory; `dir` is checked first.
    fn create(&self, dir: &Path) -> Result<(), PluginError> {
        self.check(dir)?;
        let relative = dir.strip_prefix(&self.root).map_err(|_| outside(dir))?;
        let mut path = self.root.clone();
        for part in std::iter::once(None).chain(relative.components().map(Some)) {
            if let Some(part) = part {
                path.push(part);
            }
            match std::fs::create_dir(&path) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                    match std::fs::symlink_metadata(&path) {
                        Ok(meta) if meta.is_dir() && !meta.file_type().is_symlink() => {}
                        _ => return Err(outside(&path)),
                    }
                }
                Err(error) => return Err(acquire_failed(error)),
            }
        }
        Ok(())
    }

    /// Links `<root>/.python/<package>` to the Python plugin directory
    /// `target`, the import path of the Python runtime. An existing link to
    /// another directory is replaced; anything else there is refused.
    pub fn python_link(&self, package: &str, target: &Path) -> Result<(), PluginError> {
        let python = self.python_dir(package)?;
        let link = python.join(package);
        self.create(&python)?;
        match std::fs::symlink_metadata(&link) {
            Ok(meta) if meta.file_type().is_symlink() => {
                if std::fs::read_link(&link).is_ok_and(|current| current == target) {
                    return Ok(());
                }
                remove_link(&link).map_err(acquire_failed)?;
            }
            Ok(_) => return Err(outside(&link)),
            Err(_) => {}
        }
        #[cfg(unix)]
        let made = std::os::unix::fs::symlink(target, &link);
        #[cfg(windows)]
        let made = std::os::windows::fs::symlink_dir(target, &link);
        made.map_err(acquire_failed)
    }

    /// Removes the link of a removed Python plugin, never what it points to.
    pub fn remove_python_link(&self, package: &str) {
        let Ok(python) = self.python_dir(package) else {
            return;
        };
        let link = python.join(package);
        if std::fs::symlink_metadata(&link).is_ok_and(|meta| meta.file_type().is_symlink()) {
            let _ = remove_link(&link);
        }
    }

    /// `<root>/.python`, checked, for a valid package name. The link itself
    /// is not resolved: it points outside by design.
    fn python_dir(&self, package: &str) -> Result<PathBuf, PluginError> {
        if !python_package(package) {
            return Err(outside(package));
        }
        let python = self.root.join(".python");
        self.check(&python)?;
        Ok(python)
    }

    /// A new, empty staging directory.
    pub fn stage(&self) -> Result<Staging, PluginError> {
        let root = self.staging_root();
        let mut last_err = None;
        for _ in 0..3 {
            let dir = root.join(uuid::Uuid::new_v4().simple().to_string());
            match self.create(&dir) {
                Ok(()) => return Ok(Staging(Some(dir))),
                Err(error) => last_err = Some(error),
            }
        }
        Err(last_err.expect("at least one attempt"))
    }

    pub async fn stage_async(&self) -> Result<Staging, PluginError> {
        let dirs = self.clone();
        spawn_blocking(move || dirs.stage()).await
    }

    /// Deletes `dir` after checking it.
    pub fn delete(&self, dir: &Path) -> Result<(), PluginError> {
        self.check(dir)?;
        match std::fs::remove_dir_all(dir) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                Err(acquire_failed(error))
            }
            _ => Ok(()),
        }
    }

    pub async fn delete_async(&self, dir: &Path) -> Result<(), PluginError> {
        let dirs = self.clone();
        let dir = dir.to_path_buf();
        spawn_blocking(move || dirs.delete(&dir)).await
    }

    /// Startup cleanup: staging leftovers and Git clones no entry refers
    /// to. `installed` are the directories of every installed entry: an id
    /// directory holding one that is not a clone (a local plugin kept under
    /// `<home>/plugins`) is left whole, and only clone-shaped directories
    /// are ever deleted, the id directory only once it is empty.
    pub fn clean(&self, installed: &[PathBuf]) {
        if self.real_dirs(&self.staging_root()).is_err() {
            return;
        }
        let _ = std::fs::remove_dir_all(self.staging_root());
        let Ok(ids) = std::fs::read_dir(&self.root) else {
            return;
        };
        for id in ids.flatten() {
            let id_dir = id.path();
            if id.file_name().to_string_lossy().starts_with('.') || self.check(&id_dir).is_err() {
                continue;
            }
            let local = installed.iter().any(|dir| {
                dir.starts_with(&id_dir) && dir.parent() != Some(id_dir.as_path()) || dir == &id_dir
            });
            if local {
                continue;
            }
            if let Ok(commits) = std::fs::read_dir(&id_dir) {
                for commit in commits.flatten() {
                    let dir = commit.path();
                    if !installed.contains(&dir) && self.check(&dir).is_ok() {
                        let _ = self.delete(&dir);
                    } else if commit
                        .file_name()
                        .to_string_lossy()
                        .starts_with(".backup-")
                        && std::fs::symlink_metadata(&dir)
                            .is_ok_and(|meta| meta.is_dir() && !meta.file_type().is_symlink())
                    {
                        let _ = std::fs::remove_dir_all(&dir);
                    }
                }
            }
            let _ = std::fs::remove_dir(&id_dir);
        }
    }
}

/// A staging directory, deleted on drop.
pub struct Staging(Option<PathBuf>);

impl Staging {
    /// An empty operation directory under `base/relative`, validating each
    /// relative segment is a real (non-symlink) directory and retrying on
    /// transient `NotFound` races with concurrent empty-parent cleanup.
    pub async fn in_real_root_async(base: &Path, relative: &str) -> Result<Self, PluginError> {
        let base = base.to_path_buf();
        let relative = relative.to_owned();
        spawn_blocking(move || Self::in_real_root(&base, &relative)).await
    }

    /// Blocking companion to [`Self::in_real_root_async`].
    pub fn in_real_root(base: &Path, relative: &str) -> Result<Self, PluginError> {
        for attempt in 0..3 {
            std::fs::create_dir_all(base).map_err(acquire_failed)?;
            let mut root = base.to_path_buf();
            let mut raced = false;
            for part in relative.split('/').filter(|p| !p.is_empty()) {
                root.push(part);
                match std::fs::symlink_metadata(&root) {
                    Ok(meta) if meta.is_dir() && !meta.file_type().is_symlink() => {}
                    Ok(_) => return Err(outside(&root.display().to_string())),
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                        match std::fs::create_dir(&root) {
                            Ok(()) => {}
                            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                                let meta =
                                    std::fs::symlink_metadata(&root).map_err(acquire_failed)?;
                                if !meta.is_dir() || meta.file_type().is_symlink() {
                                    return Err(outside(&root.display().to_string()));
                                }
                            }
                            Err(e) if e.kind() == std::io::ErrorKind::NotFound && attempt < 2 => {
                                raced = true;
                                break;
                            }
                            Err(e) => return Err(acquire_failed(e)),
                        }
                    }
                    Err(error) => return Err(acquire_failed(error)),
                }
            }
            if raced {
                continue;
            }
            let dir = root.join(uuid::Uuid::new_v4().simple().to_string());
            match std::fs::create_dir(&dir) {
                Ok(()) => return Ok(Staging(Some(dir))),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound && attempt < 2 => {
                    continue;
                }
                Err(error) => return Err(acquire_failed(error)),
            }
        }
        Err(acquire_failed(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            "staging root disappeared concurrently",
        )))
    }

    pub fn path(&self) -> &Path {
        self.0.as_deref().expect("staging directory")
    }

    /// Renames the clone's work tree to `target`, which `dirs` checks; the
    /// rest of the staging directory is deleted on drop.
    pub async fn place_async(
        &self,
        dirs: &PluginsDir,
        target: &Path,
    ) -> Result<PathBuf, PluginError> {
        self.place_from_async(dirs, None, target).await
    }

    /// Renames the work tree's `subdir`, or the whole work tree, to `target`,
    /// which `dirs` checks; the rest of the staging directory, the clone's
    /// Git directory with it when only `subdir` moves, is deleted on drop.
    pub async fn place_from_async(
        &self,
        dirs: &PluginsDir,
        subdir: Option<&str>,
        target: &Path,
    ) -> Result<PathBuf, PluginError> {
        let dir = self.0.clone().expect("staging directory");
        let dirs = dirs.clone();
        let subdir = subdir.map(str::to_owned);
        let target = target.to_path_buf();
        spawn_blocking(move || place_from_at(&dirs, &dir, subdir.as_deref(), &target)).await
    }

    pub async fn remove_async(mut self) {
        let Some(dir) = self.0.take() else {
            return;
        };
        let _ = spawn_blocking(move || {
            let _ = std::fs::remove_dir_all(&dir);
            if let Some(parent) = dir.parent() {
                let _ = std::fs::remove_dir(parent);
            }
            Ok(())
        })
        .await;
    }
}

fn place_from_at(
    dirs: &PluginsDir,
    staging: &Path,
    subdir: Option<&str>,
    target: &Path,
) -> Result<PathBuf, PluginError> {
    dirs.check(target)?;
    let parent = target.parent().expect("a clone directory has a parent");
    dirs.create(parent)?;
    let work = staging.join("work");
    let from = match subdir {
        Some(subdir) => work.join(subdir),
        None => work,
    };
    std::fs::rename(from, target).map_err(acquire_failed)?;
    let canonical = std::fs::canonicalize(target).map_err(|error| {
        let _ = std::fs::remove_dir_all(target);
        acquire_failed(error)
    })?;
    if let Err(error) = check_links(&canonical, &canonical) {
        let _ = std::fs::remove_dir_all(target);
        return Err(error);
    }
    Ok(target.to_owned())
}

impl Drop for Staging {
    fn drop(&mut self) {
        if let Some(dir) = self.0.take() {
            if let Ok(handle) = tokio::runtime::Handle::try_current() {
                handle.spawn_blocking(move || {
                    let _ = std::fs::remove_dir_all(&dir);
                    if let Some(parent) = dir.parent() {
                        let _ = std::fs::remove_dir(parent);
                    }
                });
            } else {
                let _ = std::fs::remove_dir_all(&dir);
                if let Some(parent) = dir.parent() {
                    let _ = std::fs::remove_dir(parent);
                }
            }
        }
    }
}

pub async fn spawn_blocking<T, F>(work: F) -> Result<T, PluginError>
where
    T: Send + 'static,
    F: FnOnce() -> Result<T, PluginError> + Send + 'static,
{
    tokio::task::spawn_blocking(work)
        .await
        .map_err(acquire_failed)?
}

/// A Python package name: what an id becomes with `-` as `_`.
pub fn python_package(name: &str) -> bool {
    (1..=64).contains(&name.len())
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

/// A directory link is a file on Unix and a directory on Windows.
fn remove_link(link: &Path) -> std::io::Result<()> {
    #[cfg(windows)]
    {
        std::fs::remove_dir(link)
    }
    #[cfg(not(windows))]
    {
        std::fs::remove_file(link)
    }
}

fn outside(dir: impl std::fmt::Debug) -> PluginError {
    PluginError::new(
        "path_outside_plugins",
        format!("{dir:?} is not a PluginManager directory"),
    )
}

fn acquire_failed(error: impl std::fmt::Display) -> PluginError {
    PluginError::new("acquire_failed", error.to_string())
}

/// A Git URL safe to hand to a client: no user information, query or
/// fragment, and a value that is not such a URL becomes a placeholder.
pub fn git_url_safe(git: &str) -> String {
    match url::Url::parse(git) {
        Ok(mut url) if matches!(url.scheme(), "https" | "ssh") && url.host_str().is_some() => {
            let _ = url.set_username("");
            let _ = url.set_password(None);
            url.set_query(None);
            url.set_fragment(None);
            url.to_string()
        }
        _ => "Git repository".into(),
    }
}

/// `https://` or `ssh://` only; nothing Git could read as an option.
pub fn check_git_url(url: &str) -> Result<(), PluginError> {
    let refused = || {
        PluginError::new(
            "invalid_source",
            "Use an https:// or ssh:// Git URL without whitespace",
        )
    };
    if url.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(refused());
    }
    let parsed = url::Url::parse(url).map_err(|_| refused())?;
    let host = parsed.host_str().unwrap_or("");
    if !matches!(parsed.scheme(), "https" | "ssh")
        || host.is_empty()
        || host.starts_with('-')
    {
        return Err(refused());
    }
    Ok(())
}

pub fn check_ref(reference: &str) -> Result<(), PluginError> {
    if reference.is_empty()
        || reference.starts_with('-')
        || reference
            .chars()
            .any(|c| c.is_whitespace() || c.is_control())
    {
        return Err(PluginError::new(
            "invalid_source",
            format!("{reference:?} is not a Git ref"),
        ));
    }
    Ok(())
}

/// Git with submodules, hooks, local transports and prompts off.
fn git(hooks: &Path) -> Command {
    let mut command = Command::new("git");
    command
        .arg("-c")
        .arg(format!("core.hooksPath={}", hooks.display()))
        .args([
            "-c",
            "protocol.allow=never",
            "-c",
            "protocol.https.allow=always",
            "-c",
            "protocol.ssh.allow=always",
            "-c",
            "protocol.file.allow=never",
            "-c",
            "protocol.ext.allow=never",
            "-c",
            "core.fsmonitor=false",
        ])
        .args(["-c", "submodule.recurse=false", "-c", "core.symlinks=true"])
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_ASKPASS", "")
        .env_remove("GIT_DIR")
        .env_remove("GIT_COMMON_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true);
    if std::env::var_os("GIT_SSH_COMMAND").is_none() {
        command.env(
            "GIT_SSH_COMMAND",
            "ssh -o BatchMode=yes -o ConnectTimeout=15",
        );
    }
    command
}

async fn read_pipe_bounded<R: tokio::io::AsyncRead + Unpin>(
    mut pipe: R,
    limit: usize,
) -> std::io::Result<Vec<u8>> {
    use tokio::io::AsyncReadExt;
    let mut out = Vec::new();
    let mut buf = [0u8; 4096];
    loop {
        let n = pipe.read(&mut buf).await?;
        if n == 0 {
            break;
        }
        let remaining = limit.saturating_sub(out.len());
        if remaining > 0 {
            out.extend_from_slice(&buf[..n.min(remaining)]);
        }
    }
    Ok(out)
}

async fn run(mut command: Command, timeout: Duration) -> Result<String, PluginError> {
    command
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    let mut child = command.spawn().map_err(acquire_failed)?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| acquire_failed("missing git stdout pipe"))?;
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| acquire_failed("missing git stderr pipe"))?;
    let result = tokio::time::timeout(timeout, async {
        let (status, out, err) = tokio::try_join!(
            child.wait(),
            read_pipe_bounded(stdout, MAX_GIT_OUTPUT_BYTES),
            read_pipe_bounded(stderr, MAX_GIT_OUTPUT_BYTES),
        )?;
        Ok::<_, std::io::Error>((status, out, err))
    })
    .await;
    let (status, out, err) = match result {
        Ok(Ok(done)) => done,
        Ok(Err(error)) => {
            let _ = child.kill().await;
            let _ = child.wait().await;
            return Err(acquire_failed(error));
        }
        Err(_) => {
            let _ = child.kill().await;
            let _ = child.wait().await;
            return Err(acquire_failed("git command timed out"));
        }
    };
    if !status.success() {
        return Err(acquire_failed(String::from_utf8_lossy(&err).trim()));
    }
    Ok(String::from_utf8_lossy(&out).trim().to_owned())
}

/// Clones `url` at `reference` into `staging` and returns the commit. The
/// clone is checked: no symbolic link in it leads outside it.
pub async fn clone(
    url: &str,
    reference: Option<&str>,
    staging: &Staging,
) -> Result<String, PluginError> {
    check_git_url(url)?;
    if let Some(reference) = reference {
        check_ref(reference)?;
    }
    let dir = staging.path();
    let hooks = dir.join("hooks");
    let work = dir.join("work");
    tokio::fs::create_dir(&hooks)
        .await
        .map_err(acquire_failed)?;
    let mut command = git(&hooks);
    command.args(["clone", "--no-recurse-submodules", "--quiet"]);
    if let Some(reference) = reference {
        command.arg("--branch").arg(reference);
    }
    command.arg("--").arg(url).arg(&work);
    run(command, NETWORK_TIMEOUT).await?;
    let mut command = git(&hooks);
    command.current_dir(&work).args(["rev-parse", "HEAD"]);
    let commit = run(command, LOCAL_TIMEOUT).await?;
    spawn_blocking(move || {
        let work = std::fs::canonicalize(&work).map_err(acquire_failed)?;
        check_links(&work, &work)?;
        Ok(())
    })
    .await?;
    Ok(commit)
}

/// A commit id: 7 to 40 hexadecimal digits.
pub fn check_sha(sha: &str) -> Result<(), PluginError> {
    if (7..=40).contains(&sha.len()) && sha.bytes().all(|b| b.is_ascii_hexdigit()) {
        Ok(())
    } else {
        Err(PluginError::new(
            "invalid_source",
            format!("{sha:?} is not a commit id"),
        ))
    }
}

/// A directory inside a repository or a marketplace, written relative:
/// `./` and a trailing `/` are dropped, and a part that is empty, `.`,
/// `..` or starts with `-` is refused. `None` for the root itself.
pub fn check_subdir(path: &str) -> Result<Option<String>, PluginError> {
    let refused = || {
        PluginError::new(
            "invalid_source",
            format!("{path:?} is not a directory inside the repository"),
        )
    };
    let trimmed = path.trim_end_matches('/');
    let trimmed = trimmed.strip_prefix("./").unwrap_or(trimmed);
    if trimmed.is_empty() || trimmed == "." {
        return Ok(None);
    }
    if trimmed.starts_with('/')
        || trimmed.contains('\\')
        || trimmed.chars().any(char::is_control)
        || trimmed.split('/').any(|part| {
            part.is_empty()
                || part == "."
                || part == ".."
                || part.starts_with('-')
                || part.eq_ignore_ascii_case(".git")
                || part.contains(['*', '?', '[', ']', '!', '#'])
        })
    {
        return Err(refused());
    }
    Ok(Some(trimmed.to_owned()))
}

/// Clones `url` at `reference` into `staging`'s work tree without checking
/// anything out: no submodules, depth 1, and no blobs of files not checked
/// out. Creates the staging hooks directory and returns the work tree.
async fn clone_no_checkout(
    url: &str,
    reference: Option<&str>,
    staging: &Staging,
) -> Result<PathBuf, PluginError> {
    let hooks = staging.path().join("hooks");
    let work = work_dir(staging);
    tokio::fs::create_dir(&hooks)
        .await
        .map_err(acquire_failed)?;
    let mut command = git(&hooks);
    command.args([
        "clone",
        "--no-recurse-submodules",
        "--quiet",
        "--no-checkout",
        "--filter=blob:none",
        "--depth",
        "1",
    ]);
    if let Some(reference) = reference {
        command.arg("--branch").arg(reference);
    }
    command.arg("--").arg(url).arg(&work);
    run(command, NETWORK_TIMEOUT).await?;
    Ok(work)
}

/// Writes `patterns`, one per line, to the sparse-checkout file of the
/// clone at `work`.
async fn write_sparse(work: &Path, patterns: &[String]) -> Result<(), PluginError> {
    let work = work.to_path_buf();
    let patterns = patterns.to_vec();
    spawn_blocking(move || {
        let info = work.join(".git").join("info");
        std::fs::create_dir_all(&info).map_err(acquire_failed)?;
        let mut text = String::new();
        for pattern in &patterns {
            text.push_str(pattern);
            text.push('\n');
        }
        std::fs::write(info.join("sparse-checkout"), text).map_err(acquire_failed)
    })
    .await
}

/// Writes `patterns` as the clone's sparse-checkout patterns and turns
/// sparse checkout on, without cone mode.
async fn set_sparse(hooks: &Path, work: &Path, patterns: &[String]) -> Result<(), PluginError> {
    write_sparse(work, patterns).await?;
    for (key, value) in [
        ("core.sparseCheckout", "true"),
        ("core.sparseCheckoutCone", "false"),
    ] {
        let mut command = git(hooks);
        command.current_dir(work).args(["config", key, value]);
        run(command, LOCAL_TIMEOUT).await?;
    }
    Ok(())
}

/// Fetches `url` into `staging` and checks out `sha`, else the tip of
/// `reference`, else of the default branch, and returns the commit. Only
/// that commit is fetched, and only the files of `subdir` are checked out
/// when it is given (§3.8). The checkout, or `subdir` of it, is checked as
/// [`clone`] checks a clone.
pub async fn fetch(
    url: &str,
    reference: Option<&str>,
    sha: Option<&str>,
    subdir: Option<&str>,
    staging: &Staging,
) -> Result<String, PluginError> {
    check_git_url(url)?;
    if let Some(reference) = reference {
        check_ref(reference)?;
    }
    if let Some(sha) = sha {
        check_sha(sha)?;
    }
    if let Some(subdir) = subdir {
        check_subdir(subdir)?;
    }
    let hooks = staging.path().join("hooks");
    let work = clone_no_checkout(url, reference, staging).await?;
    let in_work = |args: &[&str]| {
        let mut command = git(&hooks);
        command.current_dir(&work).args(args);
        command
    };
    // The pinned commit is usually the tip just fetched. Otherwise it is
    // fetched by its id, which needs the whole id; failing that, the history
    // is, without its files. Asking Git whether it has the commit would
    // fetch it lazily from a partial clone, so the tip is compared instead.
    if let Some(sha) = sha {
        let tip = run(in_work(&["rev-parse", "HEAD"]), LOCAL_TIMEOUT).await?;
        if !tip.starts_with(&sha.to_ascii_lowercase()) {
            let pinned = in_work(&[
                "fetch",
                "--quiet",
                "--no-tags",
                "--depth",
                "1",
                "origin",
                sha,
            ]);
            if run(pinned, NETWORK_TIMEOUT).await.is_err() {
                run(
                    in_work(&["fetch", "--quiet", "--no-tags", "--unshallow", "origin"]),
                    NETWORK_TIMEOUT,
                )
                .await?;
            }
        }
    }
    if let Some(subdir) = subdir {
        set_sparse(&hooks, &work, &[format!("/{subdir}/")]).await?;
    }
    let target = sha.unwrap_or("HEAD");
    run(
        in_work(&["checkout", "--quiet", "--detach", target]),
        NETWORK_TIMEOUT,
    )
    .await?;
    let commit = run(in_work(&["rev-parse", "HEAD"]), LOCAL_TIMEOUT).await?;
    let subdir = subdir.map(str::to_owned);
    spawn_blocking(move || {
        let root = match subdir.as_deref() {
            Some(subdir) => {
                let root = work.join(subdir);
                if !std::fs::symlink_metadata(&root).is_ok_and(|meta| meta.is_dir()) {
                    return Err(PluginError::new(
                        "invalid_source",
                        format!("{subdir} is not a directory of the repository"),
                    ));
                }
                root
            }
            None => work,
        };
        let root = std::fs::canonicalize(&root).map_err(acquire_failed)?;
        check_links(&root, &root)
    })
    .await?;
    Ok(commit)
}

/// Fetches `url` into `staging` at the tip of `reference`, else of the
/// default branch, checking out only the files that match `patterns`, and
/// returns the commit (§3.8). Only that commit and those files are fetched.
/// The checkout is checked as [`clone`] checks a clone.
pub async fn fetch_sparse(
    url: &str,
    reference: Option<&str>,
    patterns: &[String],
    staging: &Staging,
) -> Result<String, PluginError> {
    check_git_url(url)?;
    if let Some(reference) = reference {
        check_ref(reference)?;
    }
    let hooks = staging.path().join("hooks");
    let work = clone_no_checkout(url, reference, staging).await?;
    let in_work = |args: &[&str]| {
        let mut command = git(&hooks);
        command.current_dir(&work).args(args);
        command
    };
    set_sparse(&hooks, &work, patterns).await?;
    run(
        in_work(&["checkout", "--quiet", "--detach", "HEAD"]),
        NETWORK_TIMEOUT,
    )
    .await?;
    let commit = run(in_work(&["rev-parse", "HEAD"]), LOCAL_TIMEOUT).await?;
    spawn_blocking(move || {
        let root = std::fs::canonicalize(&work).map_err(acquire_failed)?;
        check_links(&root, &root)
    })
    .await?;
    Ok(commit)
}

/// Rewrites the sparse-checkout patterns of the clone in `staging` with
/// `patterns` and reapplies them: Git fetches the newly needed files in one
/// batch. The work tree is checked as [`clone`] checks a clone.
pub async fn widen_sparse(patterns: &[String], staging: &Staging) -> Result<(), PluginError> {
    let hooks = staging.path().join("hooks");
    let work = work_dir(staging);
    write_sparse(&work, patterns).await?;
    let mut command = git(&hooks);
    command
        .current_dir(&work)
        .args(["sparse-checkout", "reapply"]);
    run(command, NETWORK_TIMEOUT).await?;
    spawn_blocking(move || {
        let root = std::fs::canonicalize(&work).map_err(acquire_failed)?;
        check_links(&root, &root)
    })
    .await
}

/// The checked-out tree of a clone in `staging`.
pub fn work_dir(staging: &Staging) -> PathBuf {
    staging.path().join("work")
}

pub fn check_links(root: &Path, dir: &Path) -> Result<(), PluginError> {
    let base_depth = dir
        .strip_prefix(root)
        .map(|rel| rel.components().count() as isize)
        .unwrap_or(0);
    for entry in std::fs::read_dir(dir).map_err(acquire_failed)? {
        let entry = entry.map_err(acquire_failed)?;
        let path = entry.path();
        let kind = entry.file_type().map_err(acquire_failed)?;
        if kind.is_symlink() {
            // Reject absolute symlinks and any relative symlink whose lexical
            // traversal ever dips below `root` (even if it re-enters via a
            // matching directory name before `rename`).
            let raw_safe = std::fs::read_link(&path)
                .map(|raw| {
                    if raw.is_absolute() {
                        return false;
                    }
                    let mut depth = base_depth;
                    for comp in raw.components() {
                        match comp {
                            std::path::Component::CurDir => {}
                            std::path::Component::ParentDir => {
                                depth -= 1;
                                if depth < 0 {
                                    return false;
                                }
                            }
                            std::path::Component::Normal(_) => depth += 1,
                            std::path::Component::RootDir | std::path::Component::Prefix(_) => {
                                return false;
                            }
                        }
                    }
                    true
                })
                .unwrap_or(false);
            let leads_inside = raw_safe
                && std::fs::canonicalize(&path)
                    .map(|target| target.starts_with(root))
                    .unwrap_or(false);
            if !leads_inside {
                return Err(PluginError::new(
                    "invalid_manifest",
                    format!(
                        "{}: a symbolic link leads outside the plugin",
                        path.strip_prefix(root).unwrap_or(&path).display()
                    ),
                ));
            }
        } else if kind.is_dir() {
            check_links(root, &path)?;
        }
    }
    Ok(())
}

pub async fn manifest_of_async(staging: &Staging) -> Result<Manifest, PluginError> {
    manifest_at_async(staging, None, None).await
}

/// Reads the manifest of the plugin at `subdir` of a clone's work tree, or
/// at its root, with its marketplace entry's `definition`.
pub async fn manifest_at_async(
    staging: &Staging,
    subdir: Option<&str>,
    definition: Option<&Definition>,
) -> Result<Manifest, PluginError> {
    let root = match subdir {
        Some(subdir) => work_dir(staging).join(subdir),
        None => work_dir(staging),
    };
    let definition = definition.cloned();
    spawn_blocking(move || {
        let root = std::fs::canonicalize(root).map_err(acquire_failed)?;
        Manifest::read_defined(&root, definition.as_ref())
    })
    .await
}
