//! The `exec` tool, copied from TS `packages/agent/src/tool/builtin/exec/`
//! (`tool.ts`, `process.ts`, `shell.ts`, `validate.ts`, `output.ts`). Only the
//! differences in `docs/architecture/rust-agent/plugins/WorkspaceTools.md` apply:
//! processes start through `HostPlatform::spawn`, and a command that moves to
//! the background is handed to this branch's `BackgroundExec`.
use super::{
    WorkspaceTools,
    background::{BackgroundExec, StartError, StartRequest},
};
use crate::{
    host::{HostError, ToolExecutionContext},
    host_platform::{
        EXEC_SHELL_CONFIG_INVALID, EXEC_SHELL_UNAVAILABLE, HostPlatform, ISOLATION_SUMMARY,
        Isolation, Os, ProcessTree, ShellEdition, ShellKind, TemporaryDirectory,
    },
    tool_registry::definition,
};
use lacus_agent_runtime::Branch;
use lacus_agent_types::*;
use rutis::host::CtxHost;
use serde_json::{Value, json};
use std::{
    io,
    path::{Component, Path, PathBuf},
    process::ExitStatus,
    sync::Arc,
    time::Duration,
};
use tokio::{io::AsyncReadExt, sync::Mutex, task::JoinHandle, time::Instant};
use tokio_util::sync::CancellationToken;

/// Default foreground wait before a command moves to the background.
const DEFAULT_WAIT_TIME: Duration = Duration::from_millis(30_000);
const DEFAULT_EXEC_TIMEOUT_MS: u64 = 300_000;
const MIN_EXEC_TIMEOUT_MS: u64 = 1_000;
const MAX_EXEC_TIMEOUT_MS: u64 = 3_600_000;
/// Foreground output stays inline until this UTF-16 length is exceeded.
const INLINE_OUTPUT_CHAR_LIMIT: usize = 20_000;
/// Minimum new raw output between in-memory cleanups of inline output.
const INLINE_CLEANUP_INTERVAL: u64 = 4096;
const OUTPUT_PREVIEW_MAX_LINES: usize = 2_000;
const OUTPUT_PREVIEW_MAX_BYTES: usize = 50 * 1024;
const PREVIEW_BUFFER_HEADROOM_BYTES: usize = OUTPUT_PREVIEW_MAX_BYTES * 2;
/// Raw output kept from the beginning for the offload preview.
const OFFLOAD_HEAD_BYTES: usize = 3 * 1024;
/// Maximum UTF-8 bytes of the head-and-tail preview after output is offloaded.
const OFFLOAD_PREVIEW_MAX_BYTES: usize = 8 * 1024;
/// Maximum bytes written to one exec output file.
const OUTPUT_FILE_BYTE_LIMIT: u64 = 64 * 1024 * 1024;
/// Pipe reading continues this long after the root process exits.
pub const EXIT_STDIO_GRACE: Duration = Duration::from_millis(100);
const DESCRIPTION_CHARS: usize = 200;

pub fn definition_for(platform: &HostPlatform) -> ToolDefinition {
    let mut env_line = format!(
        "Environment: {}/{}",
        platform.os.node_platform(),
        platform.arch
    );
    if let Some(isolation) = ISOLATION_SUMMARY {
        env_line = format!("{env_line}\n{isolation}");
    }
    let mut definition = definition(
        "exec",
        &format!(
            "{env_line}\n\nExecute a command using the shell shown in the environment context. stdout and stderr are merged. Long-running commands automatically move to background.\n\n- Use read, write, and edit for known-path text file operations. Read an existing file before editing it, and derive edit replacements from the latest read result.\n- Do not use shell commands, Python, or sed for ordinary text editing when a dedicated file tool can perform the operation. Use exec for project scripts, data processing, and commands that require shell semantics.\n- Use glob to find files, grep to search their contents and read to view them, instead of find, ls, rg, grep, cat, head, tail, or sed. When a search does need the shell, scope it to the target area and avoid scanning /, home, node_modules, .git, dist, build, target, and cache directories.\n- Set timeoutMs when a command has an expected upper bound. Use a narrow timeout for searches and one-shot checks; use the default only when the command duration is uncertain.\n- Set runInBackground for tasks that don't need immediate results. For intentional long-running background processes such as dev servers, set runInBackground: true and timeoutMs: -1.\n- Use wait tool to wait a result. Do not run sleep to wait a result."
        ),
        json!({
            "type": "object",
            "properties": {
                "command": {"type": "string", "description": "Shell command to execute."},
                "cwd": {"type": "string", "description": "Working directory. Defaults to session cwd."},
                "runInBackground": {
                    "type": "boolean",
                    "description": "Run in background. Completion notification will be sent automatically."
                },
                "timeoutMs": {
                    "type": "number",
                    "description": "Optional timeout in milliseconds. Estimate how long this command should be allowed to run. If omitted, the command times out after 300000 ms. Negative values disable the total timeout only when runInBackground is true; foreground negative values use the default timeout."
                },
            },
            "required": ["command"]
        }),
    );
    definition.risk = Some("execute_process".into());
    definition
}

pub(super) fn stop_definition() -> ToolDefinition {
    let mut tool = definition(
        "exec_stop",
        "Stop a detached exec command on this branch by the Task ID exec returned. Waits for process cleanup and returns its terminal {task_id, status, result} as JSON. An already-ended command keeps its existing result. Only status cancelled confirms cancellation; a failed status must not be treated as stopped. Collaboration agentId/sessionId values are not exec task IDs.",
        json!({"type":"object","required":["taskId"],"additionalProperties":false,"properties":{"taskId":{"type":"string","minLength":1,"description":"Task ID copied exactly from the detached exec result."}}}),
    );
    tool.risk = Some("session".into());
    tool
}

pub(super) async fn stop(
    branch: &Branch,
    call: &ToolCall,
    cancel: &CancellationToken,
) -> Result<ToolResult, HostError> {
    #[derive(serde::Deserialize)]
    #[serde(rename_all = "camelCase", deny_unknown_fields)]
    struct Input {
        task_id: String,
    }
    let input: Input = match serde_json::from_value(Value::Object(call.input.clone())) {
        Ok(input) => input,
        Err(error) => {
            return Ok(failed(
                format!("exec_stop requires the taskId returned by exec: {error}"),
                "exec_invalid_request",
            ));
        }
    };
    if input.task_id.is_empty() {
        return Ok(failed(
            "exec_stop taskId must not be empty.",
            "exec_invalid_request",
        ));
    }
    crate::context_policy::check_cancel(cancel)?;
    let owner = branch
        .service::<BackgroundExec>()
        .map_err(super::host_error)?;
    match owner.stop_cancelled(&input.task_id, cancel).await {
        Ok(ended) => Ok(ToolResult {
            is_error: (ended.status == ExecStatus::Failed).then_some(true),
            ..ToolResult::text(
                serde_json::to_string(&ended).expect("exec terminal contains JSON data"),
            )
        }),
        Err(super::background::TaskError::Unknown) => Ok(failed(
            "Command is not a task of this branch. Use the Task ID returned by exec on this branch; use agent for Collaboration members. No command was stopped.",
            "exec_task_unknown",
        )),
        Err(super::background::TaskError::Cancelled) => {
            Err(HostError::Cancelled("Tool execution cancelled.".into()))
        }
        Err(super::background::TaskError::Closed) => Err(HostError::Cancelled(
            lacus_agent_runtime::CAPABILITY_RELOADING.into(),
        )),
    }
}

/// The process tree could not be confirmed gone; dropping it kills what is
/// left, but the caller must not take the command as stopped. Like the
/// background result, it keeps the output captured so far, including the
/// reference to an output file already written.
fn terminate_failed(error: &io::Error, settled: &Settled) -> ToolResult {
    let mut structured = object(json!({
        "code": "exec_terminate_failed",
        "outputBytes": settled.output_bytes,
        "outputTruncated": settled.truncated,
    }));
    if let Some(path) = &settled.output_path {
        structured.insert("outputPath".into(), path.clone().into());
    }
    let note = format!("Command could not be terminated: {error}");
    ToolResult {
        structured_content: Some(structured),
        ..ToolResult::error(settled_content(settled, Some(&note)))
    }
}

fn failed(message: impl Into<String>, code: &str) -> ToolResult {
    ToolResult {
        structured_content: Some(object(json!({ "code": code }))),
        ..ToolResult::error(message)
    }
}

/// Declares the command a started call ran (session boundary A.6): the exit
/// status the result observed, or none.
fn ran(mut result: ToolResult, command: &str, exit: Option<ExitStatus>) -> ToolResult {
    result.effects = Some(vec![ToolEffect::CommandRun {
        command: command.to_owned(),
        exit_code: exit.and_then(|status| status.code()),
        signal: exit.and_then(signal_name),
    }]);
    result
}

/// A call cancelled after its command started: the command ran and the tool
/// stopped it, so the caller declares it with no exit status (session
/// boundary A.6).
fn cancelled_result() -> ToolResult {
    ToolResult::error("Tool execution cancelled.")
}

fn object(value: Value) -> JsonObject {
    let Value::Object(map) = value else {
        unreachable!("literal object")
    };
    map
}

struct Input {
    command: String,
    cwd: Option<String>,
    run_in_background: bool,
    timeout_ms: u64,
    disable_timeout: bool,
}

/// Validation of the model's input, the external boundary (TS `validate.ts`).
/// Errors are the message and code of the failed result.
fn parse(input: &JsonObject) -> Result<Input, (String, &'static str)> {
    let removed: Vec<&str> = ["action", "processId", "yieldTimeMs", "sandbox"]
        .into_iter()
        .filter(|field| input.contains_key(*field))
        .collect();
    if !removed.is_empty() {
        return Err((
            format!(
                "exec accepts command, cwd, runInBackground and timeoutMs; a negative timeoutMs disables the background timeout. Remove {}.",
                removed.join(", ")
            ),
            "exec_invalid_request",
        ));
    }
    let timeout = input.get("timeoutMs");
    if let Some(value) = timeout {
        let number = value.as_f64();
        let valid = number.is_some_and(|number| {
            (number.is_finite() && number < 0.0)
                || (number.fract() == 0.0
                    && number >= MIN_EXEC_TIMEOUT_MS as f64
                    && number <= MAX_EXEC_TIMEOUT_MS as f64)
        });
        if !valid {
            return Err((
                format!(
                    "exec timeoutMs must be negative to disable background timeout, or an integer between {MIN_EXEC_TIMEOUT_MS} and {MAX_EXEC_TIMEOUT_MS}."
                ),
                "exec_invalid_timeout",
            ));
        }
    }
    let command = match input.get("command") {
        Some(Value::Array(_)) => {
            return Err((
                "exec requires a non-empty command string. Array format is no longer accepted; pass a single command string.".into(),
                "invalid_input",
            ));
        }
        Some(Value::String(command)) if !command.is_empty() => command.clone(),
        _ => {
            return Err((
                "exec requires a non-empty command string.".into(),
                "invalid_input",
            ));
        }
    };
    let negative = timeout
        .and_then(Value::as_f64)
        .is_some_and(|value| value < 0.0);
    Ok(Input {
        command,
        cwd: input.get("cwd").and_then(Value::as_str).map(String::from),
        run_in_background: input.get("runInBackground") == Some(&Value::Bool(true)),
        timeout_ms: match timeout.and_then(Value::as_f64) {
            Some(value) if value >= 0.0 => value as u64,
            _ => DEFAULT_EXEC_TIMEOUT_MS,
        },
        disable_timeout: negative,
    })
}

/// The POSIX `&` that the shell reads as a background marker, if any.
///
/// The shell reads `&` as a list terminator except inside quotes, a comment, a
/// heredoc body, arithmetic, `${...}`, a backslash escape, or as the second half
/// of `&&`, `<&`, `>&` or `;;&`. A command substitution runs a shell of its own
/// wherever the shell runs it: in plain text, in `" "`, in `${...}` and in a
/// heredoc body whose delimiter is unquoted, so its `&` is a marker. A quoted or
/// backslashed heredoc delimiter runs none, and its `&` is text.
///
/// A few contexts differ by edition, and [`ShellReading`] holds them: whether
/// `((` is an arithmetic command, whether `|&` is a pipe or a ksh coprocess
/// marker, whether `&>` and `&>>` are redirects or markers, and whether an
/// unquoted heredoc delimiter matches a line joined from several physical ones.
///
/// A command this scan cannot read to the end falls back to
/// [`quote_only_marker`], which refuses any `&` outside quotes, and `&>` and
/// `&>>` in an edition without that redirect.
fn background_marker(script: &str, edition: ShellEdition) -> Option<BackgroundMarker> {
    readings(edition)
        .iter()
        .find_map(|reading| scan_marker(script, *reading))
}

/// The marker one reading refuses, if that reading refuses one.
fn scan_marker(script: &str, reading: ShellReading) -> Option<BackgroundMarker> {
    let mut scan = ShellScan::new(script, reading);
    scan.text(None);
    match scan.marker {
        Some(marker) => Some(marker),
        None if scan.unclosed => quote_only_marker(script, reading),
        None => None,
    }
}

/// The `&` the running shell reads as a background marker.
#[derive(Clone, Copy)]
struct BackgroundMarker {
    /// Character index into the command as given.
    index: usize,
    /// The marker as written there.
    token: &'static str,
}

impl BackgroundMarker {
    /// The 1-based line and column, counted in characters of the command as
    /// given.
    fn position(&self, script: &str) -> (usize, usize) {
        let before: String = script.chars().take(self.index).collect();
        let line = before.matches('\n').count() + 1;
        let column = before.chars().rev().take_while(|ch| *ch != '\n').count() + 1;
        (line, column)
    }
}

/// The marker written at `at`.
fn marker_at(chars: &[char], at: usize) -> &'static str {
    match (chars.get(at), chars.get(at + 1)) {
        (Some('|'), _) => "|&",
        (_, Some('!')) => "&!",
        (_, Some('|')) => "&|",
        _ => "&",
    }
}

/// The readings a command may run under.
///
/// `sh` is bash on one host and dash on another, and the fields do not order:
/// dash joins an operator across a continuation where bash does not, and bash
/// joins a heredoc delimiter where dash does not, so neither is stricter.
fn readings(edition: ShellEdition) -> &'static [ShellReading] {
    match edition {
        ShellEdition::Bash | ShellEdition::GitBash => &[BASH],
        ShellEdition::Zsh => &[ZSH],
        ShellEdition::Dash => &[DASH],
        ShellEdition::Ksh => &[KSH],
        ShellEdition::Sh => &[BASH, DASH],
        // Never read: the guard runs only when the edition is POSIX.
        ShellEdition::Pwsh | ShellEdition::WindowsPowershell | ShellEdition::Cmd => &[BASH],
    }
}

/// How the running edition reads the constructs that differ between shells.
#[derive(Clone, Copy)]
struct ShellReading {
    /// `(( ... ))` at a command start is arithmetic, not two subshells: bash,
    /// zsh and ksh have it, dash and sh do not.
    arithmetic_command: bool,
    /// `|&` is an ordinary pipe: bash and zsh. Elsewhere it is a ksh coprocess,
    /// which runs in the background, or a syntax error.
    pipe_ampersand: bool,
    /// `&>` and `&>>` are redirects: bash and zsh. Elsewhere they are a marker
    /// followed by a redirect.
    amp_redirect: bool,
    /// An unquoted heredoc delimiter matches a logical line joined from several
    /// physical lines: bash and zsh. dash and ksh compare physical lines only.
    joined_delimiter: bool,
    /// A continuation between two characters of an operator joins them: bash
    /// and dash. zsh rejects a split operator and ksh reads two markers.
    joins_operators: bool,
    /// `$'...'` is a quote in which `\` escapes the next character and only an
    /// unescaped `'` closes it: bash, zsh and ksh. dash has no such quote.
    ansi_c_quote: bool,
}

