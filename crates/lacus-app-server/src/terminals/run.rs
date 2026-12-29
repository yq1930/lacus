//! The `terminal_run` tool: the model starts a command in a new terminal
//! beside its Session, where the user watches it and can type in it, and
//! stops or closes the Session's terminals
//! ([web workspace §4.4](../../../../docs/design/web-workspace.md#the-terminal_run-tool)).
//! The command runs as the operator's own shells do, outside any sandbox, so
//! the tool declares the `execute_process` risk and Permission asks for it
//! as for `exec`.

use super::{MAX_TITLE, OpenRequest, Terminal, Terminals, tool};
use crate::secret_mask::hide_secrets;
use lacus_agent_capabilities::{
    host::{HostFuture, ToolExecutionContext},
    host_platform::{HostPlatform, Os},
    tool_registry::{ToolContribution, ToolHandler},
};
use lacus_agent_types::{JsonObject, ToolCall, ToolDefinition, ToolEffect, ToolResult, ToolSource};
use serde_json::{Value, json};
use std::{
    path::{Component, Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use tokio::sync::mpsc::error::TrySendError;
use tokio_util::sync::CancellationToken;

pub(super) const NAME: &str = "terminal_run";
/// The size a terminal starts at, the one the workspace opens its own
/// terminals at; the Terminal tab fits it to its pane.
const COLS: u16 = 80;
const ROWS: u16 = 24;
/// How long a run waits for the shell to start before it types the command,
/// and the pause that ends the shell's startup output.
const PROMPT_WAIT: Duration = Duration::from_secs(5);
const PROMPT_QUIET: Duration = Duration::from_millis(300);
/// How long a run and a stop wait for output by default, at most, and the
/// pause that ends it.
const RUN_WAIT_MS: u64 = 5_000;
const STOP_WAIT_MS: u64 = 1_000;
const MAX_WAIT_MS: u64 = 25_000;
const RUN_QUIET: Duration = Duration::from_millis(1_500);
const STOP_QUIET: Duration = Duration::from_millis(500);
/// The lines of output a run and a stop return.
const LINES: usize = 100;
/// A command typed into the shell at most, and the characters of it that a
/// default title keeps.
const MAX_COMMAND: usize = 4_000;
const TITLE_CHARS: usize = 40;
/// Ctrl+C, as the operator presses it in the terminal.
const INTERRUPT: &[u8] = b"\x03";

const DESCRIPTION: &str = "Run a command in a new terminal beside this Session, in the Terminal tab of the user's Lacus workspace, which shows it: a program that keeps running and that the user should see or use, such as a dev server, a watcher, or a REPL. The terminal is an interactive login shell on the user's computer, outside any sandbox; the command is typed into it, and it stays open after the command ends, so the user can read it and type in it. run returns the first output; read later output with the terminal tool, which names the terminal by the id run returns. stop presses Ctrl+C in a terminal; close ends a terminal and whatever runs in it. Run a command whose output you need, such as a build or tests, with exec instead. To point the user at a terminal, link it as [its title](#terminal/ID).";

fn schema() -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["action"],
        "properties": {
            "action": {
                "type": "string",
                "enum": ["run", "stop", "close"],
                "description": "run starts command in a new terminal; stop presses Ctrl+C in terminal; close ends terminal."
            },
            "command": {
                "type": "string",
                "description": "For run: the shell command, one line; join several with && or ;."
            },
            "cwd": {
                "type": "string",
                "description": "For run: the directory it starts in; the Session's directory by default."
            },
            "title": {
                "type": "string",
                "maxLength": MAX_TITLE,
                "description": "For run: the terminal's title, as the user sees it, such as Dev server; the command by default."
            },
            "terminal": {
                "type": "string",
                "description": "For stop and close: the terminal's id or title, as run and the terminal tool give them."
            },
            "waitMs": {
                "type": "integer",
                "minimum": 0,
                "maximum": MAX_WAIT_MS,
                "description": "For run and stop: wait up to this long for output before returning; it returns once the terminal pauses. 5000 for run and 1000 for stop by default."
            }
        }
    })
}

