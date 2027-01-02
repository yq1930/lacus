//! The native commands the workspace page may call. Each answers only a
//! workspace window (the main one or a Session's) while it shows the local
//! service's origin.

use crate::{Desktop, window};
use std::{
    path::{Path, PathBuf},
    sync::{Arc, atomic::Ordering},
};
use tauri::{AppHandle, Manager, WebviewWindow};
use tauri_plugin_dialog::DialogExt;
use tauri_plugin_opener::OpenerExt;

/// Kinds macOS runs, installs or follows when opened; these are only shown in Finder.
const RUNNABLE: [&str; 20] = [
    "app",
    "action",
    "applescript",
    "command",
    "dmg",
    "fileloc",
    "inetloc",
    "jar",
    "jnlp",
    "mobileconfig",
    "mpkg",
    "pkg",
    "prefpane",
    "saver",
    "scpt",
    "scptd",
    "terminal",
    "tool",
    "webloc",
    "workflow",
];

pub(crate) fn in_local_workspace(app: &AppHandle, window: &WebviewWindow) -> Result<bool, String> {
    let url = window.url().map_err(|error| error.to_string())?;
    Ok(window::shows_workspace(window.label())
        && app.state::<Arc<Desktop>>().service.in_workspace(&url))
}

/// Whether `id` has the shape of a Session id, fit for a page path.
pub(crate) fn is_session_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || character == '-')
}

#[tauri::command]
pub fn workspace_boot_failed(app: AppHandle, window: WebviewWindow) -> Result<(), String> {
    if window.label() == window::MAIN && in_local_workspace(&app, &window)? {
        app.state::<Arc<Desktop>>()
            .service
            .workspace_boot_failed(&app);
    }
    Ok(())
}

/// Opens a Session in a window of its own; a second request brings it forward.
#[tauri::command]
pub fn open_session_window(
    app: AppHandle,
    window: WebviewWindow,
    session_id: String,
) -> Result<(), String> {
    if !in_local_workspace(&app, &window)? {
        return Err("Session windows open only from the local workspace".into());
    }
    if !is_session_id(&session_id) {
        return Err("Not a Session id".into());
    }
    let mut url = app
        .state::<Arc<Desktop>>()
        .service
        .workspace()
        .ok_or("The local service is not running")?;
    url.set_fragment(None);
    url.set_path(&format!("/chat/{session_id}"));
    url.set_query(Some("solo"));
    window::open_session(&app, &session_id, url).map_err(|error| error.to_string())
}

/// Notifies the user about `session_id` unless its own window is focused or
/// the operator is already looking at it; a background Session alerts while
/// another one is shown, and an unfocused window also gains a Dock badge.
#[tauri::command]
pub fn notify_attention(
    app: AppHandle,
    window: WebviewWindow,
    title: String,
    body: String,
    session_id: Option<String>,
    active_session: Option<bool>,
    sound: Option<bool>,
) -> Result<(), String> {
    if !in_local_workspace(&app, &window)? {
        return Err("Notifications are only available in the local workspace".into());
    }
    let session_id = session_id.filter(|id| is_session_id(id));
    if let Some(id) = session_id.as_deref()
        && let Some(own) = app.get_webview_window(&format!("{}{id}", window::SESSION_PREFIX))
        && own.is_focused().unwrap_or(false)
    {
        return Ok(());
    }
    let focused = window.is_focused().unwrap_or(false);
    if focused && active_session != Some(false) {
        return Ok(());
    }
    let app_focused = focused
        || app
            .webview_windows()
            .values()
            .any(|w| w.label() != crate::quick::LABEL && w.is_focused().unwrap_or(false));
    if !app_focused {
        let _ = window.request_user_attention(Some(tauri::UserAttentionType::Informational));
        let unread = app
            .state::<Arc<Desktop>>()
            .unread
            .fetch_add(1, Ordering::AcqRel)
            + 1;
        let _ = window.set_badge_count(Some(unread));
    }
    crate::notifications::send(&app, title, body, session_id, sound.unwrap_or(true))
}

/// Removes delivered macOS notifications for one Session.
#[tauri::command]
pub fn clear_session_notifications(
    app: AppHandle,
    window: WebviewWindow,
    session_id: String,
) -> Result<(), String> {
    if !in_local_workspace(&app, &window)? {
        return Err("Notifications are only available in the local workspace".into());
    }
    if !is_session_id(&session_id) {
        return Err("Not a Session id".into());
    }
    crate::notifications::clear_session(session_id);
    Ok(())
}

/// Clears the Dock badge once the window is in front.
pub fn clear_attention(app: &AppHandle) {
    if app.state::<Arc<Desktop>>().unread.swap(0, Ordering::AcqRel) > 0
        && let Some(window) = app.get_webview_window(window::MAIN)
    {
        let _ = window.set_badge_count(None);
    }
}

