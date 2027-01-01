//! The `terminal` tool: the model reads the terminals beside its Session, the
//! operator's shells, the dev servers its preview started and the commands the
//! model started with `terminal_run` ([`super::run`])
//! ([web workspace §4.4](../../../../docs/design/web-workspace.md#44-terminals)).
//! It only reads; the Session part registers `terminal_run` beside it.

use super::{Terminal, Terminals, complete, run, text};
use crate::secret_mask::hide_secrets;
use lacus_agent_capabilities::{
    host::{HostFuture, ToolExecutionContext},
    host_platform::HostPlatform,
    tool_registry::{ToolContribution, ToolHandler, ToolRegistry},
};
use lacus_agent_runtime::{CollaborationRole, Names, SessionConfig, SessionIdentity};
use lacus_agent_types::{JsonObject, ToolCall, ToolDefinition, ToolResult, ToolSource};
use rutis::Ctx;
use rutis::host::{BoxFuture, CtxHost, DynPlugin, Effect, Key, TypeKey};
use serde_json::{Value, json};
use std::{
    borrow::Cow,
    fmt::Write as _,
    sync::{Arc, atomic::Ordering},
    time::Duration,
};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

/// The Session part's name.
pub(super) const PART: &str = "Terminal";
const NAME: &str = "terminal";
const DEFAULT_LINES: usize = 200;
const MAX_LINES: usize = 1000;
/// How long a read waits for new output at most.
const MAX_WAIT_MS: u64 = 25_000;
/// New output is complete once the terminal has printed nothing for this long.
const QUIET: Duration = Duration::from_millis(500);
/// The bytes of output a read returns at most; the last ones are kept.
const TEXT_LIMIT: usize = 20_000;

const DESCRIPTION: &str = "Read the terminals the user has open beside this Session in the Lacus workspace (its Terminal tab), including dev servers the preview started. list names them; read returns one's recent output as plain text, as the terminal shows it. Use it when the user refers to something in a terminal, such as an error they just saw or whether a command they ran passed, or to see what a dev server printed. waitMs first waits for new output, such as a test run or a dev server reacting to an edit. To point the user at a terminal, link it as [its title](#terminal/ID).";
/// How the description ends for a Session with `terminal_run` and for one without.
const RUN_HINT: &str = " It only reads: run a command whose output you need with exec, and start one the user should see and keep, such as a dev server, with terminal_run.";
const EXEC_HINT: &str = " It cannot type into a terminal; run commands with exec.";

fn schema() -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["action"],
        "properties": {
            "action": {
                "type": "string",
                "enum": ["list", "read"],
                "description": "list names the terminals; read returns one's recent output."
            },
            "terminal": {
                "type": "string",
                "description": "For read: the terminal's id or title, as list gives them. By default, the one the user typed in last, else the newest."
            },
            "lines": {
                "type": "integer",
                "minimum": 1,
                "maximum": MAX_LINES,
                "description": "For read: how many of the last lines to return; 200 by default."
            },
            "waitMs": {
                "type": "integer",
                "minimum": 0,
                "maximum": MAX_WAIT_MS,
                "description": "For read: wait up to this long for new output first; the read returns once the terminal pauses."
            }
        }
    })
}

/// The Session's `terminal` tool over the process's terminals, and its
/// `terminal_run` tool but in a member's Session, whose terminals no one sees.
pub(super) struct TerminalSessionPlugin {
    identity: Key<SessionIdentity>,
    config: Key<SessionConfig>,
    tools: Key<ToolRegistry>,
    terminals: Arc<Terminals>,
    platform: Arc<HostPlatform>,
}

impl TerminalSessionPlugin {
    pub(super) fn new(
        names: &Names<'_>,
        terminals: Arc<Terminals>,
        platform: Arc<HostPlatform>,
    ) -> rutis::Result<Self> {
        Ok(Self {
            identity: names.key()?,
            config: names.key()?,
            tools: names.key()?,
            terminals,
            platform,
        })
    }
}

impl DynPlugin for TerminalSessionPlugin {
    fn name(&self) -> &str {
        PART
    }

