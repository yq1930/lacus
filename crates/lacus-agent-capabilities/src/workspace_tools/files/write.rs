//! `write` (TS `write.ts`) and staged replacement shared with `edit`.

use super::super::file_reads::{
    Bom, EncodingSource, FileReads, FileStat, ReadWindow, TextEncoding, TextFileBinding,
    WriteBinding,
};
use super::codec;
use super::edit::{EDIT_TARGET_MAX_BYTES, to_lf, unified_diff};
use super::read::READ_INLINE_MAX_CHARS;
use super::{
    Before, Cancelled, FileTools, NotRegular, blocking, cancelled, failed, field, hex,
    invalid_input, js_len, not_regular, open_options, open_regular, record_published, resolve_path,
    revision, stream_revision, wrote,
};
use crate::host::HostError;
use lacus_agent_types::{JsonObject, ToolEffect, ToolResult};
use serde_json::{Value, json};
use std::{
    io::{ErrorKind, Read, Write},
    path::Path,
};
use tokio_util::sync::CancellationToken;

/// A larger replaced file gets no display diff.
const WRITE_DIFF_MAX_BYTES: usize = 256 * 1024;
/// Read size per cancellation check when staging the replaced content.
const READ_CHUNK_BYTES: usize = 64 * 1024;

pub(super) fn definition() -> Value {
    json!({
        "name": "write",
        "description": "Write content to a file. Creates the file if it does not exist, or overwrites the entire content if it does.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "path": { "type": "string", "description": "File path to write." },
                "content": { "type": "string", "description": "Text content to write." },
            },
            "required": ["path", "content"],
        },
        "source": "builtin",
        "risk": "write_filesystem",
        "fileChanges": {
            "preExecutePaths": { "selector": "path" },
            "postExecutePaths": "path",
        },
    })
}

pub(super) async fn run(
    tools: &FileTools,
    call_id: &str,
    input: &JsonObject,
    reads: &FileReads,
    cancel: CancellationToken,
) -> Result<ToolResult, HostError> {
    let Some(Value::String(display)) =
        field(input, "path").filter(|path| path.as_str() != Some(""))
    else {
        return Ok(invalid_input("write requires a non-empty string path."));
    };
    let Some(Value::String(content)) = field(input, "content") else {
        return Ok(invalid_input("write requires a string content."));
    };
    let established = reads.established();
    let (cwd, home, requested) = (tools.cwd.clone(), tools.home.clone(), display.clone());
    let path = match blocking(move || resolve_path(&cwd, &home, &requested)).await? {
        Ok(path) => path,
        Err(message) => return Ok(invalid_input(message)),
    };
    let _lock = tools.locks.lock(&path, &cancel).await?;
    reads.hydrate(&tools.cwd, &tools.home).await?;
    let binding = reads.write_binding(&path).await?;
    let (display, content, target, stop) = (
        display.clone(),
        content.clone(),
        path.clone(),
        cancel.clone(),
    );
    let (_lock, prepared) = blocking(move || {
        let prepared = prepare(&target, &display, &content, binding, &stop);
        (_lock, prepared)
    })
    .await?;
    let mut prepared = match prepared.map_err(|Cancelled| cancelled())? {
        Ok(prepared) => prepared,
        Err(result) => return Ok(result),
    };
    let replaced = prepared.replaced.take();
    let before = match tools.keep(&prepared.display, replaced, &cancel).await? {
        Ok(before) => before,
        Err(result) => return Ok(result),
    };
    let target = path.clone();
    #[cfg(test)]
    let hook = tools.before_commit.clone();
    let (_lock, written) = blocking(move || {
        let written = publish(
            &target,
            prepared,
            &before,
            &cancel,
            #[cfg(test)]
            hook,
        );
        (_lock, written)
    })
    .await?;
    let (result, binding) = written.map_err(|Cancelled| cancelled())?;
    if let Some(Published {
        binding,
        total_lines,
        text_chars,
        stat,
    }) = binding
    {
        let raw_revision = binding.raw_revision;
        let encoding = binding.encoding.clone();
        reads.set(path.clone(), binding, established);
        if text_chars <= READ_INLINE_MAX_CHARS {
            reads.record_window(
                &path,
                &raw_revision,
                ReadWindow {
                    offset: 1,
                    limit: total_lines,
                    encoding,
                    established,
                    exact_line_numbers: false,
                    source_calls: vec![call_id.to_owned()],
                },
            );
        }
        if let Some(stat) = stat {
            reads.record_stat(&path, &raw_revision, stat, total_lines);
        }
    }
    Ok(result)
}

