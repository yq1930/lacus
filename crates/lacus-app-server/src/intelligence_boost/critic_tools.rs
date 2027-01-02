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
const SYNTHESIS_RESERVE: Duration = Duration::from_secs(25);
const MAX_UNTRACKED_DIFF_FILES: usize = 6;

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
    pub task_base_head: Option<String>,
    pub focus_files: Vec<String>,
    /// Optional whitelist of git refs (e.g. validated Best-of-N candidate branches)
    /// that `critic_read_file` and `critic_git_diff` may inspect read-only via `ref`.
    pub allowed_refs: Vec<String>,
}

pub(super) struct ToolAuditOutcome {
    pub text: String,
    pub stop_reason: ModelStopReason,
    pub tool_steps: usize,
}

fn read_only_tool_definitions(allow_ref_param: bool) -> Vec<ToolDefinition> {
    let make = |name: &str, description: &str, input_schema: serde_json::Value| ToolDefinition {
        name: name.to_owned(),
        description: description.to_owned(),
        input_schema: serde_json::from_value(input_schema).expect("valid critic tool schema"),
        source: ToolSource::Extension,
        risk: Some("read_workspace".to_owned()),
        metadata: None,
        file_changes: None,
    };
    let read_schema = if allow_ref_param {
        json!({
            "type": "object",
            "additionalProperties": false,
            "required": ["path"],
            "properties": {
                "path": { "type": "string", "description": "Workspace-relative or absolute path inside cwd." },
                "ref": { "type": "string", "description": "Optional whitelisted candidate git branch ref to read from instead of the base workspace." },
                "startLine": { "type": "integer", "minimum": 1, "description": "1-based first line (default 1)." },
                "endLine": { "type": "integer", "minimum": 1, "description": "1-based inclusive last line (default startLine + 199, max 240 lines)." }
            }
        })
    } else {
        json!({
            "type": "object",
            "additionalProperties": false,
            "required": ["path"],
            "properties": {
                "path": { "type": "string", "description": "Workspace-relative or absolute path inside cwd." },
                "startLine": { "type": "integer", "minimum": 1, "description": "1-based first line (default 1)." },
                "endLine": { "type": "integer", "minimum": 1, "description": "1-based inclusive last line (default startLine + 199, max 240 lines)." }
            }
        })
    };
    let diff_schema = if allow_ref_param {
        json!({
            "type": "object",
            "additionalProperties": false,
            "properties": {
                "path": { "type": "string", "description": "Optional workspace-relative path to scope the diff." },
                "ref": { "type": "string", "description": "Optional whitelisted candidate git branch ref to diff against base HEAD." }
            }
        })
    } else {
        json!({
            "type": "object",
            "additionalProperties": false,
            "properties": {
                "path": { "type": "string", "description": "Optional workspace-relative path to scope the diff." }
            }
        })
    };
    vec![
        make(
            "critic_read_file",
            "Read a line range from a file inside the workspace to verify full context, types, imports, or callers. Read-only; max 240 lines per call.",
            read_schema,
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
            diff_schema,
        ),
    ]
}

