//! Quick entry: a global shortcut opens a small window over whichever app is
//! in front, where a task typed and sent starts in a new Session without
//! leaving that app. The main window's page sets the shortcut from General
//! settings; the window shows the page's `/quick` route on the local
//! service's origin, and hides again once it has started the task, on Escape
//! or when another window takes the focus. Put away, it hands the focus back
//! to the app that had it.

use crate::{Desktop, window};
use objc2_app_kit::{
    NSApplicationActivationOptions, NSRunningApplication, NSWindow, NSWindowButton, NSWorkspace,
};
use std::{
    str::FromStr,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use tauri::{
    AppHandle, Manager, PhysicalPosition, WebviewUrl, WebviewWindow, WebviewWindowBuilder,
    WindowEvent,
};
use tauri_plugin_global_shortcut::{GlobalShortcutExt, Shortcut, ShortcutEvent, ShortcutState};

pub const LABEL: &str = "quick";
const SIZE: (f64, f64) = (640.0, 176.0);
/// How far down the screen the window's top sits, as a share of its height.
const DROP: f64 = 0.22;
/// How long a new window waits for its page to say it has drawn.
const READY_WAIT: Duration = Duration::from_millis(2500);

#[derive(Default)]
pub struct QuickEntry {
    /// The shortcut registered now.
    shortcut: Mutex<Option<Shortcut>>,
    /// One change of the shortcut at a time.
    changing: tokio::sync::Mutex<()>,
    /// The window's page has drawn, so showing it shows the box at once.
    ready: AtomicBool,
    /// The process of the app that was in front when the box came up, when
    /// it was another app's.
    previous: Mutex<Option<libc::pid_t>>,
}

impl QuickEntry {
    /// The shortcut registered now, as an accelerator a menu item can show.
    pub fn accelerator(&self) -> Option<String> {
        self.shortcut.lock().unwrap().map(Shortcut::into_string)
    }
}

/// The global shortcut's handler: a press shows the box, or puts it away
/// when it is in front already.
pub fn on_shortcut(app: &AppHandle, _shortcut: &Shortcut, event: ShortcutEvent) {
    if event.state != ShortcutState::Pressed {
        return;
    }
    let app = app.clone();
    // Off the event handler: building a window waits on the main thread.
    tauri::async_runtime::spawn(async move { toggle(&app) });
}

/// Shows the box over the app in front, or puts it away when it is in front.
pub fn toggle(app: &AppHandle) {
    if let Some(quick) = app.get_webview_window(LABEL) {
        if quick.is_visible().unwrap_or(false) && quick.is_focused().unwrap_or(false) {
            put_away(app, &quick);
        } else {
            present(app, &quick);
        }
        return;
    }
    let desktop = app.state::<Arc<Desktop>>().inner().clone();
    let Some(mut url) = desktop.service.workspace() else {
        // No service yet: the main window shows why.
        window::show(app);
        return;
    };
    url.set_fragment(None);
    url.set_query(None);
    url.set_path("/quick");
    desktop.quick.ready.store(false, Ordering::Release);
    let navigation = app.clone();
    let built = WebviewWindowBuilder::new(app, LABEL, WebviewUrl::External(url))
        .title("快速派活")
        .inner_size(SIZE.0, SIZE.1)
        .resizable(false)
        .maximizable(false)
        .minimizable(false)
        .always_on_top(true)
        .visible_on_all_workspaces(true)
        .title_bar_style(tauri::TitleBarStyle::Overlay)
        .hidden_title(true)
        .data_store_identifier(desktop.store)
        .disable_drag_drop_handler()
        .visible(false)
        .on_navigation(move |url| navigation.state::<Arc<Desktop>>().service.in_workspace(url))
        .on_new_window(|_, _| tauri::webview::NewWindowResponse::Deny)
        .build();
    let Ok(quick) = built else {
        window::show(app);
        return;
    };
    hide_window_controls(&quick);
    let hider = quick.clone();
    quick.on_window_event(move |event| {
        // Clicking elsewhere puts the box away, as Spotlight does; the draft stays.
        if let WindowEvent::Focused(false) = event {
            let _ = hider.hide();
        }
    });
    remember_previous(app);
    place(app, &quick);
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(READY_WAIT).await;
        // A page that never said it drew still shows, with whatever it has.
        if let Some(quick) = app.get_webview_window(LABEL)
            && !app
                .state::<Arc<Desktop>>()
                .quick
                .ready
                .swap(true, Ordering::AcqRel)
        {
            show(&quick);
        }
    });
}

/// Brings the box forward on the screen the pointer is on, ready for a new task.
fn present(app: &AppHandle, quick: &WebviewWindow) {
    remember_previous(app);
    place(app, quick);
    show(quick);
}

fn show(quick: &WebviewWindow) {
    let _ = quick.show();
    let _ = quick.set_focus();
    let _ = quick.eval("window.dispatchEvent(new CustomEvent(\"lacus:quick-entry\"))");
}

/// Hides the box and gives the focus back to the app that had it.
fn put_away(app: &AppHandle, quick: &WebviewWindow) {
    let _ = quick.hide();
    let Some(pid) = app
        .state::<Arc<Desktop>>()
        .quick
        .previous
        .lock()
        .unwrap()
        .take()
    else {
        return;
    };
    let _ = app.run_on_main_thread(move || {
        if let Some(previous) = NSRunningApplication::runningApplicationWithProcessIdentifier(pid) {
            previous.activateWithOptions(NSApplicationActivationOptions::empty());
        }
    });
}

