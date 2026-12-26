//! Tool-Enabled Read-Only Critic & Escalation Inspector:
//! Equips the independent Critic / Escalation verifier with strict, workspace-jailed
//! read-only inspection tools (`critic_read_file`, `critic_search_code`,
//! `critic_list_files`, `critic_git_diff`) so it can inspect unedited callers,
//! type definitions, full file context, and exact git diffs beyond the 20K
//! prompt summary without ever modifying files or running arbitrary commands.
use super::clip_chars;
use crate::git_workspace;
use lacus_agent_capabilities::host::{
    AuxiliaryError, AuxiliaryErrorCode, AuxiliaryModelHost, AuxiliaryReply, AuxiliaryRequest,
    ModelStopReason,
};
use lacus_agent_types::{
    ContentBlock, Message, MessageContent, MessagePart, ModelId, Role, ToolCall, ToolContent,
    ToolDefinition, ToolSource,
};
use regex::RegexBuilder;
use serde_json::json;
use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};
use tokio_util::sync::CancellationToken;

const MAX_READ_LINES: usize = 240;
const MAX_READ_CHARS: usize = 12_000;
const MAX_SEARCH_RESULTS: usize = 40;
const MAX_SEARCH_CHARS: usize = 10_000;
const MAX_LIST_RESULTS: usize = 80;
const MAX_DIFF_CHARS: usize = 14_000;
const MAX_WALK_FILES: usize = 4_000;
const MAX_SCAN_FILE_BYTES: u64 = 1024 * 1024;
const WALK_TIME_BUDGET: Duration = Duration::from_millis(2_500);
const GIT_DIFF_TIMEOUT: Duration = Duration::from_secs(8);
const MAX_CALLS_PER_ROUND: usize = 6;

pub(super) struct ToolAuditParams {
    pub cwd: PathBuf,
    pub session_id: String,
    pub model: ModelId,
    pub system_prompt: String,
    pub initial_prompt: String,
    pub reasoning_effort: String,
    pub max_output_tokens: u32,
    pub max_tool_rounds: u8,
    pub total_timeout: Duration,
    pub enable_tools: bool,
}

pub(super) struct ToolAuditOutcome {
    pub text: String,
    pub stop_reason: ModelStopReason,
    pub tool_steps: usize,
}

fn read_only_tool_definitions() -> Vec<ToolDefinition> {
    let make = |name: &str, description: &str, input_schema: serde_json::Value| ToolDefinition {
        name: name.to_owned(),
        description: description.to_owned(),
        input_schema: serde_json::from_value(input_schema).expect("valid critic tool schema"),
        source: ToolSource::Extension,
        risk: Some("read_workspace".to_owned()),
        metadata: None,
        file_changes: None,
    };
    vec![
        make(
            "critic_read_file",
            "Read a line range from a file inside the workspace to verify full context, types, imports, or callers. Read-only; max 240 lines per call.",
            json!({
                "type": "object",
                "additionalProperties": false,
                "required": ["path"],
                "properties": {
                    "path": { "type": "string", "description": "Workspace-relative or absolute path inside cwd." },
                    "startLine": { "type": "integer", "minimum": 1, "description": "1-based first line (default 1)." },
                    "endLine": { "type": "integer", "minimum": 1, "description": "1-based inclusive last line (default startLine + 199, max 240 lines)." }
                }
            }),
        ),
        make(
            "critic_search_code",
            "Search source files inside the workspace for a symbol, function name, import, or regex pattern to inspect callers, tests, and contracts. Read-only.",
            json!({
                "type": "object",
                "additionalProperties": false,
                "required": ["pattern"],
                "properties": {
                    "pattern": { "type": "string", "description": "Case-sensitive regex or literal search pattern." },
                    "path": { "type": "string", "description": "Optional subdirectory or file relative to cwd." },
                    "caseInsensitive": { "type": "boolean", "description": "Case-insensitive match when true." },
                    "maxResults": { "type": "integer", "minimum": 1, "maximum": 40, "description": "Max matching lines (default 25)." }
                }
            }),
        ),
        make(
            "critic_list_files",
            "List files inside the workspace (optionally under a subdirectory or filtered by substring) to locate tests, modules, or sibling files. Read-only.",
            json!({
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "path": { "type": "string", "description": "Optional subdirectory relative to cwd." },
                    "filter": { "type": "string", "description": "Optional case-insensitive path substring filter." },
                    "maxResults": { "type": "integer", "minimum": 1, "maximum": 80, "description": "Max entries (default 50)." }
                }
            }),
        ),
        make(
            "critic_git_diff",
            "Read the full uncommitted `git diff HEAD` for the workspace or a specific path inside cwd. Read-only.",
            json!({
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "path": { "type": "string", "description": "Optional workspace-relative path to scope the diff." }
                }
            }),
        ),
    ]
}

