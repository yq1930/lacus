mod content;

use std::{
    collections::{HashMap, HashSet},
    time::Duration,
};

use aimux_core::{
    AbortSignal, AiMuxError, ErrorCause,
    parse_tool_call::parse_json_input,
    result::StreamResult,
    shared::SharedProviderMetadata,
    stream_part::StreamPart,
    tool::RawToolCall,
    types::{FinishReasonUnified, Usage as NativeUsage, Warning},
};
use futures_util::StreamExt;
use lacus_agent_capabilities::host::{
    HostError, HostErrorKind, ModelChunk, ModelFailureFacts, ModelFailureOrigin, ModelProtocol,
    ModelStopReason, ModelStream,
};
use lacus_agent_types::{MessagePart, ToolCall, Usage};
use serde_json::Value;
use tokio_util::sync::CancellationToken;

use crate::request::ToolNames;

/// How long a request waits for the reply to start or continue before the
/// connection counts as lost. It bounds one wait, never the whole reply, so a
/// reply that keeps streaming is not cut however long it takes.
pub(crate) const STREAM_IDLE_TIMEOUT: Duration = Duration::from_secs(300);

pub(crate) fn convert(
    result: StreamResult,
    tool_names: ToolNames,
    protocol: ModelProtocol,
    cancel: CancellationToken,
    abort: AbortSignal,
    generation: CancellationToken,
    lease: tokio_util::task::task_tracker::TaskTrackerToken,
    idle_timeout: Duration,
) -> ModelStream {
    let StreamResult { mut stream, .. } = result;
    Box::pin(async_stream::stream! {
        let lease = lease;
        let message_id = uuid::Uuid::new_v4().to_string();
        let mut calls = HashMap::<String, String>::new();
        let preserve = !matches!(protocol, ModelProtocol::OpenaiChat | ModelProtocol::OpenaiCompatible);
        let mut parts = Vec::new();
        let mut blocks = HashMap::new();
        let mut tool_blocks = HashMap::new();
        let mut block_active = HashSet::new();
        let mut ended_inputs = HashSet::new();
        let mut completed_calls = HashSet::new();
        let mut thinking = HashMap::<String, String>::new();
        let idle = tokio::time::sleep(idle_timeout);
        tokio::pin!(idle);
        let terminal = loop {
            let next = tokio::select! {
                biased;
                _ = generation.cancelled() => {
                    break Some(Err(HostError::classified(HostErrorKind::OwnerClosed, "Aimux owner is closed")));
                }
                _ = cancel.cancelled() => {
                    break Some(Err(HostError::Cancelled("Model request cancelled".into())));
                }
                _ = idle.as_mut() => {
                    break Some(Err(idle_failure(format!(
                        "the stream delivered nothing for {} seconds",
                        idle_timeout.as_secs()
                    ))));
                }
                next = stream.next() => next,
            };
            let Some(next) = next else { break None };
            let part = match next {
                Ok(part) => part,
                Err(failure) => break Some(Err(error(failure, &cancel))),
            };
            idle.as_mut()
                .reset(tokio::time::Instant::now() + idle_timeout);
            match part {
                StreamPart::StreamStart { warnings } => {
                    let mut unsupported = None;
                    for warning in warnings {
                        match warning {
                            Warning::Unsupported { feature, details } => {
                                if details.is_some() && is_downgraded_param_warning(&feature) {
                                    tracing::warn!(
                                        feature = %feature,
                                        details = details.as_deref().unwrap_or_default(),
                                        "aimux downgraded unsupported sampling/thinking parameter; continuing stream"
                                    );
                                    continue;
                                }
                                unsupported = Some(HostError::classified(HostErrorKind::Unsupported, format!(
                                    "Unsupported model parameter: {feature}"
                                )));
                                break;
                            }
                            Warning::Compatibility { .. } => {
                                tracing::debug!(warning_kind = "compatibility", "aimux warning");
                            }
                            Warning::Deprecated { .. } => {
                                tracing::debug!(warning_kind = "deprecated", "aimux warning");
                            }
                            Warning::Other { .. } => {
                                tracing::debug!(warning_kind = "other", "aimux warning");
                            }
                        }
                    }
                    if let Some(failure) = unsupported {
                        break Some(Err(failure));
                    }
                    yield Ok(ModelChunk::MessageStart { message_id: message_id.clone() });
                }
                StreamPart::TextStart { id, provider_metadata } => {
                    if !block_active.insert((false, id.clone())) {
                        break Some(Err(error(AiMuxError::invalid_response_data("Duplicate content block start"), &cancel)));
                    }
                    if preserve {
                        let metadata = match content::metadata(protocol, provider_metadata.as_ref()) { Ok(metadata) => metadata, Err(error) => break Some(Err(error)) };
                        blocks.insert((false, id), parts.len());
                        parts.push(MessagePart::Text { text: String::new(), start_time: None, end_time: None, provider_metadata: metadata });
                    }
                }
                StreamPart::ReasoningStart { id, provider_metadata } => {
                    if !block_active.insert((true, id.clone())) {
                        break Some(Err(error(AiMuxError::invalid_response_data("Duplicate content block start"), &cancel)));
                    }
                    thinking.insert(id.clone(), String::new());
                    if preserve {
                        let metadata = match reasoning_metadata(protocol, provider_metadata.as_ref()) { Ok(metadata) => metadata, Err(error) => break Some(Err(error)) };
                        blocks.insert((true, id), parts.len());
                        parts.push(MessagePart::Thinking { thinking: String::new(), start_time: None, end_time: None, provider_metadata: metadata });
                    }
                }
                StreamPart::TextDelta { id, delta, provider_metadata } => {
                    if preserve {
                        let metadata = match content::metadata(protocol, provider_metadata.as_ref()) { Ok(metadata) => metadata, Err(error) => break Some(Err(error)) };
                        let Some(part) = blocks.get(&(false, id)).and_then(|index| parts.get_mut(*index)) else {
                            break Some(Err(error(AiMuxError::invalid_response_data("Missing text block"), &cancel)));
                        };
                        if let MessagePart::Text { text, .. } = part { text.push_str(&delta); }
                        content::update(part, metadata);
                    }
                    if !delta.is_empty() { yield Ok(ModelChunk::Text(delta)); }
                }
                StreamPart::ReasoningDelta { id, delta, provider_metadata } => {
                    let Some(thought) = thinking.get_mut(&id) else {
                        break Some(Err(error(AiMuxError::invalid_response_data("Missing reasoning block"), &cancel)));
                    };
                    thought.push_str(&delta);
                    if preserve {
                        let metadata = match content::metadata(protocol, provider_metadata.as_ref()) { Ok(metadata) => metadata, Err(error) => break Some(Err(error)) };
                        let Some(part) = blocks.get(&(true, id)).and_then(|index| parts.get_mut(*index)) else {
                            break Some(Err(error(AiMuxError::invalid_response_data("Missing reasoning content"), &cancel)));
                        };
                        if let MessagePart::Thinking { thinking, .. } = part { thinking.push_str(&delta); }
                        content::update(part, metadata);
                    }
                    if !delta.is_empty() { yield Ok(ModelChunk::Thinking(delta)); }
                }
                end @ (StreamPart::TextEnd { .. } | StreamPart::ReasoningEnd { .. }) => {
                    let reasoning = matches!(&end, StreamPart::ReasoningEnd { .. });
                    let (id, provider_metadata) = match end { StreamPart::TextEnd { id, provider_metadata } | StreamPart::ReasoningEnd { id, provider_metadata } => (id, provider_metadata), _ => unreachable!() };
                    block_active.remove(&(reasoning, id.clone()));
                    if preserve {
                        let metadata = match content::metadata(protocol, provider_metadata.as_ref()) { Ok(metadata) => metadata, Err(error) => break Some(Err(error)) };
                        let Some(part) = blocks.remove(&(reasoning, id.clone())).and_then(|index| parts.get_mut(index)) else {
                            break Some(Err(error(AiMuxError::invalid_response_data("Missing ended block"), &cancel)));
                        };
                        content::update(part, metadata);
                    }
                    if reasoning {
                        yield Ok(ModelChunk::ThinkingEnd { thinking: thinking.remove(&id).unwrap_or_default() });
                    } else {
                        yield Ok(ModelChunk::TextEnd);
                    }
                }
                StreamPart::ToolInputStart { id, tool_name, provider_executed, provider_metadata, .. } => {
                    if provider_executed == Some(true) {
                        break Some(Err(HostError::failed("Provider-executed tools are not supported")));
                    }
                    if completed_calls.contains(&id) || calls.contains_key(&id) {
                        break Some(Err(error(AiMuxError::invalid_response_data("Duplicate tool call start"), &cancel)));
                    }
                    let name = tool_names.original(&tool_name).to_owned();
                    calls.insert(id.clone(), name.clone());
                    if preserve {
                        let metadata = match content::metadata(protocol, provider_metadata.as_ref()) { Ok(metadata) => metadata, Err(error) => break Some(Err(error)) };
                        tool_blocks.insert(id.clone(), parts.len());
                        parts.push(MessagePart::ToolUse { id: id.clone(), name: name.clone(), input: Default::default(), start_time: None, provider_metadata: metadata });
                    }
                    yield Ok(ModelChunk::ToolStart { id, name });
                }
                StreamPart::ToolInputDelta { id, delta, .. } => {
                    let Some(name) = calls.get(&id).cloned() else {
                        continue;
                    };
                    yield Ok(ModelChunk::ToolArguments { id, name, delta });
                }
                StreamPart::ToolInputEnd { id, .. } => {
                    if !completed_calls.contains(&id) {
                        ended_inputs.insert(id);
                    }
                }
                StreamPart::ToolCall(raw) => {
                    let RawToolCall { tool_call_id, tool_name, input, provider_executed, dynamic, provider_metadata } = raw;
                    let name = tool_names.original(&tool_name).to_owned();
                    if completed_calls.contains(&tool_call_id) || calls.get(&tool_call_id).is_some_and(|started| started != &name) {
                        break Some(Err(error(AiMuxError::invalid_response_data("Duplicate or mismatched tool call"), &cancel)));
                    }
                    if provider_executed == Some(true) {
                        break Some(Err(HostError::failed("Provider-executed tools are not supported")));
                    }
                    let raw = RawToolCall {
                        tool_call_id, tool_name, input, provider_executed, dynamic,
                        provider_metadata,
                    };
                    let input = match parse_json_input(&raw) {
                        Ok(Value::Object(input)) => input,
                        Ok(Value::String(inner)) => match repair_tool_json_input(&raw, Some(&inner)) {
                            Some(input) => input,
                            None => break Some(Err(HostError::failed("Tool arguments must be a JSON object"))),
                        },
                        Ok(_) => break Some(Err(HostError::failed("Tool arguments must be a JSON object"))),
                        Err(failure) => match repair_tool_json_input(&raw, None) {
                            Some(input) => input,
                            None => break Some(Err(error(failure, &cancel))),
                        },
                    };
                    let name = tool_names.original(&raw.tool_name).to_owned();
                    let started = calls.remove(&raw.tool_call_id).is_some();
                    let id = raw.tool_call_id.clone();
                    ended_inputs.remove(&id);
                    completed_calls.insert(id.clone());
                    if preserve {
                        let metadata = match content::metadata(protocol, raw.provider_metadata.as_ref()) { Ok(metadata) => metadata, Err(error) => break Some(Err(error)) };
                        if let Some(index) = tool_blocks.remove(&id) {
                            let part = &mut parts[index];
                            if let MessagePart::ToolUse { input: arguments, .. } = part { *arguments = input.clone(); }
                            content::update(part, metadata);
                        } else {
                            parts.push(MessagePart::ToolUse { id: id.clone(), name: name.clone(), input: input.clone(), start_time: None, provider_metadata: metadata });
                        }
                    }
                    drop(raw);
                    if !started {
                        yield Ok(ModelChunk::ToolStart { id: id.clone(), name: name.clone() });
                    }
                    yield Ok(ModelChunk::ToolUse(ToolCall { id, name, input }));
                }
                StreamPart::Finish { finish_reason, usage, .. } => {
                    let reason = match finish_reason.unified {
                        FinishReasonUnified::Stop => ModelStopReason::EndTurn,
                        FinishReasonUnified::ToolCalls => ModelStopReason::ToolUse,
                        FinishReasonUnified::Length => ModelStopReason::MaxTokens,
                        FinishReasonUnified::ContentFilter => {
                            break Some(Err(HostError::failed("Model output was blocked by a content filter")));
                        }
                        FinishReasonUnified::Error => {
                            break Some(Err(HostError::failed("Model generation failed")));
                        }
                        FinishReasonUnified::Other => {
                            break Some(Err(HostError::failed("Model returned an unsupported finish reason")));
                        }
                    };
                    if reason != ModelStopReason::MaxTokens && (!block_active.is_empty() || !calls.is_empty() || !ended_inputs.is_empty()) {
                        break Some(Err(error(AiMuxError::invalid_response_data("Model finished with incomplete blocks or tool calls"), &cancel)));
                    }
                    let reason = if reason == ModelStopReason::EndTurn && !completed_calls.is_empty() {
                        ModelStopReason::ToolUse
                    } else {
                        reason
                    };
                    break Some(Ok((usage_chunk(usage), reason)));
                }
                StreamPart::Error { error: failure } => break Some(Err(error(failure, &cancel))),
                StreamPart::ToolResult(_) | StreamPart::ToolApprovalRequest(_) => {
                    break Some(Err(HostError::failed("Provider-executed tool results are not supported")));
                }
                StreamPart::File(_) | StreamPart::ReasoningFile(_) => {
                    break Some(Err(HostError::failed("Generated files are not supported")));
                }
                StreamPart::Source(_) => {
                    tracing::debug!("ignoring model source result");
                }
                StreamPart::ResponseMetadata(_)
                | StreamPart::Raw { .. }
                | StreamPart::Custom { .. } => {}
            }
        };

        if matches!(terminal, Some(Err(_))) {
            abort.abort();
        }
        drop(stream);
        drop(calls);
        drop(thinking);
        drop(tool_names);
        drop(abort);
        drop(lease);

        match terminal {
            Some(Ok((usage, reason))) => {
                if preserve && reason != ModelStopReason::MaxTokens { yield Ok(ModelChunk::Content(parts)); }
                if let Some(usage) = usage {
                    yield Ok(ModelChunk::Usage(usage));
                }
                yield Ok(ModelChunk::MessageStop { message_id, reason });
            }
            Some(Err(failure)) => yield Err(failure),
            None => {}
        }
    })
}

