//! Persistent shell execution capability: one long-lived PTY shell per branch.
//!
//! Every command runs in the same interactive shell, wrapped with runtime
//! marker pairs (see docs/design/appserver/persistent-shell.md §4): the
//! command text carries the fragments only, so echoes cannot forge a full
//! marker. A dedicated OS thread owns the blocking PTY reader and forwards
//! chunks to an async consumer through a channel; no lock is held across a
//! blocking read. Commands are serialized through a queue; a foreground
//! timeout converts the call into an occupying task, and explicit
//! background jobs report completion through their own markers, ending in
//! `exec/ended` plus a wake input.

use crate::workspace_tools::background::{wake_input, wakes};
use crate::{
    exec_stop::{ExecStop, TaskError},
    host::{HostError, SessionFilesHost},
    host_platform::{
        HostPlatform, PtyProcessTree, PtySize, ShellEdition, ShellStatus, kill_job, stop_job,
    },
};
use lacus_agent_runtime::{Dispatcher, Names, Timeline};
use lacus_agent_types::{
    EventKind, ExecEndedData, ExecStartedData, ExecStatus, JsonObject, ToolContent, ToolEffect,
    ToolResult,
};
use rutis::Ctx;
use rutis::host::{BoxFuture, CtxHost, DynPlugin, Effect, Key, TypeKey};
use serde_json::json;
use std::{
    collections::{HashMap, VecDeque},
    io::{Read as _, Seek as _, SeekFrom, Write as _},
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use tokio::sync::{Notify, oneshot};
use tokio_util::{sync::CancellationToken, task::TaskTracker};

const RETAINED_BUFFER_LIMIT: usize = 64 * 1024;
const OUTPUT_LIMIT: usize = 16_000;
const MAX_TIMEOUT_MS: u64 = 3_600_000;
const DESCRIPTION_CHARS: usize = 200;
const INIT_TIMEOUT: Duration = Duration::from_secs(10);
const STOP_WAIT: Duration = Duration::from_secs(2);
const PID_WAIT: Duration = Duration::from_secs(2);
const PWSH_FILE_POLL: Duration = Duration::from_millis(200);
const SHELL_EXIT_POLL: Duration = Duration::from_millis(100);
const SHELL_EXIT_STDIO_GRACE: Duration = Duration::from_millis(100);
const INTERRUPT_WRITE_TIMEOUT: Duration = Duration::from_millis(250);
const MAX_PENDING_ESCAPE_BYTES: usize = 1024;

/// Configuration for the shell session.
#[derive(Clone)]
pub struct ShellSessionConfig {
    pub cwd: PathBuf,
    /// Collaboration members never run background jobs and interrupt on timeout.
    pub member: bool,
    pub output_dir: PathBuf,
    /// The Session's environment variables, set over the shell's.
    pub env: std::collections::BTreeMap<String, String>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ShellDialect {
    Posix,
    Pwsh,
}

/// Identifies the call an event belongs to.
#[derive(Clone)]
pub struct CallContext {
    pub turn_id: String,
    pub request_id: String,
    pub call_id: String,
}

struct QueuedCommand {
    command: String,
    timeout_ms: u64,
    run_in_background: bool,
    cancel: CancellationToken,
    context: CallContext,
    done: oneshot::Sender<Result<ToolResult, String>>,
}

/// The foreground call that outlived its timeout; the shell is occupied
/// until its end marker arrives.
struct OccupyingTask {
    task_id: String,
    output_path: PathBuf,
    start_marker: String,
    end_marker: String,
    started: bool,
    /// Output after the start marker not yet committed: it may still hold
    /// a marker that has not fully arrived.
    pending: String,
    /// Committed output, also appended to the output file.
    capture: String,
    delivered: usize,
    description: String,
    ended: Arc<Notify>,
    /// Set by `ShellSession::stop` while interrupting/terminating so concurrent
    /// commands keep waiting on `ended` and cannot write into the dying PTY.
    stopping: bool,
    /// Shared settlement recorded by `ShellSession::stop` so concurrent stop
    /// callers wait for and receive the same outcome instead of `TaskError::Unknown`.
    stop_result: Arc<std::sync::Mutex<Option<ExecEndedData>>>,
}

enum BackgroundKind {
    /// A shell job; completion marker arrives over the PTY stream.
    Posix,
    /// A detached child; completion marker arrives in the result file.
    Pwsh {
        result_path: PathBuf,
        error_path: PathBuf,
    },
}

struct BackgroundTask {
    task_id: String,
    output_path: PathBuf,
    end_marker: String,
    pid: std::io::Result<u32>,
    kind: BackgroundKind,
    description: String,
}

/// Output captured independently for the currently running foreground command
/// so outputs larger than the 64 KiB `retained` ring buffer neither lose their
/// stdout/stderr nor drop `start_marker` when promoted to `OccupyingTask`.
struct ForegroundCapture {
    start_marker: String,
    started: bool,
    output: String,
    omitted_bytes: usize,
    last_output_at: tokio::time::Instant,
}

impl ForegroundCapture {
    fn new(start_marker: String) -> Self {
        Self {
            start_marker,
            started: false,
            output: String::new(),
            omitted_bytes: 0,
            last_output_at: tokio::time::Instant::now(),
        }
    }

    fn trim_to_limit(&mut self) {
        if self.output.len() > RETAINED_BUFFER_LIMIT {
            let tail = tail_bytes(&self.output, RETAINED_BUFFER_LIMIT).to_owned();
            self.omitted_bytes = self
                .omitted_bytes
                .saturating_add(self.output.len().saturating_sub(tail.len()));
            self.output = tail;
        }
    }
}

/// Bounds a foreground command's output to `OUTPUT_LIMIT`, compacting
/// repetitive build/test progress noise first and preserving head+tail plus
/// high-signal failure lines when output exceeds the inline budget.
fn bound_foreground_output(raw_output: &str, prior_omitted: usize) -> (String, Option<usize>) {
    let compacted = crate::workspace_tools::exec::compact_build_and_test_noise(raw_output);
    if prior_omitted == 0 && compacted.len() <= OUTPUT_LIMIT {
        return (compacted, None);
    }
    if prior_omitted == 0 {
        const HEAD_BUDGET: usize = 4_000;
        const TAIL_BUDGET: usize = 11_000;
        let head = bound_output(&compacted, HEAD_BUDGET).0;
        let tail = tail_bytes(&compacted, TAIL_BUDGET);
        let omitted = compacted.len().saturating_sub(head.len() + tail.len());
        if omitted == 0 {
            return (compacted, None);
        }
        let mut combined = String::with_capacity(head.len() + tail.len() + 64);
        combined.push_str(head.trim_end_matches('\n'));
        combined.push_str(&format!("\n... ({omitted} bytes omitted) ...\n"));
        combined.push_str(tail.trim_start_matches('\n'));
        return (combined, Some(omitted));
    }
    let tail = if compacted.len() > OUTPUT_LIMIT {
        tail_bytes(&compacted, OUTPUT_LIMIT)
    } else {
        compacted.as_str()
    };
    let local_omitted = compacted.len().saturating_sub(tail.len());
    let total_omitted = prior_omitted.saturating_add(local_omitted);
    (tail.to_owned(), (total_omitted > 0).then_some(total_omitted))
}

fn append_failure_highlights(text: &mut String, raw_output: &str) {
    let highlights = crate::workspace_tools::exec::extract_failure_highlights(raw_output);
    if !highlights.is_empty() {
        text.push_str("\nKey failure lines:\n- ");
        text.push_str(&highlights.join("\n- "));
    }
}

struct Inner {
    pty: Option<PtyProcessTree>,
    /// Writer half detached from `pty` so blocking PTY master writes run
    /// outside `self.inner` on a blocking thread and never deadlock `handle_output`.
    pty_writer: Option<Arc<std::sync::Mutex<Box<dyn std::io::Write + Send>>>>,
    /// Counts spawned shells; a consumer loop serves only its own shell.
    generation: u64,
    dialect: ShellDialect,
    shell_exe: Option<PathBuf>,
    queue: VecDeque<QueuedCommand>,
    queue_running: bool,
    /// Raw stream tail; the only place full markers exist.
    retained: String,
    foreground: Option<ForegroundCapture>,
    occupying: Option<OccupyingTask>,
    background: HashMap<String, BackgroundTask>,
    /// Note for the call that was running when the shell exited.
    shell_exit: Option<String>,
    /// The next call after a shell death reports the reset.
    had_reset: bool,
    /// Final snapshot of the last occupying task, for occupied-period waits.
    occupy_tail: Option<String>,
    occupy_exit: Option<String>,
}

enum Liveness {
    Alive,
    Dead(Option<portable_pty::ExitStatus>),
    /// A newer shell owns the session state.
    Replaced,
}

/// A settlement produced by the reader: an `exec/ended` plus its wake.
struct Settlement {
    data: ExecEndedData,
    description: String,
    ended: Option<Arc<Notify>>,
}

/// The persistent shell of one branch.
pub struct ShellSession {
    facts: Option<(Ctx, Key<crate::file_access::FileAccessFacts>)>,
    inner: tokio::sync::Mutex<Inner>,
    output_notify: Arc<Notify>,
    output_writer: tokio::sync::Mutex<()>,
    config: ShellSessionConfig,
    lifecycle: CancellationToken,
    host: Arc<HostPlatform>,
    timeline: Arc<Timeline>,
    #[allow(dead_code)]
    dispatcher: Arc<Dispatcher>,
    /// SessionStore's output ownership (ADR 013); absent in hosts without
    /// native storage, where shell output has no owner.
    owner: Option<Arc<SessionFilesHost>>,
    session_id: String,
    tasks: Arc<tokio::sync::Mutex<TaskTracker>>,
}

impl ShellSession {
    pub fn new(
        config: ShellSessionConfig,
        host: Arc<HostPlatform>,
        timeline: Arc<Timeline>,
        dispatcher: Arc<Dispatcher>,
        owner: Option<Arc<SessionFilesHost>>,
        session_id: String,
    ) -> Self {
        Self {
            facts: None,
            inner: tokio::sync::Mutex::new(Inner {
                pty: None,
                pty_writer: None,
                generation: 0,
                dialect: ShellDialect::Posix,
                shell_exe: None,
                queue: VecDeque::new(),
                queue_running: false,
                retained: String::new(),
                foreground: None,
                occupying: None,
                background: HashMap::new(),
                shell_exit: None,
                had_reset: false,
                occupy_tail: None,
                occupy_exit: None,
            }),
            output_notify: Arc::new(Notify::new()),
            output_writer: tokio::sync::Mutex::new(()),
            config,
            lifecycle: CancellationToken::new(),
            host,
            timeline,
            dispatcher,
            owner,
            session_id,
            tasks: Arc::new(tokio::sync::Mutex::new(TaskTracker::new())),
        }
    }

    /// Runs a command. Serialized through the queue.
    pub async fn run(
        self: &Arc<Self>,
        command: String,
        context: CallContext,
        timeout_ms: u64,
        run_in_background: bool,
        cancel: CancellationToken,
    ) -> Result<ToolResult, String> {
        let timeout_ms = timeout_ms.min(MAX_TIMEOUT_MS);
        let (done_tx, done_rx) = oneshot::channel();
        {
            let mut inner = self.inner.lock().await;
            inner.queue.push_back(QueuedCommand {
                command,
                timeout_ms,
                run_in_background,
                cancel: cancel.clone(),
                context,
                done: done_tx,
            });
        }
        self.ensure_queue_processor().await;
        done_rx
            .await
            .map_err(|_| "shell session closed".to_string())?
    }

    async fn ensure_queue_processor(self: &Arc<Self>) {
        {
            let mut inner = self.inner.lock().await;
            if inner.queue_running {
                return;
            }
            inner.queue_running = true;
        }
        let this = self.clone();
        let tasks = self.tasks.lock().await;
        tasks.spawn(async move {
            this.process_queue().await;
        });
    }

    async fn process_queue(self: &Arc<Self>) {
        loop {
            let queued = {
                let mut inner = self.inner.lock().await;
                match inner.queue.pop_front() {
                    Some(queued) => queued,
                    None => {
                        inner.queue_running = false;
                        break;
                    }
                }
            };
            if queued.cancel.is_cancelled() || self.lifecycle.is_cancelled() {
                let _ = queued.done.send(Err("cancelled".into()));
                continue;
            }
            let result = self.execute_queued(&queued).await;
            let _ = queued.done.send(result);
        }
    }

    async fn execute_queued(
        self: &Arc<Self>,
        queued: &QueuedCommand,
    ) -> Result<ToolResult, String> {
        if let Some(result) = self.occupied_wait(queued).await {
            return result;
        }
        let reset_note = self.ensure_shell().await.map_err(|e| e.to_string())?;
        let mut result = if queued.run_in_background && !self.config.member {
            self.run_background(&queued.command, &queued.context)
                .await?
        } else {
            self.run_foreground(
                &queued.command,
                &queued.context,
                queued.timeout_ms,
                &queued.cancel,
            )
            .await?
        };
        if let (Some(note), ToolContent::Text(text)) = (&reset_note, &mut result.content) {
            text.push('\n');
            text.push_str(note);
        }
        Ok(result)
    }

    /// While the shell is occupied: wait for the occupying task, then report
    /// new output; the caller's command was never sent.
    async fn occupied_wait(
        self: &Arc<Self>,
        queued: &QueuedCommand,
    ) -> Option<Result<ToolResult, String>> {
        let inner = self.inner.lock().await;
        let notify = inner.occupying.as_ref().map(|task| task.ended.clone())?;
        let notified = notify.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        drop(inner);
        let deadline = tokio::time::Instant::now() + Duration::from_millis(queued.timeout_ms);
        let ended = tokio::select! {
            _ = &mut notified => true,
            _ = tokio::time::sleep_until(deadline) => false,
            _ = queued.cancel.cancelled() => return Some(Err("cancelled".into())),
            _ = self.lifecycle.cancelled() => {
                return Some(Err("shell session closed".into()));
            }
        };
        let mut inner = self.inner.lock().await;
        if ended || inner.occupying.is_none() {
            let tail = inner.occupy_tail.clone().unwrap_or_default();
            let exit = inner.occupy_exit.clone().unwrap_or_default();
            let mut text = String::new();
            if !tail.is_empty() {
                text.push_str(&tail);
                if !tail.ends_with('\n') {
                    text.push('\n');
                }
            }
            if !exit.is_empty() {
                text.push_str(&exit);
                text.push('\n');
            }
            text.push_str("The command was not executed: the shell was occupied. Resend it now.");
            return Some(Ok(ToolResult::text(text)));
        }
        let task = inner.occupying.as_mut().expect("checked above");
        let fresh = task.capture[task.delivered..].to_owned();
        task.delivered = task.capture.len();
        let mut text = String::new();
        if !fresh.is_empty() {
            text.push_str(&fresh);
            if !fresh.ends_with('\n') {
                text.push('\n');
            }
        }
        text.push_str(&format!(
            "Task {} still occupies the shell. The command was not executed; resend it after the task ends.\nTask ID: {}\nOutput: {}",
            task.task_id,
            task.task_id,
            task.output_path.display()
        ));
        Some(Ok(ToolResult::text(text)))
    }

    /// Spawns the shell on first use or after a death. Returns the reset
    /// note when this spawn replaces a dead shell.
    async fn ensure_shell(self: &Arc<Self>) -> Result<Option<String>, HostError> {
        tokio::fs::create_dir_all(&self.config.output_dir)
            .await
            .map_err(|error| HostError::failed(format!("Shell output directory: {error}")))?;
        let previous = {
            let inner = self.inner.lock().await;
            if self.lifecycle.is_cancelled() {
                return Err(HostError::Cancelled("shell session closed".into()));
            }
            if inner.pty.is_some() {
                return Ok(None);
            }
            inner.generation
        };
        if previous > 0 {
            self.handle_shell_exit(previous, None).await;
        }
        let reset_note = {
            let inner = self.inner.lock().await;
            inner.had_reset.then(|| "[shell was reset]".to_owned())
        };
        let shell = self.host.persistent_shell().await;
        let (exe, dialect) = match shell {
            ShellStatus::Available(runtime) => {
                let dialect = match runtime.edition {
                    ShellEdition::Pwsh | ShellEdition::WindowsPowershell => ShellDialect::Pwsh,
                    _ => ShellDialect::Posix,
                };
                (runtime.executable_path.clone(), dialect)
            }
            ShellStatus::Unavailable { reason, .. } => {
                return Err(HostError::failed(reason));
            }
        };
        let args = shell_args(dialect);
        let env = self
            .host
            .env
            .iter()
            .cloned()
            .chain([
                ("GIT_PAGER".into(), "cat".into()),
                ("NO_COLOR".into(), "1".into()),
                ("TERM".into(), "dumb".into()),
                ("PAGER".into(), "cat".into()),
            ])
            .collect();
        let spec = crate::host_platform::ProcessSpec {
            executable: exe.clone(),
            args,
            cwd: self.config.cwd.clone(),
            env,
        };
        // The persistent shell adds no failure note (host-platform-isolation.md#visibility).
        let roots = match self.facts.as_ref().and_then(|(ctx, key)| ctx.get_at(key)) {
            Some(facts) => {
                facts
                    .0
                    .workspace_roots(&self.config.cwd, self.lifecycle.clone())
                    .await?
            }
            None => vec![self.config.cwd.clone()],
        };
        let (mut spec, temporary, _) = self
            .host
            .prepare_isolated_process(spec, &roots, Some(&self.config.output_dir))
            .await
            .map_err(|error| HostError::failed(format!("{}: {}", error.code, error.reason)))?;
        spec.overlay_env(&self.config.env);
        let mut pty = self
            .host
            .spawn_pty(
                spec,
                PtySize {
                    cols: 500,
                    rows: 50,
                },
            )
            .map_err(|e| HostError::failed(e.to_string()))?;
        pty.hold(temporary);
        let reader = pty.take_reader();
        let writer = Arc::new(std::sync::Mutex::new(pty.take_writer()));
        let generation = {
            let mut inner = self.inner.lock().await;
            if self.lifecycle.is_cancelled() {
                let _ = pty.terminate().await;
                return Err(HostError::Cancelled("shell session closed".into()));
            }
            inner.generation += 1;
            inner.shell_exe = Some(exe);
            inner.dialect = dialect;
            inner.shell_exit = None;
            inner.had_reset = false;
            inner.occupy_tail = None;
            inner.occupy_exit = None;
            inner.pty = Some(pty);
            inner.pty_writer = Some(writer);
            inner.generation
        };
        let (tx, mut rx) = tokio::sync::mpsc::channel::<Option<Vec<u8>>>(256);
        std::thread::spawn(move || {
            let mut reader = reader;
            let mut buf = [0u8; 4096];
            loop {
                match reader.read(&mut buf) {
                    Ok(0) | Err(_) => {
                        let _ = tx.blocking_send(None);
                        break;
                    }
                    Ok(n) => {
                        if tx.blocking_send(Some(buf[..n].to_vec())).is_err() {
                            break;
                        }
                    }
                }
            }
        });
        let this = self.clone();
        let lifecycle = self.lifecycle.clone();
        {
            let tasks = self.tasks.lock().await;
            tasks.spawn(async move {
                let mut poll = tokio::time::interval(SHELL_EXIT_POLL);
                let mut reading = true;
                let mut decoder = crate::workspace_tools::exec::Decoder::default();
                let mut pending_escape = String::new();
                loop {
                    tokio::select! {
                        biased;
                        _ = lifecycle.cancelled() => break,
                        chunk = rx.recv(), if reading => match chunk {
                            Some(Some(bytes)) => {
                                let text = decode_pty_chunk(&mut decoder, &mut pending_escape, &bytes);
                                if !text.is_empty() {
                                    this.handle_output(&text).await;
                                }
                            }
                            _ => {
                                let tail = flush_pty_decoder(&mut decoder, &mut pending_escape);
                                if !tail.is_empty() {
                                    this.handle_output(&tail).await;
                                }
                                reading = false;
                            }
                        },
                        _ = poll.tick() => match this.liveness(generation).await {
                            Liveness::Alive => {}
                            Liveness::Replaced => break,
                            Liveness::Dead(status) => {
                                let mut cancelled = false;
                                if reading {
                                    let drain_deadline =
                                        tokio::time::Instant::now() + SHELL_EXIT_STDIO_GRACE;
                                    loop {
                                        let Some(remaining) = drain_deadline
                                            .checked_duration_since(tokio::time::Instant::now())
                                        else {
                                            break;
                                        };
                                        tokio::select! {
                                            biased;
                                            _ = lifecycle.cancelled() => {
                                                cancelled = true;
                                                break;
                                            }
                                            res = tokio::time::timeout(remaining, rx.recv()) => match res {
                                                Ok(Some(Some(bytes))) => {
                                                    let text = decode_pty_chunk(
                                                        &mut decoder,
                                                        &mut pending_escape,
                                                        &bytes,
                                                    );
                                                    if !text.is_empty() {
                                                        this.handle_output(&text).await;
                                                    }
                                                }
                                                Ok(Some(None)) | Ok(None) | Err(_) => break,
                                            }
                                        }
                                    }
                                }
                                if cancelled {
                                    break;
                                }
                                let tail = flush_pty_decoder(&mut decoder, &mut pending_escape);
                                if !tail.is_empty() {
                                    this.handle_output(&tail).await;
                                }
                                this.handle_shell_exit(generation, status).await;
                                break;
                            }
                        },
                    }
                }
            });
        }
        let exe_name = {
            let inner = self.inner.lock().await;
            inner
                .shell_exe
                .as_ref()
                .and_then(|p| p.file_name())
                .and_then(|n| n.to_str())
                .unwrap_or_default()
                .to_owned()
        };
        let init = match dialect {
            ShellDialect::Posix => {
                "unset HISTFILE; export TERM=dumb PAGER=cat GIT_PAGER=cat NO_COLOR=1"
            }
            ShellDialect::Pwsh => {
                "Remove-Module PSReadLine -ErrorAction SilentlyContinue; $env:GIT_PAGER='cat'; $env:NO_COLOR='1'; if ($PSStyle) { $PSStyle.OutputRendering = 'PlainText' }"
            }
        };
        let shell_extra = match (dialect, exe_name.as_str()) {
            (ShellDialect::Posix, "zsh") => {
                "; setopt NO_BANGHIST; unsetopt zle; stty -icanon -ixon 2>/dev/null || true"
            }
            (ShellDialect::Posix, _) => "; set +H; stty -ixon 2>/dev/null || true",
            (ShellDialect::Pwsh, _) => "",
        };
        self.send_initial(&format!("{init}{shell_extra}"))
            .await
            .map_err(HostError::failed)?;
        Ok(reset_note)
    }

    /// Sends the init command and waits for its markers; a timeout
    /// terminates the shell and fails the call.
    async fn send_initial(self: &Arc<Self>, command: &str) -> Result<(), String> {
        let (start, end) = marker_pair();
        let dialect = {
            let inner = self.inner.lock().await;
            inner.dialect
        };
        let wrapped = match dialect {
            ShellDialect::Posix => posix_command(command, &start, &end),
            ShellDialect::Pwsh => pwsh_command(command, &start, &end),
        };
        self.write_line(&wrapped).await.map_err(|e| e.to_string())?;
        let end_marker = end.full();
        let deadline = tokio::time::Instant::now() + INIT_TIMEOUT;
        loop {
            let notified = self.output_notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            {
                let inner = self.inner.lock().await;
                if inner.retained.contains(&end_marker) {
                    return Ok(());
                }
                if inner.pty.is_none() {
                    return Err("shell exited during initialization".into());
                }
            }
            let expired = tokio::select! {
                biased;
                _ = &mut notified => false,
                _ = tokio::time::sleep_until(deadline) => true,
                _ = self.lifecycle.cancelled() => true,
            };
            if !expired {
                continue;
            }
            let mut inner = self.inner.lock().await;
            let pty = inner.pty.take();
            inner.pty_writer = None;
            let captured = inner.retained.clone();
            inner.had_reset = true;
            drop(inner);
            if let Some(mut pty) = pty {
                let _ = pty.terminate().await;
            }
            if self.lifecycle.is_cancelled() {
                return Err("shell session closed".into());
            }
            return Err(format!(
                "shell did not initialize; captured output: {captured}"
            ));
        }
    }

    /// Consumes PTY output: folds it into the retained buffer, settles
    /// background tasks whose completion marker arrived (removing the marker
    /// from every capture), and advances the occupying task.
    async fn handle_output(self: &Arc<Self>, text: &str) {
        let mut finished_background: Vec<(String, PathBuf, String, String)> = Vec::new();
        let (commit, finished_occ) = {
            let mut guard = self.inner.lock().await;
            let inner = &mut *guard;
            inner.retained.push_str(text);
            if let Some(fg) = inner.foreground.as_mut() {
                if fg.started {
                    fg.output.push_str(text);
                    if !text.is_empty() {
                        fg.last_output_at = tokio::time::Instant::now();
                    }
                } else if let Some(pos) = inner.retained.rfind(&fg.start_marker) {
                    fg.started = true;
                    fg.output = inner.retained[pos + fg.start_marker.len()..].to_owned();
                    fg.last_output_at = tokio::time::Instant::now();
                }
            }
            if let Some(occ) = inner
                .occupying
                .as_mut()
                .filter(|occ| occ.started && !occ.stopping)
            {
                occ.pending.push_str(text);
            }
            let matched: Vec<(String, String)> = inner
                .background
                .values()
                .filter(|task| matches!(task.kind, BackgroundKind::Posix))
                .filter_map(|task| {
                    marker_code(&inner.retained, &task.end_marker)
                        .map(|code| (task.task_id.clone(), code))
                })
                .collect();
            for (task_id, code) in matched {
                let Some(task) = inner.background.remove(&task_id) else {
                    continue;
                };
                strip_marker(&mut inner.retained, &task.end_marker);
                if let Some(fg) = inner.foreground.as_mut().filter(|fg| fg.started) {
                    strip_marker(&mut fg.output, &task.end_marker);
                }
                if let Some(occ) = inner.occupying.as_mut() {
                    strip_marker(&mut occ.pending, &task.end_marker);
                }
                finished_background.push((
                    task.task_id.clone(),
                    task.output_path,
                    task.description,
                    code,
                ));
            }
            if let Some(fg) = inner.foreground.as_mut().filter(|fg| fg.started) {
                fg.trim_to_limit();
            }
            if inner.retained.len() > RETAINED_BUFFER_LIMIT {
                inner.retained = tail_bytes(&inner.retained, RETAINED_BUFFER_LIMIT).to_owned();
            }
            let advance = advance_occupying(inner);
            (advance.commit, advance.finished)
        };
        if let Some((path, text)) = commit {
            self.append_output(path, text).await;
        }
        let mut settled: Vec<Settlement> = Vec::new();
        for (task_id, output_path, description, code) in finished_background {
            let preview = file_tail_blocking(output_path.clone(), OUTPUT_LIMIT).await;
            let data = ExecEndedData {
                task_id: task_id.clone(),
                status: exit_status(&code),
                result: ended_result(&task_id, &output_path, &preview, &code),
            };
            settled.push(Settlement {
                data,
                description,
                ended: None,
            });
        }
        if let Some((task_id, output_path, code, description, ended)) = finished_occ {
            let preview = file_tail_blocking(output_path.clone(), OUTPUT_LIMIT).await;
            let data = ExecEndedData {
                task_id: task_id.clone(),
                status: exit_status(&code),
                result: ended_result(&task_id, &output_path, &preview, &code),
            };
            settled.push(Settlement {
                data,
                description,
                ended: Some(ended),
            });
        }
        for settlement in settled {
            self.settle(settlement.data, &settlement.description);
            if let Some(notify) = settlement.ended {
                notify.notify_waiters();
            }
        }
        self.output_notify.notify_waiters();
    }

    /// Whether the shell of `generation` still runs. A shell the session
    /// terminated itself (its PTY taken) counts as dead.
    async fn liveness(&self, generation: u64) -> Liveness {
        let mut inner = self.inner.lock().await;
        if inner.generation != generation {
            return Liveness::Replaced;
        }
        match inner.pty.as_mut() {
            None => Liveness::Dead(None),
            Some(pty) => match pty.try_wait() {
                Ok(None) => Liveness::Alive,
                Ok(status) => Liveness::Dead(status),
                Err(_) => Liveness::Dead(None),
            },
        }
    }

    /// The shell of `generation` died: note the exit, settle the occupying
    /// task and the POSIX background jobs as failed, and mark the reset for
    /// the next call.
    async fn handle_shell_exit(
        self: &Arc<Self>,
        generation: u64,
        status: Option<portable_pty::ExitStatus>,
    ) {
        let mut orphans: Vec<BackgroundTask> = Vec::new();
        let mut commits: Vec<(PathBuf, String)> = Vec::new();
        let mut finished_occ: Option<(String, PathBuf, String, Arc<Notify>)> = None;
        {
            let mut inner = self.inner.lock().await;
            if inner.generation != generation {
                return;
            }
            if inner.pty.take().is_some() {
                inner.pty_writer = None;
                let note = match status {
                    Some(status) => match status.signal() {
                        Some(signal) => format!("[shell killed by signal: {signal}]"),
                        None => format!("[shell exited: code {}]", status.exit_code()),
                    },
                    None => "[shell exited]".to_owned(),
                };
                inner.shell_exit = Some(note);
            }
            inner.had_reset = true;
            if inner
                .occupying
                .as_ref()
                .is_some_and(|occ| !occ.stopping || self.lifecycle.is_cancelled())
                && let Some(mut occ) = inner.occupying.take()
            {
                let text = occ.commit(occ.pending.len());
                if !text.is_empty() {
                    commits.push((occ.output_path.clone(), text));
                }
                inner.occupy_tail = Some(tail_bytes(&occ.capture, OUTPUT_LIMIT).to_owned());
                inner.occupy_exit = None;
                finished_occ = Some((occ.task_id, occ.output_path, occ.description, occ.ended));
            }
            if inner.dialect == ShellDialect::Posix {
                orphans = inner.background.drain().map(|(_, task)| task).collect();
            }
        }
        for (path, text) in commits {
            self.append_output(path, text).await;
        }
        let mut settled: Vec<Settlement> = Vec::new();
        if let Some((task_id, output_path, description, ended)) = finished_occ {
            let preview = file_tail_blocking(output_path.clone(), OUTPUT_LIMIT).await;
            let data = ExecEndedData {
                task_id: task_id.clone(),
                status: ExecStatus::Failed,
                result: reset_result(&task_id, &output_path, &preview),
            };
            settled.push(Settlement {
                data,
                description,
                ended: Some(ended),
            });
        }
        for task in orphans {
            let killed = match task.pid {
                Ok(pid) => kill_job(pid).await,
                Err(error) => Err(error),
            };
            let preview = file_tail_blocking(task.output_path.clone(), OUTPUT_LIMIT).await;
            let mut result = reset_result(&task.task_id, &task.output_path, &preview);
            if let Err(error) = killed {
                if let ToolContent::Text(text) = &mut result.content {
                    text.push_str(&format!("\nJob could not be terminated: {error}"));
                }
                if let Some(fields) = result.structured_content.as_mut() {
                    fields.insert("code".into(), "exec_terminate_failed".into());
                }
            }
            settled.push(Settlement {
                data: ExecEndedData {
                    task_id: task.task_id.clone(),
                    status: ExecStatus::Failed,
                    result,
                },
                description: task.description,
                ended: None,
            });
        }
        for settlement in settled {
            self.settle(settlement.data, &settlement.description);
            if let Some(notify) = settlement.ended {
                notify.notify_waiters();
            }
        }
        self.output_notify.notify_waiters();
    }

    /// Appends `exec/ended` and, for results the model should see, the wake
    /// input that carries it.
    fn settle(&self, data: ExecEndedData, description: &str) {
        if let Ok(event) = self
            .timeline
            .append(EventKind::ExecEnded(data.clone()).into())
            && wakes(&data)
        {
            let _ = self
                .timeline
                .append(wake_input(&event.id, &data, description.to_owned()));
        }
    }

    /// One foreground call: send the wrapped command, poll for its markers,
    /// convert to an occupying task on timeout.
    async fn run_foreground(
        self: &Arc<Self>,
        command: &str,
        context: &CallContext,
        timeout_ms: u64,
        cancel: &CancellationToken,
    ) -> Result<ToolResult, String> {
        let (start, end) = marker_pair();
        let start_marker = start.full();
        let end_marker = end.full();
        let dialect = {
            let mut inner = self.inner.lock().await;
            inner.foreground = Some(ForegroundCapture::new(start_marker.clone()));
            inner.dialect
        };
        let wrapped = match dialect {
            ShellDialect::Posix => posix_command(command, &start, &end),
            ShellDialect::Pwsh => pwsh_command(command, &start, &end),
        };
        if let Err(error) = self.write_line(&wrapped).await {
            self.inner.lock().await.foreground = None;
            return Err(error.to_string());
        }
        let deadline = tokio::time::Instant::now() + Duration::from_millis(timeout_ms);
        loop {
            let notified = self.output_notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            {
                let mut inner = self.inner.lock().await;
                if inner.pty.is_none() {
                    let note = inner
                        .shell_exit
                        .clone()
                        .unwrap_or_else(|| "[shell exited]".into());
                    let (raw_output, prior_omitted) = match inner.foreground.take() {
                        Some(fg) if fg.started => (fg.output, fg.omitted_bytes),
                        _ => (capture_since(&inner.retained, &start_marker), 0),
                    };
                    let (output, omitted) = bound_foreground_output(&raw_output, prior_omitted);
                    let mut text = String::new();
                    if !output.is_empty() {
                        text.push_str(&output);
                        if !output.ends_with('\n') {
                            text.push('\n');
                        }
                    }
                    text.push_str(&note);
                    if let Some(omitted) = omitted {
                        text.push_str(&format!("\n[Output truncated: {omitted} bytes omitted]"));
                    }
                    let mut result = ToolResult::text(text);
                    result.is_error = Some(true);
                    return Ok(ran(result, command, None));
                }
                if let Some(code) = marker_code(&inner.retained, &end_marker) {
                    let (raw_output, prior_omitted) = match inner.foreground.take() {
                        Some(fg) if fg.started => {
                            let body = match fg.output.rfind(&end_marker) {
                                Some(pos) => fg.output[..pos].to_owned(),
                                None => fg.output,
                            };
                            (body, fg.omitted_bytes)
                        }
                        _ => {
                            let pos = inner.retained.rfind(&end_marker).expect("marker present");
                            let body = match inner.retained.rfind(&start_marker) {
                                Some(start_pos) if start_pos + start_marker.len() <= pos => {
                                    inner.retained[start_pos + start_marker.len()..pos].to_owned()
                                }
                                _ => String::new(),
                            };
                            (body, 0)
                        }
                    };
                    let (output, omitted) = bound_foreground_output(&raw_output, prior_omitted);
                    let mut text = String::new();
                    if !output.is_empty() {
                        text.push_str(&output);
                        if !output.ends_with('\n') {
                            text.push('\n');
                        }
                    }
                    text.push_str(&exit_line(&code));
                    if code != "0" && (omitted.is_some() || raw_output.len() > 2_000) {
                        append_failure_highlights(&mut text, &raw_output);
                    }
                    if let Some(omitted) = omitted {
                        text.push_str(&format!("\n[Output truncated: {omitted} bytes omitted]"));
                    }
                    let mut result = ToolResult::text(text);
                    result.is_error = (code != "0").then_some(true);
                    return Ok(ran(result, command, code.parse().ok()));
                }
            }
            if timeout_ms >= 20_000 {
                let interactive_prompt = {
                    let inner = self.inner.lock().await;
                    inner.foreground.as_ref().and_then(|fg| {
                        (fg.started && fg.last_output_at.elapsed() >= Duration::from_secs(15))
                            .then(|| {
                                crate::workspace_tools::exec::looks_like_interactive_prompt(
                                    &fg.output,
                                )
                            })
                            .flatten()
                    })
                };
                if let Some(prompt_kind) = interactive_prompt {
                    let mut result = self.interrupt(&start_marker, &end_marker).await?;
                    if let ToolContent::Text(ref mut text) = result.content {
                        text.push_str(&format!(
                            "\n[Stopped early: detected interactive {prompt_kind} after 15s idle; re-run with non-interactive flags such as -y, --yes, --force, or CI=1]"
                        ));
                    }
                    return Ok(ran(result, command, None));
                }
            }
            if tokio::time::Instant::now() >= deadline {
                if self.config.member {
                    return self
                        .interrupt(&start_marker, &end_marker)
                        .await
                        .map(|result| ran(result, command, None));
                }
                return self
                    .occupy_current(command, context, start_marker, end_marker)
                    .await;
            }
            let prompt_check_at = tokio::time::Instant::now() + Duration::from_secs(3);
            let next_wake = if timeout_ms >= 20_000 {
                deadline.min(prompt_check_at)
            } else {
                deadline
            };
            tokio::select! {
                _ = self.lifecycle.cancelled() => {
                    self.inner.lock().await.foreground = None;
                    return Err("shell session closed".into());
                }
                _ = cancel.cancelled() => {
                    return self
                        .interrupt(&start_marker, &end_marker)
                        .await
                        .map(|result| ran(result, command, None));
                }
                _ = &mut notified => {}
                _ = tokio::time::sleep_until(next_wake) => {}
            }
        }
    }

    /// Turn stop and member timeout: Ctrl+C, bounded marker wait; without
    /// the marker the shell tree is terminated and the session resets.
    async fn interrupt(
        self: &Arc<Self>,
        start_marker: &str,
        end_marker: &str,
    ) -> Result<ToolResult, String> {
        let _ = tokio::time::timeout(
            INTERRUPT_WRITE_TIMEOUT,
            self.write_pty_bytes(b"\x03".to_vec()),
        )
        .await;
        let deadline = tokio::time::Instant::now() + STOP_WAIT;
        loop {
            let notified = self.output_notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            {
                let mut inner = self.inner.lock().await;
                if inner.pty.is_none() {
                    inner.foreground = None;
                    return Ok(ToolResult::error(
                        "[Command interrupted; the shell exited and will be reset]",
                    ));
                }
                if inner.retained.contains(end_marker) {
                    let (raw_output, prior_omitted) = match inner.foreground.take() {
                        Some(fg) if fg.started => {
                            let body = match fg.output.rfind(end_marker) {
                                Some(pos) => fg.output[..pos].to_owned(),
                                None => fg.output,
                            };
                            (body, fg.omitted_bytes)
                        }
                        _ => {
                            let body = capture_since(&inner.retained, start_marker);
                            let body = match body.rfind(end_marker) {
                                Some(pos) => body[..pos].to_owned(),
                                None => body,
                            };
                            (body, 0)
                        }
                    };
                    let (output, omitted) = bound_foreground_output(&raw_output, prior_omitted);
                    let mut text = String::new();
                    if !output.is_empty() {
                        text.push_str(&output);
                        if !output.ends_with('\n') {
                            text.push('\n');
                        }
                    }
                    text.push_str("[Command interrupted]");
                    if let Some(omitted) = omitted {
                        text.push_str(&format!("\n[Output truncated: {omitted} bytes omitted]"));
                    }
                    return Ok(ToolResult::error(text));
                }
            }
            if tokio::time::Instant::now() >= deadline {
                let pty = {
                    let mut inner = self.inner.lock().await;
                    inner.foreground = None;
                    let pty = inner.pty.take();
                    inner.pty_writer = None;
                    inner.shell_exit = Some("[shell was terminated]".into());
                    inner.had_reset = true;
                    pty
                };
                if let Some(mut pty) = pty {
                    let _ = pty.terminate().await;
                }
                return Ok(ToolResult::error(
                    "[Command interrupted; the shell was terminated and reset]",
                ));
            }
            tokio::select! {
                _ = self.lifecycle.cancelled() => {
                    self.inner.lock().await.foreground = None;
                    return Err("shell session closed".into());
                }
                _ = &mut notified => {}
                _ = tokio::time::sleep_until(deadline) => {}
            }
        }
    }

    /// ADR 013 D2: a task log the model is given is registered before the
    /// result leaves this part. The shell owns only paths under its own
    /// output directory; a registration failure fails the call.
    async fn register_output(&self, path: &Path) -> Result<(), String> {
        let Some(owner) = &self.owner else {
            return Ok(());
        };
        if !path.starts_with(&self.config.output_dir) {
            return Err(format!(
                "Shell output path {} is outside the branch's output directory",
                path.display()
            ));
        }
        owner
            .0
            .register(self.session_id.clone(), path.to_path_buf())
            .await
            .map_err(|failure| failure.to_string())
    }

    /// Registers the running command as the occupying task and reports it.
    async fn occupy_current(
        self: &Arc<Self>,
        command: &str,
        context: &CallContext,
        start_marker: String,
        end_marker: String,
    ) -> Result<ToolResult, String> {
        let task_id = format!("exec-{}", uuid::Uuid::new_v4().simple());
        let output_path = self.config.output_dir.join(format!("{task_id}.log"));
        if let Err(error) = self.register_output(&output_path).await {
            let pty = {
                let mut inner = self.inner.lock().await;
                inner.foreground = None;
                inner.pty_writer = None;
                inner.had_reset = true;
                inner.pty.take()
            };
            if let Some(mut pty) = pty {
                let _ = pty.terminate().await;
            }
            return Err(error);
        }
        let description = describe(command);
        let settled = {
            let mut inner = self.inner.lock().await;
            if self.lifecycle.is_cancelled() {
                inner.foreground = None;
                inner.pty_writer = None;
                inner.had_reset = true;
                let pty = inner.pty.take();
                drop(inner);
                if let Some(mut pty) = pty {
                    let _ = pty.terminate().await;
                }
                return Err("shell session closed".into());
            }
            if inner.pty.is_none() {
                let note = inner
                    .shell_exit
                    .clone()
                    .unwrap_or_else(|| "[shell exited]".into());
                let (raw_output, prior_omitted) = match inner.foreground.take() {
                    Some(fg) if fg.started => (fg.output, fg.omitted_bytes),
                    _ => (capture_since(&inner.retained, &start_marker), 0),
                };
                let (output, omitted) = bound_foreground_output(&raw_output, prior_omitted);
                let mut text = String::new();
                if !output.is_empty() {
                    text.push_str(&output);
                    if !output.ends_with('\n') {
                        text.push('\n');
                    }
                }
                text.push_str(&note);
                if let Some(omitted) = omitted {
                    text.push_str(&format!("\n[Output truncated: {omitted} bytes omitted]"));
                }
                let mut result = ToolResult::text(text);
                result.is_error = Some(true);
                return Ok(ran(result, command, None));
            }
            if let Some(code) = marker_code(&inner.retained, &end_marker) {
                let (raw_output, prior_omitted) = match inner.foreground.take() {
                    Some(fg) if fg.started => {
                        let body = match fg.output.rfind(&end_marker) {
                            Some(pos) => fg.output[..pos].to_owned(),
                            None => fg.output,
                        };
                        (body, fg.omitted_bytes)
                    }
                    _ => {
                        let pos = inner.retained.rfind(&end_marker).expect("marker present");
                        let body = match inner.retained.rfind(&start_marker) {
                            Some(start_pos) if start_pos + start_marker.len() <= pos => {
                                inner.retained[start_pos + start_marker.len()..pos].to_owned()
                            }
                            _ => inner.retained[..pos].to_owned(),
                        };
                        (body, 0)
                    }
                };
                let (output, omitted) = bound_foreground_output(&raw_output, prior_omitted);
                let mut text = String::new();
                if !output.is_empty() {
                    text.push_str(&output);
                    if !output.ends_with('\n') {
                        text.push('\n');
                    }
                }
                text.push_str(&exit_line(&code));
                if code != "0" && (omitted.is_some() || raw_output.len() > 2_000) {
                    append_failure_highlights(&mut text, &raw_output);
                }
                if let Some(omitted) = omitted {
                    text.push_str(&format!("\n[Output truncated: {omitted} bytes omitted]"));
                }
                let mut result = ToolResult::text(text);
                result.is_error = (code != "0").then_some(true);
                return Ok(ran(result, command, code.parse().ok()));
            }
            let (started, pending) = match inner.foreground.take() {
                Some(fg) if fg.started => (true, fg.output),
                _ => (false, String::new()),
            };
            let task = OccupyingTask {
                task_id: task_id.clone(),
                output_path: output_path.clone(),
                start_marker,
                end_marker,
                started,
                pending,
                capture: String::new(),
                delivered: 0,
                description: description.clone(),
                ended: Arc::new(Notify::new()),
                stopping: false,
                stop_result: Arc::new(std::sync::Mutex::new(None)),
            };
            if let Err(error) = self.timeline.append(
                EventKind::ExecStarted(ExecStartedData {
                    turn_id: context.turn_id.clone(),
                    request_id: context.request_id.clone(),
                    call_id: context.call_id.clone(),
                    task_id: task_id.clone(),
                    description: description.clone(),
                    output_path: output_path.to_string_lossy().into_owned(),
                })
                .into(),
            ) {
                inner.pty_writer = None;
                inner.had_reset = true;
                let pty = inner.pty.take();
                drop(inner);
                if let Some(mut pty) = pty {
                    let _ = pty.terminate().await;
                }
                return Err(error.to_string());
            }
            inner.occupy_tail = None;
            inner.occupy_exit = None;
            inner.occupying = Some(task);
            advance_occupying(&mut inner)
        };
        if let Some((path, text)) = settled.commit {
            self.append_output(path, text).await;
        }
        if let Some((task_id, output_path, code, description, ended)) = settled.finished {
            let preview = file_tail_blocking(output_path.clone(), OUTPUT_LIMIT).await;
            let data = ExecEndedData {
                task_id: task_id.clone(),
                status: exit_status(&code),
                result: ended_result(&task_id, &output_path, &preview, &code),
            };
            self.settle(data, &description);
            ended.notify_waiters();
        }
        let (preview, omitted) = bound_output(
            &file_tail_blocking(output_path.clone(), OUTPUT_LIMIT * 4).await,
            OUTPUT_LIMIT,
        );
        let mut text = String::new();
        if !preview.is_empty() {
            text.push_str(&preview);
            if !preview.ends_with('\n') {
                text.push('\n');
            }
        }
        text.push_str(&format!(
            "Command is still running and occupies the shell.\nTask ID: {task_id}\nOutput: {}",
            output_path.display()
        ));
        if let Some(omitted) = omitted {
            text.push_str(&format!("\n[Output truncated: {omitted} bytes omitted]"));
        }
        let mut result = ToolResult::text(text);
        result.structured_content = Some(structured(json!({
            "type": "started",
            "taskId": task_id,
            "outputPath": output_path.to_string_lossy(),
        })));
        Ok(ran(result, command, None))
    }

    /// Starts an explicit background job and returns its task id at once.
    async fn run_background(
        self: &Arc<Self>,
        command: &str,
        context: &CallContext,
    ) -> Result<ToolResult, String> {
        let task_id = format!("exec-{}", uuid::Uuid::new_v4().simple());
        let output_path = self.config.output_dir.join(format!("{task_id}.log"));
        self.register_output(&output_path).await?;
        let completion = marker_pair().1;
        let pid_marker = marker_pair().1;
        let description = describe(command);
        let dialect = {
            let inner = self.inner.lock().await;
            inner.dialect
        };
        let (wrapped, kind) = match dialect {
            ShellDialect::Posix => (
                posix_background(command, &output_path, &completion, &pid_marker),
                BackgroundKind::Posix,
            ),
            ShellDialect::Pwsh => {
                let shell = {
                    let inner = self.inner.lock().await;
                    inner.shell_exe.clone()
                }
                .ok_or("shell executable unknown")?;
                let result_path = self.config.output_dir.join(format!("{task_id}.result"));
                let error_path = self.config.output_dir.join(format!("{task_id}.err"));
                (
                    pwsh_background(
                        command,
                        &shell,
                        &output_path,
                        &error_path,
                        &result_path,
                        &completion,
                        &pid_marker,
                    ),
                    BackgroundKind::Pwsh {
                        result_path: result_path.clone(),
                        error_path: error_path.clone(),
                    },
                )
            }
        };
        let pwsh_paths = match &kind {
            BackgroundKind::Pwsh {
                result_path,
                error_path,
            } => Some((result_path.clone(), error_path.clone())),
            BackgroundKind::Posix => None,
        };
        {
            let mut inner = self.inner.lock().await;
            if self.lifecycle.is_cancelled() {
                return Err("shell session closed".into());
            }
            self.timeline
                .append(
                    EventKind::ExecStarted(ExecStartedData {
                        turn_id: context.turn_id.clone(),
                        request_id: context.request_id.clone(),
                        call_id: context.call_id.clone(),
                        task_id: task_id.clone(),
                        description: description.clone(),
                        output_path: output_path.to_string_lossy().into_owned(),
                    })
                    .into(),
                )
                .map_err(|error| error.to_string())?;
            inner.background.insert(
                task_id.clone(),
                BackgroundTask {
                    task_id: task_id.clone(),
                    output_path: output_path.clone(),
                    end_marker: completion.full(),
                    pid: Err(std::io::Error::other("the job pid was not reported")),
                    kind,
                    description: description.clone(),
                },
            );
        }
        if let Err(error) = self.write_line(&wrapped).await {
            let task = self.inner.lock().await.background.remove(&task_id);
            if let Some(task) = task {
                self.settle(
                    ExecEndedData {
                        task_id: task_id.clone(),
                        status: ExecStatus::Failed,
                        result: ToolResult::error(error.to_string()),
                    },
                    &task.description,
                );
            }
            return Err(error.to_string());
        }
        let pid_marker_full = pid_marker.full();
        let deadline = tokio::time::Instant::now() + PID_WAIT;
        loop {
            let notified = self.output_notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            let found = {
                let inner = self.inner.lock().await;
                marker_code(&inner.retained, &pid_marker_full)
            };
            if let Some(code) = found {
                let mut inner = self.inner.lock().await;
                let Inner {
                    pty, background, ..
                } = &mut *inner;
                if let Some(task) = background.get_mut(&task_id) {
                    task.pid = code
                        .parse::<u32>()
                        .map_err(|_| {
                            std::io::Error::new(std::io::ErrorKind::InvalidData, "Invalid job pid")
                        })
                        .and_then(|pid| {
                            pty.as_ref()
                                .ok_or_else(|| std::io::Error::other("shell exited"))?
                                .job_pid(pid)
                        });
                }
                break;
            }
            if tokio::time::Instant::now() >= deadline {
                break;
            }
            tokio::select! {
                _ = self.lifecycle.cancelled() => break,
                _ = &mut notified => {}
                _ = tokio::time::sleep_until(deadline) => {}
            }
        }
        if let Some((result_path, error_path)) = pwsh_paths {
            let this = self.clone();
            let lifecycle = self.lifecycle.clone();
            let marker = completion.full();
            let watched = task_id.clone();
            let output_path = output_path.clone();
            let tasks = self.tasks.lock().await;
            tasks.spawn(async move {
                loop {
                    tokio::select! {
                        _ = lifecycle.cancelled() => return,
                        _ = tokio::time::sleep(PWSH_FILE_POLL) => {}
                    }
                    let description = {
                        let inner = this.inner.lock().await;
                        match inner.background.get(&watched) {
                            None => return,
                            Some(task) => task.description.clone(),
                        }
                    };
                    let finished = tokio::fs::read_to_string(&result_path)
                        .await
                        .ok()
                        .and_then(|text| marker_code(&text, &marker))
                        .map(|code| (code, description));
                    if let Some((code, task_description)) = finished {
                        let task_id = watched.clone();
                        let removed = {
                            let mut inner = this.inner.lock().await;
                            inner.background.remove(&task_id)
                        };
                        let Some(_) = removed else {
                            return;
                        };
                        let tail_path = output_path.clone();
                        let preview = file_tail_blocking(tail_path, OUTPUT_LIMIT).await;
                        let mut result = ended_result(&task_id, &output_path, &preview, &code);
                        if let ToolContent::Text(text) = &mut result.content {
                            text.push_str(&format!("\nStandard error: {}", error_path.display()));
                        }
                        let data = ExecEndedData {
                            task_id: task_id.clone(),
                            status: exit_status(&code),
                            result,
                        };
                        this.settle(data, &task_description);
                        return;
                    }
                }
            });
        }
        let mut result = ToolResult::text(format!(
            "Background command started.\nTask ID: {task_id}\nOutput: {}",
            output_path.display()
        ));
        result.structured_content = Some(structured(json!({
            "type": "started",
            "taskId": task_id,
            "outputPath": output_path.to_string_lossy(),
        })));
        Ok(ran(result, command, None))
    }

    /// Stops a task by id.
    pub async fn stop(self: &Arc<Self>, task_id: &str) -> Result<ExecEndedData, TaskError> {
        enum OccupyingStop {
            Start {
                output_path: PathBuf,
                end_marker: String,
                text: String,
                stop_result: Arc<std::sync::Mutex<Option<ExecEndedData>>>,
            },
            Wait {
                ended: Arc<Notify>,
                stop_result: Arc<std::sync::Mutex<Option<ExecEndedData>>>,
            },
            None,
        }
        let occupying_stop = {
            let mut inner = self.inner.lock().await;
            if let Some(occ) = inner
                .occupying
                .as_mut()
                .filter(|task| task.task_id == task_id)
            {
                if occ.stopping {
                    OccupyingStop::Wait {
                        ended: Arc::clone(&occ.ended),
                        stop_result: Arc::clone(&occ.stop_result),
                    }
                } else {
                    occ.stopping = true;
                    let text = occ.commit(occ.pending.len());
                    OccupyingStop::Start {
                        output_path: occ.output_path.clone(),
                        end_marker: occ.end_marker.clone(),
                        text,
                        stop_result: Arc::clone(&occ.stop_result),
                    }
                }
            } else {
                OccupyingStop::None
            }
        };
        if let OccupyingStop::Wait { ended, stop_result } = occupying_stop {
            loop {
                let notified = ended.notified();
                tokio::pin!(notified);
                notified.as_mut().enable();
                if let Some(data) = stop_result.lock().unwrap().clone() {
                    return Ok(data);
                }
                let still_occupying = {
                    let inner = self.inner.lock().await;
                    inner
                        .occupying
                        .as_ref()
                        .is_some_and(|task| task.task_id == task_id)
                };
                if !still_occupying {
                    return Ok(stop_result.lock().unwrap().clone().unwrap_or_else(|| {
                        ExecEndedData {
                            task_id: task_id.to_owned(),
                            status: ExecStatus::Cancelled,
                            result: ToolResult::text("Command interrupted."),
                        }
                    }));
                }
                notified.await;
            }
        }
        if let OccupyingStop::Start {
            output_path,
            end_marker,
            text,
            stop_result,
        } = occupying_stop
        {
            // Run the interrupt/termination/settlement sequence in a tracked
            // task so caller cancellation cannot strand `inner.occupying` with
            // `stopping = true` and deadlock subsequent shell commands.
            let session = Arc::clone(self);
            let task_id_owned = task_id.to_owned();
            let (tx, rx) = tokio::sync::oneshot::channel();
            let tracker = self.tasks.lock().await.clone();
            tracker.spawn(async move {
                struct PanicClear {
                    session: Arc<ShellSession>,
                    task_id: String,
                    settled: bool,
                }
                impl Drop for PanicClear {
                    fn drop(&mut self) {
                        if self.settled {
                            return;
                        }
                        if let Ok(mut inner) = self.session.inner.try_lock()
                            && let Some(occ) = inner
                                .occupying
                                .take_if(|task| task.task_id == self.task_id)
                        {
                            inner.occupy_tail =
                                Some(tail_bytes(&occ.capture, OUTPUT_LIMIT).to_owned());
                            inner.occupy_exit = Some("[Command interrupted]".into());
                            occ.ended.notify_waiters();
                        }
                    }
                }
                let mut guard = PanicClear {
                    session: Arc::clone(&session),
                    task_id: task_id_owned.clone(),
                    settled: false,
                };
                if !text.is_empty() {
                    session.append_output(output_path.clone(), text).await;
                }
                let _ = tokio::time::timeout(
                    INTERRUPT_WRITE_TIMEOUT,
                    session.write_pty_bytes(b"\x03".to_vec()),
                )
                .await;
                let deadline = tokio::time::Instant::now() + STOP_WAIT;
                let mut found = false;
                loop {
                    let notified = session.output_notify.notified();
                    tokio::pin!(notified);
                    notified.as_mut().enable();
                    let state = {
                        let inner = session.inner.lock().await;
                        (inner.pty.is_none(), inner.retained.contains(&end_marker))
                    };
                    if state.0 || state.1 {
                        found = state.1;
                        break;
                    }
                    if tokio::time::Instant::now() >= deadline {
                        break;
                    }
                    tokio::select! {
                        _ = &mut notified => {}
                        _ = tokio::time::sleep_until(deadline) => {}
                    }
                }
                let mut terminate_error: Option<std::io::Error> = None;
                if !found {
                    let pty = {
                        let mut inner = session.inner.lock().await;
                        let pty = inner.pty.take();
                        inner.pty_writer = None;
                        inner.shell_exit = Some("[shell was terminated]".into());
                        inner.had_reset = true;
                        pty
                    };
                    if let Some(mut pty) = pty
                        && let Err(error) = pty.terminate().await
                    {
                        terminate_error = Some(error);
                    }
                }
                let data = match &terminate_error {
                    None => ExecEndedData {
                        task_id: task_id_owned.clone(),
                        status: ExecStatus::Cancelled,
                        result: ToolResult::text("Command interrupted."),
                    },
                    Some(error) => {
                        let mut result = ToolResult::error(format!(
                            "Command could not be terminated: {error}\nOutput: {}",
                            output_path.display()
                        ));
                        result.structured_content = Some(structured(json!({
                            "code": "exec_terminate_failed",
                            "taskId": task_id_owned,
                            "outputPath": output_path.to_string_lossy(),
                        })));
                        ExecEndedData {
                            task_id: task_id_owned.clone(),
                            status: ExecStatus::Failed,
                            result,
                        }
                    }
                };
                // Publish `stop_result` BEFORE removing `inner.occupying` so a
                // concurrent `OccupyingStop::Wait` caller can never observe
                // `still_occupying == false` while `stop_result` is still `None`.
                *stop_result.lock().unwrap() = Some(data.clone());
                let finished = {
                    let mut inner = session.inner.lock().await;
                    if let Some(occ) = inner
                        .occupying
                        .take_if(|task| task.task_id == task_id_owned)
                    {
                        inner.occupy_tail = Some(tail_bytes(&occ.capture, OUTPUT_LIMIT).to_owned());
                        inner.occupy_exit = Some(if terminate_error.is_some() {
                            "[Command failed to terminate]".into()
                        } else {
                            "[Command interrupted]".into()
                        });
                        Some((occ.description, occ.ended))
                    } else {
                        None
                    }
                };
                if let Some((description, ended)) = finished {
                    session.settle(data.clone(), &description);
                    ended.notify_waiters();
                }
                guard.settled = true;
                let _ = tx.send(data);
            });
            return Ok(rx.await.unwrap_or_else(|_| ExecEndedData {
                task_id: task_id.to_owned(),
                status: ExecStatus::Cancelled,
                result: ToolResult::text("Command interrupted."),
            }));
        }
        let task = {
            let mut inner = self.inner.lock().await;
            inner.background.remove(task_id)
        };
        if let Some(task) = task {
            let terminated = match task.pid {
                Ok(pid) => stop_job(pid).await,
                Err(error) => Err(error),
            };
            let data = match terminated {
                Ok(()) => ExecEndedData {
                    task_id: task_id.to_owned(),
                    status: ExecStatus::Cancelled,
                    result: ToolResult::text("Background command stopped."),
                },
                Err(error) => {
                    let mut result = ToolResult::error(format!(
                        "Background command could not be terminated: {error}\nOutput: {}",
                        task.output_path.display()
                    ));
                    result.structured_content = Some(structured(json!({
                        "code": "exec_terminate_failed",
                        "taskId": task_id,
                        "outputPath": task.output_path.to_string_lossy(),
                    })));
                    ExecEndedData {
                        task_id: task_id.to_owned(),
                        status: ExecStatus::Failed,
                        result,
                    }
                }
            };
            self.settle(data.clone(), &task.description);
            return Ok(data);
        }
        Err(TaskError::Unknown)
    }

    async fn write_pty_bytes(&self, bytes: Vec<u8>) -> Result<(), HostError> {
        let writer = {
            let inner = self.inner.lock().await;
            inner.pty_writer.clone()
        };
        let Some(writer) = writer else {
            return Err(HostError::failed("Shell is not running"));
        };
        tokio::task::spawn_blocking(move || {
            let mut guard = writer
                .lock()
                .map_err(|_| std::io::Error::other("shell writer poisoned"))?;
            guard.write_all(&bytes)
        })
        .await
        .map_err(|e| HostError::failed(format!("Shell write task failed: {e}")))?
        .map_err(|e| HostError::failed(format!("Shell write failed: {e}")))
    }

    async fn write_line(&self, line: &str) -> Result<(), HostError> {
        self.write_pty_bytes(format!("{line}\n").into_bytes()).await
    }

    async fn append_output(&self, path: PathBuf, text: String) {
        if text.is_empty() {
            return;
        }
        let _guard = self.output_writer.lock().await;
        let _ = tokio::task::spawn_blocking(move || append_file(&path, &text)).await;
    }
}

impl ExecStop for ShellSession {
    fn stop(
        self: Arc<Self>,
        task_id: String,
    ) -> BoxFuture<'static, Result<ExecEndedData, TaskError>> {
        Box::pin(async move { ShellSession::stop(&self, &task_id).await })
    }
}

impl OccupyingTask {
    /// Moves `pending[..upto]` into the bounded capture and returns the text
    /// to append to the output file.
    fn commit(&mut self, upto: usize) -> String {
        let text: String = self.pending.drain(..upto).collect();
        self.capture.push_str(&text);
        let limit = OUTPUT_LIMIT * 2;
        if self.capture.len() > limit {
            let mut start = self.capture.len() - limit;
            while !self.capture.is_char_boundary(start) {
                start += 1;
            }
            self.capture.drain(..start);
            self.delivered = self.delivered.saturating_sub(start);
        }
        text
    }
}

struct OccupyAdvance {
    commit: Option<(PathBuf, String)>,
    finished: Option<(String, PathBuf, String, String, Arc<Notify>)>,
}

/// Advances the occupying task: seeds its output once the start marker is
/// in the stream, commits what cannot be a marker, and settles it when its
/// end marker line is complete.
fn advance_occupying(inner: &mut Inner) -> OccupyAdvance {
    let Inner {
        retained,
        occupying,
        occupy_tail,
        occupy_exit,
        ..
    } = inner;
    let Some(occ) = occupying.as_mut() else {
        return OccupyAdvance {
            commit: None,
            finished: None,
        };
    };
    if occ.stopping {
        return OccupyAdvance {
            commit: None,
            finished: None,
        };
    }
    if !occ.started {
        let Some(pos) = retained.rfind(&occ.start_marker) else {
            return OccupyAdvance {
                commit: None,
                finished: None,
            };
        };
        occ.started = true;
        occ.pending = retained[pos + occ.start_marker.len()..].to_owned();
    }
    let Some(code) = marker_code(&occ.pending, &occ.end_marker) else {
        let text = occ.commit(marker_hold(&occ.pending));
        return OccupyAdvance {
            commit: (!text.is_empty()).then(|| (occ.output_path.clone(), text)),
            finished: None,
        };
    };
    let end = occ.pending.find(&occ.end_marker).expect("marker present");
    let text = occ.commit(end);
    let commit = (!text.is_empty()).then(|| (occ.output_path.clone(), text));
    let occ = occupying.take().expect("checked above");
    *occupy_tail = Some(tail_bytes(&occ.capture, OUTPUT_LIMIT).to_owned());
    *occupy_exit = Some(exit_line(&code));
    OccupyAdvance {
        commit,
        finished: Some((
            occ.task_id,
            occ.output_path,
            code,
            occ.description,
            occ.ended,
        )),
    }
}

/// The plugin.
pub struct ShellSessionPlugin {
    facts: Key<crate::file_access::FileAccessFacts>,
    session: Key<ShellSession>,
    stop: Key<dyn ExecStop>,
    timeline: Key<Timeline>,
    dispatcher: Key<Dispatcher>,
    host: Key<HostPlatform>,
    lifecycle: Key<lacus_agent_runtime::BranchLifecycle>,
    session_config: Key<lacus_agent_runtime::SessionConfig>,
    identity: Key<lacus_agent_runtime::TimelineIdentity>,
    config: Option<ShellSessionConfig>,
}

impl ShellSessionPlugin {
    pub fn new(names: &Names<'_>, config: ShellSessionConfig) -> rutis::Result<Self> {
        Ok(Self {
            config: Some(config),
            ..Self::session(names)?
        })
    }

    /// Derive execution settings from the owning Session.
    pub fn session(names: &Names<'_>) -> rutis::Result<Self> {
        Ok(Self {
            facts: names.key()?,
            session: names.key()?,
            stop: names.key()?,
            timeline: names.key()?,
            dispatcher: names.key()?,
            host: names.key()?,
            lifecycle: names.key()?,
            session_config: names.key()?,
            identity: names.key()?,
            config: None,
        })
    }
}

impl DynPlugin for ShellSessionPlugin {
    fn name(&self) -> &str {
        "ShellSession"
    }
    fn injects(&self) -> Vec<TypeKey> {
        vec![
            self.timeline.erase(),
            self.dispatcher.erase(),
            self.host.erase(),
            self.lifecycle.erase(),
            self.session_config.erase(),
            self.identity.erase(),
        ]
    }
    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        Box::pin(async move {
            let timeline = ctx.require_at(&self.timeline)?;
            let dispatcher = ctx.require_at(&self.dispatcher)?;
            let host = ctx.require_at(&self.host)?;
            let config = ctx.require_at(&self.session_config)?;
            let identity = ctx.require_at(&self.identity)?;
            let owner = ctx.get::<SessionFilesHost>();
            let mut session = ShellSession::new(
                self.config.clone().unwrap_or_else(|| ShellSessionConfig {
                    cwd: PathBuf::from(&config.cwd),
                    member: config.collaboration_role
                        == lacus_agent_runtime::CollaborationRole::Member,
                    output_dir: host
                        .home
                        .join(crate::host_platform::EXEC_DIRECTORY)
                        .join(&identity.session_id)
                        .join(&identity.branch_id),
                    env: config.env.clone(),
                }),
                host,
                timeline,
                dispatcher,
                owner,
                identity.session_id.clone(),
            );
            session.facts = Some((ctx.clone(), self.facts.clone()));
            let session = Arc::new(session);
            let service = session.clone();
            ctx.effect(move || async move {
                service.lifecycle.cancel();
                let pty = {
                    let mut inner = service.inner.lock().await;
                    let pty = inner.pty.take();
                    inner.pty_writer = None;
                    for queued in inner.queue.drain(..) {
                        let _ = queued.done.send(Err("shell session closed".into()));
                    }
                    pty
                };
                if let Some(mut pty) = pty {
                    let _ = pty.terminate().await;
                }
                service.output_notify.notify_waiters();
                let tasks = service.tasks.lock().await.clone();
                tasks.close();
                tasks.wait().await;
                let generation = service.inner.lock().await.generation;
                service.handle_shell_exit(generation, None).await;
                let remaining = service
                    .inner
                    .lock()
                    .await
                    .background
                    .keys()
                    .cloned()
                    .collect::<Vec<_>>();
                for task in remaining {
                    let _ = ShellSession::stop(&service, &task).await;
                }
                Ok(())
            })?;
            ctx.provide_at(self.session.clone(), session.clone())?;
            ctx.provide_at::<dyn ExecStop>(self.stop.clone(), session)?;
            Ok(Effect::Done)
        })
    }
}

