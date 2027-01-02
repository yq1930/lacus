//! The auxiliary-model operation: one binding and one run, shared by every
//! owner of model selection.
//!
//! The owner resolves the model, the configuration it would send for a
//! Session request and its declared output limit, then calls [`complete`].
//! Whoever owns model selection exports the operation with [`provide`], so a
//! profile that serves a model offers the same `auxiliaryModel` name to
//! Session parts ([AuxiliaryModel §4.3](../../../docs/design/appserver/auxiliary-model.md#43-named-binding)).
use crate::host::{
    AuxiliaryError, AuxiliaryErrorCode, AuxiliaryModelHost, AuxiliaryReply, AuxiliaryRequest,
    AuxiliaryToolReply, CompleteAuxiliary, HostError, HostErrorKind, ModelChunk, ModelConnection,
    ModelFailureFacts, ModelFailureOrigin, ModelHost, ModelStopReason, ModelStream,
    ResolveModelConnection, reasoning_config,
};
use crate::model_provider::{invoke_with_recovery, session_request};
use futures_util::StreamExt;
use lacus_agent_types::{
    AnthropicThinkingType, MessagePart, ModelCapabilitySnapshot, ModelConfig, ModelId,
    ModelRequest, SystemPrompt, ThinkingType, ToolCall, ToolDefinition,
};
use rutis::Ctx;
use rutis::host::CtxHost;
use rutis_bridge::session::{Error, HostDispatch, Reply, Value};
use serde::Deserialize;
use serde_json::json;
use sha2::{Digest, Sha256};
use std::sync::Arc;
use std::time::Instant;
use tokio_util::sync::CancellationToken;

/// The efforts an auxiliary call asks for, in order: the first the model
/// declares for its protocol applies, by the mapping compaction uses
/// (ContextCompaction §13.2). A brief reasoning comes first, since a review's
/// verdict is a judgment; turning reasoning off is the fallback. A model that
/// declares neither keeps the reasoning it is configured with.
const QUIET_EFFORTS: [&str; 2] = ["low", "none"];
/// The efforts a short caller (under 1024 output tokens) asks for, in order:
/// disabling reasoning first, since a small output must not be spent inside
/// thinking when the model can turn it off cleanly.
const SHORT_QUIET_EFFORTS: [&str; 2] = ["none", "low"];
/// The output a reply may use when the caller names no limit and the model
/// does not reason: a title or a verdict is a few dozen tokens.
const SHORT_OUTPUT_TOKENS: u64 = 2048;
/// The same with a low effort, which still reasons briefly before answering.
const LOW_EFFORT_OUTPUT_TOKENS: u64 = 8192;
/// The same for a model that keeps the reasoning it is configured with: room
/// for that reasoning, so it is not cut off before the answer.
const REASONING_OUTPUT_TOKENS: u64 = 32768;

/// What the model's owner resolves before the shared run.
pub struct AuxiliaryTarget {
    /// The model the caller named; the owner never substitutes another.
    pub model: ModelId,
    /// The configuration the owner would send for a Session request.
    pub config: ModelConfig,
    pub capability_snapshot: Option<ModelCapabilitySnapshot>,
    /// The model's declared output limit.
    pub max_output_tokens: u64,
}

/// Checks the caller's request before an owner admits it. Each owner calls
/// this first, so an invalid request is neither admitted nor logged;
/// [`complete`] does not repeat the check.
pub fn check(request: &AuxiliaryRequest) -> Result<(), AuxiliaryError> {
    if request.messages.is_empty() {
        return Err(invalid("messages must not be empty"));
    }
    if request.max_output_tokens == Some(0) {
        return Err(invalid("maxOutputTokens must be positive"));
    }
    Ok(())
}

