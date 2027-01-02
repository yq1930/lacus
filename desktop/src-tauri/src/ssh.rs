//! SSH hosts: Lacus copies its `lacus-cli` to another computer over the system
//! `ssh`, holds the Web workspace there, forwards its port to this Mac and
//! shows it in a window of its own. That window's page gets no native
//! commands: its paths are on the other computer.

use crate::{Desktop, commands::in_local_workspace, service, window};
use std::{
    collections::{HashMap, HashSet},
    io::{BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    path::PathBuf,
    process::{Child, Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};
use tauri::{AppHandle, Manager, Url, WebviewWindow};
use tauri_plugin_dialog::{DialogExt, MessageDialogButtons, MessageDialogKind};

/// The label prefix of a host's window; the host's id follows it.
pub const PREFIX: &str = "ssh-";
const HOSTS_FILE: &str = "ssh-hosts.json";
/// How long the remote service may take to say where its workspace is.
const START_TIMEOUT: Duration = Duration::from_secs(90);
/// How long the forwarded port may take to answer.
const FORWARD_TIMEOUT: Duration = Duration::from_secs(20);
const STOP_TIMEOUT: Duration = Duration::from_secs(35);
const QUIT_STOP_TIMEOUT: Duration = Duration::from_secs(4);
/// How long probing a host may take.
const PROBE_TIMEOUT: Duration = Duration::from_secs(30);
/// How long copying the backend to a host may take.
const INSTALL_TIMEOUT: Duration = Duration::from_secs(180);
/// How much of a subprocess's error output is kept.
const OUTPUT_LIMIT: usize = 64 * 1024;
/// How much of `ssh`'s stderr an error quotes.
const STDERR_TAIL: usize = 600;
const NAME_MAX: usize = 80;
/// Serializes SSH host file loads and stores across commands.
static SSH_STORE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// A computer Lacus reaches with `ssh`.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Host {
    pub id: String,
    pub name: String,
    /// What `ssh` connects to: `user@host`, a host name or a `~/.ssh/config` alias.
    pub destination: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub identity_file: Option<String>,
}

/// A host as the page lists it.
#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HostState {
    #[serde(flatten)]
    host: Host,
    connected: bool,
}

/// A host as the page saves it; no id adds one.
#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HostInput {
    id: Option<String>,
    name: String,
    destination: String,
    port: Option<u16>,
    identity_file: Option<String>,
}

/// One host's workspace while its window is open: the `ssh` holding the
/// remote service and the one forwarding its port.
struct Link {
    run: u64,
    holder: Child,
    forward: Child,
    build: String,
    /// The forwarded workspace's origin, the one place the window may go.
    origin: String,
}

type HostAddressKey = (String, Option<u16>, Option<String>);

fn address_key(host: &Host) -> HostAddressKey {
    (
        host.destination.clone(),
        host.port,
        host.identity_file.clone(),
    )
}

struct PendingStop {
    host: Host,
    cancel: Arc<std::sync::atomic::AtomicBool>,
    handle: std::thread::JoinHandle<()>,
}

#[derive(Default)]
struct StopRegistry {
    generations: HashMap<HostAddressKey, u64>,
    entries: Vec<PendingStop>,
}

#[derive(Default)]
pub struct Ssh {
    hosts: Mutex<Option<Vec<Host>>>,
    links: Mutex<HashMap<String, Link>>,
    connecting: Mutex<HashSet<String>>,
    /// PIDs of in-flight `holder`/`forward` SSH children started inside
    /// `connect()` before moving into `links`, so `quit()` can terminate them
    /// immediately and prevent orphan SSH tunnels.
    in_flight_children: Mutex<HashSet<u32>>,
    /// Origins the window permissions are already granted to.
    granted: Mutex<HashSet<String>>,
    /// Active background `daemon stop` threads tracked by target address, cancelled before reconnecting.
    pending_stops: Mutex<StopRegistry>,
    runs: AtomicU64,
    quitting: std::sync::atomic::AtomicBool,
}

type Failure = String;

struct ConnectingGuard {
    ssh: Arc<Ssh>,
    host_id: String,
}

impl ConnectingGuard {
    fn acquire(ssh: Arc<Ssh>, host_id: String) -> Option<Self> {
        if ssh.connecting.lock().unwrap().insert(host_id.clone()) {
            Some(Self { ssh, host_id })
        } else {
            None
        }
    }
}

impl Drop for ConnectingGuard {
    fn drop(&mut self) {
        self.ssh
            .connecting
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .remove(&self.host_id);
    }
}

impl Ssh {
    fn file(app: &AppHandle) -> PathBuf {
        app.state::<Arc<Desktop>>().service.home().join(HOSTS_FILE)
    }

    fn list(&self, app: &AppHandle) -> Vec<Host> {
        let _store = SSH_STORE_LOCK.lock().unwrap();
        self.list_locked(app)
    }

    fn list_locked(&self, app: &AppHandle) -> Vec<Host> {
        let mut hosts = self.hosts.lock().unwrap();
        hosts
            .get_or_insert_with(|| {
                std::fs::read(Self::file(app))
                    .ok()
                    .and_then(|bytes| serde_json::from_slice(&bytes).ok())
                    .unwrap_or_default()
            })
            .clone()
    }