fn shell_args(dialect: ShellDialect) -> Vec<std::ffi::OsString> {
    match dialect {
        ShellDialect::Posix => vec!["-i".into()],
        ShellDialect::Pwsh => vec!["-NoLogo".into(), "-NoProfile".into()],
    }
}

/// Declares the command the call sent to the shell (session boundary A.6):
/// the exit status the end marker carried, or none while it was still
/// running.
fn ran(mut result: ToolResult, command: &str, exit_code: Option<i32>) -> ToolResult {
    result.effects = Some(vec![ToolEffect::CommandRun {
        command: command.to_owned(),
        exit_code,
        signal: None,
    }]);
    result
}

fn describe(command: &str) -> String {
    command
        .lines()
        .next()
        .unwrap_or_default()
        .chars()
        .take(DESCRIPTION_CHARS)
        .collect()
}

fn structured(value: serde_json::Value) -> JsonObject {
    value.as_object().cloned().unwrap_or_default()
}

/// Keeps the earliest prefix within `limit`.
fn bound_output(text: &str, limit: usize) -> (String, Option<usize>) {
    if text.len() <= limit {
        return (text.to_owned(), None);
    }
    let mut end = limit;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    (text[..end].to_owned(), Some(text.len() - end))
}

fn append_file(path: &Path, text: &str) {
    if text.is_empty() {
        return;
    }
    let _ = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .and_then(|mut file| file.write_all(text.as_bytes()));
}

