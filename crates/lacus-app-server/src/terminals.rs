//! `terminal.*` management methods: interactive login shells the operator
//! opens beside a Session, or a program such as a dev server that a login
//! shell starts ([web workspace §4.4](../../../docs/design/web-workspace.md#44-terminals)).
//! The process owns them, so they outlive page reloads and a Session's idle
//! unload; unloading the plugin ends every one. Each Session's `terminal`
//! tool reads the Session's own ([`tool`]), its `terminal_run` tool starts a
//! command in a new one and stops or closes them ([`run`]), and its
//! `show_pane` tool names one to show by [`TerminalNames`].
mod run;
mod text;
mod tool;

use crate::methods::ManagementMethods;
use lacus_agent_capabilities::{
    host_platform::{HostPlatform, ProcessSpec, PtyProcessTree, PtySize},
    methods::{Interruption, MethodDecl, RpcError, params, reply},
};
use lacus_agent_runtime::{Names, PartRegistry, PartScope};
use rutis::Ctx;
use rutis::host::{BoxFuture, CtxHost, DynPlugin, Effect, Key, TypeKey};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    ffi::OsString,
    io::Read as _,
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};
use tokio::sync::{Notify, mpsc, mpsc::error::TrySendError, watch};
use tokio_util::{sync::CancellationToken, task::TaskTracker};