/// Runs an independent read-only audit (Critic or Escalation Rescue) with
/// bounded multi-turn workspace inspection tools and automatic fallback to
/// single-shot completion if tools are disabled or unsupported by the model.
pub(super) async fn run_tool_enabled_audit(
    auxiliary: &Arc<AuxiliaryModelHost>,
    mut params: ToolAuditParams,
    cancel: CancellationToken,
) -> Result<ToolAuditOutcome, AuxiliaryError> {
    let deadline = Instant::now() + params.total_timeout;
    let initial_prompt_text = std::mem::take(&mut params.initial_prompt);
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
        let reply = run_single_shot_with_retry(
            auxiliary,
            &params,
            vec![initial_user],
            initial_prompt_text,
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

    let tools = read_only_tool_definitions(!params.allowed_refs.is_empty());
    let mut messages = vec![initial_user];
    let mut tool_steps = 0usize;
    let mut hit_max_tokens = false;

    for round in 0..params.max_tool_rounds {
        let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
            if tool_steps > 0 {
                break;
            }
            return Err(AuxiliaryError {
                code: AuxiliaryErrorCode::Cancelled,
                message: "Audit deadline exceeded".into(),
            });
        };
        if tool_steps > 0 && remaining <= SYNTHESIS_RESERVE {
            break;
        }
        let step_budget = if tool_steps > 0 {
            remaining
                .saturating_sub(Duration::from_secs(20))
                .max(Duration::from_secs(10))
        } else {
            remaining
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
            step_budget,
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
            Ok(Err(error)) if error.code != AuxiliaryErrorCode::Cancelled && tool_steps > 0 => {
                // Preserve evidence gathered in earlier tool rounds and fall
                // through to the synthesis / flattened single-shot fallback.
                break;
            }
            Ok(Err(error))
                if round == 0
                    && error.code != AuxiliaryErrorCode::Cancelled
                    && !cancel.is_cancelled() =>
            {
                let fallback = run_single_shot_with_retry(
                    auxiliary,
                    &params,
                    messages,
                    initial_prompt_text,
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
                if tool_steps > 0 {
                    break;
                }
                return Err(AuxiliaryError {
                    code: AuxiliaryErrorCode::Cancelled,
                    message: "Audit timed out".into(),
                });
            }
        };

        // Some OpenAI-compatible gateways report `finish_reason: "stop"` (EndTurn)
        // even when returning valid `tool_calls`; execute non-empty tool calls as
        // long as the response was not truncated by `MaxTokens`.
        if reply.tool_calls.is_empty() || reply.stop_reason == ModelStopReason::MaxTokens {
            if reply.stop_reason == ModelStopReason::MaxTokens || reply.text.trim().is_empty() {
                hit_max_tokens = true;
                let note = reply.text.trim();
                if !note.is_empty() {
                    messages.push(Message {
                        role: Role::Assistant,
                        content: MessageContent::Parts(vec![MessagePart::Text {
                            provider_metadata: None,
                            text: clip_chars(note, 6_000),
                            start_time: None,
                            end_time: None,
                        }]),
                    });
                }
                break;
            }
            return Ok(ToolAuditOutcome {
                text: reply.text,
                stop_reason: reply.stop_reason,
                tool_steps,
            });
        }

        messages.push(Message {
            role: Role::Assistant,
            content: MessageContent::Parts(reply.parts),
        });

        if cancel.is_cancelled() {
            return Err(AuxiliaryError {
                code: AuxiliaryErrorCode::Cancelled,
                message: "Audit cancelled".into(),
            });
        }
        let calls = reply.tool_calls;
        let executed_count = calls.len().min(MAX_CALLS_PER_ROUND);
        tool_steps += executed_count;
        let futs = calls.into_iter().enumerate().map(|(idx, call)| {
            let cwd = &params.cwd;
            let base_head = params.task_base_head.as_deref();
            let focus_files = &params.focus_files;
            let allowed_refs = &params.allowed_refs;
            let cancel_ref = &cancel;
            async move {
                let (output, is_error) = if idx >= MAX_CALLS_PER_ROUND {
                    (
                        format!("Skipped: max {MAX_CALLS_PER_ROUND} read-only tool calls per round."),
                        true,
                    )
                } else {
                    execute_read_only_tool(
                        cwd,
                        &call,
                        base_head,
                        focus_files,
                        allowed_refs,
                        cancel_ref,
                    )
                    .await
                };
                (call, output, is_error)
            }
        });
        let outcomes = futures_util::future::join_all(futs).await;
        let last_idx = outcomes.len().saturating_sub(1);
        let approaching_final = round + 2 >= params.max_tool_rounds
            || deadline
                .checked_duration_since(Instant::now())
                .is_some_and(|rem| rem <= SYNTHESIS_RESERVE + Duration::from_secs(20));
        let mut result_parts = Vec::with_capacity(outcomes.len());
        for (idx, (call, mut output, is_error)) in outcomes.into_iter().enumerate() {
            if approaching_final && idx == last_idx {
                output.push_str(
                    "\n\n[Audit budget notice: This is your final response turn. Do NOT call any more tools; deliver your final verdict directly now using the required format.]",
                );
            }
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

    // Preserve the full multi-turn conversation prefix so prompt KV cache stays
    // warm and earlier reasoning chains are never lost; only trim oldest tool
    // outputs if the accumulated context grows very large.
    trim_oldest_tool_results_if_needed(&mut messages, 64_000);
    let synthesis_instruction = if hit_max_tokens {
        "Your previous response reached max_tokens before finishing the verdict. Do NOT call any tools; output ONLY the concise final verdict now strictly following the required format."
    } else {
        "Inspection budget reached. Do NOT call any more tools; deliver your final verdict now strictly following the required format based on all evidence gathered above."
    };
    if matches!(messages.last().map(|m| m.role), Some(Role::User)) {
        if let Some(last) = messages.last_mut()
            && let MessageContent::Parts(parts) = &mut last.content
        {
            parts.push(MessagePart::Text {
                provider_metadata: None,
                text: format!("\n\n{synthesis_instruction}"),
                start_time: None,
                end_time: None,
            });
        }
    } else {
        messages.push(Message {
            role: Role::User,
            content: MessageContent::Parts(vec![MessagePart::Text {
                provider_metadata: None,
                text: synthesis_instruction.to_owned(),
                start_time: None,
                end_time: None,
            }]),
        });
    }
    let synthesis_deadline = deadline.max(Instant::now() + Duration::from_secs(20));
    let synth_budget = synthesis_deadline
        .checked_duration_since(Instant::now())
        .unwrap_or(Duration::from_secs(20));
    // Keep the exact same `tools` list when `messages` contain `ToolUse`/
    // `ToolResult` blocks (or when round 0 used tools): omitting `tools` causes
    // HTTP 400 on Anthropic / ValidationException on Bedrock and changes
    // `auxiliary_prompt_cache_key`, breaking KV cache reuse.
    // When the tool loop hit `MaxTokens`, step reasoning down to `"low"` so the
    // synthesis round spends its output budget on the final verdict instead of
    // exhausting thinking tokens again.
    let synth_effort = if hit_max_tokens || synth_budget <= Duration::from_secs(20) {
        "low".to_owned()
    } else if synth_budget <= Duration::from_secs(30)
        && matches!(
            params.reasoning_effort.to_ascii_lowercase().as_str(),
            "max" | "xhigh" | "high" | "ultra"
        )
    {
        "medium".to_owned()
    } else {
        params.reasoning_effort.clone()
    };
    let synth_request = AuxiliaryRequest {
        system: Some(params.system_prompt.clone()),
        messages: messages.clone(),
        max_output_tokens: Some(params.max_output_tokens),
        session_id: Some(params.session_id.clone()),
        reasoning_effort: Some(synth_effort),
    };
    let synth_cancel = cancel.child_token();
    let synth_result = tokio::time::timeout(
        synth_budget,
        auxiliary.0.complete_with_tools(
            params.model.clone(),
            synth_request,
            tools,
            synth_cancel.clone(),
        ),
    )
    .await;
    match synth_result {
        Ok(Ok(reply))
            if reply.tool_calls.is_empty()
                && reply.stop_reason != ModelStopReason::ToolUse
                && reply.stop_reason != ModelStopReason::MaxTokens
                && !reply.text.trim().is_empty() =>
        {
            return Ok(ToolAuditOutcome {
                text: reply.text,
                stop_reason: reply.stop_reason,
                tool_steps,
            });
        }
        Ok(Err(error)) if error.code == AuxiliaryErrorCode::Cancelled => {
            return Err(error);
        }
        Err(_) => {
            synth_cancel.cancel();
            if tool_steps > 0 && !cancel.is_cancelled() {
                let flat = flatten_messages_for_single_shot(&messages);
                let fallback_deadline = Instant::now() + Duration::from_secs(15);
                if let Ok(final_reply) = run_single_shot(
                    auxiliary,
                    &params.model,
                    &params.system_prompt,
                    flat,
                    params.max_output_tokens,
                    &params.session_id,
                    "low",
                    fallback_deadline,
                    cancel,
                )
                .await
                    && !final_reply.text.trim().is_empty()
                {
                    return Ok(ToolAuditOutcome {
                        text: final_reply.text,
                        stop_reason: final_reply.stop_reason,
                        tool_steps,
                    });
                }
            }
            return Err(AuxiliaryError {
                code: AuxiliaryErrorCode::Cancelled,
                message: "Audit synthesis timed out".into(),
            });
        }
        synth_other => {
            // Model insisted on another tool call, hit MaxTokens, or provider
            // rejected tool schema: preserve any partial synthesis text (e.g.
            // MaxTokens truncation or text emitted alongside a stray tool call)
            // in the flattened transcript so a tool-free fallback can complete
            // it, and if fallback fails or returns empty still return the
            // partial text rather than discarding the entire audit.
            let partial_synth = match synth_other {
                Ok(Ok(reply)) if !reply.text.trim().is_empty() => {
                    messages.push(Message::text(Role::Assistant, reply.text.clone()));
                    Some((reply.text, reply.stop_reason))
                }
                _ => None,
            };
            let flat = flatten_messages_for_single_shot(&messages);
            let fallback_deadline = Instant::now() + Duration::from_secs(20);
            match run_single_shot(
                auxiliary,
                &params.model,
                &params.system_prompt,
                flat,
                params.max_output_tokens,
                &params.session_id,
                "low",
                fallback_deadline,
                cancel,
            )
            .await
            {
                Ok(final_reply) if !final_reply.text.trim().is_empty() => Ok(ToolAuditOutcome {
                    text: final_reply.text,
                    stop_reason: final_reply.stop_reason,
                    tool_steps,
                }),
                Ok(final_reply) => {
                    if let Some((partial, stop_reason)) = partial_synth {
                        Ok(ToolAuditOutcome {
                            text: partial,
                            stop_reason,
                            tool_steps,
                        })
                    } else {
                        Ok(ToolAuditOutcome {
                            text: final_reply.text,
                            stop_reason: final_reply.stop_reason,
                            tool_steps,
                        })
                    }
                }
                Err(err) => {
                    if let Some((partial, stop_reason)) = partial_synth {
                        Ok(ToolAuditOutcome {
                            text: partial,
                            stop_reason,
                            tool_steps,
                        })
                    } else {
                        Err(err)
                    }
                }
            }
        }
    }
}

fn flatten_messages_for_single_shot(messages: &[Message]) -> Vec<Message> {
    let mut sections: Vec<String> = Vec::new();
    for msg in messages {
        let role_label = match msg.role {
            Role::User => "User",
            Role::Assistant => "Assistant",
            Role::ToolResult => "Tool Output",
        };
        let mut parts_text = Vec::new();
        match &msg.content {
            MessageContent::Text(s) if !s.trim().is_empty() => parts_text.push(s.clone()),
            MessageContent::Parts(parts) => {
                for part in parts {
                    match part {
                        MessagePart::Text { text, .. } if !text.trim().is_empty() => {
                            parts_text.push(text.clone());
                        }
                        MessagePart::ToolUse { name, input, .. } => {
                            let args = serde_json::to_string(input).unwrap_or_default();
                            parts_text.push(format!("[Called `{name}`: {}]", clip_chars(&args, 200)));
                        }
                        MessagePart::ToolResult { content, .. } => match content {
                            ToolContent::Text(s) if !s.trim().is_empty() => {
                                parts_text.push(clip_chars(s, 6_000));
                            }
                            ToolContent::Blocks(blocks) => {
                                for block in blocks {
                                    if let ContentBlock::Text { text } = block
                                        && !text.trim().is_empty()
                                    {
                                        parts_text.push(clip_chars(text, 6_000));
                                    }
                                }
                            }
                            _ => {}
                        },
                        _ => {}
                    }
                }
            }
            _ => {}
        }
        if !parts_text.is_empty() {
            sections.push(format!("### {role_label}\n{}", parts_text.join("\n")));
        }
    }
    const MAX_TOTAL_CHARS: usize = 48_000;
    const MAX_FIRST_CHARS: usize = 20_000;
    let combined = match sections.len() {
        0 => String::new(),
        1 => clip_chars(&sections[0], MAX_TOTAL_CHARS),
        _ => {
            let first = clip_chars(&sections[0], MAX_FIRST_CHARS);
            let last_budget = MAX_TOTAL_CHARS
                .saturating_sub(first.chars().count() + 4)
                .max(4_000);
            let last = clip_chars(sections.last().unwrap(), last_budget);
            let mut remaining = MAX_TOTAL_CHARS
                .saturating_sub(first.chars().count() + last.chars().count() + 4);
            let mut kept_middle: Vec<String> = Vec::new();
            let mut omitted_middle = false;
            for section in sections[1..sections.len() - 1].iter().rev() {
                let len = section.chars().count() + 2;
                if len <= remaining {
                    remaining -= len;
                    kept_middle.push(section.clone());
                } else {
                    omitted_middle = true;
                    break;
                }
            }
            kept_middle.reverse();
            let mut ordered = Vec::with_capacity(kept_middle.len() + 3);
            ordered.push(first);
            if omitted_middle {
                ordered.push("[... earlier audit turns omitted to fit budget ...]".to_owned());
            }
            ordered.extend(kept_middle);
            ordered.push(last);
            clip_chars(&ordered.join("\n\n"), MAX_TOTAL_CHARS)
        }
    };
    vec![Message {
        role: Role::User,
        content: MessageContent::Parts(vec![MessagePart::Text {
            provider_metadata: None,
            text: combined,
            start_time: None,
            end_time: None,
        }]),
    }]
}

fn trim_oldest_tool_results_if_needed(messages: &mut [Message], max_total_chars: usize) {
    let measure = |msgs: &[Message]| -> usize {
        msgs.iter()
            .map(|msg| match &msg.content {
                MessageContent::Text(s) => s.chars().count(),
                MessageContent::Parts(parts) => parts
                    .iter()
                    .map(|part| match part {
                        MessagePart::Text { text, .. } => text.chars().count(),
                        MessagePart::ToolResult { content, .. } => match content {
                            ToolContent::Text(s) => s.chars().count(),
                            ToolContent::Blocks(blocks) => blocks
                                .iter()
                                .map(|b| match b {
                                    ContentBlock::Text { text } => text.chars().count(),
                                    ContentBlock::Image { .. } => 0,
                                })
                                .sum(),
                        },
                        _ => 0,
                    })
                    .sum(),
            })
            .sum()
    };
    let mut total = measure(messages);
    if total <= max_total_chars {
        return;
    }
    const TRIM_KEEP_CHARS: usize = 2_000;
    for msg in messages.iter_mut().skip(1) {
        if total <= max_total_chars {
            break;
        }
        if msg.role != Role::ToolResult {
            continue;
        }
        let MessageContent::Parts(parts) = &mut msg.content else {
            continue;
        };
        for part in parts.iter_mut() {
            if total <= max_total_chars {
                break;
            }
            if let MessagePart::ToolResult {
                content: ToolContent::Blocks(blocks),
                ..
            } = part
            {
                for block in blocks.iter_mut() {
                    if let ContentBlock::Text { text } = block {
                        let len = text.chars().count();
                        if len > TRIM_KEEP_CHARS + 80 {
                            let clipped = clip_chars(text, TRIM_KEEP_CHARS);
                            let saved = len.saturating_sub(clipped.chars().count() + 50);
                            *text = format!(
                                "{clipped}\n… [earlier tool output trimmed for synthesis budget]"
                            );
                            total = total.saturating_sub(saved);
                        }
                    }
                }
            }
        }
    }
}

async fn run_single_shot_with_retry(
    auxiliary: &Arc<AuxiliaryModelHost>,
    params: &ToolAuditParams,
    messages: Vec<Message>,
    initial_prompt_text: String,
    deadline: Instant,
    cancel: CancellationToken,
) -> Result<AuxiliaryReply, AuxiliaryError> {
    let reply = run_single_shot(
        auxiliary,
        &params.model,
        &params.system_prompt,
        messages,
        params.max_output_tokens,
        &params.session_id,
        &params.reasoning_effort,
        deadline,
        cancel.clone(),
    )
    .await?;
    if reply.text.trim().is_empty()
        && !params.reasoning_effort.eq_ignore_ascii_case("low")
        && deadline
            .checked_duration_since(Instant::now())
            .is_some_and(|rem| rem >= Duration::from_secs(6))
    {
        if let Ok(retried) = run_single_shot(
            auxiliary,
            &params.model,
            &params.system_prompt,
            vec![Message {
                role: Role::User,
                content: MessageContent::Parts(vec![MessagePart::Text {
                    provider_metadata: None,
                    text: initial_prompt_text,
                    start_time: None,
                    end_time: None,
                }]),
            }],
            params.max_output_tokens,
            &params.session_id,
            "low",
            deadline,
            cancel,
        )
        .await
            && !retried.text.trim().is_empty()
        {
            return Ok(retried);
        }
    }
    Ok(reply)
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
    task_base_head: Option<&str>,
    focus_files: &[String],
    allowed_refs: &[String],
    cancel: &CancellationToken,
) -> (String, bool) {
    match call.name.as_str() {
        "critic_read_file" => {
            if let Some(git_ref) = call
                .input
                .get("ref")
                .and_then(serde_json::Value::as_str)
                .map(str::trim)
                .filter(|r| !r.is_empty())
            {
                return tool_read_file_at_ref(cwd, &call.input, git_ref, allowed_refs, cancel)
                    .await;
            }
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
            let focus = focus_files.to_vec();
            match tokio::task::spawn_blocking(move || tool_search_code(&cwd, &input, &focus)).await
            {
                Ok(Ok(text)) => (text, false),
                Ok(Err(err)) => (err, true),
                Err(err) => (format!("Search task failed: {err}"), true),
            }
        }
        "critic_list_files" => {
            let cwd = cwd.to_path_buf();
            let input = call.input.clone();
            let focus = focus_files.to_vec();
            match tokio::task::spawn_blocking(move || tool_list_files(&cwd, &input, &focus)).await {
                Ok(Ok(text)) => (text, false),
                Ok(Err(err)) => (err, true),
                Err(err) => (format!("List task failed: {err}"), true),
            }
        }
        "critic_git_diff" => {
            tool_git_diff(cwd, &call.input, task_base_head, allowed_refs, cancel).await
        }
        other => (format!("Unknown read-only critic tool: {other}"), true),
    }
}

async fn tool_read_file_at_ref(
    cwd: &Path,
    input: &lacus_agent_types::JsonObject,
    git_ref: &str,
    allowed_refs: &[String],
    cancel: &CancellationToken,
) -> (String, bool) {
    if !allowed_refs.iter().any(|allowed| allowed == git_ref) {
        return (
            format!("Ref `{git_ref}` is not in the whitelisted candidate refs."),
            true,
        );
    }
    let root = match canonical_root(cwd) {
        Ok(root) => root,
        Err(err) => return (err, true),
    };
    let Some(raw_path) = input
        .get("path")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|p| !p.is_empty())
    else {
        return ("Missing required `path`".into(), true);
    };
    let rel = match resolve_git_diff_path(&root, raw_path) {
        Ok(Some(rel)) => rel,
        Ok(None) => return ("`path` must name a file inside the workspace".into(), true),
        Err(err) => return (err, true),
    };
    let rel_str = rel.to_string_lossy().replace('\\', "/");
    let spec = format!("{git_ref}:./{rel_str}");
    let mut cmd = git_workspace::git(&root);
    cmd.args(["show", &spec]);
    let text = match git_workspace::run_cancelled(cmd, GIT_DIFF_TIMEOUT, cancel).await {
        Ok(text) => text,
        Err(err) => return (format!("git show `{spec}` failed: {err}"), true),
    };
    if text.len() > MAX_SCAN_FILE_BYTES as usize * 4 {
        return (format!("`{spec}` exceeds 4 MiB read limit"), true);
    }
    if text.as_bytes()[..text.len().min(4_096)].contains(&0) {
        return (format!("`{spec}` appears to be a binary file"), true);
    }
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
    if start > total {
        return (
            format!(
                "File: {rel_str} @ {git_ref} has {total} lines; requested startLine {start} is past EOF."
            ),
            false,
        );
    }
    let mut out = format!("File: {rel_str} @ {git_ref} (lines {start}-{end} of {total})\n");
    if start <= end {
        for (idx, line) in lines[(start - 1)..end].iter().enumerate() {
            if !append_clipped_line(
                &mut out,
                start + idx,
                line,
                MAX_READ_CHARS,
                "... [truncated at character limit]\n",
            ) {
                break;
            }
        }
    }
    (crate::secret_mask::mask_secrets(&out), false)
}

fn append_clipped_line(
    out: &mut String,
    line_num: usize,
    line: &str,
    max_bytes: usize,
    notice: &str,
) -> bool {
    if out.len() >= max_bytes {
        out.push_str(notice);
        return false;
    }
    let prefix = format!("{line_num:>5} | ");
    let remaining = max_bytes.saturating_sub(out.len());
    if prefix.len() + line.len() + 1 <= remaining {
        out.push_str(&prefix);
        out.push_str(line);
        out.push('\n');
        return true;
    }
    if remaining <= prefix.len() + 1 && !line.is_empty() {
        out.push_str(notice);
        return false;
    }
    let avail = remaining.saturating_sub(prefix.len() + 1);
    let mut cut = avail.min(line.len());
    while cut > 0 && !line.is_char_boundary(cut) {
        cut -= 1;
    }
    out.push_str(&prefix);
    out.push_str(&line[..cut]);
    out.push('\n');
    out.push_str(notice);
    false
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
        if let std::path::Component::Normal(segment) = component {
            let s = segment.to_string_lossy();
            if s.eq_ignore_ascii_case(".git")
                || s.eq_ignore_ascii_case(".ssh")
                || s.eq_ignore_ascii_case(".aws")
            {
                return true;
            }
        }
    }
    let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    let lower = name.to_ascii_lowercase();
    lower == ".env"
        || lower.starts_with(".env.")
        || lower == ".npmrc"
        || lower == ".pypirc"
        || lower == ".netrc"
        || lower == ".htpasswd"
        || lower.ends_with(".pem")
        || lower.ends_with(".key")
        || lower.ends_with(".p12")
        || lower.ends_with(".pfx")
        || lower.ends_with(".kdbx")
        || lower == "id_rsa"
        || lower == "id_ed25519"
        || lower == "id_ed25519_sk"
        || lower == "id_ecdsa"
        || lower == "id_dsa"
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
    let mut header_buf = String::new();
    let mut skipping = false;
    let mut in_file_header = false;
    let mut redacted_count = 0usize;
    for line in diff.split_inclusive('\n') {
        if let Some(rest) = line.strip_prefix("diff --git ") {
            if !skipping && !header_buf.is_empty() {
                output.push_str(&header_buf);
            }
            header_buf.clear();
            in_file_header = true;
            skipping = diff_header_is_sensitive(rest);
            if skipping {
                redacted_count += 1;
                continue;
            }
            header_buf.push_str(line);
            continue;
        } else if line.starts_with("@@ ") {
            in_file_header = false;
            if !skipping && !header_buf.is_empty() {
                output.push_str(&header_buf);
                header_buf.clear();
            }
        } else if !skipping
            && in_file_header
            && let Some(raw_path) = line
                .strip_prefix("--- a/")
                .or_else(|| line.strip_prefix("+++ b/"))
                .or_else(|| line.strip_prefix("--- \"a/"))
                .or_else(|| line.strip_prefix("+++ \"b/"))
                .map(|s| s.trim_end_matches(['\r', '\n']).trim_matches('"'))
            && is_sensitive_path(Path::new(raw_path))
        {
            header_buf.clear();
            skipping = true;
            redacted_count += 1;
            continue;
        }
        if !skipping {
            if in_file_header {
                header_buf.push_str(line);
            } else {
                output.push_str(line);
            }
        }
    }
    if !skipping && !header_buf.is_empty() {
        output.push_str(&header_buf);
    }
    if redacted_count > 0 {
        if !output.is_empty() && !output.ends_with('\n') {
            output.push('\n');
        }
        output.push_str(&format!(
            "[{redacted_count} sensitive file diff(s) redacted]\n"
        ));
    }
    crate::secret_mask::mask_secrets(&output)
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
        if !append_clipped_line(
            &mut out,
            idx + 1,
            lines[idx],
            MAX_READ_CHARS,
            "... (truncated at 12KB budget)\n",
        ) {
            break;
        }
    }
    Ok(crate::secret_mask::mask_secrets(&out))
}