/// Closes the window (a Session's, or another) or hides the main window.
#[tauri::command]
pub fn close_window(app: AppHandle, window: WebviewWindow) -> Result<(), String> {
    let local = in_local_workspace(&app, &window)?;
    let remote = if local {
        false
    } else {
        let url = window.url().map_err(|error| error.to_string())?;
        app.state::<Arc<Desktop>>().ssh.allows(window.label(), &url)
    };
    if !local && !remote {
        return Err("Closing windows is only available in workspace windows".into());
    }
    if window.label() == window::MAIN {
        window::hide(&app);
        Ok(())
    } else {
        window.close().map_err(|error| error.to_string())
    }
}

/// The most a dropped file may weigh when the page reads it.
const DROPPED_READ_MAX_BYTES: u64 = 12 * 1024 * 1024;

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DroppedFilePayload {
    name: String,
    mime: String,
    base64: String,
}

/// Reads one file the user just dropped onto a workspace window, for a page
/// that cannot reach its path (an image attachment). Only paths recorded by
/// the drop handler within the last five minutes may be read.
#[tauri::command]
pub async fn read_dropped_file(
    app: AppHandle,
    window: WebviewWindow,
    path: String,
) -> Result<DroppedFilePayload, String> {
    use base64::Engine;
    if !in_local_workspace(&app, &window)? {
        return Err("Reading dropped files is only available in the local workspace".into());
    }
    let source = PathBuf::from(&path);
    {
        let desktop = app.state::<Arc<Desktop>>();
        let dropped = desktop.dropped_files.lock().unwrap();
        let Some(at) = dropped.get(&source) else {
            return Err("This file was not dropped into Lacus".into());
        };
        if at.elapsed() > crate::DROPPED_TTL {
            return Err("This dropped file has expired; drop it again".into());
        }
    }
    tauri::async_runtime::spawn_blocking(move || {
        use std::io::Read as _;
        let file = std::fs::File::open(&source)
            .map_err(|error| format!("Cannot read the dropped file: {error}"))?;
        let meta = file
            .metadata()
            .map_err(|error| format!("Cannot read the dropped file: {error}"))?;
        if meta.is_dir() {
            return Err("Dropped folders cannot be attached as files".into());
        }
        if !meta.is_file() {
            return Err("Only regular files can be attached".into());
        }
        if meta.len() > DROPPED_READ_MAX_BYTES {
            return Err("The dropped file is larger than 12 MiB".into());
        }
        let mut bytes = Vec::new();
        let mut limited = file.take(DROPPED_READ_MAX_BYTES + 1);
        limited
            .read_to_end(&mut bytes)
            .map_err(|error| format!("Cannot read the dropped file: {error}"))?;
        if bytes.len() as u64 > DROPPED_READ_MAX_BYTES {
            return Err("The dropped file is larger than 12 MiB".into());
        }
        let name = source
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.clone());
        let mime = mime_for(&source).to_owned();
        Ok(DroppedFilePayload {
            name,
            mime,
            base64: base64::engine::general_purpose::STANDARD.encode(bytes),
        })
    })
    .await
    .map_err(|error| format!("Cannot read the dropped file: {error}"))?
}

fn mime_for(path: &Path) -> &'static str {
    let extension = path
        .extension()
        .and_then(|extension| extension.to_str())
        .map(str::to_ascii_lowercase);
    match extension.as_deref() {
        Some("png") => "image/png",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("webp") => "image/webp",
        Some("gif") => "image/gif",
        Some("svg") => "image/svg+xml",
        Some("pdf") => "application/pdf",
        Some("docx") => "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        Some("xlsx") => "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        Some("pptx") => "application/vnd.openxmlformats-officedocument.presentationml.presentation",
        Some("docm") => "application/vnd.ms-word.document.macroEnabled.12",
        Some("xlsm") => "application/vnd.ms-excel.sheet.macroEnabled.12",
        Some("pptm") => "application/vnd.ms-powerpoint.presentation.macroEnabled.12",
        Some("csv") => "text/csv",
        Some("txt") => "text/plain",
        Some("md" | "markdown") => "text/markdown",
        Some("json") => "application/json",
        Some("html" | "htm") => "text/html",
        Some("css") => "text/css",
        Some("js" | "mjs") => "text/javascript",
        Some("ts" | "tsx") => "text/plain",
        Some("xml") => "application/xml",
        Some("yaml" | "yml") => "application/yaml",
        Some("zip") => "application/zip",
        _ => "application/octet-stream",
    }
}

/// The largest file the page may hand over to save.
const SAVE_MAX_BYTES: usize = 64 * 1024 * 1024;

