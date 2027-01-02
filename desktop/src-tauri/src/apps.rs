//! The applications the workspace page opens a folder in, as Claude Code's
//! "Open in" does: the known editors and terminals installed, and Finder.

use crate::{Desktop, commands::in_local_workspace};
use base64::Engine;
use objc2_app_kit::NSWorkspace;
use objc2_foundation::NSString;
use serde::Serialize;
use std::{
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::Arc,
    time::{Duration, Instant},
};
use tauri::{AppHandle, Manager, WebviewWindow};

#[derive(Clone, Copy, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
enum Kind {
    Editor,
    Terminal,
    Finder,
}

/// The applications offered, by bundle identifier, in menu order; each
/// opens a folder handed to it by `open -b`.
const KNOWN: [(&str, &str, Kind); 20] = [
    ("com.microsoft.VSCode", "VS Code", Kind::Editor),
    (
        "com.microsoft.VSCodeInsiders",
        "VS Code Insiders",
        Kind::Editor,
    ),
    ("com.todesktop.230313mzl4w4u92", "Cursor", Kind::Editor),
    ("com.exafunction.windsurf", "Windsurf", Kind::Editor),
    ("dev.zed.Zed", "Zed", Kind::Editor),
    ("com.sublimetext.4", "Sublime Text", Kind::Editor),
    ("com.jetbrains.intellij", "IntelliJ IDEA", Kind::Editor),
    (
        "com.jetbrains.intellij.ce",
        "IntelliJ IDEA CE",
        Kind::Editor,
    ),
    ("com.jetbrains.WebStorm", "WebStorm", Kind::Editor),
    ("com.jetbrains.pycharm", "PyCharm", Kind::Editor),
    ("com.jetbrains.pycharm.ce", "PyCharm CE", Kind::Editor),
    ("com.jetbrains.goland", "GoLand", Kind::Editor),
    ("com.jetbrains.rustrover", "RustRover", Kind::Editor),
    ("com.google.android.studio", "Android Studio", Kind::Editor),
    ("com.apple.dt.Xcode", "Xcode", Kind::Editor),
    ("com.apple.Terminal", "Terminal", Kind::Terminal),
    ("com.googlecode.iterm2", "iTerm", Kind::Terminal),
    ("com.mitchellh.ghostty", "Ghostty", Kind::Terminal),
    ("dev.warp.Warp-Stable", "Warp", Kind::Terminal),
    ("com.apple.finder", "Finder", Kind::Finder),
];

#[derive(Serialize)]
pub struct InstalledApp {
    id: &'static str,
    name: &'static str,
    kind: Kind,
    /// A 64-pixel PNG data URL of the application's icon.
    #[serde(skip_serializing_if = "Option::is_none")]
    icon: Option<String>,
}

/// The known applications installed, with their icons.
#[tauri::command]
pub async fn installed_apps(
    app: AppHandle,
    window: WebviewWindow,
) -> Result<Vec<InstalledApp>, String> {
    if !in_local_workspace(&app, &window)? {
        return Err("Applications are only listed for the local workspace".into());
    }
    let desktop = app.state::<Arc<Desktop>>().inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        let bundles: Vec<(&'static str, &'static str, Kind, PathBuf)> = KNOWN
            .iter()
            .filter_map(|&(id, name, kind)| {
                let bundle = locate(id)?;
                Some((id, name, kind, bundle))
            })
            .collect();
        let icons = std::sync::Mutex::new(vec![None::<Option<String>>; bundles.len()]);
        std::thread::scope(|scope| {
            let workers = bundles.len().min(4);
            for worker in 0..workers {
                let bundles = &bundles;
                let icons = &icons;
                let desktop = &desktop;
                scope.spawn(move || {
                    let mut index = worker;
                    while index < bundles.len() {
                        let icon = desktop.icon(&bundles[index].3);
                        icons.lock().unwrap()[index] = Some(icon);
                        index += workers;
                    }
                });
            }
        });
        let icons = icons.into_inner().unwrap();
        bundles
            .into_iter()
            .zip(icons)
            .map(|((id, name, kind, _), icon)| InstalledApp {
                id,
                name,
                kind,
                icon: icon.expect("every worker slot is filled"),
            })
            .collect()
    })
    .await
    .map_err(|error| error.to_string())
}