/// The metadata of a reasoning block. A Bedrock reasoning block without a
/// signature or redacted payload is still a Bedrock block, so it is stored as
/// an unsigned one; the converter leaves such a block out of a replayed
/// request, and the metadata only keeps its origin readable.
fn reasoning_metadata(
    protocol: ModelProtocol,
    value: Option<&SharedProviderMetadata>,
) -> Result<Option<lacus_agent_types::ContentMetadata>, HostError> {
    let metadata = content::metadata(protocol, value)?;
    if metadata.is_none() && protocol == ModelProtocol::Bedrock {
        return Ok(Some(lacus_agent_types::ContentMetadata::Bedrock {
            signature: None,
        }));
    }
    Ok(metadata)
}

fn usage_chunk(usage: NativeUsage) -> Option<Usage> {
    let prompt_tokens = usage.input_tokens.total?;
    let completion_tokens = usage.output_tokens.total?;
    let raw = usage.raw.as_ref();
    let raw_u64 = |key: &str| raw.and_then(|value| value.get(key)).and_then(Value::as_u64);
    let details = raw
        .and_then(|value| value.get("prompt_tokens_details"))
        .and_then(Value::as_object);
    let details_u64 = |key: &str| details.and_then(|obj| obj.get(key)).and_then(Value::as_u64);
    let completion_details = raw
        .and_then(|value| value.get("completion_tokens_details"))
        .and_then(Value::as_object);
    let output_details = raw
        .and_then(|value| value.get("output_tokens_details"))
        .and_then(Value::as_object);
    let cache_creation = raw
        .and_then(|value| value.get("cache_creation"))
        .and_then(Value::as_object);
    let ephemeral_5m = cache_creation
        .and_then(|obj| obj.get("ephemeral_5m_input_tokens"))
        .and_then(Value::as_u64);
    let ephemeral_1h = cache_creation
        .and_then(|obj| obj.get("ephemeral_1h_input_tokens"))
        .and_then(Value::as_u64);
    // Multi-provider fallback for OpenAI-compatible gateways (DeepSeek, Moonshot/Kimi,
    // Alibaba/Qwen, Anthropic-compatible routers). Prefer non-zero native values
    // over raw fallbacks, while allowing a raw hit count to override a zero placeholder.
    let raw_cache_read = raw_u64("prompt_cache_hit_tokens")
        .or_else(|| raw_u64("cached_tokens"))
        .or_else(|| raw_u64("cache_read_input_tokens"))
        .or_else(|| details_u64("cached_tokens"));
    let cache_read_u64 = usage
        .input_tokens
        .cache_read
        .map(u64::from)
        .filter(|&tokens| tokens > 0)
        .or(raw_cache_read)
        .or_else(|| usage.input_tokens.cache_read.map(u64::from));
    let raw_cache_write = raw_u64("cache_creation_input_tokens")
        .or_else(|| details_u64("cache_creation_input_tokens"))
        .or_else(|| details_u64("cache_write_tokens"))
        .or_else(|| match (ephemeral_5m, ephemeral_1h) {
            (None, None) => None,
            (a, b) => Some(a.unwrap_or(0) + b.unwrap_or(0)),
        });
    let cache_write_u64 = usage
        .input_tokens
        .cache_write
        .map(u64::from)
        .filter(|&tokens| tokens > 0)
        .or(raw_cache_write)
        .or_else(|| usage.input_tokens.cache_write.map(u64::from));
    let cache_read = cache_read_u64.map(|tokens| tokens as f64);
    let cache_write = cache_write_u64.map(|tokens| tokens as f64);
    let cache_write_1h = ephemeral_1h
        .filter(|&tokens| tokens > 0)
        .map(|tokens| tokens as f64);
    // Anthropic-via-OpenAI gateways sometimes forward Anthropic's uncached
    // `input_tokens` directly into `prompt_tokens` without adding cache read
    // and creation tokens. Normalize only when Anthropic-style raw cache fields
    // are present and `prompt_tokens` is strictly smaller than their sum.
    let raw_prompt = u64::from(prompt_tokens);
    let anthropic_cache_fields = raw_u64("cache_read_input_tokens").is_some()
        || raw_u64("cache_creation_input_tokens").is_some();
    let cache_sum = cache_read_u64.unwrap_or(0) + cache_write_u64.unwrap_or(0);
    let effective_prompt = if anthropic_cache_fields && raw_prompt < cache_sum {
        raw_prompt.saturating_add(cache_sum)
    } else {
        raw_prompt
    };
    let reasoning_tokens = usage
        .output_tokens
        .reasoning
        .map(u64::from)
        .filter(|&tokens| tokens > 0)
        .or_else(|| {
            raw_u64("reasoning_tokens")
                .or_else(|| {
                    completion_details
                        .and_then(|obj| obj.get("reasoning_tokens"))
                        .and_then(Value::as_u64)
                })
                .or_else(|| {
                    output_details
                        .and_then(|obj| {
                            obj.get("reasoning_tokens")
                                .or_else(|| obj.get("thinking_tokens"))
                        })
                        .and_then(Value::as_u64)
                })
                .filter(|&tokens| tokens > 0)
        })
        .map(|tokens| tokens as f64);
    Some(Usage {
        prompt_tokens: effective_prompt as f64,
        completion_tokens: f64::from(completion_tokens),
        total_tokens: effective_prompt.saturating_add(u64::from(completion_tokens)) as f64,
        cache_read_tokens: cache_read,
        cache_write_tokens: cache_write,
        cache_write_1h_tokens: cache_write_1h,
        reasoning_tokens,
        cost: None,
        currency: None,
    })
}