/// Runs an independent read-only audit (Critic or Escalation Rescue) with
/// bounded multi-turn workspace inspection tools and automatic fallback to
/// single-shot completion if tools are disabled or unsupported by the model.
pub(super) async fn run_tool_enabled_audit(
    auxiliary: &Arc<AuxiliaryModelHost>,
    params: ToolAuditParams,
    cancel: CancellationToken,
) -> Result<ToolAuditOutcome, AuxiliaryError> {
    let deadline = Instant::now() + params.total_timeout;
    let initial_prompt_text = params.initial_prompt;
    let initial_user = Message {
        role: Role::User,
        content: MessageContent::Parts(vec![MessagePart::Text {
            provider_metadata: None,
            text: initial_prompt_text.clone(),
            start_time: None,
            end_time: None,
        }]),
    };

    if !params.enable_tools || params.max_tool_rounds == 0 {
        let reply = run_single_shot(
            auxiliary,
            &params.model,
            &params.system_prompt,
            vec![initial_user],
            params.max_output_tokens,
            &params.session_id,
            &params.reasoning_effort,
            deadline,
            cancel,
        )
        .await?;
        return Ok(ToolAuditOutcome {
            text: reply.text,
            stop_reason: reply.stop_reason,
            tool_steps: 0,
        });
    }

    let tools = read_only_tool_definitions();
    let mut messages = vec![initial_user];
    let mut inspection_log: Vec<String> = Vec::new();
    let mut tool_steps = 0usize;

    for round in 0..params.max_tool_rounds {
        let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
            return Err(AuxiliaryError {
                code: AuxiliaryErrorCode::Cancelled,
                message: "Audit deadline exceeded".into(),
            });
        };
        let request = AuxiliaryRequest {
            system: Some(params.system_prompt.clone()),
            messages: messages.clone(),
            max_output_tokens: Some(params.max_output_tokens),
            session_id: Some(params.session_id.clone()),
            reasoning_effort: Some(params.reasoning_effort.clone()),
        };
        let step_cancel = cancel.child_token();
        let reply = match tokio::time::timeout(
            remaining,
            auxiliary.0.complete_with_tools(
                params.model.clone(),
                request,
                tools.clone(),
                step_cancel.clone(),
            ),
        )
        .await
        {
            Ok(Ok(reply)) => reply,
            Ok(Err(error)) if round == 0 && error.code == AuxiliaryErrorCode::InvalidRequest => {
                // Model or host does not accept tool definitions in auxiliary
                // mode; fall back seamlessly to a single-shot audit.
                let fallback = run_single_shot(
                    auxiliary,
                    &params.model,
                    &params.system_prompt,
                    messages,
                    params.max_output_tokens,
                    &params.session_id,
                    &params.reasoning_effort,
                    deadline,
                    cancel,
                )
                .await?;
                return Ok(ToolAuditOutcome {
                    text: fallback.text,
                    stop_reason: fallback.stop_reason,
                    tool_steps,
                });
            }
            Ok(Err(error)) => return Err(error),
            Err(_) => {
                step_cancel.cancel();
                return Err(AuxiliaryError {
                    code: AuxiliaryErrorCode::Cancelled,
                    message: "Audit timed out".into(),
                });
            }
        };

        if reply.tool_calls.is_empty() || reply.stop_reason != ModelStopReason::ToolUse {
            return Ok(ToolAuditOutcome {
                text: reply.text,
                stop_reason: reply.stop_reason,
                tool_steps,
            });
        }

        // Preserve native assistant parts (including Thinking + ToolUse + providerMetadata).
        messages.push(Message {
            role: Role::Assistant,
            content: MessageContent::Parts(reply.parts),
        });

        let mut result_parts = Vec::with_capacity(reply.tool_calls.len());
        for (idx, call) in reply.tool_calls.into_iter().enumerate() {
            if cancel.is_cancelled() {
                return Err(AuxiliaryError {
                    code: AuxiliaryErrorCode::Cancelled,
                    message: "Audit cancelled".into(),
                });
            }
            let (output, is_error) = if idx >= MAX_CALLS_PER_ROUND {
                (
                    format!("Skipped: max {MAX_CALLS_PER_ROUND} read-only tool calls per round."),
                    true,
                )
            } else {
                tool_steps += 1;
                execute_read_only_tool(&params.cwd, &call, &cancel).await
            };
            let args_summary = serde_json::to_string(&call.input).unwrap_or_default();
            inspection_log.push(format!(
                "### Tool `{}` ({})\n{}",
                call.name,
                clip_chars(&args_summary, 200),
                clip_chars(&output, 3_000)
            ));
            result_parts.push(MessagePart::ToolResult {
                tool_use_id: call.id,
                content: ToolContent::Blocks(vec![ContentBlock::Text { text: output }]),
                structured_content: None,
                is_error: is_error.then_some(true),
            });
        }
        messages.push(Message {
            role: Role::ToolResult,
            content: MessageContent::Parts(result_parts),
        });
    }

    // Tool budget reached: synthesize into a pure text-only prompt (no
    // `ToolUse`/`ToolResult` blocks with `tools = None`, which Anthropic and
    // Bedrock reject with HTTP 400) so the audit always concludes cleanly.
    let synthesis_prompt = format!(
        "{initial_prompt_text}\n\n## Additional Evidence Collected via Read-Only Inspection Tools\n{}\n\nInspection tool budget reached. Deliver your final response now strictly following the required format with no further tool calls.",
        clip_chars(&inspection_log.join("\n\n"), 18_000)
    );
    let synthesis_messages = vec![Message {
        role: Role::User,
        content: MessageContent::Parts(vec![MessagePart::Text {
            provider_metadata: None,
            text: synthesis_prompt,
            start_time: None,
            end_time: None,
        }]),
    }];
    let final_reply = run_single_shot(
        auxiliary,
        &params.model,
        &params.system_prompt,
        synthesis_messages,
        params.max_output_tokens,
        &params.session_id,
        &params.reasoning_effort,
        deadline,
        cancel,
    )
    .await?;
    Ok(ToolAuditOutcome {
        text: final_reply.text,
        stop_reason: final_reply.stop_reason,
        tool_steps,
    })
}