/// How one shell reads the constructs that differ. Measured on bash 3.2.57,
/// zsh 5.9, Apple dash-16 and ksh93u+ 2012-08-01; another program behind `ksh`
/// or `dash` is read as the one measured here.
const BASH: ShellReading = ShellReading {
    arithmetic_command: true,
    pipe_ampersand: true,
    amp_redirect: true,
    joined_delimiter: true,
    joins_operators: true,
    ansi_c_quote: true,
};
const ZSH: ShellReading = ShellReading {
    arithmetic_command: true,
    pipe_ampersand: true,
    amp_redirect: true,
    joined_delimiter: true,
    joins_operators: false,
    ansi_c_quote: true,
};
const DASH: ShellReading = ShellReading {
    arithmetic_command: false,
    pipe_ampersand: false,
    amp_redirect: false,
    joined_delimiter: false,
    joins_operators: true,
    ansi_c_quote: false,
};
const KSH: ShellReading = ShellReading {
    arithmetic_command: true,
    pipe_ampersand: false,
    amp_redirect: false,
    joined_delimiter: false,
    joins_operators: false,
    ansi_c_quote: true,
};

/// The last `&` outside `' '` and `" "` that neither neighbour makes inert.
///
/// This is the fallback for a command [`ShellScan`] gives up on, so it reads no
/// continuations: a scan that stopped early may have stopped inside a quote
/// whose extent joining would move.
fn quote_only_marker(script: &str, reading: ShellReading) -> Option<BackgroundMarker> {
    let chars: Vec<char> = script.chars().collect();
    let (mut single, mut double) = (false, false);
    let mut found = None;
    let mut i = 0;
    while i < chars.len() {
        let ch = chars[i];
        if ch == '$' && chars.get(i + 1) == Some(&'\'') && reading.ansi_c_quote && !single && !double {
            i += 2;
            while let Some(inner) = chars.get(i) {
                i += 1;
                match inner {
                    '\\' => i += 1,
                    '\'' => break,
                    _ => {}
                }
            }
            continue;
        }
        if ch == '\'' && !double {
            single = !single;
        } else if ch == '"' && !single {
            double = !double;
        } else if ch == '&' && !single && !double {
            let next = chars.get(i + 1).copied();
            let previous = i.checked_sub(1).map(|index| chars[index]);
            if next == Some('&') {
                i += 2;
                continue;
            }
            let redirect = reading.amp_redirect && next == Some('>');
            if previous != Some('&') && !redirect && previous != Some('>') {
                found = Some(BackgroundMarker {
                    index: i,
                    token: marker_at(&chars, i),
                });
            }
        }
        i += 1;
    }
    found
}

const HEAVY_SEARCH_COMMANDS: [&str; 7] = ["rg", "grep", "ag", "find", "fd", "tree", "du"];

/// The deepest nesting read before the rest of the command is left to
/// [`quote_only_marker`]. A model-written command can nest substitutions without
/// bound, and this scan recurses.
const SHELL_SCAN_DEPTH: usize = 64;

struct Heredoc {
    delimiter: String,
    strip_tabs: bool,
    expand: bool,
}

/// Walks a POSIX command and records whether an `&` in it is a list terminator.
struct ShellScan {
    chars: Vec<char>,
    index: usize,
    marker: Option<BackgroundMarker>,
    unclosed: bool,
    heredocs: Vec<Heredoc>,
    depth: usize,
    reading: ShellReading,
    /// Whether a continuation is removed while reading ahead. Every shell joins
    /// in `" "`, `${...}`, arithmetic, backquotes, a heredoc delimiter and an
    /// unquoted heredoc body, and none joins in a comment, `' '` or a quoted
    /// heredoc body. In shell text [`ShellReading::joins_operators`] decides.
    join: bool,
}

impl ShellScan {
    fn new(script: &str, reading: ShellReading) -> Self {
        Self {
            chars: script.chars().collect(),
            index: 0,
            marker: None,
            unclosed: false,
            heredocs: Vec::new(),
            depth: 0,
            reading,
            join: false,
        }
    }

    /// The physical index of the character `offset` logical characters ahead.
    ///
    /// A logical character is a physical one, with a continuation removed first
    /// where [`Self::join`] is set. A continuation is a newline preceded by an
    /// odd run of backslashes; an even run is a sequence of escapes ending in
    /// a literal `\`, and its newline stays a newline.
    fn at(&self, offset: usize) -> Option<usize> {
        let mut index = self.index;
        let mut left = offset;
        loop {
            let ch = *self.chars.get(index)?;
            if self.join
                && ch == '\\'
                && self.chars.get(index + 1) == Some(&'\n')
                && self.backslashes_before(index) % 2 == 1
            {
                index += 2;
                continue;
            }
            if left == 0 {
                return Some(index);
            }
            left -= 1;
            index += 1;
        }
    }

    /// How many backslashes end at `index`, counting backwards.
    fn backslashes_before(&self, index: usize) -> usize {
        self.chars[..=index]
            .iter()
            .rev()
            .take_while(|ch| **ch == '\\')
            .count()
    }

    fn peek(&self, offset: usize) -> Option<char> {
        self.at(offset).map(|index| self.chars[index])
    }

    fn skip(&mut self, count: usize) {
        self.index = self.at(count).unwrap_or(self.chars.len());
    }

    /// Records the marker at `at`, keeping the first one found.
    fn mark(&mut self, at: usize) {
        if self.marker.is_none() {
            self.marker = Some(BackgroundMarker {
                index: at,
                token: marker_at(&self.chars, at),
            });
        }
    }

    fn enter(&mut self) -> bool {
        if self.depth >= SHELL_SCAN_DEPTH {
            self.unclosed = true;
            self.skip(self.chars.len());
            return false;
        }
        self.depth += 1;
        true
    }

    /// Shell text, up to `close` where that ends an enclosing substitution.
    fn text(&mut self, close: Option<char>) {
        if !self.enter() {
            return;
        }
        let joins = self.join || self.reading.joins_operators;
        let joined = std::mem::replace(&mut self.join, joins);
        let mut done = false;
        let mut word_start = true;
        let mut parens = 0_usize;
        while !done {
            let Some(ch) = self.peek(0) else { break };
            match ch {
                '\n' => {
                    self.skip(1);
                    word_start = true;
                    self.read_heredocs();
                }
                ' ' | '\t' => {
                    self.skip(1);
                    word_start = true;
                }
                '#' if word_start => self.comment(),
                '\\' => {
                    self.skip(2);
                    word_start = false;
                }
                '\'' => {
                    self.single_quoted();
                    word_start = false;
                }
                '"' => {
                    self.skip(1);
                    self.double_quoted();
                    word_start = false;
                }
                '`' => {
                    self.skip(1);
                    if close == Some('`') {
                        done = true;
                    } else {
                        self.text(Some('`'));
                    }
                    word_start = false;
                }
                '$' if self.peek(1) == Some('\'') && self.reading.ansi_c_quote => {
                    self.ansi_c_quoted();
                    word_start = false;
                }
                '$' => {
                    self.dollar();
                    word_start = false;
                }
                '(' => {
                    if self.peek(1) == Some('(') && word_start && self.reading.arithmetic_command {
                        self.arithmetic(2);
                    } else {
                        self.skip(1);
                        parens += 1;
                    }
                    word_start = true;
                }
                ')' if parens > 0 => {
                    parens -= 1;
                    self.skip(1);
                    word_start = false;
                }
                ')' if close == Some(')') => {
                    self.skip(1);
                    done = true;
                }
                '}' if close == Some('}') => {
                    self.skip(1);
                    done = true;
                }
                ')' => {
                    self.skip(1);
                    word_start = false;
                }
                '<' if self.peek(1) == Some('<') && self.peek(2) != Some('<') => {
                    self.heredoc_opener();
                    word_start = false;
                }
                '<' if self.peek(1) == Some('<') => {
                    self.skip(3);
                    word_start = false;
                }
                '<' if self.peek(1) == Some('&') => {
                    self.skip(2);
                    word_start = false;
                }
                '<' if self.peek(1) == Some('(') => {
                    self.skip(2);
                    self.text(Some(')'));
                    word_start = false;
                }
                '>' if self.peek(1) == Some('&') => {
                    self.skip(2);
                    word_start = false;
                }
                '>' if self.peek(1) == Some('(') => {
                    self.skip(2);
                    self.text(Some(')'));
                    word_start = false;
                }
                '<' | '>' => {
                    self.skip(1);
                    word_start = false;
                }
                '|' => {
                    if self.peek(1) == Some('&') && !self.reading.pipe_ampersand {
                        self.mark(self.at(0).unwrap_or(self.index));
                        self.skip(2);
                    } else {
                        let width = if matches!(self.peek(1), Some('&') | Some('|')) {
                            2
                        } else {
                            1
                        };
                        self.skip(width);
                    }
                    word_start = true;
                }
                ';' => {
                    let width = if self.peek(1) == Some(';') && self.peek(2) == Some('&') {
                        3
                    } else if matches!(self.peek(1), Some(';') | Some('&')) {
                        2
                    } else {
                        1
                    };
                    self.skip(width);
                    word_start = true;
                }
                '&' => {
                    let redirect = self.reading.amp_redirect && self.peek(1) == Some('>');
                    let width = if self.peek(1) == Some('&') {
                        2
                    } else if redirect {
                        if self.peek(2) == Some('>') { 3 } else { 2 }
                    } else {
                        self.mark(self.at(0).unwrap_or(self.index));
                        1
                    };
                    self.skip(width);
                    word_start = true;
                }
                _ => {
                    self.skip(1);
                    word_start = false;
                }
            }
        }
        if !done && close.is_some() {
            self.unclosed = true;
        }
        self.join = joined;
        self.depth -= 1;
    }

    fn comment(&mut self) {
        self.index = self.at(0).unwrap_or(self.chars.len());
        while let Some(ch) = self.chars.get(self.index) {
            if *ch == '\n' {
                return;
            }
            self.index += 1;
        }
    }

    /// `$'...'`: here `\` escapes the next character, so `\'` does not close
    /// the quote.
    fn ansi_c_quoted(&mut self) {
        self.skip(2);
        loop {
            let Some(ch) = self.peek(0) else {
                self.unclosed = true;
                return;
            };
            self.skip(1);
            match ch {
                '\\' => self.skip(1),
                '\'' => return,
                _ => {}
            }
        }
    }

    fn single_quoted(&mut self) {
        self.index = self.at(0).unwrap_or(self.chars.len());
        if self.index >= self.chars.len() {
            self.unclosed = true;
            return;
        }
        self.index += 1;
        loop {
            let Some(ch) = self.chars.get(self.index) else {
                self.unclosed = true;
                return;
            };
            self.index += 1;
            if *ch == '\'' {
                return;
            }
        }
    }

    /// `" "`, where the shell runs substitutions and reads every other `&` as
    /// text.
    fn double_quoted(&mut self) {
        let joined = std::mem::replace(&mut self.join, true);
        self.double_quoted_inner();
        self.join = joined;
    }

    fn double_quoted_inner(&mut self) {
        loop {
            let Some(ch) = self.peek(0) else {
                self.unclosed = true;
                return;
            };
            match ch {
                '\\' => self.skip(2),
                '"' => {
                    self.skip(1);
                    return;
                }
                '`' => {
                    self.skip(1);
                    self.text(Some('`'));
                }
                '$' => self.dollar(),
                _ => self.skip(1),
            }
        }
    }
    /// `$((...))` and `((...))`, where `&` is bitwise and, when the context
    /// closes with `))` as arithmetic must.
    ///
    /// A context that closes its own level with a single `)` is not arithmetic:
    /// the shell reads `((` as a subshell of a subshell, or `$((` as a
    /// substitution around a subshell, and an `&` inside is then a marker. Such
    /// a context is rewound to its opener and read as shell text instead.
    fn arithmetic(&mut self, opener: usize) {
        let start = self.index;
        let joined = std::mem::replace(&mut self.join, true);
        let end = self.arithmetic_end(opener);
        self.join = joined;
        if let Some(end) = end {
            self.index = end;
            return;
        }
        self.index = start;
        self.nested(opener);
    }

    /// Reads the arithmetic context to its `))` and answers where it ends, or
    /// resets the index and answers nothing when it closes with one `)`.
    fn arithmetic_end(&mut self, opener: usize) -> Option<usize> {
        if !self.enter() {
            return Some(self.index);
        }
        self.skip(opener);
        let mut parens = 0_usize;
        let end = loop {
            let Some(ch) = self.peek(0) else {
                self.unclosed = true;
                break Some(self.index);
            };
            match ch {
                '(' => {
                    parens += 1;
                    self.skip(1);
                }
                ')' if parens == 0 && self.peek(1) == Some(')') => {
                    self.skip(2);
                    break Some(self.index);
                }
                ')' if parens == 0 => {
                    self.index -= opener;
                    break None;
                }
                ')' => {
                    parens -= 1;
                    self.skip(1);
                }
                '$' => self.dollar(),
                '`' => {
                    self.skip(1);
                    self.text(Some('`'));
                }
                _ => self.skip(1),
            }
        };
        self.depth -= 1;
        end
    }

    /// A `$(` or `(` that turned out to hold a subshell rather than arithmetic,
    /// read as the shell reads it, up to the `)` that closes it.
    ///
    /// Only the outer opener is skipped, one `(` of `((` and the `$(` of `$((`:
    /// the `(` that follows it is an ordinary subshell opener, which `text`'s
    /// `'('` arm counts, so the scan stops at the outer `)` instead of reading to
    /// the end of the command.
    fn nested(&mut self, opener: usize) {
        self.skip(opener - 1);
        self.text(Some(')'));
    }

    /// `${...}`, where `&` is part of the word unless a substitution runs.
    ///
    /// `${ command; }` and `${|command; }` hold shell text rather than a
    /// parameter name. bash 5.3 and ksh93 run the command in the current shell;
    /// an edition without the form rejects it as a bad substitution and starts
    /// nothing, so reading it as command text loses nothing real.
    fn parameter(&mut self) {
        let joined = std::mem::replace(&mut self.join, true);
        self.parameter_inner();
        self.join = joined;
    }

    fn parameter_inner(&mut self) {
        if matches!(
            self.peek(2),
            Some(' ') | Some('\t') | Some('\n') | Some('|')
        ) {
            self.skip(2);
            self.text(Some('}'));
            return;
        }
        if !self.enter() {
            return;
        }
        self.skip(2);
        let mut braces = 0_usize;
        loop {
            let Some(ch) = self.peek(0) else {
                self.unclosed = true;
                break;
            };
            match ch {
                '\\' => self.skip(2),
                '{' => {
                    braces += 1;
                    self.skip(1);
                }
                '}' if braces == 0 => {
                    self.skip(1);
                    break;
                }
                '}' => {
                    braces -= 1;
                    self.skip(1);
                }
                '"' => {
                    self.skip(1);
                    self.double_quoted();
                }
                '\'' => self.single_quoted(),
                '$' if self.peek(1) == Some('\'') && self.reading.ansi_c_quote => {
                    self.ansi_c_quoted();
                }
                '$' => self.dollar(),
                '`' => {
                    self.skip(1);
                    self.text(Some('`'));
                }
                _ => self.skip(1),
            }
        }
        self.depth -= 1;
    }

    fn dollar(&mut self) {
        match (self.peek(1), self.peek(2)) {
            (Some('('), Some('(')) => self.arithmetic(3),
            (Some('('), _) => {
                self.skip(2);
                self.text(Some(')'));
            }
            (Some('{'), _) => self.parameter(),
            _ => self.skip(1),
        }
    }

    fn heredoc_opener(&mut self) {
        let joined = std::mem::replace(&mut self.join, true);
        self.heredoc_opener_inner();
        self.join = joined;
    }