/// Runs one auxiliary call: one non-streaming request with no tools and no
/// Timeline, under the shared retry and credential-recovery policy. The
/// connection comes from the owner's resolver; credentials never leave it.
/// The owner checked the request with [`check`] before this run.
///
/// A short answer is all an auxiliary call wants, so it asks for a low
/// effort, or no reasoning where the model offers no low effort, and, unless
/// the caller names a limit, for a short output ([`quiet`]). A call for a
/// Session carries its id.
pub async fn complete(
    host: &ModelHost,
    connection: &dyn ResolveModelConnection,
    target: AuxiliaryTarget,
    request: AuxiliaryRequest,
    cancel: &CancellationToken,
) -> Result<AuxiliaryReply, AuxiliaryError> {
    let reply = complete_with_tools(host, connection, target, request, Vec::new(), cancel).await?;
    Ok(AuxiliaryReply {
        text: reply.text,
        stop_reason: reply.stop_reason,
        usage: reply.usage,
    })
}

/// Runs one auxiliary call that may offer a bounded set of read-only tools.
/// When `tools` is empty, behaves identically to [`complete`] (and refuses any
/// unoffered tool stop).
pub async fn complete_with_tools(
    host: &ModelHost,
    connection: &dyn ResolveModelConnection,
    target: AuxiliaryTarget,
    request: AuxiliaryRequest,
    tools: Vec<ToolDefinition>,
    cancel: &CancellationToken,
) -> Result<AuxiliaryToolReply, AuxiliaryError> {
    let limit = target.max_output_tokens;
    let mut tools_offered = !tools.is_empty();
    let prompt_cache_key =
        auxiliary_prompt_cache_key(request.system.as_deref().unwrap_or(""), &tools);
    let mut model_request = ModelRequest::new(
        target.model.provider_id,
        target.model.model_id,
        request.messages,
    );
    model_request.system = request
        .system
        .map(|text| Arc::new(SystemPrompt::Text(text)));
    model_request.tools = tools_offered.then(|| Arc::new(tools));
    let mut metadata = model_request.metadata.take().unwrap_or_default();
    metadata
        .extensions
        .insert("promptCacheKey".into(), json!(prompt_cache_key));
    model_request.metadata = Some(metadata);
    model_request.capability_snapshot = target.capability_snapshot;
    model_request.config = Some(target.config);
    let model_request = Arc::new(model_request);
    let model_request = match &request.session_id {
        Some(session_id) => session_request(&model_request, session_id),
        None => model_request,
    };
    let resolved = connection
        .resolve(model_request.clone(), cancel.clone())
        .await?;
    let model_request = quiet(
        &model_request,
        &resolved.connection,
        request.max_output_tokens,
        request.reasoning_effort.as_deref(),
        limit,
    );
    invoke_with_recovery(
        host,
        &model_request,
        resolved,
        cancel,
        &mut tools_offered,
        |stream, tools_offered, attempt, _replay_safe| Box::pin(collect(stream, attempt, *tools_offered)),
        crate::model_provider::RetryScope::Side,
    )
    .await
    .map_err(AuxiliaryError::from)
}

fn auxiliary_prompt_cache_key(system: &str, tools: &[ToolDefinition]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut hasher = Sha256::new();
    hasher.update(system.as_bytes());
    if !tools.is_empty() {
        hasher.update(b"\0tools:");
        for tool in tools {
            hasher.update(tool.name.as_bytes());
            hasher.update(b",");
        }
    }
    let digest = hasher.finalize();
    let mut key = String::with_capacity("lacus:aux:".len() + 16);
    key.push_str("lacus:aux:");
    for byte in &digest[..8] {
        key.push(HEX[(byte >> 4) as usize] as char);
        key.push(HEX[(byte & 0x0f) as usize] as char);
    }
    key
}

