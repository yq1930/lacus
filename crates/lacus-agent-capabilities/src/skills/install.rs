//! A Skill installation's selection, revisions and the files it owns under
//! the user root ([docs/design/plugins/Skills.md]).
use super::SkillsError;
use sha2::{Digest, Sha256};
use std::{
    io::{Read, Write},
    path::{Component, Path, PathBuf},
};

/// The largest file a revision digests. A Skill bundles text; a larger file is
/// refused instead of being read, so previewing a source cannot allocate it.
const MAX_FILE_BYTES: u64 = 8 * 1024 * 1024;
const CHUNK_BYTES: usize = 64 * 1024;
/// Limits for copying one installed tree, so a Skill cannot fill the disk or
/// recurse without bound.
const MAX_TREE_BYTES: u64 = 64 * 1024 * 1024;
const MAX_TREE_FILES: usize = 4096;
const MAX_TREE_DEPTH: usize = 32;

/// The directories and files of a Skill, in sorted order, with `.git`
/// skipped. Symbolic links are never followed or installed.
pub(crate) fn revision(skill_dir: &Path) -> Result<String, SkillsError> {
    let mut hasher = Sha256::new();
    let mut budget = CopyBudget::default();
    let mut buffer = vec![0u8; CHUNK_BYTES];
    walk(
        skill_dir,
        skill_dir,
        0,
        &mut budget,
        &mut buffer,
        &mut hasher,
    )?;
    Ok(version(hasher.finalize()))
}

fn walk(
    root: &Path,
    dir: &Path,
    depth: usize,
    budget: &mut CopyBudget,
    buffer: &mut [u8],
    hasher: &mut Sha256,
) -> Result<(), SkillsError> {
    if depth > MAX_TREE_DEPTH {
        return Err(SkillsError::SelectionInvalid(format!(
            "{}: directory nesting exceeds {MAX_TREE_DEPTH} levels",
            dir.display()
        )));
    }
    let mut names: Vec<_> = std::fs::read_dir(dir)
        .map_err(|error| unusable(dir, error))?
        .filter_map(|entry| entry.ok().map(|entry| entry.file_name()))
        .collect();
    names.sort();
    for name in names {
        if name == ".git" {
            continue;
        }
        let path = dir.join(&name);
        let meta = std::fs::symlink_metadata(&path).map_err(|error| unusable(&path, error))?;
        if meta.file_type().is_symlink() {
            return Err(SkillsError::SelectionInvalid(format!(
                "{}: a symbolic link is not installed",
                path.display()
            )));
        }
        let relative = path
            .strip_prefix(root)
            .unwrap_or(&path)
            .to_string_lossy()
            .replace('\\', "/");
        if meta.is_dir() {
            hasher.update(b"d");
            hasher.update(relative.as_bytes());
            hasher.update([0]);
            walk(root, &path, depth + 1, &mut *budget, &mut *buffer, hasher)?;
        } else if meta.is_file() {
            hasher.update(b"f");
            hasher.update(relative.as_bytes());
            hasher.update([0]);
            budget.files += 1;
            if budget.files > MAX_TREE_FILES {
                return Err(SkillsError::SelectionInvalid(format!(
                    "{}: more than {MAX_TREE_FILES} files are not digested",
                    path.display()
                )));
            }
            hash_file(&path, meta.len(), budget, buffer, hasher)?;
        } else {
            return Err(SkillsError::SelectionInvalid(format!(
                "{}: only regular files are installed",
                path.display()
            )));
        }
    }
    Ok(())
}

