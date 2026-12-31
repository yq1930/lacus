//! Keeps the Mac from idle-sleeping while a Session runs, as Claude Code's
//! desktop app does. The display may still sleep, and closing the lid still
//! sleeps the Mac.

use crate::{Desktop, window::shows_workspace};
use std::{
    collections::{HashMap, HashSet},
    io,
    process::{Child, Command, Stdio},
    sync::{Arc, Mutex},
};
use tauri::{AppHandle, Manager, State, WebviewWindow};

/// The windows holding an assertion and the `caffeinate` process, while one
/// runs.
#[derive(Default)]
pub struct KeepAwake(Mutex<AwakeState>);

#[derive(Default)]
struct AwakeState {
    active_windows: HashSet<String>,
    window_seq: HashMap<String, (Option<String>, u64)>,
    child: Option<Child>,
    starting: bool,
}

struct StartingGuard<'a>(&'a Mutex<AwakeState>);

impl StartingGuard<'_> {
    fn disarm(self) {
        std::mem::forget(self);
    }
}

impl Drop for StartingGuard<'_> {
    fn drop(&mut self) {
        self.0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .starting = false;
    }
}

fn spawn_caffeinate() -> io::Result<Child> {
    Command::new("/usr/bin/caffeinate")
        .args(["-i", "-w", &std::process::id().to_string()])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
}

fn stop_caffeinate(mut child: Child) {
    let _ = child.kill();
    let _ = child.wait();
}

impl KeepAwake {
    /// Holds the assertion while any window is active. `caffeinate -w` also
    /// lets it go when Lacus exits without releasing it.
    pub async fn set_window(
        &self,
        app: &AppHandle,
        desktop: &Desktop,
        label: String,
        active: bool,
        epoch: Option<String>,
        seq: Option<u64>,
    ) -> io::Result<()> {
        let (start, stopped, starting) = {
            let mut state = self.0.lock().unwrap();
            if desktop.service.workspace().is_none() {
                return Ok(());
            }
            if active && app.get_webview_window(&label).is_none() {
                return Ok(());
            }
            if let (Some(epoch), Some(seq)) = (epoch, seq) {
                let entry = state.window_seq.entry(label.clone()).or_default();
                if entry.0.as_ref() == Some(&epoch) {
                    if seq <= entry.1 {
                        return Ok(());
                    }
                    entry.1 = seq;
                } else {
                    entry.0 = Some(epoch);
                    entry.1 = seq;
                }
            }
            if let Some(child) = state.child.as_mut()
                && matches!(child.try_wait(), Ok(Some(_)))
            {
                state.child = None;
            }
            let was_holding = !state.active_windows.is_empty();
            state
                .active_windows
                .retain(|existing| app.get_webview_window(existing).is_some());
            if active {
                state.active_windows.insert(label);
            } else {
                state.active_windows.remove(&label);
            }
            let holding = !state.active_windows.is_empty();
            let start = holding && state.child.is_none() && !state.starting;
            if start {
                state.starting = true;
            }
            let starting = start.then(|| StartingGuard(&self.0));
            let stopped = if was_holding && !holding {
                state.child.take()
            } else {
                None
            };
            (start, stopped, starting)
        };
        if let Some(child) = stopped {
            stop_caffeinate_async(child).await?;
        }
        if start {
            let spawned = tauri::async_runtime::spawn_blocking(spawn_caffeinate)
                .await
                .map_err(io::Error::other)
                .and_then(|result| result);
            match spawned {
                Ok(child) => {
                    let mut child = Some(child);
                    {
                        let mut state = self.0.lock().unwrap();
                        state.starting = false;
                        state
                            .active_windows
                            .retain(|existing| app.get_webview_window(existing).is_some());
                        if desktop.service.workspace().is_some()
                            && !state.active_windows.is_empty()
                            && state.child.is_none()
                        {
                            state.child = child.take();
                        }
                        if let Some(starting) = starting {
                            starting.disarm();
                        }
                    }
                    if let Some(child) = child {
                        stop_caffeinate_async(child).await?;
                    }
                }
                Err(error) => {
                    {
                        let mut state = self.0.lock().unwrap();
                        state.starting = false;
                        if let Some(starting) = starting {
                            starting.disarm();
                        }
                    }
                    return Err(error);
                }
            }
        }
        Ok(())
    }

    /// Forgets a destroyed window, dropping the assertion when it was the
    /// last one holding it.
    pub fn clear_window(&self, label: &str) {
        let child = {
            let mut state = self.0.lock().unwrap();
            state.active_windows.remove(label);
            state.window_seq.remove(label);
            if state.active_windows.is_empty() {
                state.child.take()
            } else {
                None
            }
        };
        if let Some(child) = child {
            std::mem::drop(tauri::async_runtime::spawn_blocking(move || {
                stop_caffeinate(child)
            }));
        }
    }

    /// Releases every local window's assertion synchronously (spawning the
    /// blocking `caffeinate` cleanup) when the local service stops or restarts.
    pub fn clear_all(&self) {
        let child = {
            let mut state = self.0.lock().unwrap();
            state.active_windows.clear();
            state.window_seq.clear();
            state.child.take()
        };
        if let Some(child) = child {
            std::mem::drop(tauri::async_runtime::spawn_blocking(move || {
                stop_caffeinate(child)
            }));
        }
    }

    /// Releases every window's assertion and terminates `caffeinate`.
    pub async fn shutdown(&self) {
        let child = {
            let mut state = self.0.lock().unwrap();
            state.active_windows.clear();
            state.window_seq.clear();
            state.child.take()
        };
        if let Some(child) = child {
            let _ = stop_caffeinate_async(child).await;
        }
    }
}

async fn stop_caffeinate_async(child: Child) -> io::Result<()> {
    tauri::async_runtime::spawn_blocking(move || stop_caffeinate(child))
        .await
        .map_err(io::Error::other)?;
    Ok(())
}

/// The workspace page reports whether a Session is running.
#[tauri::command]
pub async fn keep_awake(
    window: WebviewWindow,
    state: State<'_, Arc<Desktop>>,
    active: bool,
    epoch: Option<String>,
    seq: Option<u64>,
) -> Result<(), String> {
    let url = window.url().map_err(|error| error.to_string())?;
    if !shows_workspace(window.label()) || !state.service.in_workspace(&url) {
        return Err("Keeping the computer awake is only available in the local workspace".into());
    }
    state
        .awake
        .set_window(window.app_handle(), &state, window.label().to_owned(), active, epoch, seq)
        .await
        .map_err(|error| error.to_string())
}