/// A `write` whose checks passed, ready to publish.
struct Prepared {
    display: String,
    original: Option<std::fs::File>,
    /// The bytes the publish replaces; `None` for a new file.
    replaced: Option<Vec<u8>>,
    /// Display-only hunks against the replaced text, as `edit` reports them;
    /// `None` for a new file, an unchanged or undecodable one, or one over
    /// `WRITE_DIFF_MAX_BYTES`.
    diff: Option<String>,
    binding: TextFileBinding,
    text: String,
    bytes: Vec<u8>,
}

struct Published {
    binding: TextFileBinding,
    total_lines: u64,
    text_chars: usize,
    stat: Option<FileStat>,
}

fn prepare(
    path: &Path,
    display: &str,
    content: &str,
    binding: WriteBinding,
    cancel: &CancellationToken,
) -> Result<Result<Prepared, ToolResult>, Cancelled> {
    let done = |result| Ok(Err(result));
    Cancelled::check(cancel)?;
    let exists = match std::fs::metadata(path) {
        Ok(metadata) if metadata.is_dir() => {
            return done(failed(
                format!("Cannot write to directory: {display}"),
                json!({ "code": "is_directory" }),
            ));
        }
        Ok(_) => true,
        Err(error) if error.kind() == ErrorKind::NotFound => false,
        Err(error) => {
            return done(failed(
                format!("Failed to stat file: {error}"),
                json!({ "code": "stat_error" }),
            ));
        }
    };
    Cancelled::check(cancel)?;
    let original = if exists {
        match open_regular(path) {
            Ok(Ok(file)) => Some(file),
            Ok(Err(NotRegular)) => return done(not_regular(display)),
            Err(error) => return done(write_failure(&error, display, false)),
        }
    } else {
        None
    };
    let (binding, text, replaced) = if exists {
        let binding = match binding {
            WriteBinding::None => {
                return done(failed(
                    format!(
                        "Read the existing file before overwriting it so its encoding and line endings can be preserved. Call the `read` tool on `{display}` first (`grep`/`glob`/`exec` do not establish a file binding)."
                    ),
                    json!({ "code": "text_binding_required" }),
                ));
            }
            WriteBinding::Compacted => {
                return done(failed(
                    "What you last read or wrote of this file was compacted out of the context. Read the file again (a part is enough) or use edit.",
                    json!({ "code": "text_binding_required" }),
                ));
            }
            WriteBinding::Text(binding) => binding,
        };
        let replaced = match current_bytes(path, &binding.raw_revision, display, cancel)? {
            Ok(bytes) => bytes,
            Err(conflict) => return done(conflict),
        };
        Cancelled::check(cancel)?;
        let text = codec::normalize_eol(content, binding.eol);
        (binding, text, Some(replaced))
    } else {
        let binding = TextFileBinding {
            raw_revision: [0; 32],
            encoding: TextEncoding::Utf8,
            encoding_source: EncodingSource::Utf8Policy,
            bom: Bom::None,
            eol: codec::detect_eol(content),
        };
        (binding, content.to_owned(), None)
    };
    let bytes = match codec::encode_text(&text, &binding) {
        Ok(bytes) => bytes,
        Err(error) => return done(error.into_result()),
    };
    let diff = replaced
        .as_deref()
        .filter(|replaced| {
            replaced.len() <= WRITE_DIFF_MAX_BYTES && text.len() <= WRITE_DIFF_MAX_BYTES
        })
        .and_then(|replaced| codec::decode_text(replaced, &binding).ok())
        .map(|old| unified_diff(&to_lf(&old), &to_lf(&text)))
        .filter(|diff| !diff.is_empty());
    Ok(Ok(Prepared {
        display: display.to_owned(),
        original,
        replaced,
        diff,
        binding,
        text,
        bytes,
    }))
}