/// The failure of a request that waited [`STREAM_IDLE_TIMEOUT`] without the
/// reply starting or continuing: a lost connection, which the recovery policy
/// retries while the attempt committed nothing.
pub(crate) fn idle_failure(reason: String) -> HostError {
    HostError::Failed {
        message: format!("timeout: {reason}"),
        budget: None,
        kind: HostErrorKind::Transport,
        model: Some(Box::new(ModelFailureFacts {
            origin: ModelFailureOrigin::Transport,
            error_type: None,
            message: Some(reason),
            request_id: None,
            transient: true,
            retry_after: None,
        })),
        presentation: None,
    }
}

pub(crate) fn error(failure: AiMuxError, cancel: &CancellationToken) -> HostError {
    if matches!(failure, AiMuxError::Aborted(_)) && cancel.is_cancelled() {
        return HostError::Cancelled("Model request cancelled".into());
    }
    // The strict stream reports its failures as `Other` caused by the
    // `InvalidResponseData` it found; that has to classify as
    // `InvalidResponseData` itself, not as a transport failure.
    let failure = match failure {
        AiMuxError::Other {
            message: _,
            cause: Some(ErrorCause::AiMux(inner)),
        } if matches!(inner.as_ref(), AiMuxError::InvalidResponseData { .. }) => *inner,
        failure => failure,
    };
    let mut model = None;
    let classification = match &failure {
        AiMuxError::ApiCall(detail) => {
            let view = detail.data.as_ref().map(|data| {
                data.pointer("/response/error")
                    .or_else(|| data.get("error"))
                    .unwrap_or(data)
            });
            let field_str = |name: &str| {
                view.and_then(|value| value.get(name))
                    .and_then(|value| match value {
                        Value::String(s) => Some(s.clone()),
                        Value::Number(n) => Some(n.to_string()),
                        _ => None,
                    })
            };
            let normalize = |value: &str| {
                let value = value.trim();
                (!value.is_empty()).then(|| value.to_ascii_lowercase())
            };
            let code = field_str("code").and_then(|value| normalize(&value));
            let error_type = field_str("type").and_then(|value| normalize(&value));
            let provider_code = detail.provider_code.as_deref().and_then(normalize);
            let origin = match detail.origin {
                aimux_core::ApiCallErrorOrigin::Transport => Some(ModelFailureOrigin::Transport),
                aimux_core::ApiCallErrorOrigin::HttpResponse => {
                    Some(ModelFailureOrigin::HttpResponse)
                }
                aimux_core::ApiCallErrorOrigin::StreamEvent => {
                    Some(ModelFailureOrigin::StreamEvent)
                }
                _ => None,
            };
            if let Some(origin) = origin {
                let codes = [
                    code.as_deref(),
                    error_type.as_deref(),
                    provider_code.as_deref(),
                ];
                let permanent = codes.iter().flatten().any(|code| {
                    matches!(
                        *code,
                        "insufficient_quota"
                            | "quota_exceeded"
                            | "billing_error"
                            | "credit_exhausted"
                            | "invalid_api_key"
                            | "authentication_error"
                            | "invalid_request_error"
                            | "context_length_exceeded"
                            | "context_too_long"
                            | "max_tokens_exceeded"
                            | "content_policy_violation"
                            | "safety_block"
                            | "moderation_block"
                    )
                });
                let transient_code = codes.iter().flatten().any(|code| {
                    matches!(
                        *code,
                        "rate_limit_exceeded"
                            | "rate_limit_error"
                            | "too_many_requests"
                            | "request_timeout"
                            | "timeout"
                            | "server_error"
                            | "internal_error"
                            | "bad_gateway"
                            | "gateway_timeout"
                            | "upstream_error"
                            | "provider_error"
                            | "api_error"
                            | "service_unavailable"
                            | "engine_overloaded"
                            | "model_overloaded"
                            | "server_busy"
                            | "overloaded_error"
                            | "resource_exhausted"
                            | "unavailable"
                            | "internal"
                            | "deadline_exceeded"
                            | "throttlingexception"
                            | "serviceunavailableexception"
                            | "internalserverexception"
                            | "modeltimeoutexception"
                    ) || code.parse::<u16>().ok().is_some_and(|status| {
                        matches!(status, 408 | 429 | 500 | 502..=504 | 520..=527 | 529)
                    })
                });
                let transient = if origin == ModelFailureOrigin::StreamEvent {
                    // A stream-event failure carries the response's HTTP status,
                    // not the event's. Use the normalized event codes or an
                    // explicit provider retryability signal.
                    !permanent && (transient_code || detail.is_retryable)
                } else {
                    !permanent
                        && !matches!(detail.status_code, Some(409 | 501 | 505))
                        && (origin == ModelFailureOrigin::Transport
                            || transient_code
                            || matches!(
                                detail.status_code,
                                Some(408 | 429 | 500 | 502..=504 | 520..=527 | 529)
                            ))
                };
                let request_id = detail.response_headers.as_ref().and_then(|headers| {
                    ["x-request-id", "request-id", "x-amzn-requestid"]
                        .iter()
                        .find_map(|name| headers.get(*name))
                        .cloned()
                });
                model = Some(Box::new(ModelFailureFacts {
                    origin,
                    error_type,
                    message: view
                        .and_then(|value| value.get("message"))
                        .and_then(Value::as_str)
                        .filter(|value| !value.trim().is_empty())
                        .map(|_| detail.message.clone()),
                    request_id,
                    transient,
                    retry_after: failure
                        .retry_after_hint()
                        .map(|ms| std::time::Duration::from_millis(ms as u64)),
                }));
            }
            HostErrorKind::Http {
                status: detail.status_code,
                code,
            }
        }
        AiMuxError::InvalidArgument { .. } | AiMuxError::InvalidPrompt { .. } => {
            HostErrorKind::InvalidRequest
        }
        AiMuxError::UnsupportedFunctionality(_) => HostErrorKind::Unsupported,
        AiMuxError::Other { .. } | AiMuxError::Timeout(_) => {
            model = Some(Box::new(ModelFailureFacts {
                origin: ModelFailureOrigin::Transport,
                error_type: None,
                message: None,
                request_id: None,
                transient: true,
                retry_after: failure
                    .retry_after_hint()
                    .map(|ms| std::time::Duration::from_millis(ms as u64)),
            }));
            HostErrorKind::Transport
        }
        // A strict stream that closed without its terminal event: the reply
        // was cut off, which only the caller can judge safe to retry.
        AiMuxError::InvalidResponseData { message, .. }
            if message.starts_with("Strict stream: the stream ended without") =>
        {
            model = Some(Box::new(ModelFailureFacts {
                origin: ModelFailureOrigin::Transport,
                error_type: Some(ModelFailureFacts::TRUNCATED.into()),
                message: None,
                request_id: None,
                transient: false,
                retry_after: None,
            }));
            HostErrorKind::Other
        }
        // A truncated SSE JSON frame or proxy HTML error page delivered over
        // HTTP 200 surfaces as `JsonParse`; classify it as a truncated
        // transport failure so uncommitted turns retry transparently without
        // duplicating already-committed output.
        AiMuxError::JsonParse { .. } => {
            model = Some(Box::new(ModelFailureFacts {
                origin: ModelFailureOrigin::Transport,
                error_type: Some(ModelFailureFacts::TRUNCATED.into()),
                message: None,
                request_id: None,
                transient: false,
                retry_after: None,
            }));
            HostErrorKind::Other
        }
        _ => HostErrorKind::Other,
    };
    let (kind, message) = error_message(failure);
    tracing::debug!(error_kind = kind, "aimux request failed");
    HostError::Failed {
        kind: classification,
        message,
        budget: None,
        model,
        presentation: None,
    }
}