const NAMESPACE: &str = "terminal";
const OPEN: &str = "terminal.open";
const LIST: &str = "terminal.list";
const READ: &str = "terminal.read";
const WRITE: &str = "terminal.write";
const RESIZE: &str = "terminal.resize";
const CLOSE: &str = "terminal.close";
/// The output a terminal keeps for a reader that attaches later.
const RETAINED: usize = 256 * 1024;
const MAX_TERMINALS: usize = 32;
const MAX_TITLE: usize = 100;
const MAX_WAIT: Duration = Duration::from_secs(25);
const REAP_POLL: Duration = Duration::from_millis(200);
const OUTPUT_GRACE: Duration = Duration::from_secs(1);
/// Variables describing the service's own terminal, which this one replaces.
const REPLACED_ENV: [&str; 8] = [
    "TERM",
    "COLORTERM",
    "TERM_PROGRAM",
    "TERM_PROGRAM_VERSION",
    "TERM_SESSION_ID",
    "ITERM_SESSION_ID",
    "PWD",
    "OLDPWD",
];

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct OpenRequest {
    owner: String,
    cwd: String,
    cols: u16,
    rows: u16,
    /// A program and its arguments to run in place of the interactive
    /// shell; the login shell starts it, so it sees the operator's
    /// environment, and the terminal exits with it.
    #[serde(default)]
    command: Option<Vec<String>>,
    /// The title listed; the program's or the shell's name by default.
    #[serde(default)]
    title: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ListRequest {
    owner: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ReadRequest {
    terminal_id: String,
    cursor: u64,
    #[serde(default)]
    wait_ms: u64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct WriteRequest {
    terminal_id: String,
    data: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ResizeRequest {
    terminal_id: String,
    cols: u16,
    rows: u16,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct CloseRequest {
    terminal_id: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Chunk {
    data: String,
    cursor: u64,
    reset: bool,
    exited: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    exit_code: Option<u32>,
}

#[derive(Default)]
struct Output {
    data: Vec<u8>,
    /// Offset of `data[0]` in everything the shell wrote.
    start: u64,
    /// The terminal's size from each offset on, oldest first; the first also
    /// holds before its offset. The `terminal` tool lays the output out by it.
    sizes: Vec<(u64, PtySize)>,
    /// Incremented whenever `sizes` changes so concurrent `tool::read` renders
    /// never poison `render_cache` with a stale column-width layout.
    resize_version: u64,
    ended: bool,
    exit: Option<Option<u32>>,
}

impl Output {
    /// The offset after everything the shell wrote so far.
    fn end(&self) -> u64 {
        self.start + self.data.len() as u64
    }

    fn push(&mut self, bytes: &[u8]) {
        self.data.extend_from_slice(bytes);
        if self.data.len() > 2 * RETAINED {
            let mut dropped = self.data.len() - RETAINED;
            let mut skipped = 0;
            while dropped < self.data.len()
                && (self.data[dropped] & 0xC0) == 0x80
                && skipped < 3
            {
                dropped += 1;
                skipped += 1;
            }
            self.data.drain(..dropped);
            self.start += dropped as u64;
            let from = self
                .sizes
                .iter()
                .rposition(|(offset, _)| *offset <= self.start)
                .unwrap_or(0);
            self.sizes.drain(..from);
        }
    }

    /// The terminal is `size` from now on.
    fn resize(&mut self, size: PtySize) {
        let at = self.end();
        match self.sizes.last_mut() {
            Some((_, last)) if (last.cols, last.rows) == (size.cols, size.rows) => {}
            Some((offset, last)) if *offset == at => {
                *last = size;
                self.resize_version = self.resize_version.wrapping_add(1);
            }
            _ => {
                self.sizes.push((at, size));
                self.resize_version = self.resize_version.wrapping_add(1);
            }
        }
    }

    /// The raw bytes after `cursor`, the cursor after them, and whether output
    /// before it is no longer kept.
    fn after_bytes(&self, cursor: u64) -> (Vec<u8>, u64, bool) {
        let end = self.end();
        let reset = cursor < self.start || cursor > end;
        let mut from = if reset { self.start } else { cursor };
        let mut bytes = &self.data[(from - self.start) as usize..];
        if reset {
            let partial = bytes
                .iter()
                .take(3)
                .take_while(|byte| **byte & 0xC0 == 0x80)
                .count();
            bytes = &bytes[partial..];
            from += partial as u64;
        }
        if !self.ended {
            bytes = &bytes[..complete(bytes)];
        }
        (bytes.to_vec(), from + bytes.len() as u64, reset)
    }
}

/// The length of `bytes` without a UTF-8 sequence still arriving at its end.
fn complete(bytes: &[u8]) -> usize {
    for back in 1..=bytes.len().min(4) {
        let byte = bytes[bytes.len() - back];
        if byte & 0xC0 == 0x80 {
            continue;
        }
        // Only hold back RFC 3629 valid UTF-8 leading bytes (0xC2..=0xF4);
        // invalid bytes such as 0xC0..=0xC1 or 0xF5..=0xFF can never complete
        // and must be flushed immediately for lossy decoding.
        let width = match byte {
            0xF0..=0xF4 => 4,
            0xE0..=0xEF => 3,
            0xC2..=0xDF => 2,
            _ => 1,
        };
        return if back < width {
            bytes.len() - back
        } else {
            bytes.len()
        };
    }
    bytes.len()
}

struct Terminal {
    owner: String,
    cwd: String,
    title: String,
    command: Option<Vec<String>>,
    order: u64,
    /// When the operator last typed in it, by [`Terminals::typed`]; 0 before.
    typed: AtomicU64,
    pty: tokio::sync::Mutex<PtyProcessTree>,
    input: mpsc::Sender<Vec<u8>>,
    output: Arc<Mutex<Output>>,
    render_cache: Mutex<Option<(u64, u64, u64, Arc<Vec<String>>, bool)>>,
    changed: Arc<watch::Sender<()>>,
    closed: CancellationToken,
}

impl Terminal {
    fn finish(&self, code: Option<u32>) {
        self.output.lock().unwrap().exit.get_or_insert(code);
        self.changed.send_replace(());
    }

    async fn end(&self) {
        self.closed.cancel();
        let _ = self.pty.lock().await.terminate().await;
        self.output.lock().unwrap().ended = true;
        self.finish(None);
    }
}

#[derive(Default)]
struct OpenState {
    terminals: HashMap<String, Arc<Terminal>>,
    closed: bool,
    pending_opens: usize,
    next_open_token: u64,
    /// Tracks in-flight `start()` calls by `(token -> (owner, cancelled))` so
    /// `close_owned(owner)` cancels concurrent opens whose PTY spawn has not
    /// inserted into `terminals` yet.
    in_flight_opens: HashMap<u64, (String, bool)>,
}

struct OpenReservation<'a> {
    open: &'a Mutex<OpenState>,
    drained: &'a Notify,
    token: u64,
    active: bool,
}

impl Drop for OpenReservation<'_> {
    fn drop(&mut self) {
        if self.active {
            let mut state = self
                .open
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state.in_flight_opens.remove(&self.token);
            state.pending_opens = state.pending_opens.saturating_sub(1);
            if state.pending_opens == 0 {
                self.drained.notify_waiters();
            }
        }
    }
}

#[derive(Default)]
struct Terminals {
    open: Mutex<OpenState>,
    opened: AtomicU64,
    /// Counts input, so the terminal typed in last can be told.
    typed: AtomicU64,
    tasks: TaskTracker,
    drained: Notify,
}

fn unknown() -> RpcError {
    RpcError::app(-32000, "terminal_unknown", "The terminal is not open")
}

fn failed(error: impl ToString) -> RpcError {
    RpcError::app(-32000, "terminal_failed", error.to_string())
}

fn closed() -> RpcError {
    RpcError::app(-32000, "terminal_closed", "The terminal service is closed")
}

fn size(cols: u16, rows: u16) -> Result<PtySize, RpcError> {
    if !(2..=1000).contains(&cols) || !(1..=1000).contains(&rows) {
        return Err(RpcError::invalid(
            "cols must be 2 to 1000 and rows 1 to 1000",
        ));
    }
    Ok(PtySize { cols, rows })
}

/// The Session terminals' ids and titles, for a tool that names one the way
/// the `terminal` tool reads one.
pub(crate) struct TerminalNames(Arc<Terminals>);

impl TerminalNames {
    /// The id and title of `owner`'s terminal that `name` names by its id or
    /// title, or why none does, with the ones open.
    pub(crate) fn find(&self, owner: &str, name: &str) -> Result<(String, String), String> {
        let owned = self.0.owned(owner);
        if owned.is_empty() {
            return Err(tool::NONE_OPEN.into());
        }
        tool::pick(&owned, Some(name)).map(|(id, terminal)| (id.clone(), terminal.title.clone()))
    }
}

impl Terminals {
    fn get(&self, id: &str) -> Result<Arc<Terminal>, RpcError> {
        self.open
            .lock()
            .unwrap()
            .terminals
            .get(id)
            .cloned()
            .ok_or_else(unknown)
    }

    fn reserve(&self, owner: &str) -> Result<OpenReservation<'_>, RpcError> {
        let mut state = self.open.lock().unwrap();
        if state.closed {
            return Err(closed());
        }
        if state.terminals.len() + state.pending_opens >= MAX_TERMINALS {
            return Err(RpcError::app(
                -32000,
                "terminal_limit",
                "Too many terminals are open",
            ));
        }
        state.pending_opens += 1;
        state.next_open_token = state.next_open_token.wrapping_add(1);
        let token = state.next_open_token;
        state.in_flight_opens.insert(token, (owner.to_owned(), false));
        Ok(OpenReservation {
            open: &self.open,
            drained: &self.drained,
            token,
            active: true,
        })
    }

    async fn open(&self, platform: &HostPlatform, request: OpenRequest) -> Result<Value, RpcError> {
        let (id, terminal) = self.start(platform, request).await?;
        reply(json!({"terminalId": id, "cwd": terminal.cwd, "title": terminal.title}))
    }

    /// Opens a terminal as `terminal.open` asks, with its id.
    async fn start(
        &self,
        platform: &HostPlatform,
        request: OpenRequest,
    ) -> Result<(String, Arc<Terminal>), RpcError> {
        if request.owner.is_empty() {
            return Err(RpcError::invalid("owner must not be empty"));
        }
        let size = size(request.cols, request.rows)?;
        let cwd = PathBuf::from(&request.cwd);
        if !cwd.is_absolute()
            || !tokio::fs::metadata(&cwd)
                .await
                .is_ok_and(|meta| meta.is_dir())
        {
            return Err(RpcError::invalid(
                "cwd must be an existing absolute directory",
            ));
        }
        if request
            .command
            .as_ref()
            .is_some_and(|command| command.first().is_none_or(|program| program.is_empty()))
        {
            return Err(RpcError::invalid("command must name a program"));
        }
        if request
            .title
            .as_ref()
            .is_some_and(|title| title.is_empty() || title.chars().count() > MAX_TITLE)
        {
            return Err(RpcError::invalid("title must be 1 to 100 characters"));
        }
        let mut reservation = self.reserve(&request.owner)?;
        struct SpawnCancelGuard(Option<Arc<std::sync::atomic::AtomicBool>>);
        impl SpawnCancelGuard {
            fn disarm(&mut self) {
                self.0 = None;
            }
        }
        impl Drop for SpawnCancelGuard {
            fn drop(&mut self) {
                if let Some(flag) = &self.0 {
                    flag.store(true, Ordering::Release);
                }
            }
        }
        let spawn_cancelled = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let mut spawn_cancel_guard = SpawnCancelGuard(Some(spawn_cancelled.clone()));
        let platform = platform.clone();
        let spawn_cwd = cwd.clone();
        let command = request.command.clone();
        let title = request.title.clone();
        let (title, mut pty) =
            tokio::task::spawn_blocking(move || -> std::io::Result<(String, PtyProcessTree)> {
                let (mut executable, mut args) = login_shell(&platform.env);
                let started = command.as_ref().map(|command| PathBuf::from(&command[0]));
                let title = title.unwrap_or_else(|| {
                    started
                        .as_deref()
                        .unwrap_or(&executable)
                        .file_stem()
                        .map(|name| name.to_string_lossy().into_owned())
                        .unwrap_or_default()
                });
                if let Some(command) = &command {
                    if cfg!(windows) {
                        if let Some((program, rest)) = command.split_first() {
                            executable = PathBuf::from(program);
                            args = rest.iter().map(OsString::from).collect();
                        }
                    } else {
                        executable = command_shell(executable);
                        args = program_args(command);
                    }
                }
                let pty = platform.spawn_pty(
                    ProcessSpec {
                        executable,
                        args,
                        cwd: spawn_cwd,
                        env: terminal_env(&platform.env),
                    },
                    size,
                )?;
                if spawn_cancelled.load(Ordering::Acquire) {
                    // Caller future was cancelled while spawning; Drop kills and reaps.
                    drop(pty);
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::Interrupted,
                        "terminal open cancelled",
                    ));
                }
                Ok((title, pty))
            })
            .await
            .map_err(failed)?
            .map_err(failed)?;
        spawn_cancel_guard.disarm();
        let reader = pty.take_reader();
        let writer = pty.take_writer();
        let (input, writer_rx) = mpsc::channel::<Vec<u8>>(256);
        let terminal = Arc::new(Terminal {
            owner: request.owner,
            cwd: request.cwd,
            title,
            command: request.command,
            order: self.opened.fetch_add(1, Ordering::Relaxed),
            typed: AtomicU64::new(0),
            pty: tokio::sync::Mutex::new(pty),
            input,
            output: Arc::new(Mutex::new(Output {
                sizes: vec![(0, size)],
                ..Output::default()
            })),
            render_cache: Mutex::new(None),
            changed: Arc::new(watch::Sender::new(())),
            closed: CancellationToken::new(),
        });
        let id = uuid::Uuid::new_v4().to_string();
        let was_closed = {
            let mut state = self.open.lock().unwrap();
            let owner_cancelled = state
                .in_flight_opens
                .remove(&reservation.token)
                .is_some_and(|(_, cancelled)| cancelled);
            if state.closed || owner_cancelled {
                true
            } else {
                state.terminals.insert(id.clone(), terminal.clone());
                spawn_writer(writer, writer_rx);
                spawn_reader(
                    reader,
                    terminal.output.clone(),
                    terminal.changed.clone(),
                    terminal.closed.clone(),
                );
                self.tasks.spawn(reap(terminal.clone()));
                state.pending_opens = state.pending_opens.saturating_sub(1);
                if state.pending_opens == 0 {
                    self.drained.notify_waiters();
                }
                reservation.active = false;
                false
            }
        };
        if was_closed {
            terminal.end().await;
            drop(reservation);
            return Err(closed());
        }
        Ok((id, terminal))
    }

    /// The terminals `owner` opened, with their ids, in opening order.
    fn owned(&self, owner: &str) -> Vec<(String, Arc<Terminal>)> {
        let mut owned: Vec<_> = self
            .open
            .lock()
            .unwrap()
            .terminals
            .iter()
            .filter(|(_, terminal)| terminal.owner == owner)
            .map(|(id, terminal)| (id.clone(), terminal.clone()))
            .collect();
        owned.sort_by_key(|(_, terminal)| terminal.order);
        owned
    }

    fn list(&self, owner: &str) -> Result<Value, RpcError> {
        let terminals: Vec<_> = self
            .owned(owner)
            .into_iter()
            .map(|(id, terminal)| {
                let mut listed = json!({
                    "terminalId": id,
                    "cwd": terminal.cwd,
                    "title": terminal.title,
                    "exited": terminal.output.lock().unwrap().exit.is_some(),
                });
                if let Some(command) = &terminal.command {
                    listed["command"] = json!(command);
                }
                listed
            })
            .collect();
        reply(json!({ "terminals": terminals }))
    }

    async fn read(
        &self,
        request: ReadRequest,
        stopping: CancellationToken,
    ) -> Result<Value, RpcError> {
        let terminal = self.get(&request.terminal_id)?;
        let deadline =
            tokio::time::Instant::now() + Duration::from_millis(request.wait_ms).min(MAX_WAIT);
        let mut changes = terminal.changed.subscribe();
        loop {
            let (bytes, cursor, reset, exited, exit_code, waiting) = {
                let output = terminal.output.lock().unwrap();
                let (bytes, cursor, reset) = output.after_bytes(request.cursor);
                let waiting = bytes.is_empty() && !reset && output.exit.is_none();
                (
                    bytes,
                    cursor,
                    reset,
                    output.exit.is_some(),
                    output.exit.flatten(),
                    waiting,
                )
            };
            if !waiting || tokio::time::Instant::now() >= deadline {
                let data = String::from_utf8_lossy(&bytes).into_owned();
                return reply(Chunk {
                    data,
                    cursor,
                    reset,
                    exited,
                    exit_code,
                });
            }
            tokio::select! {
                _ = changes.changed() => {}
                () = tokio::time::sleep_until(deadline) => {}
                () = stopping.cancelled() => return Err(RpcError::interrupted()),
            }
        }
    }

    fn write(&self, request: WriteRequest) -> Result<Value, RpcError> {
        let terminal = self.get(&request.terminal_id)?;
        terminal
            .input
            .try_send(request.data.into_bytes())
            .map_err(|error| match error {
                TrySendError::Full(_) => {
                    RpcError::app(-32000, "terminal_busy", "Terminal input buffer is full")
                }
                TrySendError::Closed(_) => failed("The terminal no longer takes input"),
            })?;
        terminal.typed.store(
            self.typed.fetch_add(1, Ordering::Relaxed) + 1,
            Ordering::Relaxed,
        );
        reply(json!({}))
    }

    async fn resize(&self, request: ResizeRequest) -> Result<Value, RpcError> {
        let size = size(request.cols, request.rows)?;
        let terminal = self.get(&request.terminal_id)?;
        terminal.pty.lock().await.resize(size).map_err(failed)?;
        terminal.output.lock().unwrap().resize(size);
        *terminal.render_cache.lock().unwrap() = None;
        reply(json!({}))
    }

    async fn close(&self, id: &str) -> Result<Value, RpcError> {
        let terminal = self
            .open
            .lock()
            .unwrap()
            .terminals
            .remove(id)
            .ok_or_else(unknown)?;
        terminal.end().await;
        reply(json!({}))
    }

    pub(crate) async fn close_owned(&self, owner: &str) {
        let owned: Vec<Arc<Terminal>> = {
            let mut state = self
                .open
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            for (open_owner, cancelled) in state.in_flight_opens.values_mut() {
                if open_owner == owner {
                    *cancelled = true;
                }
            }
            let ids: Vec<String> = state
                .terminals
                .iter()
                .filter(|(_, terminal)| terminal.owner == owner)
                .map(|(id, _)| id.clone())
                .collect();
            ids.into_iter()
                .filter_map(|id| state.terminals.remove(&id))
                .collect()
        };
        for terminal in owned {
            terminal.end().await;
        }
    }

    async fn close_all(&self) {
        let open: Vec<_> = {
            let mut state = self
                .open
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state.closed = true;
            state
                .terminals
                .drain()
                .map(|(_, terminal)| terminal)
                .collect()
        };
        for terminal in open {
            terminal.end().await;
        }
        loop {
            let notified = self.drained.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            let pending = {
                let state = self
                    .open
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                state.pending_opens
            };
            if pending == 0 {
                break;
            }
            notified.await;
        }
        self.tasks.close();
        self.tasks.wait().await;
    }
}

fn spawn_reader(
    mut reader: Box<dyn std::io::Read + Send>,
    output: Arc<Mutex<Output>>,
    changed: Arc<watch::Sender<()>>,
    closed: CancellationToken,
) {
    std::thread::spawn(move || {
        let mut buffer = [0u8; 16 * 1024];
        loop {
            if closed.is_cancelled() {
                break;
            }
            match reader.read(&mut buffer) {
                Ok(0) => break,
                Ok(read) => output.lock().unwrap().push(&buffer[..read]),
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(_) => break,
            }
            changed.send_replace(());
        }
        output.lock().unwrap().ended = true;
        changed.send_replace(());
    });
}

/// Writes input in order on its own thread, so a shell that stops reading
/// never blocks a call or the terminal's other operations.
fn spawn_writer(
    mut writer: Box<dyn std::io::Write + Send>,
    mut received: mpsc::Receiver<Vec<u8>>,
) {
    std::thread::spawn(move || {
        while let Some(bytes) = received.blocking_recv() {
            if writer
                .write_all(&bytes)
                .and_then(|()| writer.flush())
                .is_err()
            {
                break;
            }
        }
    });
}

/// Records the shell's exit once it is reaped and its output has ended, or
/// a moment after when a background job still holds the terminal open.
async fn reap(terminal: Arc<Terminal>) {
    let code = loop {
        tokio::select! {
            () = terminal.closed.cancelled() => return,
            () = tokio::time::sleep(REAP_POLL) => {}
        }
        match terminal.pty.lock().await.try_wait() {
            Ok(None) => continue,
            Ok(Some(status)) => break Some(status.exit_code()),
            Err(_) => break None,
        }
    };
    let mut changes = terminal.changed.subscribe();
    let grace = tokio::time::sleep(OUTPUT_GRACE);
    tokio::pin!(grace);
    while !terminal.output.lock().unwrap().ended {
        tokio::select! {
            _ = changes.changed() => {}
            () = &mut grace => break,
        }
    }
    terminal.finish(code);
}

fn login_shell(env: &[(OsString, OsString)]) -> (PathBuf, Vec<OsString>) {
    if cfg!(windows) {
        let comspec = env
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case("COMSPEC"))
            .map(|(_, value)| PathBuf::from(value));
        return (comspec.unwrap_or_else(|| "cmd.exe".into()), Vec::new());
    }
    let shell = env
        .iter()
        .find(|(key, _)| key == "SHELL")
        .map(|(_, value)| PathBuf::from(value))
        .filter(|path| path.is_absolute() && path.is_file())
        .or_else(|| {
            ["/bin/zsh", "/bin/bash"]
                .into_iter()
                .map(PathBuf::from)
                .find(|path| path.is_file())
        })
        .unwrap_or_else(|| "/bin/sh".into());
    (shell, vec!["-l".into()])
}