fn publish(
    path: &Path,
    prepared: Prepared,
    before: &Before,
    cancel: &CancellationToken,
    #[cfg(test)] hook: Option<super::CommitHook>,
) -> Result<(ToolResult, Option<Published>), Cancelled> {
    let Prepared {
        display,
        original,
        diff,
        binding,
        text,
        bytes,
        ..
    } = prepared;
    let done = |result| Ok((result, None));
    Cancelled::check(cancel)?;
    if let Some(parent) = path.parent()
        && let Err(error) = std::fs::create_dir_all(parent)
    {
        return done(failed(
            format!("Failed to create parent directory: {error}"),
            json!({ "code": "mkdir_error" }),
        ));
    }
    Cancelled::check(cancel)?;
    let raw_revision = revision(&bytes);
    let written = write_target(
        path,
        &bytes,
        &display,
        original.as_ref(),
        &binding.raw_revision,
        cancel,
        #[cfg(test)]
        hook,
    )?;
    if let Err(mut result) = written {
        record_published(&mut result, before, &raw_revision);
        return done(result);
    }
    let binding = TextFileBinding {
        raw_revision,
        eol: codec::detect_eol(&text),
        ..binding
    };
    let total_lines = written_lines(&text);
    let text_chars = js_len(&text);
    let mut structured = json!({
        "path": display,
        "created": original.is_none(),
        "bytesWritten": bytes.len(),
        "revision": hex(&raw_revision),
        "encoding": codec::encoding_json(&binding.encoding),
        "encodingSource": codec::source_str(binding.encoding_source),
        "bom": codec::bom_str(binding.bom),
        "eol": codec::eol_str(binding.eol),
        "lines": total_lines,
        "textChars": text_chars,
    });
    if let Some(diff) = diff {
        structured["diff"] = json!(diff);
    }
    let effect_path = path.to_string_lossy();
    let result = wrote(format!("Wrote {display}"), structured, &effect_path, before);
    let stat = std::fs::metadata(path)
        .ok()
        .and_then(|metadata| FileStat::from_metadata(&metadata));
    Ok((
        result,
        Some(Published {
            binding,
            total_lines,
            text_chars,
            stat,
        }),
    ))
}

/// The line count `read` reports for the written text.
pub(super) fn written_lines(text: &str) -> u64 {
    if text.is_empty() {
        return 0;
    }
    let newlines = text.matches('\n').count() as u64;
    if text.ends_with('\n') {
        newlines
    } else {
        newlines + 1
    }
}

/// Fails closed: anything but the recorded bytes is a conflict. The file is
/// hashed as it is read, so checking a large target holds no bytes.
fn revision_conflict(
    path: &Path,
    expected: &[u8; 32],
    display: &str,
    cancel: &CancellationToken,
) -> Result<Option<ToolResult>, Cancelled> {
    let modified = || {
        failed(
            "File was modified after it was last read. Use the read tool again before writing.",
            json!({ "code": "file_modified_since_read" }),
        )
    };
    let file = match open_regular(path) {
        Ok(Ok(file)) => file,
        Ok(Err(NotRegular)) => return Ok(Some(not_regular(display))),
        Err(error) if error.kind() == ErrorKind::PermissionDenied => {
            return Ok(Some(permission_denied(display)));
        }
        Err(_) => return Ok(Some(modified())),
    };
    match stream_revision(file, cancel) {
        Ok(Some(actual)) if actual == *expected => Ok(None),
        Ok(Some(_)) => Ok(Some(modified())),
        Ok(None) => Err(Cancelled),
        Err(error) if error.kind() == ErrorKind::PermissionDenied => {
            Ok(Some(permission_denied(display)))
        }
        Err(_) => Ok(Some(modified())),
    }
}