struct CollectedFiles {
    files: Vec<PathBuf>,
    total_candidates: usize,
    truncated_by_cap: bool,
    truncated_by_time: bool,
}

fn is_non_text_extension(path: &Path) -> bool {
    let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
        return false;
    };
    matches!(
        ext.to_ascii_lowercase().as_str(),
        "png"
            | "jpg"
            | "jpeg"
            | "gif"
            | "webp"
            | "ico"
            | "bmp"
            | "svgz"
            | "pdf"
            | "zip"
            | "tar"
            | "gz"
            | "bz2"
            | "xz"
            | "7z"
            | "wasm"
            | "woff"
            | "woff2"
            | "ttf"
            | "otf"
            | "eot"
            | "mp3"
            | "mp4"
            | "mov"
            | "webm"
            | "wav"
            | "ogg"
            | "exe"
            | "dll"
            | "so"
            | "dylib"
            | "a"
            | "o"
            | "rlib"
            | "pyc"
            | "class"
            | "jar"
            | "sqlite"
            | "db"
    )
}

fn collect_workspace_files(
    root: &Path,
    start: &Path,
    focus_files: &[String],
    filter: Option<&str>,
    deadline: Instant,
) -> CollectedFiles {
    if start.is_file() {
        let rel = start
            .strip_prefix(root)
            .unwrap_or(start)
            .to_string_lossy()
            .replace('\\', "/");
        let matches_filter = filter.is_none_or(|needle| rel.to_ascii_lowercase().contains(needle));
        if matches_filter
            && let Ok(meta) = std::fs::symlink_metadata(start)
            && !meta.file_type().is_symlink()
            && meta.is_file()
            && meta.len() <= MAX_SCAN_FILE_BYTES
            && !is_sensitive_path(start)
            && start.starts_with(root)
        {
            return CollectedFiles {
                files: vec![start.to_path_buf()],
                total_candidates: 1,
                truncated_by_cap: false,
                truncated_by_time: false,
            };
        }
        return CollectedFiles {
            files: Vec::new(),
            total_candidates: 0,
            truncated_by_cap: false,
            truncated_by_time: false,
        };
    }

    if let Some((git_files, total_candidates, truncated_by_cap)) =
        collect_git_ls_files(root, start, focus_files, filter, deadline)
    {
        return CollectedFiles {
            files: git_files,
            total_candidates,
            truncated_by_cap,
            truncated_by_time: false,
        };
    }

    let mut files = Vec::new();
    let mut truncated_by_cap = false;
    let mut truncated_by_time = false;
    let mut queue = std::collections::VecDeque::from([start.to_path_buf()]);
    while let Some(dir) = queue.pop_front() {
        if files.len() >= MAX_WALK_FILES {
            truncated_by_cap = true;
            break;
        }
        if Instant::now() >= deadline {
            truncated_by_time = true;
            break;
        }
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        let mut children: Vec<PathBuf> = entries.filter_map(|e| e.ok().map(|e| e.path())).collect();
        children.sort();
        for child in children {
            if files.len() >= MAX_WALK_FILES {
                truncated_by_cap = true;
                break;
            }
            if Instant::now() >= deadline {
                truncated_by_time = true;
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
                    queue.push_back(child);
                }
            } else if meta.is_file()
                && !is_non_text_extension(&child)
                && meta.len() <= MAX_SCAN_FILE_BYTES
                && !is_sensitive_path(&child)
                && child.starts_with(root)
            {
                if let Some(needle) = filter {
                    let rel = child
                        .strip_prefix(root)
                        .unwrap_or(&child)
                        .to_string_lossy()
                        .replace('\\', "/");
                    if !rel.to_ascii_lowercase().contains(needle) {
                        continue;
                    }
                }
                files.push(child);
            }
        }
    }
    prioritize_focus_files(root, &mut files, focus_files);
    let total_candidates = files.len();
    CollectedFiles {
        files,
        total_candidates,
        truncated_by_cap,
        truncated_by_time,
    }
}