/// Writes what the page hands over (`text`, or `base64` bytes) to a file the
/// user picks in the macOS save panel, named `name` to start with. Answers
/// where it went, or `None` when the user cancels.
#[tauri::command]
pub async fn save_file(
    app: AppHandle,
    window: WebviewWindow,
    name: String,
    text: Option<String>,
    base64: Option<String>,
) -> Result<Option<String>, String> {
    use base64::Engine;
    if !in_local_workspace(&app, &window)? {
        return Err("Saving files is only available in the local workspace".into());
    }
    let bytes = match (text, base64) {
        (Some(text), None) => text.into_bytes(),
        (None, Some(data)) => {
            if data.len() > SAVE_MAX_BYTES.div_ceil(3) * 4 {
                return Err("The file is too large to save".into());
            }
            tauri::async_runtime::spawn_blocking(move || {
                base64::engine::general_purpose::STANDARD
                    .decode(data)
                    .map_err(|error| error.to_string())
            })
            .await
            .map_err(|error| error.to_string())??
        }
        _ => return Err("Give the file as text or as base64".into()),
    };
    if bytes.len() > SAVE_MAX_BYTES {
        return Err("The file is too large to save".into());
    }
    // A name, not a path: the save panel picks the folder.
    let name: String = name
        .chars()
        .filter(|character| !matches!(character, '/' | '\\' | ':') && !character.is_control())
        .take(120)
        .collect();
    let mut dialog = app.dialog().file().set_parent(&window);
    if !name.trim().is_empty() {
        dialog = dialog.set_file_name(name.trim());
    }
    let (sender, receiver) = tokio::sync::oneshot::channel();
    dialog.save_file(move |path| {
        let _ = sender.send(path);
    });
    let Some(path) = receiver.await.map_err(|error| error.to_string())? else {
        return Ok(None);
    };
    let path = path.into_path().map_err(|error| error.to_string())?;
    let written = path.clone();
    tauri::async_runtime::spawn_blocking(move || std::fs::write(written, bytes))
        .await
        .map_err(|error| error.to_string())?
        .map_err(|error| error.to_string())?;
    path.into_os_string()
        .into_string()
        .map(Some)
        .map_err(|_| "The file path is not valid UTF-8".into())
}

/// The macOS folder picker, attached to the main window.
#[tauri::command]
pub async fn choose_workspace(
    app: AppHandle,
    window: WebviewWindow,
    initial_directory: Option<String>,
) -> Result<Option<String>, String> {
    if !in_local_workspace(&app, &window)? {
        return Err("The folder picker is only available in the local workspace".into());
    }
    let mut dialog = app.dialog().file().set_parent(&window);
    if let Some(path) = initial_directory.filter(|path| Path::new(path).is_absolute()) {
        dialog = dialog.set_directory(path);
    }
    let (sender, receiver) = tokio::sync::oneshot::channel();
    dialog.pick_folder(move |folder| {
        let _ = sender.send(folder);
    });
    receiver
        .await
        .map_err(|error| error.to_string())?
        .map(|folder| {
            let path = folder.into_path().map_err(|error| error.to_string())?;
            path.into_os_string()
                .into_string()
                .map_err(|_| "The folder path is not valid UTF-8".into())
        })
        .transpose()
}

/// Opens a path the workspace page links to with its default application,
/// or shows it in Finder: when `reveal` is set, for a folder or package, for
/// anything that could run, and when no application opens it. A `:line` or
/// `:line:column` suffix that is not part of the name is dropped.
#[tauri::command]
pub async fn open_workspace_path(
    app: AppHandle,
    window: WebviewWindow,
    path: String,
    reveal: bool,
) -> Result<(), String> {
    if !in_local_workspace(&app, &window)? {
        return Err("Opening files is only available in the local workspace".into());
    }
    let (target, resolved, openable) = tauri::async_runtime::spawn_blocking(move || {
        let target = existing(&path).ok_or_else(|| format!("{path} does not exist"))?;
        // What opens is the file the links end at: a link named like a document
        // must not open a target of a kind that runs, so the checks and the
        // open both use the resolved path.
        let resolved = std::fs::canonicalize(&target).map_err(|error| error.to_string())?;
        let openable = openable(&resolved);
        Ok::<_, String>((target, resolved, openable))
    })
    .await
    .map_err(|error| error.to_string())??;
    let opener = app.opener();
    if reveal || !openable {
        return opener
            .reveal_item_in_dir(&target)
            .map_err(|error| error.to_string());
    }
    opener
        .open_path(resolved.to_string_lossy(), None::<&str>)
        .or_else(|_| opener.reveal_item_in_dir(&target))
        .map_err(|error| error.to_string())
}

/// `path` when it exists, else `path` without a trailing `:line[:column]`.
fn existing(path: &str) -> Option<PathBuf> {
    let mut candidate = path;
    for _ in 0..3 {
        if Path::new(candidate).is_absolute() && Path::new(candidate).exists() {
            return Some(PathBuf::from(candidate));
        }
        let (head, number) = candidate.rsplit_once(':')?;
        if number.is_empty() || !number.bytes().all(|byte| byte.is_ascii_digit()) {
            return None;
        }
        candidate = head;
    }
    None
}

/// Whether `path` has an extension macOS runs, installs or follows when opened.
pub(crate) fn is_runnable(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| RUNNABLE.contains(&extension.to_ascii_lowercase().as_str()))
}

/// A regular file that is not executable and not of a kind that runs.
pub(crate) fn openable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    meta.is_file() && meta.permissions().mode() & 0o111 == 0 && !is_runnable(path)
}
