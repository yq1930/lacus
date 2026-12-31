use super::error;
use crate::config::ProviderKind;
use aimux_core::options::CallOptions;
use aimux_core::shared::provider_namespace;
use lacus_agent_capabilities::host::HostError;
use lacus_agent_types::{AnthropicThinkingType, ModelConfig, ModelRequest};
use serde_json::{Map, Value, json};

pub(super) fn apply(
    request: &ModelRequest,
    config: &ModelConfig,
    kind: &ProviderKind,
    options: &mut CallOptions,
) -> Result<(), HostError> {
    let generic = config.reasoning.as_ref();
    let providers = config.provider_options.as_ref();
    let mut fields = Map::new();
    let mut thinking = Map::new();
    if let Some(reasoning) = generic {
        if reasoning.effort.as_deref() == Some("none")
            && (reasoning.enabled.is_some()
                || reasoning.budget_tokens.is_some_and(|budget| budget != 0.0))
        {
            return Err(error(
                request,
                "config.reasoning",
                "conflicting reasoning enable and disable settings",
            ));
        }
        for (field, unsupported) in [
            (
                "budgetTokens",
                reasoning.budget_tokens.is_some()
                    && matches!(
                        kind,
                        ProviderKind::OpenaiResponses
                            | ProviderKind::Xai
                            | ProviderKind::XaiResponses
                    ),
            ),
            (
                "summary",
                reasoning.summary.is_some()
                    && !matches!(
                        kind,
                        ProviderKind::OpenaiResponses | ProviderKind::XaiResponses
                    ),
            ),
            (
                "includeThoughts",
                reasoning.include_thoughts.is_some() && *kind != ProviderKind::Gemini,
            ),
            (
                "interleavedThinking",
                reasoning.interleaved_thinking.is_some(),
            ),
        ] {
            if unsupported {
                return Err(error(
                    request,
                    &format!("config.reasoning.{field}"),
                    "not supported by this protocol",
                ));
            }
        }
        if *kind == ProviderKind::Bedrock
            && reasoning
                .effort
                .as_deref()
                .is_some_and(|effort| effort != "provider-default")
        {
            return Err(error(
                request,
                "config.reasoning.effort",
                "not supported by Bedrock",
            ));
        }
        if let Some(effort) = reasoning
            .effort
            .as_deref()
            .filter(|effort| *effort != "provider-default")
        {
            if effort == "none" && *kind == ProviderKind::Anthropic {
                thinking.insert("type".into(), json!("disabled"));
            } else if *kind == ProviderKind::Gemini {
                if let Some(parsed) = parse_gemini_reasoning_effort(effort) {
                    options.reasoning = Some(parsed);
                } else {
                    thinking.insert("thinkingLevel".into(), json!(effort));
                }
            } else {
                let field = match kind {
                    ProviderKind::OpenaiResponses
                    | ProviderKind::Xai
                    | ProviderKind::XaiResponses => "reasoningEffort",
                    ProviderKind::Anthropic => "effort",
                    ProviderKind::Gemini | ProviderKind::Bedrock => unreachable!(),
                    _ => unreachable!(),
                };
                fields.insert(field.into(), json!(effort));
            }
        }
        let budget_overridden = match kind {
            ProviderKind::Anthropic => providers
                .and_then(|p| p.anthropic.as_ref())
                .and_then(|p| p.thinking.as_ref())
                .is_some_and(|p| {
                    p.budget_tokens.is_some()
                        || matches!(
                            p.thinking_type,
                            Some(AnthropicThinkingType::Disabled | AnthropicThinkingType::Adaptive)
                        )
                }),
            ProviderKind::Gemini => providers
                .and_then(|p| p.gemini.as_ref())
                .and_then(|p| p.thinking_config.as_ref())
                .is_some_and(|p| p.thinking_budget.is_some()),
            _ => false,
        };
        if let Some(budget) = reasoning.budget_tokens.filter(|_| !budget_overridden) {
            let minimum = if *kind == ProviderKind::Gemini {
                -1.0
            } else {
                1024.0
            };
            let budget = budget_integer(request, "config.reasoning.budgetTokens", budget, minimum)?;
            thinking.insert(
                if *kind == ProviderKind::Gemini {
                    "thinkingBudget"
                } else {
                    "budgetTokens"
                }
                .into(),
                json!(budget),
            );
        }
        if let Some(summary) = reasoning.summary {
            fields.insert("reasoningSummary".into(), json!(summary));
        }
        if let Some(include) = reasoning.include_thoughts {
            thinking.insert("includeThoughts".into(), json!(include));
        }
        if *kind == ProviderKind::Anthropic {
            if reasoning.budget_tokens.is_some() {
                thinking.insert("type".into(), json!("enabled"));
            } else if reasoning.enabled.is_some() {
                let thinking_type = if anthropic_supports_adaptive_thinking(&request.model_id) {
                    "adaptive"
                } else {
                    "enabled"
                };
                thinking.insert("type".into(), json!(thinking_type));
            }
        }
    }
    match kind {
        ProviderKind::Xai | ProviderKind::XaiResponses => {
            if config.top_k.is_some() {
                return Err(error(request, "config.topK", "not supported by xAI"));
            }
            if let Some(xai) = providers.and_then(|p| p.xai.as_ref()) {
                if xai.interleaved_thinking.is_some() {
                    return Err(error(
                        request,
                        "config.providerOptions.xai.interleavedThinking",
                        "not supported by xAI",
                    ));
                }
                if let Some(effort) = xai.reasoning_effort.as_deref() {
                    fields.remove("reasoningEffort");
                    if effort != "provider-default" {
                        fields.insert("reasoningEffort".into(), json!(effort));
                    }
                }
            }
            if providers.is_some_and(|p| {
                p.openai.as_ref().is_some_and(|p| p.service_tier.is_some())
                    || p.openai_compatible
                        .as_ref()
                        .is_some_and(|p| p.service_tier.is_some())
            }) {
                return Err(error(
                    request,
                    "config.providerOptions",
                    "service tier is not supported by xAI",
                ));
            }
            if generic.is_some_and(|r| r.enabled.is_some())
                && !fields
                    .get("reasoningEffort")
                    .is_some_and(|v| v.as_str().is_some_and(|e| !e.is_empty()))
            {
                return Err(error(
                    request,
                    "config.reasoning.enabled",
                    "requires a concrete reasoning effort",
                ));
            }
            if fields.get("reasoningEffort").and_then(Value::as_str) == Some("none") {
                fields.remove("reasoningSummary");
            }
            if *kind == ProviderKind::XaiResponses {
                fields.insert("store".into(), json!(false));
            }
        }
        ProviderKind::OpenaiResponses => {
            if let Some(openai) = providers.and_then(|p| p.openai.as_ref()) {
                if openai.interleaved_thinking.is_some() {
                    return Err(error(
                        request,
                        "config.providerOptions.openai.interleavedThinking",
                        "not supported by Responses",
                    ));
                }
                if let Some(effort) = openai.reasoning_effort.as_deref() {
                    fields.remove("reasoningEffort");
                    if effort != "provider-default" {
                        fields.insert("reasoningEffort".into(), json!(effort));
                    }
                }
                if let Some(summary) = openai.summary {
                    fields.insert("reasoningSummary".into(), json!(summary));
                }
                if let Some(tier) = &openai.service_tier {
                    fields.insert("serviceTier".into(), json!(tier));
                }
            }
            if fields.get("reasoningEffort").and_then(Value::as_str) == Some("none") {
                fields.remove("reasoningSummary");
            }
            if generic.is_some_and(|r| r.enabled.is_some())
                && !providers
                    .and_then(|p| p.openai.as_ref())
                    .is_some_and(|p| p.reasoning_effort.as_deref() == Some("none"))
                && !fields
                    .get("reasoningEffort")
                    .is_some_and(|v| v.as_str().is_some_and(|e| e != "none"))
            {
                return Err(error(
                    request,
                    "config.reasoning.enabled",
                    "requires a concrete reasoning effort",
                ));
            }
            // The model decides from its name whether it reasons; an explicit
            // setting makes the alias one, so the setting reaches the wire
            // instead of being dropped. This replaces the 0.5 patch that
            // preserved explicit reasoning for deployment aliases.
            if fields
                .get("reasoningEffort")
                .and_then(Value::as_str)
                .is_some_and(|effort| effort != "none")
                || fields.contains_key("reasoningSummary")
            {
                fields.insert("forceReasoning".into(), json!(true));
            }
            fields.insert("store".into(), json!(false));
            fields.insert("include".into(), json!(["reasoning.encrypted_content"]));
        }
        ProviderKind::Anthropic => {
            if let Some(anthropic) = providers.and_then(|p| p.anthropic.as_ref()) {
                if anthropic.interleaved_thinking.is_some() || anthropic.send_reasoning.is_some() {
                    return Err(error(
                        request,
                        "config.providerOptions.anthropic",
                        "sendReasoning and interleavedThinking are not supported by the native adapter",
                    ));
                }
                if let Some(effort) = anthropic.effort.as_deref() {
                    fields.remove("effort");
                    if effort == "none" {
                        thinking.insert("type".into(), json!("disabled"));
                        thinking.remove("budgetTokens");
                    } else {
                        if thinking.get("type").and_then(Value::as_str) == Some("disabled") {
                            thinking.remove("type");
                        }
                        if effort != "provider-default" {
                            fields.insert("effort".into(), json!(effort));
                        }
                    }
                }
                if let Some(native) = &anthropic.thinking {
                    if native.thinking_type.is_none() {
                        return Err(error(
                            request,
                            "config.providerOptions.anthropic.thinking.type",
                            "required when thinking is set",
                        ));
                    }
                    if let Some(kind) = native.thinking_type {
                        thinking.insert("type".into(), json!(kind));
                    }
                    if let Some(budget) = native.budget_tokens {
                        thinking.insert(
                            "budgetTokens".into(),
                            json!(budget_integer(
                                request,
                                "config.providerOptions.anthropic.thinking.budgetTokens",
                                budget,
                                1024.0
                            )?),
                        );
                    }
                    if matches!(
                        native.thinking_type,
                        Some(AnthropicThinkingType::Disabled | AnthropicThinkingType::Adaptive)
                    ) {
                        thinking.remove("budgetTokens");
                    }
                    if matches!(
                        native.thinking_type,
                        Some(AnthropicThinkingType::Disabled | AnthropicThinkingType::Adaptive)
                    ) && native.budget_tokens.is_some()
                    {
                        return Err(error(
                            request,
                            "config.providerOptions.anthropic.thinking",
                            "disabled or adaptive thinking cannot have an explicit budget",
                        ));
                    }
                }
            }
            if fields
                .get("effort")
                .and_then(Value::as_str)
                .is_some_and(|effort| effort != "none")
                && !thinking.contains_key("type")
                && anthropic_supports_adaptive_thinking(&request.model_id)
            {
                thinking.insert("type".into(), json!("adaptive"));
            }
            if !thinking.is_empty() {
                fields.insert("thinking".into(), Value::Object(thinking));
            }
        }
        ProviderKind::Gemini => {
            if let Some(native) = providers
                .and_then(|p| p.gemini.as_ref())
                .and_then(|p| p.thinking_config.as_ref())
            {
                if let Some(budget) = native.thinking_budget {
                    thinking.remove("thinkingLevel");
                    options.reasoning = None;
                    thinking.insert(
                        "thinkingBudget".into(),
                        json!(budget_integer(
                            request,
                            "config.providerOptions.gemini.thinkingConfig.thinkingBudget",
                            budget,
                            -1.0
                        )?),
                    );
                }
                if let Some(include) = native.include_thoughts {
                    thinking.insert("includeThoughts".into(), json!(include));
                }
            }
            let gemini_disabled = thinking.get("thinkingBudget").and_then(Value::as_i64)
                == Some(0)
                || options.reasoning == Some(aimux_core::types::ReasoningEffort::None);
            if generic.is_some_and(|reasoning| reasoning.enabled.is_some())
                && gemini_disabled
                && providers
                    .and_then(|p| p.gemini.as_ref())
                    .and_then(|p| p.thinking_config.as_ref())
                    .is_none_or(|p| p.thinking_budget.is_none())
            {
                return Err(error(
                    request,
                    "config.reasoning",
                    "conflicting reasoning enable and disable settings",
                ));
            }
            if thinking.contains_key("thinkingBudget")
                && options.reasoning == Some(aimux_core::types::ReasoningEffort::None)
            {
                options.reasoning = None;
            }
            let has_level = thinking.contains_key("thinkingLevel")
                || options
                    .reasoning
                    .is_some_and(|effort| effort != aimux_core::types::ReasoningEffort::None);
            if thinking.contains_key("thinkingBudget") && has_level {
                return Err(error(
                    request,
                    "config.reasoning",
                    "Gemini cannot combine a thinking level and budget",
                ));
            }
            if generic.is_some_and(|r| r.enabled.is_some())
                && !thinking.contains_key("thinkingBudget")
                && !has_level
            {
                return Err(error(
                    request,
                    "config.reasoning.enabled",
                    "requires a thinking budget or level",
                ));
            }
            if !thinking.is_empty() {
                fields.insert("thinkingConfig".into(), Value::Object(thinking));
            }
        }
        ProviderKind::Bedrock => {
            if config.top_k.is_some() {
                return Err(error(request, "config.topK", "not supported by Bedrock"));
            }
            if providers.is_some_and(|p| {
                p.openai.is_some()
                    || p.openai_compatible.is_some()
                    || p.anthropic.is_some()
                    || p.gemini.is_some()
                    || p.deepseek.is_some()
                    || p.moonshotai.is_some()
                    || p.xai.is_some()
                    || p.zenmux.is_some()
                    || p.aihubmix.is_some()
            }) {
                return Err(error(
                    request,
                    "config.providerOptions",
                    "provider-specific options do not match Bedrock",
                ));
            }
            if generic.is_some_and(|reasoning| reasoning.enabled.is_some())
                && !thinking.contains_key("budgetTokens")
            {
                return Err(error(
                    request,
                    "config.reasoning.enabled",
                    "requires a reasoning budget for Bedrock",
                ));
            }
            if let Some(budget) = thinking.remove("budgetTokens") {
                // The Converse API takes the thinking block itself: the
                // portable reasoning path would also add the budget to
                // maxTokens, which is not what this request states.
                fields.insert(
                    "additionalModelRequestFields".into(),
                    json!({"thinking": {"type":"enabled", "budget_tokens":budget}}),
                );
            }
        }
        _ => unreachable!(),
    }
    let namespace = match kind {
        ProviderKind::Xai | ProviderKind::XaiResponses => "xai",
        ProviderKind::OpenaiResponses => "openai",
        ProviderKind::Anthropic => "anthropic",
        ProviderKind::Gemini => "google",
        ProviderKind::Bedrock => "bedrock",
        _ => unreachable!(),
    };
    if !fields.is_empty() {
        options.provider_options = Some(
            provider_namespace(namespace, Value::Object(fields))
                .expect("native reasoning fields are an object"),
        );
    }
    Ok(())
}