/// Feeds `path` into `hasher` a chunk at a time, so memory does not follow the
/// file's size.
fn hash_file(
    path: &Path,
    size: u64,
    budget: &mut CopyBudget,
    buffer: &mut [u8],
    hasher: &mut Sha256,
) -> Result<(), SkillsError> {
    if size > MAX_FILE_BYTES {
        return Err(SkillsError::SelectionInvalid(format!(
            "{}: a file larger than {MAX_FILE_BYTES} bytes is not digested",
            path.display()
        )));
    }
    if budget.bytes.saturating_add(size) > MAX_TREE_BYTES {
        return Err(SkillsError::SelectionInvalid(format!(
            "{}: the Skill exceeds {MAX_TREE_BYTES} bytes",
            path.display()
        )));
    }
    let mut file = std::fs::File::open(path).map_err(|error| unusable(path, error))?;
    let mut total = 0u64;
    loop {
        let read = match file.read(buffer) {
            Ok(0) => return Ok(()),
            Ok(read) => read,
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(unusable(path, error)),
        };
        total += read as u64;
        if total > MAX_FILE_BYTES {
            return Err(SkillsError::SelectionInvalid(format!(
                "{}: a file larger than {MAX_FILE_BYTES} bytes is not digested",
                path.display()
            )));
        }
        budget.bytes = budget.bytes.saturating_add(read as u64);
        if budget.bytes > MAX_TREE_BYTES {
            return Err(SkillsError::SelectionInvalid(format!(
                "{}: the Skill exceeds {MAX_TREE_BYTES} bytes",
                path.display()
            )));
        }
        hasher.update(&buffer[..read]);
    }
}

/// The revision of one installation: its selected paths with their revisions,
/// in install order.
pub(crate) fn selection_revision(skills: &[(String, String)]) -> String {
    let mut hasher = Sha256::new();
    for (path, revision) in skills {
        hasher.update(path.as_bytes());
        hasher.update([0]);
        hasher.update(revision.as_bytes());
        hasher.update([0]);
    }
    version(hasher.finalize())
}

fn version(digest: impl AsRef<[u8]>) -> String {
    let digest = digest.as_ref();
    let mut version = String::with_capacity(7 + digest.len() * 2);
    version.push_str("sha256:");
    for byte in digest {
        version.push_str(&format!("{byte:02x}"));
    }
    version
}

/// `[a-z0-9_-]{1,64}`: an installation id is also a directory name.
pub(crate) fn valid_id(id: &str) -> bool {
    (1..=64).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
}

/// A selection or record path: relative, no `.` or `..` component, not empty.
pub fn selection_path(path: &str) -> Option<PathBuf> {
    let path = Path::new(path);
    if path.as_os_str().is_empty() || path.is_absolute() || path.has_root() {
        return None;
    }
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Normal(part) => out.push(part),
            _ => return None,
        }
    }
    (!out.as_os_str().is_empty()).then_some(out)
}

#[derive(Default)]
struct CopyBudget {
    bytes: u64,
    files: usize,
}

fn copy_tree_at(
    from: &Path,
    to: &Path,
    depth: usize,
    budget: &mut CopyBudget,
    buffer: &mut [u8],
) -> Result<(), SkillsError> {
    if depth > MAX_TREE_DEPTH {
        return Err(SkillsError::SelectionInvalid(format!(
            "{}: directory nesting exceeds {MAX_TREE_DEPTH} levels",
            from.display()
        )));
    }
    std::fs::create_dir_all(to).map_err(|error| unusable(to, error))?;
    let mut names: Vec<_> = std::fs::read_dir(from)
        .map_err(|error| unusable(from, error))?
        .filter_map(|entry| entry.ok().map(|entry| entry.file_name()))
        .collect();
    names.sort();
    for name in names {
        if name == ".git" {
            continue;
        }
        let source = from.join(&name);
        let target = to.join(&name);
        let meta = std::fs::symlink_metadata(&source).map_err(|error| unusable(&source, error))?;
        if meta.file_type().is_symlink() {
            return Err(SkillsError::SelectionInvalid(format!(
                "{}: a symbolic link is not installed",
                source.display()
            )));
        }
        if meta.is_dir() {
            copy_tree_at(&source, &target, depth + 1, budget, buffer)?;
        } else if meta.is_file() {
            let size = meta.len();
            if size > MAX_FILE_BYTES {
                return Err(SkillsError::SelectionInvalid(format!(
                    "{}: a file larger than {MAX_FILE_BYTES} bytes is not installed",
                    source.display()
                )));
            }
            budget.files += 1;
            if budget.files > MAX_TREE_FILES {
                return Err(SkillsError::SelectionInvalid(format!(
                    "{}: more than {MAX_TREE_FILES} files are not installed",
                    source.display()
                )));
            }
            if budget.bytes.saturating_add(size) > MAX_TREE_BYTES {
                return Err(SkillsError::SelectionInvalid(format!(
                    "{}: the Skill exceeds {MAX_TREE_BYTES} bytes",
                    source.display()
                )));
            }
            copy_regular_file(&source, &target, budget, buffer)?;
        } else {
            return Err(SkillsError::SelectionInvalid(format!(
                "{}: only regular files are installed",
                source.display()
            )));
        }
    }
    Ok(())
}