/// The request with its reasoning turned down to the first of
/// [`QUIET_EFFORTS`] the model declares, and its output bounded: the
/// caller's limit, else one that fits how much the model still reasons. A
/// model that reasons and declares neither effort keeps its configuration.
/// No limit exceeds the model's own.
fn quiet(
    request: &Arc<ModelRequest>,
    connection: &ModelConnection,
    asked: Option<u32>,
    requested_effort: Option<&str>,
    limit: u64,
) -> Arc<ModelRequest> {
    let base = request.config.clone().unwrap_or_default();
    let snapshot = request.capability_snapshot.as_ref();
    let effort_cascade: Vec<&str> = match requested_effort.map(str::trim).filter(|s| !s.is_empty())
    {
        Some("max") => vec!["max", "xhigh", "ultra", "high", "medium", "low"],
        Some("high") => vec!["high", "medium", "low"],
        Some("medium") => vec!["medium", "low"],
        Some("low") => vec!["low", "none"],
        Some("none") => vec!["none", "low"],
        Some(other) => vec![other, "high", "medium", "low"],
        None if asked.is_some_and(|tokens| tokens < 1024) => SHORT_QUIET_EFFORTS.to_vec(),
        None => QUIET_EFFORTS.to_vec(),
    };
    let explicit_high_reasoning = matches!(
        requested_effort.map(str::trim),
        Some("max" | "xhigh" | "ultra" | "high" | "medium")
    );
    let lowered = match (connection, snapshot) {
        (ModelConnection::Http(http), Some(snapshot)) if snapshot.capabilities.reasoning => {
            effort_cascade.iter().find_map(|effort| {
                reasoning_config(&base, snapshot, http.protocol, effort)
                    .ok()
                    .map(|config| (*effort, config))
            })
        }
        _ => None,
    };
    let reasons = snapshot.is_none_or(|snapshot| snapshot.capabilities.reasoning);
    let selected_effort = lowered.as_ref().map(|(effort, _)| *effort);
    let (mut config, output) = match lowered {
        Some(("none", config)) => (config, SHORT_OUTPUT_TOKENS),
        Some(("low", config)) => (config, LOW_EFFORT_OUTPUT_TOKENS),
        Some((_, config)) => (config, REASONING_OUTPUT_TOKENS),
        None if !reasons => (base, SHORT_OUTPUT_TOKENS),
        None => (base, REASONING_OUTPUT_TOKENS),
    };
    let requested = asked.map_or(output, u64::from);
    let mut max_tokens = requested.min(limit);
    if let Some(budget) = thinking_budget(&config) {
        // Some protocols require max_tokens to exceed the thinking budget;
        // leaving room for the answer keeps a small output from being spent
        // entirely inside thinking.
        max_tokens = max_tokens.max(budget.saturating_add(requested).min(limit));
    } else if reasons
        && selected_effort != Some("none")
        && reasoning_is_active(&config, snapshot)
    {
        // Effort-based and default-on reasoning models (OpenAI o3/GPT-5,
        // Anthropic adaptive, Bedrock reasoning, DeepSeek-R1/V4, Gemini 2.5+)
        // have no numeric `budget_tokens`; reserve headroom so caller caps are
        // not spent solely inside thinking before the final answer/verdict.
        let headroom = if explicit_high_reasoning
            && !matches!(selected_effort, Some("low" | "none"))
        {
            match selected_effort {
                Some("medium") => 16_384u64.max(requested),
                _ => REASONING_OUTPUT_TOKENS.max(requested),
            }
        } else if selected_effort.is_some() {
            1024u64
                .saturating_add(requested)
                .min(LOW_EFFORT_OUTPUT_TOKENS)
        } else {
            LOW_EFFORT_OUTPUT_TOKENS
        };
        max_tokens = max_tokens.max(headroom.min(limit));
    }
    config.max_tokens = Some(max_tokens as f64);
    crate::context_policy::clamp_thinking_budget_to_max_tokens(&mut config, max_tokens as f64);
    let mut quiet = (**request).clone();
    quiet.config = Some(config);
    Arc::new(quiet)
}

