//! Native macOS TCC commands for Settings → Computer use: report the
//! permissions of the Lacus.app process, ask macOS for one from that process,
//! and restart or reveal the local service.

use crate::commands::in_local_workspace;
use serde::Serialize;
use std::{
    ffi::c_void,
    io::Read as _,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::Mutex,
    time::{Duration, Instant},
};
use tauri::{AppHandle, WebviewWindow};
use tauri_plugin_opener::OpenerExt;
use tauri_plugin_shell::{ShellExt, process::CommandEvent};

#[repr(C)]
struct CFDictionaryKeyCallBacks {
    version: isize,
    retain: *const c_void,
    release: *const c_void,
    copy_description: *const c_void,
    equal: *const c_void,
    hash: *const c_void,
}

#[repr(C)]
struct CFDictionaryValueCallBacks {
    version: isize,
    retain: *const c_void,
    release: *const c_void,
    copy_description: *const c_void,
    equal: *const c_void,
}

#[link(name = "ApplicationServices", kind = "framework")]
unsafe extern "C" {
    safe fn AXIsProcessTrusted() -> bool;
    fn AXIsProcessTrustedWithOptions(options: *const c_void) -> bool;
    static kAXTrustedCheckOptionPrompt: *const c_void;
}

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    safe fn CGPreflightScreenCaptureAccess() -> bool;
    safe fn CGRequestScreenCaptureAccess() -> bool;
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFDictionaryCreate(
        allocator: *const c_void,
        keys: *const *const c_void,
        values: *const *const c_void,
        num_values: isize,
        key_callbacks: *const CFDictionaryKeyCallBacks,
        value_callbacks: *const CFDictionaryValueCallBacks,
    ) -> *const c_void;
    fn CFRelease(value: *const c_void);
    static kCFBooleanTrue: *const c_void;
    static kCFTypeDictionaryKeyCallBacks: CFDictionaryKeyCallBacks;
    static kCFTypeDictionaryValueCallBacks: CFDictionaryValueCallBacks;
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DesktopPermissionInfo {
    accessibility: bool,
    screen_recording: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    bundle_path: Option<String>,
    ad_hoc_signed: bool,
}

static AD_HOC_SIGNED: Mutex<Option<bool>> = Mutex::new(None);
const COMMAND_TIMEOUT: Duration = Duration::from_secs(5);

fn bundle_of_executable(executable: &Path) -> Option<PathBuf> {
    executable
        .ancestors()
        .find(|path| path.extension().is_some_and(|extension| extension == "app"))
        .map(Path::to_path_buf)
}

pub(crate) fn bundle_path() -> Option<PathBuf> {
    let executable = std::env::current_exe().ok()?;
    let executable = std::fs::canonicalize(&executable).unwrap_or(executable);
    bundle_of_executable(&executable)
}

fn is_ad_hoc_codesign(output: &str) -> bool {
    output.lines().any(|line| {
        line.contains("Signature=adhoc")
            || line
                .split_whitespace()
                .any(|word| word.starts_with("flags=") && word.contains("adhoc"))
    })
}

fn wait_with_timeout(
    mut child: std::process::Child,
    timeout: Duration,
) -> Option<std::process::ExitStatus> {
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return Some(status),
            Ok(None) if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(10)),
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
}

/// Runs `command` with null standard input/output and bounded standard error,
/// waiting at most [`COMMAND_TIMEOUT`]. `None` means it did not execute
/// cleanly, so callers must not cache a result derived from it.
fn output_with_timeout(command: &mut Command) -> Option<(std::process::ExitStatus, Vec<u8>)> {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    let mut child = command.spawn().ok()?;
    let stderr = child.stderr.take().map(|mut pipe| {
        std::thread::spawn(move || {
            const MAX_STDERR_BYTES: usize = 64 * 1024;
            let mut bytes = Vec::new();
            let mut chunk = [0u8; 4096];
            loop {
                let read = match pipe.read(&mut chunk) {
                    Ok(read) => read,
                    Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(_) => break,
                };
                if read == 0 {
                    break;
                }
                let room = MAX_STDERR_BYTES.saturating_sub(bytes.len());
                if room > 0 {
                    bytes.extend_from_slice(&chunk[..read.min(room)]);
                }
            }
            bytes
        })
    });
    let status = wait_with_timeout(child, COMMAND_TIMEOUT)?;
    let stderr = stderr
        .and_then(|reader| reader.join().ok())
        .unwrap_or_default();
    Some((status, stderr))
}

fn ad_hoc_signed(bundle: Option<&Path>) -> bool {
    if let Some(cached) = *AD_HOC_SIGNED
        .lock()
        .unwrap_or_else(|error| error.into_inner())
    {
        return cached;
    }
    let Some(bundle) = bundle else {
        return false;
    };
    let mut command = Command::new("/usr/bin/codesign");
    command.arg("-dv").arg(bundle);
    let Some((status, stderr)) = output_with_timeout(&mut command) else {
        return false;
    };
    // A non-zero exit with no diagnostic is not a clean answer; do not cache
    // a transient failure permanently.
    if !status.success() && stderr.is_empty() {
        return false;
    }
    let signed = is_ad_hoc_codesign(&String::from_utf8_lossy(&stderr));
    *AD_HOC_SIGNED
        .lock()
        .unwrap_or_else(|error| error.into_inner()) = Some(signed);
    signed
}