#[allow(clippy::too_many_arguments)]
async fn run_single_shot(
    auxiliary: &Arc<AuxiliaryModelHost>,
    model: &ModelId,
    system_prompt: &str,
    messages: Vec<Message>,
    max_output_tokens: u32,
    session_id: &str,
    reasoning_effort: &str,
    deadline: Instant,
    cancel: CancellationToken,
) -> Result<AuxiliaryReply, AuxiliaryError> {
    if cancel.is_cancelled() {
        return Err(AuxiliaryError {
            code: AuxiliaryErrorCode::Cancelled,
            message: "Audit cancelled".into(),
        });
    }
    let remaining = deadline
        .checked_duration_since(Instant::now())
        .unwrap_or_else(|| Duration::from_secs(15));
    let request = AuxiliaryRequest {
        system: Some(system_prompt.to_owned()),
        messages,
        max_output_tokens: Some(max_output_tokens),
        session_id: Some(session_id.to_owned()),
        reasoning_effort: Some(reasoning_effort.to_owned()),
    };
    let step_cancel = cancel.child_token();
    match tokio::time::timeout(
        remaining,
        auxiliary
            .0
            .complete(model.clone(), request, step_cancel.clone()),
    )
    .await
    {
        Ok(result) => result,
        Err(_) => {
            step_cancel.cancel();
            Err(AuxiliaryError {
                code: AuxiliaryErrorCode::Cancelled,
                message: "Audit timed out".into(),
            })
        }
    }
}