fn transport_cause_detail(detail: &aimux_core::ApiCallError) -> Option<String> {
    if detail.status_code.is_some()
        || detail.origin != aimux_core::ApiCallErrorOrigin::Transport
    {
        return None;
    }
    fn walk_source<'a>(
        source: &'a aimux_core::SourceError,
        base: &str,
        best: &mut Option<&'a str>,
    ) {
        let msg = source.message.trim();
        if !msg.is_empty()
            && msg != base
            && !base.contains(msg)
            && !msg.contains("http://")
            && !msg.contains("https://")
        {
            *best = Some(msg);
        }
        if let Some(next) = source.cause.as_deref() {
            walk_source(next, base, best);
        }
    }
    fn walk_cause<'a>(cause: &'a ErrorCause, base: &str, best: &mut Option<&'a str>) {
        match cause {
            ErrorCause::Source(source) => walk_source(source, base, best),
            ErrorCause::AiMux(inner) => {
                if let AiMuxError::ApiCall(inner_detail) = inner.as_ref() {
                    let msg = inner_detail.message.trim();
                    if !msg.is_empty()
                        && msg != base
                        && !base.contains(msg)
                        && !msg.contains("http://")
                        && !msg.contains("https://")
                    {
                        *best = Some(msg);
                    }
                    if let Some(next) = inner_detail.cause.as_ref() {
                        walk_cause(next, base, best);
                    }
                }
            }
        }
    }
    let cause = detail.cause.as_ref()?;
    let mut best = None;
    walk_cause(cause, detail.message.trim(), &mut best);
    best.map(|text| text.chars().take(160).collect())
}