fn collect_git_ls_files(
    root: &Path,
    start: &Path,
    focus_files: &[String],
    filter: Option<&str>,
    deadline: Instant,
) -> Option<(Vec<PathBuf>, usize, bool)> {
    const MAX_LS_FILES_BYTES: u64 = 16 * 1024 * 1024;
    let rel = start.strip_prefix(root).ok()?;
    let mut cmd = std::process::Command::new("git");
    cmd.current_dir(root)
        .args(["-c", "core.fsmonitor=false", "-c", "core.pager=cat"])
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_LITERAL_PATHSPECS", "1")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env_remove("GIT_DIR")
        .env_remove("GIT_COMMON_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .args([
            "ls-files",
            "-z",
            "--cached",
            "--others",
            "--exclude-standard",
            "--",
        ]);
    if !rel.as_os_str().is_empty() {
        cmd.arg(rel);
    } else {
        cmd.arg(".");
    }
    let mut child = cmd.spawn().ok()?;
    let stdout = child.stdout.take()?;
    let reader = std::thread::spawn(move || {
        use std::io::Read;
        let mut buf = Vec::new();
        let mut limited = stdout.take(MAX_LS_FILES_BYTES + 1);
        let _ = limited.read_to_end(&mut buf);
        buf
    });
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return None;
                }
                std::thread::sleep(Duration::from_millis(15));
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    };
    let stdout_bytes = reader.join().ok()?;
    if !status.success() || stdout_bytes.len() as u64 > MAX_LS_FILES_BYTES {
        return None;
    }
    // Prioritize focus-file directories before statting and capping so large
    // monorepos never truncate away relevant sibling files.
    let mut candidates = Vec::new();
    for raw in stdout_bytes.split(|b| *b == 0) {
        if raw.is_empty() {
            continue;
        }
        let Ok(rel_str) = std::str::from_utf8(raw) else {
            continue;
        };
        let rel_path = Path::new(rel_str);
        if !rel_path
            .components()
            .all(|c| matches!(c, std::path::Component::Normal(_)))
        {
            continue;
        }
        if let Some(needle) = filter
            && !rel_str.replace('\\', "/").to_ascii_lowercase().contains(needle)
        {
            continue;
        }
        let full = root.join(rel_path);
        if !full.starts_with(root) || is_sensitive_path(&full) || is_non_text_extension(&full) {
            continue;
        }
        candidates.push(full);
    }
    prioritize_focus_files(root, &mut candidates, focus_files);
    let total_candidates = candidates.len();
    let mut files = Vec::with_capacity(total_candidates.min(MAX_WALK_FILES));
    let mut truncated_by_cap = false;
    for full in candidates {
        let Ok(meta) = std::fs::symlink_metadata(&full) else {
            continue;
        };
        if !meta.file_type().is_symlink() && meta.is_file() && meta.len() <= MAX_SCAN_FILE_BYTES {
            if files.len() >= MAX_WALK_FILES {
                truncated_by_cap = true;
                break;
            }
            files.push(full);
        }
    }
    Some((files, total_candidates, truncated_by_cap))
}