    fn heredoc_opener_inner(&mut self) {
        self.skip(2);
        let strip_tabs = self.peek(0) == Some('-');
        if strip_tabs {
            self.skip(1);
        }
        while matches!(self.peek(0), Some(' ') | Some('\t')) {
            self.skip(1);
        }
        let mut delimiter = String::new();
        let mut expand = true;
        while let Some(ch) = self.peek(0) {
            match ch {
                '\'' | '"' => {
                    expand = false;
                    self.skip(1);
                    while let Some(inner) = self.peek(0) {
                        self.skip(1);
                        if inner == ch {
                            break;
                        }
                        delimiter.push(inner);
                    }
                }
                '\\' => {
                    expand = false;
                    self.skip(1);
                    if let Some(inner) = self.peek(0) {
                        delimiter.push(inner);
                        self.skip(1);
                    }
                }
                ch if ch.is_whitespace()
                    || matches!(ch, ';' | '|' | '&' | '<' | '>' | '(' | ')') =>
                {
                    break;
                }
                ch => {
                    delimiter.push(ch);
                    self.skip(1);
                }
            }
        }
        self.heredocs.push(Heredoc {
            delimiter,
            strip_tabs,
            expand,
        });
    }

    /// Reads the heredoc bodies queued on the line that just ended.
    ///
    /// A body is a run of logical lines. `<<-` strips the leading tabs of each
    /// logical line's first physical line. The delimiter matches a logical line
    /// of one physical line in every edition, and one joined across
    /// continuations only where the edition joins it.
    fn read_heredocs(&mut self) {
        while !self.heredocs.is_empty() {
            let heredoc = self.heredocs.remove(0);
            let mut body = String::new();
            let mut origin = Vec::new();
            loop {
                let start = self.index;
                let Some((first, terminated)) = self.physical_line() else {
                    self.unclosed = true;
                    break;
                };
                let strip = if heredoc.strip_tabs {
                    first.len() - first.trim_start_matches('\t').len()
                } else {
                    0
                };
                let mut logical = first[strip..].to_owned();
                let mut origin_of_line: Vec<usize> = (0..first.chars().count())
                    .map(|offset| start + offset)
                    .skip(strip)
                    .collect();
                let mut joined = false;
                let mut last_terminated = terminated;
                while heredoc.expand && last_terminated && ends_in_continuation(&logical) {
                    logical.pop();
                    origin_of_line.pop();
                    let next_start = self.index;
                    let Some((next, terminated)) = self.physical_line() else {
                        last_terminated = false;
                        break;
                    };
                    logical.push_str(&next);
                    origin_of_line
                        .extend((0..next.chars().count()).map(|offset| next_start + offset));
                    joined = true;
                    last_terminated = terminated;
                }
                if logical == heredoc.delimiter && (!joined || self.reading.joined_delimiter) {
                    break;
                }
                body.push_str(&logical);
                body.push('\n');
                origin.extend(origin_of_line);
                origin.push(start);
                if !last_terminated {
                    self.unclosed = true;
                    break;
                }
            }
            if heredoc.expand {
                let mut inner = ShellScan::new(&body, self.reading);
                inner.depth = self.depth;
                inner.expansions();
                if let Some(marker) = inner.marker {
                    let at = origin.get(marker.index).copied().unwrap_or(marker.index);
                    self.mark(at);
                }
                self.unclosed |= inner.unclosed;
            }
        }
    }

    /// One physical line and whether a newline followed it.
    fn physical_line(&mut self) -> Option<(String, bool)> {
        if self.index >= self.chars.len() {
            return None;
        }
        let start = self.index;
        let mut end = start;
        while end < self.chars.len() && self.chars[end] != '\n' {
            end += 1;
        }
        let line: String = self.chars[start..end].iter().collect();
        let terminated = end < self.chars.len();
        self.index = if terminated { end + 1 } else { end };
        Some((line, terminated))
    }

    /// A heredoc body under an unquoted delimiter: only expansions run, and
    /// every other character, `&` and quotes included, is text.
    fn expansions(&mut self) {
        if !self.enter() {
            return;
        }
        self.join = true;
        while let Some(ch) = self.peek(0) {
            match ch {
                '\\' => self.skip(2),
                '$' => self.dollar(),
                '`' => {
                    self.skip(1);
                    self.text(Some('`'));
                }
                _ => self.skip(1),
            }
        }
        self.depth -= 1;
    }
}

/// Whether a physical line ends in a line continuation: an odd run of
/// backslashes before its newline.
fn ends_in_continuation(line: &str) -> bool {
    line.bytes().rev().take_while(|byte| *byte == b'\\').count() % 2 == 1
}

const HIGH_COST_BASENAMES: [&str; 5] = ["node_modules", ".git", "dist", "build", "target"];

fn check_heavy_search(command: &str, cwd: &str, home: &str, posix: bool) -> Option<ToolResult> {
    let words = tokenize_shell_command(command, posix);
    let first = words.first()?;
    let family = first
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(first)
        .to_lowercase();
    if !HEAVY_SEARCH_COMMANDS.contains(&family.as_str()) {
        return None;
    }
    if has_unquoted_command_substitution(command) {
        return Some(failed(
            format!(
                "Refusing {family} command with command substitution. Use a literal scoped path or grep/glob tool."
            ),
            "exec_dynamic_search_refused",
        ));
    }
    scan_targets(&family, &words[1..])
        .into_iter()
        .find(|target| high_cost_target(target, cwd, home))
        .map(|target| {
            failed(
                format!(
                    "Refusing high-cost {family} scan over \"{target}\". Use a scoped project path or grep/glob tool."
                ),
                "exec_high_cost_target_refused",
            )
        })
}

/// The paths a family's words scan, in the order the command names them.
fn scan_targets(family: &str, args: &[String]) -> Vec<String> {
    if family == "find" {
        return find_starting_points(args);
    }
    let Some(mut reading) = reading(family) else {
        return vec![];
    };
    if family == "rg" && args.iter().any(|arg| arg == "--files") {
        reading.shape = Shape::Paths;
    }
    reading.targets(args)
}

/// What a family reads its positional words as once the options are removed.
#[derive(Clone, Copy)]
enum Shape {
    /// `PATTERN [PATH...]`: the first positional is a pattern.
    Pattern,
    /// `[PATH...]`: every positional is a path.
    Paths,
}

/// What an option's value names.
#[derive(Clone, Copy, PartialEq)]
enum Named {
    /// The command's pattern: it takes the place of the positional one.
    Pattern,
    /// A path the command scans like a positional one.
    Path,
    /// Neither: the value names nothing the command scans.
    Other,
}

/// How one family reads its words.
struct Reading {
    shape: Shape,
    /// Options that take a value, and what the value names. A value is the
    /// next word, or attached to the option's own word: `-m 5`, `-m5`,
    /// `--max-count=5`, `--glob build`.
    valued: &'static [(&'static str, Named)],
}

/// What one argument word holds.
enum Taken<'a> {
    /// An option no table lists, written bare: like any word starting with
    /// `-`, it names nothing the command scans and takes no value.
    Flag,
    /// A value written inside this word, and what it names.
    Attached(&'a str, Named),
    /// The next word is this option's value.
    Next(Named),
    /// A word the command reads as a positional.
    Operand,
}

impl Reading {
    /// The paths this family scans, in the order the command names them.
    fn targets(&self, args: &[String]) -> Vec<String> {
        let mut operands: Vec<&str> = vec![];
        let mut named: Vec<&str> = vec![];
        let mut pattern_named = false;
        let mut end_of_options = false;
        let mut index = 0;
        while index < args.len() {
            let word = args[index].as_str();
            index += 1;
            if !end_of_options && word == "--" {
                end_of_options = true;
                continue;
            }
            if end_of_options {
                operands.push(word);
                continue;
            }
            let (value, role) = match self.take(word) {
                Taken::Operand => {
                    operands.push(word);
                    continue;
                }
                Taken::Flag => continue,
                Taken::Attached(value, role) => (value, role),
                Taken::Next(role) => match args.get(index) {
                    Some(value) => {
                        index += 1;
                        (value.as_str(), role)
                    }
                    None => continue,
                },
            };
            match role {
                Named::Pattern => pattern_named = true,
                Named::Path => named.push(value),
                Named::Other => {}
            }
        }
        let scanned = match (self.shape, pattern_named) {
            (Shape::Pattern, false) => operands.get(1..).unwrap_or_default(),
            (Shape::Pattern, true) | (Shape::Paths, _) => &operands[..],
        };
        scanned
            .iter()
            .chain(named.iter())
            .map(|word| (*word).to_owned())
            .collect()
    }

    fn take<'a>(&self, word: &'a str) -> Taken<'a> {
        if let Some(long) = word.strip_prefix("--") {
            let (name, attached) = match long.split_once('=') {
                Some((name, value)) => (name, Some(value)),
                None => (long, None),
            };
            return match self.valued.iter().find(|(spelling, _)| *spelling == name) {
                Some((_, role)) => match attached {
                    Some(value) => Taken::Attached(value, *role),
                    None => Taken::Next(*role),
                },
                None => Taken::Flag,
            };
        }
        let Some(cluster) = word.strip_prefix('-') else {
            return Taken::Operand;
        };
        for (offset, letter) in cluster.char_indices() {
            let end = offset + letter.len_utf8();
            let short = &cluster[offset..end];
            if let Some((_, role)) = self.valued.iter().find(|(spelling, _)| *spelling == short) {
                return match cluster[end..].is_empty() {
                    true => Taken::Next(*role),
                    false => Taken::Attached(&cluster[end..], *role),
                };
            }
        }
        Taken::Flag
    }
}

/// Each family's options that take a value, named as the manual it ships
/// lists them: grep(1) (BSD, whose long spellings GNU grep shares), rg(1)
/// (ripgrep 15), fd(1), tree(1) 2.3, du(1) (BSD and GNU) and ag(1). An option
/// left out takes no value here, so the word after it stays an operand.
fn reading(family: &str) -> Option<Reading> {
    let reading = match family {
        "grep" => Reading {
            shape: Shape::Pattern,
            valued: &[
                ("e", Named::Pattern),
                ("regexp", Named::Pattern),
                ("f", Named::Pattern),
                ("file", Named::Pattern),
                ("A", Named::Other),
                ("after-context", Named::Other),
                ("B", Named::Other),
                ("before-context", Named::Other),
                ("C", Named::Other),
                ("context", Named::Other),
                ("D", Named::Other),
                ("devices", Named::Other),
                ("d", Named::Other),
                ("directories", Named::Other),
                ("m", Named::Other),
                ("max-count", Named::Other),
                ("exclude", Named::Other),
                ("exclude-dir", Named::Other),
                ("exclude-from", Named::Other),
                ("include", Named::Other),
                ("include-dir", Named::Other),
                ("binary-files", Named::Other),
                ("label", Named::Other),
                ("group-separator", Named::Other),
            ],
        },
        "ag" => Reading {
            shape: Shape::Pattern,
            valued: &[
                ("E", Named::Other),
                ("extension", Named::Other),
                ("G", Named::Other),
                ("file-search-regex", Named::Other),
                ("g", Named::Other),
                ("filename-pattern", Named::Other),
                ("m", Named::Other),
                ("max-count", Named::Other),
                ("W", Named::Other),
                ("width", Named::Other),
                ("P", Named::Other),
                ("pager", Named::Other),
                ("I", Named::Other),
                ("ignore", Named::Other),
                ("ignore-dir", Named::Other),
                ("X", Named::Other),
                ("invert-file-search-regex", Named::Other),
                ("workers", Named::Other),
                ("depth", Named::Other),
                ("agrc", Named::Other),
            ],
        },
        "rg" => Reading {
            shape: Shape::Pattern,
            valued: &[
                ("e", Named::Pattern),
                ("regexp", Named::Pattern),
                ("f", Named::Pattern),
                ("file", Named::Pattern),
                ("g", Named::Other),
                ("glob", Named::Other),
                ("iglob", Named::Other),
                ("ignore-file", Named::Other),
                ("pre", Named::Other),
                ("pre-glob", Named::Other),
                ("E", Named::Other),
                ("encoding", Named::Other),
                ("engine", Named::Other),
                ("m", Named::Other),
                ("max-count", Named::Other),
                ("j", Named::Other),
                ("threads", Named::Other),
                ("d", Named::Other),
                ("max-depth", Named::Other),
                ("t", Named::Other),
                ("type", Named::Other),
                ("T", Named::Other),
                ("type-not", Named::Other),
                ("type-add", Named::Other),
                ("type-clear", Named::Other),
                ("A", Named::Other),
                ("after-context", Named::Other),
                ("B", Named::Other),
                ("before-context", Named::Other),
                ("C", Named::Other),
                ("context", Named::Other),
                ("context-separator", Named::Other),
                ("field-context-separator", Named::Other),
                ("field-match-separator", Named::Other),
                ("colors", Named::Other),
                ("hostname-bin", Named::Other),
                ("hyperlink-format", Named::Other),
                ("M", Named::Other),
                ("max-columns", Named::Other),
                ("path-separator", Named::Other),
                ("r", Named::Other),
                ("replace", Named::Other),
                ("sort", Named::Other),
                ("sortr", Named::Other),
            ],
        },
        "fd" => Reading {
            shape: Shape::Pattern,
            valued: &[
                ("and", Named::Other),
                ("d", Named::Other),
                ("max-depth", Named::Other),
                ("min-depth", Named::Other),
                ("exact-depth", Named::Other),
                ("t", Named::Other),
                ("type", Named::Other),
                ("e", Named::Other),
                ("extension", Named::Other),
                ("E", Named::Other),
                ("exclude", Named::Other),
                ("ignore-contain", Named::Other),
                ("ignore-file", Named::Other),
                ("c", Named::Other),
                ("color", Named::Other),
                ("j", Named::Other),
                ("threads", Named::Other),
                ("S", Named::Other),
                ("size", Named::Other),
                ("changed-within", Named::Other),
                ("changed-before", Named::Other),
                ("o", Named::Other),
                ("owner", Named::Other),
                ("C", Named::Other),
                ("base-directory", Named::Other),
                ("path-separator", Named::Other),
                ("format", Named::Other),
                ("x", Named::Other),
                ("exec", Named::Other),
                ("X", Named::Other),
                ("exec-batch", Named::Other),
                ("batch-size", Named::Other),
                ("max-results", Named::Other),
                ("search-path", Named::Path),
            ],
        },
        "tree" => Reading {
            shape: Shape::Paths,
            valued: &[
                ("H", Named::Other),
                ("L", Named::Other),
                ("P", Named::Other),
                ("I", Named::Other),
                ("o", Named::Other),
                ("T", Named::Other),
                ("gitfile", Named::Other),
                ("hintro", Named::Other),
                ("houtro", Named::Other),
                ("sort", Named::Other),
                ("filelimit", Named::Other),
                ("charset", Named::Other),
                ("timefmt", Named::Other),
                ("scheme", Named::Other),
                ("authority", Named::Other),
                ("compress", Named::Other),
                ("infofile", Named::Other),
            ],
        },
        "du" => Reading {
            shape: Shape::Paths,
            valued: &[
                ("B", Named::Other),
                ("block-size", Named::Other),
                ("d", Named::Other),
                ("max-depth", Named::Other),
                ("t", Named::Other),
                ("threshold", Named::Other),
                ("I", Named::Other),
                ("exclude", Named::Other),
                ("exclude-from", Named::Other),
                ("X", Named::Other),
                ("files0-from", Named::Other),
                ("time", Named::Other),
                ("time-style", Named::Other),
            ],
        },
        _ => return None,
    };
    Some(reading)
}

/// `find [options] [starting-point...] [expression]`: only the starting
/// points are searched; expression operands such as `-name node_modules`
/// are patterns, not targets. Without starting points `find` searches `.`.
fn find_starting_points(args: &[String]) -> Vec<String> {
    let points: Vec<String> = args
        .iter()
        .skip_while(|token| {
            matches!(
                token.as_str(),
                "-H" | "-L" | "-P" | "-D" | "-E" | "-X" | "-d" | "-s" | "-x" | "-f"
            ) || (token.starts_with("-O") && token.len() > 2)
        })
        .take_while(|token| !token.starts_with(['-', '(', ')', '!']))
        .cloned()
        .collect();
    if points.is_empty() {
        vec![".".into()]
    } else {
        points
    }
}

