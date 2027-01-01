//! Server-owned stdio only; client-local processes require a separate bridge.
use super::{DIAGNOSTIC_BYTES, McpServerError, Result};
use futures_util::{SinkExt, StreamExt};
use rmcp::{
    RoleClient,
    service::{RxJsonRpcMessage, TxJsonRpcMessage},
    transport::{Transport, async_rw::JsonRpcMessageCodec},
};
use std::{
    collections::{BTreeMap, VecDeque},
    process::Stdio,
    sync::{Arc, Mutex as StdMutex},
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, BufReader},
    process::{Child, ChildStdin, ChildStdout, Command},
    sync::Mutex,
};
use tokio_util::{
    codec::{FramedRead, FramedWrite},
    sync::CancellationToken,
};

/// The last lines a server wrote to stderr, bounded so a chatty server cannot
/// grow it without limit. It is shown in server status only, never in a model
/// request.
#[derive(Default)]
struct StderrTail {
    lines: VecDeque<String>,
    bytes: usize,
}
const TAIL_LINES: usize = 20;
const WRITE_TIMEOUT: Duration = Duration::from_secs(10);
impl StderrTail {
    fn push(&mut self, line: &[u8]) {
        let line = String::from_utf8_lossy(line);
        let line = line.trim_end_matches('\r');
        if line.is_empty() {
            return;
        }
        let mut line = line.to_owned();
        if line.len() >= DIAGNOSTIC_BYTES {
            let mut cut = line.len() - (DIAGNOSTIC_BYTES - 1);
            while !line.is_char_boundary(cut) {
                cut += 1;
            }
            line.drain(..cut);
        }
        self.bytes += line.len() + 1;
        self.lines.push_back(line);
        while self.lines.len() > TAIL_LINES || self.bytes > DIAGNOSTIC_BYTES {
            let Some(front) = self.lines.pop_front() else {
                break;
            };
            self.bytes = self.bytes.saturating_sub(front.len() + 1);
        }
    }

    fn render(&self) -> String {
        self.lines.iter().cloned().collect::<Vec<_>>().join("\n")
    }
}

/// Drains stderr for the life of the pipe. It ends when the process closes
/// stderr or exits, so it never keeps the process alive by itself.
async fn drain_stderr(
    stderr: tokio::process::ChildStderr,
    tail: Arc<Mutex<StderrTail>>,
    drained: tokio::sync::oneshot::Sender<()>,
) {
    let mut reader = BufReader::new(stderr);
    let mut chunk = [0u8; 1024];
    let mut partial = Vec::new();
    loop {
        match reader.read(&mut chunk).await {
            Ok(0) | Err(_) => break,
            Ok(read) => {
                partial.extend_from_slice(&chunk[..read]);
                while let Some(end) = partial.iter().position(|byte| *byte == b'\n') {
                    let line: Vec<u8> = partial.drain(..=end).collect();
                    tail.lock().await.push(&line[..line.len() - 1]);
                }
                if partial.len() > DIAGNOSTIC_BYTES {
                    let cut = partial.len() - DIAGNOSTIC_BYTES;
                    partial.drain(..cut);
                }
            }
        }
    }
    if !partial.is_empty() {
        tail.lock().await.push(&partial);
    }
    let _ = drained.send(());
}

#[derive(Clone)]
pub(super) struct Config {
    command: String,
    args: Vec<String>,
    env: BTreeMap<String, String>,
    cwd: Option<String>,
}
impl Config {
    pub fn new(
        command: &str,
        args: &[String],
        env: &BTreeMap<String, String>,
        cwd: &Option<String>,
    ) -> Result<Self> {
        if command.trim().is_empty()
            || command.contains('\0')
            || args.iter().any(|s| s.contains('\0'))
            || env
                .iter()
                .any(|(k, v)| k.is_empty() || k.contains(['=', '\0']) || v.contains('\0'))
            || cwd
                .as_ref()
                .is_some_and(|s| s.is_empty() || s.contains('\0'))
        {
            return Err(McpServerError::Configuration(
                "invalid process configuration",
            ));
        }
        Ok(Self {
            command: command.into(),
            args: args.to_vec(),
            env: env.clone(),
            cwd: cwd.clone(),
        })
    }

    pub fn spawn(&self, failure: Arc<StdMutex<Option<String>>>) -> Result<StdioTransport> {
        let mut command = Command::new(&self.command);
        command
            .args(&self.args)
            .envs(&self.env)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        if let Some(cwd) = &self.cwd {
            command.current_dir(cwd);
        }
        #[cfg(unix)]
        command.process_group(0);
        let mut child = command
            .spawn()
            .map_err(|error| McpServerError::StartFailed(error.to_string()))?;
        #[cfg(unix)]
        let pid = child.id();
        let read = FramedRead::new(
            child.stdout.take().expect("piped stdout"),
            JsonRpcMessageCodec::new_with_max_length(4 * 1024 * 1024),
        );
        let write = FramedWrite::new(
            child.stdin.take().expect("piped stdin"),
            JsonRpcMessageCodec::new(),
        );
        let tail = Arc::new(Mutex::new(StderrTail::default()));
        let stderr = child.stderr.take().expect("piped stderr");
        let drained = tail.clone();
        let (done, drained_done) = tokio::sync::oneshot::channel();
        tokio::spawn(drain_stderr(stderr, drained, done));
        Ok(StdioTransport {
            child,
            #[cfg(unix)]
            pid,
            read,
            write: Arc::new(Mutex::new(Some(write))),
            stopping: CancellationToken::new(),
            failure,
            tail,
            drained: Some(drained_done),
        })
    }
}