fn prioritize_focus_files(root: &Path, files: &mut [PathBuf], focus_files: &[String]) {
    if focus_files.is_empty() {
        return;
    }
    let focus_dirs: Vec<String> = focus_files
        .iter()
        .filter_map(|p| {
            let norm = p.replace('\\', "/");
            norm.rsplit_once('/').map(|(dir, _)| format!("{dir}/"))
        })
        .collect();
    let focus_roots: Vec<String> = focus_files
        .iter()
        .filter_map(|p| {
            let norm = p.replace('\\', "/");
            let mut parts = norm.split('/');
            let first = parts.next()?;
            let second = parts.next();
            Some(match second {
                Some(seg) if matches!(first, "crates" | "packages" | "apps") => {
                    format!("{first}/{seg}/")
                }
                _ => format!("{first}/"),
            })
        })
        .collect();
    files.sort_by_key(|path| {
        let rel = path
            .strip_prefix(root)
            .unwrap_or(path)
            .to_string_lossy()
            .replace('\\', "/");
        let rank = if focus_dirs.iter().any(|dir| rel.starts_with(dir)) {
            0u8
        } else if focus_roots.iter().any(|dir| rel.starts_with(dir)) {
            1u8
        } else {
            2u8
        };
        (rank, rel)
    });
}