fn tokenize_shell_command(command: &str, posix: bool) -> Vec<String> {
    let mut tokens = vec![];
    let mut current = String::new();
    let (mut single, mut double) = (false, false);
    // A redirect's target is a file the shell opens, not a word the command
    // reads: `>`, `>>`, `2>`, `<` and the attached `>file` alike.
    let mut target = false;
    let mut chars = command.chars().peekable();
    while let Some(ch) = chars.next() {
        if posix && ch == '\\' && !single {
            if double {
                if let Some(&next) = chars.peek()
                    && matches!(next, '"' | '\\' | '$' | '`' | '\n')
                {
                    let escaped = chars.next().unwrap();
                    if escaped != '\n' {
                        current.push(escaped);
                    }
                    continue;
                }
                current.push(ch);
                continue;
            }
            if let Some(next) = chars.next()
                && next != '\n'
            {
                current.push(next);
            }
            continue;
        }
        if ch == '\'' && !double {
            single = !single;
            continue;
        }
        if ch == '"' && !single {
            double = !double;
            continue;
        }
        if single || double {
            current.push(ch);
            continue;
        }
        match ch {
            '<' | '>' => {
                // A leading run of digits is a file descriptor, not an operand.
                if !current.chars().all(|c| c.is_ascii_digit()) {
                    end_word(&mut tokens, &mut current, &mut target);
                }
                current.clear();
                target = true;
            }
            ch if ch.is_whitespace() => {
                if !current.is_empty() {
                    end_word(&mut tokens, &mut current, &mut target);
                }
            }
            '&' if target && current.is_empty() => continue,
            ';' | '|' | '&' => break,
            _ => current.push(ch),
        }
    }
    end_word(&mut tokens, &mut current, &mut target);
    tokens
}

/// Ends the word being read, unless it names a redirect's target.
fn end_word(tokens: &mut Vec<String>, word: &mut String, target: &mut bool) {
    let redirected = std::mem::take(target);
    if !redirected && !word.is_empty() {
        tokens.push(std::mem::take(word));
    }
    word.clear();
}

fn has_unquoted_command_substitution(command: &str) -> bool {
    let chars: Vec<char> = command.chars().collect();
    let (mut single, mut double) = (false, false);
    let mut i = 0;
    while i < chars.len() {
        let ch = chars[i];
        if ch == '\\' && !single {
            i += 2;
            continue;
        }
        if ch == '\'' && !double {
            single = !single;
        } else if ch == '"' && !single {
            double = !double;
        } else if !single && (ch == '`' || (ch == '$' && chars.get(i + 1) == Some(&'('))) {
            return true;
        }
        i += 1;
    }
    false
}

fn strip_trailing_slash(value: &str) -> &str {
    if value == "/" {
        value
    } else {
        value.trim_end_matches('/')
    }
}

fn normalize_lexical_posix(path: &str) -> String {
    let absolute = path.starts_with('/');
    let mut parts: Vec<&str> = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                if let Some(last) = parts.last()
                    && *last != ".."
                {
                    parts.pop();
                } else if !absolute {
                    parts.push("..");
                }
            }
            other => parts.push(other),
        }
    }
    if absolute {
        format!("/{}", parts.join("/"))
    } else if parts.is_empty() {
        ".".to_owned()
    } else {
        parts.join("/")
    }
}

fn high_cost_target(raw: &str, cwd: &str, home: &str) -> bool {
    let target = strip_trailing_slash(raw);
    if target == "/" || target == "~" {
        return true;
    }
    if target == "." || target == "./" {
        return false;
    }
    let normalized_cwd = normalize_lexical_posix(&cwd.replace('\\', "/"));
    let normalized_home = normalize_lexical_posix(&home.replace('\\', "/"));
    let normalized_target = target.replace('\\', "/");
    let resolved = if target == "~" {
        normalized_home.clone()
    } else if let Some(rest) = normalized_target.strip_prefix("~/") {
        normalize_lexical_posix(&format!("{normalized_home}/{rest}"))
    } else if normalized_target.starts_with('/') {
        normalize_lexical_posix(&normalized_target)
    } else {
        normalize_lexical_posix(&format!("{normalized_cwd}/{normalized_target}"))
    };
    if resolved == "/" || resolved == normalized_home {
        return true;
    }
    // Check high-cost directory basenames only on the target path itself (or
    // its relative suffix inside `cwd`), never on ancestor directories of `cwd`
    // (e.g. a workspace living under `/workspace/build/project`). Also allow
    // explicitly targeting a single file inside a `src/build/mod.rs` directory.
    let relative_check = resolved
        .strip_prefix(&format!("{normalized_cwd}/"))
        .unwrap_or(&normalized_target);
    let segments: Vec<&str> = relative_check
        .split('/')
        .filter(|part| !part.is_empty() && *part != ".")
        .collect();
    let looks_like_file = segments
        .last()
        .is_some_and(|leaf| leaf.contains('.') && !HIGH_COST_BASENAMES.contains(leaf));
    if !looks_like_file
        && segments
            .iter()
            .any(|part| HIGH_COST_BASENAMES.contains(part))
    {
        return true;
    }
    strip_trailing_slash(&resolved)
        .split('/')
        .rfind(|part| !part.is_empty())
        .is_some_and(|base| HIGH_COST_BASENAMES.contains(&base))
}

/// TS `path.ts` resolution of the `cwd` argument.
fn resolve_cwd(value: &str, cwd: &Path, platform: &HostPlatform) -> PathBuf {
    let expanded = if value == "~" {
        platform.home.clone()
    } else if let Some(rest) = value
        .strip_prefix("~/")
        .or_else(|| value.strip_prefix("~\\"))
    {
        platform.home.join(rest)
    } else if platform.os == Os::Windows {
        PathBuf::from(correct_windows_path(value))
    } else {
        PathBuf::from(value)
    };
    let mut resolved = PathBuf::new();
    for component in cwd.join(expanded).components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                resolved.pop();
            }
            other => resolved.push(other),
        }
    }
    resolved
}

/// `/cygdrive/c/x` and `/C:/x` become native Windows paths.
fn correct_windows_path(value: &str) -> String {
    let drive = |letter: char| letter.is_ascii_alphabetic();
    if let Some(rest) = value.strip_prefix("/cygdrive/") {
        let mut chars = rest.chars();
        if let Some(letter) = chars.next().filter(|letter| drive(*letter)) {
            let tail = chars.as_str();
            if tail.is_empty() || tail.starts_with('/') {
                let tail = tail.strip_prefix('/').unwrap_or(tail);
                return format!(
                    "{}:\\{}",
                    letter.to_ascii_uppercase(),
                    tail.replace('/', "\\")
                );
            }
        }
    }
    let bytes = value.as_bytes();
    if bytes.len() >= 3 && bytes[0] == b'/' && drive(bytes[1] as char) && bytes[2] == b':' {
        return format!("{}{}", &value[1..3], value[3..].replace('/', "\\"));
    }
    value.to_owned()
}

/// Incremental canonical UTF-8 decoding of one stream (ADR 018): invalid and
/// truncated bytes become `<0xNN>`, never U+FFFD.
#[derive(Default)]
pub struct Decoder {
    pending: Vec<u8>,
}
impl Decoder {
    pub fn write(&mut self, chunk: &[u8]) -> String {
        let mut input = std::mem::take(&mut self.pending);
        input.extend_from_slice(chunk);
        self.decode(&input, false)
    }
    pub fn end(&mut self) -> String {
        let input = std::mem::take(&mut self.pending);
        self.decode(&input, true)
    }
    fn decode(&mut self, input: &[u8], last: bool) -> String {
        let mut output = String::new();
        let mut offset = 0;
        while offset < input.len() {
            let first = input[offset];
            if first <= 0x7f {
                output.push(first as char);
                offset += 1;
                continue;
            }
            let length = match first {
                0xc2..=0xdf => 2,
                0xe0..=0xef => 3,
                0xf0..=0xf4 => 4,
                _ => 0,
            };
            if length == 0 {
                output.push_str(&escape_byte(first));
                offset += 1;
                continue;
            }
            if offset + length > input.len() {
                if !last {
                    self.pending = input[offset..].to_vec();
                    break;
                }
                output.push_str(&escape_byte(first));
                offset += 1;
                continue;
            }
            match std::str::from_utf8(&input[offset..offset + length]) {
                Ok(text) => {
                    output.push_str(text);
                    offset += length;
                }
                Err(_) => {
                    output.push_str(&escape_byte(first));
                    offset += 1;
                }
            }
        }
        output
    }
}

fn escape_byte(byte: u8) -> String {
    format!("<0x{byte:02X}>")
}

/// Removes ANSI escapes, collapses bare carriage-return rewrites, and removes
/// control characters except `\t\n\r` and U+FFF9–U+FFFB.
pub fn sanitize(text: &str) -> String {
    if !needs_sanitizing(text) {
        return text.to_owned();
    }
    let chars: Vec<char> = text.chars().collect();
    let mut stripped = String::with_capacity(text.len());
    let mut index = 0;
    while index < chars.len() {
        if chars[index] == '\u{1b}' {
            let (next, effect) = skip_escape(&chars, index);
            match effect {
                EscapeEffect::None => {}
                EscapeEffect::EraseLine => clear_current_line(&mut stripped),
                EscapeEffect::CursorUp(lines) => {
                    clear_current_line(&mut stripped);
                    for _ in 0..lines {
                        if stripped.is_empty() {
                            break;
                        }
                        if stripped.ends_with('\n') {
                            stripped.pop();
                        }
                        clear_current_line(&mut stripped);
                    }
                }
            }
            index = next;
        } else {
            stripped.push(chars[index]);
            index += 1;
        }
    }
    collapse_carriage_returns(&stripped)
        .chars()
        .filter(|&ch| {
            !(matches!(ch, '\u{0}'..='\u{8}' | '\u{b}' | '\u{c}' | '\u{e}'..='\u{1f}')
                || matches!(ch, '\u{7f}'..='\u{9f}' | '\u{fff9}'..='\u{fffb}'))
        })
        .collect()
}

fn needs_sanitizing(text: &str) -> bool {
    if text.as_bytes().iter().any(|&byte| {
        matches!(
            byte,
            0x1b | b'\r' | 0x00..=0x08 | 0x0b | 0x0c | 0x0e..=0x1f | 0x7f
        )
    }) {
        return true;
    }
    !text.is_ascii()
        && text
            .chars()
            .any(|ch| matches!(ch, '\u{80}'..='\u{9f}' | '\u{fff9}'..='\u{fffb}'))
}

#[derive(Clone, Copy)]
enum EscapeEffect {
    None,
    EraseLine,
    CursorUp(usize),
}

fn csi_count(params: &[char]) -> usize {
    let mut count = 0usize;
    let mut digits = false;
    for &ch in params {
        let Some(digit) = ch.to_digit(10) else {
            return 1;
        };
        digits = true;
        count = count.saturating_mul(10).saturating_add(digit as usize);
    }
    if digits { count.max(1) } else { 1 }
}

fn clear_current_line(text: &mut String) {
    match text.rfind('\n') {
        Some(index) => text.truncate(index + 1),
        None => text.clear(),
    }
}

fn skip_escape(chars: &[char], start: usize) -> (usize, EscapeEffect) {
    let Some(&next) = chars.get(start + 1) else {
        return (start + 1, EscapeEffect::None);
    };
    match next {
        '[' => {
            let mut index = start + 2;
            let param_start = index;
            while let Some(&ch) = chars.get(index) {
                if matches!(ch, '\u{30}'..='\u{3f}' | '\u{20}'..='\u{2f}') {
                    index += 1;
                } else {
                    return if matches!(ch, '\u{40}'..='\u{7e}') {
                        let params = &chars[param_start..index];
                        let effect = match ch {
                            'K' if matches!(params, ['1'] | ['2']) => EscapeEffect::EraseLine,
                            'A' => EscapeEffect::CursorUp(csi_count(params)),
                            _ => EscapeEffect::None,
                        };
                        (index + 1, effect)
                    } else {
                        (index, EscapeEffect::None)
                    };
                }
            }
            (index, EscapeEffect::None)
        }
        ']' => {
            let mut index = start + 2;
            while let Some(&ch) = chars.get(index) {
                match ch {
                    '\u{07}' | '\u{9c}' => return (index + 1, EscapeEffect::None),
                    '\u{1b}' if chars.get(index + 1) == Some(&'\\') => {
                        return (index + 2, EscapeEffect::None);
                    }
                    '\n' => return (index, EscapeEffect::None),
                    _ => index += 1,
                }
            }
            (index, EscapeEffect::None)
        }
        'P' | '_' | '^' | 'X' => {
            let mut index = start + 2;
            while let Some(&ch) = chars.get(index) {
                if ch == '\u{9c}' {
                    return (index + 1, EscapeEffect::None);
                }
                if ch == '\u{1b}' && chars.get(index + 1) == Some(&'\\') {
                    return (index + 2, EscapeEffect::None);
                }
                index += 1;
            }
            (index, EscapeEffect::None)
        }
        '\u{28}'..='\u{2f}' => ((start + 3).min(chars.len()), EscapeEffect::None),
        '\u{40}'..='\u{7e}' => (start + 2, EscapeEffect::None),
        _ => (start + 1, EscapeEffect::None),
    }
}

/// Splits `text` before an escape sequence that has not ended yet, or before a
/// trailing `\r` that could be part of a split CRLF or progress-bar overwrite,
/// so cleaning a prefix of the output cannot tear output split across chunks.
pub(crate) fn split_incomplete_escape(text: &str) -> (&str, &str) {
    let mut index = 0;
    while let Some(relative) = text[index..].find('\u{1b}') {
        let start = index + relative;
        match escape_end(text, start) {
            Some(end) => index = end,
            None => return (&text[..start], &text[start..]),
        }
    }
    if text.ends_with('\r') {
        let end = text.len() - 1;
        return (&text[..end], &text[end..]);
    }
    (text, "")
}

/// The byte after the escape sequence starting at `start`, or `None` when the
/// sequence is still open at the end of `text`.
fn escape_end(text: &str, start: usize) -> Option<usize> {
    let (_, next) = text[start + 1..].char_indices().next()?;
    let base = start + 1 + next.len_utf8();
    match next {
        '[' => {
            for (offset, ch) in text[base..].char_indices() {
                match ch {
                    '\u{30}'..='\u{3f}' | '\u{20}'..='\u{2f}' => {}
                    '\u{40}'..='\u{7e}' => return Some(base + offset + ch.len_utf8()),
                    _ => return Some(base + offset),
                }
            }
            None
        }
        ']' => {
            for (offset, ch) in text[base..].char_indices() {
                match ch {
                    '\u{07}' | '\u{9c}' => return Some(base + offset + ch.len_utf8()),
                    '\u{1b}' if text[base + offset + 1..].starts_with('\\') => {
                        return Some(base + offset + 2);
                    }
                    '\n' => return Some(base + offset),
                    _ => {}
                }
            }
            None
        }
        'P' | '_' | '^' | 'X' => {
            for (offset, ch) in text[base..].char_indices() {
                if ch == '\u{9c}' {
                    return Some(base + offset + ch.len_utf8());
                }
                if ch == '\u{1b}' && text[base + offset + 1..].starts_with('\\') {
                    return Some(base + offset + 2);
                }
            }
            None
        }
        '\u{28}'..='\u{2f}' => text[base..].chars().next().map(|ch| base + ch.len_utf8()),
        '\u{40}'..='\u{7e}' => Some(base),
        _ => Some(start + 1),
    }
}