fn file_tail(path: &Path, limit: usize) -> String {
    if limit == 0 {
        return String::new();
    }
    const UTF8_MARGIN: u64 = 4;
    let mut file = match std::fs::File::open(path) {
        Ok(file) => file,
        Err(_) => return String::new(),
    };
    let Ok(len) = file.seek(SeekFrom::End(0)) else {
        return String::new();
    };
    let want = (limit as u64).saturating_add(UTF8_MARGIN);
    let start = len.saturating_sub(want);
    if file.seek(SeekFrom::Start(start)).is_err() {
        return String::new();
    }
    let mut bytes = Vec::with_capacity((len - start).min(usize::MAX as u64) as usize);
    if file.read_to_end(&mut bytes).is_err() {
        return String::new();
    }
    let mut offset = 0;
    if start > 0 {
        while offset < bytes.len() && (bytes[offset] & 0xC0) == 0x80 {
            offset += 1;
        }
    }
    let text = String::from_utf8_lossy(&bytes[offset..]);
    tail_bytes(&text, limit).to_owned()
}

async fn file_tail_blocking(path: PathBuf, limit: usize) -> String {
    tokio::task::spawn_blocking(move || file_tail(&path, limit))
        .await
        .unwrap_or_default()
}

/// Output after the last occurrence of `marker`.
fn capture_since(retained: &str, marker: &str) -> String {
    match retained.rfind(marker) {
        Some(pos) => retained[pos + marker.len()..].to_owned(),
        None => String::new(),
    }
}