fn tool_search_code(
    cwd: &Path,
    input: &lacus_agent_types::JsonObject,
    focus_files: &[String],
) -> Result<String, String> {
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
    let collected = collect_workspace_files(&root, &start, focus_files, None, deadline);
    let mut matches = Vec::new();
    let mut total_chars = 0usize;
    let mut scanned = 0usize;
    let mut timed_out = collected.truncated_by_time;
    let mut hit_result_limit = false;
    'outer: for file in &collected.files {
        if Instant::now() >= deadline {
            timed_out = true;
            break;
        }
        scanned += 1;
        let Ok(bytes) = std::fs::read(file) else {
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
            .unwrap_or(file)
            .to_string_lossy()
            .replace('\\', "/");
        for (idx, line) in text.lines().enumerate() {
            if regex.is_match(line) {
                let snippet: String = line.trim().chars().take(200).collect();
                let formatted = format!("{rel}:{}: {snippet}", idx + 1);
                total_chars += formatted.len() + 1;
                matches.push(formatted);
                if matches.len() >= max_results || total_chars >= MAX_SEARCH_CHARS {
                    hit_result_limit = true;
                    break 'outer;
                }
            }
        }
    }
    let incomplete_note = if hit_result_limit {
        let total = collected.total_candidates.max(collected.files.len());
        Some(format!(
            "[RESULTS TRUNCATED at {} matches (scanned {scanned}/{total} files); narrow `path` or `pattern` to inspect remaining callers]",
            matches.len()
        ))
    } else if timed_out || collected.truncated_by_cap {
        let total = collected.total_candidates.max(collected.files.len());
        let reason = if timed_out { "time budget" } else { "file cap" };
        Some(format!(
            "[INCOMPLETE SEARCH: scanned {scanned}/{total} files before {reason}; narrow `path` or `pattern` before concluding no callers exist]"
        ))
    } else {
        None
    };
    if matches.is_empty() {
        match incomplete_note {
            Some(note) => Ok(format!("No matches for `{pattern}` in scanned files.\n{note}")),
            None => Ok(format!("No matches for `{pattern}`.")),
        }
    } else {
        let mut out = matches.join("\n");
        if let Some(note) = incomplete_note {
            out.push('\n');
            out.push_str(&note);
        }
        Ok(crate::secret_mask::mask_secrets(&out))
    }
}

fn tool_list_files(
    cwd: &Path,
    input: &lacus_agent_types::JsonObject,
    focus_files: &[String],
) -> Result<String, String> {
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
    let collected =
        collect_workspace_files(&root, &start, focus_files, filter.as_deref(), deadline);
    let mut listed = Vec::new();
    let mut matched_total = 0usize;
    for file in collected.files {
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
        matched_total += 1;
        if listed.len() < max_results {
            listed.push(rel);
        }
    }
    let truncated_by_limit = matched_total > listed.len();
    let incomplete = collected.truncated_by_cap || collected.truncated_by_time;
    if listed.is_empty() {
        if incomplete {
            Ok("[INCOMPLETE LIST: workspace scan hit limit before matching; narrow path or filter]"
                .into())
        } else {
            Ok("No matching files found.".into())
        }
    } else if truncated_by_limit && incomplete {
        Ok(format!(
            "{}\n[RESULTS TRUNCATED: showing {}/{} matching files and workspace scan hit limit ({} candidates); narrow path or filter]",
            listed.join("\n"),
            listed.len(),
            matched_total,
            collected.total_candidates
        ))
    } else if truncated_by_limit {
        Ok(format!(
            "{}\n[RESULTS TRUNCATED: showing {}/{} matching files; narrow path or filter]",
            listed.join("\n"),
            listed.len(),
            matched_total
        ))
    } else if incomplete {
        Ok(format!(
            "{}\n[INCOMPLETE LIST: workspace scan hit limit ({} candidates); narrow path or filter]",
            listed.join("\n"),
            collected.total_candidates
        ))
    } else {
        Ok(listed.join("\n"))
    }
}