/// Copies a single regular file without following symlinks and enforces both
/// per-file and whole-installation byte limits on actual bytes read.
fn copy_regular_file(
    source: &Path,
    target: &Path,
    budget: &mut CopyBudget,
    buffer: &mut [u8],
) -> Result<(), SkillsError> {
    let mut open = std::fs::OpenOptions::new();
    open.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        open.custom_flags(libc::O_NOFOLLOW);
    }
    let mut input = open.open(source).map_err(|error| unusable(source, error))?;
    let meta = input.metadata().map_err(|error| unusable(source, error))?;
    if !meta.is_file() {
        return Err(SkillsError::SelectionInvalid(format!(
            "{}: only regular files are installed",
            source.display()
        )));
    }
    let mut output = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(target)
        .map_err(|error| unusable(target, error))?;
    let mut total = 0u64;
    loop {
        let read = match input.read(buffer) {
            Ok(0) => break,
            Ok(read) => read,
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(unusable(source, error)),
        };
        total = total.saturating_add(read as u64);
        if total > MAX_FILE_BYTES {
            return Err(SkillsError::SelectionInvalid(format!(
                "{}: a file larger than {MAX_FILE_BYTES} bytes is not installed",
                source.display()
            )));
        }
        budget.bytes = budget.bytes.saturating_add(read as u64);
        if budget.bytes > MAX_TREE_BYTES {
            return Err(SkillsError::SelectionInvalid(format!(
                "{}: the Skill exceeds {MAX_TREE_BYTES} bytes",
                source.display()
            )));
        }
        output
            .write_all(&buffer[..read])
            .map_err(|error| unusable(target, error))?;
    }
    #[cfg(unix)]
    {
        let _ = output.set_permissions(meta.permissions());
    }
    Ok(())
}

/// The installation directory this operation created, and what it replaced.
pub(crate) struct Placed {
    pub(crate) dest: PathBuf,
    old: Option<PathBuf>,
}

impl Placed {
    /// Undoes the placement: the new directory is deleted and the replaced one
    /// comes back.
    pub(crate) fn revert(self) {
        let _ = std::fs::remove_dir_all(&self.dest);
        if let Some(old) = self.old {
            let _ = std::fs::rename(old, &self.dest);
        }
    }
}