fn active_effort(config: &ModelConfig) -> Option<&str> {
    let effort = config
        .reasoning
        .as_ref()
        .and_then(|r| r.effort.as_deref())
        .or_else(|| {
            config
                .provider_options
                .as_ref()
                .and_then(|o| o.anthropic.as_ref())
                .and_then(|a| a.effort.as_deref())
        })
        .or_else(|| {
            config
                .provider_options
                .as_ref()
                .and_then(|o| o.openai.as_ref())
                .and_then(|o| o.reasoning_effort.as_deref())
        })
        .or_else(|| {
            config
                .provider_options
                .as_ref()
                .and_then(|o| o.openai_compatible.as_ref())
                .and_then(|o| o.reasoning_effort.as_deref())
        })
        .or_else(|| {
            config
                .provider_options
                .as_ref()
                .and_then(|o| o.xai.as_ref())
                .and_then(|x| x.reasoning_effort.as_deref())
        })
        .or_else(|| {
            config
                .provider_options
                .as_ref()
                .and_then(|o| o.deepseek.as_ref())
                .and_then(|d| d.reasoning_effort.as_deref())
        })
        .or_else(|| {
            config
                .provider_options
                .as_ref()
                .and_then(|o| o.moonshotai.as_ref())
                .and_then(|m| m.reasoning_effort.as_deref())
        })
        .or_else(|| {
            config
                .provider_options
                .as_ref()
                .and_then(|o| o.zenmux.as_ref())
                .and_then(|z| z.reasoning_effort.as_deref())
        })
        .or_else(|| {
            config
                .provider_options
                .as_ref()
                .and_then(|o| o.aihubmix.as_ref())
                .and_then(|a| a.reasoning_effort.as_deref())
        });
    effort.filter(|e| !e.is_empty() && !e.eq_ignore_ascii_case("none"))
}

fn reasoning_explicitly_disabled(config: &ModelConfig) -> bool {
    if config.reasoning.as_ref().is_some_and(|r| {
        r.effort
            .as_deref()
            .is_some_and(|e| e.eq_ignore_ascii_case("none"))
    }) {
        return true;
    }
    if let Some(options) = config.provider_options.as_ref() {
        if options.anthropic.as_ref().is_some_and(|a| {
            a.thinking
                .as_ref()
                .is_some_and(|t| t.thinking_type == Some(AnthropicThinkingType::Disabled))
                || a.effort
                    .as_deref()
                    .is_some_and(|e| e.eq_ignore_ascii_case("none"))
        }) {
            return true;
        }
        if options.openai.as_ref().is_some_and(|o| {
            o.reasoning_effort
                .as_deref()
                .is_some_and(|e| e.eq_ignore_ascii_case("none"))
        }) {
            return true;
        }
        if options.openai_compatible.as_ref().is_some_and(|o| {
            o.enable_thinking == Some(false)
                || o.thinking
                    .as_ref()
                    .and_then(|t| t.thinking_type)
                    == Some(ThinkingType::Disabled)
                || o.reasoning_effort
                    .as_deref()
                    .is_some_and(|e| e.eq_ignore_ascii_case("none"))
        }) {
            return true;
        }
        if [
            options.xai.as_ref(),
            options.deepseek.as_ref(),
            options.moonshotai.as_ref(),
            options.zenmux.as_ref(),
            options.aihubmix.as_ref(),
        ]
        .into_iter()
        .flatten()
        .any(|o| {
            o.reasoning_effort
                .as_deref()
                .is_some_and(|e| e.eq_ignore_ascii_case("none"))
        }) {
            return true;
        }
        if options.gemini.as_ref().is_some_and(|g| {
            g.thinking_config
                .as_ref()
                .is_some_and(|t| t.thinking_budget == Some(0.0))
        }) {
            return true;
        }
    }
    false
}