/// Opens an absolute path in a known application. Finder shows a file in
/// its folder rather than opening it.
#[tauri::command]
pub async fn open_in_app(
    app: AppHandle,
    window: WebviewWindow,
    id: String,
    path: String,
) -> Result<(), String> {
    if !in_local_workspace(&app, &window)? {
        return Err("Opening other applications is only available in the local workspace".into());
    }
    let &(id, _, kind) = KNOWN
        .iter()
        .find(|(known, _, _)| *known == id)
        .ok_or_else(|| format!("{id} is not an application Lacus opens folders in"))?;
    let target = PathBuf::from(&path);
    if !target.is_absolute() {
        return Err(format!("{path} does not exist"));
    }
    tauri::async_runtime::spawn_blocking(move || {
        let resolved =
            std::fs::canonicalize(&target).map_err(|_| format!("{path} does not exist"))?;
        let runnable = crate::commands::is_runnable(&resolved);
        if kind == Kind::Terminal && (!resolved.is_dir() || runnable) {
            return Err(format!("{path} is not a folder"));
        }
        if kind != Kind::Finder
            && (runnable || (!resolved.is_dir() && !crate::commands::openable(&resolved)))
        {
            return Err(format!("{path} cannot be opened directly in this application"));
        }
        let reveal_in_finder = kind == Kind::Finder && (!resolved.is_dir() || runnable);
        let mut command = Command::new("/usr/bin/open");
        if reveal_in_finder {
            command.arg("-R");
        } else {
            command.args(["-b", id]);
        }
        let mut child = command
            .arg(if reveal_in_finder {
                &target
            } else {
                &resolved
            })
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|error| error.to_string())?;
        let stderr_reader = child.stderr.take().map(|mut pipe| {
            std::thread::spawn(move || {
                use std::io::Read as _;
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
        let deadline = Instant::now() + Duration::from_secs(5);
        let status = loop {
            match child.try_wait() {
                Ok(Some(status)) => break status,
                Ok(None) if Instant::now() >= deadline => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err("Opening the application timed out".into());
                }
                Ok(None) => std::thread::sleep(Duration::from_millis(25)),
                Err(error) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(error.to_string());
                }
            }
        };
        if status.success() {
            Ok(())
        } else {
            let stderr = stderr_reader
                .and_then(|handle| handle.join().ok())
                .unwrap_or_default();
            Err(String::from_utf8_lossy(&stderr).trim().to_owned())
        }
    })
    .await
    .map_err(|error| error.to_string())?
}

/// Where Launch Services finds the application with this bundle identifier.
fn locate(id: &str) -> Option<PathBuf> {
    objc2::rc::autoreleasepool(|_| {
        let url = NSWorkspace::sharedWorkspace()
            .URLForApplicationWithBundleIdentifier(&NSString::from_str(id))?;
        Some(PathBuf::from(url.path()?.to_string()))
    })
}

impl Desktop {
    /// The icon of an application bundle, converted once per bundle path.
    fn icon(&self, bundle: &Path) -> Option<String> {
        if let Some(icon) = self.icons.lock().unwrap().get(bundle) {
            return icon.clone();
        }
        let icon = convert_icon(bundle);
        self.icons
            .lock()
            .unwrap()
            .insert(bundle.to_owned(), icon.clone());
        icon
    }
}

struct TempPng(PathBuf);

impl Drop for TempPng {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// The bundle's `CFBundleIconFile` as a 64-pixel PNG data URL, by `sips`.
fn convert_icon(bundle: &Path) -> Option<String> {
    let info = plist::Value::from_file(bundle.join("Contents/Info.plist")).ok()?;
    let name = info.as_dictionary()?.get("CFBundleIconFile")?.as_string()?;
    let mut source = bundle.join("Contents/Resources").join(name);
    if source.extension().is_none() {
        source.set_extension("icns");
    }
    let output =
        TempPng(std::env::temp_dir().join(format!("lacus-icon-{}.png", uuid::Uuid::new_v4())));
    let mut child = Command::new("/usr/bin/sips")
        .args(["-s", "format", "png", "-Z", "64"])
        .arg(&source)
        .arg("--out")
        .arg(&output.0)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let deadline = Instant::now() + Duration::from_secs(3);
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(25)),
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
        }
    };
    let converted = status.is_some_and(|status| status.success());
    let png = converted.then(|| std::fs::read(&output.0).ok()).flatten();
    Some(format!(
        "data:image/png;base64,{}",
        base64::engine::general_purpose::STANDARD.encode(png?)
    ))
}