/// The token on the line of the last `marker` once that line is complete:
/// exit digits, pwsh `failed`, or a job pid. A malformed token reads as
/// `unknown`.
fn marker_code(text: &str, marker: &str) -> Option<String> {
    let rest = &text[text.rfind(marker)? + marker.len()..];
    let token = rest[..rest.find('\n')?].trim();
    let valid = !token.is_empty()
        && token.len() <= 12
        && token.chars().all(|ch| ch.is_ascii_alphanumeric());
    Some(if valid { token } else { "unknown" }.to_owned())
}

fn exit_status(code: &str) -> ExecStatus {
    match code {
        "0" => ExecStatus::Completed,
        _ => ExecStatus::Failed,
    }
}

fn exit_line(code: &str) -> String {
    match code {
        "failed" => "[Command failed]".to_owned(),
        "unknown" => "[Command finished with unknown exit code]".to_owned(),
        code => format!("[Command finished with exit code {code}]"),
    }
}

fn ended_result(task_id: &str, output_path: &Path, preview: &str, code: &str) -> ToolResult {
    let status = exit_status(code);
    let label = match status {
        ExecStatus::Completed => "completed",
        ExecStatus::Failed => "failed",
        ExecStatus::Cancelled => "cancelled",
    };
    let mut text = preview.to_owned();
    if !text.is_empty() && !text.ends_with('\n') {
        text.push('\n');
    }
    text.push_str(&exit_line(code));
    let mut result = ToolResult::text(text);
    result.is_error = (status == ExecStatus::Failed).then_some(true);
    result.structured_content = Some(structured(json!({
        "type": "finished",
        "status": label,
        "taskId": task_id,
        "outputPath": output_path.to_string_lossy(),
    })));
    result
}

