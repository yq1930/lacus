//! The main window: where it may navigate, the size and zoom it reopens with,
//! and how closing hides it. Session windows show one Session each, on the
//! same origin and WebKit store, so they share the main window's sign-in.

use crate::{Desktop, Result};
use std::{
    io::Write,
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};
use tauri::{AppHandle, Manager, Url, WebviewUrl, WebviewWindow, WebviewWindowBuilder};
use tauri_plugin_opener::OpenerExt;

pub const MAIN: &str = "main";
/// The label prefix of a Session window; the Session id follows it.
pub const SESSION_PREFIX: &str = "session-";
/// The page the window shows until the local service answers.
pub const BOOT_URL: &str = "tauri://localhost/index.html";
const STATE_FILE: &str = "desktop-state.json";
const DEFAULT_SIZE: (f64, f64) = (1320.0, 880.0);
const MIN_SIZE: (f64, f64) = (840.0, 600.0);
const SESSION_SIZE: (f64, f64) = (960.0, 760.0);
const SESSION_MIN_SIZE: (f64, f64) = (560.0, 480.0);
/// Where the window controls sit: centred on the page's 48px top bars, in the room the
/// sidebar's top row leaves them.
const TRAFFIC_LIGHTS: (f64, f64) = (18.0, 26.0);
/// Zoom is a step count; each step scales the page by `ZOOM_STEP`.
const ZOOM_LEVELS: std::ops::RangeInclusive<i32> = -3..=5;
const ZOOM_STEP: f64 = 1.1;

/// What the window reopens with, kept in the Desktop home.
#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct WindowState {
    /// The size of the window when it is not maximized, in points; a
    /// maximized window keeps the size it returns to.
    pub width: f64,
    pub height: f64,
    pub maximized: bool,
    pub zoom: i32,
}

impl Default for WindowState {
    fn default() -> Self {
        Self {
            width: DEFAULT_SIZE.0,
            height: DEFAULT_SIZE.1,
            maximized: false,
            zoom: 0,
        }
    }
}

impl WindowState {
    /// The saved state, or the default when there is none or it is unreadable.
    pub fn load(home: &Path) -> Self {
        std::fs::read(home.join(STATE_FILE))
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Self>(&bytes).ok())
            .unwrap_or_default()
            .normalized()
    }

    /// Replaces the saved state; a reader never sees a partial file.
    pub fn save(&self, home: &Path) -> std::io::Result<()> {
        let staged = home.join(format!("{STATE_FILE}.tmp"));
        let mut file = std::fs::File::create(&staged)?;
        file.write_all(&serde_json::to_vec_pretty(self)?)?;
        file.sync_all()?;
        std::fs::rename(staged, home.join(STATE_FILE))
    }

    fn normalized(self) -> Self {
        let length = |value: f64, default: f64, min: f64| {
            if value.is_finite() && value > 0.0 {
                value.max(min)
            } else {
                default
            }
        };
        Self {
            width: length(self.width, DEFAULT_SIZE.0, MIN_SIZE.0),
            height: length(self.height, DEFAULT_SIZE.1, MIN_SIZE.1),
            maximized: self.maximized,
            zoom: self.zoom.clamp(*ZOOM_LEVELS.start(), *ZOOM_LEVELS.end()),
        }
    }

    fn zoom_factor(&self) -> f64 {
        ZOOM_STEP.powi(self.zoom)
    }
}

/// A zoom command from the View menu.
#[derive(Debug, Clone, Copy)]
pub enum Zoom {
    In,
    Out,
    Reset,
}

/// The UUID naming the macOS-managed WebKit store of this Desktop home, so
/// homes keep separate cookies and page preferences.
pub fn webview_store_id(home: &Path) -> Result<[u8; 16]> {
    let file = home.join("webview-id");
    match std::fs::read(&file) {
        Ok(bytes) => match String::from_utf8_lossy(&bytes).trim().parse::<uuid::Uuid>() {
            Ok(id) => return Ok(id.into_bytes()),
            // Cut short when it was written, or changed by hand: the store it
            // named cannot be found again, so a new one replaces it rather
            // than every launch failing.
            Err(error) => eprintln!(
                "Lacus: {} is not an id ({error}); a new one replaces it",
                file.display()
            ),
        },
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    let id = uuid::Uuid::new_v4();
    let staged = home.join("webview-id.tmp");
    let mut out = std::fs::File::create(&staged)?;
    writeln!(out, "{id}")?;
    out.sync_all()?;
    std::fs::rename(&staged, &file)?;
    Ok(id.into_bytes())
}

/// Whether the window `label` names shows the workspace: the main window or
/// a Session window.
pub fn shows_workspace(label: &str) -> bool {
    label == MAIN || label.starts_with(SESSION_PREFIX)
}

/// A window over the workspace. It may navigate to the boot page, the local
/// service's origin and the dev servers the preview pane shows (WebKit asks
/// for its frames too); other web links open in the default browser, and no
/// page opens a window of its own.
fn workspace_window<'a>(
    app: &'a AppHandle,
    label: &str,
    url: WebviewUrl,
    store: [u8; 16],
) -> WebviewWindowBuilder<'a, tauri::Wry, AppHandle> {
    let navigation = app.clone();
    let popups = app.clone();
    WebviewWindowBuilder::new(app, label, url)
        .title("Lacus")
        .title_bar_style(tauri::TitleBarStyle::Overlay)
        .hidden_title(true)
        .traffic_light_position(tauri::LogicalPosition::new(
            TRAFFIC_LIGHTS.0,
            TRAFFIC_LIGHTS.1,
        ))
        .data_store_identifier(store)
        .on_navigation(move |url| {
            if url.scheme() == "tauri" && url.host_str() == Some("localhost") {
                return true;
            }
            let desktop = navigation.state::<Arc<Desktop>>();
            if desktop.service.in_workspace(url) || desktop.previews.allows(url) {
                return true;
            }
            open_external(&navigation, url);
            false
        })
        .on_new_window(move |url, _| {
            open_external(&popups, &url);
            tauri::webview::NewWindowResponse::Deny
        })
}

