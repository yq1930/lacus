//! Updates: the release manifest is read shortly after launch, every six
//! hours and from the menu; a newer build is offered on the main window and,
//! once its signature checks out, replaces the bundle before Lacus restarts.

use crate::{Desktop, Result, window};
use reqwest::{
    StatusCode,
    header::{ACCEPT, CONTENT_RANGE, ETAG, IF_RANGE, RANGE},
};
use std::{
    cmp::Ordering as Precedence,
    io::Write,
    path::Path,
    sync::{Arc, atomic::Ordering},
    time::Duration,
};
use tauri::{
    AppHandle, Manager, Url, Wry,
    window::{ProgressBarState, ProgressBarStatus},
};
use tauri_plugin_dialog::{
    DialogExt, MessageDialogBuilder, MessageDialogButtons, MessageDialogKind, MessageDialogResult,
};
use tauri_plugin_updater::{Update, UpdaterExt};

const FIRST_CHECK: Duration = Duration::from_secs(10);
const CHECK_INTERVAL: Duration = Duration::from_secs(6 * 60 * 60);
const SKIP_FILE: &str = "desktop-update.json";
const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);
/// A download that receives nothing for this long resumes from where it stopped.
const IDLE_TIMEOUT: Duration = Duration::from_secs(60);
/// Download attempts in a row that receive nothing before the update gives up.
const ATTEMPTS: u32 = 4;
/// A release package larger than this is refused.
const MAX_UPDATE_BYTES: u64 = 512 * 1024 * 1024;
/// How much of a release's notes the offer shows.
const NOTE_LINES: usize = 12;
const INSTALL: &str = "更新并重启";
const SKIP: &str = "跳过此版本";
const LATER: &str = "稍后";
const NOT_NOW: &str = "暂不更新";
const OK: &str = "好";

/// What started a check. A scheduled check offers only an update that was not
/// skipped, only while the window is on screen, and keeps failures to the log;
/// the menu always answers.
#[derive(Clone, Copy, PartialEq)]
pub enum Trigger {
    Schedule,
    Menu,
}

/// What `build-info.json` records about the running bundle.
#[derive(Default, serde::Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct BuildInfo {
    pub version: Option<String>,
    pub source_commit: Option<String>,
    pub built_at: Option<String>,
}

struct UpdatingGuard {
    desktop: Arc<Desktop>,
    armed: bool,
}

impl UpdatingGuard {
    fn acquire(desktop: Arc<Desktop>) -> Option<Self> {
        (!desktop.updating.swap(true, Ordering::AcqRel)).then_some(Self {
            desktop,
            armed: true,
        })
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for UpdatingGuard {
    fn drop(&mut self) {
        if self.armed {
            self.desktop.updating.store(false, Ordering::Release);
        }
    }
}

impl BuildInfo {
    pub fn read(app: &AppHandle) -> Self {
        app.path()
            .resource_dir()
            .ok()
            .and_then(|directory| std::fs::read(directory.join("build-info.json")).ok())
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default()
    }

    /// The build time in the form a release version carries after `+`.
    pub fn stamp(&self) -> Option<String> {
        let digits: String = self
            .built_at
            .as_deref()?
            .chars()
            .take("2026-01-01T00:00:00".len())
            .filter(char::is_ascii_digit)
            .collect();
        (digits.len() == 14).then_some(digits)
    }

    fn describe(&self, app: &AppHandle) -> String {
        match (self.stamp(), self.source_commit.as_deref()) {
            (Some(stamp), Some(commit)) => built(&stamp, commit),
            _ => app.package_info().version.to_string(),
        }
    }
}

/// Starts the scheduled checks: in release builds, or in any build pointed at
/// another manifest by `LACUS_UPDATE_ENDPOINT`; `LACUS_UPDATE_CHECK=0` turns
/// them off.
pub fn watch(app: &AppHandle) {
    let enabled = std::env::var_os("LACUS_UPDATE_CHECK").is_none_or(|value| value != "0")
        && (!cfg!(debug_assertions) || std::env::var_os("LACUS_UPDATE_ENDPOINT").is_some());
    if !enabled {
        return;
    }
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(FIRST_CHECK).await;
        loop {
            check(&app, Trigger::Schedule).await;
            tokio::time::sleep(CHECK_INTERVAL).await;
        }
    });
}