fn error_message(failure: AiMuxError) -> (&'static str, String) {
    match failure {
        AiMuxError::ApiCall(detail) => {
            tracing::debug!(
                status = detail.status_code,
                provider_code = detail.provider_code.as_deref(),
                "aimux API call failed"
            );
            let root_cause = transport_cause_detail(&detail);
            let mut message = format!("ApiCall: {detail}");
            if let Some(root) = root_cause {
                message.push_str(&format!(": {root}"));
            }
            if let Some(code) = detail.provider_code {
                message.push_str(&format!(" (provider code: {code})"));
            }
            ("api_call", message)
        }
        AiMuxError::InvalidToolInput {
            tool_name, cause, ..
        } => {
            let hint = safe_json_parse_hint(&cause);
            let message = match hint {
                Some(hint) => {
                    format!("InvalidToolInput: invalid arguments for tool '{tool_name}' ({hint})")
                }
                None => format!("InvalidToolInput: invalid arguments for tool '{tool_name}'"),
            };
            ("invalid_tool_input", message)
        }
        AiMuxError::ToolCallRepair { cause, .. } => (
            "tool_call_repair",
            format!("ToolCallRepair: {}", error_message(*cause).1),
        ),
        AiMuxError::Retry(mut retry) => (
            "retry",
            match retry.errors.pop() {
                Some(failure) => format!("Retry: {}", error_message(failure).1),
                None => "Retry: failed without recorded errors".into(),
            },
        ),
        AiMuxError::JsonParse { message, cause } => {
            let hint = cause.as_ref().and_then(safe_json_parse_hint);
            let sanitized = match hint {
                Some(hint) => format!("json_parse: invalid JSON response ({hint})"),
                None => {
                    let head = message
                        .split_once("\nError message:")
                        .map(|(_, err)| err.trim())
                        .unwrap_or_else(|| message.trim());
                    let clipped: String = head.chars().take(240).collect();
                    if clipped.is_empty() {
                        "json_parse: invalid JSON response".into()
                    } else {
                        format!("json_parse: {clipped}")
                    }
                }
            };
            ("json_parse", sanitized)
        }
        failure => {
            let kind = match &failure {
                AiMuxError::JsonParse { .. } => "json_parse",
                AiMuxError::InvalidResponseData { .. } => "invalid_response_data",
                AiMuxError::NoSuchTool { .. } => "no_such_tool",
                AiMuxError::InvalidArgument { .. } => "invalid_argument",
                AiMuxError::InvalidPrompt { .. } => "invalid_prompt",
                AiMuxError::TokenExpired(_) => "token_expired",
                AiMuxError::UnsupportedFunctionality(_) => "unsupported_functionality",
                AiMuxError::NoSuchModel { .. } => "no_such_model",
                AiMuxError::NoSuchProvider { .. } => "no_such_provider",
                AiMuxError::Timeout(_) => "timeout",
                AiMuxError::Aborted(_) => "aborted",
                AiMuxError::Other { .. } => "other",
                _ => "other",
            };
            (kind, format!("{kind}: {failure}"))
        }
    }
}