/// Opens the main window on the boot page.
pub fn build(app: &AppHandle, desktop: &Arc<Desktop>) -> Result<WebviewWindow> {
    let state = *desktop.window_state.lock().unwrap();
    let window = workspace_window(
        app,
        MAIN,
        WebviewUrl::App("index.html".into()),
        desktop.store,
    )
    .inner_size(state.width, state.height)
    .min_inner_size(MIN_SIZE.0, MIN_SIZE.1)
    .center()
    .maximized(state.maximized)
    .build()?;
    let _ = window.set_zoom(state.zoom_factor());
    Ok(window)
}

/// Opens `url`, a Session's page, in that Session's window, or brings the
/// window forward when it is already open.
pub fn open_session(app: &AppHandle, session_id: &str, url: Url) -> Result<()> {
    let label = format!("{SESSION_PREFIX}{session_id}");
    if let Some(window) = app.get_webview_window(&label) {
        let _ = window.unminimize();
        let _ = window.show();
        let _ = window.set_focus();
        return Ok(());
    }
    let desktop = app.state::<Arc<Desktop>>();
    let zoom = desktop.window_state.lock().unwrap().zoom_factor();
    let window = workspace_window(app, &label, WebviewUrl::External(url), desktop.store)
        .inner_size(SESSION_SIZE.0, SESSION_SIZE.1)
        .min_inner_size(SESSION_MIN_SIZE.0, SESSION_MIN_SIZE.1)
        .build()?;
    let _ = window.set_zoom(zoom);
    let _ = window.set_focus();
    Ok(())
}

/// Opens an SSH host's workspace, forwarded to `url`, in a window of its own.
/// It keeps its own WebKit store, may only show that workspace's origin
/// (other web links open in the default browser) and runs `script` before
/// every page.
pub fn open_remote(
    app: &AppHandle,
    label: &str,
    title: &str,
    url: Url,
    store: [u8; 16],
    script: &str,
) -> Result<()> {
    let navigation = app.clone();
    let popups = app.clone();
    let window_label = label.to_owned();
    let zoom = app
        .state::<Arc<Desktop>>()
        .window_state
        .lock()
        .unwrap()
        .zoom_factor();
    let window = WebviewWindowBuilder::new(app, label, WebviewUrl::External(url))
        .title(title)
        .title_bar_style(tauri::TitleBarStyle::Overlay)
        .hidden_title(true)
        .traffic_light_position(tauri::LogicalPosition::new(
            TRAFFIC_LIGHTS.0,
            TRAFFIC_LIGHTS.1,
        ))
        .data_store_identifier(store)
        .disable_drag_drop_handler()
        .initialization_script(script)
        .on_navigation(move |url| {
            if navigation
                .state::<Arc<Desktop>>()
                .ssh
                .allows(&window_label, url)
            {
                return true;
            }
            open_external(&navigation, url);
            false
        })
        .on_new_window(move |url, _| {
            open_external(&popups, &url);
            tauri::webview::NewWindowResponse::Deny
        })
        .inner_size(DEFAULT_SIZE.0, DEFAULT_SIZE.1)
        .min_inner_size(MIN_SIZE.0, MIN_SIZE.1)
        .center()
        .build()?;
    let _ = window.set_zoom(zoom);
    let _ = window.set_focus();
    Ok(())
}

/// Closes every Session window: a restarted service serves another address.
pub fn close_sessions(app: &AppHandle) {
    for (label, window) in app.webview_windows() {
        if label.starts_with(SESSION_PREFIX) {
            let _ = window.destroy();
        }
    }
}

fn open_external(app: &AppHandle, url: &Url) {
    if matches!(url.scheme(), "http" | "https") {
        let _ = app.opener().open_url(url.as_str(), None::<&str>);
    }
}