fn reasoning_is_active(config: &ModelConfig, snapshot: Option<&ModelCapabilitySnapshot>) -> bool {
    if reasoning_explicitly_disabled(config) {
        return false;
    }
    if thinking_budget(config).is_some() {
        return true;
    }
    if active_effort(config).is_some()
        || config.reasoning.as_ref().is_some_and(|r| r.enabled.is_some())
    {
        return true;
    }
    if config
        .provider_options
        .as_ref()
        .and_then(|o| o.anthropic.as_ref())
        .and_then(|a| a.thinking.as_ref())
        .is_some_and(|t| {
            matches!(
                t.thinking_type,
                Some(AnthropicThinkingType::Adaptive | AnthropicThinkingType::Enabled)
            )
        })
    {
        return true;
    }
    snapshot.is_some_and(|s| s.capabilities.reasoning)
}

/// The positive thinking budget the configuration still carries, from the
/// generic reasoning field or the native Anthropic thinking configuration.
/// Bedrock carries its thinking budget in `config.reasoning`.
pub(crate) fn thinking_budget(config: &ModelConfig) -> Option<u64> {
    if reasoning_explicitly_disabled(config) {
        return None;
    }
    let positive = |value: Option<f64>| {
        value
            .filter(|budget| budget.is_finite() && *budget > 0.0)
            .map(|budget| budget.ceil() as u64)
    };
    let generic = positive(
        config
            .reasoning
            .as_ref()
            .and_then(|reasoning| reasoning.budget_tokens),
    );
    let anthropic = positive(
        config
            .provider_options
            .as_ref()
            .and_then(|options| options.anthropic.as_ref())
            .and_then(|anthropic| anthropic.thinking.as_ref())
            .filter(|thinking| thinking.thinking_type != Some(AnthropicThinkingType::Disabled))
            .and_then(|thinking| thinking.budget_tokens),
    );
    generic.into_iter().chain(anthropic).max()
}

/// Bounds a side call's `maxTokens` allowance (including when omitted),
/// keeping at least 256 tokens for the answer above any thinking budget and
/// staying within the model's declared `max_output_tokens`.
pub(crate) fn cap_side_max_tokens(request: &mut ModelRequest, desired_cap: f64) {
    let snapshot = request.capability_snapshot.clone();
    let model_max = snapshot
        .as_ref()
        .map(|snapshot| snapshot.capabilities.max_output_tokens as f64)
        .filter(|&limit| limit > 0.0);
    let config = request.config.get_or_insert_default();
    let mut min_floor = if let Some(budget) = thinking_budget(config) {
        budget as f64 + desired_cap.max(256.0)
    } else if reasoning_is_active(config, snapshot.as_ref()) {
        let effort_floor: f64 = match active_effort(config) {
            Some(e) if e.eq_ignore_ascii_case("minimal") || e.eq_ignore_ascii_case("low") => 2048.0,
            Some(e) if e.eq_ignore_ascii_case("medium") => 4096.0,
            _ => 8192.0,
        };
        effort_floor.max(desired_cap)
    } else {
        desired_cap
    };
    if let Some(model_max) = model_max {
        min_floor = min_floor.min(model_max);
    }
    if config
        .max_tokens
        .is_none_or(|current| current > min_floor)
    {
        config.max_tokens = Some(min_floor);
    }
    if let Some(final_max) = config.max_tokens {
        crate::context_policy::clamp_thinking_budget_to_max_tokens(config, final_max);
    }
}