    fn store_locked(&self, app: &AppHandle, hosts: Vec<Host>) -> Result<(), Failure> {
        use std::os::unix::fs::OpenOptionsExt;
        let file = Self::file(app);
        let staged = file.with_file_name(format!("{HOSTS_FILE}.{}.tmp", uuid::Uuid::new_v4()));
        let bytes = serde_json::to_vec_pretty(&hosts).map_err(|error| error.to_string())?;
        let written = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&staged)
            .and_then(|mut out| {
                out.write_all(&bytes)?;
                out.sync_all()
            })
            .and_then(|()| std::fs::rename(&staged, &file));
        if let Err(error) = written {
            let _ = std::fs::remove_file(&staged);
            return Err(format!("无法保存 SSH 主机：{error}"));
        }
        *self.hosts.lock().unwrap() = Some(hosts);
        Ok(())
    }

    fn host(&self, app: &AppHandle, id: &str) -> Result<Host, Failure> {
        self.list(app)
            .into_iter()
            .find(|host| host.id == id)
            .ok_or_else(|| "没有这台 SSH 主机。".to_owned())
    }

    /// Ends a host's link: the forward and the holder stop, then the remote
    /// service is asked to stop in the background.
    fn disconnect(&self, host: &Host) {
        let (link, stop_gen) = {
            let link = self.links.lock().unwrap().remove(&host.id);
            let stop_gen = link.as_ref().map(|_| self.address_generation(host));
            (link, stop_gen)
        };
        if let (Some(link), Some(stop_gen)) = (link, stop_gen) {
            self.stop_link_at(host, link, stop_gen);
        }
    }

    fn address_generation(&self, host: &Host) -> u64 {
        *self
            .pending_stops
            .lock()
            .unwrap()
            .generations
            .get(&address_key(host))
            .unwrap_or(&0)
    }

    fn stop_link(&self, host: &Host, link: Link) {
        let stop_gen = self.address_generation(host);
        self.stop_link_at(host, link, stop_gen);
    }

    fn stop_link_at(&self, host: &Host, link: Link, expected_gen: u64) {
        let Link {
            mut holder,
            mut forward,
            build,
            ..
        } = link;
        stop_children([&mut forward, &mut holder]);
        self.end_remote_at(host, build, expected_gen);
    }

    /// Asks the host's service to stop in the background, tracked so a quick
    /// reconnect to the same address cancels and drains it before starting a
    /// new remote daemon.
    fn end_remote(&self, host: &Host, build: String) {
        let expected_gen = self.address_generation(host);
        self.end_remote_at(host, build, expected_gen);
    }

    fn end_remote_at(&self, host: &Host, build: String, expected_gen: u64) {
        let key = address_key(host);
        let mut registry = self.pending_stops.lock().unwrap();
        let current_gen = *registry.generations.get(&key).unwrap_or(&0);
        if current_gen != expected_gen {
            return;
        }
        let host_clone = host.clone();
        let cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let thread_cancel = cancel.clone();
        let timeout = if self.quitting.load(Ordering::Acquire) {
            QUIT_STOP_TIMEOUT
        } else {
            STOP_TIMEOUT
        };
        let handle = std::thread::spawn(move || {
            stop_remote_with_cancel(&host_clone, &build, timeout, Some(&thread_cancel));
        });
        registry.entries.retain(|entry| !entry.handle.is_finished());
        registry.entries.push(PendingStop {
            host: host.clone(),
            cancel,
            handle,
        });
    }

    /// Advances the target address's generation and cancels/waits any prior
    /// `end_remote` targeting the same address so it cannot kill a freshly
    /// reconnected remote daemon (while leaving stops for other addresses intact).
    fn cancel_pending_stops(&self, host: &Host) {
        let key = address_key(host);
        let pending: Vec<PendingStop> = {
            let mut registry = self.pending_stops.lock().unwrap();
            let generation = registry.generations.entry(key).or_insert(0);
            *generation = generation.wrapping_add(1);
            let mut matched = Vec::new();
            let mut kept = Vec::new();
            for entry in registry.entries.drain(..) {
                if same_address(&entry.host, host) {
                    matched.push(entry);
                } else if !entry.handle.is_finished() {
                    kept.push(entry);
                }
            }
            registry.entries = kept;
            matched
        };
        for entry in &pending {
            entry.cancel.store(true, Ordering::Release);
        }
        for entry in pending {
            let _ = entry.handle.join();
        }
    }

    /// The name of the host whose window is `label`.
    pub fn name(&self, app: &AppHandle, label: &str) -> Option<String> {
        let id = label.strip_prefix(PREFIX)?;
        self.host(app, id).ok().map(|host| host.name)
    }

    /// The labels of the host windows whose link is up.
    pub fn linked(&self) -> HashSet<String> {
        self.links
            .lock()
            .unwrap()
            .keys()
            .map(|id| format!("{PREFIX}{id}"))
            .collect()
    }

    /// Whether the host window `label` may show `url`: its workspace's origin only.
    pub fn allows(&self, label: &str, url: &Url) -> bool {
        let Some(id) = label.strip_prefix(PREFIX) else {
            return false;
        };
        let origin = url.origin().ascii_serialization();
        self.links
            .lock()
            .unwrap()
            .get(id)
            .is_some_and(|link| link.origin == origin)
    }

    /// Whether `url`'s origin was ever granted remote window capabilities in this process.
    pub fn is_granted_origin(&self, url: &Url) -> bool {
        let origin = url.origin().ascii_serialization();
        let suffix = format!(" {origin}");
        self.granted
            .lock()
            .unwrap()
            .iter()
            .any(|key| key.ends_with(&suffix))
    }

    /// Stops every link, kills any in-flight SSH tunnel children, waits briefly
    /// for in-flight connects, and drains pending remote stops; Lacus is
    /// quitting or restarting for an update.
    pub fn quit(&self, app: &AppHandle) {
        self.quitting.store(true, Ordering::Release);
        kill_in_flight_children(&self.in_flight_children);
        let hosts = self.list(app);
        let links: Vec<(String, Link)> = self.links.lock().unwrap().drain().collect();
        let stops: Vec<_> = links
            .into_iter()
            .filter_map(|(id, link)| {
                let Link {
                    mut holder,
                    mut forward,
                    build,
                    ..
                } = link;
                // A host no longer listed still has its ssh processes end.
                stop_children([&mut forward, &mut holder]);
                let host = hosts.iter().find(|host| host.id == id)?.clone();
                Some(std::thread::spawn(move || {
                    stop_remote_with_timeout(&host, &build, QUIT_STOP_TIMEOUT)
                }))
            })
            .collect();
        // Wait for remote stops up to QUIT_STOP_TIMEOUT without starving the
        // local cleanup budget for in-flight connects and pending stops.
        let stops_deadline = std::time::Instant::now() + QUIT_STOP_TIMEOUT;
        while !stops.iter().all(|handle| handle.is_finished())
            && std::time::Instant::now() < stops_deadline
        {
            std::thread::sleep(Duration::from_millis(50));
        }
        for stop in stops {
            if stop.is_finished() {
                let _ = stop.join();
            }
        }
        // Give any in-flight `connect_and_show` a dedicated bounded window to
        // observe `quitting` and finish local/remote cleanup.
        let cleanup_deadline = std::time::Instant::now() + Duration::from_secs(2);
        while !self.connecting.lock().unwrap().is_empty()
            && std::time::Instant::now() < cleanup_deadline
        {
            kill_in_flight_children(&self.in_flight_children);
            std::thread::sleep(Duration::from_millis(50));
        }
        kill_in_flight_children(&self.in_flight_children);
        let extra_links: Vec<(String, Link)> = self.links.lock().unwrap().drain().collect();
        for (_, link) in extra_links {
            let Link {
                mut holder,
                mut forward,
                ..
            } = link;
            stop_children([&mut forward, &mut holder]);
        }
        let pending: Vec<PendingStop> = {
            let mut registry = self.pending_stops.lock().unwrap();
            registry.entries.drain(..).collect()
        };
        let pending_deadline = std::time::Instant::now() + Duration::from_secs(2);
        while !pending.iter().all(|entry| entry.handle.is_finished())
            && std::time::Instant::now() < pending_deadline
        {
            std::thread::sleep(Duration::from_millis(50));
        }
        for entry in &pending {
            if !entry.handle.is_finished() {
                entry.cancel.store(true, Ordering::Release);
            }
        }
        for entry in pending {
            let _ = entry.handle.join();
        }
    }
}

fn require_local(app: &AppHandle, window: &WebviewWindow) -> Result<(), Failure> {
    if in_local_workspace(app, window)? {
        Ok(())
    } else {
        Err("SSH hosts are only available in the local workspace".into())
    }
}

fn ssh(app: &AppHandle) -> Arc<Ssh> {
    app.state::<Arc<Desktop>>().ssh.clone()
}