/// Validates a path for `git diff -- <path>` or `git show <ref>:<path>` even
/// when the file was deleted or only exists on another ref, while still
/// blocking path traversal, symlink escapes, and sensitive paths.
fn resolve_git_diff_path(root: &Path, raw: &str) -> Result<Option<PathBuf>, String> {
    if raw.starts_with('-') || raw.contains('\0') {
        return Err("Invalid diff path".into());
    }
    if let Ok(target) = resolve_contained_path(root, raw) {
        if is_sensitive_path(&target) {
            return Err(format!("`{raw}` is blocked from critic diff inspection"));
        }
        let rel = target.strip_prefix(root).unwrap_or(&target).to_path_buf();
        return Ok((!rel.as_os_str().is_empty()).then_some(rel));
    }
    // Lexical fallback for deleted/renamed/branch-only files not present on disk.
    let candidate = Path::new(raw);
    let rel_candidate = if candidate.is_absolute() {
        let mut tail = Vec::new();
        let mut cur = candidate;
        let resolved_base = loop {
            if cur.exists() {
                break std::fs::canonicalize(cur)
                    .map_err(|_| format!("Cannot resolve parent of `{raw}`"))?;
            }
            let Some(name) = cur.file_name() else {
                return Err(format!("`{raw}` is outside the workspace"));
            };
            tail.push(name.to_os_string());
            let Some(parent) = cur.parent() else {
                return Err(format!("`{raw}` is outside the workspace"));
            };
            cur = parent;
        };
        let mut reconstructed = resolved_base;
        for part in tail.into_iter().rev() {
            reconstructed.push(part);
        }
        reconstructed
            .strip_prefix(root)
            .map(Path::to_path_buf)
            .map_err(|_| format!("`{raw}` is outside the workspace"))?
    } else {
        candidate.to_path_buf()
    };
    let mut clean = PathBuf::new();
    for comp in rel_candidate.components() {
        match comp {
            std::path::Component::CurDir => {}
            std::path::Component::Normal(part) => clean.push(part),
            std::path::Component::ParentDir
            | std::path::Component::RootDir
            | std::path::Component::Prefix(_) => {
                return Err(format!("`{raw}` escapes the workspace"));
            }
        }
    }
    if clean.as_os_str().is_empty() {
        return Ok(None);
    }
    let full = root.join(&clean);
    if is_sensitive_path(&full) {
        return Err(format!("`{raw}` is blocked from critic diff inspection"));
    }
    // Verify the nearest existing ancestor does not symlink outside `root`.
    let mut ancestor = full.parent();
    while let Some(dir) = ancestor {
        if dir.exists() {
            let canon = std::fs::canonicalize(dir)
                .map_err(|_| format!("Cannot resolve parent of `{raw}`"))?;
            if !canon.starts_with(root) {
                return Err(format!("`{raw}` escapes the workspace"));
            }
            break;
        }
        ancestor = dir.parent();
    }
    Ok(Some(clean))
}

async fn tool_git_diff(
    cwd: &Path,
    input: &lacus_agent_types::JsonObject,
    task_base_head: Option<&str>,
    allowed_refs: &[String],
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
        Some(raw) => match resolve_git_diff_path(&root, raw) {
            Ok(rel) => rel,
            Err(err) => return (err, true),
        },
        None => None,
    };

    let base_ref = task_base_head
        .filter(|sha| !sha.trim().is_empty() && sha.chars().all(|c| c.is_ascii_hexdigit()))
        .unwrap_or("HEAD");

    if let Some(target_ref) = input
        .get("ref")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|r| !r.is_empty())
    {
        if !allowed_refs.iter().any(|allowed| allowed == target_ref) {
            return (
                format!("Ref `{target_ref}` is not in the whitelisted candidate refs."),
                true,
            );
        }
        let range = format!("{base_ref}...{target_ref}");
        let stat_summary = if scoped_rel.is_none() {
            let mut stat_cmd = git_workspace::git(&root);
            stat_cmd.args(["diff", "--stat", &range, "--", "."]);
            git_workspace::run_cancelled(stat_cmd, Duration::from_secs(3), cancel)
                .await
                .map(|s| s.trim().to_owned())
                .unwrap_or_default()
        } else {
            String::new()
        };
        let mut command = git_workspace::git(&root);
        command.args(["diff", "--no-ext-diff", "--no-textconv", "--no-color", &range, "--"]);
        if let Some(rel) = &scoped_rel {
            command.arg(rel);
        } else {
            command.arg(".");
        }
        let output = git_workspace::run_cancelled(command, GIT_DIFF_TIMEOUT, cancel).await;
        if cancel.is_cancelled() {
            return ("Cancelled".into(), true);
        }
        return match output {
            Ok(text) => {
                let filtered = crate::secret_mask::mask_secrets(&filter_sensitive_diff_hunks(&text));
                if filtered.trim().is_empty() {
                    (format!("No diff found for `{range}`."), false)
                } else if scoped_rel.is_none() {
                    (
                        prioritize_and_clip_git_diff(&filtered, &stat_summary, MAX_DIFF_CHARS),
                        false,
                    )
                } else {
                    (clip_chars(&filtered, MAX_DIFF_CHARS), false)
                }
            }
            Err(err) => (format!("git diff `{range}` failed: {err}"), true),
        };
    }

    let stat_summary = if scoped_rel.is_none() {
        let mut stat_cmd = git_workspace::git(&root);
        stat_cmd.args(["diff", base_ref, "--stat", "--", "."]);
        git_workspace::run_cancelled(stat_cmd, Duration::from_secs(3), cancel)
            .await
            .map(|s| s.trim().to_owned())
            .unwrap_or_default()
    } else {
        String::new()
    };

    let mut command = git_workspace::git(&root);
    command.args(["diff", base_ref, "--no-ext-diff", "--no-textconv", "--no-color", "--"]);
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
            // Unborn HEAD (e.g. `git init && git add .` before first commit):
            // include both staged (`--cached`) and unstaged diffs so newly
            // staged files are never invisible to Critic.
            let mut staged_cmd = git_workspace::git(&root);
            staged_cmd.args(["diff", "--cached", "--no-ext-diff", "--no-textconv", "--no-color", "--"]);
            if let Some(rel) = &scoped_rel {
                staged_cmd.arg(rel);
            } else {
                staged_cmd.arg(".");
            }
            let staged = git_workspace::run_cancelled(staged_cmd, GIT_DIFF_TIMEOUT, cancel)
                .await
                .unwrap_or_default();
            let mut fallback = git_workspace::git(&root);
            fallback.args(["diff", "--no-ext-diff", "--no-textconv", "--no-color", "--"]);
            if let Some(rel) = &scoped_rel {
                fallback.arg(rel);
            } else {
                fallback.arg(".");
            }
            match git_workspace::run_cancelled(fallback, GIT_DIFF_TIMEOUT, cancel).await {
                Ok(unstaged) => {
                    if staged.trim().is_empty() {
                        unstaged
                    } else if unstaged.trim().is_empty() {
                        staged
                    } else {
                        format!("{staged}\n{unstaged}")
                    }
                }
                Err(err) => {
                    if !staged.trim().is_empty() {
                        staged
                    } else {
                        return (format!("git diff failed: {err}"), true);
                    }
                }
            }
        }
    };
    let mut combined = filter_sensitive_diff_hunks(&diff);

    let mut untracked_cmd = git_workspace::git(&root);
    untracked_cmd.args(["ls-files", "-z", "--others", "--exclude-standard", "--"]);
    if let Some(rel) = &scoped_rel {
        untracked_cmd.arg(rel);
    } else {
        untracked_cmd.arg(".");
    }
    if let Ok(untracked_list) =
        git_workspace::run_cancelled(untracked_cmd, Duration::from_secs(3), cancel).await
    {
        let mut added = 0usize;
        for rel_line in untracked_list.split('\0') {
            if added >= MAX_UNTRACKED_DIFF_FILES {
                break;
            }
            let rel_path = rel_line.trim();
            if rel_path.is_empty() {
                continue;
            }
            let full = root.join(rel_path);
            if is_sensitive_path(&full) {
                continue;
            }
            let Ok(meta) = std::fs::symlink_metadata(&full) else {
                continue;
            };
            if meta.file_type().is_symlink() || !meta.is_file() || meta.len() > 256 * 1024 {
                continue;
            }
            let Ok(bytes) = std::fs::read(&full) else {
                continue;
            };
            if bytes[..bytes.len().min(2_048)].contains(&0) {
                continue;
            }
            let Ok(text) = std::str::from_utf8(&bytes) else {
                continue;
            };
            if !combined.is_empty() && !combined.ends_with('\n') {
                combined.push('\n');
            }
            combined.push_str(&format!("\n=== UNTRACKED NEW FILE: {rel_path} ===\n"));
            for (idx, line) in text.lines().take(80).enumerate() {
                combined.push_str(&format!("{:>4} | {}\n", idx + 1, clip_chars(line, 180)));
            }
            if text.lines().count() > 80 {
                combined.push_str("... (use critic_read_file for remaining lines)\n");
            }
            added += 1;
        }
    }

    if combined.trim().is_empty() {
        return ("No diff or untracked changes found.".into(), false);
    }
    let masked = crate::secret_mask::mask_secrets(&combined);
    let formatted = if scoped_rel.is_none() {
        prioritize_and_clip_git_diff(&masked, &stat_summary, MAX_DIFF_CHARS)
    } else {
        let total = masked.chars().count();
        if total <= MAX_DIFF_CHARS {
            masked
        } else {
            let clipped: String = masked.chars().take(MAX_DIFF_CHARS).collect();
            format!(
                "{clipped}\n... (diff truncated at {MAX_DIFF_CHARS} chars; pass a narrower `path` to inspect a specific file)"
            )
        }
    };
    (formatted, false)
}