    fn injects(&self) -> Vec<TypeKey> {
        vec![
            self.identity.erase(),
            self.config.erase(),
            self.tools.erase(),
        ]
    }

    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        Box::pin(async move {
            let identity = ctx.require_at(&self.identity)?;
            let config = ctx.require_at(&self.config)?;
            let tools = ctx.require_at(&self.tools)?;
            let runs = config.collaboration_role != CollaborationRole::Member;
            tools.register(
                ctx,
                ToolContribution {
                    definition: ToolDefinition {
                        name: NAME.into(),
                        description: format!(
                            "{DESCRIPTION}{}",
                            if runs { RUN_HINT } else { EXEC_HINT }
                        ),
                        input_schema: serde_json::from_value(schema()).expect("valid tool schema"),
                        source: ToolSource::Extension,
                        risk: Some("read_filesystem".into()),
                        file_changes: None,
                        metadata: None,
                    },
                    handler: Arc::new(TerminalTool {
                        owner: identity.session_id.clone(),
                        terminals: self.terminals.clone(),
                    }),
                },
            )?;
            if runs {
                tools.register(
                    ctx,
                    run::contribution(
                        identity.session_id.clone(),
                        config.cwd.clone(),
                        self.terminals.clone(),
                        self.platform.clone(),
                    ),
                )?;
            }
            Ok(Effect::Done)
        })
    }
}

struct TerminalTool {
    /// The Session id, which owns the Session's terminals.
    owner: String,
    terminals: Arc<Terminals>,
}

impl ToolHandler for TerminalTool {
    fn is_read_only_hint(&self) -> bool {
        true
    }

    fn execute(
        &self,
        call: ToolCall,
        _context: ToolExecutionContext,
        cancel: CancellationToken,
    ) -> HostFuture<'_, ToolResult> {
        Box::pin(async move {
            Ok(self
                .run(&call.input, &cancel)
                .await
                .unwrap_or_else(ToolResult::error))
        })
    }
}

enum Request {
    List,
    Read {
        terminal: Option<String>,
        lines: usize,
        wait: Duration,
    },
}

impl Request {
    fn parse(input: &JsonObject) -> Result<Self, String> {
        let number = |key: &str, max: u64| -> Result<Option<u64>, String> {
            match input.get(key) {
                None | Some(Value::Null) => Ok(None),
                Some(value) => value
                    .as_u64()
                    .filter(|number| *number <= max)
                    .map(Some)
                    .ok_or_else(|| format!("{key} must be a whole number from 0 to {max}.")),
            }
        };
        match input.get("action").and_then(Value::as_str) {
            Some("list") => Ok(Self::List),
            Some("read") => Ok(Self::Read {
                terminal: match input.get("terminal") {
                    None | Some(Value::Null) => None,
                    Some(Value::String(name)) if !name.trim().is_empty() => {
                        Some(name.trim().to_owned())
                    }
                    Some(_) => return Err("terminal must be a terminal's id or title.".into()),
                },
                lines: match number("lines", MAX_LINES as u64)? {
                    None => DEFAULT_LINES,
                    Some(0) => return Err(format!("lines must be 1 to {MAX_LINES}.")),
                    Some(lines) => lines as usize,
                },
                wait: Duration::from_millis(number("waitMs", MAX_WAIT_MS)?.unwrap_or(0)),
            }),
            _ => Err("action must be list or read.".into()),
        }
    }
}

pub(super) const NONE_OPEN: &str = "No terminal is open beside this Session. The user opens one in the workspace's Terminal tab (Ctrl+`).";

impl TerminalTool {
    async fn run(
        &self,
        input: &JsonObject,
        cancel: &CancellationToken,
    ) -> Result<ToolResult, String> {
        let request = Request::parse(input)?;
        let owned = self.terminals.owned(&self.owner);
        if owned.is_empty() {
            return Ok(ToolResult::text(NONE_OPEN));
        }
        let (terminal, lines, wait) = match request {
            Request::List => return Ok(ToolResult::text(list(&owned))),
            Request::Read {
                terminal,
                lines,
                wait,
            } => (terminal, lines, wait),
        };
        let chosen = pick(&owned, terminal.as_deref())?.clone();
        let waited = if wait.is_zero() {
            None
        } else {
            Some(wait_for_output(&chosen.1, wait, QUIET, cancel).await?)
        };
        Ok(ToolResult::text(
            read_async(owned, chosen, lines, waited).await,
        ))
    }
}

pub(super) type Owned = (String, Arc<Terminal>);

/// The terminal `name` names by id or title, else the one typed in last,
/// else the newest.
pub(super) fn pick<'a>(owned: &'a [Owned], name: Option<&str>) -> Result<&'a Owned, String> {
    let Some(name) = name else {
        return Ok(typed_last(owned).unwrap_or_else(|| owned.last().expect("a terminal is open")));
    };
    if let Some(found) = owned.iter().find(|(id, _)| id == name) {
        return Ok(found);
    }
    let titled: Vec<_> = owned
        .iter()
        .filter(|(_, terminal)| terminal.title == name)
        .collect();
    let titled = if titled.is_empty() {
        owned
            .iter()
            .filter(|(_, terminal)| terminal.title.eq_ignore_ascii_case(name))
            .collect()
    } else {
        titled
    };
    match titled.as_slice() {
        [found] => Ok(found),
        [] => Err(format!(
            "No terminal of this Session has the id or title {name}.\n\n{}",
            list(owned)
        )),
        _ => Err(format!(
            "Several terminals are titled {name}; name one by its id.\n\n{}",
            list(owned)
        )),
    }
}