/// The file's bytes when they are the recorded ones; anything else is a
/// conflict. The read is bounded by `EDIT_TARGET_MAX_BYTES` and checks
/// cancellation between chunks.
fn current_bytes(
    path: &Path,
    expected: &[u8; 32],
    display: &str,
    cancel: &CancellationToken,
) -> Result<Result<Vec<u8>, ToolResult>, Cancelled> {
    let modified = || {
        failed(
            "File was modified after it was last read. Use the read tool again before writing.",
            json!({ "code": "file_modified_since_read" }),
        )
    };
    let file = match open_regular(path) {
        Ok(Ok(file)) => file,
        Ok(Err(NotRegular)) => return Ok(Err(not_regular(display))),
        Err(error) if error.kind() == ErrorKind::PermissionDenied => {
            return Ok(Err(permission_denied(display)));
        }
        Err(_) => return Ok(Err(modified())),
    };
    let size = file.metadata().map(|metadata| metadata.len()).unwrap_or(0);
    if size > EDIT_TARGET_MAX_BYTES {
        return Ok(Err(target_too_large(size)));
    }
    let mut bytes = Vec::new();
    let mut limited = file.take(EDIT_TARGET_MAX_BYTES + 1);
    let mut chunk = vec![0u8; READ_CHUNK_BYTES];
    loop {
        if cancel.is_cancelled() {
            return Err(Cancelled);
        }
        match limited.read(&mut chunk) {
            Ok(0) => break,
            Ok(count) => bytes.extend_from_slice(&chunk[..count]),
            Err(error) if error.kind() == ErrorKind::Interrupted => {}
            Err(error) if error.kind() == ErrorKind::PermissionDenied => {
                return Ok(Err(permission_denied(display)));
            }
            Err(_) => return Ok(Err(modified())),
        }
    }
    if bytes.len() as u64 > EDIT_TARGET_MAX_BYTES {
        return Ok(Err(target_too_large(bytes.len() as u64)));
    }
    if revision(&bytes) != *expected {
        return Ok(Err(modified()));
    }
    Ok(Ok(bytes))
}

fn permission_denied(display: &str) -> ToolResult {
    failed(
        format!("Permission denied: {display}"),
        json!({ "code": "permission_denied" }),
    )
}

fn target_too_large(size: u64) -> ToolResult {
    failed(
        format!(
            "write target file too large: file is {size} bytes, limit is {EDIT_TARGET_MAX_BYTES} bytes."
        ),
        json!({ "code": "write_target_file_too_large", "bytes": size, "limit": EDIT_TARGET_MAX_BYTES }),
    )
}