/// Copies `skills` (source directory and source-relative path) into
/// `<operation_dir>/place` and renames it to `<user_root>/<id>`. With
/// `replace`, the directory there is kept under `<operation_dir>/old` until the
/// operation settles; the caller sets it only for a directory the record owns.
pub(crate) fn place(
    user_root: &Path,
    id: &str,
    operation_dir: &Path,
    skills: &[(PathBuf, String)],
    replace: bool,
) -> Result<Placed, SkillsError> {
    if !valid_id(id) {
        return Err(SkillsError::SelectionInvalid(format!(
            "{id:?} is not an installation id"
        )));
    }
    let place = operation_dir.join("place");
    std::fs::create_dir_all(&place).map_err(|error| unusable(&place, error))?;
    let mut budget = CopyBudget::default();
    let mut buffer = vec![0u8; CHUNK_BYTES];
    for (from, path) in skills {
        let relative = selection_path(path)
            .ok_or_else(|| SkillsError::SelectionInvalid(format!("{path:?} is not relative")))?;
        copy_tree_at(from, &place.join(relative), 0, &mut budget, &mut buffer)?;
    }
    let dest = user_root.join(id);
    if let Some(parent) = user_root.parent() {
        if std::fs::symlink_metadata(parent)
            .is_ok_and(|meta| meta.file_type().is_symlink() || !meta.is_dir())
        {
            return Err(SkillsError::InstallIo(format!(
                "{} is not a real directory",
                parent.display()
            )));
        }
    }
    match std::fs::symlink_metadata(user_root) {
        Ok(meta) if meta.is_dir() && !meta.file_type().is_symlink() => {}
        Ok(_) => {
            return Err(SkillsError::InstallIo(format!(
                "{} is not a real directory",
                user_root.display()
            )));
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            std::fs::create_dir_all(user_root).map_err(|error| unusable(user_root, error))?;
            if !real_dir(user_root)? {
                return Err(SkillsError::InstallIo(format!(
                    "{} is not a real directory",
                    user_root.display()
                )));
            }
        }
        Err(error) => return Err(unusable(user_root, error)),
    }
    let old = match std::fs::symlink_metadata(&dest) {
        Ok(meta) if replace && meta.is_dir() && !meta.file_type().is_symlink() => {
            let old = operation_dir.join("old");
            std::fs::rename(&dest, &old).map_err(|error| unusable(&old, error))?;
            Some(old)
        }
        Ok(_) => {
            return Err(SkillsError::InstallConflict(format!(
                "{} is not a Skill installation directory",
                dest.display()
            )));
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => return Err(unusable(&dest, error)),
    };
    if let Err(error) = std::fs::rename(&place, &dest) {
        if let Some(old) = &old {
            let _ = std::fs::rename(old, &dest);
        }
        return Err(unusable(&dest, error));
    }
    Ok(Placed { dest, old })
}

/// Whether anything, of any kind, is at `<user_root>/<id>`.
pub(crate) fn occupied(user_root: &Path, id: &str) -> Result<bool, SkillsError> {
    let dest = user_root.join(id);
    match std::fs::symlink_metadata(&dest) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(unusable(&dest, error)),
    }
}

/// Deletes `<user_root>/<id>`, and nothing else. `Ok(false)` when it is not
/// there.
pub(crate) fn remove(user_root: &Path, id: &str) -> Result<bool, SkillsError> {
    if !valid_id(id) {
        return Err(SkillsError::RemoveFailed(format!(
            "{id:?} is not an installation id"
        )));
    }
    if !real_dir(user_root)? {
        return Err(SkillsError::RemoveFailed(format!(
            "{} is not the Skill root",
            user_root.display()
        )));
    }
    let dest = user_root.join(id);
    let existed = std::fs::symlink_metadata(&dest).is_ok();
    if !real_dir(&dest)? {
        return if existed {
            Err(SkillsError::RemoveFailed(format!(
                "{} is not a Skill installation directory",
                dest.display()
            )))
        } else {
            Ok(false)
        };
    }
    std::fs::remove_dir_all(&dest)
        .map_err(|error| SkillsError::RemoveFailed(format!("{}: {error}", dest.display())))?;
    Ok(true)
}

/// Whether `path` is a directory that is not a symbolic link; `false` when it
/// does not exist.
fn real_dir(path: &Path) -> Result<bool, SkillsError> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) => Ok(meta.is_dir() && !meta.file_type().is_symlink()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(unusable(path, error)),
    }
}

fn unusable(path: &Path, error: std::io::Error) -> SkillsError {
    SkillsError::InstallIo(format!("{}: {error}", path.display()))
}
