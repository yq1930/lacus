//! Quick entry: a global shortcut opens a small box over whichever app is in
//! front, where a task typed and sent starts in a new Session without leaving
//! that app. The main window's page sets the shortcut from General settings;
//! the box shows the page's `/quick` route on the local service's origin, and
//! hides again once it has started the task, on Escape or when another window
//! takes the focus. Like Spotlight's, the box is a panel that takes the
//! keyboard without making Lacus the active app: the app in front keeps its
//! menu bar and its windows where they are, and has the keyboard again when
//! the box goes.

use crate::{Desktop, window};
use objc2::{
    MainThreadOnly, define_class, ffi, msg_send,
    runtime::{AnyObject, NSObjectProtocol},
    sel,
};
use objc2_app_kit::{
    NSPanel, NSResponder, NSWindow, NSWindowButton, NSWindowCollectionBehavior, NSWindowStyleMask,
};
use objc2_foundation::NSObject;
use std::{
    str::FromStr,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::Duration,
};
use tauri::{
    AppHandle, Manager, WebviewUrl, WebviewWindow, WebviewWindowBuilder, WindowEvent,
};
use tauri_plugin_global_shortcut::{GlobalShortcutExt, Shortcut, ShortcutEvent, ShortcutState};

pub const LABEL: &str = "quick";
const SIZE: (f64, f64) = (640.0, 176.0);
/// How far down the screen the window's top sits, as a share of its height.
const DROP: f64 = 0.22;
/// How long a new window waits for its page to say it has drawn.
const READY_WAIT: Duration = Duration::from_millis(2500);

#[derive(Default)]
struct ReadyGate {
    generation: u64,
    setup_done: bool,
    ready_pending: bool,
}

#[derive(Default)]
pub struct QuickEntry {
    /// The shortcut registered now.
    shortcut: Mutex<Option<Shortcut>>,
    /// One change of the shortcut at a time.
    changing: tokio::sync::Mutex<()>,
    /// The window's page has drawn, so showing it shows the box at once.
    ready: AtomicBool,
    /// Coordinates `quick_entry_ready` IPC with `make_panel()` / `place()` so
    /// the window is never shown before its panel class and position are set.
    ready_gate: Mutex<ReadyGate>,
    /// The window is the panel (`make_panel`), which takes the keyboard
    /// without activating Lacus; otherwise showing it activates Lacus.
    panel: AtomicBool,
    /// The box is being created, so a concurrent press does not build twice.
    building: AtomicBool,
    /// Bumped when a window is created or discarded so stale timers and
    /// ready calls from an older window cannot show its replacement.
    generation: AtomicU64,
}

struct BuildingGuard<'a> {
    flag: &'a AtomicBool,
}

impl<'a> BuildingGuard<'a> {
    fn acquire(flag: &'a AtomicBool) -> Option<Self> {
        flag.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .ok()
            .map(|_| Self { flag })
    }
}

impl Drop for BuildingGuard<'_> {
    fn drop(&mut self) {
        self.flag.store(false, Ordering::Release);
    }
}

impl QuickEntry {
    /// The shortcut registered now, as an accelerator a menu item can show.
    pub fn accelerator(&self) -> Option<String> {
        self.shortcut.lock().unwrap().map(Shortcut::into_string)
    }
}

// The class the box's window takes (`make_panel`). A panel with the
// non-activating style may be the key window while another app stays active.
define_class!(
    // SAFETY: NSPanel may be subclassed. The class adds no instance variables
    // and overrides two getters with the signatures AppKit declares.
    #[unsafe(super(NSPanel, NSWindow, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "LacusQuickPanel"]
    struct QuickPanel;

    impl QuickPanel {
        #[unsafe(method(canBecomeKeyWindow))]
        fn can_become_key_window(&self) -> bool {
            true
        }

        #[unsafe(method(canBecomeMainWindow))]
        fn can_become_main_window(&self) -> bool {
            false
        }
    }
);