type Writer = FramedWrite<ChildStdin, JsonRpcMessageCodec<TxJsonRpcMessage<RoleClient>>>;
enum SendOutcome {
    Stopped,
    Failed,
    TimedOut,
}
pub(super) struct StdioTransport {
    child: Child,
    #[cfg(unix)]
    pid: Option<u32>,
    read: FramedRead<ChildStdout, JsonRpcMessageCodec<RxJsonRpcMessage<RoleClient>>>,
    write: Arc<Mutex<Option<Writer>>>,
    stopping: CancellationToken,
    failure: Arc<StdMutex<Option<String>>>,
    tail: Arc<Mutex<StderrTail>>,
    drained: Option<tokio::sync::oneshot::Receiver<()>>,
}
impl Transport<RoleClient> for StdioTransport {
    type Error = McpServerError;
    fn send(
        &mut self,
        item: TxJsonRpcMessage<RoleClient>,
    ) -> impl Future<Output = Result<()>> + Send + 'static {
        let write = self.write.clone();
        let stopping = self.stopping.clone();
        async move {
            let mut slot = tokio::select! {
                biased;
                _ = stopping.cancelled() => return Err(McpServerError::Closed),
                slot = write.lock() => slot,
            };
            let send = {
                let Some(writer) = slot.as_mut() else {
                    return Err(McpServerError::Closed);
                };
                tokio::select! {
                    biased;
                    _ = stopping.cancelled() => Err(SendOutcome::Stopped),
                    result = tokio::time::timeout(WRITE_TIMEOUT, writer.send(item)) => match result {
                        Ok(result) => result.map_err(|_| SendOutcome::Failed),
                        Err(_) => Err(SendOutcome::TimedOut),
                    },
                }
            };
            match send {
                Ok(()) => Ok(()),
                Err(SendOutcome::Stopped) => Err(McpServerError::Closed),
                Err(SendOutcome::Failed) => Err(McpServerError::RequestFailed),
                Err(SendOutcome::TimedOut) => {
                    *slot = None;
                    stopping.cancel();
                    Err(McpServerError::Timeout {
                        millis: WRITE_TIMEOUT.as_millis() as u64,
                        origin: "the stdio write deadline",
                    })
                }
            }
        }
    }
    async fn receive(&mut self) -> Option<RxJsonRpcMessage<RoleClient>> {
        let next = tokio::select! {
            biased;
            _ = self.stopping.cancelled() => return None,
            next = self.read.next() => next,
        };
        match next {
            Some(Ok(message)) => Some(message),
            other => {
                let is_decode_error = matches!(other, Some(Err(_)));
                let base_status =
                    match tokio::time::timeout(Duration::from_millis(500), self.child.wait()).await
                    {
                        Ok(Ok(status)) => {
                            #[cfg(unix)]
                            let _ = self.pid.take();
                            format!("MCP server exited ({status})")
                        }
                        Ok(Err(_)) => {
                            #[cfg(unix)]
                            let _ = self.pid.take();
                            "MCP server exited; status unavailable".into()
                        }
                        Err(_) => {
                            #[cfg(unix)]
                            kill_process_group(self.pid.take());
                            let _ = self.child.start_kill();
                            "MCP server output closed while it is still running".into()
                        }
                    };
                let status = if is_decode_error {
                    format!("MCP server emitted invalid JSON-RPC on stdout; {base_status}")
                } else {
                    base_status
                };
                if let Some(drained) = self.drained.as_mut() {
                    let _ = tokio::time::timeout(Duration::from_millis(500), drained).await;
                    self.drained = None;
                }
                let tail = self.tail.lock().await.render();
                let message = if tail.is_empty() {
                    status
                } else {
                    let budget = DIAGNOSTIC_BYTES.saturating_sub(status.len() + 1);
                    let start = tail.ceil_char_boundary(tail.len().saturating_sub(budget));
                    format!("{status}\n{}", &tail[start..])
                };
                *self.failure.lock().unwrap() = Some(message);
                None
            }
        }
    }
    async fn close(&mut self) -> Result<()> {
        self.stopping.cancel();
        self.write.lock().await.take();
        match tokio::time::timeout(Duration::from_secs(3), self.child.wait()).await {
            Ok(result) => {
                #[cfg(unix)]
                let _ = self.pid.take();
                result.map_err(|_| McpServerError::Cleanup)?;
            }
            Err(_) => {
                #[cfg(unix)]
                kill_process_group(self.pid.take());
                self.child
                    .kill()
                    .await
                    .map_err(|_| McpServerError::Cleanup)?;
            }
        }
        Ok(())
    }
}

impl Drop for StdioTransport {
    fn drop(&mut self) {
        #[cfg(unix)]
        kill_process_group(self.pid.take());
        let _ = self.child.start_kill();
    }
}

/// Kills the process group led by `pid`, so grandchildren of a wrapper
/// process (`npx`, `uvx`, a shell) cannot outlive the transport.
#[cfg(unix)]
fn kill_process_group(pid: Option<u32>) {
    if let Some(pgid) = pid
        .and_then(|p| libc::pid_t::try_from(p).ok())
        .filter(|&p| p > 0)
    {
        // SAFETY: `kill` with a negative pid signals the process group our
        // child leads; the group is ours and no memory is involved.
        unsafe {
            libc::kill(-pgid, libc::SIGKILL);
        }
    }
}