/// The `terminal_run` tool of the Session `owner`, which starts its terminals
/// in `cwd` by default.
pub(super) fn contribution(
    owner: String,
    cwd: String,
    terminals: Arc<Terminals>,
    platform: Arc<HostPlatform>,
) -> ToolContribution {
    ToolContribution {
        definition: ToolDefinition {
            name: NAME.into(),
            description: DESCRIPTION.into(),
            input_schema: serde_json::from_value(schema()).expect("valid tool schema"),
            source: ToolSource::Extension,
            risk: Some("execute_process".into()),
            file_changes: None,
            metadata: None,
        },
        handler: Arc::new(RunTool {
            owner,
            cwd,
            terminals,
            platform,
        }),
    }
}

struct RunTool {
    /// The Session id, which owns the Session's terminals.
    owner: String,
    /// The Session's directory.
    cwd: String,
    terminals: Arc<Terminals>,
    platform: Arc<HostPlatform>,
}

impl ToolHandler for RunTool {
    fn execute(
        &self,
        call: ToolCall,
        _context: ToolExecutionContext,
        cancel: CancellationToken,
    ) -> HostFuture<'_, ToolResult> {
        Box::pin(async move {
            Ok(self
                .handle(&call.input, &cancel)
                .await
                .unwrap_or_else(ToolResult::error))
        })
    }
}

#[derive(Debug, PartialEq)]
enum Request {
    Run {
        command: String,
        cwd: Option<String>,
        title: Option<String>,
        wait: Duration,
    },
    Stop {
        terminal: String,
        wait: Duration,
    },
    Close {
        terminal: String,
    },
}

impl Request {
    fn parse(input: &JsonObject) -> Result<Self, String> {
        let text = |key: &str| -> Result<Option<String>, String> {
            match input.get(key) {
                None | Some(Value::Null) => Ok(None),
                Some(Value::String(value)) if !value.trim().is_empty() => {
                    Ok(Some(value.trim().to_owned()))
                }
                Some(_) => Err(format!("{key} must be a non-empty string.")),
            }
        };
        let wait = |default: u64| -> Result<Duration, String> {
            match input.get("waitMs") {
                None | Some(Value::Null) => Ok(Duration::from_millis(default)),
                Some(value) => value
                    .as_u64()
                    .filter(|wait| *wait <= MAX_WAIT_MS)
                    .map(Duration::from_millis)
                    .ok_or_else(|| {
                        format!("waitMs must be a whole number from 0 to {MAX_WAIT_MS}.")
                    }),
            }
        };
        let terminal = || {
            text("terminal")?.ok_or_else(|| {
                "terminal must name the terminal by its id or title; the terminal tool lists them."
                    .to_owned()
            })
        };
        match input.get("action").and_then(Value::as_str) {
            Some("run") => {
                let command = text("command")?.ok_or("run needs a command.")?;
                if command.chars().any(|c| c.is_control() && c != '\t') {
                    return Err(
                        "command must be one line; join several commands with && or ;.".into(),
                    );
                }
                if command.chars().count() > MAX_COMMAND {
                    return Err(format!(
                        "command is longer than {MAX_COMMAND} characters; put it in a script and run that."
                    ));
                }
                let title = text("title")?;
                if title.as_ref().is_some_and(|title| {
                    title.chars().count() > MAX_TITLE || title.chars().any(char::is_control)
                }) {
                    return Err(format!(
                        "title must be one line of at most {MAX_TITLE} characters."
                    ));
                }
                Ok(Self::Run {
                    command,
                    cwd: text("cwd")?,
                    title,
                    wait: wait(RUN_WAIT_MS)?,
                })
            }
            Some("stop") => Ok(Self::Stop {
                terminal: terminal()?,
                wait: wait(STOP_WAIT_MS)?,
            }),
            Some("close") => Ok(Self::Close {
                terminal: terminal()?,
            }),
            _ => Err("action must be run, stop or close.".into()),
        }
    }
}