/// The global shortcut's handler: a press shows the box, or puts it away
/// when it is in front already.
pub fn on_shortcut(app: &AppHandle, _shortcut: &Shortcut, event: ShortcutEvent) {
    if event.state != ShortcutState::Pressed {
        return;
    }
    let app = app.clone();
    // Off the event handler and Tokio's async workers: building a window waits
    // on the main thread and `make_panel` waits on a blocking channel.
    tauri::async_runtime::spawn_blocking(move || toggle(&app));
}

/// Shows the box over the app in front, or puts it away when it is in front.
pub fn toggle(app: &AppHandle) {
    let desktop = app.state::<Arc<Desktop>>().inner().clone();
    if desktop.quick.building.load(Ordering::Acquire) {
        return;
    }
    if let Some(quick) = app.get_webview_window(LABEL) {
        if quick.is_visible().unwrap_or(false) && quick.is_focused().unwrap_or(false) {
            put_away(&quick);
        } else {
            present(app, &quick);
        }
        return;
    }
    let Some(_building) = BuildingGuard::acquire(&desktop.quick.building) else {
        return;
    };
    let Some(mut url) = desktop.service.workspace() else {
        // No service yet: the main window shows why.
        window::show(app);
        return;
    };
    let generation = desktop.quick.generation.fetch_add(1, Ordering::AcqRel) + 1;
    {
        let mut gate = desktop.quick.ready_gate.lock().unwrap();
        gate.generation = generation;
        gate.setup_done = false;
        gate.ready_pending = false;
    }
    url.set_fragment(None);
    url.set_query(None);
    url.set_path("/quick");
    url.set_query(Some(&format!("quickGeneration={generation}")));
    desktop.quick.ready.store(false, Ordering::Release);
    desktop.quick.panel.store(false, Ordering::Release);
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
        // wry activates the app when it builds a focused webview, which would
        // bring Lacus and its windows over the app in use; `show` focuses it.
        .focused(false)
        .on_navigation(move |url| navigation.state::<Arc<Desktop>>().service.in_workspace(url))
        .on_new_window(|_, _| tauri::webview::NewWindowResponse::Deny)
        .build();
    let Ok(quick) = built else {
        window::show(app);
        return;
    };
    if desktop.quick.generation.load(Ordering::Acquire) != generation {
        let _ = quick.destroy();
        return;
    }
    make_panel(app, &quick);
    if desktop.quick.generation.load(Ordering::Acquire) != generation {
        let _ = quick.destroy();
        return;
    }
    let hider = quick.clone();
    quick.on_window_event(move |event| {
        // Clicking elsewhere puts the box away, as Spotlight does; the draft stays.
        if let WindowEvent::Focused(false) = event {
            let desktop = hider.app_handle().state::<Arc<Desktop>>();
            if desktop.quick.generation.load(Ordering::Acquire) == generation {
                desktop.quick.ready.store(true, Ordering::Release);
            }
            let _ = hider.hide();
        }
    });
    place(app, &quick);
    let ready_arrived_early = {
        let mut gate = desktop.quick.ready_gate.lock().unwrap();
        if gate.generation == generation {
            gate.setup_done = true;
            gate.ready_pending
        } else {
            false
        }
    };
    if ready_arrived_early
        && desktop.quick.generation.load(Ordering::Acquire) == generation
        && !desktop.quick.ready.swap(true, Ordering::AcqRel)
    {
        show(app, &quick);
    }
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(READY_WAIT).await;
        if app
            .state::<Arc<Desktop>>()
            .quick
            .generation
            .load(Ordering::Acquire)
            != generation
        {
            return;
        }
        // A page that never said it drew still shows, with whatever it has.
        if let Some(quick) = app.get_webview_window(LABEL)
            && !app
                .state::<Arc<Desktop>>()
                .quick
                .ready
                .swap(true, Ordering::AcqRel)
        {
            show(&app, &quick);
        }
    });
}

/// Brings the box forward on the screen the pointer is on, ready for a new task.
fn present(app: &AppHandle, quick: &WebviewWindow) {
    place(app, quick);
    show(app, quick);
}

