//! Quitting Lacus stops its local service, which ends the turns of the
//! Sessions that are running. While any runs, Quit (⌘Q) and restarting the
//! service ask first; after reopening, the workspace offers to continue them.
//! The Dock's Quit and logging out end Lacus without asking: macOS
//! terminates the app directly.

use crate::{Desktop, commands::in_local_workspace, window};
use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
};
use tauri::{AppHandle, Manager, WebviewWindow};
use tauri_plugin_dialog::{DialogExt, MessageDialogButtons, MessageDialogKind};

/// The running Sessions each local workspace window last reported.
#[derive(Default)]
pub struct QuitGuard {
    running: Mutex<HashMap<String, u32>>,
    /// A confirmation is open, so a second ⌘Q does not stack another.
    asking: AtomicBool,
}

impl QuitGuard {
    /// The most any open window reports: every local window reads the same service.
    fn running(&self, app: &AppHandle) -> u32 {
        let mut running = self.running.lock().unwrap();
        running.retain(|label, _| app.get_webview_window(label).is_some());
        running.values().copied().max().unwrap_or(0)
    }
}

/// The workspace page reports how many Sessions run.
#[tauri::command]
pub fn quit_guard(app: AppHandle, window: WebviewWindow, running: u32) -> Result<(), String> {
    if !in_local_workspace(&app, &window)? {
        return Ok(());
    }
    app.state::<Arc<Desktop>>()
        .quit
        .running
        .lock()
        .unwrap()
        .insert(window.label().to_owned(), running);
    Ok(())
}

/// What stopping the service is for.
#[derive(Clone, Copy)]
pub enum Stop {
    Quit,
    Restart,
}

/// Quits Lacus or restarts its service, asking first while Sessions run.
pub fn request(app: &AppHandle, stop: Stop) {
    let desktop = app.state::<Arc<Desktop>>().inner().clone();
    let running = desktop.quit.running(app);
    if running == 0 {
        proceed(app, stop);
        return;
    }
    if desktop.quit.asking.swap(true, Ordering::AcqRel) {
        return;
    }
    let (title, message, confirm) = match stop {
        Stop::Quit => (
            "要退出 Lacus 吗？",
            format!("有 {running} 个会话正在运行，退出会中断它们。重新打开 Lacus 后可以接着做。"),
            "退出",
        ),
        Stop::Restart => (
            "要重新启动本地服务吗？",
            format!("有 {running} 个会话正在运行，重新启动会中断它们，之后可以接着做。"),
            "重新启动",
        ),
    };
    let mut dialog = app
        .dialog()
        .message(message)
        .title(title)
        .kind(MessageDialogKind::Warning)
        .buttons(MessageDialogButtons::OkCancelCustom(
            confirm.into(),
            "取消".into(),
        ));
    // A sheet on the window in front, else on the main window brought forward:
    // from the menu bar item, Lacus need not be the active app.
    let parent = app
        .webview_windows()
        .into_values()
        .find(|window| window.is_focused().unwrap_or(false))
        .or_else(|| {
            window::show(app);
            app.get_webview_window(window::MAIN)
        });
    if let Some(window) = parent {
        dialog = dialog.parent(&window);
    }
    let app = app.clone();
    dialog.show(move |confirmed| {
        app.state::<Arc<Desktop>>()
            .quit
            .asking
            .store(false, Ordering::Release);
        if confirmed {
            proceed(&app, stop);
        }
    });
}

fn proceed(app: &AppHandle, stop: Stop) {
    match stop {
        Stop::Quit => app.exit(0),
        Stop::Restart => app.state::<Arc<Desktop>>().service.clone().restart(app),
    }
}