/// The saved hosts and whether each one's window is connected.
#[tauri::command]
pub async fn ssh_hosts(app: AppHandle, window: WebviewWindow) -> Result<Vec<HostState>, Failure> {
    require_local(&app, &window)?;
    let ssh = ssh(&app);
    let worker_ssh = ssh.clone();
    let worker_app = app.clone();
    let listed = tauri::async_runtime::spawn_blocking(move || worker_ssh.list(&worker_app))
        .await
        .map_err(|error| error.to_string())?;
    let links = ssh.links.lock().unwrap();
    let mut hosts: Vec<HostState> = listed
        .into_iter()
        .map(|host| HostState {
            connected: links.contains_key(&host.id),
            host,
        })
        .collect();
    drop(links);
    hosts.sort_by_key(|state| state.host.name.to_lowercase());
    Ok(hosts)
}

/// Adds a host, or changes the one `input.id` names; a changed host's open
/// window is closed, since it reached the old address.
#[tauri::command]
pub async fn save_ssh_host(
    app: AppHandle,
    window: WebviewWindow,
    input: HostInput,
) -> Result<Host, Failure> {
    require_local(&app, &window)?;
    let host = validate(input)?;
    let ssh = ssh(&app);
    let worker_ssh = ssh.clone();
    let worker_app = app.clone();
    let worker_host = host.clone();
    let (previous, host) = tauri::async_runtime::spawn_blocking(move || {
        let _store = SSH_STORE_LOCK.lock().unwrap();
        let mut hosts = worker_ssh.list_locked(&worker_app);
        if hosts.iter().any(|other| {
            other.id != worker_host.id && other.name.eq_ignore_ascii_case(&worker_host.name)
        }) {
            return Err(format!("已有名为“{}”的 SSH 主机。", worker_host.name));
        }
        let mut previous = None;
        match hosts.iter_mut().find(|other| other.id == worker_host.id) {
            Some(existing) => {
                if !same_address(existing, &worker_host) {
                    previous = Some(existing.clone());
                }
                *existing = worker_host.clone();
            }
            None => hosts.push(worker_host.clone()),
        }
        // Saved first, so a connection to the old address that lands meanwhile
        // is dropped (connect_and_show). The link reached the old address: it
        // ends there, and the window that showed it closes.
        worker_ssh.store_locked(&worker_app, hosts)?;
        Ok::<_, Failure>((previous, worker_host))
    })
    .await
    .map_err(|error| error.to_string())??;
    if let Some(previous) = previous {
        ssh.disconnect(&previous);
        close_window(&app, &previous);
    }
    Ok(host)
}

/// Forgets a host and closes its window.
#[tauri::command]
pub async fn remove_ssh_host(
    app: AppHandle,
    window: WebviewWindow,
    id: String,
) -> Result<(), Failure> {
    require_local(&app, &window)?;
    let ssh = ssh(&app);
    let worker_ssh = ssh.clone();
    let worker_app = app.clone();
    let host = tauri::async_runtime::spawn_blocking(move || -> Result<Host, Failure> {
        let _store = SSH_STORE_LOCK.lock().unwrap();
        let hosts = worker_ssh.list_locked(&worker_app);
        let host = hosts
            .iter()
            .find(|host| host.id == id)
            .cloned()
            .ok_or_else(|| "没有这台 SSH 主机。".to_owned())?;
        let remaining = hosts
            .into_iter()
            .filter(|other| other.id != id)
            .collect::<Vec<_>>();
        // Unlisted first, so a connection that lands meanwhile is dropped
        // (connect_and_show); the link ends with the address it reached.
        worker_ssh.store_locked(&worker_app, remaining)?;
        Ok(host)
    })
    .await
    .map_err(|error| error.to_string())??;
    ssh.disconnect(&host);
    close_window(&app, &host);
    Ok(())
}

/// Connects to a host and opens its window, or brings the open one forward.
/// The first connection of a Lacus build copies that build's `lacus-cli` over.
#[tauri::command]
pub async fn open_ssh_host(
    app: AppHandle,
    window: WebviewWindow,
    id: String,
) -> Result<(), Failure> {
    require_local(&app, &window)?;
    let ssh = ssh(&app);
    let host = ssh.host(&app, &id)?;
    let label = format!("{PREFIX}{}", host.id);
    if let Some(window) = app.get_webview_window(&label)
        && ssh.links.lock().unwrap().contains_key(&host.id)
    {
        let _ = window.unminimize();
        let _ = window.show();
        let _ = window.set_focus();
        return Ok(());
    }
    let Some(_connecting) = ConnectingGuard::acquire(ssh.clone(), host.id.clone()) else {
        return Err(format!("正在连接 {}，请稍候。", host.name));
    };
    connect_and_show(&app, &ssh, &host).await
}

async fn connect_and_show(app: &AppHandle, ssh: &Arc<Ssh>, host: &Host) -> Result<(), Failure> {
    if ssh.quitting.load(Ordering::Acquire) {
        return Err("应用正在退出。".into());
    }
    let payload = Payload::new(app)?;
    let run = ssh.runs.fetch_add(1, Ordering::AcqRel) + 1;
    let (connected, url, in_flight_pids) = {
        let host = host.clone();
        let ssh_ref = ssh.clone();
        tauri::async_runtime::spawn_blocking(move || {
            ssh_ref.cancel_pending_stops(&host);
            connect(&ssh_ref, &host, &payload, run)
        })
        .await
        .map_err(|error| error.to_string())??
    };
    let _holder_guard = InFlightPidGuard::adopt(&ssh.in_flight_children, in_flight_pids[0]);
    let _forward_guard = InFlightPidGuard::adopt(&ssh.in_flight_children, in_flight_pids[1]);
    let changed = || format!("{} 在连接时被删除或修改了，请重新连接。", host.name);
    let origin = connected.origin.clone();
    let label = format!("{PREFIX}{}", host.id);
    if ssh.quitting.load(Ordering::Acquire) {
        drop(_forward_guard);
        drop(_holder_guard);
        ssh.stop_link(host, connected);
        return Err("应用正在退出。".into());
    }
    if let Err(error) = grant(app, ssh, &label, &origin) {
        drop(_forward_guard);
        drop(_holder_guard);
        ssh.stop_link(host, connected);
        return Err(error);
    }
    // Removed or changed while connecting: what answered is not the host
    // the list now names. The check and the insert share the links' lock,
    // which saving and removing a host take to end its link.
    let listed = ssh.host(app, &host.id).ok();
    let replaced = {
        let mut links = ssh.links.lock().unwrap();
        if ssh.quitting.load(Ordering::Acquire) {
            drop(links);
            drop(_forward_guard);
            drop(_holder_guard);
            ssh.stop_link(host, connected);
            return Err("应用正在退出。".into());
        }
        if listed
            .as_ref()
            .is_none_or(|listed| !same_address(listed, host))
        {
            drop(links);
            drop(_forward_guard);
            drop(_holder_guard);
            ssh.stop_link(host, connected);
            return Err(changed());
        }
        let replaced = links.insert(host.id.clone(), connected);
        drop(_forward_guard);
        drop(_holder_guard);
        replaced
    };
    if let Some(mut replaced) = replaced {
        // A link opened meanwhile reaches the same remote service: only its
        // own ssh processes end.
        stop_children([&mut replaced.forward, &mut replaced.holder]);
    }
    if ssh
        .host(app, &host.id)
        .ok()
        .is_none_or(|listed| !same_address(&listed, host))
    {
        let removed = {
            let mut links = ssh.links.lock().unwrap();
            if links.get(&host.id).is_some_and(|link| link.run == run) {
                links.remove(&host.id)
            } else {
                None
            }
        };
        if let Some(link) = removed {
            ssh.stop_link(host, link);
        }
        return Err(changed());
    }
    watch(app, ssh, host, run);
    if let Err(error) = show(app, host, &label, url) {
        ssh.disconnect(host);
        return Err(error);
    }
    // Removed while the window opened: the removal ended this link and found
    // no window to close yet.
    let ours = ssh
        .links
        .lock()
        .unwrap()
        .get(&host.id)
        .is_some_and(|link| link.run == run);
    if !ours {
        if let Some(window) = app.get_webview_window(&label) {
            let _ = window.destroy();
        }
        return Err(changed());
    }
    Ok(())
}