/// A shell death settles open tasks as failed with a reset note.
fn reset_result(task_id: &str, output_path: &Path, preview: &str) -> ToolResult {
    let mut text = preview.to_owned();
    if !text.is_empty() && !text.ends_with('\n') {
        text.push('\n');
    }
    text.push_str("[Task failed: shell was reset]");
    let mut result = ToolResult::text(text);
    result.is_error = Some(true);
    result.structured_content = Some(structured(json!({
        "type": "finished",
        "status": "failed",
        "taskId": task_id,
        "outputPath": output_path.to_string_lossy(),
    })));
    result
}

/// Removes a completion marker line from a capture.
fn strip_marker(text: &mut String, marker: &str) {
    if let Some(pos) = text.find(marker) {
        let end = text[pos..]
            .find('\n')
            .map_or(text.len(), |offset| pos + offset + 1);
        text.replace_range(pos..end, "");
    }
}

/// Where the pending tail that may still become a marker starts.
fn marker_hold(text: &str) -> usize {
    const PREFIX: &str = "__LACUS_";
    if let Some(pos) = text.rfind(PREFIX)
        && !text[pos..].contains('\n')
    {
        return pos;
    }
    (1..PREFIX.len())
        .rev()
        .find(|len| text.ends_with(&PREFIX[..*len]))
        .map_or(text.len(), |len| text.len() - len)
}