/// Stages complete bytes before touching the destination. Verification is not
/// portable CAS: uncoordinated path/parent renames or metadata changes can still
/// race the final syscall. Windows installs the owned handle, not a temp name.
///
/// Cancellation is checked before the publish. After the publish the function
/// must not return `Cancelled`: the destination may already have changed.
pub(super) fn write_target(
    path: &Path,
    bytes: &[u8],
    display: &str,
    original: Option<&std::fs::File>,
    expected: &[u8; 32],
    cancel: &CancellationToken,
    #[cfg(test)] hook: Option<super::CommitHook>,
) -> Result<Result<(), ToolResult>, Cancelled> {
    if let Some(original) = original {
        let mut options = open_options();
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::custom_flags(
            &mut options,
            libc::O_NOFOLLOW | libc::O_NONBLOCK,
        );
        let writable = match options.write(true).open(path) {
            Ok(file) => file,
            Err(error) => return Ok(Err(write_failure(&error, display, false))),
        };
        if !same_identity(original, &writable).unwrap_or(false) {
            return Ok(Err(failed(
                "File was replaced during preparation. Read it again.",
                json!({"code": "file_modified_since_read"}),
            )));
        }
    }
    let metadata_before = match original.map(metadata_revision).transpose() {
        Ok(value) => value,
        Err(error) => return Ok(Err(write_failure(&error, display, false))),
    };
    #[cfg(windows)]
    if original.is_some_and(|file| file.metadata().is_ok_and(|m| m.permissions().readonly())) {
        return Ok(Err(write_failure(
            &ErrorKind::PermissionDenied.into(),
            display,
            false,
        )));
    }
    #[cfg(windows)]
    let parent = match crate::file_storage::windows::open_root(path.parent().unwrap()) {
        Ok(parent) => parent,
        Err(error) => {
            return Ok(Err(write_failure(
                &std::io::Error::other(error),
                display,
                false,
            )));
        }
    };
    struct Temporary(std::path::PathBuf, std::fs::File);
    impl Drop for Temporary {
        fn drop(&mut self) {
            if owned_temporary(&self.0, &self.1) {
                #[cfg(windows)]
                if let Ok(metadata) = self.1.metadata() {
                    let mut permissions = metadata.permissions();
                    permissions.set_readonly(false);
                    let _ = self.1.set_permissions(permissions);
                }
                let _ = std::fs::remove_file(&self.0);
            }
        }
    }
    let staged = path.with_file_name(format!(".lacus-write-{}", uuid::Uuid::new_v4()));
    let mut options = open_options();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    #[cfg(unix)]
    let file = options.open(&staged);
    #[cfg(windows)]
    let file = crate::file_storage::windows::create_temp(
        &parent,
        &staged.file_name().unwrap().to_owned(),
        &parent,
        &path.file_name().unwrap().to_owned(),
        None,
    );
    let file = match file {
        Ok(file) => file,
        Err(error) => return Ok(Err(write_failure(&error, display, false))),
    };
    let mut temporary = Temporary(staged, file);
    let prepare = (|| -> std::io::Result<()> {
        temporary.1.write_all(bytes)?;
        if let Some(original) = original {
            #[cfg(unix)]
            {
                use std::os::{fd::AsRawFd, unix::fs::MetadataExt};
                let metadata = original.metadata()?;
                let staged = temporary.1.metadata()?;
                if (metadata.uid(), metadata.gid()) != (staged.uid(), staged.gid())
                    && unsafe {
                        libc::fchown(temporary.1.as_raw_fd(), metadata.uid(), metadata.gid())
                    } != 0
                {
                    return Err(std::io::Error::last_os_error());
                }
            }
            temporary
                .1
                .set_permissions(original.metadata()?.permissions())?;
            preserve_metadata(original, &temporary.1)?;
        } else {
            // A new file takes the mode a direct creation would give it, not
            // the private mode it was staged with.
            #[cfg(unix)]
            if let Some(mode) = super::new_file_mode() {
                use std::os::unix::fs::PermissionsExt;
                temporary
                    .1
                    .set_permissions(std::fs::Permissions::from_mode(mode))?;
            }
        }
        temporary.1.sync_all()
    })();
    if let Err(error) = prepare {
        return Ok(Err(write_failure(&error, display, false)));
    }
    #[cfg(test)]
    if let Some(hook) = hook {
        hook(path);
    }
    Cancelled::check(cancel)?;
    if let Some(original) = original {
        if let Some(conflict) = revision_conflict(path, expected, display, cancel)? {
            return Ok(Err(conflict));
        }
        let same = open_regular(path)
            .and_then(|current| match current {
                Ok(current) => same_identity(original, &current),
                Err(_) => Ok(false),
            })
            .unwrap_or(false)
            && metadata_revision(original).ok().as_ref() == metadata_before.as_ref()
            && std::fs::symlink_metadata(path)
                .is_ok_and(|metadata| metadata.is_file() && !metadata.is_symlink())
            && original
                .metadata()
                .and_then(|metadata| {
                    temporary
                        .1
                        .metadata()
                        .map(|staged| metadata.permissions() == staged.permissions())
                })
                .unwrap_or(false);
        if !same {
            return Ok(Err(failed(
                "File was replaced during preparation. Read it again.",
                json!({"code": "file_modified_since_read"}),
            )));
        }
        #[cfg(windows)]
        if metadata_revision(&temporary.1).ok().as_ref() != metadata_before.as_ref() {
            return Ok(Err(failed(
                "Cannot preserve the file's owner, group or access control during replacement.",
                json!({"code": "write_error"}),
            )));
        }
    }
    Cancelled::check(cancel)?;
    if !owned_temporary(&temporary.0, &temporary.1) {
        return Ok(Err(failed(
            "Staged file was replaced during preparation.",
            json!({"code": "write_error"}),
        )));
    }
    let committed = if original.is_some() {
        #[cfg(unix)]
        let result = std::fs::rename(&temporary.0, path);
        #[cfg(windows)]
        let result = crate::file_storage::windows::replace(
            &temporary.1,
            &parent,
            &temporary.0.file_name().unwrap().to_owned(),
            &parent,
            &path.file_name().unwrap().to_owned(),
        );
        result
    } else {
        match std::fs::hard_link(&temporary.0, path) {
            Ok(()) => Ok(()),
            Err(error) if is_hard_link_unsupported(&error) => {
                // Filesystems such as exFAT, FAT32, SMB/CIFS, FUSE, and cloud
                // sync mounts reject `hard_link`; fall back to atomic O_CREAT|O_EXCL
                // (`create_new(true)`) so creating a new file still never overwrites
                // a concurrent target.
                let mut direct = open_options();
                direct.write(true).create_new(true);
                #[cfg(unix)]
                if let Some(mode) = super::new_file_mode() {
                    std::os::unix::fs::OpenOptionsExt::mode(&mut direct, mode);
                }
                direct.open(path).and_then(|mut created| {
                    if let Err(err) = created.write_all(bytes).and_then(|()| created.sync_all()) {
                        drop(created);
                        let _ = std::fs::remove_file(path);
                        return Err(err);
                    }
                    Ok(())
                })
            }
            Err(error) => Err(error),
        }
    };
    if let Err(error) = committed {
        return Ok(Err(
            if original.is_none() && error.kind() == ErrorKind::AlreadyExists {
                failed(
                    "Read the existing file before overwriting it.",
                    json!({"code": "text_binding_required"}),
                )
            } else {
                write_failure(&error, display, false)
            },
        ));
    }
    drop(temporary);
    #[cfg(unix)]
    if let Err(error) = std::fs::File::open(path.parent().expect("resolved target has parent"))
        .and_then(|parent| parent.sync_all())
    {
        return Ok(Err(write_failure_at(&error, display, Some(path))));
    }
    Ok(Ok(()))
}