#[cfg(test)]
mod tests;

/// Returns true when a `Warning::Unsupported` feature is a sampling/thinking
/// parameter that the upstream provider already stripped or degraded before
/// sending the HTTP request.
fn is_downgraded_param_warning(feature: &str) -> bool {
    matches!(
        feature,
        "temperature"
            | "topP"
            | "topK"
            | "top_p"
            | "top_k"
            | "frequencyPenalty"
            | "presencePenalty"
            | "maxOutputTokens"
            | "reasoning"
            | "reasoningEffort"
            | "reasoningSummary"
            | "promptCacheRetention"
            | "promptCacheOptions"
            | "providerOptions.anthropic.thinking"
            | "providerOptions.anthropic.effort"
            | "providerOptions.openai.reasoningEffort"
            | "providerOptions.openai.promptCacheRetention"
            | "providerOptions.openai.promptCacheOptions"
    )
}

/// Purely deterministic, no-guesswork repair for common LLM JSON argument
/// glitches (markdown fences, double-stringified JSON objects, raw control
/// characters inside string literals, trailing commas, or a single stray
/// trailing `}`). Always re-validates via `parse_json_input` so
/// prototype-pollution and JS integer rules still apply.
fn repair_tool_json_input(
    raw: &RawToolCall,
    double_stringified: Option<&str>,
) -> Option<serde_json::Map<String, Value>> {
    let try_parse = |candidate: &str| -> Option<serde_json::Map<String, Value>> {
        if !candidate.trim_start().starts_with('{') {
            return None;
        }
        let probe = RawToolCall {
            tool_call_id: raw.tool_call_id.clone(),
            tool_name: raw.tool_name.clone(),
            input: candidate.to_owned(),
            provider_executed: raw.provider_executed,
            dynamic: raw.dynamic,
            provider_metadata: None,
        };
        match parse_json_input(&probe) {
            Ok(Value::Object(map)) => Some(map),
            _ => None,
        }
    };

    let source = double_stringified.unwrap_or(raw.input.as_str());
    let trimmed = source.trim();
    let unfenced = strip_markdown_json_fence(trimmed).trim();

    if (double_stringified.is_some() || unfenced != trimmed)
        && let Some(map) = try_parse(unfenced)
    {
        return Some(map);
    }

    let escaped = escape_unescaped_json_control_chars(unfenced);
    if escaped != unfenced
        && let Some(map) = try_parse(&escaped)
    {
        return Some(map);
    }

    let no_trailing_commas = strip_trailing_json_commas(&escaped);
    if no_trailing_commas != escaped
        && let Some(map) = try_parse(&no_trailing_commas)
    {
        return Some(map);
    }

    let candidate = no_trailing_commas.trim();
    if candidate.starts_with('{')
        && candidate.ends_with('}')
        && let Some(trimmed_brace) = candidate.strip_suffix('}')
        && let Some(map) = try_parse(trimmed_brace)
    {
        return Some(map);
    }

    None
}