/// The shell that runs a command in its place: the login shell when it is a
/// POSIX shell, which `program_args` needs; otherwise, as for a fish or
/// nushell login, the first of zsh, bash and sh, still as a login shell.
#[cfg_attr(windows, allow(dead_code))]
fn command_shell(login: PathBuf) -> PathBuf {
    const POSIX: [&str; 8] = ["sh", "bash", "zsh", "dash", "ksh", "mksh", "yash", "ash"];
    if cfg!(windows)
        || login
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| POSIX.contains(&name))
    {
        return login;
    }
    ["/bin/zsh", "/bin/bash"]
        .into_iter()
        .map(PathBuf::from)
        .find(|path| path.is_file())
        .unwrap_or_else(|| "/bin/sh".into())
}

/// The login shell's arguments that run `command` in its place: `exec -- "$0"
/// "$@"` keeps every argument as given without treating a leading `-` as an
/// option to `exec`.
#[cfg_attr(windows, allow(dead_code))]
fn program_args(command: &[String]) -> Vec<OsString> {
    let mut args: Vec<OsString> = vec!["-l".into(), "-c".into(), r#"exec -- "$0" "$@""#.into()];
    args.extend(command.iter().map(OsString::from));
    args
}

fn terminal_env(env: &[(OsString, OsString)]) -> Vec<(OsString, OsString)> {
    let mut terminal: Vec<_> = env
        .iter()
        .filter(|(key, _)| !REPLACED_ENV.iter().any(|name| key == name))
        .cloned()
        .collect();
    terminal.push(("TERM".into(), "xterm-256color".into()));
    terminal.push(("COLORTERM".into(), "truecolor".into()));
    if !terminal
        .iter()
        .any(|(key, _)| key == "LANG" || key == "LC_ALL" || key == "LC_CTYPE")
    {
        terminal.push(("LANG".into(), "en_US.UTF-8".into()));
    }
    terminal
}

pub(crate) struct TerminalsPlugin {
    platform: Key<HostPlatform>,
    methods: Key<ManagementMethods>,
    parts: Key<PartRegistry>,
    names: Key<TerminalNames>,
}

impl TerminalsPlugin {
    pub(crate) fn new(names: &Names<'_>) -> rutis::Result<Self> {
        Ok(Self {
            platform: names.key()?,
            methods: names.key()?,
            parts: names.key()?,
            names: names.key()?,
        })
    }
}

impl DynPlugin for TerminalsPlugin {
    fn name(&self) -> &str {
        "Terminals"
    }

    fn injects(&self) -> Vec<TypeKey> {
        vec![
            self.platform.erase(),
            self.methods.erase(),
            self.parts.erase(),
        ]
    }

    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        Box::pin(async move {
            let platform = ctx.require_at(&self.platform)?;
            let methods = ctx.require_at(&self.methods)?;
            let parts = ctx.require_at(&self.parts)?;
            let terminals = Arc::new(Terminals::default());
            let owner = terminals.clone();
            ctx.effect(move || async move {
                owner.close_all().await;
                Ok(())
            })?;
            let deleted_terminals = terminals.clone();
            ctx.on::<crate::agents::SessionDeleted>(move |event, _| {
                let terminals = deleted_terminals.clone();
                async move {
                    terminals.close_owned(&event.session_id).await;
                    Ok(None)
                }
            })?;
            ctx.provide_at(
                self.names.clone(),
                Arc::new(TerminalNames(terminals.clone())),
            )?;
            let (session, session_platform) = (terminals.clone(), platform.clone());
            PartRegistry::register(&parts, ctx, PartScope::Session, tool::PART, move |mount| {
                Ok(Some(Box::new(tool::TerminalSessionPlugin::new(
                    mount.names,
                    session.clone(),
                    session_platform.clone(),
                )?)))
            })?;
            methods.register(
                ctx,
                NAMESPACE,
                vec![
                    MethodDecl::new(OPEN, true, Interruption::Report),
                    MethodDecl::new(LIST, false, Interruption::Report),
                    MethodDecl::new(READ, false, Interruption::Report),
                    MethodDecl::new(WRITE, true, Interruption::Report),
                    MethodDecl::new(RESIZE, true, Interruption::Report),
                    MethodDecl::new(CLOSE, true, Interruption::Report),
                ],
                Arc::new(move |method, value, stopping, _| {
                    let (terminals, platform) = (terminals.clone(), platform.clone());
                    Box::pin(async move {
                        match method.as_str() {
                            OPEN => terminals.open(&platform, params(value)?).await,
                            LIST => {
                                let ListRequest { owner } = params(value)?;
                                terminals.list(&owner)
                            }
                            READ => terminals.read(params(value)?, stopping).await,
                            WRITE => terminals.write(params(value)?),
                            RESIZE => terminals.resize(params(value)?).await,
                            CLOSE => {
                                let CloseRequest { terminal_id } = params(value)?;
                                terminals.close(&terminal_id).await
                            }
                            _ => unreachable!("registered terminal method"),
                        }
                    })
                }),
            )?;
            Ok(Effect::Done)
        })
    }
}
