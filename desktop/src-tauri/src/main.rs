//! Lacus for macOS: a Tauri window over the local Web workspace that the
//! bundled `lacus-cli` serves.

mod apps;
mod awake;
mod commands;
mod computer_permissions;
mod environment;
mod menu;
mod menu_bar;
mod notifications;
mod preview;
mod quick;
mod quit;
mod service;
mod ssh;
mod update;
mod window;

use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicI64},
    },
};
use tauri::{Manager, RunEvent, WindowEvent};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;

/// How long a dropped path stays readable by the page.
pub(crate) const DROPPED_TTL: std::time::Duration = std::time::Duration::from_secs(300);
/// How many dropped paths are remembered at once.
const DROPPED_CAP: usize = 128;

/// What the parts of Desktop share.
pub struct Desktop {
    service: Arc<service::Service>,
    window_state: Mutex<window::WindowState>,
    /// Attention requests since the window was last in front, shown on the
    /// Dock badge.
    unread: AtomicI64,
    /// A check for updates, an open offer or an install is under way.
    updating: AtomicBool,
    /// Application icons as data URLs, by bundle path; `None` when one has none.
    icons: Mutex<HashMap<PathBuf, Option<String>>>,
    /// Paths dropped onto workspace windows recently, the only files the page may read.
    dropped_files: Mutex<HashMap<PathBuf, std::time::Instant>>,
    awake: awake::KeepAwake,
    /// How many Sessions run, so quitting and closing an SSH host's window
    /// ask first.
    quit: quit::QuitGuard,
    menu_bar: menu_bar::MenuBar,
    quick: quick::QuickEntry,
    previews: preview::Previews,
    ssh: Arc<ssh::Ssh>,
    /// The WebKit store every workspace window shares (see `window::webview_store_id`).
    store: [u8; 16],
}