fn parse_diff_git_b_path(header_line: &str) -> String {
    let body = header_line.strip_prefix("diff --git ").unwrap_or(header_line);
    if let Some((_, b_part)) = body.rsplit_once(" \"b/") {
        b_part.trim().trim_end_matches('"').to_owned()
    } else if let Some((_, b_part)) = body.rsplit_once(" b/") {
        b_part.trim().trim_matches('"').to_owned()
    } else {
        header_line.to_owned()
    }
}

fn diff_section_priority(path: &str) -> u8 {
    let lower = path.to_ascii_lowercase();
    let basename = lower.rsplit('/').next().unwrap_or(&lower);
    let noisy = matches!(
        basename,
        "cargo.lock"
            | "package-lock.json"
            | "pnpm-lock.yaml"
            | "yarn.lock"
            | "bun.lock"
            | "bun.lockb"
            | "go.sum"
            | "uv.lock"
            | "poetry.lock"
            | "pipfile.lock"
            | "composer.lock"
            | "gemfile.lock"
            | "flake.lock"
    ) || lower.ends_with(".min.js")
        || lower.ends_with(".min.css")
        || lower.ends_with(".snap")
        || lower.ends_with(".map");
    if noisy {
        return 4;
    }
    let is_doc_or_style = lower.ends_with(".md")
        || lower.ends_with(".txt")
        || lower.ends_with(".css")
        || lower.ends_with(".scss")
        || lower.ends_with(".svg");
    if is_doc_or_style {
        return 3;
    }
    let is_test = lower.contains("/tests/")
        || lower.starts_with("tests/")
        || lower.contains(".test.")
        || lower.contains(".spec.")
        || lower.ends_with("_test.rs")
        || lower.ends_with("_test.go");
    if is_test { 2 } else { 1 }
}

/// Splits a multi-file git diff (plus optional untracked new file sections),
/// skips lock/generated files, prepends `--stat`, and prioritizes production
/// source diffs over tests/docs so lockfiles never blind Critic or Judge.
pub(super) fn prioritize_and_clip_git_diff(
    safe_diff: &str,
    stat_summary: &str,
    max_chars: usize,
) -> String {
    let trimmed = safe_diff.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let mut sections: Vec<(u8, String, String)> = Vec::new();
    let mut current_path = String::new();
    let mut current_buf = String::new();
    for line in trimmed.lines() {
        if line.starts_with("diff --git ") {
            if !current_buf.is_empty() {
                sections.push((
                    diff_section_priority(&current_path),
                    current_path.clone(),
                    std::mem::take(&mut current_buf),
                ));
            }
            current_path = parse_diff_git_b_path(line);
        } else if let Some(rest) = line.strip_prefix("=== UNTRACKED NEW FILE: ") {
            if !current_buf.is_empty() {
                sections.push((
                    diff_section_priority(&current_path),
                    current_path.clone(),
                    std::mem::take(&mut current_buf),
                ));
            }
            current_path = rest.trim_end_matches(" ===").trim().to_owned();
        }
        current_buf.push_str(line);
        current_buf.push('\n');
    }
    if !current_buf.is_empty() {
        sections.push((
            diff_section_priority(&current_path),
            current_path,
            current_buf,
        ));
    }
    let mut skipped_noisy = Vec::new();
    sections.retain(|(prio, path, _)| {
        if *prio >= 4 {
            skipped_noisy.push(path.clone());
            false
        } else {
            true
        }
    });
    sections.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    let mut out = String::new();
    if !stat_summary.trim().is_empty() {
        out.push_str("Diff stat:\n");
        out.push_str(&clip_chars(stat_summary.trim(), 1_500));
        out.push_str("\n\n");
    }
    if !skipped_noisy.is_empty() {
        out.push_str(&format!(
            "[Skipped lock/generated diffs: {}]\n\n",
            skipped_noisy.join(", ")
        ));
    }
    let reserve_footer = 300usize;
    let remaining = max_chars
        .saturating_sub(out.chars().count())
        .saturating_sub(reserve_footer);
    let section_lens: Vec<usize> = sections
        .iter()
        .map(|(_, _, body)| body.trim().chars().count())
        .collect();
    let allocs = super::allocate_diff_budgets(&section_lens, remaining, 1_600);
    let mut used = 0usize;
    let mut omitted_files = Vec::new();
    for ((_, path, body), target_alloc) in sections.into_iter().zip(allocs) {
        if used >= remaining || target_alloc == 0 {
            omitted_files.push(path);
            continue;
        }
        let budget = (remaining - used).min(target_alloc);
        let chunk = clip_chars(body.trim(), budget);
        used += chunk.chars().count() + 2;
        out.push_str(&chunk);
        out.push_str("\n\n");
    }
    if !omitted_files.is_empty() {
        let preview: Vec<&str> = omitted_files.iter().take(12).map(String::as_str).collect();
        let extra = omitted_files.len().saturating_sub(preview.len());
        if extra > 0 {
            out.push_str(&format!(
                "[Omitted diffs for {} file(s) due to budget: {}, ... +{} more; pass a narrower `path` to inspect]\n",
                omitted_files.len(),
                preview.join(", "),
                extra
            ));
        } else {
            out.push_str(&format!(
                "[Omitted diffs for {} file(s) due to budget: {}; pass a narrower `path` to inspect]\n",
                omitted_files.len(),
                preview.join(", ")
            ));
        }
    }
    out.trim_end().to_owned()
}