async fn execute_read_only_tool(
    cwd: &Path,
    call: &ToolCall,
    cancel: &CancellationToken,
) -> (String, bool) {
    match call.name.as_str() {
        "critic_read_file" => {
            let cwd = cwd.to_path_buf();
            let input = call.input.clone();
            match tokio::task::spawn_blocking(move || tool_read_file(&cwd, &input)).await {
                Ok(Ok(text)) => (text, false),
                Ok(Err(err)) => (err, true),
                Err(err) => (format!("Read task failed: {err}"), true),
            }
        }
        "critic_search_code" => {
            let cwd = cwd.to_path_buf();
            let input = call.input.clone();
            match tokio::task::spawn_blocking(move || tool_search_code(&cwd, &input)).await {
                Ok(Ok(text)) => (text, false),
                Ok(Err(err)) => (err, true),
                Err(err) => (format!("Search task failed: {err}"), true),
            }
        }
        "critic_list_files" => {
            let cwd = cwd.to_path_buf();
            let input = call.input.clone();
            match tokio::task::spawn_blocking(move || tool_list_files(&cwd, &input)).await {
                Ok(Ok(text)) => (text, false),
                Ok(Err(err)) => (err, true),
                Err(err) => (format!("List task failed: {err}"), true),
            }
        }
        "critic_git_diff" => tool_git_diff(cwd, &call.input, cancel).await,
        other => (format!("Unknown read-only critic tool: {other}"), true),
    }
}

fn canonical_root(cwd: &Path) -> Result<PathBuf, String> {
    std::fs::canonicalize(cwd).map_err(|err| format!("Workspace root unavailable: {err}"))
}

fn resolve_contained_path(root: &Path, raw: &str) -> Result<PathBuf, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.contains('\0') {
        return Err("Path must be non-empty".into());
    }
    let candidate = Path::new(trimmed);
    let joined = if candidate.is_absolute() {
        candidate.to_path_buf()
    } else {
        root.join(candidate)
    };
    let canon = std::fs::canonicalize(&joined)
        .map_err(|err| format!("Cannot resolve `{trimmed}`: {err}"))?;
    if !canon.starts_with(root) {
        return Err(format!("Path `{trimmed}` is outside the workspace"));
    }
    Ok(canon)
}

pub(super) fn is_sensitive_path(path: &Path) -> bool {
    for component in path.components() {
        if let std::path::Component::Normal(segment) = component
            && segment.to_string_lossy().eq_ignore_ascii_case(".git")
        {
            return true;
        }
    }
    let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    let lower = name.to_ascii_lowercase();
    lower == ".env"
        || lower.starts_with(".env.")
        || lower.ends_with(".pem")
        || lower.ends_with(".key")
        || lower.ends_with(".p12")
        || lower.ends_with(".pfx")
        || lower.ends_with(".kdbx")
        || lower == "id_rsa"
        || lower == "id_ed25519"
        || lower == "credentials.json"
        || lower.contains("privatekey")
        || lower.contains("private_key")
        || (lower.contains("secret")
            && !lower.ends_with(".rs")
            && !lower.ends_with(".ts")
            && !lower.ends_with(".tsx")
            && !lower.ends_with(".js")
            && !lower.ends_with(".jsx")
            && !lower.ends_with(".vue")
            && !lower.ends_with(".go")
            && !lower.ends_with(".py"))
}