fn show(app: &AppHandle, quick: &WebviewWindow) {
    app.state::<Arc<Desktop>>()
        .quick
        .ready
        .store(true, Ordering::Release);
    if app
        .state::<Arc<Desktop>>()
        .quick
        .panel
        .load(Ordering::Acquire)
    {
        let target = quick.clone();
        let _ = quick.run_on_main_thread(move || {
            let Ok(pointer) = target.ns_window() else {
                return;
            };
            // SAFETY: Tauri hands out the NSWindow of a live window, and this runs on the main thread.
            let panel = unsafe { &*pointer.cast::<NSWindow>() };
            // Key without activating Lacus: the app in front stays the active one.
            panel.orderFrontRegardless();
            panel.makeKeyWindow();
            // Focus the webview and notify the page only after the panel is key.
            let webview: &tauri::Webview = target.as_ref();
            let _ = webview.set_focus();
            let _ = target.eval("window.dispatchEvent(new CustomEvent(\"lacus:quick-entry\"))");
        });
    } else {
        let _ = quick.show();
        let _ = quick.set_focus();
        // The page takes the keys; the webview was built unfocused.
        let webview: &tauri::Webview = quick.as_ref();
        let _ = webview.set_focus();
        let _ = quick.eval("window.dispatchEvent(new CustomEvent(\"lacus:quick-entry\"))");
    }
}

/// Hides the box; the keyboard goes back to the app in front, which never
/// stopped being the active one.
pub(crate) fn put_away(quick: &WebviewWindow) {
    quick
        .app_handle()
        .state::<Arc<Desktop>>()
        .quick
        .ready
        .store(true, Ordering::Release);
    let _ = quick.hide();
}

/// Centres the box near the top of the screen the pointer is on, working in
/// AppKit logical coordinates so mixed-DPI multi-monitor layouts never drift.
fn place(app: &AppHandle, quick: &WebviewWindow) {
    let Ok(pointer) = app.cursor_position() else {
        let _ = quick.center();
        return;
    };
    let primary_scale = app
        .primary_monitor()
        .ok()
        .flatten()
        .map_or(1.0, |monitor| monitor.scale_factor());
    let logical_ptr = pointer.to_logical::<f64>(primary_scale);
    let monitors = app.available_monitors().unwrap_or_default();
    let Some((origin, size)) = monitors.iter().find_map(|monitor| {
        let scale = monitor.scale_factor();
        let origin = monitor.position().to_logical::<f64>(scale);
        let size = monitor.size().to_logical::<f64>(scale);
        let inside = logical_ptr.x >= origin.x
            && logical_ptr.x < origin.x + size.width
            && logical_ptr.y >= origin.y
            && logical_ptr.y < origin.y + size.height;
        inside.then_some((origin, size))
    }) else {
        let _ = quick.center();
        return;
    };
    let x = origin.x + (size.width - SIZE.0) / 2.0;
    let y = origin.y + size.height * DROP;
    let _ = quick.set_position(tauri::LogicalPosition::new(x, y));
}

/// Makes the box's window a non-activating panel, as Spotlight's is, and
/// hides its title bar buttons; the window keeps its rounded corners and
/// shadow. Runs on the main thread, before the window is first shown.
fn make_panel(app: &AppHandle, quick: &WebviewWindow) {
    let target = quick.clone();
    let app = app.clone();
    let (done, wait) = std::sync::mpsc::sync_channel(1);
    let scheduled = quick.run_on_main_thread(move || {
        if let Ok(pointer) = target.ns_window() {
            // SAFETY: Tauri hands out the NSWindow of a live window, and this runs
            // on the main thread. The window's class becomes `QuickPanel`, whose
            // instances are no larger than the window's: NSPanel adds no instance
            // variables to NSWindow, and the window keeps the allocation of its
            // own class, whose variables tao still reads where they were.
            unsafe {
                ffi::object_setClass(
                    pointer.cast::<AnyObject>(),
                    <QuickPanel as objc2::ClassType>::class(),
                );
            }
            // SAFETY: as above; the window is a QuickPanel, so an NSPanel, now.
            let panel = unsafe { &*pointer.cast::<NSPanel>() };
            panel.setStyleMask(panel.styleMask() | NSWindowStyleMask::NonactivatingPanel);
            // AppKit keeps a panel from activating its app only when the panel is
            // created with that style; given the style later, a click on it still
            // activates Lacus. The setter AppKit itself uses marks it now.
            if panel.respondsToSelector(sel!(_setPreventsActivation:)) {
                // SAFETY: AppKit's own setter for this state, taking a BOOL; it is
                // there, and this runs on the main thread.
                let () = unsafe { msg_send![panel, _setPreventsActivation: true] };
            }
            panel.setFloatingPanel(true);
            panel.setHidesOnDeactivate(false);
            panel.setCollectionBehavior(
                panel.collectionBehavior()
                    | NSWindowCollectionBehavior::CanJoinAllSpaces
                    | NSWindowCollectionBehavior::FullScreenAuxiliary
                    | NSWindowCollectionBehavior::IgnoresCycle,
            );
            for kind in [
                NSWindowButton::CloseButton,
                NSWindowButton::MiniaturizeButton,
                NSWindowButton::ZoomButton,
            ] {
                if let Some(button) = panel.standardWindowButton(kind) {
                    button.setHidden(true);
                }
            }
            app.state::<Arc<Desktop>>()
                .quick
                .panel
                .store(true, Ordering::Release);
        }
        let _ = done.send(());
    });
    if scheduled.is_ok() {
        let _ = wait.recv();
    }
}

