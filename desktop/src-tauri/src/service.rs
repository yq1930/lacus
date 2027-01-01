//! The local service: the bundled `lacus-cli web --no-open` under the Desktop
//! home, the workspace URL it prints, and what happens when it stops.

use crate::{Result, environment, window};
use std::{
    collections::HashSet,
    fs::OpenOptions,
    io::Write,
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tauri::{AppHandle, Manager, Url};
use tauri_plugin_dialog::{
    DialogExt, MessageDialogButtons, MessageDialogKind, MessageDialogResult,
};
use tauri_plugin_opener::OpenerExt;
use tauri_plugin_shell::{
    ShellExt,
    process::{Command, CommandChild, CommandEvent},
};

const STARTUP_TIMEOUT: Duration = Duration::from_secs(30);
const STOP_TIMEOUT: Duration = Duration::from_secs(35);
/// How much of the service's stderr a failure shows.
const STDERR_TAIL: usize = 8192;

/// Why a run ended without Desktop asking it to.
#[derive(Clone, Copy, serde::Serialize)]
#[serde(rename_all = "camelCase")]
enum Stage {
    Resources,
    Environment,
    LocalService,
    WebInitialization,
    Running,
}

struct Failure {
    stage: Stage,
    message: String,
    exit_code: Option<i32>,
}

impl Failure {
    fn new(stage: Stage, message: impl Into<String>) -> Self {
        Self {
            stage,
            message: message.into(),
            exit_code: None,
        }
    }
}

pub struct Service {
    home: PathBuf,
    resources: PathBuf,
    model_config: Option<PathBuf>,
    holder: Mutex<Option<(u64, CommandChild)>>,
    workspace: Mutex<Option<Url>>,
    /// Origins the native commands are already granted to.
    granted: Mutex<HashSet<String>>,
    /// Numbers the runs; the latest started run is the one a stop waits for.
    started: AtomicU64,
    /// The run whose exit is a failure; zero while a restart or quit is under way.
    current: AtomicU64,
    current_watch: tokio::sync::watch::Sender<u64>,
    reported: AtomicU64,
    /// The latest run whose start has connected or failed.
    settled: tokio::sync::watch::Sender<u64>,
    quitting: AtomicBool,
    /// A restart is under way; another one asked meanwhile does nothing.
    restarting: AtomicBool,
}

impl Service {
    pub fn new(home: PathBuf, resources: PathBuf, model_config: Option<PathBuf>) -> Self {
        Self {
            home,
            resources,
            model_config,
            holder: Mutex::new(None),
            workspace: Mutex::new(None),
            granted: Mutex::new(HashSet::new()),
            started: AtomicU64::new(0),
            current: AtomicU64::new(0),
            current_watch: tokio::sync::watch::channel(0).0,
            reported: AtomicU64::new(0),
            settled: tokio::sync::watch::channel(0).0,
            quitting: AtomicBool::new(false),
            restarting: AtomicBool::new(false),
        }
    }

    pub fn home(&self) -> &Path {
        &self.home
    }

    pub fn log(&self) -> PathBuf {
        self.home.join("rust/daemon.log")
    }

    /// The running service's workspace address, with its sign-in fragment.
    pub fn workspace(&self) -> Option<Url> {
        self.workspace.lock().unwrap().clone()
    }

    /// Whether `url` is on the origin of the running service's workspace.
    pub fn in_workspace(&self, url: &Url) -> bool {
        self.workspace
            .lock()
            .unwrap()
            .as_ref()
            .is_some_and(|workspace| workspace.origin() == url.origin())
    }

    /// Whether `url`'s origin was ever granted workspace capabilities in this process.
    pub fn is_granted_origin(&self, url: &Url) -> bool {
        let origin = url.origin().ascii_serialization();
        self.granted.lock().unwrap().contains(&origin)
    }

    /// Starts a run and opens its workspace in the main window once the
    /// service prints it.
    pub fn start(self: &Arc<Self>, app: &AppHandle, refresh_env: bool) {
        let run = self.started.fetch_add(1, Ordering::AcqRel) + 1;
        self.current.store(run, Ordering::Release);
        self.current_watch.send_replace(run);
        let (service, app) = (self.clone(), app.clone());
        tauri::async_runtime::spawn(async move {
            let result = service.hold(&app, run, refresh_env).await;
            service.settle(run);
            if let Err(failure) = result {
                service.report(&app, run, failure);
            }
        });
    }

    /// Stops the current run and starts a new one; the window shows the boot
    /// page meanwhile. A restart reads the login shell and system proxy again.
    pub fn restart(self: &Arc<Self>, app: &AppHandle) {
        // A second restart would stop the run the first one starts, which
        // then reads as the service failing.
        if self.restarting.swap(true, Ordering::AcqRel) {
            return;
        }
        self.current.store(0, Ordering::Release);
        self.current_watch.send_replace(0);
        *self.workspace.lock().unwrap() = None;
        reset_local_runtime(app);
        window::close_sessions(app);
        crate::quick::discard(app);
        if let Some(window) = app.get_webview_window(window::MAIN)
            && let Ok(boot) = Url::parse(window::BOOT_URL)
        {
            let _ = window.navigate(boot);
        }
        let (service, app) = (self.clone(), app.clone());
        tauri::async_runtime::spawn(async move {
            if let Err(error) = service.stop(&app).await {
                eprintln!("Lacus restart: {error}");
            }
            if !service.quitting.load(Ordering::Acquire) {
                service.start(&app, true);
            }
            service.restarting.store(false, Ordering::Release);
        });
    }

    /// Stops the service for good; Desktop is exiting.
    pub async fn quit(&self, app: &AppHandle) -> Result<()> {
        self.quitting.store(true, Ordering::Release);
        self.current.store(0, Ordering::Release);
        self.current_watch.send_replace(0);
        self.stop(app).await
    }

    fn settle(&self, run: u64) {
        self.settled.send_if_modified(|settled| {
            let newer = run > *settled;
            if newer {
                *settled = run;
            }
            newer
        });
    }

    fn take_holder_for(&self, run: u64) -> Option<CommandChild> {
        let mut holder = self.holder.lock().unwrap();
        if holder.as_ref().is_some_and(|(owner, _)| *owner == run) {
            holder.take().map(|(_, child)| child)
        } else {
            None
        }
    }

    /// The bundled CLI on this Desktop home, before its subcommand.
    fn command(&self, app: &AppHandle) -> Result<Command> {
        let mut command = app
            .shell()
            .sidecar("lacus-cli")?
            .current_dir(app.path().home_dir()?)
            .args([std::ffi::OsStr::new("--home"), self.home.as_os_str()]);
        if let Some(path) = &self.model_config {
            command = command.args([std::ffi::OsStr::new("--model-config"), path.as_os_str()]);
        }
        Ok(command)
    }

    async fn hold(
        &self,
        app: &AppHandle,
        run: u64,
        refresh_env: bool,
    ) -> std::result::Result<(), Failure> {
        let startup = |error: Box<dyn std::error::Error + Send + Sync>| {
            Failure::new(Stage::LocalService, error.to_string())
        };
        for file in ["web/index.html", "plugins-payload/default-plugins.json"] {
            if !self.resources.join(file).is_file() {
                return Err(Failure::new(
                    Stage::Resources,
                    format!("应用缺少资源 {file}，请重新构建 Lacus.app。"),
                ));
            }
        }
        let user_home = app
            .path()
            .home_dir()
            .map_err(|error| Failure::new(Stage::Environment, error.to_string()))?;
        let cache_dir = self.home.clone();
        let environment = tauri::async_runtime::spawn_blocking(move || {
            if refresh_env {
                environment::refresh_service_environment_cached(&user_home, &cache_dir)
            } else {
                environment::service_environment_cached(&user_home, &cache_dir)
            }
        })
        .await
        .map_err(|error| Failure::new(Stage::Environment, error.to_string()))?;
        if self.current.load(Ordering::Acquire) != run || self.quitting.load(Ordering::Acquire) {
            return Ok(());
        }
        let (mut events, child) = self
            .command(app)
            .map_err(startup)?
            .envs(environment)
            .env("LACUS_DESKTOP_MANAGED", "1")
            .env("NO_COLOR", "1")
            .env("LACUS_WEB_ASSETS", self.resources.join("web"))
            .env(
                "LACUS_DEFAULT_PLUGINS",
                self.resources.join("plugins-payload/default-plugins.json"),
            )
            .args(["web", "--no-open"])
            .spawn()
            .map_err(|error| startup(error.into()))?;
        {
            let mut holder = self.holder.lock().unwrap();
            if self.current.load(Ordering::Acquire) != run || self.quitting.load(Ordering::Acquire)
            {
                let _ = child.kill();
                return Ok(());
            }
            *holder = Some((run, child));
        }
        let deadline = tokio::time::Instant::now() + STARTUP_TIMEOUT;
        let mut current_rx = self.current_watch.subscribe();
        let mut stderr = Vec::new();
        let mut connected = false;
        enum StartupStep {
            Superseded,
            Event(Option<CommandEvent>),
            TimedOut,
        }
        loop {
            let event = if connected {
                events.recv().await
            } else {
                let step = {
                    use std::future::Future;
                    let mut superseded =
                        std::pin::pin!(current_rx.wait_for(|&active| active != run));
                    let mut recv =
                        std::pin::pin!(tokio::time::timeout_at(deadline, events.recv()));
                    std::future::poll_fn(|cx| {
                        if superseded.as_mut().poll(cx).is_ready() {
                            return std::task::Poll::Ready(StartupStep::Superseded);
                        }
                        match recv.as_mut().poll(cx) {
                            std::task::Poll::Ready(Ok(event)) => {
                                std::task::Poll::Ready(StartupStep::Event(event))
                            }
                            std::task::Poll::Ready(Err(_)) => {
                                std::task::Poll::Ready(StartupStep::TimedOut)
                            }
                            std::task::Poll::Pending => std::task::Poll::Pending,
                        }
                    })
                    .await
                };
                match step {
                    StartupStep::Superseded => {
                        if let Some(child) = self.take_holder_for(run) {
                            let _ = child.kill();
                        }
                        return Ok(());
                    }
                    StartupStep::Event(event) => event,
                    StartupStep::TimedOut => {
                        if let Some(child) = self.take_holder_for(run) {
                            let _ = child.kill();
                        }
                        self.stop_orphaned_daemon(app).await;
                        return Err(Failure::new(
                            Stage::LocalService,
                            "本地服务启动超时，请检查应用数据目录中的 rust/daemon.log。",
                        ));
                    }
                }
            };
            match event {
                Some(CommandEvent::Stdout(bytes)) if !connected => {
                    let Some(url) = workspace_url(&String::from_utf8_lossy(&bytes)) else {
                        continue;
                    };
                    connected = true;
                    if self.current.load(Ordering::Acquire) != run
                        || self.quitting.load(Ordering::Acquire)
                    {
                        self.settle(run);
                        continue;
                    }
                    if let Err(error) = self.open(app, run, url) {
                        if let Some(child) = self.take_holder_for(run) {
                            let _ = child.kill();
                        }
                        self.stop_orphaned_daemon(app).await;
                        return Err(Failure::new(Stage::WebInitialization, error.to_string()));
                    }
                    self.settle(run);
                }
                Some(CommandEvent::Stderr(bytes)) => {
                    stderr.extend(bytes);
                    stderr.push(b'\n');
                    if stderr.len() > STDERR_TAIL {
                        stderr.drain(..stderr.len() - STDERR_TAIL);
                    }
                }
                Some(CommandEvent::Error(error)) => {
                    if self.current.load(Ordering::Acquire) == run {
                        *self.workspace.lock().unwrap() = None;
                        reset_local_runtime(app);
                        window::close_sessions(app);
                        crate::quick::discard(app);
                        if let Some(child) = self.take_holder_for(run) {
                            let _ = child.kill();
                        }
                        self.stop_orphaned_daemon(app).await;
                    }
                    return Err(Failure::new(
                        if connected {
                            Stage::Running
                        } else {
                            Stage::LocalService
                        },
                        error,
                    ));
                }
                ended @ (Some(CommandEvent::Terminated(_)) | None) => {
                    if self.current.load(Ordering::Acquire) != run {
                        return Ok(());
                    }
                    *self.workspace.lock().unwrap() = None;
                    reset_local_runtime(app);
                    window::close_sessions(app);
                    crate::quick::discard(app);
                    let message = format!(
                        "{}\n日志：{}",
                        String::from_utf8_lossy(&stderr).trim(),
                        self.log().display()
                    );
                    let mut failure = Failure::new(
                        if connected {
                            Stage::Running
                        } else {
                            Stage::LocalService
                        },
                        message,
                    );
                    if let Some(CommandEvent::Terminated(status)) = ended {
                        failure.exit_code = status.code;
                    }
                    return Err(failure);
                }
                _ => {}
            }
        }
    }

    /// Grants the native commands to the workspace's origin and navigates
    /// the main window there. Re-checks `run` and `quitting` before mutating
    /// workspace state and before navigating so a superseded run never hijacks
    /// the window during a concurrent restart or quit.
    fn open(&self, app: &AppHandle, run: u64, url: Url) -> Result<()> {
        if self.current.load(Ordering::Acquire) != run || self.quitting.load(Ordering::Acquire) {
            return Ok(());
        }
        let previous = self.workspace.lock().unwrap().replace(url.clone());
        let result = (|| -> Result<()> {
            let origin = url.origin().ascii_serialization();
            app.state::<Arc<crate::Desktop>>()
                .previews
                .remove_origin(&origin);
            if !self.granted.lock().unwrap().contains(&origin) {
                app.add_capability(
                    tauri::ipc::CapabilityBuilder::new(format!(
                        "workspace-{}",
                        url.port().unwrap_or(0)
                    ))
                    .window(window::MAIN)
                    .window(format!("{}*", window::SESSION_PREFIX))
                    .window(crate::quick::LABEL)
                    .local(false)
                    .remote(format!("{origin}/*"))
                    .permission("allow-choose-workspace")
                    .permission("allow-clear-session-notifications")
                    .permission("allow-close-window")
                    .permission("allow-computer-permission-info")
                    .permission("allow-installed-apps")
                    .permission("allow-keep-awake")
                    .permission("allow-menu-bar-status")
                    .permission("allow-notify-attention")
                    .permission("allow-open-in-app")
                    .permission("allow-open-session-window")
                    .permission("allow-open-ssh-host")
                    .permission("allow-open-workspace-path")
                    .permission("allow-quick-entry-close")
                    .permission("allow-quick-entry-ready")
                    .permission("allow-quick-entry-shortcut")
                    .permission("allow-quit-guard")
                    .permission("allow-read-dropped-file")
                    .permission("allow-remove-ssh-host")
                    .permission("allow-request-computer-permission")
                    .permission("allow-restart-local-service")
                    .permission("allow-reveal-app-bundle")
                    .permission("allow-save-file")
                    .permission("allow-save-ssh-host")
                    .permission("allow-show-preview")
                    .permission("allow-ssh-hosts")
                    .permission("allow-workspace-boot-failed")
                    .permission("core:window:allow-start-dragging")
                    .permission("core:window:allow-internal-toggle-maximize"),
                )?;
                self.granted.lock().unwrap().insert(origin);
            }
            if self.current.load(Ordering::Acquire) != run || self.quitting.load(Ordering::Acquire)
            {
                let mut workspace = self.workspace.lock().unwrap();
                if workspace.as_ref() == Some(&url) {
                    *workspace = previous.clone();
                }
                return Ok(());
            }
            app.get_webview_window(window::MAIN)
                .ok_or("桌面窗口已经关闭。")?
                .navigate(url.clone())?;
            Ok(())
        })();
        if result.is_err() {
            let mut workspace = self.workspace.lock().unwrap();
            if workspace.as_ref() == Some(&url) {
                *workspace = previous;
            }
        }
        result
    }

    pub fn workspace_boot_failed(self: &Arc<Self>, app: &AppHandle) {
        let run = self.current.load(Ordering::Acquire);
        self.report(
            app,
            run,
            Failure::new(Stage::WebInitialization, "工作台初始化失败。"),
        );
    }

    fn report(self: &Arc<Self>, app: &AppHandle, run: u64, failure: Failure) {
        if run == 0
            || self.current.load(Ordering::Acquire) != run
            || self.quitting.load(Ordering::Acquire)
            || self.reported.fetch_max(run, Ordering::AcqRel) >= run
        {
            return;
        }
        self.recovery(app, run, Arc::new(failure));
    }

    fn recovery(self: &Arc<Self>, app: &AppHandle, run: u64, failure: Arc<Failure>) {
        if self.current.load(Ordering::Acquire) != run || self.quitting.load(Ordering::Acquire) {
            return;
        }
        const RESTART: &str = "重启本地服务";
        const REPORT: &str = "显示诊断报告";
        let title = match failure.stage {
            Stage::Resources => "Lacus 缺少应用资源",
            Stage::Environment => "Lacus 无法读取启动环境",
            Stage::LocalService => "Lacus 无法启动本地服务",
            Stage::WebInitialization => "Lacus 无法打开工作台",
            Stage::Running => "Lacus 的本地服务已停止",
        };
        let Some(main) = app.get_webview_window(window::MAIN) else {
            return app.exit(1);
        };
        window::show(app);
        let (service, handle) = (self.clone(), app.clone());
        app.dialog()
            .message(&failure.message)
            .title(title)
            .kind(MessageDialogKind::Error)
            .parent(&main)
            .buttons(MessageDialogButtons::YesNoCancelCustom(
                RESTART.into(),
                REPORT.into(),
                "退出 Lacus".into(),
            ))
            .show_with_result(move |result| {
                if service.current.load(Ordering::Acquire) != run {
                    return;
                }
                match result {
                    MessageDialogResult::Yes => service.restart(&handle),
                    MessageDialogResult::Custom(label) if label == RESTART => {
                        service.restart(&handle)
                    }
                    MessageDialogResult::No => service.show_report(&handle, run, failure),
                    MessageDialogResult::Custom(label) if label == REPORT => {
                        service.show_report(&handle, run, failure)
                    }
                    _ => handle.exit(0),
                }
            });
    }

    fn show_report(self: &Arc<Self>, app: &AppHandle, run: u64, failure: Arc<Failure>) {
        let service = self.clone();
        let handle = app.clone();
        tauri::async_runtime::spawn(async move {
            let writer = service.clone();
            let write_app = handle.clone();
            let write_failure = failure.clone();
            let written = tauri::async_runtime::spawn_blocking(move || {
                writer.write_report(&write_app, &write_failure)
            })
            .await;
            let path = match written {
                Ok(result) => result,
                Err(error) => Err(Box::new(std::io::Error::other(error.to_string()))
                    as Box<dyn std::error::Error + Send + Sync>),
            };
            match path.and_then(|path| {
                handle.opener().reveal_item_in_dir(path)?;
                Ok(())
            }) {
                Ok(()) => service.recovery(&handle, run, failure),
                Err(error) => {
                    eprintln!("Lacus diagnostic report: {error}");
                    if service.current.load(Ordering::Acquire) != run
                        || service.quitting.load(Ordering::Acquire)
                    {
                        return;
                    }
                    let (service, app) = (service.clone(), handle.clone());
                    handle
                        .dialog()
                        .message("无法保存或显示诊断报告。")
                        .kind(MessageDialogKind::Error)
                        .show(move |_| service.recovery(&app, run, failure));
                }
            }
        });
    }

    fn write_report(&self, app: &AppHandle, failure: &Failure) -> Result<PathBuf> {
        let directory = self.home.join("diagnostics");
        std::fs::create_dir_all(&directory)?;
        let now = SystemTime::now().duration_since(UNIX_EPOCH)?;
        let path = directory.join(format!(
            "lacus-{}-{}.json",
            now.as_secs(),
            uuid::Uuid::new_v4()
        ));
        let build = crate::update::BuildInfo::read(app);
        let report = serde_json::json!({
            "application": "Lacus",
            "version": app.package_info().version.to_string(),
            "commit": build.source_commit,
            "timeUnixMs": now.as_millis(),
            "stage": failure.stage,
            "exitCode": failure.exit_code,
            "daemonLogAvailable": self.log().is_file(),
        });
        let bytes = serde_json::to_vec_pretty(&report)?;
        OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)?
            .write_all(&bytes)?;
        Ok(path)
    }

    /// Best-effort bounded stop of a background daemon when startup timed out or failed
    /// after `lacus-cli` had already spawned it.
    async fn stop_orphaned_daemon(&self, app: &AppHandle) {
        let Ok(command) = self.command(app) else {
            return;
        };
        let Ok((mut events, child)) = command
            .env("LACUS_DESKTOP_MANAGED", "1")
            .args(["daemon", "stop"])
            .spawn()
        else {
            return;
        };
        let _ = tokio::time::timeout(Duration::from_secs(5), async {
            while let Some(event) = events.recv().await {
                if matches!(
                    event,
                    CommandEvent::Terminated(_) | CommandEvent::Error(_)
                ) {
                    break;
                }
            }
        })
        .await;
        let _ = child.kill();
    }

    /// Waits for the latest start to settle, so no daemon is left behind,
    /// then stops the service of this home.
    async fn stop(&self, app: &AppHandle) -> Result<()> {
        let started = self.started.load(Ordering::Acquire);
        if started > 0 {
            let mut settled = self.settled.subscribe();
            let wait_limit = if self.quitting.load(Ordering::Acquire) {
                Duration::from_secs(5)
            } else {
                STARTUP_TIMEOUT
            };
            let _ =
                tokio::time::timeout(wait_limit, settled.wait_for(|run| *run >= started)).await;
        }
        let result: Result<()> = async {
            let (mut events, child) = self
                .command(app)?
                .env("LACUS_DESKTOP_MANAGED", "1")
                .args(["daemon", "stop"])
                .spawn()?;
            let stopped = tokio::time::timeout(STOP_TIMEOUT, async {
                while let Some(event) = events.recv().await {
                    match event {
                        CommandEvent::Terminated(status) => return status.code == Some(0),
                        CommandEvent::Error(_) => return false,
                        _ => {}
                    }
                }
                false
            })
            .await;
            let _ = child.kill();
            if !matches!(stopped, Ok(true)) {
                return Err("本地服务未确认关闭，请检查应用数据目录中的 rust/daemon.log。".into());
            }
            Ok(())
        }
        .await;
        if let Some((_, holder)) = self.holder.lock().unwrap().take() {
            let _ = holder.kill();
        }
        result
    }
}

/// Clears local-only tray, quit-guard, preview allowlist, and keep-awake state when the bundled service stops or restarts.
fn reset_local_runtime(app: &AppHandle) {
    crate::quit::clear_local(app);
    crate::menu_bar::clear_local(app);
    let desktop = app.state::<Arc<crate::Desktop>>();
    desktop.awake.clear_all();
    desktop.previews.clear();
}

/// The workspace URL `web --no-open` prints: the service's loopback root
/// with a one-time bootstrap fragment and nothing else.
pub(crate) fn workspace_url(line: &str) -> Option<Url> {
    line.split_whitespace().find_map(|part| {
        let url = Url::parse(part).ok()?;
        (url.scheme() == "http"
            && url.host_str() == Some("127.0.0.1")
            && url.port().is_some()
            && url.username().is_empty()
            && url.password().is_none()
            && url.path() == "/"
            && url.query().is_none()
            && url
                .fragment()
                .is_some_and(|value| value.starts_with("bootstrap=")))
        .then_some(url)
    })
}