/// Removes unified diff sections belonging to sensitive files (credentials,
/// private keys, `.env*`, `.git/*`, etc.) in Rust rather than relying on Git
/// pathspec globs (which `GIT_LITERAL_PATHSPECS=1` disables).
pub(super) fn filter_sensitive_diff_hunks(diff: &str) -> String {
    let mut output = String::with_capacity(diff.len());
    let mut skipping = false;
    let mut redacted_count = 0usize;
    for line in diff.split_inclusive('\n') {
        if let Some(rest) = line.strip_prefix("diff --git ") {
            skipping = diff_header_is_sensitive(rest);
            if skipping {
                redacted_count += 1;
                continue;
            }
        } else if !skipping
            && (line.starts_with("--- a/") || line.starts_with("+++ b/"))
            && let Some(raw_path) = line
                .get(6..)
                .map(|s| s.trim_end_matches(['\r', '\n']).trim_matches('"'))
            && is_sensitive_path(Path::new(raw_path))
        {
            skipping = true;
            redacted_count += 1;
            continue;
        }
        if !skipping {
            output.push_str(line);
        }
    }
    if redacted_count > 0 {
        if !output.is_empty() && !output.ends_with('\n') {
            output.push('\n');
        }
        output.push_str(&format!(
            "[{redacted_count} sensitive file diff(s) redacted]\n"
        ));
    }
    output
}

fn diff_header_is_sensitive(header_rest: &str) -> bool {
    let trimmed = header_rest.trim();
    // Handles both unquoted (`a/path b/path`) and quoted (`"a/path" "b/path"`).
    if let Some((left, right)) = trimmed.split_once(" b/") {
        let a_path = left.trim_matches('"').trim_start_matches("a/");
        let b_path = right.trim_matches('"');
        return is_sensitive_path(Path::new(a_path)) || is_sensitive_path(Path::new(b_path));
    }
    if let Some((left, right)) = trimmed.split_once(" \"b/") {
        let a_path = left.trim_matches('"').trim_start_matches("a/");
        let b_path = right.trim_matches('"');
        return is_sensitive_path(Path::new(a_path)) || is_sensitive_path(Path::new(b_path));
    }
    trimmed
        .split_whitespace()
        .map(|tok| {
            tok.trim_matches('"')
                .trim_start_matches("a/")
                .trim_start_matches("b/")
        })
        .any(|p| is_sensitive_path(Path::new(p)))
}

fn is_ignored_dir(name: &str) -> bool {
    matches!(
        name,
        ".git"
            | "node_modules"
            | "target"
            | "dist"
            | "staging"
            | "build"
            | ".next"
            | ".nuxt"
            | "__pycache__"
            | ".venv"
            | "venv"
            | ".cache"
            | ".idea"
            | ".vscode"
            | ".turbo"
            | "coverage"
    )
}

fn tool_read_file(cwd: &Path, input: &lacus_agent_types::JsonObject) -> Result<String, String> {
    let root = canonical_root(cwd)?;
    let raw_path = input
        .get("path")
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| "Missing required `path`".to_owned())?;
    let target = resolve_contained_path(&root, raw_path)?;
    if !target.is_file() {
        return Err(format!("`{raw_path}` is not a regular file"));
    }
    if is_sensitive_path(&target) {
        return Err(format!(
            "`{raw_path}` is blocked from critic inspection (sensitive file)"
        ));
    }
    let meta = std::fs::metadata(&target).map_err(|err| err.to_string())?;
    if meta.len() > MAX_SCAN_FILE_BYTES * 4 {
        return Err(format!("`{raw_path}` exceeds 4 MiB read limit"));
    }
    let bytes = std::fs::read(&target).map_err(|err| err.to_string())?;
    let probe_len = bytes.len().min(4_096);
    if bytes[..probe_len].contains(&0) {
        return Err(format!("`{raw_path}` appears to be a binary file"));
    }
    let text = String::from_utf8_lossy(&bytes);
    let lines: Vec<&str> = text.lines().collect();
    let total = lines.len();
    let start = input
        .get("startLine")
        .and_then(serde_json::Value::as_u64)
        .map(|n| (n as usize).max(1))
        .unwrap_or(1);
    let default_end = start.saturating_add(199);
    let requested_end = input
        .get("endLine")
        .and_then(serde_json::Value::as_u64)
        .map(|n| (n as usize).max(start))
        .unwrap_or(default_end);
    let end = requested_end
        .min(start.saturating_add(MAX_READ_LINES - 1))
        .min(total);
    let display_path = target
        .strip_prefix(&root)
        .unwrap_or(&target)
        .to_string_lossy()
        .replace('\\', "/");
    if start > total {
        return Ok(format!(
            "File `{display_path}` has {total} lines (requested startLine {start} is past EOF)."
        ));
    }
    let mut out = format!("File `{display_path}` (lines {start}-{end} of {total}):\n");
    for idx in (start - 1)..end {
        let entry = format!("{:>5} | {}\n", idx + 1, lines[idx]);
        if out.len() + entry.len() > MAX_READ_CHARS {
            out.push_str("... (truncated at 12KB budget)\n");
            break;
        }
        out.push_str(&entry);
    }
    Ok(out)
}