fn is_hard_link_unsupported(error: &std::io::Error) -> bool {
    if error.kind() == ErrorKind::Unsupported {
        return true;
    }
    #[cfg(unix)]
    if let Some(raw) = error.raw_os_error() {
        return matches!(
            raw,
            libc::EOPNOTSUPP | libc::ENOTSUP | libc::EXDEV | libc::EMLINK | libc::EPERM
        );
    }
    false
}

#[cfg(unix)]
fn metadata_revision(file: &std::fs::File) -> std::io::Result<Vec<u8>> {
    use std::os::unix::fs::MetadataExt;
    let m = file.metadata()?;
    Ok(format!(
        "{}:{}:{}:{}:{}",
        m.ctime(),
        m.ctime_nsec(),
        m.uid(),
        m.gid(),
        m.mode()
    )
    .into_bytes())
}

#[cfg(windows)]
fn metadata_revision(file: &std::fs::File) -> std::io::Result<Vec<u8>> {
    crate::file_storage::windows::workspace_security_revision(file)
}

// The BSD flags Apple's copyfile does not copy (`COPYFILE_OMIT_FLAGS` in
// copyfile_private.h): `UF_TRACKED`, `UF_DATAVAULT`, `SF_RESTRICTED` and
// `SF_NOUNLINK`. They need entitlements or block unlinking.
#[cfg(target_os = "macos")]
const COPYFILE_OMIT_FLAGS: u32 = 0x0000_0040 | 0x0000_0080 | 0x0008_0000 | 0x0010_0000;

