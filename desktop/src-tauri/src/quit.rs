//! Quitting Lacus stops its local service and the services of the SSH hosts
//! it shows, which ends the turns of the Sessions that are running. While
//! any runs, Quit (⌘Q), restarting the local service and closing an SSH
//! host's window ask first; after reopening, the workspace offers to
//! continue them. The Dock's Quit and logging out end Lacus without asking:
//! macOS terminates the app directly.

use crate::{Desktop, commands::in_local_workspace, ssh, window};
use std::{
    collections::{HashMap, HashSet},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
};
use tauri::{AppHandle, Manager, WebviewWindow};
use tauri_plugin_dialog::{DialogExt, MessageDialogButtons, MessageDialogKind};

/// The running Sessions each local workspace window and each SSH host's
/// window last reported.
#[derive(Default)]
pub struct QuitGuard {
    running: Mutex<HashMap<String, u32>>,
    /// By SSH host window: each one shows its own host's service.
    remote: Mutex<HashMap<String, u32>>,
    /// The window a confirmation to quit or restart is open on, so a second
    /// ⌘Q does not stack another.
    asking: Mutex<Option<String>>,
    /// The SSH host windows whose closing is being confirmed.
    closing: Mutex<HashSet<String>>,
    /// Identifies the current confirmation sheet against stale callbacks.
    asking_generation: AtomicU64,
}

impl QuitGuard {
    /// What a stop would end: the most any open local window reports, as
    /// every local window reads the same service, and for quitting also what
    /// each SSH host's window reports.
    pub(crate) fn running(&self, app: &AppHandle, stop: Stop) -> u32 {
        let local = {
            let mut running = self.running.lock().unwrap();
            running.retain(|label, _| app.get_webview_window(label).is_some());
            running.values().copied().max().unwrap_or(0)
        };
        match stop {
            Stop::Restart => local,
            Stop::Quit => local.saturating_add(self.remote(app, None)),
        }
    }

    /// What the open SSH host windows report, or only the window `label`. A
    /// window whose link was lost shows no service any more, and its page
    /// reports nothing from then on.
    fn remote(&self, app: &AppHandle, label: Option<&str>) -> u32 {
        let linked = app.state::<Arc<Desktop>>().ssh.linked();
        let mut remote = self.remote.lock().unwrap();
        remote.retain(|label, _| linked.contains(label) && app.get_webview_window(label).is_some());
        remote
            .iter()
            .filter(|(window, _)| label.is_none_or(|label| label == window.as_str()))
            .map(|(_, running)| *running)
            .fold(0, u32::saturating_add)
    }

    /// The SSH host window `label` is gone: a confirmation open on it will not
    /// answer, so it no longer holds the next one back.
    pub(crate) fn closed(&self, label: &str) {
        self.remote.lock().unwrap().remove(label);
        self.closing.lock().unwrap().remove(label);
        let mut asking = self.asking.lock().unwrap();
        if asking.as_deref() == Some(label) {
            *asking = None;
            self.asking_generation.fetch_add(1, Ordering::AcqRel);
        }
    }
}

/// The window `label` is gone: drop its running count and any confirmation it
/// held, so the next Quit is not blocked forever.
pub fn window_closed(app: &AppHandle, label: &str) {
    let desktop = app.state::<Arc<Desktop>>();
    desktop.quit.running.lock().unwrap().remove(label);
    let mut asking = desktop.quit.asking.lock().unwrap();
    if asking.as_deref() == Some(label) {
        *asking = None;
        desktop
            .quit
            .asking_generation
            .fetch_add(1, Ordering::AcqRel);
    }
}

/// Resets all local workspace running counts when the local service restarts
/// or terminates unexpectedly, so Quit/Restart guards do not keep stale counts.
pub fn clear_local(app: &AppHandle) {
    let desktop = app.state::<Arc<Desktop>>();
    desktop.quit.running.lock().unwrap().clear();
    let mut asking = desktop.quit.asking.lock().unwrap();
    if asking
        .as_deref()
        .is_some_and(|label| !label.starts_with(ssh::PREFIX))
    {
        *asking = None;
        desktop
            .quit
            .asking_generation
            .fetch_add(1, Ordering::AcqRel);
    }
}