/// Looks for a newer build and offers it. Nothing else starts while a check,
/// an open offer or an install is under way.
pub async fn check(app: &AppHandle, trigger: Trigger) {
    let desktop = app.state::<Arc<Desktop>>().inner().clone();
    let Some(guard) = UpdatingGuard::acquire(desktop.clone()) else {
        return;
    };
    let build = BuildInfo::read(app);
    match find(app, &build).await {
        Ok(Some(update)) if trigger == Trigger::Menu || offerable(app, &desktop, &update).await => {
            offer(app, desktop, &build, update, trigger, guard);
        }
        Ok(None) if trigger == Trigger::Menu => tell(
            app,
            MessageDialogKind::Info,
            "Lacus 已是最新版本",
            format!("当前：{}", build.describe(app)),
            guard,
        ),
        Err(error) if trigger == Trigger::Menu => tell(
            app,
            MessageDialogKind::Error,
            "检查更新失败",
            error.to_string(),
            guard,
        ),
        Err(error) => eprintln!("Lacus update check: {error}"),
        Ok(_) => {}
    }
}

/// The release the manifest names when it is newer than this build: a higher
/// version, or the same version built later.
async fn find(app: &AppHandle, build: &BuildInfo) -> Result<Option<Update>> {
    let built = build.stamp();
    let mut updater =
        app.updater_builder()
            .version_comparator(move |current, release| {
                match release.version.cmp_precedence(&current) {
                    Precedence::Equal => built
                        .as_deref()
                        .zip(stamp_of(&release.version.build))
                        .is_some_and(|(built, stamp)| stamp > built),
                    precedence => precedence.is_gt(),
                }
            });
    if let Some(endpoint) = std::env::var_os("LACUS_UPDATE_ENDPOINT") {
        updater = updater.endpoints(vec![Url::parse(&endpoint.to_string_lossy())?])?;
    }
    Ok(updater.build()?.check().await?)
}

/// The build time a release version carries after `+`, before its commit.
fn stamp_of(build: &str) -> Option<&str> {
    let stamp = build.split('.').next()?;
    (stamp.len() == 14 && stamp.bytes().all(|byte| byte.is_ascii_digit())).then_some(stamp)
}

fn built(stamp: &str, commit: &str) -> String {
    let commit: String = commit.chars().take(7).collect();
    format!(
        "构建于 {}-{}-{}，提交 {commit}",
        &stamp[..4],
        &stamp[4..6],
        &stamp[6..8]
    )
}

fn describe_release(version: &str) -> String {
    let parts = version
        .split_once('+')
        .and_then(|(_, build)| Some((stamp_of(build)?, build.split('.').nth(1)?)));
    match parts {
        Some((stamp, commit)) => built(stamp, commit),
        None => version.to_owned(),
    }
}

async fn offerable(app: &AppHandle, desktop: &Desktop, update: &Update) -> bool {
    let on_screen = app.get_webview_window(window::MAIN).is_some_and(|main| {
        main.is_visible().unwrap_or(false) && !main.is_minimized().unwrap_or(true)
    });
    if !on_screen {
        return false;
    }
    let home = desktop.service.home().to_path_buf();
    skipped(home).await.as_deref() != Some(update.version.as_str())
}

/// A scheduled offer waits on the window without taking the focus, so a key
/// pressed in another app cannot answer it; one the menu asked for comes to the
/// front.
fn offer(
    app: &AppHandle,
    desktop: Arc<Desktop>,
    build: &BuildInfo,
    update: Update,
    trigger: Trigger,
    guard: UpdatingGuard,
) {
    let notes = update
        .body
        .as_deref()
        .map(str::trim)
        .filter(|notes| !notes.is_empty())
        .map(|notes| {
            let lines: Vec<&str> = notes.lines().take(NOTE_LINES).collect();
            format!("\n\n{}", lines.join("\n"))
        })
        .unwrap_or_default();
    let message = format!(
        "当前：{}\n最新：{}{notes}\n\n更新会先下载并校验新版本，完成后 Lacus 自动重启，正在运行的任务会中断。",
        build.describe(app),
        describe_release(&update.version),
    );
    if trigger == Trigger::Menu {
        window::show(app);
    }
    let Some(dialog) = sheet(app, MessageDialogKind::Info, "Lacus 有新版本", message) else {
        return;
    };
    let handle = app.clone();
    // The first button is the default one, which Return presses: installing
    // restarts Lacus and stops its running tasks, so it takes a click.
    dialog
        .buttons(MessageDialogButtons::YesNoCancelCustom(
            LATER.into(),
            INSTALL.into(),
            SKIP.into(),
        ))
        .show_with_result(move |answer| match answer {
            MessageDialogResult::Custom(label) if label == INSTALL => {
                tauri::async_runtime::spawn(install(handle, desktop, update, guard));
            }
            MessageDialogResult::Custom(label) if label == SKIP => {
                let home = desktop.service.home().to_path_buf();
                let version = update.version.clone();
                tauri::async_runtime::spawn(async move {
                    let written =
                        tauri::async_runtime::spawn_blocking(move || skip(&home, &version)).await;
                    match written {
                        Ok(Ok(())) => {}
                        Ok(Err(error)) => eprintln!("Lacus update skip: {error}"),
                        Err(error) => eprintln!("Lacus update skip: {error}"),
                    }
                    drop(guard);
                });
            }
            _ => drop(guard),
        });
}