fn preserve_metadata(source: &std::fs::File, target: &std::fs::File) -> std::io::Result<()> {
    #[cfg(target_os = "macos")]
    {
        use std::os::fd::AsRawFd;
        use std::os::macos::fs::MetadataExt;
        // Only the ACL and extended attributes: the caller copies owner, group
        // and mode, and the staged file keeps the time of its own write. Copying
        // the stat data would restore the old times, and setting them afterwards
        // fails under an ACL that allows writes but denies writeattr.
        if unsafe {
            libc::fcopyfile(
                source.as_raw_fd(),
                target.as_raw_fd(),
                std::ptr::null_mut(),
                libc::COPYFILE_ACL | libc::COPYFILE_XATTR,
            )
        } != 0
        {
            return Err(std::io::Error::last_os_error());
        }
        // Flags go last: `uchg` and `uappnd` block later metadata changes. A
        // refused `fchflags` stays ignored, as it was in the metadata copy.
        let flags = source.metadata()?.st_flags() & !COPYFILE_OMIT_FLAGS;
        if flags != 0 {
            let _ = unsafe { libc::fchflags(target.as_raw_fd(), flags) };
        }
    }
    #[cfg(target_os = "linux")]
    {
        use std::os::fd::AsRawFd;
        let is_privileged_xattr = |name: &[u8]| {
            name.starts_with(b"security.")
                || name.starts_with(b"trusted.")
                || name.starts_with(b"system.")
        };
        let is_ignorable_privileged_err = |name: &[u8], err: &std::io::Error| {
            is_privileged_xattr(name)
                && matches!(
                    err.raw_os_error(),
                    Some(libc::EPERM)
                        | Some(libc::EACCES)
                        | Some(libc::ENOTSUP)
                        | Some(libc::EOPNOTSUPP)
                )
        };
        let read = |file: &std::fs::File| -> std::io::Result<std::collections::BTreeMap<Vec<u8>, Vec<u8>>> {
            let fd = file.as_raw_fd();
            let size = unsafe { libc::flistxattr(fd, std::ptr::null_mut(), 0) };
            if size < 0 {
                let err = std::io::Error::last_os_error();
                if matches!(
                    err.raw_os_error(),
                    Some(libc::ENOTSUP) | Some(libc::EOPNOTSUPP)
                ) {
                    return Ok(std::collections::BTreeMap::new());
                }
                return Err(err);
            }
            let mut names = vec![0u8; (size as usize).max(1)];
            let size = unsafe { libc::flistxattr(fd, names.as_mut_ptr().cast(), names.len()) };
            if size < 0 {
                return Err(std::io::Error::last_os_error());
            }
            let mut attributes = std::collections::BTreeMap::new();
            for name in names[..size as usize].split_inclusive(|b| *b == 0) {
                let size = unsafe { libc::fgetxattr(fd, name.as_ptr().cast(), std::ptr::null_mut(), 0) };
                if size < 0 {
                    let err = std::io::Error::last_os_error();
                    if is_ignorable_privileged_err(name, &err) {
                        continue;
                    }
                    return Err(err);
                }
                let mut value = vec![0u8; (size as usize).max(1)];
                let size = unsafe { libc::fgetxattr(fd, name.as_ptr().cast(), value.as_mut_ptr().cast(), value.len()) };
                if size < 0 {
                    let err = std::io::Error::last_os_error();
                    if is_ignorable_privileged_err(name, &err) {
                        continue;
                    }
                    return Err(err);
                }
                value.truncate(size as usize);
                attributes.insert(name.to_vec(), value);
            }
            Ok(attributes)
        };
        let (wanted, inherited) = (read(source)?, read(target)?);
        for name in inherited.keys().filter(|name| !wanted.contains_key(*name)) {
            if unsafe { libc::fremovexattr(target.as_raw_fd(), name.as_ptr().cast()) } != 0 {
                let err = std::io::Error::last_os_error();
                if is_ignorable_privileged_err(name, &err) {
                    continue;
                }
                return Err(err);
            }
        }
        for (name, value) in wanted {
            if inherited.get(&name) == Some(&value) {
                continue;
            }
            if unsafe {
                libc::fsetxattr(
                    target.as_raw_fd(),
                    name.as_ptr().cast(),
                    value.as_ptr().cast(),
                    value.len(),
                    0,
                )
            } != 0
            {
                let err = std::io::Error::last_os_error();
                if is_ignorable_privileged_err(&name, &err) {
                    continue;
                }
                return Err(err);
            }
        }
    }
    #[cfg(windows)]
    let _ = (source, target);
    #[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
    return Err(std::io::ErrorKind::Unsupported.into());
    Ok(())
}