/// Lets the host's window drag and zoom itself and say how many Sessions
/// run there, nothing else.
fn grant(app: &AppHandle, ssh: &Ssh, label: &str, origin: &str) -> Result<(), Failure> {
    app.state::<Arc<crate::Desktop>>()
        .previews
        .remove_origin(origin);
    let key = format!("{label} {origin}");
    if ssh.granted.lock().unwrap().contains(&key) {
        return Ok(());
    }
    let port = Url::parse(origin)
        .ok()
        .and_then(|url| url.port())
        .unwrap_or(0);
    app.add_capability(
        tauri::ipc::CapabilityBuilder::new(format!("{label}-{port}"))
            .window(label)
            .local(false)
            .remote(format!("{origin}/*"))
            .permission("allow-quit-guard")
            .permission("allow-close-window")
            .permission("core:window:allow-start-dragging")
            .permission("core:window:allow-internal-toggle-maximize"),
    )
    .map_err(|error| error.to_string())?;
    ssh.granted.lock().unwrap().insert(key);
    Ok(())
}

fn show(app: &AppHandle, host: &Host, label: &str, url: Url) -> Result<(), Failure> {
    let title = format!("{} — Lacus", host.name);
    if let Some(window) = app.get_webview_window(label) {
        let _ = window.set_title(&title);
        let same_document = window.url().ok().is_some_and(|current| {
            current.origin().ascii_serialization() == url.origin().ascii_serialization()
                && current.path() == url.path()
                && current.query() == url.query()
        });
        if same_document && let Some(fragment) = url.fragment() {
            let hash = format!("#{fragment}");
            if let Ok(hash_js) = serde_json::to_string(&hash) {
                window
                    .eval(format!(
                        "window.location.hash = {hash_js}; window.location.reload();"
                    ))
                    .map_err(|error| error.to_string())?;
            } else {
                window.navigate(url).map_err(|error| error.to_string())?;
            }
        } else {
            window.navigate(url).map_err(|error| error.to_string())?;
        }
        let _ = window.unminimize();
        let _ = window.show();
        let _ = window.set_focus();
        return Ok(());
    }
    let store = *uuid::Uuid::parse_str(&host.id)
        .map_err(|error| error.to_string())?
        .as_bytes();
    let remote = serde_json::json!({ "name": host.name });
    window::open_remote(
        app,
        label,
        &title,
        url,
        store,
        &format!("window.__LACUS_REMOTE__ = Object.freeze({remote});"),
    )
    .map_err(|error| error.to_string())
}

fn close_window(app: &AppHandle, host: &Host) {
    match app.get_webview_window(&format!("{PREFIX}{}", host.id)) {
        Some(window) => {
            let _ = window.destroy();
        }
        None => ssh(app).disconnect(host),
    }
}

/// The host's window closed: its link ends.
pub fn closed(app: &AppHandle, label: &str) {
    let Some(id) = label.strip_prefix(PREFIX) else {
        return;
    };
    app.state::<Arc<Desktop>>().quit.closed(label);
    let ssh = ssh(app);
    match ssh.host(app, id) {
        Ok(host) => ssh.disconnect(&host),
        // A host no longer listed: its ssh processes still end.
        Err(_) => {
            let link = ssh.links.lock().unwrap().remove(id);
            if let Some(mut link) = link {
                stop_children([&mut link.forward, &mut link.holder]);
            }
        }
    }
}

/// Whether two saves of a host reach the same place.
fn same_address(left: &Host, right: &Host) -> bool {
    left.destination == right.destination
        && left.port == right.port
        && left.identity_file == right.identity_file
}

/// When the link ends without Lacus asking, says so in the host's window and
/// offers to connect again.
fn watch(app: &AppHandle, ssh: &Arc<Ssh>, host: &Host, run: u64) {
    let (app, ssh, host) = (app.clone(), ssh.clone(), host.clone());
    std::thread::spawn(move || {
        loop {
            std::thread::sleep(Duration::from_millis(500));
            let mut links = ssh.links.lock().unwrap();
            let Some(link) = links.get_mut(&host.id).filter(|link| link.run == run) else {
                return;
            };
            let ended = matches!(link.holder.try_wait(), Ok(Some(_)) | Err(_))
                || matches!(link.forward.try_wait(), Ok(Some(_)) | Err(_));
            if !ended {
                continue;
            }
            let link = links.remove(&host.id).expect("the link is listed");
            drop(links);
            ssh.stop_link(&host, link);
            lost(&app, &host);
            return;
        }
    });
}

fn lost(app: &AppHandle, host: &Host) {
    const RECONNECT: &str = "重新连接";
    let label = format!("{PREFIX}{}", host.id);
    let Some(window) = app.get_webview_window(&label) else {
        return;
    };
    let (handle, id) = (app.clone(), host.id.clone());
    app.dialog()
        .message(format!("与 {} 的连接已断开。", host.name))
        .title("SSH 连接已断开")
        .kind(MessageDialogKind::Warning)
        .parent(&window)
        .buttons(MessageDialogButtons::OkCancelCustom(
            RECONNECT.into(),
            "关闭窗口".into(),
        ))
        .show(move |reconnect| {
            // If the user already reconnected this host from the main window
            // while this sheet was open, ignore the stale sheet decision so we
            // neither destroy an active window nor tear down a live tunnel.
            if ssh(&handle).links.lock().unwrap().contains_key(&id) {
                return;
            }
            let label = format!("{PREFIX}{id}");
            if !reconnect {
                if let Some(window) = handle.get_webview_window(&label) {
                    let _ = window.destroy();
                }
                return;
            }
            let app = handle.clone();
            tauri::async_runtime::spawn(async move {
                let ssh = ssh(&app);
                let Ok(host) = ssh.host(&app, &id) else {
                    return;
                };
                let Some(_connecting) = ConnectingGuard::acquire(ssh.clone(), host.id.clone())
                else {
                    return;
                };
                if ssh.links.lock().unwrap().contains_key(&id) {
                    return;
                }
                let result = connect_and_show(&app, &ssh, &host).await;
                if let Err(error) = result
                    && let Some(window) = app.get_webview_window(&label)
                {
                    app.dialog()
                        .message(error)
                        .title(format!("无法连接 {}", host.name))
                        .kind(MessageDialogKind::Error)
                        .parent(&window)
                        .show(|_| {});
                }
            });
        });
}