/// Downloads the release and checks its signature, stops the service with the
/// running bundle's own CLI, swaps the bundle and restarts. A download that
/// gives up or a signature failure leaves Lacus running as it was; a failed
/// swap restores the previous bundle, which the restart then opens.
async fn install(app: AppHandle, desktop: Arc<Desktop>, update: Update, mut guard: UpdatingGuard) {
    let main = app.get_webview_window(window::MAIN);
    let progress = |progress: Option<u64>| {
        if let Some(main) = &main {
            let status = progress.map_or(ProgressBarStatus::None, |_| ProgressBarStatus::Normal);
            let _ = main.set_progress_bar(ProgressBarState {
                status: Some(status),
                progress,
            });
        }
    };
    let mut shown = None;
    let downloaded = download(&update, |received, total| {
        let percent = total.map(|total| (received.saturating_mul(100) / total.max(1)).min(100));
        if percent != shown {
            shown = percent;
            progress(Some(percent.unwrap_or(0)));
        }
    })
    .await;
    let downloaded = match downloaded {
        Ok(bytes) => {
            let verifier = update.clone();
            match tauri::async_runtime::spawn_blocking(move || {
                verifier.verify(&bytes).map(|()| bytes)
            })
            .await
            {
                Ok(result) => result.map_err(|error| error.to_string()),
                Err(error) => Err(error.to_string()),
            }
        }
        Err(error) => Err(error.to_string()),
    };
    progress(None);
    let bytes = match downloaded {
        Ok(bytes) => bytes,
        Err(error) => {
            tell(
                &app,
                MessageDialogKind::Error,
                "Lacus 更新失败",
                format!(
                    "无法下载或校验新版本：{error}\n\nLacus 保持当前版本，可以稍后从“Lacus > 检查更新…”重试。"
                ),
                guard,
            );
            return;
        }
    };
    // Sessions may have started while it downloaded: as quitting does, the
    // restart asks first while any runs.
    let running = desktop.quit.running(&app, crate::quit::Stop::Quit);
    if running > 0 && !restart_now(&app, running).await {
        return;
    }
    if let Some(main) = &main
        && let Ok(boot) = Url::parse(window::BOOT_URL)
    {
        let _ = main.navigate(boot);
    }
    window::remember_sync_async(&app).await;
    let ssh_app = app.clone();
    let ssh = desktop.ssh.clone();
    let ssh_stop = tauri::async_runtime::spawn_blocking(move || ssh.quit(&ssh_app));
    desktop.awake.shutdown().await;
    if let Err(error) = desktop.service.quit(&app).await {
        eprintln!("Lacus update: {error}");
    }
    let _ = ssh_stop.await;
    let installer = update.clone();
    let installed =
        match tauri::async_runtime::spawn_blocking(move || installer.install(bytes)).await {
            Ok(result) => result.map_err(|error| error.to_string()),
            Err(error) => Err(error.to_string()),
        };
    match installed {
        Ok(()) => {
            guard.disarm();
            app.request_restart();
        }
        Err(error) => {
            guard.disarm();
            let message = format!("无法替换应用：{error}\n\nLacus 将以当前版本重新启动。");
            window::show(&app);
            match sheet(&app, MessageDialogKind::Error, "Lacus 更新失败", message) {
                Some(dialog) => {
                    let handle = app.clone();
                    dialog
                        .buttons(MessageDialogButtons::OkCustom(OK.into()))
                        .show(move |_| handle.request_restart());
                }
                None => app.request_restart(),
            }
        }
    }
}