fn collapse_carriage_returns(text: &str) -> String {
    if !text.contains('\r') {
        return text.to_owned();
    }
    let mut output = String::with_capacity(text.len());
    for line in text.split_inclusive('\n') {
        let (content, ending) = if let Some(content) = line.strip_suffix("\r\n") {
            (content, "\r\n")
        } else if let Some(content) = line.strip_suffix('\n') {
            (content, "\n")
        } else {
            (line, "")
        };
        if content.contains('\r') {
            output.push_str(
                content
                    .rsplit('\r')
                    .find(|segment| !segment.is_empty())
                    .unwrap_or(""),
            );
        } else {
            output.push_str(content);
        }
        output.push_str(ending);
    }
    output
}

pub(crate) fn collapse_repeated_lines(text: &str) -> String {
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

fn has_repeated_lines(text: &str) -> bool {
    let mut previous: Option<&str> = None;
    let mut count = 0usize;
    for line in text.split('\n') {
        if !line.is_empty() && previous == Some(line) {
            count += 1;
            if count >= 4 {
                return true;
            }
        } else {
            previous = Some(line);
            count = 1;
        }
    }
    false
}

fn needs_inline_cleanup(text: &str) -> bool {
    needs_sanitizing(text) || has_repeated_lines(text) || has_build_or_test_noise(text)
}

fn has_build_or_test_noise(text: &str) -> bool {
    text.len() >= 1_024
        && (text.contains(" ... ok")
            || text.contains("Compiling ")
            || text.contains("Checking ")
            || text.contains("✔ ")
            || text.contains("✓ ")
            || text.contains(" PASSED")
            || text.contains("ok  \t")
            || text.contains("--- PASS:")
            || text.contains("PASS "))
}

/// The tail of `text` within `max` UTF-8 bytes, on a character boundary.
pub fn tail_bytes(text: &str, max: usize) -> &str {
    if text.len() <= max {
        return text;
    }
    let mut start = text.len() - max;
    while !text.is_char_boundary(start) {
        start += 1;
    }
    &text[start..]
}

/// The head of `text` within `max` UTF-8 bytes, on a character boundary.
fn head_bytes(text: &str, max: usize) -> &str {
    if text.len() <= max {
        return text;
    }
    let mut end = max;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

/// TS `truncatePreview`: the last 2000 lines within 50 KiB.
pub fn truncate_preview(text: &str) -> String {
    truncate_preview_lines(&collapse_repeated_lines(&sanitize(text)))
}

/// Like [`truncate_preview`] without collapsing repeated lines, for
/// shell-input progress output.
pub(crate) fn truncate_preview_uncollapsed(text: &str) -> String {
    truncate_preview_lines(&sanitize(text))
}

/// The head of `text` within `max` UTF-8 bytes, keeping whole lines when one
/// fits; a single oversized line is cut on a character boundary.
fn head_lines(text: &str, max: usize) -> &str {
    if text.len() <= max {
        return text;
    }
    let mut end = max;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    match text[..end].rfind('\n') {
        Some(index) => &text[..=index],
        None => &text[..end],
    }
}

/// The tail of `text` within `max` UTF-8 bytes, keeping whole lines when one
/// fits; a single oversized line is cut on a character boundary.
fn tail_lines(text: &str, max: usize) -> &str {
    if text.len() <= max {
        return text;
    }
    let mut start = text.len() - max;
    while !text.is_char_boundary(start) {
        start += 1;
    }
    match text[start..].find('\n') {
        Some(index) => &text[start + index + 1..],
        None => &text[start..],
    }
}

/// The preview shown after a command's output is written to `output_path`:
/// the first lines and last lines within [`OFFLOAD_PREVIEW_MAX_BYTES`], with
/// a marker naming the omitted bytes and the full file between them.
pub fn format_offload_preview(
    head: &str,
    tail: &str,
    total_bytes: u64,
    output_path: &str,
) -> String {
    let max = OFFLOAD_PREVIEW_MAX_BYTES;
    let marker = |omitted: u64| {
        format!("... ({omitted} bytes omitted; full output saved to {output_path}) ...")
    };
    if total_bytes <= tail.len() as u64 {
        let full = truncate_preview_long_lines(&compact_build_and_test_noise(
            &collapse_repeated_lines(&sanitize(tail)),
        ));
        if full.len() <= max {
            return full;
        }
        let (focus_start, focused) = focused_head_lines(&full, OFFLOAD_HEAD_BYTES);
        let mut head_part = focused.trim_end_matches('\n');
        let reserve = marker(full.len() as u64).len() + 2;
        let mut tail_budget = max.saturating_sub(head_part.len() + reserve);
        if focus_start > 0
            && focus_start.saturating_add(head_part.len()) >= full.len().saturating_sub(tail_budget)
        {
            head_part = head_lines(&full, OFFLOAD_HEAD_BYTES).trim_end_matches('\n');
            tail_budget = max.saturating_sub(head_part.len() + reserve);
        }
        let tail_part = tail_lines(&full, tail_budget);
        let tail_part = tail_part.strip_prefix('\n').unwrap_or(tail_part);
        let shown = head_part.len() + tail_part.len();
        if shown >= full.len() {
            return full;
        }
        let omitted = total_bytes.saturating_sub(shown as u64);
        return assemble_offload_preview(head_part, tail_part, &marker(omitted));
    }
    let head_sanitized = truncate_preview_long_lines(&compact_build_and_test_noise(
        &collapse_repeated_lines(&sanitize(head)),
    ));
    let tail_sanitized = truncate_preview_long_lines(&compact_build_and_test_noise(
        &collapse_repeated_lines(&sanitize(tail)),
    ));
    let (_, focused_head) = focused_head_lines(&head_sanitized, OFFLOAD_HEAD_BYTES);
    let head_part = focused_head.trim_end_matches('\n');
    let reserve = marker(total_bytes).len() + 2;
    let tail_budget = max.saturating_sub(head_part.len() + reserve);
    let tail_part = tail_lines(&tail_sanitized, tail_budget);
    let tail_part = tail_part.strip_prefix('\n').unwrap_or(tail_part);
    let shown = head_part.len() as u64 + tail_part.len() as u64;
    let omitted = total_bytes.saturating_sub(shown);
    assemble_offload_preview(head_part, tail_part, &marker(omitted))
}

/// Picks a failure-focused window when the head starts with low-signal output
/// and a clear error/failure appears later in the same buffer; otherwise falls
/// back to the standard leading lines. Returns `(start_offset, slice)`.
fn focused_head_lines(text: &str, max: usize) -> (usize, &str) {
    if text.len() <= max {
        return (0, text);
    }
    let plain_head = head_lines(text, max);
    if contains_failure_signal(plain_head) {
        return (0, plain_head);
    }
    let mut offset = 0usize;
    let mut line_starts = Vec::new();
    for line in text.split('\n') {
        line_starts.push(offset);
        if contains_failure_signal(line) {
            let context_start = line_starts[line_starts.len().saturating_sub(3)];
            return (context_start, head_lines(&text[context_start..], max));
        }
        offset += line.len() + 1;
    }
    (0, plain_head)
}

fn has_word_token(line: &str, needle: &str) -> bool {
    let bytes = line.as_bytes();
    let nlen = needle.len();
    let mut start = 0usize;
    while let Some(pos) = line[start..].find(needle) {
        let abs = start + pos;
        let before_ok = abs == 0 || {
            let b = bytes[abs - 1];
            !(b.is_ascii_alphanumeric() || b == b'_')
        };
        let after = abs + nlen;
        let after_ok = after == bytes.len() || {
            let b = bytes[after];
            !(b.is_ascii_alphanumeric() || b == b'_')
        };
        if before_ok && after_ok {
            return true;
        }
        start = abs + nlen;
    }
    false
}

fn line_has_failure_signal(line: &str) -> bool {
    let trimmed = line.trim_start();
    line.contains("error[")
        || line.contains("error:")
        || line.contains("error TS")
        || line.contains("ERROR:")
        || line.contains("ERROR collecting")
        || line.contains("[ERROR]")
        || line.contains("Error:")
        || line.contains("SyntaxError")
        || line.contains("TypeError")
        || line.contains("ReferenceError")
        || line.contains("RangeError")
        || line.contains("AssertionError")
        || line.contains("ValueError")
        || line.contains("KeyError")
        || line.contains("AttributeError")
        || line.contains("ImportError")
        || line.contains("ModuleNotFoundError")
        || line.contains("RuntimeError")
        || line.contains("NameError")
        || line.contains("IndexError")
        || line.contains("CMake Error")
        || line.contains("Compilation failed")
        || line.contains("Cannot find module")
        || line.contains("command not found")
        || line.contains("No such file or directory")
        || line.contains("Permission denied")
        || line.contains("ERR!")
        || line.contains("ERR_")
        || line.contains("Build failed")
        || line.contains("BUILD FAILED")
        || line.contains("fatal:")
        || line.contains("fatal error:")
        || line.contains("undefined reference")
        || line.contains("Exception in thread")
        || has_word_token(line, "FAIL")
        || has_word_token(line, "FAILED")
        || line.contains("× ")
        || line.contains("✕ ")
        || line.contains("● ")
        || line.contains("panicked at")
        || line.contains("panic:")
        || line.contains("Traceback (most recent")
        || trimmed.starts_with("E       ")
        || trimmed.starts_with("___ ")
}

fn contains_failure_signal(text: &str) -> bool {
    text.lines().any(line_has_failure_signal)
}

/// Extracts up to 5 concise, unique high-signal error lines from long failing
/// command output so the root error is surfaced immediately without scrolling.
pub(crate) fn extract_failure_highlights(text: &str) -> Vec<String> {
    const MAX_HIGHLIGHTS: usize = 5;
    const MAX_LINE_CHARS: usize = 160;
    let mut highlights = Vec::new();
    for raw in text.lines() {
        let trimmed = raw.trim();
        if trimmed.is_empty() || !contains_failure_signal(trimmed) {
            continue;
        }
        let clipped: String = trimmed.chars().take(MAX_LINE_CHARS).collect();
        if !highlights.iter().any(|existing| existing == &clipped) {
            highlights.push(clipped);
            if highlights.len() >= MAX_HIGHLIGHTS {
                break;
            }
        }
    }
    highlights
}

/// Compacts high-volume build progress (`Compiling`/`Checking`/`Downloading`)
/// and long runs of passing test lines while keeping every warning, error,
/// failure, stack trace, and summary line intact.
pub(crate) fn compact_build_and_test_noise(text: &str) -> String {
    if text.len() < 1_024 {
        return text.to_owned();
    }
    let trailing_newline = text.ends_with('\n');
    let mut lines: Vec<&str> = text.split('\n').collect();
    if trailing_newline {
        lines.pop();
    }
    let mut out: Vec<String> = Vec::with_capacity(lines.len());
    let mut index = 0usize;
    while index < lines.len() {
        if is_build_progress_line(lines[index]) {
            let start = index;
            while index < lines.len() && is_build_progress_line(lines[index]) {
                index += 1;
            }
            let count = index - start;
            if count >= 4 {
                out.push(lines[start].to_owned());
                out.push(format!("... ({} build progress lines omitted)", count - 2));
                out.push(lines[index - 1].to_owned());
            } else {
                out.extend(lines[start..index].iter().map(|line| (*line).to_owned()));
            }
            continue;
        }
        if is_passing_test_line(lines[index]) {
            let start = index;
            while index < lines.len() && is_passing_test_line(lines[index]) {
                index += 1;
            }
            let count = index - start;
            if count > 15 {
                for line in &lines[start..start + 3] {
                    out.push((*line).to_owned());
                }
                out.push(format!("... ({} passing tests omitted)", count - 5));
                for line in &lines[index - 2..index] {
                    out.push((*line).to_owned());
                }
            } else {
                out.extend(lines[start..index].iter().map(|line| (*line).to_owned()));
            }
            continue;
        }
        out.push(lines[index].to_owned());
        index += 1;
    }
    let mut result = out.join("\n");
    if trailing_newline {
        result.push('\n');
    }
    result
}

fn is_build_progress_line(line: &str) -> bool {
    let trimmed = line.trim_start();
    const PREFIXES: &[&str] = &[
        "Compiling ",
        "Checking ",
        "Downloading ",
        "Downloaded ",
        "Fresh ",
        "Locking ",
        "Updating ",
        "Fetching ",
    ];
    PREFIXES.iter().any(|prefix| trimmed.starts_with(prefix))
}

fn is_passing_test_line(line: &str) -> bool {
    let trimmed = line.trim_start();
    (trimmed.starts_with("test ") && trimmed.ends_with(" ... ok"))
        || trimmed.starts_with("✔ ")
        || trimmed.starts_with("✓ ")
        || trimmed.starts_with("--- PASS:")
        || trimmed.starts_with("PASS ")
        || trimmed.starts_with("ok  \t")
        || trimmed.starts_with("ok \t")
        || (trimmed.contains(" PASSED")
            && !trimmed.contains("FAILED")
            && !trimmed.contains("ERROR"))
}

/// Conservatively detects when the tail of a command's output ends on an
/// interactive confirmation or credential prompt that will never be answered
/// when stdin is non-interactive (`/dev/null`) or unattended.
pub(crate) fn looks_like_interactive_prompt(tail: &str) -> Option<&'static str> {
    let cleaned = sanitize(tail);
    let last_line = cleaned
        .lines()
        .rev()
        .map(str::trim)
        .find(|line| !line.is_empty())?;
    if last_line.len() > 160 {
        return None;
    }
    let lower = last_line.to_ascii_lowercase();
    let trimmed_yn = lower.trim_end_matches([' ', '\t', ':', '?', '.']);
    if trimmed_yn.ends_with("[y/n]")
        || trimmed_yn.ends_with("(y/n)")
        || trimmed_yn.ends_with("(yes/no)")
        || trimmed_yn.ends_with("[yes/no]")
    {
        return Some("confirmation prompt ([y/n])");
    }
    if lower.contains("press any key") || lower.contains("press enter to continue") {
        return Some("press-any-key prompt");
    }
    if lower.contains("(use arrow keys)") || lower.contains("select an option") {
        return Some("interactive TUI menu");
    }
    if (lower.ends_with(':') || lower.ends_with('?'))
        && !lower.contains("no passphrase")
        && !lower.contains("without passphrase")
        && (lower.contains("passphrase")
            || lower.ends_with("password:")
            || lower.contains("enter password"))
    {
        return Some("password/passphrase prompt");
    }
    if (lower.starts_with("overwrite ") || lower.contains("do you want to continue") || lower.contains("are you sure you want to continue") || lower.contains("proceed?"))
        && (lower.ends_with('?') || lower.ends_with(']'))
    {
        return Some("confirmation prompt");
    }
    None
}

const MAX_INLINE_LINE_BYTES: usize = 4_000;

fn truncate_inline_long_lines(text: &str) -> String {
    if text
        .split('\n')
        .all(|line| line.len() <= MAX_INLINE_LINE_BYTES)
    {
        return text.to_owned();
    }
    text.split('\n')
        .map(|line| {
            if line.len() <= MAX_INLINE_LINE_BYTES {
                return line.to_owned();
            }
            let omitted = line.len().saturating_sub(MAX_INLINE_LINE_BYTES);
            let marker = format!(" [... {omitted} bytes omitted in long line ...] ");
            let available = MAX_INLINE_LINE_BYTES.saturating_sub(marker.len());
            let head = head_bytes(line, available / 2);
            let tail = tail_bytes(line, available.saturating_sub(head.len()));
            format!("{head}{marker}{tail}")
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// A single minified/very long line must not crowd the rest of an offload
/// preview out of the head/tail budget: cut each such line in the middle.
fn truncate_preview_long_lines(text: &str) -> String {
    const MAX_LINE_BYTES: usize = 2_000;
    if text.split('\n').all(|line| line.len() <= MAX_LINE_BYTES) {
        return text.to_owned();
    }
    let truncated = text
        .split('\n')
        .map(|line| {
            if line.len() <= MAX_LINE_BYTES {
                return line.to_owned();
            }
            let marker = "[...]";
            let available = MAX_LINE_BYTES.saturating_sub(marker.len());
            let head = head_bytes(line, available / 2);
            let tail = tail_bytes(line, available.saturating_sub(head.len()));
            format!("{head}{marker}{tail}")
        })
        .collect::<Vec<_>>()
        .join("\n");
    truncated
}

fn assemble_offload_preview(head_part: &str, tail_part: &str, marker: &str) -> String {
    let mut preview = String::new();
    if !head_part.is_empty() {
        preview.push_str(head_part);
        preview.push('\n');
    }
    preview.push_str(marker);
    if !tail_part.is_empty() {
        preview.push('\n');
        preview.push_str(tail_part);
    }
    preview
}

fn truncate_preview_lines(sanitized: &str) -> String {
    if sanitized.is_empty() {
        return String::new();
    }
    let lines: Vec<&str> = sanitized.split('\n').collect();
    let tail = &lines[lines.len().saturating_sub(OUTPUT_PREVIEW_MAX_LINES)..];
    let joined = tail.join("\n");
    if joined.len() <= OUTPUT_PREVIEW_MAX_BYTES {
        return joined;
    }
    if tail.len() == 1 || (tail.len() == 2 && tail[1].is_empty()) {
        let suffix = if tail.len() == 2 { "\n" } else { "" };
        return format!(
            "{}{suffix}",
            tail_bytes(tail[0], OUTPUT_PREVIEW_MAX_BYTES - suffix.len())
        );
    }
    let (mut low, mut high) = (0, tail.len() - 1);
    while low < high {
        let middle = (low + high) / 2;
        if tail[middle..].join("\n").len() <= OUTPUT_PREVIEW_MAX_BYTES {
            high = middle;
        } else {
            low = middle + 1;
        }
    }
    let joined = tail[low..].join("\n");
    tail_bytes(&joined, OUTPUT_PREVIEW_MAX_BYTES).to_owned()
}

const FIRST_FAILURE_EXCERPT_MAX_BYTES: usize = 3_072;

/// Merged canonical output of one command, inline until it outgrows the
/// budget, then in the output file (TS `ExecOutputCapture`).
struct Capture {
    path: PathBuf,
    inline: String,
    inline_units: usize,
    preview: String,
    head: String,
    head_full: bool,
    last_output_at: Instant,
    partial_line: String,
    recent_lines: std::collections::VecDeque<String>,
    first_failure_excerpt: Option<String>,
    first_failure_excerpt_full: bool,
    inline_cleanup_at: Option<u64>,
    file: Option<tokio::fs::File>,
    file_bytes: u64,
    output_bytes: u64,
    truncated: bool,
    failure: Option<String>,
}
impl Capture {
    fn track_failure_window(&mut self, text: &str) {
        if let Some(excerpt) = self.first_failure_excerpt.as_mut() {
            if !self.first_failure_excerpt_full {
                let remaining = FIRST_FAILURE_EXCERPT_MAX_BYTES.saturating_sub(excerpt.len());
                let cleaned = sanitize(text);
                let chunk = head_bytes(&cleaned, remaining);
                excerpt.push_str(chunk);
                if chunk.len() < cleaned.len() || excerpt.len() >= FIRST_FAILURE_EXCERPT_MAX_BYTES {
                    self.first_failure_excerpt_full = true;
                }
            }
            return;
        }
        let cleaned = sanitize(text);
        self.partial_line.push_str(&cleaned);
        while let Some(nl) = self.partial_line.find('\n') {
            let line = self.partial_line[..nl].to_owned();
            self.partial_line.drain(..=nl);
            if contains_failure_signal(&line) {
                let mut excerpt = String::with_capacity(FIRST_FAILURE_EXCERPT_MAX_BYTES.min(1024));
                for prev in &self.recent_lines {
                    excerpt.push_str(prev);
                    excerpt.push('\n');
                }
                excerpt.push_str(&line);
                excerpt.push('\n');
                if excerpt.len() >= FIRST_FAILURE_EXCERPT_MAX_BYTES {
                    self.first_failure_excerpt_full = true;
                } else if !self.partial_line.is_empty() {
                    let remaining = FIRST_FAILURE_EXCERPT_MAX_BYTES - excerpt.len();
                    let chunk = head_bytes(&self.partial_line, remaining);
                    excerpt.push_str(chunk);
                    if chunk.len() < self.partial_line.len()
                        || excerpt.len() >= FIRST_FAILURE_EXCERPT_MAX_BYTES
                    {
                        self.first_failure_excerpt_full = true;
                    }
                }
                self.first_failure_excerpt = Some(excerpt);
                self.recent_lines.clear();
                self.partial_line.clear();
                return;
            }
            if self.recent_lines.len() >= 3 {
                self.recent_lines.pop_front();
            }
            let clipped = head_bytes(&line, 240).to_owned();
            self.recent_lines.push_back(clipped);
        }
        if self.partial_line.len() > 1_024 {
            let keep = tail_bytes(&self.partial_line, 512).to_owned();
            self.partial_line = keep;
        }
    }
    fn cleaned_inline_candidate(&self) -> String {
        let (prefix, trailing) = split_incomplete_escape(&self.inline);
        let mut candidate =
            compact_build_and_test_noise(&collapse_repeated_lines(&sanitize(prefix)));
        candidate.push_str(trailing);
        candidate
    }
    async fn clean_inline(&mut self) -> io::Result<()> {
        // Never mutate raw `self.inline` in place: if subsequent chunks spill
        // to the `.log` file, the file on disk must preserve intact raw bytes.
        const MAX_RAW_INLINE_BYTES: usize = 256 * 1024;
        if self.inline.len() > MAX_RAW_INLINE_BYTES {
            return self.create_file().await;
        }
        let candidate = self.cleaned_inline_candidate();
        let candidate_units = candidate.encode_utf16().count();
        if candidate_units <= INLINE_OUTPUT_CHAR_LIMIT {
            Ok(())
        } else {
            self.create_file().await
        }
    }
    async fn settle_inline(&mut self) -> io::Result<()> {
        if self.file.is_some() {
            return Ok(());
        }
        const MAX_RAW_INLINE_BYTES: usize = 256 * 1024;
        let exceeds_chars = self.inline_units > INLINE_OUTPUT_CHAR_LIMIT;
        let exceeds_line = self
            .inline
            .split('\n')
            .any(|line| line.len() > MAX_INLINE_LINE_BYTES);
        if !exceeds_chars && !exceeds_line {
            return Ok(());
        }
        if !needs_inline_cleanup(&self.inline) || self.inline.len() > MAX_RAW_INLINE_BYTES {
            return self.create_file().await;
        }
        // Check cleaned width/length on a non-mutating candidate so `\r` progress
        // bars and ANSI noise on short outputs stay inline while raw bytes remain
        // intact if offloading is still required.
        self.inline_cleanup_at = Some(self.output_bytes);
        let candidate = self.cleaned_inline_candidate();
        if candidate.encode_utf16().count() > INLINE_OUTPUT_CHAR_LIMIT
            || candidate
                .split('\n')
                .any(|line| line.len() > MAX_INLINE_LINE_BYTES)
        {
            self.create_file().await?;
        }
        Ok(())
    }
    async fn process(&mut self, text: &str) -> io::Result<()> {
        self.output_bytes += text.len() as u64;
        self.last_output_at = Instant::now();
        self.track_failure_window(text);
        if !self.head_full {
            let remaining = OFFLOAD_HEAD_BYTES.saturating_sub(self.head.len());
            let chunk = head_bytes(text, remaining);
            self.head.push_str(chunk);
            if chunk.len() < text.len() || self.head.len() >= OFFLOAD_HEAD_BYTES {
                self.head_full = true;
            }
        }
        if self.file.is_none() {
            self.inline.push_str(text);
            self.inline_units += text.encode_utf16().count();
            if self.inline_units > INLINE_OUTPUT_CHAR_LIMIT {
                if needs_inline_cleanup(&self.inline) {
                    let throttled = self.inline_cleanup_at.is_some_and(|at| {
                        self.output_bytes.saturating_sub(at) < INLINE_CLEANUP_INTERVAL
                    });
                    if throttled {
                        return Ok(());
                    } else {
                        self.inline_cleanup_at = Some(self.output_bytes);
                        self.clean_inline().await?;
                    }
                } else {
                    self.create_file().await?;
                }
            }
            return Ok(());
        }
        self.append(text).await
    }
    async fn create_file(&mut self) -> io::Result<()> {
        if self.file.is_some() {
            return Ok(());
        }
        let initial = head_bytes(&self.inline, OUTPUT_FILE_BYTE_LIMIT as usize);
        let mut directory = tokio::fs::DirBuilder::new();
        directory.recursive(true);
        #[cfg(unix)]
        directory.mode(0o700);
        directory
            .create(self.path.parent().expect("output file has a directory"))
            .await?;
        let mut options = tokio::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        options.mode(0o600);
        let mut file = options.open(&self.path).await?;
        tokio::io::AsyncWriteExt::write_all(&mut file, initial.as_bytes()).await?;
        self.file_bytes = initial.len() as u64;
        if initial.len() < self.inline.len() {
            self.truncated = true;
        }
        self.file = Some(file);
        self.inline = String::new();
        self.inline_units = 0;
        Ok(())
    }
    async fn append(&mut self, text: &str) -> io::Result<()> {
        if self.truncated {
            return Ok(());
        }
        let remaining = OUTPUT_FILE_BYTE_LIMIT.saturating_sub(self.file_bytes);
        if remaining == 0 {
            self.truncated = true;
            return Ok(());
        }
        let writable = head_bytes(text, remaining as usize);
        if !writable.is_empty() {
            let file = self.file.as_mut().expect("appending needs the file");
            tokio::io::AsyncWriteExt::write_all(file, writable.as_bytes()).await?;
            self.file_bytes += writable.len() as u64;
        }
        if writable.len() < text.len() {
            self.truncated = true;
        }
        Ok(())
    }
    fn output_path(&self) -> Option<String> {
        self.file
            .as_ref()
            .map(|_| self.path.to_string_lossy().into_owned())
    }
}

/// Appends `text` to the bounded output tail that [`truncate_preview`] reads:
/// past twice the preview budget, only the last part from a line start stays.
pub fn capture_preview(preview: &mut String, text: &str) {
    preview.push_str(text);
    if preview.len() > PREVIEW_BUFFER_HEADROOM_BYTES {
        let keep = tail_bytes(preview, PREVIEW_BUFFER_HEADROOM_BYTES);
        let keep = keep
            .find('\n')
            .filter(|index| index + 1 < keep.len())
            .map_or(keep, |index| &keep[index + 1..]);
        *preview = keep.to_owned();
    }
}

/// Where [`pump`] delivers the decoded text of a pipe, in read order.
pub trait OutputSink: Send + Sync {
    fn push(&self, text: &str) -> impl Future<Output = ()> + Send;
}

pub(super) struct Output {
    capture: Mutex<Capture>,
    /// Cancelled when the capture failed; the command is then terminated.
    failed: CancellationToken,
}
impl Output {
    pub(super) async fn preview(&self) -> String {
        truncate_preview(&self.capture.lock().await.preview)
    }
    async fn offload_preview(&self) -> String {
        let capture = self.capture.lock().await;
        format_offload_preview(
            &capture.head,
            &capture.preview,
            capture.output_bytes,
            &capture.path.to_string_lossy(),
        )
    }
}
impl OutputSink for Output {
    async fn push(&self, text: &str) {
        if text.is_empty() {
            return;
        }
        let mut capture = self.capture.lock().await;
        capture_preview(&mut capture.preview, text);
        if capture.failure.is_some() {
            return;
        }
        if let Err(error) = capture.process(text).await {
            capture.failure = Some(error.to_string());
            self.failed.cancel();
        }
    }
}

/// Reads one pipe through its own [`Decoder`] until EOF, a read error, or
/// [`EXIT_STDIO_GRACE`] of reading after `stop` (the root exited) fires.
pub async fn pump(
    mut pipe: impl tokio::io::AsyncRead + Unpin,
    output: Arc<impl OutputSink>,
    stop: CancellationToken,
) {
    let mut decoder = Decoder::default();
    let mut buffer = vec![0; 16 * 1024];
    let mut drain_deadline: Option<Instant> = None;
    loop {
        let draining = stop.is_cancelled();
        let read = if draining {
            let deadline = *drain_deadline.get_or_insert_with(|| Instant::now() + EXIT_STDIO_GRACE);
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                break;
            }
            match tokio::time::timeout(remaining, pipe.read(&mut buffer)).await {
                Ok(read) => read,
                Err(_) => break,
            }
        } else {
            tokio::select! {
                read = pipe.read(&mut buffer) => read,
                _ = stop.cancelled() => continue,
            }
        };
        match read {
            Ok(0) | Err(_) => break,
            Ok(count) => {
                let text = decoder.write(&buffer[..count]);
                output.push(&text).await;
            }
        }
    }
    output.push(&decoder.end()).await;
}

/// What ended the wait for a running command.
pub(super) enum Observed {
    Exited(ExitStatus),
    TimedOut,
    OutputFailed,
}

/// Summary of a settled command's output.
struct Settled {
    output_path: Option<String>,
    output_bytes: u64,
    truncated: bool,
    preview: String,
    inline: String,
    failure: Option<String>,
    failure_highlights: Vec<String>,
    idle_ms: u64,
}
impl Settled {
    /// The output text that the result shows.
    fn shown(&self) -> &str {
        match self.output_path {
            Some(_) => &self.preview,
            None => &self.inline,
        }
    }
}

/// A started command: its process tree, the pipe readers and the output.
/// One owner at a time; moved from the handler to the supervising task.
pub struct ExecProcess {
    tree: ProcessTree,
    pub(super) output: Arc<Output>,
    pumps: Vec<JoinHandle<()>>,
    stop_pumps: CancellationToken,
    started: Instant,
    deadline: Option<Instant>,
    /// Set when HostPlatform sandboxed the command.
    isolation: Option<Isolation>,
}
impl Drop for ExecProcess {
    fn drop(&mut self) {
        self.stop_pumps.cancel();
        for handle in self.pumps.drain(..) {
            handle.abort();
        }
    }
}
impl ExecProcess {
    /// Waits for the root exit, the total deadline or an output failure;
    /// cancel safe, terminates nothing. An exit already there wins.
    pub(super) async fn next(&mut self) -> io::Result<Observed> {
        let deadline = self.deadline;
        tokio::select! {
            biased;
            status = self.tree.wait() => status.map(Observed::Exited),
            _ = async { tokio::time::sleep_until(deadline.expect("guarded")).await },
                if deadline.is_some() => Ok(Observed::TimedOut),
            _ = self.output.failed.cancelled() => Ok(Observed::OutputFailed),
        }
    }
    pub(super) async fn terminate(&mut self) -> io::Result<()> {
        self.tree.terminate().await
    }
    async fn ensure_file(&self) -> Result<String, String> {
        let mut capture = self.output.capture.lock().await;
        if let Some(failure) = &capture.failure {
            return Err(failure.clone());
        }
        match capture.create_file().await {
            Ok(()) => Ok(capture.path.to_string_lossy().into_owned()),
            Err(error) => {
                let error = error.to_string();
                capture.failure = Some(error.clone());
                Err(error)
            }
        }
    }
    /// Starts the bounded pipe drain and waits for output writes to finish.
    async fn close(&mut self) -> Settled {
        self.stop_pumps.cancel();
        futures_util::future::join_all(std::mem::take(&mut self.pumps)).await;
        let mut capture = self.output.capture.lock().await;
        if let Err(error) = capture.settle_inline().await
            && capture.failure.is_none()
        {
            capture.failure = Some(error.to_string());
        }
        if let Some(file) = capture.file.as_mut()
            && let Err(error) = tokio::io::AsyncWriteExt::flush(file).await
            && capture.failure.is_none()
        {
            capture.failure = Some(error.to_string());
        }
        let output_path = capture.output_path();
        let effective_head = match capture.first_failure_excerpt.as_deref() {
            Some(excerpt) if !contains_failure_signal(&sanitize(&capture.head)) => excerpt,
            _ => capture.head.as_str(),
        };
        let preview = match &output_path {
            Some(path) => {
                format_offload_preview(effective_head, &capture.preview, capture.output_bytes, path)
            }
            None => truncate_preview(&capture.preview),
        };
        let mut failure_highlights = capture
            .first_failure_excerpt
            .as_deref()
            .map(extract_failure_highlights)
            .unwrap_or_default();
        if failure_highlights.len() < 5 {
            let tail_clean = sanitize(&capture.preview);
            for line in extract_failure_highlights(&tail_clean) {
                if !failure_highlights.iter().any(|existing| existing == &line) {
                    failure_highlights.push(line);
                    if failure_highlights.len() >= 5 {
                        break;
                    }
                }
            }
        }
        let idle_ms = capture.last_output_at.elapsed().as_millis() as u64;
        Settled {
            output_path,
            output_bytes: capture.output_bytes,
            truncated: capture.truncated,
            preview,
            inline: capture.inline.clone(),
            failure: capture.failure.clone(),
            failure_highlights,
            idle_ms,
        }
    }
    /// Terminates, reaps and closes a process nobody will own. Preserve the
    /// failure and partial output if termination could not be confirmed.
    pub(super) async fn abandon(mut self) -> Result<(), Box<ToolResult>> {
        let terminated = self.terminate().await;
        let settled = self.close().await;
        terminated.map_err(|error| Box::new(terminate_failed(&error, &settled)))
    }
    fn wall_time_ms(&self) -> u64 {
        self.started.elapsed().as_millis() as u64
    }
    /// Adds HostPlatform's note to a failed command's `note` when the command
    /// was sandboxed and its output shows a typical denial.
    fn failure_note(&self, note: String, settled: &Settled) -> String {
        let isolation = self.isolation.as_ref();
        match isolation.and_then(|isolation| isolation.failure_hint(settled.shown())) {
            Some(hint) => format!("{note}\n\n{hint}"),
            None => note,
        }
    }

    fn format_exit_failure_note(&self, exit: ExitStatus, settled: &Settled) -> String {
        let mut base = match exit.code() {
            Some(127) => {
                "Command exited with code 127 (command not found: verify binary name, PATH, or package runner prefix).".to_owned()
            }
            Some(126) => {
                "Command exited with code 126 (permission denied or target is not executable).".to_owned()
            }
            Some(124) => {
                "Command exited with code 124 (timed out: consider scoping tests/checks or raising timeout).".to_owned()
            }
            Some(137) => {
                "Command exited with code 137 (killed via SIGKILL, often OOM or external termination).".to_owned()
            }
            Some(139) => {
                "Command exited with code 139 (segmentation fault / SIGSEGV).".to_owned()
            }
            Some(code) => format!("Command exited with code {code}."),
            None => exit_failure_summary(exit),
        };
        let shown_len = settled.shown().len();
        if (settled.output_path.is_some() || shown_len > 1_200)
            && !settled.failure_highlights.is_empty()
        {
            base.push_str("\nKey failure lines:\n- ");
            base.push_str(&settled.failure_highlights.join("\n- "));
        }
        self.failure_note(base, settled)
    }

    fn format_timeout_note(&self, settled: &Settled, timeout_ms: Option<u64>) -> String {
        let wall_s = (self.wall_time_ms() as f64 / 1000.0).max(0.1);
        let limit_note = timeout_ms
            .map(|ms| format!(" after {wall_s:.1}s (limit {:.0}s)", ms as f64 / 1000.0))
            .unwrap_or_else(|| format!(" after {wall_s:.1}s"));
        let diagnosis = if settled.output_bytes == 0 {
            "Produced 0 bytes of output — likely waiting on interactive stdin, a lock, or a hung network call."
        } else if settled.idle_ms >= 5_000 {
            "Stopped producing output before timing out — likely hung on a deadlock, interactive prompt, or long-running server."
        } else {
            "Still producing output at timeout — consider scoping tests/checks or increasing timeoutMs / using runInBackground."
        };
        let mut note = format!("Command timed out.{limit_note}. {diagnosis}");
        if !settled.failure_highlights.is_empty() {
            note.push_str("\nKey failure lines:\n- ");
            note.push_str(&settled.failure_highlights.join("\n- "));
        }
        note
    }

    /// Supervises a background command until it ends or `cancel` fires; the
    /// tree is released before the result is returned.
    pub(super) async fn finish_background(
        mut self,
        task_id: &str,
        cancel: CancellationToken,
        file_reads: Option<(Arc<super::FileReads>, PathBuf)>,
        detect_interactive_stall: bool,
    ) -> (ExecStatus, ToolResult) {
        let stall_output = self.output.clone();
        let interactive_stall = async move {
            if !detect_interactive_stall {
                std::future::pending::<&'static str>().await
            } else {
                const PROMPT_IDLE_THRESHOLD: Duration = Duration::from_secs(15);
                const POLL_INTERVAL: Duration = Duration::from_secs(2);
                tokio::time::sleep(PROMPT_IDLE_THRESHOLD).await;
                loop {
                    let prompt_match = {
                        let capture = stall_output.capture.lock().await;
                        if capture.last_output_at.elapsed() >= PROMPT_IDLE_THRESHOLD {
                            looks_like_interactive_prompt(&capture.preview)
                        } else {
                            None
                        }
                    };
                    if let Some(kind) = prompt_match {
                        return kind;
                    }
                    tokio::time::sleep(POLL_INTERVAL).await;
                }
            }
        };
        let mut stalled_prompt: Option<&'static str> = None;
        let observed = tokio::select! {
            biased;
            observed = self.next() => observed.map(Some),
            _ = cancel.cancelled() => Ok(None),
            kind = interactive_stall => {
                stalled_prompt = Some(kind);
                Ok(None)
            }
        };
        let mut unterminated = None;
        let exit = match &observed {
            Ok(Some(Observed::Exited(status))) => Some(*status),
            _ => {
                if let Err(error) = self.terminate().await {
                    tracing::warn!(%error, task_id, "background exec termination failed");
                    unterminated = Some(error);
                }
                None
            }
        };
        let settled = self.close().await;
        let (status, summary, name) = match (&observed, exit) {
            _ if let Some(error) = &unterminated => (
                ExecStatus::Failed,
                format!("Command could not be terminated: {error}"),
                "failed",
            ),
            _ if settled.failure.is_some() => (
                ExecStatus::Failed,
                format!(
                    "exec output offload failed: {}",
                    settled.failure.as_deref().unwrap_or_default()
                ),
                "failed",
            ),
            _ if let Some(prompt_kind) = stalled_prompt => (
                ExecStatus::Failed,
                format!(
                    "Command stopped early after waiting 15s+ on an interactive {prompt_kind} with non-interactive stdin (/dev/null). Re-run with non-interactive flags (e.g. -y, --yes, --force, or CI=1)."
                ),
                "failed",
            ),
            (Err(error), _) => (
                ExecStatus::Failed,
                format!("exec process wait failed: {error}"),
                "failed",
            ),
            (Ok(None), _) => (
                ExecStatus::Cancelled,
                "Command cancelled by user.".into(),
                "cancelled",
            ),
            (Ok(Some(Observed::TimedOut)), _) => (
                ExecStatus::Failed,
                self.format_timeout_note(&settled, None),
                "timed_out",
            ),
            (_, Some(status)) if status.success() => (
                ExecStatus::Completed,
                "Command completed.".into(),
                "completed",
            ),
            (_, Some(status)) => (ExecStatus::Failed, exit_failure_summary(status), "failed"),
            (_, None) => (
                ExecStatus::Failed,
                "Command failed without an exit code.".into(),
                "failed",
            ),
        };
        let mut note = match exit {
            Some(status) if !status.success() && settled.failure.is_none() => {
                self.format_exit_failure_note(status, &settled)
            }
            _ => summary.clone(),
        };
        if status != ExecStatus::Cancelled
            && unterminated.is_none()
            && settled.failure.is_none()
            && let Some((reads, cwd)) = file_reads
        {
            let externally_changed = reads.externally_modified_paths(&cwd).await;
            if !externally_changed.is_empty() {
                note.push_str(&format!(
                    "\n[Files modified on disk during command (re-read before editing): {}]",
                    externally_changed.join(", ")
                ));
            }
        }
        let mut structured = object(json!({
            "type": "finished",
            "status": name,
            "taskId": task_id,
            "outputBytes": settled.output_bytes,
            "outputTruncated": settled.truncated,
            "timedOut": name == "timed_out",
            "summary": summary,
        }));
        if stalled_prompt.is_some() {
            structured.insert("code".into(), "exec_interactive_stall".into());
        }
        if let Some(path) = &settled.output_path {
            structured.insert("outputPath".into(), path.clone().into());
        }
        insert_exit(&mut structured, exit);
        let content = match &settled.output_path {
            Some(path) => file_backed_content(
                path,
                settled.output_bytes,
                settled.truncated,
                &settled.preview,
                Some(&note),
            ),
            None => note,
        };
        let result = ToolResult {
            structured_content: Some(structured),
            is_error: (status != ExecStatus::Completed).then_some(true),
            ..ToolResult::text(content)
        };
        (status, result)
    }
}

fn insert_exit(structured: &mut JsonObject, exit: Option<ExitStatus>) {
    let Some(status) = exit else { return };
    if let Some(code) = status.code() {
        structured.insert("exitCode".into(), code.into());
    }
    if let Some(signal) = signal_name(status) {
        structured.insert("signal".into(), signal.into());
    }
}

/// The name of the signal that ended a process, as `exec` reports it.
#[cfg(unix)]
pub fn signal_name(status: ExitStatus) -> Option<String> {
    use std::os::unix::process::ExitStatusExt;
    let signal = status.signal()?;
    let name = match signal {
        libc::SIGHUP => "SIGHUP",
        libc::SIGINT => "SIGINT",
        libc::SIGQUIT => "SIGQUIT",
        libc::SIGILL => "SIGILL",
        libc::SIGTRAP => "SIGTRAP",
        libc::SIGABRT => "SIGABRT",
        libc::SIGBUS => "SIGBUS",
        libc::SIGFPE => "SIGFPE",
        libc::SIGKILL => "SIGKILL",
        libc::SIGUSR1 => "SIGUSR1",
        libc::SIGSEGV => "SIGSEGV",
        libc::SIGUSR2 => "SIGUSR2",
        libc::SIGPIPE => "SIGPIPE",
        libc::SIGALRM => "SIGALRM",
        libc::SIGTERM => "SIGTERM",
        _ => return Some(format!("SIG{signal}")),
    };
    Some(name.into())
}
#[cfg(windows)]
pub fn signal_name(_: ExitStatus) -> Option<String> {
    None
}

fn exit_failure_summary(status: ExitStatus) -> String {
    if let Some(code) = status.code() {
        return format!("Command exited with code {code}.");
    }
    match signal_name(status) {
        Some(signal) => format!("Command terminated by signal {signal}."),
        None => "Command failed without an exit code.".into(),
    }
}

fn file_backed_content(
    path: &str,
    bytes: u64,
    truncated: bool,
    preview: &str,
    note: Option<&str>,
) -> String {
    let mut lines = vec![
        format!("Output saved to: {path}"),
        format!("Output bytes: {bytes}"),
    ];
    if truncated {
        lines.push(format!(
            "Output file truncated at {OUTPUT_FILE_BYTE_LIMIT} bytes."
        ));
    }
    if let Some(note) = note {
        lines.push(note.into());
    }
    lines.extend(["".into(), "Preview:".into(), preview.into()]);
    lines.join("\n")
}

fn append_note(content: &str, note: Option<&str>) -> String {
    match note {
        None => content.into(),
        Some(note) if content.is_empty() => note.into(),
        Some(note) => format!("{content}\n\n{note}"),
    }
}

fn running_content(reason: &str, task_id: &str, output_path: &str, preview: &str) -> String {
    [
        reason,
        &format!("Task ID: {task_id}"),
        &format!("Output: {output_path}"),
        "Stop with exec_stop({\"taskId\":\"<Task ID>\"}); this is not a Collaboration agentId.",
        "",
        "Preview:",
        preview,
    ]
    .join("\n")
}

fn offload_failed(reason: &str) -> ToolResult {
    failed(
        format!("exec output offload failed: {reason}"),
        "exec_output_offload_failed",
    )
}

/// The recovery `exec/ended` of a task whose owner restarted (§8.5).
pub(super) fn recovered_result(task_id: &str, output_path: &str) -> ToolResult {
    ToolResult {
        structured_content: Some(object(json!({
            "type": "finished",
            "status": "failed",
            "taskId": task_id,
            "outputPath": output_path,
        }))),
        ..ToolResult::error(format!(
            "Background task {task_id} did not survive a restart of its owner; its final result is unknown. Output so far: {output_path}."
        ))
    }
}

/// Model-visible request facts reused by every result of one call.
struct Call<'a> {
    task_id: String,
    command: &'a str,
    cwd: String,
    timeout_ms: i64,
}
impl Call<'_> {
    fn structured(&self, fields: Value) -> JsonObject {
        let mut structured = object(json!({
            "taskId": self.task_id,
            "command": self.command,
            "cwd": self.cwd,
            "chunkId": self.task_id,
        }));
        structured.extend(object(fields));
        structured
    }
}

/// Executes one `exec` call on the branch of `context`; `cancel` covers the
/// call and the unloading of WorkspaceTools.
pub(super) async fn execute(
    tools: &WorkspaceTools,
    branch: &Branch,
    call: &ToolCall,
    context: &ToolExecutionContext,
    cancel: CancellationToken,
) -> Result<ToolResult, HostError> {
    let cancelled = || HostError::Cancelled("Tool execution cancelled.".into());
    if cancel.is_cancelled() {
        return Err(cancelled());
    }
    let input = match parse(&call.input) {
        Ok(input) => input,
        Err((message, code)) => return Ok(failed(message, code)),
    };
    let platform = &tools.platform;
    let cwd = match &input.cwd {
        Some(value) => resolve_cwd(value, &tools.cwd, platform),
        None => tools.cwd.clone(),
    };
    let (spec, shell) = match platform.build_process_spec(&input.command, &cwd).await {
        Ok(built) => built,
        Err(error)
            if matches!(
                error.code,
                EXEC_SHELL_CONFIG_INVALID | EXEC_SHELL_UNAVAILABLE
            ) =>
        {
            return Ok(failed(
                format!(
                    "exec shell is unavailable ({}): {} Fix exec-shell.json and retry.",
                    error.code, error.reason
                ),
                "exec_shell_unavailable",
            ));
        }
        Err(error) => return Ok(failed(error.reason, error.code)),
    };
    let kind = shell.edition.kind();
    if kind == ShellKind::Posix
        && let Some(marker) = background_marker(&input.command, shell.edition)
    {
        let (line, column) = marker.position(&input.command);
        let token = marker.token;
        return Ok(failed(
            format!(
                "exec manages background tasks; remove shell background markers such as & and set runInBackground to true when the result can be handled later. The {token} at line {line}, column {column} starts a background job."
            ),
            "exec_invalid_request",
        ));
    }
    let cwd_text = cwd.to_string_lossy().into_owned();
    if let Some(refused) = check_heavy_search(
        &input.command,
        &cwd_text,
        &platform.home.to_string_lossy(),
        kind == ShellKind::Posix,
    ) {
        return Ok(refused);
    }
    let task_id = format!("exec-{}", uuid::Uuid::new_v4());
    let background = input.run_in_background && !tools.member;
    let effective_timeout = (!(input.disable_timeout && background)).then_some(input.timeout_ms);
    let request = Call {
        task_id: task_id.clone(),
        command: &input.command,
        cwd: cwd_text,
        timeout_ms: effective_timeout.map_or(-1, |timeout| timeout as i64),
    };
    let roots = match tools.ctx.get_at(&tools.facts) {
        Some(facts) => facts.0.workspace_roots(&cwd, cancel.clone()).await?,
        None => vec![tools.cwd.clone()],
    };
    let (mut spec, temporary, isolation) =
        match platform.prepare_isolated_process(spec, &roots, None).await {
            Ok(prepared) => prepared,
            Err(error) => return Ok(failed(error.reason, error.code)),
        };
    spec.overlay_env(&tools.env);
    let tree = match platform.spawn(spec) {
        Ok(tree) => tree,
        Err(error) => {
            return Ok(failed(
                format!("Failed to spawn process: {error}"),
                "exec_invalid_request",
            ));
        }
    };
    let (result, exit) = run_process(
        tools,
        branch,
        call,
        context,
        &request,
        tree,
        temporary,
        isolation,
        background,
        effective_timeout,
        cancel,
    )
    .await?;
    Ok(ran(result, request.command, exit))
}

/// Runs one started command to its answer: waits for its exit, hands it to
/// the background, or stops it, and returns the result with the exit it
/// observed, when it observed one. The caller declares the call's effect
/// (session boundary A.6).
#[allow(clippy::too_many_arguments)]
async fn run_process(
    tools: &WorkspaceTools,
    branch: &Branch,
    call: &ToolCall,
    context: &ToolExecutionContext,
    request: &Call<'_>,
    mut tree: ProcessTree,
    temporary: Option<TemporaryDirectory>,
    isolation: Option<Isolation>,
    background: bool,
    timeout: Option<u64>,
    cancel: CancellationToken,
) -> Result<(ToolResult, Option<ExitStatus>), HostError> {
    tree.hold(temporary);
    let started = Instant::now();
    let output = Arc::new(Output {
        capture: Mutex::new(Capture {
            path: tools.output_dir.join(format!("{}.log", request.task_id)),
            inline: String::new(),
            inline_units: 0,
            preview: String::new(),
            head: String::new(),
            head_full: false,
            last_output_at: started,
            partial_line: String::new(),
            recent_lines: std::collections::VecDeque::new(),
            first_failure_excerpt: None,
            first_failure_excerpt_full: false,
            inline_cleanup_at: None,
            file: None,
            file_bytes: 0,
            output_bytes: 0,
            truncated: false,
            failure: None,
        }),
        failed: CancellationToken::new(),
    });
    let stop_pumps = CancellationToken::new();
    let pumps = vec![
        tokio::spawn(pump(tree.stdout(), output.clone(), stop_pumps.clone())),
        tokio::spawn(pump(tree.stderr(), output.clone(), stop_pumps.clone())),
    ];
    let mut process = ExecProcess {
        tree,
        output,
        pumps,
        stop_pumps,
        started,
        deadline: timeout.map(|timeout| started + Duration::from_millis(timeout)),
        isolation,
    };
    if cancel.is_cancelled() {
        if let Err(result) = process.abandon().await {
            return Ok((*result, None));
        }
        return Ok((cancelled_result(), None));
    }
    if background {
        return hand_off(
            tools,
            branch,
            call,
            context,
            request,
            process,
            HandOff::Requested,
            &cancel,
        )
        .await;
    }
    let live = branch
        .service::<BackgroundExec>()
        .ok()
        .map(|background| background.foreground(&call.id, process.output.clone(), !tools.member));

    let handoff = async {
        let waited = async {
            if tools.member {
                std::future::pending::<()>().await
            } else {
                tokio::time::sleep(DEFAULT_WAIT_TIME).await
            }
        };
        let moved = async {
            match &live {
                Some(live) => live.moved.cancelled().await,
                None => std::future::pending().await,
            }
        };
        tokio::select! {
            () = waited => HandOff::Waited,
            () = moved => HandOff::Moved,
        }
    };
    let stall_output = process.output.clone();
    let interactive_stall = async move {
        const PROMPT_IDLE_THRESHOLD: Duration = Duration::from_secs(15);
        const POLL_INTERVAL: Duration = Duration::from_secs(2);
        tokio::time::sleep(PROMPT_IDLE_THRESHOLD).await;
        loop {
            let prompt_match = {
                let capture = stall_output.capture.lock().await;
                if capture.last_output_at.elapsed() >= PROMPT_IDLE_THRESHOLD {
                    looks_like_interactive_prompt(&capture.preview)
                } else {
                    None
                }
            };
            if let Some(kind) = prompt_match {
                return kind;
            }
            tokio::time::sleep(POLL_INTERVAL).await;
        }
    };
    let mut why = HandOff::Waited;
    let mut stalled_prompt: Option<&'static str> = None;
    let observed = tokio::select! {
        biased;
        observed = process.next() => Some(observed),
        _ = cancel.cancelled() => {
            let wall = process.wall_time_ms();
            if let Err(error) = process.terminate().await {
                let settled = process.close().await;
                return Ok((terminate_failed(&error, &settled), None));
            }
            let settled = process.close().await;
            if let Some(failure) = &settled.failure {
                return Ok((offload_failed(failure), None));
            }
            let mut fields = json!({
                "type": "finished",
                "status": "cancelled",
                "outputBytes": settled.output_bytes,
                "outputTruncated": settled.truncated,
                "wallTimeMs": wall,
                "timeoutMs": request.timeout_ms,
            });
            if let Some(path) = &settled.output_path {
                fields["outputPath"] = path.clone().into();
            }
            return Ok((
                ToolResult {
                    structured_content: Some(request.structured(fields)),
                    ..ToolResult::error(settled_content(&settled, Some("Command cancelled.")))
                },
                None,
            ));
        }
        kind = interactive_stall => {
            stalled_prompt = Some(kind);
            None
        }
        handed = handoff => {
            why = handed;
            None
        }
    };
    let wall = process.wall_time_ms();
    if let Some(prompt_kind) = stalled_prompt {
        if let Err(error) = process.terminate().await {
            let settled = process.close().await;
            return Ok((terminate_failed(&error, &settled), None));
        }
        let settled = process.close().await;
        if let Some(failure) = &settled.failure {
            return Ok((offload_failed(failure), None));
        }
        let note = format!(
            "Command stopped early after waiting 15s+ on an interactive {prompt_kind} with non-interactive stdin (/dev/null). Re-run with non-interactive flags (e.g. -y, --yes, --force, or CI=1)."
        );
        let mut fields = json!({
            "type": "finished",
            "status": "failed",
            "code": "exec_interactive_stall",
            "outputBytes": settled.output_bytes,
            "outputTruncated": settled.truncated,
            "wallTimeMs": wall,
            "timeoutMs": request.timeout_ms,
        });
        if let Some(path) = &settled.output_path {
            fields["outputPath"] = path.clone().into();
        }
        return Ok((
            ToolResult {
                structured_content: Some(request.structured(fields)),
                ..ToolResult::error(settled_content(&settled, Some(&note)))
            },
            None,
        ));
    }
    let observed = match observed {
        Some(observed) => Some(observed),
        None => futures_util::FutureExt::now_or_never(process.next()),
    };
    let Some(observed) = observed else {
        return hand_off(tools, branch, call, context, request, process, why, &cancel).await;
    };
    let exit = match observed {
        Ok(Observed::Exited(status)) => status,
        Ok(Observed::OutputFailed) => {
            if let Err(error) = process.terminate().await {
                let settled = process.close().await;
                return Ok((terminate_failed(&error, &settled), None));
            }
            let settled = process.close().await;
            return Ok((
                offload_failed(settled.failure.as_deref().unwrap_or_default()),
                None,
            ));
        }
        Ok(Observed::TimedOut) => {
            if let Err(error) = process.terminate().await {
                let settled = process.close().await;
                return Ok((terminate_failed(&error, &settled), None));
            }
            let settled = process.close().await;
            if let Some(failure) = &settled.failure {
                return Ok((offload_failed(failure), None));
            }
            let mut fields = json!({
                "type": "finished",
                "status": "timed_out",
                "outputBytes": settled.output_bytes,
                "outputTruncated": settled.truncated,
                "wallTimeMs": wall,
                "timeoutMs": request.timeout_ms,
                "timedOut": true,
            });
            if let Some(path) = &settled.output_path {
                fields["outputPath"] = path.clone().into();
            }
            let timeout_note =
                process.format_timeout_note(&settled, u64::try_from(request.timeout_ms).ok());
            return Ok((
                ToolResult {
                    structured_content: Some(request.structured(fields)),
                    ..ToolResult::error(settled_content(&settled, Some(&timeout_note)))
                },
                None,
            ));
        }
        Err(error) => {
            if let Err(error) = process.terminate().await {
                let settled = process.close().await;
                return Ok((terminate_failed(&error, &settled), None));
            }
            process.close().await;
            return Ok((
                failed(
                    format!("Failed to wait for process: {error}"),
                    "exec_wait_failed",
                ),
                None,
            ));
        }
    };
    let settled = process.close().await;
    if let Some(failure) = &settled.failure {
        return Ok((offload_failed(failure), None));
    }
    let completed = exit.success();
    let mut note = (!completed).then(|| process.format_exit_failure_note(exit, &settled));
    if let Ok(reads) = branch.service::<super::FileReads>() {
        let externally_changed = reads.externally_modified_paths(&tools.cwd).await;
        if !externally_changed.is_empty() {
            let notice = format!(
                "[Files modified on disk during command (re-read before editing): {}]",
                externally_changed.join(", ")
            );
            note = Some(match note {
                Some(existing) => format!("{existing}\n{notice}"),
                None => notice,
            });
        }
    }
    let mut fields = object(json!({
        "type": "finished",
        "status": if completed { "completed" } else { "failed" },
        "outputBytes": settled.output_bytes,
        "outputTruncated": settled.truncated,
        "wallTimeMs": wall,
        "timeoutMs": request.timeout_ms,
    }));
    if let Some(path) = &settled.output_path {
        fields.insert("outputPath".into(), path.clone().into());
    }
    insert_exit(&mut fields, Some(exit));
    Ok((
        ToolResult {
            content: ToolContent::Text(settled_content(&settled, note.as_deref())),
            is_error: (!completed).then_some(true),
            structured_content: Some(request.structured(Value::Object(fields))),
            ..ToolResult::default()
        },
        Some(exit),
    ))
}

fn settled_content(settled: &Settled, note: Option<&str>) -> String {
    match &settled.output_path {
        Some(path) => file_backed_content(
            path,
            settled.output_bytes,
            settled.truncated,
            &settled.preview,
            note,
        ),
        None => append_note(
            &truncate_inline_long_lines(&compact_build_and_test_noise(&collapse_repeated_lines(
                &sanitize(&settled.inline),
            ))),
            note,
        ),
    }
}

/// Why a running command leaves its call for the background.
#[derive(Clone, Copy)]
enum HandOff {
    /// The call asked for it with `runInBackground`.
    Requested,
    /// It outran the foreground wait.
    Waited,
    /// The operator moved it.
    Moved,
}

/// Moves a running command to this branch's BackgroundExec. Its answer
/// observed no exit: the call saw that the command started and nothing more.
#[allow(clippy::too_many_arguments)]
async fn hand_off(
    tools: &WorkspaceTools,
    branch: &Branch,
    call: &ToolCall,
    context: &ToolExecutionContext,
    request: &Call<'_>,
    process: ExecProcess,
    why: HandOff,
    cancel: &CancellationToken,
) -> Result<(ToolResult, Option<ExitStatus>), HostError> {
    let output_path = match process.ensure_file().await {
        Ok(path) => path,
        Err(error) => {
            if let Err(result) = process.abandon().await {
                return Ok((*result, None));
            }
            return Ok((offload_failed(&error), None));
        }
    };
    if cancel.is_cancelled() {
        if let Err(result) = process.abandon().await {
            return Ok((*result, None));
        }
        return Ok((cancelled_result(), None));
    }
    let background = match branch.service::<BackgroundExec>() {
        Ok(background) => background,
        Err(error) => {
            if let Err(result) = process.abandon().await {
                return Ok((*result, None));
            }
            return Ok((start_failed(&error.to_string()), None));
        }
    };
    let preview = process.output.offload_preview().await;
    let idle_secs = process
        .output
        .capture
        .lock()
        .await
        .last_output_at
        .elapsed()
        .as_secs();
    let wall = match why {
        HandOff::Requested => 0,
        HandOff::Waited | HandOff::Moved => process.wall_time_ms(),
    };
    let file_reads = branch
        .service::<super::FileReads>()
        .ok()
        .map(|reads| (reads, tools.cwd.clone()));
    let started = background
        .start(
            StartRequest {
                turn_id: context.turn_id.clone(),
                request_id: context.request_id.clone(),
                call_id: call.id.clone(),
                task_id: request.task_id.clone(),
                description: request
                    .command
                    .lines()
                    .next()
                    .unwrap_or_default()
                    .chars()
                    .take(DESCRIPTION_CHARS)
                    .collect(),
                output_path: output_path.clone(),
                file_reads,
                detect_interactive_stall: !matches!(why, HandOff::Requested),
            },
            process,
        )
        .await;
    let task_id = match started {
        Ok(task_id) => task_id,
        Err(StartError::Closing) => {
            return Ok((start_failed("the branch is closing"), None));
        }
        Err(StartError::Timeline(error)) => {
            return Ok((start_failed(&error.to_string()), None));
        }
        Err(StartError::Termination(result)) => {
            return Ok((*result, None));
        }
    };
    let mut structured = request.structured(json!({
        "type": "running",
        "status": "running",
        "outputPath": output_path,
        "wallTimeMs": wall,
        "timeoutMs": request.timeout_ms,
        "notification": "completion-will-be-sent",
    }));
    structured.insert("taskId".into(), task_id.clone().into());
    structured.insert("chunkId".into(), task_id.clone().into());
    let reason = match why {
        HandOff::Requested => {
            structured.insert("runInBackground".into(), true.into());
            "Command started in background.".to_owned()
        }
        HandOff::Waited => {
            let mut msg = format!(
                "Command still running after {}ms.",
                DEFAULT_WAIT_TIME.as_millis()
            );
            if idle_secs >= 15 {
                msg.push_str(&format!(
                    " [Notice: no output for {idle_secs}s — if waiting on input or a long-lived server, stop with exec_stop.]"
                ));
            }
            msg
        }
        HandOff::Moved => {
            format!("The operator moved the command to the background after {wall}ms.")
        }
    };
    Ok((
        ToolResult {
            structured_content: Some(structured),
            ..ToolResult::text(running_content(&reason, &task_id, &output_path, &preview))
        },
        None,
    ))
}

fn start_failed(reason: &str) -> ToolResult {
    failed(
        format!(
            "Background task could not be registered: {reason}. The command was stopped; retry it."
        ),
        "background_start_failed",
    )
}

#[cfg(test)]
#[test]
fn termination_failure_keeps_captured_output() {
    for output_path in [None, Some("/outputs/exec-partial.log".into())] {
        let settled = Settled {
            output_path,
            output_bytes: 37,
            truncated: false,
            preview: "partial stdout before termination".into(),
            inline: "partial stdout before termination".into(),
            failure_highlights: Vec::new(),
            idle_ms: 0,
            failure: None,
        };
        let result = terminate_failed(&io::Error::other("tree still alive"), &settled);
        let ToolContent::Text(content) = &result.content else {
            panic!("exec returns text");
        };
        assert!(content.contains("Command could not be terminated: tree still alive"));
        assert!(content.contains("partial stdout before termination"));
        assert_eq!(result.is_error, Some(true));
        let fields = result.structured_content.unwrap();
        assert_eq!(fields["code"], "exec_terminate_failed");
        assert_eq!(fields["outputBytes"], 37);
        assert_eq!(fields["outputTruncated"], false);
        if let Some(path) = &settled.output_path {
            assert!(content.contains(path));
            assert_eq!(fields["outputPath"], path.as_str());
        } else {
            assert!(!fields.contains_key("outputPath"));
        }
    }
}