/// Whether a terminal still runs, as a read and a list say it.
pub(super) fn status(terminal: &Terminal) -> String {
    match terminal.output.lock().unwrap().exit {
        None => "running".into(),
        Some(Some(code)) => format!("exited with code {code}"),
        Some(None) => "exited".into(),
    }
}

/// `title (id …), command `…`, in cwd`, with secrets hidden as in the output:
/// a command line can hold a token.
pub(super) fn describe(id: &str, terminal: &Terminal) -> String {
    let mut described = format!("{} (id {id})", hide_secrets(&terminal.title));
    if let Some(command) = &terminal.command {
        let words: Vec<_> = command.iter().map(|word| shell_word(word)).collect();
        let _ = write!(described, ", command `{}`,", hide_secrets(&words.join(" ")));
    }
    let _ = write!(described, " in {}", hide_secrets(&terminal.cwd));
    described
}

/// `word` as a POSIX shell reads it back: bare when nothing in it needs quoting.
fn shell_word(word: &str) -> Cow<'_, str> {
    if !word.is_empty()
        && word
            .chars()
            .all(|c| c.is_alphanumeric() || "-_./:=,+@%^".contains(c))
    {
        Cow::Borrowed(word)
    } else {
        Cow::Owned(format!("'{}'", word.replace('\'', r"'\''")))
    }
}

/// The terminal the operator typed in last, if any.
fn typed_last(owned: &[Owned]) -> Option<&Owned> {
    owned
        .iter()
        .filter(|(_, terminal)| terminal.typed.load(Ordering::Relaxed) > 0)
        .max_by_key(|(_, terminal)| terminal.typed.load(Ordering::Relaxed))
}

fn list(owned: &[Owned]) -> String {
    let last = typed_last(owned).map(|(id, _)| id.as_str());
    let mut listed = format!(
        "{} beside this Session, oldest first:",
        if owned.len() == 1 {
            "1 terminal is open".to_owned()
        } else {
            format!("{} terminals are open", owned.len())
        }
    );
    for (id, terminal) in owned {
        let _ = write!(
            listed,
            "\n- {}: {}",
            describe(id, terminal),
            status(terminal)
        );
        if last == Some(id.as_str()) {
            listed.push_str("; the user typed in it last");
        }
    }
    listed
}

/// Waits up to `wait` for output after now, then until the terminal has
/// printed nothing for `quiet`; whether new output came.
pub(super) async fn wait_for_output(
    terminal: &Terminal,
    wait: Duration,
    quiet: Duration,
    cancel: &CancellationToken,
) -> Result<bool, String> {
    let deadline = Instant::now() + wait.min(Duration::from_millis(MAX_WAIT_MS));
    let mut changes = terminal.changed.subscribe();
    let from = terminal.output.lock().unwrap().end();
    let mut seen = from;
    let mut last_output: Option<Instant> = None;
    loop {
        let (end, exited) = {
            let output = terminal.output.lock().unwrap();
            (output.end(), output.exit.is_some())
        };
        if end != seen {
            seen = end;
            last_output = Some(Instant::now());
        }
        let now = Instant::now();
        let wake = match last_output {
            Some(at) => (at + quiet).min(deadline),
            None => deadline,
        };
        if exited || now >= wake {
            return Ok(seen != from);
        }
        tokio::select! {
            changed = changes.changed() => {
                if changed.is_err() {
                    return Ok(seen != from);
                }
            }
            () = tokio::time::sleep_until(wake) => {}
            () = cancel.cancelled() => return Err("Call cancelled.".into()),
        }
    }
}

pub(super) async fn read_async(
    owned: Vec<Owned>,
    target: Owned,
    lines: usize,
    waited: Option<bool>,
) -> String {
    tokio::task::spawn_blocking(move || read(&owned, &target, lines, waited))
        .await
        .unwrap_or_else(|_| "Terminal output could not be rendered.".to_owned())
}