fn regularize_text(text: &str) -> String {
    let sanitized = crate::workspace_tools::exec::sanitize(text);
    crate::workspace_tools::exec::collapse_repeated_lines(&sanitized)
}

/// Incrementally decodes PTY bytes with [`exec::Decoder`] (preserving trailing
/// UTF-8 sequences even when an earlier byte in the chunk was invalid) and
/// buffers incomplete ANSI escape sequences or a trailing `\r` across 4 KiB
/// reads so sanitization never tears escape codes or CRLF pairs.
fn decode_pty_chunk(
    decoder: &mut crate::workspace_tools::exec::Decoder,
    pending_escape: &mut String,
    bytes: &[u8],
) -> String {
    let decoded = decoder.write(bytes);
    if decoded.is_empty() {
        return String::new();
    }
    let mut combined = std::mem::take(pending_escape);
    combined.push_str(&decoded);
    let (ready, tail) = crate::workspace_tools::exec::split_incomplete_escape(&combined);
    if tail.len() > MAX_PENDING_ESCAPE_BYTES {
        return regularize_text(&combined);
    }
    if !tail.is_empty() {
        pending_escape.push_str(tail);
    }
    if ready.is_empty() {
        String::new()
    } else {
        regularize_text(ready)
    }
}

fn flush_pty_decoder(
    decoder: &mut crate::workspace_tools::exec::Decoder,
    pending_escape: &mut String,
) -> String {
    let mut combined = std::mem::take(pending_escape);
    combined.push_str(&decoder.end());
    if combined.is_empty() {
        String::new()
    } else {
        regularize_text(&combined)
    }
}