/// Records one finished call under `auxiliary.complete`: provider, model,
/// outcome, duration and token usage, never request or reply content.
pub fn record(model: &ModelId, started: Instant, result: Result<&AuxiliaryReply, &AuxiliaryError>) {
    let outcome = match result {
        Ok(_) => "completed",
        Err(error) => match error.code {
            AuxiliaryErrorCode::ModelUnavailable => "model_unavailable",
            AuxiliaryErrorCode::Cancelled => "cancelled",
            AuxiliaryErrorCode::InvalidRequest | AuxiliaryErrorCode::Failed => "failed",
        },
    };
    let usage = result.ok().and_then(|reply| reply.usage.as_ref());
    tracing::info!(
        target: "auxiliary.complete",
        provider_id = %model.provider_id,
        model_id = %model.model_id,
        outcome,
        duration_ms = started.elapsed().as_millis() as u64,
        prompt_tokens = usage.map(|usage| usage.prompt_tokens),
        completion_tokens = usage.map(|usage| usage.completion_tokens),
    );
}

/// Provides one owner's operation as the Rust port and under the shared
/// `auxiliaryModel` name Session parts inject.
pub fn provide(ctx: &Ctx, operation: Arc<dyn CompleteAuxiliary>) -> rutis::Result<()> {
    ctx.provide(AuxiliaryModelHost(operation.clone()))?;
    ctx.provide_at(
        rutis_bridge::session::host_key("auxiliaryModel"),
        Arc::new(Binding(operation)) as Arc<dyn HostDispatch>,
    )?;
    Ok(())
}