pub(super) fn read(
    owned: &[Owned],
    (id, terminal): &Owned,
    lines: usize,
    waited: Option<bool>,
) -> String {
    let (rendered_lines, full_screen, dropped) = {
        let (start, end, resize_version, maybe_render) = {
            let output = terminal.output.lock().unwrap();
            let end_len = if output.ended {
                output.data.len()
            } else {
                complete(&output.data)
            };
            let end_offset = output.start + end_len as u64;
            let resize_version = output.resize_version;
            let cached = terminal
                .render_cache
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .as_ref()
                .filter(|(s, e, rv, _, _)| {
                    *s == output.start && *e == end_offset && *rv == resize_version
                })
                .map(|(_, _, _, lines, full_screen)| (lines.clone(), *full_screen));
            if let Some(cached) = cached {
                (output.start, end_offset, resize_version, Ok(cached))
            } else {
                let sizes: Vec<_> = output
                    .sizes
                    .iter()
                    .map(|(offset, size)| ((offset.saturating_sub(output.start)) as usize, *size))
                    .collect();
                (
                    output.start,
                    end_offset,
                    resize_version,
                    Err((output.data[..end_len].to_vec(), sizes)),
                )
            }
        };
        let (rendered_lines, full_screen) = match maybe_render {
            Ok(cached) => cached,
            Err((bytes, sizes)) => {
                let mut rendered = text::render(&bytes, &sizes);
                if rendered.lines.len() > MAX_LINES {
                    let drop_count = rendered.lines.len() - MAX_LINES;
                    rendered.lines.drain(..drop_count);
                }
                let lines = Arc::new(rendered.lines);
                let full_screen = rendered.full_screen;
                let current_version = terminal.output.lock().unwrap().resize_version;
                if current_version == resize_version {
                    *terminal
                        .render_cache
                        .lock()
                        .unwrap_or_else(|e| e.into_inner()) =
                        Some((start, end, resize_version, lines.clone(), full_screen));
                }
                (lines, full_screen)
            }
        };
        (rendered_lines, full_screen, start > 0)
    };
    let total = rendered_lines.len();
    let shown = &rendered_lines[total.saturating_sub(lines)..];
    let mut body = hide_secrets(&shown.join("\n"));
    body = collapse_repeated_lines(&body);
    let mut cut = false;
    if body.len() > TEXT_LIMIT {
        let mut start = body.len() - TEXT_LIMIT;
        while !body.is_char_boundary(start) {
            start += 1;
        }
        let tail = &body[start..];
        let tail = tail.find('\n').map_or(tail, |line| &tail[line + 1..]);
        body = tail.to_owned();
        cut = true;
    }
    let mut report = format!("Terminal {}, {}", describe(id, terminal), status(terminal));
    if body.is_empty() {
        report.push_str(", has printed nothing yet.");
    } else {
        let count = body.lines().count();
        let _ = write!(
            report,
            ". {}:\n\n{body}",
            if count == 1 {
                "Its last line".to_owned()
            } else {
                format!("Its last {count} lines")
            }
        );
    }
    let mut notes = Vec::new();
    if waited == Some(false) {
        notes.push("It printed nothing new while the read waited.".to_owned());
    }
    if full_screen {
        notes.push(
            "A full-screen program, such as an editor or a pager, is open in it; what it shows is left out."
                .to_owned(),
        );
    }
    if cut {
        notes.push(format!(
            "Only its last {TEXT_LIMIT} bytes are shown; ask for fewer lines to see whole ones."
        ));
    } else if dropped && shown.len() == total {
        notes.push("Its earlier output is no longer kept.".to_owned());
    }
    let others: Vec<_> = owned
        .iter()
        .filter(|(other, _)| other != id)
        .map(|(_, other)| format!("{} ({})", hide_secrets(&other.title), status(other)))
        .collect();
    if !others.is_empty() {
        notes.push(format!(
            "Other terminals: {}; list gives their ids.",
            others.join(", ")
        ));
    }
    if !notes.is_empty() {
        report.push_str("\n\n");
        report.push_str(&notes.join("\n"));
    }
    report
}

/// Collapses runs of four or more identical consecutive non-empty lines to the
/// first two lines followed by `... (repeated N more times)`.
fn collapse_repeated_lines(text: &str) -> String {
    if text.is_empty() {
        return String::new();
    }
    let trailing_newline = text.ends_with('\n');
    let mut lines: Vec<&str> = text.split('\n').collect();
    if trailing_newline {
        lines.pop();
    }
    let mut output: Vec<String> = Vec::with_capacity(lines.len());
    let mut index = 0;
    while index < lines.len() {
        let line = lines[index];
        let mut end = index + 1;
        if !line.is_empty() {
            while end < lines.len() && lines[end] == line {
                end += 1;
            }
        }
        let count = end - index;
        if count >= 4 {
            output.push(line.to_owned());
            output.push(line.to_owned());
            output.push(format!("... (repeated {} more times)", count - 2));
        } else {
            output.extend((0..count).map(|_| line.to_owned()));
        }
        index = end;
    }
    let mut collapsed = output.join("\n");
    if trailing_newline {
        collapsed.push('\n');
    }
    collapsed
}