fn stop_children<const N: usize>(children: [&mut Child; N]) {
    for child in children {
        let _ = child.kill();
        let _ = child.wait();
    }
}

fn validate(input: HostInput) -> Result<Host, Failure> {
    let name = input.name.trim().to_owned();
    if name.is_empty() || name.chars().count() > NAME_MAX || name.chars().any(char::is_control) {
        return Err("请填写名称，最多 80 个字符。".into());
    }
    let destination = input.destination.trim().to_owned();
    if destination.is_empty()
        || destination.len() > 255
        || destination.starts_with('-')
        || destination
            .chars()
            .any(|character| character.is_whitespace() || character.is_control())
    {
        return Err("SSH 主机写成 user@host、主机名或 ~/.ssh/config 里的别名。".into());
    }
    if input.port == Some(0) {
        return Err("端口在 1 到 65535 之间。".into());
    }
    let identity_file = input
        .identity_file
        .map(|path| path.trim().to_owned())
        .filter(|path| !path.is_empty());
    if let Some(path) = &identity_file
        && (!(path.starts_with('/') || path.starts_with("~/"))
            || path.len() > 1024
            || path.chars().any(char::is_control))
    {
        return Err("身份文件写绝对路径，或以 ~/ 开头。".into());
    }
    let id = match input.id {
        Some(id) => uuid::Uuid::parse_str(&id)
            .map_err(|_| "Not an SSH host id".to_owned())?
            .to_string(),
        None => uuid::Uuid::new_v4().to_string(),
    };
    Ok(Host {
        id,
        name,
        destination,
        port: input.port,
        identity_file,
    })
}

/// `ssh` with the host's options; no prompt can block it, and a host it
/// has never seen is remembered rather than asked about.
fn command(host: &Host) -> Command {
    let mut command = Command::new("/usr/bin/ssh");
    command.args([
        "-T",
        "-o",
        "BatchMode=yes",
        "-o",
        "StrictHostKeyChecking=accept-new",
        "-o",
        "ConnectTimeout=15",
        "-o",
        "ServerAliveInterval=15",
        "-o",
        "ServerAliveCountMax=3",
    ]);
    if let Some(port) = host.port {
        command.args(["-p", &port.to_string()]);
    }
    if let Some(path) = &host.identity_file {
        command.args(["-i", path]);
    }
    command.stdin(Stdio::null());
    command
}

/// Runs `script` with the remote `/bin/sh`, whatever the account's shell is.
/// A script holds no single quote.
fn remote(host: &Host, script: &str) -> Command {
    debug_assert!(!script.contains('\''));
    let mut command = command(host);
    command.args(["--", &host.destination, &format!("/bin/sh -c '{script}'")]);
    command
}

/// What the remote computer is and whether this build is already there.
struct Probe {
    os: String,
    arch: String,
    installed: bool,
}

/// What Lacus copies to a remote computer: `lacus-cli`, the frontend and the
/// default plugins, as a gzip tar.
struct Payload {
    /// Names the copy on the remote computer; another Lacus build replaces it.
    build: String,
    resources: PathBuf,
    /// The bundled backend, for a Mac like this one.
    local_backend: PathBuf,
}

impl Payload {
    fn new(app: &AppHandle) -> Result<Self, Failure> {
        let resources = app
            .path()
            .resource_dir()
            .map_err(|error| error.to_string())?;
        let local_backend = std::env::current_exe()
            .map_err(|error| error.to_string())?
            .with_file_name("lacus-cli");
        let info = crate::update::BuildInfo::read(app);
        let build = match (&info.version, &info.source_commit, info.stamp()) {
            (Some(version), Some(commit), Some(stamp)) => {
                format!("{version}-{}-{stamp}", &commit[..commit.len().min(9)])
            }
            _ => {
                let meta = std::fs::metadata(&local_backend).map_err(|error| error.to_string())?;
                let modified = meta
                    .modified()
                    .ok()
                    .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
                    .map_or(0, |time| time.as_secs());
                format!("dev-{modified}-{}", meta.len())
            }
        };
        if !build.chars().all(|character| {
            character.is_ascii_alphanumeric() || matches!(character, '.' | '-' | '_')
        }) {
            return Err(format!("Unexpected build name {build}"));
        }
        Ok(Self {
            build,
            resources,
            local_backend,
        })
    }

    /// The local process whose stdout is the payload for `probe`'s system.
    fn source(&self, probe: &Probe) -> Result<Command, Failure> {
        let platform = match (probe.os.as_str(), probe.arch.as_str()) {
            ("Linux", "x86_64" | "amd64") => "linux-x64",
            ("Linux", "aarch64" | "arm64") => "linux-arm64",
            ("Darwin", "arm64") => {
                let mut tar = Command::new("/usr/bin/tar");
                tar.env("COPYFILE_DISABLE", "1")
                    .args([
                        "--no-mac-metadata",
                        "--no-xattrs",
                        "--no-acls",
                        "--no-fflags",
                    ])
                    .arg("-czf")
                    .arg("-")
                    .arg("-C")
                    .arg(self.local_backend.parent().ok_or("No backend directory")?)
                    .arg("lacus-cli")
                    .arg("-C")
                    .arg(&self.resources)
                    .args(["web", "plugins-payload"]);
                return Ok(tar);
            }
            (os, arch) => return Err(format!("Lacus 暂不支持 {os} {arch} 的远程主机。")),
        };
        let archive = self.resources.join(format!("remote/{platform}.tar.gz"));
        if !archive.is_file() {
            return Err(format!(
                "这个 Lacus 构建没有带 {platform} 的后端，请用构建脚本重新打包。"
            ));
        }
        let mut cat = Command::new("/bin/cat");
        cat.arg(archive);
        Ok(cat)
    }
}

/// The remote copy of `build` and the product home it serves.
fn remote_paths(build: &str) -> String {
    format!("d=\"$HOME/.lacus/server/{build}\"; h=\"$HOME/.lacus/home\"")
}

fn probe(
    host: &Host,
    build: &str,
    in_flight: &Mutex<HashSet<u32>>,
    quitting: &std::sync::atomic::AtomicBool,
) -> Result<Probe, Failure> {
    let mut child = remote(
        host,
        &format!(
            "{}; uname -s; uname -m; if test -x \"$d/lacus-cli\" && test -f \"$d/.complete\"; then echo installed; else echo missing; fi",
            remote_paths(build)
        ),
    )
    .stdout(Stdio::piped())
    .stderr(Stdio::piped())
    .spawn()
    .map_err(|error| format!("无法运行 ssh：{error}"))?;
    let mut child_guard = InFlightPidGuard::track(in_flight, child.id());
    let stdout = child.stdout.take().expect("piped stdout");
    let stderr = child.stderr.take().expect("piped stderr");
    let stdout = std::thread::spawn(move || read_tail(stdout, OUTPUT_LIMIT));
    let stderr = std::thread::spawn(move || read_tail(stderr, OUTPUT_LIMIT));
    let status = wait_timeout(&mut child, &mut child_guard, PROBE_TIMEOUT, quitting);
    let status = status.map_err(|error| format!("无法连接 {}：{error}", host.name))?;
    let stdout = stdout.join().unwrap_or_default();
    let stderr = stderr.join().unwrap_or_default();
    if !status.success() {
        return Err(ssh_failure(host, &stderr));
    }
    let text = String::from_utf8_lossy(&stdout);
    let lines: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect();
    match lines.as_slice() {
        [.., os, arch, state] => Ok(Probe {
            os: (*os).to_owned(),
            arch: (*arch).to_owned(),
            installed: *state == "installed",
        }),
        _ => Err(format!("{} 的回答看不懂：{text}", host.name)),
    }
}