/// Notes the app in front before the box takes the focus, unless it is Lacus.
fn remember_previous(app: &AppHandle) {
    let handle = app.clone();
    let _ = app.run_on_main_thread(move || {
        let front = NSWorkspace::sharedWorkspace()
            .frontmostApplication()
            .map(|running| running.processIdentifier())
            .filter(|pid| *pid != std::process::id() as libc::pid_t);
        *handle
            .state::<Arc<Desktop>>()
            .quick
            .previous
            .lock()
            .unwrap() = front;
    });
}

/// Centres the box near the top of the screen the pointer is on.
fn place(app: &AppHandle, quick: &WebviewWindow) {
    let Ok(pointer) = app.cursor_position() else {
        let _ = quick.center();
        return;
    };
    let monitors = app.available_monitors().unwrap_or_default();
    let Some(screen) = monitors.iter().find(|monitor| {
        let (origin, size) = (monitor.position(), monitor.size());
        pointer.x >= f64::from(origin.x)
            && pointer.x < f64::from(origin.x) + f64::from(size.width)
            && pointer.y >= f64::from(origin.y)
            && pointer.y < f64::from(origin.y) + f64::from(size.height)
    }) else {
        let _ = quick.center();
        return;
    };
    let (origin, size, scale) = (screen.position(), screen.size(), screen.scale_factor());
    let x = f64::from(origin.x) + (f64::from(size.width) - SIZE.0 * scale) / 2.0;
    let y = f64::from(origin.y) + f64::from(size.height) * DROP;
    let _ = quick.set_position(PhysicalPosition::new(x.round() as i32, y.round() as i32));
}

/// The box keeps the window's rounded corners and shadow, without its buttons.
fn hide_window_controls(quick: &WebviewWindow) {
    let target = quick.clone();
    let _ = quick.run_on_main_thread(move || {
        let Ok(pointer) = target.ns_window() else {
            return;
        };
        // SAFETY: Tauri hands out the NSWindow of a live window, and this runs on the main thread.
        let ns_window = unsafe { &*pointer.cast::<NSWindow>() };
        for kind in [
            NSWindowButton::CloseButton,
            NSWindowButton::MiniaturizeButton,
            NSWindowButton::ZoomButton,
        ] {
            if let Some(button) = ns_window.standardWindowButton(kind) {
                button.setHidden(true);
            }
        }
    });
}

/// Drops the box with the page of a service that stopped; the next press
/// builds it again on the new one.
pub fn discard(app: &AppHandle) {
    if let Some(quick) = app.get_webview_window(LABEL) {
        let _ = quick.destroy();
    }
}

/// Whether `window` is the box, showing the local service's page.
fn is_quick(app: &AppHandle, window: &WebviewWindow) -> Result<bool, String> {
    let url = window.url().map_err(|error| error.to_string())?;
    Ok(window.label() == LABEL && app.state::<Arc<Desktop>>().service.in_workspace(&url))
}

/// Registers the shortcut the main window's page sends (an accelerator such
/// as `Control+Alt+KeyL`, empty for none) in place of the one before. It is
/// async because registering waits on the main thread, which a command
/// running there would block.
#[tauri::command]
pub async fn quick_entry_shortcut(
    app: AppHandle,
    window: WebviewWindow,
    shortcut: String,
) -> Result<(), String> {
    if window.label() != window::MAIN || !crate::commands::in_local_workspace(&app, &window)? {
        return Err("Only the workspace's main window sets the quick entry shortcut".into());
    }
    let next = match shortcut.trim() {
        "" => None,
        text => Some(Shortcut::from_str(text).map_err(|error| error.to_string())?),
    };
    let desktop = app.state::<Arc<Desktop>>().inner().clone();
    let _changing = desktop.quick.changing.lock().await;
    // Not held while registering: the main thread reads it to draw the menu bar's menu.
    let previous = *desktop.quick.shortcut.lock().unwrap();
    if previous == next {
        return Ok(());
    }
    let manager = app.global_shortcut();
    if let Some(old) = previous {
        let _ = manager.unregister(old);
    }
    let registered = match next {
        Some(shortcut) => manager
            .register(shortcut)
            .map(|()| Some(shortcut))
            .map_err(|error| error.to_string()),
        None => Ok(None),
    };
    *desktop.quick.shortcut.lock().unwrap() = registered.clone().unwrap_or_default();
    crate::menu_bar::refresh(&app);
    registered.map(|_| ())
}

/// The box's page has drawn: a window waiting for it shows now.
#[tauri::command]
pub fn quick_entry_ready(app: AppHandle, window: WebviewWindow) -> Result<(), String> {
    if is_quick(&app, &window)?
        && !app
            .state::<Arc<Desktop>>()
            .quick
            .ready
            .swap(true, Ordering::AcqRel)
    {
        show(&window);
    }
    Ok(())
}

/// The box is done: it hides, and with `session` the main window opens that
/// Session (⌘↩ in the box); without one, the app that had the focus gets it back.
#[tauri::command]
pub fn quick_entry_close(
    app: AppHandle,
    window: WebviewWindow,
    session: Option<String>,
) -> Result<(), String> {
    if !is_quick(&app, &window)? {
        return Ok(());
    }
    match session {
        Some(session) if crate::commands::is_session_id(&session) => {
            app.state::<Arc<Desktop>>()
                .quick
                .previous
                .lock()
                .unwrap()
                .take();
            let _ = window.hide();
            crate::menu_bar::open_session(&app, &session);
        }
        Some(_) => return Err("Not a Session id".into()),
        None => put_away(&app, &window),
    }
    Ok(())
}