fn same_identity(a: &std::fs::File, b: &std::fs::File) -> std::io::Result<bool> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let (a, b) = (a.metadata()?, b.metadata()?);
        Ok(a.dev() == b.dev() && a.ino() == b.ino())
    }
    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Storage::FileSystem::{
            BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle,
        };
        let info = |file: &std::fs::File| -> std::io::Result<BY_HANDLE_FILE_INFORMATION> {
            let mut info = unsafe { std::mem::zeroed() };
            if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(info)
        };
        let (a, b) = (info(a)?, info(b)?);
        Ok(a.dwVolumeSerialNumber == b.dwVolumeSerialNumber
            && a.nFileIndexHigh == b.nFileIndexHigh
            && a.nFileIndexLow == b.nFileIndexLow)
    }
}

fn owned_temporary(path: &Path, owned: &std::fs::File) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        match (owned.metadata(), std::fs::symlink_metadata(path)) {
            (Ok(a), Ok(b)) => a.dev() == b.dev() && a.ino() == b.ino(),
            _ => false,
        }
    }
    #[cfg(windows)]
    {
        open_regular(path)
            .ok()
            .and_then(Result::ok)
            .is_some_and(|current| same_identity(owned, &current).unwrap_or(false))
    }
}

fn write_failure(error: &std::io::Error, display: &str, may_have_modified: bool) -> ToolResult {
    write_failure_at(
        error,
        display,
        may_have_modified.then_some(Path::new(display)),
    )
}

fn write_failure_at(
    error: &std::io::Error,
    display: &str,
    modified_path: Option<&Path>,
) -> ToolResult {
    let may_have_modified = modified_path.is_some();
    let warning = if may_have_modified {
        "\nThe file may have been partially written. Read it before retrying."
    } else {
        ""
    };
    let (code, message) = if is_locked(error) {
        (
            "file_locked",
            format!(
                "File is locked by another process: {display}. Close the process that is using it and retry.{warning}"
            ),
        )
    } else if error.kind() == ErrorKind::PermissionDenied {
        (
            "permission_denied",
            format!("Permission denied: {display}{warning}"),
        )
    } else if error.kind() == ErrorKind::StorageFull {
        (
            "no_space_left",
            format!("No space left on device: {display}.{warning}"),
        )
    } else {
        (
            "write_error",
            format!("Failed to write file: {error}.{warning}"),
        )
    };
    let mut structured = json!({ "code": code });
    if may_have_modified {
        structured["mayHaveModified"] = json!(true);
    }
    let mut result = failed(message, structured);
    if let Some(effect_path) = modified_path {
        result.effects = Some(vec![ToolEffect::FileWritten {
            path: effect_path.to_string_lossy().into_owned(),
        }]);
    }
    result
}

/// Windows sharing violation, which Node reports as `EBUSY`.
const ERROR_SHARING_VIOLATION: i32 = 32;
/// Windows lock violation, which Node reports as `EBUSY`.
const ERROR_LOCK_VIOLATION: i32 = 33;

fn is_locked(error: &std::io::Error) -> bool {
    error.kind() == ErrorKind::ResourceBusy
        || (cfg!(windows)
            && matches!(
                error.raw_os_error(),
                Some(ERROR_SHARING_VIOLATION | ERROR_LOCK_VIOLATION)
            ))
}