fn collect_workspace_files(root: &Path, start: &Path, deadline: Instant) -> Vec<PathBuf> {
    let mut files = Vec::new();
    let mut stack = vec![start.to_path_buf()];
    while let Some(dir) = stack.pop() {
        if files.len() >= MAX_WALK_FILES || Instant::now() >= deadline {
            break;
        }
        if dir.is_file() {
            if let Ok(meta) = std::fs::symlink_metadata(&dir)
                && !meta.file_type().is_symlink()
                && meta.is_file()
                && meta.len() <= MAX_SCAN_FILE_BYTES
                && !is_sensitive_path(&dir)
                && dir.starts_with(root)
            {
                files.push(dir);
            }
            continue;
        }
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        let mut children: Vec<PathBuf> = entries.filter_map(|e| e.ok().map(|e| e.path())).collect();
        children.sort();
        for child in children {
            if files.len() >= MAX_WALK_FILES || Instant::now() >= deadline {
                break;
            }
            let Ok(meta) = std::fs::symlink_metadata(&child) else {
                continue;
            };
            if meta.file_type().is_symlink() {
                continue;
            }
            let Some(name) = child.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if meta.is_dir() {
                if !is_ignored_dir(name) {
                    stack.push(child);
                }
            } else if meta.is_file()
                && meta.len() <= MAX_SCAN_FILE_BYTES
                && !is_sensitive_path(&child)
                && child.starts_with(root)
            {
                files.push(child);
            }
        }
    }
    files
}

fn tool_search_code(cwd: &Path, input: &lacus_agent_types::JsonObject) -> Result<String, String> {
    let root = canonical_root(cwd)?;
    let pattern = input
        .get("pattern")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .ok_or_else(|| "Missing required `pattern`".to_owned())?;
    if pattern.len() > 200 {
        return Err("Pattern exceeds 200 characters".into());
    }
    let case_insensitive = input
        .get("caseInsensitive")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false);
    let max_results = input
        .get("maxResults")
        .and_then(serde_json::Value::as_u64)
        .map(|n| (n as usize).clamp(1, MAX_SEARCH_RESULTS))
        .unwrap_or(25);
    let start = match input
        .get("path")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|p| !p.is_empty())
    {
        Some(sub) => resolve_contained_path(&root, sub)?,
        None => root.clone(),
    };
    let regex = RegexBuilder::new(pattern)
        .case_insensitive(case_insensitive)
        .size_limit(1 << 20)
        .build()
        .or_else(|_| {
            RegexBuilder::new(&regex::escape(pattern))
                .case_insensitive(case_insensitive)
                .build()
        })
        .map_err(|err| format!("Invalid search pattern: {err}"))?;

    let deadline = Instant::now() + WALK_TIME_BUDGET;
    let files = collect_workspace_files(&root, &start, deadline);
    let mut matches = Vec::new();
    let mut total_chars = 0usize;
    'outer: for file in files {
        if Instant::now() >= deadline {
            break;
        }
        let Ok(bytes) = std::fs::read(&file) else {
            continue;
        };
        if bytes[..bytes.len().min(2_048)].contains(&0) {
            continue;
        }
        let Ok(text) = std::str::from_utf8(&bytes) else {
            continue;
        };
        let rel = file
            .strip_prefix(&root)
            .unwrap_or(&file)
            .to_string_lossy()
            .replace('\\', "/");
        for (idx, line) in text.lines().enumerate() {
            if regex.is_match(line) {
                let snippet: String = line.trim().chars().take(200).collect();
                let formatted = format!("{rel}:{}: {snippet}", idx + 1);
                total_chars += formatted.len() + 1;
                matches.push(formatted);
                if matches.len() >= max_results || total_chars >= MAX_SEARCH_CHARS {
                    break 'outer;
                }
            }
        }
    }
    if matches.is_empty() {
        Ok(format!("No matches for `{pattern}`."))
    } else {
        Ok(matches.join("\n"))
    }
}