fn tail_bytes(s: &str, limit: usize) -> &str {
    if s.len() <= limit {
        return s;
    }
    let mut start = s.len() - limit;
    while !s.is_char_boundary(start) {
        start += 1;
    }
    &s[start..]
}

struct MarkerPair {
    first: String,
    second: String,
}

impl MarkerPair {
    fn first(&self) -> &str {
        &self.first
    }
    fn second(&self) -> &str {
        &self.second
    }
    fn full(&self) -> String {
        format!("{}{}", self.first, self.second)
    }
}

fn marker_pair() -> (MarkerPair, MarkerPair) {
    let id = uuid::Uuid::new_v4().to_string().replace('-', "");
    let start = MarkerPair {
        first: format!("__LACUS_START_{}_", &id[..8]),
        second: format!("{}__", &id[8..16]),
    };
    let end = MarkerPair {
        first: format!("__LACUS_END_{}_", &id[16..24]),
        second: format!("{}__", &id[24..32]),
    };
    (start, end)
}

fn posix_escape(command: &str) -> String {
    use std::fmt::Write as _;
    let mut out = String::new();
    for ch in command.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '\'' => out.push_str("\\'"),
            '\r' => out.push_str("\\r"),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            c if c.is_ascii_control() => {
                let _ = write!(out, "\\{:03o}", c as u8);
            }
            other => out.push(other),
        }
    }
    out
}