fn prompt_accessibility() -> bool {
    // SAFETY: the option key and value are framework constants; the dictionary
    // owns references to them and is released after the call returns.
    unsafe {
        let keys: [*const c_void; 1] = [kAXTrustedCheckOptionPrompt];
        let values: [*const c_void; 1] = [kCFBooleanTrue];
        let options = CFDictionaryCreate(
            std::ptr::null(),
            keys.as_ptr(),
            values.as_ptr(),
            1,
            &raw const kCFTypeDictionaryKeyCallBacks,
            &raw const kCFTypeDictionaryValueCallBacks,
        );
        if options.is_null() {
            return false;
        }
        let trusted = AXIsProcessTrustedWithOptions(options);
        CFRelease(options);
        trusted
    }
}

async fn screen_recording(app: &AppHandle) -> bool {
    if CGPreflightScreenCaptureAccess() {
        return true;
    }
    const PROBE_TIMEOUT: Duration = Duration::from_secs(5);
    let Ok(command) = app.shell().sidecar("lacus-cli") else {
        return false;
    };
    let Ok((mut rx, child)) = command.args(["--probe-screen-recording"]).spawn() else {
        return false;
    };
    let waited = tokio::time::timeout(PROBE_TIMEOUT, async move {
        let mut success = false;
        while let Some(event) = rx.recv().await {
            if let CommandEvent::Terminated(status) = event {
                success = status.code == Some(0);
            }
        }
        success
    })
    .await;
    match waited {
        Ok(success) => success,
        Err(_) => {
            let _ = child.kill();
            false
        }
    }
}

async fn permission_info(app: &AppHandle) -> Result<DesktopPermissionInfo, String> {
    let bundle = bundle_path();
    let screen_recording = screen_recording(app).await;
    let ad_hoc_signed = {
        let bundle = bundle.clone();
        tauri::async_runtime::spawn_blocking(move || ad_hoc_signed(bundle.as_deref()))
            .await
            .map_err(|error| error.to_string())?
    };
    Ok(DesktopPermissionInfo {
        accessibility: AXIsProcessTrusted(),
        screen_recording,
        bundle_path: bundle.map(|path| path.to_string_lossy().into_owned()),
        ad_hoc_signed,
    })
}

fn request(permission: &str) -> Result<(), String> {
    let pane = match permission {
        "accessibility" => {
            prompt_accessibility();
            "Privacy_Accessibility"
        }
        "screenRecording" => {
            CGRequestScreenCaptureAccess();
            "Privacy_ScreenCapture"
        }
        other => return Err(format!("Unknown computer permission: {other}")),
    };
    let child = Command::new("/usr/bin/open")
        .arg(format!(
            "x-apple.systempreferences:com.apple.preference.security?{pane}"
        ))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
    if let Ok(child) = child {
        let _ = wait_with_timeout(child, COMMAND_TIMEOUT);
    }
    Ok(())
}

/// Reports whether Lacus.app itself has Accessibility and Screen Recording,
/// its bundle path, and whether its local build is ad-hoc signed.
#[tauri::command]
pub async fn computer_permission_info(
    app: AppHandle,
    window: WebviewWindow,
) -> Result<DesktopPermissionInfo, String> {
    if !in_local_workspace(&app, &window)? {
        return Err("Computer permissions are only available in the local workspace".into());
    }
    permission_info(&app).await
}

/// Asks macOS for `permission` from the Lacus.app process itself and opens
/// that page of System Settings.
#[tauri::command]
pub async fn request_computer_permission(
    app: AppHandle,
    window: WebviewWindow,
    permission: String,
) -> Result<DesktopPermissionInfo, String> {
    if !in_local_workspace(&app, &window)? {
        return Err("Computer permissions are only available in the local workspace".into());
    }
    tauri::async_runtime::spawn_blocking(move || request(&permission))
        .await
        .map_err(|error| error.to_string())??;
    permission_info(&app).await
}

/// Stops and starts the Desktop-managed local service.
#[tauri::command]
pub fn restart_local_service(app: AppHandle, window: WebviewWindow) -> Result<(), String> {
    if !in_local_workspace(&app, &window)? {
        return Err("Restarting the local service is only available in the local workspace".into());
    }
    crate::quit::request(&app, crate::quit::Stop::Restart);
    Ok(())
}

/// Shows the running Lacus.app bundle in Finder.
#[tauri::command]
pub fn reveal_app_bundle(app: AppHandle, window: WebviewWindow) -> Result<(), String> {
    if !in_local_workspace(&app, &window)? {
        return Err("Showing Lacus.app is only available in the local workspace".into());
    }
    let bundle = bundle_path().ok_or("Lacus is not running from an application bundle.")?;
    app.opener()
        .reveal_item_in_dir(&bundle)
        .map_err(|error| error.to_string())
}