/// Whether to restart into the downloaded update while `running` Sessions run.
/// The download ends unprompted, so the question waits on the window without
/// taking the focus, and its default button, which Return presses, keeps the
/// sessions running.
async fn restart_now(app: &AppHandle, running: u32) -> bool {
    window::reveal(app);
    let message = format!(
        "新版本已下载并通过校验。有 {running} 个会话正在运行，现在重启会中断它们，重新打开后可以接着做。\n\n选“{NOT_NOW}”则保持当前版本，可以稍后从“Lacus > 检查更新…”再更新。"
    );
    let Some(dialog) = sheet(
        app,
        MessageDialogKind::Warning,
        "要现在重启并更新吗？",
        message,
    ) else {
        return false;
    };
    let (sender, receiver) = tokio::sync::oneshot::channel();
    dialog
        .buttons(MessageDialogButtons::OkCancelCustom(
            NOT_NOW.into(),
            INSTALL.into(),
        ))
        .show_with_result(move |answer| {
            let _ = sender
                .send(matches!(answer, MessageDialogResult::Custom(label) if label == INSTALL));
        });
    receiver.await.unwrap_or(false)
}

/// Downloads the release package. A connection that drops or stays idle for
/// `IDLE_TIMEOUT` resumes from the bytes already received; the download gives
/// up after `ATTEMPTS` attempts in a row that receive nothing.
async fn download(update: &Update, mut progress: impl FnMut(u64, Option<u64>)) -> Result<Vec<u8>> {
    // Already installed when the updater has made a request.
    let _ = rustls::crypto::ring::default_provider().install_default();
    let client = reqwest::Client::builder()
        .user_agent("Lacus")
        .connect_timeout(CONNECT_TIMEOUT)
        .read_timeout(IDLE_TIMEOUT)
        .build()?;
    let (mut bytes, mut total, mut stalled, mut etag) = (Vec::new(), None, 0, None);
    loop {
        let received = bytes.len();
        let mut too_large = false;
        let attempt = resume(
            &client,
            update,
            &mut bytes,
            &mut total,
            &mut etag,
            &mut too_large,
            &mut progress,
        )
        .await;
        if too_large {
            return Err(format!("更新包超过 {} MiB 上限", MAX_UPDATE_BYTES / (1024 * 1024)).into());
        }
        if attempt.is_ok() && total.is_none_or(|total| bytes.len() as u64 >= total) {
            return Ok(bytes);
        }
        stalled = if bytes.len() > received {
            0
        } else {
            stalled + 1
        };
        if stalled == ATTEMPTS {
            return Err(attempt
                .err()
                .map_or_else(|| "下载多次中断".into(), Into::into));
        }
        tokio::time::sleep(Duration::from_secs(1 << stalled)).await;
    }
}