/// Brings Lacus above other apps, as clicking its notification or menu bar
/// item does; only meaningful on the main thread.
pub fn activate_app() {
    if let Some(mtm) = objc2::MainThreadMarker::new() {
        objc2_app_kit::NSApplication::sharedApplication(mtm).activate();
    }
}

/// Counts the times the main window was shown, so a hide that waits for it
/// to leave full screen does not hide it once it was shown again.
static SHOWN: AtomicU64 = AtomicU64::new(0);
/// How long macOS takes to bring a window out of full screen.
const FULL_SCREEN_EXIT: Duration = Duration::from_millis(900);

pub fn show(app: &AppHandle) {
    SHOWN.fetch_add(1, Ordering::AcqRel);
    activate_app();
    if let Some(window) = app.get_webview_window(MAIN) {
        let _ = window.show();
        let _ = window.unminimize();
        let _ = window.set_focus();
    }
}

/// Puts the main window back on screen without bringing Lacus to the front,
/// so a sheet it shows waits there and a key pressed in another app cannot
/// answer it.
pub fn reveal(app: &AppHandle) {
    SHOWN.fetch_add(1, Ordering::AcqRel);
    if let Some(window) = app.get_webview_window(MAIN) {
        let _ = window.show();
        let _ = window.unminimize();
    }
}

/// Has a page run one of its own commands (`lacus:command`), as the
/// command's keys would there: the SSH host window in front, else the main
/// window, brought forward.
pub fn page_command(app: &AppHandle, command: &str) {
    let remote = app
        .webview_windows()
        .into_iter()
        .find(|(label, window)| {
            label.starts_with(crate::ssh::PREFIX) && window.is_focused().unwrap_or(false)
        })
        .map(|(_, window)| window);
    let target = remote.or_else(|| {
        show(app);
        app.get_webview_window(MAIN)
    });
    if let Some(window) = target
        && let Ok(detail) = serde_json::to_string(command)
    {
        let _ = window.eval(format!(
            "window.dispatchEvent(new CustomEvent(\"lacus:command\", {{ detail: {detail} }}))"
        ));
    }
}

/// Closing the window hides it; the service and its sessions keep running
/// until the app quits.
pub fn hide(app: &AppHandle) {
    remember(app);
    let Some(window) = app.get_webview_window(MAIN) else {
        return;
    };
    // Hidden in full screen, the window would leave its Space empty and
    // black: it leaves full screen first and hides once that is done.
    if window.is_fullscreen().unwrap_or(false) {
        let shown = SHOWN.load(Ordering::Acquire);
        let _ = window.set_fullscreen(false);
        tauri::async_runtime::spawn(async move {
            tokio::time::sleep(FULL_SCREEN_EXIT).await;
            // Shown again, or put back in full screen by its own button,
            // meanwhile: the user kept it.
            if SHOWN.load(Ordering::Acquire) == shown && !window.is_fullscreen().unwrap_or(false) {
                let _ = window.hide();
            }
        });
        return;
    }
    let _ = window.hide();
}

/// Saves the window's current size and whether it is maximized.
pub fn remember(app: &AppHandle) {
    let Some(window) = app.get_webview_window(MAIN) else {
        return;
    };
    let desktop = app.state::<Arc<Desktop>>();
    let mut state = desktop.window_state.lock().unwrap();
    let maximized = window.is_maximized().unwrap_or(false);
    let normal = !maximized
        && !window.is_fullscreen().unwrap_or(false)
        && !window.is_minimized().unwrap_or(false);
    if normal && let (Ok(size), Ok(scale)) = (window.inner_size(), window.scale_factor()) {
        // macOS can report a point more than the size the window opened
        // with; keeping such a difference would grow the window each launch.
        let size = size.to_logical::<f64>(scale);
        if (size.width - state.width).abs() > 1.0 || (size.height - state.height).abs() > 1.0 {
            state.width = size.width;
            state.height = size.height;
        }
    }
    state.maximized = maximized;
    *state = state.normalized();
    if let Err(error) = state.save(desktop.service.home()) {
        eprintln!("Lacus: cannot save the window state: {error}");
    }
}

/// Applies a zoom command to the page and keeps the level for later launches.
pub fn zoom(app: &AppHandle, zoom: Zoom) {
    let desktop = app.state::<Arc<Desktop>>();
    let mut state = desktop.window_state.lock().unwrap();
    state.zoom = match zoom {
        Zoom::In => state.zoom + 1,
        Zoom::Out => state.zoom - 1,
        Zoom::Reset => 0,
    };
    *state = state.normalized();
    for (label, window) in app.webview_windows() {
        if shows_workspace(&label) || label.starts_with(crate::ssh::PREFIX) {
            let _ = window.set_zoom(state.zoom_factor());
        }
    }
    if let Err(error) = state.save(desktop.service.home()) {
        eprintln!("Lacus: cannot save the window state: {error}");
    }
}