/// Streams the payload into a fresh directory, swaps it in and drops the
/// copies of other builds, first stopping the service one of them may still
/// run: a build of the same version would otherwise go on using it.
fn install(
    host: &Host,
    payload: &Payload,
    probe: &Probe,
    in_flight: &Mutex<HashSet<u32>>,
    quitting: &std::sync::atomic::AtomicBool,
) -> Result<(), Failure> {
    let build = &payload.build;
    let script = format!(
        "set -e; umask 077; {}; r=\"$HOME/.lacus/server\"; t=\"$d.part\"; mkdir -p \"$r\"; rm -rf \"$t\"; mkdir \"$t\"; tar -xzf - -C \"$t\"; test -x \"$t/lacus-cli\"; touch \"$t/.complete\"; rm -rf \"$d\"; mv \"$t\" \"$d\"; for o in \"$r\"/*; do if test \"$o\" != \"$d\"; then if test -x \"$o/lacus-cli\"; then \"$o/lacus-cli\" --home \"$h\" daemon stop >/dev/null 2>&1 || true; fi; rm -rf \"$o\"; fi; done",
        remote_paths(build)
    );
    let mut source = payload
        .source(probe)?
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| format!("无法读取要复制的后端：{error}"))?;
    let mut source_guard = InFlightPidGuard::track(in_flight, source.id());
    let stdout = source.stdout.take().expect("piped stdout");
    let stderr = source.stderr.take().expect("piped stderr");
    let source_stderr = std::thread::spawn(move || read_tail(stderr, OUTPUT_LIMIT));
    let mut ssh = match remote(host, &script)
        .stdin(Stdio::from(stdout))
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
    {
        Ok(ssh) => ssh,
        Err(error) => {
            source_guard.kill_and_wait(&mut source);
            let _ = source_stderr.join();
            return Err(format!("无法运行 ssh：{error}"));
        }
    };
    let mut ssh_guard = InFlightPidGuard::track(in_flight, ssh.id());
    let ssh_stderr = ssh.stderr.take().expect("piped stderr");
    let ssh_stderr = std::thread::spawn(move || read_tail(ssh_stderr, OUTPUT_LIMIT));
    let deadline = Instant::now() + INSTALL_TIMEOUT;
    let ssh_status = match wait_until(&mut ssh, &mut ssh_guard, deadline, quitting) {
        Ok(Some(status)) => status,
        Ok(None) => {
            ssh_guard.kill_and_wait(&mut ssh);
            source_guard.kill_and_wait(&mut source);
            let _ = source_stderr.join();
            let _ = ssh_stderr.join();
            if quitting.load(Ordering::Acquire) {
                return Err("应用正在退出。".into());
            }
            return Err(format!(
                "复制后端到 {} 失败：超时（{} 秒）",
                host.name,
                INSTALL_TIMEOUT.as_secs()
            ));
        }
        Err(error) => {
            ssh_guard.kill_and_wait(&mut ssh);
            source_guard.kill_and_wait(&mut source);
            let _ = source_stderr.join();
            let _ = ssh_stderr.join();
            return Err(format!("无法运行 ssh：{error}"));
        }
    };
    if !ssh_status.success() {
        let source_exited = source_guard.try_wait(&mut source);
        let source_failed = matches!(source_exited, Ok(Some(status)) if !status.success());
        if !matches!(source_exited, Ok(Some(_))) {
            source_guard.kill_and_wait(&mut source);
        }
        let source_stderr = source_stderr.join().unwrap_or_default();
        let ssh_stderr = ssh_stderr.join().unwrap_or_default();
        if source_failed {
            return Err(format!(
                "无法打包要复制的后端：{}",
                String::from_utf8_lossy(&source_stderr).trim()
            ));
        }
        return Err(format!(
            "复制后端到 {} 失败：{}",
            host.name,
            tail(&ssh_stderr)
        ));
    }
    let source_status = match wait_until(&mut source, &mut source_guard, deadline, quitting) {
        Ok(Some(status)) => status,
        Ok(None) => {
            source_guard.kill_and_wait(&mut source);
            let _ = source_stderr.join();
            let _ = ssh_stderr.join();
            if quitting.load(Ordering::Acquire) {
                return Err("应用正在退出。".into());
            }
            return Err(format!(
                "无法打包要复制的后端：超时（{} 秒）",
                INSTALL_TIMEOUT.as_secs()
            ));
        }
        Err(error) => {
            source_guard.kill_and_wait(&mut source);
            let _ = source_stderr.join();
            let _ = ssh_stderr.join();
            return Err(format!("无法打包要复制的后端：{error}"));
        }
    };
    let source_stderr = source_stderr.join().unwrap_or_default();
    let _ = ssh_stderr.join();
    if !source_status.success() {
        return Err(format!(
            "无法打包要复制的后端：{}",
            String::from_utf8_lossy(&source_stderr).trim()
        ));
    }
    Ok(())
}

fn wait_until(
    child: &mut Child,
    guard: &mut InFlightPidGuard<'_>,
    deadline: Instant,
    quitting: &std::sync::atomic::AtomicBool,
) -> std::io::Result<Option<std::process::ExitStatus>> {
    loop {
        if quitting.load(Ordering::Acquire) {
            return Ok(None);
        }
        match guard.try_wait(child)? {
            Some(status) => return Ok(Some(status)),
            None if Instant::now() >= deadline => return Ok(None),
            None => std::thread::sleep(Duration::from_millis(25)),
        }
    }
}

fn wait_timeout(
    child: &mut Child,
    guard: &mut InFlightPidGuard<'_>,
    timeout: Duration,
    quitting: &std::sync::atomic::AtomicBool,
) -> std::result::Result<std::process::ExitStatus, String> {
    match wait_until(child, guard, Instant::now() + timeout, quitting) {
        Ok(Some(status)) => Ok(status),
        Ok(None) => {
            guard.kill_and_wait(child);
            if quitting.load(Ordering::Acquire) {
                Err("应用正在退出".into())
            } else {
                Err(format!("超时（{} 秒）", timeout.as_secs()))
            }
        }
        Err(error) => {
            guard.kill_and_wait(child);
            Err(error.to_string())
        }
    }
}

fn read_tail(mut pipe: impl Read, limit: usize) -> Vec<u8> {
    let mut kept = Vec::new();
    let mut buffer = [0u8; 8192];
    loop {
        match pipe.read(&mut buffer) {
            Ok(0) | Err(_) => break,
            Ok(read) => {
                kept.extend_from_slice(&buffer[..read]);
                let excess = kept.len().saturating_sub(limit);
                if excess > 0 {
                    kept.drain(..excess);
                }
            }
        }
    }
    kept
}