/// The workspace page reports how many Sessions run; so does an SSH host's
/// page, for its own host.
#[tauri::command]
pub fn quit_guard(app: AppHandle, window: WebviewWindow, running: u32) -> Result<(), String> {
    let desktop = app.state::<Arc<Desktop>>();
    if window.label().starts_with(ssh::PREFIX) {
        let url = window.url().map_err(|error| error.to_string())?;
        let allowed = desktop.ssh.allows(window.label(), &url);
        let mut remote = desktop.quit.remote.lock().unwrap();
        if allowed {
            remote.insert(window.label().to_owned(), running);
        } else {
            remote.remove(window.label());
        }
        return Ok(());
    }
    if !in_local_workspace(&app, &window)? {
        return Ok(());
    }
    desktop
        .quit
        .running
        .lock()
        .unwrap()
        .insert(window.label().to_owned(), running);
    Ok(())
}

/// Closing an SSH host's window stops that host's service: while its page
/// reports Sessions running, the close waits for a confirmation. Whether it
/// does so, and so the window stays open for now.
pub fn confirm_close(app: &AppHandle, label: &str) -> bool {
    let desktop = app.state::<Arc<Desktop>>().inner().clone();
    let running = desktop.quit.remote(app, Some(label));
    if running == 0 {
        return false;
    }
    if desktop.quit.asking.lock().unwrap().as_deref() == Some(label) {
        return true;
    }
    if !desktop
        .quit
        .closing
        .lock()
        .unwrap()
        .insert(label.to_owned())
    {
        return true;
    }
    let Some(window) = app.get_webview_window(label) else {
        desktop.quit.closing.lock().unwrap().remove(label);
        return false;
    };
    let host = desktop
        .ssh
        .name(app, label)
        .unwrap_or_else(|| "这台主机".to_owned());
    let (app, label) = (app.clone(), label.to_owned());
    app.dialog()
        .message(format!(
            "有 {running} 个会话正在 {host} 上运行，关闭窗口会断开连接并中断它们。重新连接后可以接着做。"
        ))
        .title("要关闭这个窗口吗？")
        .kind(MessageDialogKind::Warning)
        .parent(&window)
        .buttons(MessageDialogButtons::OkCancelCustom(
            "关闭".into(),
            "取消".into(),
        ))
        .show(move |confirmed| {
            app.state::<Arc<Desktop>>()
                .quit
                .closing
                .lock()
                .unwrap()
                .remove(&label);
            if confirmed && let Some(window) = app.get_webview_window(&label) {
                let _ = window.destroy();
            }
        });
    true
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
    let running = desktop.quit.running(app, stop);
    if running == 0 {
        proceed(app, stop);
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
    if desktop.quit.asking.lock().unwrap().is_some() {
        return;
    }
    // A sheet on the window in front (excluding Quick Entry and windows that
    // already have a close confirmation sheet open; for local service restarts,
    // never attach to an SSH window so `clear_local` always clears `asking`),
    // else on the main window brought forward.
    let closing_labels = desktop.quit.closing.lock().unwrap().clone();
    let parent = app
        .webview_windows()
        .into_values()
        .find(|window| {
            let label = window.label();
            label != crate::quick::LABEL
                && !closing_labels.contains(label)
                && (!matches!(stop, Stop::Restart) || window::shows_workspace(label))
                && window.is_focused().unwrap_or(false)
        })
        .or_else(|| {
            if let Some(quick) = app.get_webview_window(crate::quick::LABEL) {
                let _ = quick.hide();
            }
            window::show(app);
            app.get_webview_window(window::MAIN)
        });
    let (attached, generation) = {
        let mut asking = desktop.quit.asking.lock().unwrap();
        if asking.is_some() {
            return;
        }
        let attached = parent
            .as_ref()
            .map_or(window::MAIN, |window| window.label())
            .to_owned();
        *asking = Some(attached.clone());
        let generation = desktop
            .quit
            .asking_generation
            .fetch_add(1, Ordering::AcqRel)
            + 1;
        (attached, generation)
    };
    if let Some(window) = parent {
        dialog = dialog.parent(&window);
    }
    let app = app.clone();
    dialog.show(move |confirmed| {
        let desktop = app.state::<Arc<Desktop>>();
        let mut asking = desktop.quit.asking.lock().unwrap();
        let is_current = asking.as_deref() == Some(attached.as_str())
            && desktop.quit.asking_generation.load(Ordering::Acquire) == generation;
        if is_current {
            *asking = None;
        }
        drop(asking);
        if confirmed && is_current {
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