/// Mirrors vendored `aimux_providers::anthropic` capability table: only Claude
/// 4.6+ / 5.x (and future unknown `claude-*` models) accept `thinking.type =
/// "adaptive"`. Claude 4.5 / 4.1 / 4.0 / 3.x / legacy models reject it with 400.
fn anthropic_supports_adaptive_thinking(model_id: &str) -> bool {
    let lower = model_id.to_ascii_lowercase().replace('.', "-");
    if lower.contains("claude-opus-5")
        || lower.contains("claude-fable-5")
        || lower.contains("claude-sonnet-5")
        || lower.contains("claude-opus-4-8")
        || lower.contains("claude-opus-4-7")
        || lower.contains("claude-sonnet-4-6")
        || lower.contains("claude-opus-4-6")
    {
        return true;
    }
    if lower.contains("claude-sonnet-4-5")
        || lower.contains("claude-opus-4-5")
        || lower.contains("claude-haiku-4-5")
        || lower.contains("claude-opus-4-1")
        || lower.contains("claude-sonnet-4-")
        || lower.contains("claude-sonnet-4@")
        || lower.ends_with("claude-sonnet-4")
        || lower.contains("claude-opus-4-")
        || lower.contains("claude-opus-4@")
        || lower.ends_with("claude-opus-4")
        || lower.contains("claude-3")
        || lower.contains("claude-2")
        || lower.contains("claude-v2")
        || lower.contains("claude-instant")
    {
        return false;
    }
    lower.contains("claude-")
}

fn parse_gemini_reasoning_effort(effort: &str) -> Option<aimux_core::types::ReasoningEffort> {
    use aimux_core::types::ReasoningEffort as R;
    match effort.to_ascii_lowercase().as_str() {
        "none" => Some(R::None),
        "minimal" => Some(R::Minimal),
        "low" => Some(R::Low),
        "medium" => Some(R::Medium),
        "high" => Some(R::High),
        "xhigh" | "max" => Some(R::Xhigh),
        _ => None,
    }
}

fn budget_integer(
    request: &ModelRequest,
    path: &str,
    value: f64,
    minimum: f64,
) -> Result<i32, HostError> {
    if !value.is_finite()
        || value.fract() != 0.0
        || !(minimum..=f64::from(i32::MAX)).contains(&value)
    {
        return Err(error(request, path, "invalid integer reasoning budget"));
    }
    Ok(value as i32)
}
