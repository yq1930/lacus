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
use tauri_plugin_notification::NotificationExt;
use tauri_plugin_opener::OpenerExt;

/// Kinds macOS runs, installs or follows when opened; these are only shown in Finder.
const RUNNABLE: [&str; 17] = [
    "app",
    "action",
    "applescript",
    "command",
    "dmg",
    "fileloc",
    "inetloc",
    "jar",
    "mpkg",
    "pkg",
    "prefpane",
    "saver",
    "scpt",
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

/// Notifies the user when the window is not in front, and counts the
/// request on the Dock badge until the window is in front again.
#[tauri::command]
pub fn notify_attention(
    app: AppHandle,
    window: WebviewWindow,
    title: String,
    body: String,
) -> Result<(), String> {
    if !in_local_workspace(&app, &window)? {
        return Err("Notifications are only available in the local workspace".into());
    }
    if window.is_focused().unwrap_or(false) {
        return Ok(());
    }
    let _ = window.request_user_attention(Some(tauri::UserAttentionType::Informational));
    let unread = app
        .state::<Arc<Desktop>>()
        .unread
        .fetch_add(1, Ordering::AcqRel)
        + 1;
    let _ = window.set_badge_count(Some(unread));
    app.notification()
        .builder()
        .title(title)
        .body(body)
        .show()
        .map_err(|error| error.to_string())
}

/// Clears the Dock badge once the window is in front.
pub fn clear_attention(app: &AppHandle) {
    if app.state::<Arc<Desktop>>().unread.swap(0, Ordering::AcqRel) > 0
        && let Some(window) = app.get_webview_window(window::MAIN)
    {
        let _ = window.set_badge_count(None);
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
        (None, Some(data)) => base64::engine::general_purpose::STANDARD
            .decode(data)
            .map_err(|error| error.to_string())?,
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
pub fn open_workspace_path(
    app: AppHandle,
    window: WebviewWindow,
    path: String,
    reveal: bool,
) -> Result<(), String> {
    if !in_local_workspace(&app, &window)? {
        return Err("Opening files is only available in the local workspace".into());
    }
    let target = existing(&path).ok_or_else(|| format!("{path} does not exist"))?;
    // What opens is the file the links end at: a link named like a document
    // must not open a target of a kind that runs, so the checks and the
    // open both use the resolved path.
    let resolved = std::fs::canonicalize(&target).map_err(|error| error.to_string())?;
    let opener = app.opener();
    if reveal || !openable(&resolved) {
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

/// A regular file that is not executable and not of a kind that runs.
fn openable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    let runnable = path
        .extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| RUNNABLE.contains(&extension.to_ascii_lowercase().as_str()));
    meta.is_file() && meta.permissions().mode() & 0o111 == 0 && !runnable
}