/// Escapes unescaped literal `\n`, `\r`, and `\t` bytes appearing inside JSON
/// string literals while leaving structural whitespace and already-escaped
/// sequences untouched.
fn escape_unescaped_json_control_chars(text: &str) -> String {
    if !text.trim_start().starts_with('{') {
        return text.to_owned();
    }
    let mut out = String::with_capacity(text.len());
    let mut in_string = false;
    let mut escaped = false;
    for ch in text.chars() {
        if in_string {
            if escaped {
                out.push(ch);
                escaped = false;
            } else {
                match ch {
                    '\\' => {
                        out.push(ch);
                        escaped = true;
                    }
                    '"' => {
                        out.push(ch);
                        in_string = false;
                    }
                    '\n' => out.push_str("\\n"),
                    '\r' => out.push_str("\\r"),
                    '\t' => out.push_str("\\t"),
                    '\u{0008}' => out.push_str("\\b"),
                    '\u{000c}' => out.push_str("\\f"),
                    c if (c as u32) < 0x20 => {
                        use std::fmt::Write;
                        let _ = write!(out, "\\u{:04x}", c as u32);
                    }
                    _ => out.push(ch),
                }
            }
        } else {
            if ch == '"' {
                in_string = true;
            }
            out.push(ch);
        }
    }
    out
}