impl RunTool {
    async fn handle(
        &self,
        input: &JsonObject,
        cancel: &CancellationToken,
    ) -> Result<ToolResult, String> {
        match Request::parse(input)? {
            Request::Run {
                command,
                cwd,
                title,
                wait,
            } => self.run(command, cwd, title, wait, cancel).await,
            Request::Stop { terminal, wait } => self.stop(&terminal, wait, cancel).await,
            Request::Close { terminal } => self.close(&terminal).await,
        }
    }

    async fn run(
        &self,
        command: String,
        cwd: Option<String>,
        title: Option<String>,
        wait: Duration,
        cancel: &CancellationToken,
    ) -> Result<ToolResult, String> {
        let directory = resolve(cwd.as_deref(), &self.cwd, &self.platform);
        if !tokio::fs::metadata(&directory)
            .await
            .is_ok_and(|meta| meta.is_dir())
        {
            return Err(format!(
                "cwd {} is not an existing directory.",
                directory.display()
            ));
        }
        let title = title.unwrap_or_else(|| clip(&command, TITLE_CHARS));
        let (id, terminal) = self
            .terminals
            .start(
                &self.platform,
                OpenRequest {
                    owner: self.owner.clone(),
                    cwd: directory.to_string_lossy().into_owned(),
                    cols: COLS,
                    rows: ROWS,
                    command: None,
                    title: Some(title.clone()),
                },
            )
            .await
            .map_err(|error| format!("The terminal could not be opened: {}", error.message))?;
        // Typed before the shell reads it, the command would still reach it,
        // but the terminal would echo it twice. A call cancelled before the
        // command is typed leaves no idle shell behind.
        if let Err(error) =
            tool::wait_for_output(&terminal, PROMPT_WAIT, PROMPT_QUIET, cancel).await
        {
            let _ = self.terminals.close(&id).await;
            return Err(error);
        }
        let mut line = command.clone().into_bytes();
        line.push(b'\r');
        let sent = if exited(&terminal) {
            false
        } else {
            tokio::select! {
                biased;
                () = cancel.cancelled() => {
                    let _ = self.terminals.close(&id).await;
                    return Err("The terminal command was cancelled before it could be typed.".into());
                }
                result = terminal.input.send(line) => result.is_ok(),
            }
        };
        if !sent || exited(&terminal) {
            let owned = self.terminals.owned(&self.owner);
            let output = tool::read_async(owned, (id, terminal), LINES, None).await;
            return Ok(ToolResult::error(format!(
                "The terminal's shell ended before the command could run, so it did not run.\n\n{output}"
            )));
        }
        // The command runs on once typed: a cancelled wait still reports it.
        if !wait.is_zero() {
            let _ = tool::wait_for_output(&terminal, wait, RUN_QUIET, cancel).await;
        }
        let owned = self.terminals.owned(&self.owner);
        let shown = hide_secrets(&title);
        let output = tool::read_async(owned, (id.clone(), terminal.clone()), LINES, None).await;
        let report = format!(
            "Started the command in a new terminal, linked as [{shown}](#terminal/{id}). It runs on the user's computer outside any sandbox, and the terminal stays open in the workspace's Terminal tab, which shows it. Read its later output with the terminal tool; stop it with this tool's stop action, and close the terminal with its close action once it is no longer needed.\n\n{output}"
        );
        let mut result = ToolResult::text(report);
        result.structured_content = Some(object(json!({
            "action": "run",
            "terminalId": id,
            "title": shown,
            "cwd": hide_secrets(&terminal.cwd),
        })));
        result.effects = Some(vec![ToolEffect::CommandRun {
            command,
            exit_code: None,
            signal: None,
        }]);
        Ok(result)
    }

