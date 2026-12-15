//! Lacus for macOS: a Tauri window over the local Web workspace that the
//! bundled `lacus-cli` serves.

mod apps;
mod awake;
mod commands;
mod computer_permissions;
mod environment;
mod menu;
mod menu_bar;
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
            computer_permissions::computer_permission_info,
            computer_permissions::request_computer_permission,
            computer_permissions::restart_local_service,
            computer_permissions::reveal_app_bundle,
            commands::notify_attention,
            commands::open_session_window,
            commands::open_workspace_path,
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
            desktop.service.start(app.handle());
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
        } if label.starts_with(ssh::PREFIX) => {
            if quit::confirm_close(app, &label) {
                api.prevent_close();
            }
        }
        RunEvent::WindowEvent {
            label,
            event: WindowEvent::Focused(true),
            ..
        } if window::shows_workspace(&label) => commands::clear_attention(app),
        RunEvent::WindowEvent {
            label,
            event: WindowEvent::Destroyed,
            ..
        } if label.starts_with(ssh::PREFIX) => ssh::closed(app, &label),
        RunEvent::Reopen { .. } => window::show(app),
        RunEvent::Exit => {
            window::remember(app);
            let _ = app.state::<Arc<Desktop>>().awake.set(false);
            app.state::<Arc<Desktop>>().ssh.quit(app);
            let service = app.state::<Arc<Desktop>>().service.clone();
            if let Err(error) = tauri::async_runtime::block_on(service.quit(app)) {
                eprintln!("Lacus shutdown: {error}");
            }
        }
        _ => {}
    });
}