/// The language-neutral form of one owner's operation: the call shape, its
/// optional cancellation function, and the error `{code, message}`.
struct Binding(Arc<dyn CompleteAuxiliary>);

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct CompleteRequest {
    model: ModelInput,
    request: AuxiliaryRequest,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ModelInput {
    provider_id: String,
    model_id: String,
}

impl HostDispatch for Binding {
    fn methods(&self) -> Option<serde_json::Value> {
        Some(json!({"complete": "async"}))
    }

    fn invoke(&self, method: &str, args: Value) -> Reply {
        if method != "complete" {
            return Err(Error::Value(format!(
                "unknown auxiliaryModel method {method}"
            )));
        }
        let mut args = args
            .list()
            .map_err(|_| failure(invalid("Invalid auxiliaryModel arguments")))?
            .into_iter();
        let request = args
            .next()
            .ok_or_else(|| failure(invalid("Missing auxiliaryModel request")))?;
        let CompleteRequest { model, request } = request
            .json()
            .ok()
            .and_then(|request| serde_json::from_value(request).ok())
            .ok_or_else(|| failure(invalid("Invalid auxiliaryModel request")))?;
        let model = ModelId {
            provider_id: model.provider_id,
            model_id: model.model_id,
        };
        let cancelled = match args.next() {
            None | Some(Value::Undefined) => None,
            Some(Value::Reference(reference)) if reference.is_function() => Some(reference),
            Some(_) => return Err(failure(invalid("Invalid auxiliaryModel cancellation"))),
        };
        if args.next().is_some() {
            return Err(failure(invalid("Too many auxiliaryModel arguments")));
        }
        let operation = self.0.clone();
        Ok(Value::future(async move {
            let cancel = CancellationToken::new();
            let call = operation.complete(model, request, cancel.clone());
            tokio::pin!(call);
            let reply = if let Some(cancelled) = cancelled {
                tokio::select! {
                    result = &mut call => result,
                    _ = async {
                        let returned = cancelled.call_async(Value::List(vec![])).await?;
                        rutis_bridge::session::settle(returned).await
                    } => {
                        cancel.cancel();
                        call.await
                    }
                }
            } else {
                call.await
            }
            .map_err(failure)?;
            rutis_bridge::session::arg(&reply)
        }))
    }
}

fn failure(error: AuxiliaryError) -> Error {
    let code = match error.code {
        AuxiliaryErrorCode::InvalidRequest => "invalid_request",
        AuxiliaryErrorCode::ModelUnavailable => "model_unavailable",
        AuxiliaryErrorCode::Failed => "failed",
        AuxiliaryErrorCode::Cancelled => "cancelled",
    };
    rutis_bridge::exports::failure("AuxiliaryError", code, error.message, None)
}

fn invalid(message: &str) -> AuxiliaryError {
    AuxiliaryError {
        code: AuxiliaryErrorCode::InvalidRequest,
        message: message.into(),
    }
}

async fn collect(
    stream: ModelStream,
    attempt: CancellationToken,
    tools_offered: bool,
) -> Result<AuxiliaryToolReply, HostError> {
    let (mut text, mut current_thinking, mut usage, mut stop_reason) =
        (String::new(), String::new(), None, None);
    let mut thinking_blocks: Vec<String> = Vec::new();
    let mut tool_calls: Vec<ToolCall> = Vec::new();
    let mut content_parts: Vec<MessagePart> = Vec::new();
    let mut stream = stream;
    loop {
        let chunk = tokio::select! {
            biased;
            _ = attempt.cancelled() => {
                return Err(HostError::Cancelled("Model invocation cancelled".into()));
            }
            chunk = stream.next() => chunk,
        };
        let Some(chunk) = chunk else { break };
        match chunk? {
            ModelChunk::Thinking(delta) => current_thinking.push_str(&delta),
            ModelChunk::ThinkingEnd { thinking: full } => {
                if !full.is_empty() {
                    thinking_blocks.push(full);
                    current_thinking.clear();
                } else if !current_thinking.is_empty() {
                    thinking_blocks.push(std::mem::take(&mut current_thinking));
                }
            }
            ModelChunk::Text(delta) => text.push_str(&delta),
            ModelChunk::ToolUse(call) => tool_calls.push(call),
            ModelChunk::Content(parts) => content_parts = parts,
            ModelChunk::Usage(value) => usage = Some(value),
            ModelChunk::MessageStop { reason, .. } => stop_reason = Some(reason),
            _ => {}
        }
    }
    if !current_thinking.is_empty() {
        thinking_blocks.push(current_thinking);
    }
    let stop_reason = stop_reason.ok_or_else(truncated_stream)?;
    if stop_reason == ModelStopReason::ToolUse && !tools_offered {
        return Err(HostError::failed(
            "Model stopped for a tool it was not offered",
        ));
    }
    if content_parts.is_empty()
        && (!thinking_blocks.is_empty() || !text.is_empty() || !tool_calls.is_empty())
    {
        for block in thinking_blocks {
            content_parts.push(MessagePart::Thinking {
                provider_metadata: None,
                thinking: block,
                start_time: None,
                end_time: None,
            });
        }
        if !text.is_empty() {
            content_parts.push(MessagePart::Text {
                provider_metadata: None,
                text: text.clone(),
                start_time: None,
                end_time: None,
            });
        }
        for call in &tool_calls {
            content_parts.push(MessagePart::ToolUse {
                provider_metadata: None,
                id: call.id.clone(),
                name: call.name.clone(),
                input: call.input.clone(),
                start_time: None,
            });
        }
    } else if !tool_calls.is_empty() {
        for call in &tool_calls {
            let exists = content_parts
                .iter()
                .any(|part| matches!(part, MessagePart::ToolUse { id, .. } if id == &call.id));
            if !exists {
                content_parts.push(MessagePart::ToolUse {
                    provider_metadata: None,
                    id: call.id.clone(),
                    name: call.name.clone(),
                    input: call.input.clone(),
                    start_time: None,
                });
            }
        }
    }
    Ok(AuxiliaryToolReply {
        text,
        tool_calls,
        parts: content_parts,
        stop_reason,
        usage,
    })
}

fn truncated_stream() -> HostError {
    HostError::Failed {
        message: "Model stream ended without a stop".into(),
        budget: None,
        kind: HostErrorKind::Other,
        model: Some(Box::new(ModelFailureFacts {
            origin: ModelFailureOrigin::StreamEvent,
            error_type: Some(ModelFailureFacts::TRUNCATED.to_owned()),
            message: None,
            request_id: None,
            transient: true,
            retry_after: None,
        })),
        presentation: None,
    }
}