/// The holder runs under the account's login shell, so the tools its
/// sessions run find what that shell's profile puts on `PATH`.
fn hold(host: &Host, build: &str, port: u16) -> Result<Child, Failure> {
    let inner = format!(
        "{}; if test -d \"$d/web\"; then export LACUS_WEB_ASSETS=\"$d/web\"; fi; if test -f \"$d/plugins-payload/default-plugins.json\"; then export LACUS_DEFAULT_PLUGINS=\"$d/plugins-payload/default-plugins.json\"; fi; export NO_COLOR=1; cd \"$HOME\" && exec \"$d/lacus-cli\" --home \"$h\" web --no-open --port {port}",
        remote_paths(build)
    );
    let outer = "case \"${SHELL##*/}\" in bash|zsh|ksh|dash|sh) s=\"$SHELL\";; *) s=/bin/sh;; esac; exec \"$s\" -l -c \"$0\"";
    let mut command = command(host);
    command
        .args([
            "--",
            &host.destination,
            &format!("/bin/sh -c '{outer}' '{inner}'"),
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    command
        .spawn()
        .map_err(|error| format!("无法运行 ssh：{error}"))
}

fn forward(host: &Host, port: u16) -> Result<Child, Failure> {
    let mut command = command(host);
    command
        .args([
            "-N",
            "-o",
            "ExitOnForwardFailure=yes",
            "-L",
            &format!("127.0.0.1:{port}:127.0.0.1:{port}"),
            "--",
            &host.destination,
        ])
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    command
        .spawn()
        .map_err(|error| format!("无法运行 ssh：{error}"))
}

fn stop_remote_with_timeout(host: &Host, build: &str, timeout: Duration) {
    stop_remote_with_cancel(host, build, timeout, None);
}

fn stop_remote_with_cancel(
    host: &Host,
    build: &str,
    timeout: Duration,
    cancel: Option<&std::sync::atomic::AtomicBool>,
) {
    if cancel.is_some_and(|flag| flag.load(Ordering::Acquire)) {
        return;
    }
    let script = format!(
        "{}; if test -x \"$d/lacus-cli\"; then exec \"$d/lacus-cli\" --home \"$h\" daemon stop; fi",
        remote_paths(build)
    );
    let Ok(mut child) = remote(host, &script)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    else {
        return;
    };
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if cancel.is_some_and(|flag| flag.load(Ordering::Acquire)) {
            break;
        }
        if !matches!(child.try_wait(), Ok(None)) {
            return;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let _ = child.kill();
    let _ = child.wait();
}

/// Probes the host, copies the backend when this build is not there yet,
/// holds the remote workspace and forwards its port to the same number here.
fn connect(
    ssh: &Ssh,
    host: &Host,
    payload: &Payload,
    run: u64,
) -> Result<(Link, Url, [u32; 2]), Failure> {
    let quitting = &ssh.quitting;
    if quitting.load(Ordering::Acquire) {
        return Err("应用正在退出。".into());
    }
    let probe = probe(host, &payload.build, &ssh.in_flight_children, quitting)?;
    if quitting.load(Ordering::Acquire) {
        return Err("应用正在退出。".into());
    }
    if !probe.installed {
        install(host, payload, &probe, &ssh.in_flight_children, quitting)?;
    }
    if quitting.load(Ordering::Acquire) {
        return Err("应用正在退出。".into());
    }
    let requested = free_port().map_err(|error| format!("本机没有空闲端口：{error}"))?;
    let mut holder = hold(host, &payload.build, requested)?;
    let mut holder_guard = InFlightPidGuard::track(&ssh.in_flight_children, holder.id());
    if quitting.load(Ordering::Acquire) {
        holder_guard.disarm();
        stop_children([&mut holder]);
        return Err("应用正在退出。".into());
    }
    let url = match started(&mut holder, &mut holder_guard, quitting) {
        Ok(url) => url,
        Err(error) => {
            holder_guard.disarm();
            stop_children([&mut holder]);
            ssh.end_remote(host, payload.build.clone());
            return Err(format!("{} 上的服务没有启动：{error}", host.name));
        }
    };
    if quitting.load(Ordering::Acquire) {
        holder_guard.disarm();
        stop_children([&mut holder]);
        ssh.end_remote(host, payload.build.clone());
        return Err("应用正在退出。".into());
    }
    let port = url.port().expect("a workspace URL has a port");
    let forwarded = if TcpListener::bind(("127.0.0.1", port)).is_err() {
        Err(format!(
            "{} 的服务在端口 {port}，这台 Mac 上这个端口已被占用。",
            host.name
        ))
    } else {
        forward(host, port).and_then(|mut forward| {
            let mut forward_guard =
                InFlightPidGuard::track(&ssh.in_flight_children, forward.id());
            if quitting.load(Ordering::Acquire) {
                forward_guard.disarm();
                stop_children([&mut forward]);
                return Err("应用正在退出。".into());
            }
            match answering(&mut forward, &mut forward_guard, port, quitting) {
                Ok(()) => Ok((forward, forward_guard.release_tracked())),
                Err(error) => {
                    forward_guard.disarm();
                    stop_children([&mut forward]);
                    Err(format!("无法转发 {} 的端口：{error}", host.name))
                }
            }
        })
    };
    match forwarded {
        Ok((forward, forward_pid)) => {
            let holder_pid = holder_guard.release_tracked();
            Ok((
                Link {
                    run,
                    holder,
                    forward,
                    build: payload.build.clone(),
                    origin: url.origin().ascii_serialization(),
                },
                url,
                [holder_pid, forward_pid],
            ))
        }
        Err(error) => {
            holder_guard.disarm();
            stop_children([&mut holder]);
            ssh.end_remote(host, payload.build.clone());
            Err(error)
        }
    }
}

/// The workspace URL the holder prints; its stdout is drained afterwards so
/// it never blocks on a full pipe.
fn started(
    holder: &mut Child,
    holder_guard: &mut InFlightPidGuard<'_>,
    quitting: &std::sync::atomic::AtomicBool,
) -> Result<Url, String> {
    let stdout = holder.stdout.take().expect("piped stdout");
    let stderr = holder.stderr.take().expect("piped stderr");
    let errors = Arc::new(Mutex::new(Vec::new()));
    {
        let errors = errors.clone();
        std::thread::spawn(move || {
            use std::io::Read as _;
            let mut stderr = stderr;
            let mut chunk = [0u8; 4096];
            loop {
                let read = match stderr.read(&mut chunk) {
                    Ok(read) => read,
                    Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(_) => break,
                };
                if read == 0 {
                    break;
                }
                let mut errors = errors.lock().unwrap();
                errors.extend_from_slice(&chunk[..read]);
                let excess = errors.len().saturating_sub(STDERR_TAIL * 4);
                errors.drain(..excess);
            }
        });
    }
    let (sender, receiver) = mpsc::channel();
    std::thread::spawn(move || {
        use std::io::Read as _;
        const MAX_STDOUT_LINE_BYTES: usize = 16 * 1024;
        let mut reader = BufReader::new(stdout);
        let mut line = Vec::new();
        let mut sent = false;
        loop {
            line.clear();
            let Ok(read) = (&mut reader)
                .take((MAX_STDOUT_LINE_BYTES + 1) as u64)
                .read_until(b'\n', &mut line)
            else {
                break;
            };
            if read == 0 {
                break;
            }
            let truncated = line.len() > MAX_STDOUT_LINE_BYTES && line.last() != Some(&b'\n');
            if truncated {
                line.truncate(MAX_STDOUT_LINE_BYTES);
            }
            if !sent {
                let text = String::from_utf8_lossy(&line);
                if let Some(url) = service::workspace_url(text.trim_end_matches(['\r', '\n'])) {
                    sent = sender.send(url).is_ok();
                }
            }
            if truncated {
                loop {
                    let buf = match reader.fill_buf() {
                        Ok(buf) => buf,
                        Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
                        Err(_) => return,
                    };
                    if buf.is_empty() {
                        return;
                    }
                    if let Some(pos) = buf.iter().position(|&b| b == b'\n') {
                        reader.consume(pos + 1);
                        break;
                    }
                    let len = buf.len();
                    reader.consume(len);
                }
            }
        }
    });
    let deadline = Instant::now() + START_TIMEOUT;
    loop {
        if quitting.load(Ordering::Acquire) {
            return Err("应用正在退出".into());
        }
        if let Ok(url) = receiver.recv_timeout(Duration::from_millis(200)) {
            return Ok(url);
        }
        if let Ok(Some(_)) = holder_guard.try_wait(holder) {
            std::thread::sleep(Duration::from_millis(200));
            if let Ok(url) = receiver.try_recv() {
                return Ok(url);
            }
            return Err(tail(&errors.lock().unwrap()));
        }
        if Instant::now() >= deadline {
            return Err("启动超时".into());
        }
    }
}

/// Waits until the forwarded port answers HTTP, or the forward gives up.
fn answering(
    forward: &mut Child,
    forward_guard: &mut InFlightPidGuard<'_>,
    port: u16,
    quitting: &std::sync::atomic::AtomicBool,
) -> Result<(), String> {
    let errors = Arc::new(Mutex::new(Vec::new()));
    let stderr_handle = forward.stderr.take().map(|mut pipe| {
        let errors = errors.clone();
        std::thread::spawn(move || {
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
                let mut buf = errors.lock().unwrap();
                buf.extend_from_slice(&chunk[..read]);
                let excess = buf.len().saturating_sub(STDERR_TAIL * 4);
                buf.drain(..excess);
            }
        })
    });
    let deadline = Instant::now() + FORWARD_TIMEOUT;
    while Instant::now() < deadline {
        if quitting.load(Ordering::Acquire) {
            return Err("应用正在退出".into());
        }
        if let Ok(Some(_)) = forward_guard.try_wait(forward) {
            if let Some(handle) = stderr_handle {
                let _ = handle.join();
            }
            return Err(tail(&errors.lock().unwrap()));
        }
        if http_answers(port) {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(150));
    }
    Err("超时".into())
}

struct InFlightPidGuard<'a> {
    registry: &'a Mutex<HashSet<u32>>,
    pid: Option<u32>,
}

impl<'a> InFlightPidGuard<'a> {
    fn track(registry: &'a Mutex<HashSet<u32>>, pid: u32) -> Self {
        registry.lock().unwrap().insert(pid);
        Self {
            registry,
            pid: Some(pid),
        }
    }

    /// Takes ownership of an already-tracked PID so it stays registered until
    /// this guard is dropped.
    fn adopt(registry: &'a Mutex<HashSet<u32>>, pid: u32) -> Self {
        Self {
            registry,
            pid: Some(pid),
        }
    }

    /// Releases the guard without removing the PID from the registry, handing
    /// tracking responsibility to the caller.
    fn release_tracked(mut self) -> u32 {
        self.pid.take().expect("tracked pid")
    }

    /// Polls `child.try_wait()` while holding the in-flight registry lock and
    /// unregisters the PID before releasing the lock if reaped, eliminating the
    /// PID-reuse window against `kill_in_flight_children`.
    fn try_wait(&mut self, child: &mut Child) -> std::io::Result<Option<std::process::ExitStatus>> {
        let mut registry = self.registry.lock().unwrap();
        let status = child.try_wait()?;
        if status.is_some()
            && let Some(pid) = self.pid.take()
        {
            registry.remove(&pid);
        }
        Ok(status)
    }

    /// Unregisters the PID before killing and reaping `child`, so a concurrent
    /// quit cannot signal a reused PID after `wait()` completes.
    fn kill_and_wait(&mut self, child: &mut Child) {
        self.disarm();
        let _ = child.kill();
        let _ = child.wait();
    }

    fn disarm(&mut self) {
        if let Some(pid) = self.pid.take() {
            self.registry.lock().unwrap().remove(&pid);
        }
    }
}

impl Drop for InFlightPidGuard<'_> {
    fn drop(&mut self) {
        self.disarm();
    }
}