fn main() {
    let app = tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, _, _| {
            window::show(app)
        }))
        .plugin(tauri_plugin_shell::init())
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_notification::init())
        .plugin(tauri_plugin_updater::Builder::new().build())
        .plugin(
            tauri_plugin_global_shortcut::Builder::new()
                .with_handler(quick::on_shortcut)
                .build(),
        )
        .invoke_handler(tauri::generate_handler![
            apps::installed_apps,
            apps::open_in_app,
            awake::keep_awake,
            commands::choose_workspace,
            commands::clear_session_notifications,
            computer_permissions::computer_permission_info,
            computer_permissions::request_computer_permission,
            computer_permissions::restart_local_service,
            computer_permissions::reveal_app_bundle,
            commands::close_window,
            commands::notify_attention,
            commands::open_session_window,
            commands::open_workspace_path,
            commands::read_dropped_file,
            commands::save_file,
            preview::show_preview,
            quick::quick_entry_close,
            quick::quick_entry_ready,
            quick::quick_entry_shortcut,
            quit::quit_guard,
            ssh::open_ssh_host,
            ssh::remove_ssh_host,
            ssh::save_ssh_host,
            ssh::ssh_hosts,
            commands::workspace_boot_failed,
            menu_bar::menu_bar_status
        ])
        .on_menu_event(menu::handle)
        .setup(|app| {
            let home = match std::env::var_os("LACUS_DESKTOP_HOME") {
                Some(home) => PathBuf::from(home),
                None => app.path().app_data_dir()?,
            };
            if !home.is_absolute() {
                return Err("LACUS_DESKTOP_HOME must be an absolute path".into());
            }
            std::fs::create_dir_all(&home)?;
            let store = window::webview_store_id(&home).map_err(|error| error.to_string())?;
            let desktop = Arc::new(Desktop {
                window_state: Mutex::new(window::WindowState::load(&home)),
                service: Arc::new(service::Service::new(
                    home,
                    app.path().resource_dir()?,
                    std::env::var_os("LACUS_MODEL_CONFIG").map(PathBuf::from),
                )),
                unread: AtomicI64::new(0),
                updating: AtomicBool::new(false),
                icons: Mutex::default(),
                dropped_files: Mutex::default(),
                awake: awake::KeepAwake::default(),
                quit: quit::QuitGuard::default(),
                menu_bar: menu_bar::MenuBar::default(),
                quick: quick::QuickEntry::default(),
                previews: preview::Previews::default(),
                ssh: Arc::default(),
                store,
            });
            app.manage(desktop.clone());
            app.set_menu(menu::build(app.handle())?)?;
            window::build(app.handle(), &desktop).map_err(|error| error.to_string())?;
            notifications::install(app.handle());
            desktop.service.start(app.handle(), false);
            update::watch(app.handle());
            Ok(())
        })
        .build(tauri::generate_context!())
        .expect("Cannot initialize the Lacus desktop");

    app.run(|app, event| match event {
        RunEvent::WindowEvent {
            label,
            event: WindowEvent::CloseRequested { api, .. },
            ..
        } if label == window::MAIN => {
            api.prevent_close();
            window::hide(app);
        }
        RunEvent::WindowEvent {
            label,
            event: WindowEvent::CloseRequested { api, .. },
            ..
        } if label == quick::LABEL => {
            api.prevent_close();
            if let Some(window) = app.get_webview_window(quick::LABEL) {
                quick::put_away(&window);
            }
        }
        RunEvent::WindowEvent {
            label,
            event: WindowEvent::CloseRequested { api, .. },
            ..
        } if label.starts_with(ssh::PREFIX) => {
            if quit::confirm_close(app, &label) {
                api.prevent_close();
            }
        }
        RunEvent::WindowEvent {
            label,
            event: WindowEvent::Focused(true),
            ..
        } if window::shows_workspace(&label) || label.starts_with(ssh::PREFIX) => {
            commands::clear_attention(app);
            if let Some(session) = label.strip_prefix(window::SESSION_PREFIX) {
                notifications::clear_session(session.to_owned());
            }
        }
        RunEvent::WindowEvent {
            label,
            event: WindowEvent::DragDrop(event),
            ..
        } if window::shows_workspace(&label) => {
            let Some(win) = app.get_webview_window(&label) else {
                return;
            };
            if !commands::in_local_workspace(app, &win).unwrap_or(false) {
                return;
            }
            // WebKit reports AppKit points; page zoom scales them into the CSS pixels
            // the page measures with, while the display scale does not.
            let factor = 1.0 / window::zoom_factor(app);
            let detail = match event {
                tauri::DragDropEvent::Enter { paths, position } => Some(serde_json::json!({
                    "type": "enter",
                    "x": position.x * factor,
                    "y": position.y * factor,
                    "count": paths.len(),
                })),
                tauri::DragDropEvent::Over { position } => Some(serde_json::json!({
                    "type": "over",
                    "x": position.x * factor,
                    "y": position.y * factor,
                })),
                tauri::DragDropEvent::Leave => Some(serde_json::json!({ "type": "leave" })),
                tauri::DragDropEvent::Drop { paths, position } => {
                    record_dropped(app, &paths);
                    let window = win.clone();
                    tauri::async_runtime::spawn(async move {
                        let Ok(items) = tauri::async_runtime::spawn_blocking(move || {
                            paths
                                .iter()
                                .map(|path| {
                                    let is_dir =
                                        std::fs::metadata(path).is_ok_and(|meta| meta.is_dir());
                                    let name = path
                                        .file_name()
                                        .map(|name| name.to_string_lossy().into_owned())
                                        .unwrap_or_else(|| path.to_string_lossy().into_owned());
                                    serde_json::json!({
                                        "path": path.to_string_lossy(),
                                        "name": name,
                                        "isDir": is_dir,
                                    })
                                })
                                .collect::<Vec<_>>()
                        })
                        .await
                        else {
                            return;
                        };
                        let detail = serde_json::json!({
                            "type": "drop",
                            "x": position.x * factor,
                            "y": position.y * factor,
                            "items": items,
                        });
                        if let Ok(detail) = serde_json::to_string(&detail) {
                            let _ = window.eval(format!(
                                "window.dispatchEvent(new CustomEvent(\"lacus:drag-drop\", {{ detail: {detail} }}))"
                            ));
                        }
                    });
                    None
                }
                _ => None,
            };
            if let Some(detail) = detail
                && let Ok(detail) = serde_json::to_string(&detail)
            {
                let _ = win.eval(format!(
                    "window.dispatchEvent(new CustomEvent(\"lacus:drag-drop\", {{ detail: {detail} }}))"
                ));
            }
        }
        RunEvent::WindowEvent {
            label,
            event: WindowEvent::Moved(_) | WindowEvent::Resized(_),
            ..
        } if label == window::MAIN => window::schedule_remember(app),
        RunEvent::WindowEvent {
            label,
            event: WindowEvent::Destroyed,
            ..
        } => {
            quit::window_closed(app, &label);
            app.state::<Arc<Desktop>>().awake.clear_window(&label);
            if label.starts_with(ssh::PREFIX) {
                ssh::closed(app, &label);
            }
        }
        RunEvent::Reopen { .. } => window::show(app),
        RunEvent::Exit => {
            window::remember_sync(app);
            let desktop = app.state::<Arc<Desktop>>().inner().clone();
            let ssh_app = app.clone();
            let ssh = desktop.ssh.clone();
            let ssh_stop = std::thread::spawn(move || ssh.quit(&ssh_app));
            tauri::async_runtime::block_on(desktop.awake.shutdown());
            if let Err(error) = tauri::async_runtime::block_on(desktop.service.quit(app)) {
                eprintln!("Lacus shutdown: {error}");
            }
            let _ = ssh_stop.join();
        }
        _ => {}
    });
}

/// Remembers `paths` as just dropped, pruning entries past `DROPPED_TTL`.
fn record_dropped(app: &tauri::AppHandle, paths: &[PathBuf]) {
    let desktop = app.state::<Arc<Desktop>>();
    let mut dropped = desktop.dropped_files.lock().unwrap();
    let now = std::time::Instant::now();
    dropped.retain(|_, at| now.saturating_duration_since(*at) <= DROPPED_TTL);
    for path in paths {
        dropped.insert(path.clone(), now);
    }
    while dropped.len() > DROPPED_CAP {
        let Some(oldest) = dropped
            .iter()
            .min_by_key(|(_, at)| **at)
            .map(|(path, _)| path.clone())
        else {
            break;
        };
        dropped.remove(&oldest);
    }
}