/// One request for the bytes not received yet; a server that ignores `Range`
/// sends the whole package again.
async fn resume(
    client: &reqwest::Client,
    update: &Update,
    bytes: &mut Vec<u8>,
    total: &mut Option<u64>,
    etag: &mut Option<String>,
    too_large: &mut bool,
    progress: &mut impl FnMut(u64, Option<u64>),
) -> Result<()> {
    let mut restarted = false;
    loop {
        let resuming = !bytes.is_empty();
        let mut request = client
            .get(update.download_url.clone())
            .header(ACCEPT, "application/octet-stream");
        if resuming {
            request = request.header(RANGE, format!("bytes={}-", bytes.len()));
            if let Some(etag) = etag.as_deref() {
                request = request.header(IF_RANGE, etag);
            }
        }
        let response = request.send().await?;
        if response.status() == StatusCode::RANGE_NOT_SATISFIABLE && resuming && !restarted {
            bytes.clear();
            *total = None;
            *etag = None;
            restarted = true;
            continue;
        }
        let mut response = response.error_for_status()?;
        let status = response.status();
        let response_etag = response
            .headers()
            .get(ETAG)
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned);
        if status == StatusCode::PARTIAL_CONTENT {
            let parsed = response
                .headers()
                .get(CONTENT_RANGE)
                .and_then(|value| value.to_str().ok())
                .and_then(content_range);
            let consistent = parsed.is_some_and(|(start, parsed_total)| {
                start == bytes.len() as u64
                    && parsed_total.is_none_or(|parsed_total| {
                        total.is_none_or(|total| parsed_total == total)
                    })
                    && response_etag
                        .as_deref()
                        .is_none_or(|response_etag| etag.as_deref().is_none_or(|etag| response_etag == etag))
            });
            if !consistent {
                bytes.clear();
                *total = None;
                *etag = None;
                if restarted {
                    return Err("服务器返回的断点范围无效".into());
                }
                restarted = true;
                continue;
            }
            if let Some(parsed_total) = parsed.and_then(|(_, total)| total)
                && parsed_total > MAX_UPDATE_BYTES
            {
                *too_large = true;
                return Err(
                    format!("更新包超过 {} MiB 上限", MAX_UPDATE_BYTES / (1024 * 1024)).into(),
                );
            }
            if total.is_none() {
                *total = parsed.and_then(|(_, total)| total);
            }
            if etag.is_none() {
                *etag = response_etag;
            }
        } else if status == StatusCode::OK {
            if resuming {
                bytes.clear();
            }
            if response
                .content_length()
                .is_some_and(|len| len > MAX_UPDATE_BYTES)
            {
                *too_large = true;
                return Err(
                    format!("更新包超过 {} MiB 上限", MAX_UPDATE_BYTES / (1024 * 1024)).into(),
                );
            }
            *total = response.content_length();
            *etag = response_etag;
        } else {
            bytes.clear();
            if response
                .content_length()
                .is_some_and(|len| len > MAX_UPDATE_BYTES)
            {
                *too_large = true;
                return Err(
                    format!("更新包超过 {} MiB 上限", MAX_UPDATE_BYTES / (1024 * 1024)).into(),
                );
            }
            *total = response.content_length();
            *etag = response_etag;
        }
        while let Some(chunk) = response.chunk().await? {
            if (bytes.len() as u64).saturating_add(chunk.len() as u64) > MAX_UPDATE_BYTES {
                *too_large = true;
                return Err(
                    format!("更新包超过 {} MiB 上限", MAX_UPDATE_BYTES / (1024 * 1024)).into(),
                );
            }
            bytes.extend_from_slice(&chunk);
            progress(bytes.len() as u64, *total);
        }
        return Ok(());
    }
}

fn content_range(value: &str) -> Option<(u64, Option<u64>)> {
    let (range, total_raw) = value.trim().strip_prefix("bytes ")?.split_once('/')?;
    let (start_raw, end_raw) = range.split_once('-')?;
    let start: u64 = start_raw.trim().parse().ok()?;
    let end: u64 = end_raw.trim().parse().ok()?;
    if end < start {
        return None;
    }
    let total = match total_raw.trim() {
        "*" => None,
        digits => {
            let parsed: u64 = digits.parse().ok()?;
            if end >= parsed {
                return None;
            }
            Some(parsed)
        }
    };
    Some((start, total))
}

/// A dialog as a sheet on the main window: without a parent, macOS may not
/// present it and its silent answer would be taken.
fn sheet(
    app: &AppHandle,
    kind: MessageDialogKind,
    title: &str,
    message: String,
) -> Option<MessageDialogBuilder<Wry>> {
    let main = app.get_webview_window(window::MAIN)?;
    Some(
        app.dialog()
            .message(message)
            .title(title)
            .kind(kind)
            .parent(&main),
    )
}

/// Answers something the user asked for, in front, holding `guard` until
/// the sheet is dismissed so checks cannot stack.
fn tell(
    app: &AppHandle,
    kind: MessageDialogKind,
    title: &str,
    message: String,
    guard: UpdatingGuard,
) {
    window::show(app);
    if let Some(dialog) = sheet(app, kind, title, message) {
        dialog
            .buttons(MessageDialogButtons::OkCustom(OK.into()))
            .show(move |_| drop(guard));
    }
}

/// The version the user chose to skip, kept in the Desktop home.
async fn skipped(home: std::path::PathBuf) -> Option<String> {
    tauri::async_runtime::spawn_blocking(move || {
        let bytes = std::fs::read(home.join(SKIP_FILE)).ok()?;
        let value: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
        value["skippedVersion"].as_str().map(str::to_owned)
    })
    .await
    .ok()
    .flatten()
}

fn skip(home: &Path, version: &str) -> std::io::Result<()> {
    let staged = home.join(format!("{SKIP_FILE}.{}.tmp", uuid::Uuid::new_v4()));
    let result = (|| -> std::io::Result<()> {
        let mut file = std::fs::File::create(&staged)?;
        file.write_all(&serde_json::to_vec_pretty(
            &serde_json::json!({ "skippedVersion": version }),
        )?)?;
        file.sync_all()?;
        drop(file);
        std::fs::rename(&staged, home.join(SKIP_FILE))
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&staged);
    }
    result
}