fn kill_in_flight_children(registry: &Mutex<HashSet<u32>>) {
    let registry = registry.lock().unwrap();
    #[cfg(unix)]
    for &pid in registry.iter() {
        if let Ok(raw) = libc::pid_t::try_from(pid)
            && raw > 0
        {
            unsafe {
                libc::kill(raw, libc::SIGKILL);
            }
        }
    }
    #[cfg(not(unix))]
    let _ = &*registry;
}

fn http_answers(port: u16) -> bool {
    let Ok(mut stream) = TcpStream::connect_timeout(
        &std::net::SocketAddr::from(([127, 0, 0, 1], port)),
        Duration::from_millis(500),
    ) else {
        return false;
    };
    let _ = stream.set_read_timeout(Some(Duration::from_secs(1)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(1)));
    if stream
        .write_all(format!("HEAD / HTTP/1.0\r\nHost: 127.0.0.1:{port}\r\n\r\n").as_bytes())
        .is_err()
    {
        return false;
    }
    let mut head = [0u8; 8];
    stream.read_exact(&mut head).is_ok() && head.starts_with(b"HTTP/1.")
}

fn free_port() -> std::io::Result<u16> {
    Ok(TcpListener::bind(("127.0.0.1", 0))?.local_addr()?.port())
}

/// The last lines `ssh` or the remote command printed.
fn tail(bytes: &[u8]) -> String {
    let text = String::from_utf8_lossy(bytes);
    let text = text.trim();
    let start = text
        .char_indices()
        .rev()
        .nth(STDERR_TAIL)
        .map_or(0, |(index, _)| index);
    let tail = text[start..].trim();
    if tail.is_empty() {
        "没有输出".to_owned()
    } else {
        tail.to_owned()
    }
}

fn ssh_failure(host: &Host, stderr: &[u8]) -> String {
    let message = tail(stderr);
    let hint = if message.contains("Permission denied") {
        "\n请先配置密钥登录（ssh-copy-id），Lacus 不会询问密码。"
    } else if message.contains("Host key verification failed")
        || message.contains("REMOTE HOST IDENTIFICATION HAS CHANGED")
    {
        "\n这台主机的指纹和 ~/.ssh/known_hosts 里记下的不一致，请先在终端确认。"
    } else {
        ""
    };
    format!("无法连接 {}：{message}{hint}", host.name)
}