fn tool_list_files(cwd: &Path, input: &lacus_agent_types::JsonObject) -> Result<String, String> {
    let root = canonical_root(cwd)?;
    let start = match input
        .get("path")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|p| !p.is_empty())
    {
        Some(sub) => resolve_contained_path(&root, sub)?,
        None => root.clone(),
    };
    let filter = input
        .get("filter")
        .and_then(serde_json::Value::as_str)
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty());
    let max_results = input
        .get("maxResults")
        .and_then(serde_json::Value::as_u64)
        .map(|n| (n as usize).clamp(1, MAX_LIST_RESULTS))
        .unwrap_or(50);

    let deadline = Instant::now() + WALK_TIME_BUDGET;
    let files = collect_workspace_files(&root, &start, deadline);
    let mut listed = Vec::new();
    for file in files {
        let rel = file
            .strip_prefix(&root)
            .unwrap_or(&file)
            .to_string_lossy()
            .replace('\\', "/");
        if let Some(needle) = &filter
            && !rel.to_ascii_lowercase().contains(needle)
        {
            continue;
        }
        listed.push(rel);
        if listed.len() >= max_results {
            break;
        }
    }
    if listed.is_empty() {
        Ok("No matching files found.".into())
    } else {
        Ok(listed.join("\n"))
    }
}

async fn tool_git_diff(
    cwd: &Path,
    input: &lacus_agent_types::JsonObject,
    cancel: &CancellationToken,
) -> (String, bool) {
    let root = match canonical_root(cwd) {
        Ok(root) => root,
        Err(err) => return (err, true),
    };
    let scoped_rel = match input
        .get("path")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|p| !p.is_empty())
    {
        Some(raw) => {
            if raw.starts_with('-') {
                return ("Path must not start with '-'".into(), true);
            }
            match resolve_contained_path(&root, raw) {
                Ok(target) => {
                    if is_sensitive_path(&target) {
                        return (
                            format!("`{raw}` is blocked from critic diff inspection"),
                            true,
                        );
                    }
                    let rel = target
                        .strip_prefix(&root)
                        .unwrap_or(&target)
                        .to_path_buf();
                    if rel.as_os_str().is_empty() {
                        None
                    } else {
                        Some(rel)
                    }
                }
                Err(err) => return (err, true),
            }
        }
        None => None,
    };

    let mut command = git_workspace::git(&root);
    command.args(["diff", "HEAD", "--no-color", "--"]);
    if let Some(rel) = &scoped_rel {
        command.arg(rel);
    } else {
        command.arg(".");
    }
    let output = git_workspace::run_cancelled(command, GIT_DIFF_TIMEOUT, cancel).await;
    if cancel.is_cancelled() {
        return ("Cancelled".into(), true);
    }
    let diff = match output {
        Ok(text) => text,
        Err(_) => {
            // Unborn HEAD fallback (fresh repo with no commits yet).
            let mut fallback = git_workspace::git(&root);
            fallback.args(["diff", "--no-color", "--"]);
            if let Some(rel) = &scoped_rel {
                fallback.arg(rel);
            } else {
                fallback.arg(".");
            }
            match git_workspace::run_cancelled(fallback, GIT_DIFF_TIMEOUT, cancel).await {
                Ok(text) => text,
                Err(err) => return (format!("git diff failed: {err}"), true),
            }
        }
    };
    let diff = filter_sensitive_diff_hunks(&diff);
    if diff.trim().is_empty() {
        return ("No uncommitted diff against HEAD.".into(), false);
    }
    let total = diff.chars().count();
    if total <= MAX_DIFF_CHARS {
        (diff, false)
    } else {
        let clipped: String = diff.chars().take(MAX_DIFF_CHARS).collect();
        (
            format!("{clipped}\n... (diff truncated at {MAX_DIFF_CHARS} chars; pass a narrower `path` to inspect a specific file)"),
            false,
        )
    }
}