/// Escapes `value` for inside a POSIX single-quoted string.
fn posix_single_quote(value: &str) -> String {
    value.replace('\'', "'\\''")
}

/// Escapes `value` for inside a PowerShell single-quoted string.
fn pwsh_single_quote(value: &str) -> String {
    value.replace('\'', "''")
}

fn posix_command(command: &str, start: &MarkerPair, end: &MarkerPair) -> String {
    format!(
        "printf '%s%s' '{}' '{}'; eval $'{}'; printf '%s%s%d\\n' '{}' '{}' \"$?\"",
        start.first(),
        start.second(),
        posix_escape(command),
        end.first(),
        end.second(),
    )
}

/// The POSIX background wrapper: the job writes to the output file and its
/// completion marker back to the PTY; the parent reports the job pid. The
/// job leaves the job table at once, so no job-status report reaches a
/// later capture; it keeps its own process group.
fn posix_background(
    command: &str,
    output_path: &Path,
    completion: &MarkerPair,
    pid: &MarkerPair,
) -> String {
    format!(
        "{{ {{ eval $'{}'; }} > '{}' 2>&1; printf '%s%s%d\\n' '{}' '{}' \"$?\"; }} & disown\nprintf '%s%s%d\\n' '{}' '{}' \"$!\"",
        posix_escape(command),
        posix_single_quote(&output_path.to_string_lossy()),
        completion.first(),
        completion.second(),
        pid.first(),
        pid.second(),
    )
}

fn pwsh_command(command: &str, start: &MarkerPair, end: &MarkerPair) -> String {
    let encoded = base64_encode(command);
    format!(
        "$__lacus_before = $LASTEXITCODE; Write-Output ('{}' + '{}'); Invoke-Expression ([Text.Encoding]::UTF8.GetString([Convert]::FromBase64String(\"{encoded}\"))); $__lacus_ok = $?; $__lacus_code = $LASTEXITCODE; $__lacus_exit = $(if ($__lacus_code -ne $__lacus_before) {{ $__lacus_code }} elseif (-not $__lacus_ok) {{ 'failed' }} else {{ 0 }}); Write-Output ('{}' + '{}' + $__lacus_exit)",
        start.first(),
        start.second(),
        end.first(),
        end.second(),
    )
}

/// The pwsh background wrapper: a detached child runs the command, appends
/// its completion marker to the result file, and the parent reports the
/// child pid. Composed piecewise: the nested single-quoted literals double
/// their inner quotes.
fn pwsh_background(
    command: &str,
    shell: &Path,
    output_path: &Path,
    error_path: &Path,
    result_path: &Path,
    completion: &MarkerPair,
    pid: &MarkerPair,
) -> String {
    let encoded = base64_encode(command);
    let mut out = String::new();
    out.push_str("$__lacus_p = Start-Process -FilePath '");
    out.push_str(&pwsh_single_quote(&shell.to_string_lossy()));
    out.push_str("' -WorkingDirectory (Get-Location -PSProvider FileSystem).Path -ArgumentList '-NoProfile','-Command','");
    out.push_str(
        "$__lacus_before = $LASTEXITCODE; Invoke-Expression ([Text.Encoding]::UTF8.GetString([Convert]::FromBase64String(''",
    );
    out.push_str(&encoded);
    out.push_str("''))); $__lacus_ok = $?; $__lacus_code = $LASTEXITCODE; $__lacus_exit = $(if ($__lacus_code -ne $__lacus_before) { $__lacus_code } elseif (-not $__lacus_ok) { ''failed'' } else { 0 }); Add-Content ''");
    out.push_str(&pwsh_single_quote(&pwsh_single_quote(
        &result_path.to_string_lossy(),
    )));
    out.push_str("'' (''");
    out.push_str(completion.first());
    out.push_str("'' + ''");
    out.push_str(completion.second());
    out.push_str("'' + $__lacus_exit)'");
    out.push_str(" -RedirectStandardOutput '");
    out.push_str(&pwsh_single_quote(&output_path.to_string_lossy()));
    out.push_str("' -RedirectStandardError '");
    out.push_str(&pwsh_single_quote(&error_path.to_string_lossy()));
    out.push_str("' -PassThru\nWrite-Output ('");
    out.push_str(pid.first());
    out.push_str("' + '");
    out.push_str(pid.second());
    out.push_str("' + $__lacus_p.Id)");
    out
}

fn base64_encode(data: &str) -> String {
    use base64::Engine;
    base64::engine::general_purpose::STANDARD.encode(data.as_bytes())
}