    async fn stop(
        &self,
        name: &str,
        wait: Duration,
        cancel: &CancellationToken,
    ) -> Result<ToolResult, String> {
        let owned = self.terminals.owned(&self.owner);
        if owned.is_empty() {
            return Err(tool::NONE_OPEN.into());
        }
        let chosen = tool::pick(&owned, Some(name))?.clone();
        let (id, terminal) = &chosen;
        if exited(terminal) {
            let output = tool::read_async(owned, chosen.clone(), LINES, None).await;
            return Ok(ToolResult::text(format!(
                "Nothing to stop: the terminal has exited.\n\n{output}"
            )));
        }
        if cancel.is_cancelled() {
            return Err("The stop was cancelled.".into());
        }
        terminal
            .input
            .try_send(INTERRUPT.to_vec())
            .map_err(|error| match error {
                TrySendError::Full(_) => {
                    "The terminal input buffer is full; the terminal could not be stopped."
                        .to_owned()
                }
                TrySendError::Closed(_) => "The terminal no longer takes input.".to_owned(),
            })?;
        if !wait.is_zero() {
            let _ = tool::wait_for_output(terminal, wait, STOP_QUIET, cancel).await;
        }
        let owned = self.terminals.owned(&self.owner);
        let output = tool::read_async(owned, chosen.clone(), LINES, None).await;
        let mut result = ToolResult::text(format!(
            "Pressed Ctrl+C in the terminal, which stops most programs. If its output shows the program still running, close the terminal to end it.\n\n{output}"
        ));
        result.structured_content = Some(object(json!({
            "action": "stop",
            "terminalId": id,
            "title": hide_secrets(&terminal.title),
        })));
        Ok(result)
    }

    async fn close(&self, name: &str) -> Result<ToolResult, String> {
        let owned = self.terminals.owned(&self.owner);
        if owned.is_empty() {
            return Err(tool::NONE_OPEN.into());
        }
        let (id, terminal) = tool::pick(&owned, Some(name))?.clone();
        let described = tool::describe(&id, &terminal);
        self.terminals
            .close(&id)
            .await
            .map_err(|error| format!("The terminal could not be closed: {}", error.message))?;
        let mut result = ToolResult::text(format!(
            "Closed the terminal {described}; whatever ran in it has ended, and the Terminal tab no longer lists it."
        ));
        result.structured_content = Some(object(json!({
            "action": "close",
            "terminalId": id,
            "title": hide_secrets(&terminal.title),
        })));
        Ok(result)
    }
}

fn exited(terminal: &Terminal) -> bool {
    terminal.output.lock().unwrap().exit.is_some()
}

/// The directory `value` names from the Session's `cwd`, as `exec` resolves
/// one: `~` is the home directory, and `.` and `..` are settled.
fn resolve(value: Option<&str>, cwd: &str, platform: &HostPlatform) -> PathBuf {
    let base = if cwd.is_empty() {
        platform.home.clone()
    } else {
        PathBuf::from(cwd)
    };
    let Some(value) = value else {
        return base;
    };
    let expanded = if value == "~" {
        platform.home.clone()
    } else if let Some(rest) = value.strip_prefix("~/").or_else(|| {
        value
            .strip_prefix("~\\")
            .filter(|_| platform.os == Os::Windows)
    }) {
        platform.home.join(rest)
    } else {
        PathBuf::from(value)
    };
    normalize(&base.join(expanded))
}

fn normalize(path: &Path) -> PathBuf {
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                normalized.pop();
            }
            other => normalized.push(other),
        }
    }
    normalized
}

/// `text` cut to `limit` characters, with an ellipsis when cut.
fn clip(text: &str, limit: usize) -> String {
    if text.chars().count() <= limit {
        return text.to_owned();
    }
    let kept: String = text.chars().take(limit - 1).collect();
    format!("{}…", kept.trim_end())
}

fn object(value: Value) -> JsonObject {
    let Value::Object(map) = value else {
        unreachable!("an object literal")
    };
    map
}