fn strip_markdown_json_fence(text: &str) -> &str {
    let Some(rest) = text.strip_prefix("```") else {
        return text;
    };
    let Some(nl) = rest.find('\n') else {
        return text;
    };
    let lang = rest[..nl].trim();
    if !lang.is_empty() && !lang.eq_ignore_ascii_case("json") {
        return text;
    }
    let body = &rest[nl + 1..];
    body.trim_end().strip_suffix("```").map(str::trim).unwrap_or(text)
}

fn strip_trailing_json_commas(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut in_string = false;
    let mut escaped = false;
    let mut i = 0;
    while i < bytes.len() {
        let ch = input[i..].chars().next().unwrap();
        let len = ch.len_utf8();
        if in_string {
            out.push(ch);
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_string = false;
            }
            i += len;
            continue;
        }
        if ch == '"' {
            in_string = true;
            out.push(ch);
            i += len;
            continue;
        }
        if ch == ',' {
            let mut j = i + len;
            while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                j += 1;
            }
            if j < bytes.len() && matches!(bytes[j], b'}' | b']') {
                i += len;
                continue;
            }
        }
        out.push(ch);
        i += len;
    }
    out
}

/// Extracts only safe, content-free JSON parser diagnostics (category + line/col)
/// from `InvalidToolInput`'s cause without ever echoing raw `tool_input` bytes.
fn safe_json_parse_hint(cause: &ErrorCause) -> Option<String> {
    let raw_msg = match cause {
        ErrorCause::Source(source) => source.message.as_str(),
        ErrorCause::AiMux(inner) => match inner.as_ref() {
            AiMuxError::JsonParse { message, .. } => message.as_str(),
            _ => return None,
        },
    };
    let first_line = raw_msg.lines().next().unwrap_or_default().trim();
    if first_line.is_empty() {
        return None;
    }
    if first_line.contains("forbidden prototype") {
        return Some("forbidden prototype property".into());
    }
    let prefix = if first_line.starts_with("EOF while parsing") {
        "EOF while parsing JSON"
    } else if first_line.starts_with("trailing comma") {
        "trailing comma"
    } else if first_line.starts_with("trailing characters") {
        "trailing characters"
    } else if first_line.starts_with("key must be a string") {
        "key must be a string"
    } else if first_line.starts_with("invalid escape") {
        "invalid escape"
    } else if first_line.starts_with("control character") {
        "unescaped control character"
    } else if first_line.starts_with("expected ") {
        "JSON syntax error"
    } else {
        "malformed JSON"
    };
    if let Some(pos) = first_line.find("at line ") {
        let loc: String = first_line[pos..]
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || *c == ' ')
            .collect();
        let loc = loc.trim();
        if !loc.is_empty() {
            return Some(format!("{prefix} {loc}"));
        }
    }
    Some(prefix.into())
}