/// Drops the box with the page of a service that stopped; the next press
/// builds it again on the new one.
pub fn discard(app: &AppHandle) {
    {
        let desktop = app.state::<Arc<Desktop>>();
        desktop.quick.generation.fetch_add(1, Ordering::AcqRel);
        desktop.quick.panel.store(false, Ordering::Release);
        let mut gate = desktop.quick.ready_gate.lock().unwrap();
        gate.generation = 0;
        gate.setup_done = false;
        gate.ready_pending = false;
    }
    if let Some(quick) = app.get_webview_window(LABEL) {
        let _ = quick.destroy();
    }
}

/// Whether `window` is the box, showing the local service's page.
pub(crate) fn is_quick(app: &AppHandle, window: &WebviewWindow) -> Result<bool, String> {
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
    match next {
        Some(shortcut) => match manager.register(shortcut) {
            Ok(()) => {
                *desktop.quick.shortcut.lock().unwrap() = Some(shortcut);
                crate::menu_bar::refresh(&app);
                Ok(())
            }
            Err(error) => {
                let restored = previous.filter(|old| manager.register(*old).is_ok());
                *desktop.quick.shortcut.lock().unwrap() = restored;
                crate::menu_bar::refresh(&app);
                Err(error.to_string())
            }
        },
        None => {
            *desktop.quick.shortcut.lock().unwrap() = None;
            crate::menu_bar::refresh(&app);
            Ok(())
        }
    }
}

/// The generation encoded in the quick window's URL when it was created.
fn window_generation(window: &WebviewWindow) -> Option<u64> {
    let url = window.url().ok()?;
    url.query_pairs()
        .find(|(key, _)| key == "quickGeneration")
        .and_then(|(_, value)| value.parse().ok())
}

/// The box's page has drawn: a window waiting for it shows now, once
/// `make_panel` and `place` have completed.
#[tauri::command]
pub fn quick_entry_ready(app: AppHandle, window: WebviewWindow) -> Result<(), String> {
    let desktop = app.state::<Arc<Desktop>>();
    let current = desktop.quick.generation.load(Ordering::Acquire);
    if is_quick(&app, &window)? && window_generation(&window) == Some(current) {
        let can_show = {
            let mut gate = desktop.quick.ready_gate.lock().unwrap();
            if gate.generation != current {
                false
            } else if gate.setup_done {
                true
            } else {
                gate.ready_pending = true;
                false
            }
        };
        if can_show && !desktop.quick.ready.swap(true, Ordering::AcqRel) {
            show(&app, &window);
        }
    }
    Ok(())
}

/// The box is done: it hides, and with `session` the main window opens that
/// Session (⌘↩ in the box).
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
                .ready
                .store(true, Ordering::Release);
            let _ = window.hide();
            crate::menu_bar::open_session(&app, &session);
        }
        Some(_) => return Err("Not a Session id".into()),
        None => put_away(&window),
    }
    Ok(())
}
