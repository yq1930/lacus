//! The `model-efficiency` Settings source: prompt cache retention, the
//! session auto-compaction window and subagent reasoning effort. The App
//! Server owns the source and caches its document for model requests.
use crate::settings::{
    SettingsChanged, SettingsScope, SettingsService, SourceDeclaration, settings_changes,
};
use lacus_agent_capabilities::host::{
    DecorateModelRequest, HostFuture, ModelRequestDecoratorHost, adopted_preferences,
    reasoning_config,
};
use lacus_agent_runtime::Names;
use lacus_agent_types::{ModelCapabilitySnapshot, ModelConfig, ModelRequest, ModelSelection};
use rutis::Ctx;
use rutis::host::{BoxFuture, CtxHost, DynPlugin, Effect, Key, TypeKey};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::sync::{Arc, RwLock};
use tokio_util::sync::CancellationToken;

pub const SOURCE: &str = "model-efficiency";
pub const PROMPT_CACHE_RETENTION_EXTENSION: &str = "promptCacheRetention";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CacheRetention {
    #[default]
    Default,
    Extended,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum SubagentEffort {
    #[serde(rename = "inherit")]
    Inherit,
    #[serde(rename = "step_down")]
    #[default]
    StepDown,
    #[serde(rename = "low")]
    Low,
    #[serde(rename = "none")]
    None,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ModelEfficiencyConfig {
    #[serde(default)]
    pub cache_retention: CacheRetention,
    #[serde(default)]
    pub auto_compact_window: Option<u64>,
    #[serde(default)]
    pub subagent_effort: SubagentEffort,
}

impl Default for ModelEfficiencyConfig {
    fn default() -> Self {
        Self {
            cache_retention: CacheRetention::Default,
            auto_compact_window: None,
            subagent_effort: SubagentEffort::StepDown,
        }
    }
}

/// Reads the current `model-efficiency` document, or its defaults when the
/// source cannot be read.
pub async fn configured(
    settings: &SettingsService,
    cancel: &CancellationToken,
) -> ModelEfficiencyConfig {
    let Ok(snapshot) = settings
        .read_declared(SOURCE, SettingsScope::User, cancel)
        .await
    else {
        return ModelEfficiencyConfig::default();
    };
    serde_json::from_value(snapshot.document).unwrap_or_default()
}

/// Mirrors `context_model::window_facts` so auto-compact window validation and
/// smart ceilings use the model's effective reserved output allowance instead of
/// raw catalog `max_output_tokens` (which can reach 384K–1M on huge-window models).
pub(crate) fn effective_output_tokens(
    snapshot: &ModelCapabilitySnapshot,
    config: Option<&ModelConfig>,
) -> u64 {
    const RESERVE_RATIO: f64 = 0.169;
    const HEADROOM_TOKENS: f64 = 16_000.;
    const OUTPUT_FLOOR_TOKENS: f64 = 8_192.;
    let window = snapshot.capabilities.context_window as f64;
    let limit = snapshot.capabilities.max_output_tokens as f64;
    let requested = config
        .and_then(|cfg| cfg.max_tokens)
        .map_or(limit, |max| max.min(limit));
    let reserve = (RESERVE_RATIO * window).round();
    let headroom = HEADROOM_TOKENS.min((reserve / 2.).floor());
    requested
        .min((reserve - headroom).max(OUTPUT_FLOOR_TOKENS))
        .max(0.)
        .round() as u64
}

/// Applies the configured auto-compaction window to a newly resolved model
/// selection. `None` leaves the selection unchanged; `Some(0)` selects Auto.
pub(crate) fn apply_auto_compact_window(model: &mut ModelSelection, window: Option<u64>) {
    let Some(window) = window else {
        return;
    };
    if window == 0 {
        if let Some(startup) = model
            .metadata
            .as_mut()
            .and_then(|metadata| metadata.startup.as_mut())
        {
            startup.auto_compact_window = None;
        }
        return;
    }
    if let Some(snapshot) = model.capability_snapshot.as_ref() {
        let effective_output = effective_output_tokens(snapshot, model.config.as_ref());
        if window >= snapshot.capabilities.context_window || window <= effective_output {
            return;
        }
    }
    let metadata = model.metadata.get_or_insert_default();
    let startup = metadata.startup.get_or_insert_default();
    startup.auto_compact_window = Some(window);
}

/// Lowers a new member's reasoning effort according to `effort`, keeping the
/// adopted configuration unchanged when the model does not support the target.
pub(crate) fn apply_subagent_effort(model: &mut ModelSelection, effort: SubagentEffort) {
    if effort == SubagentEffort::Inherit {
        return;
    }
    let Some(snapshot) = model.capability_snapshot.as_ref() else {
        return;
    };
    if !snapshot.capabilities.reasoning {
        return;
    }
    let Some(reasoning) = snapshot.reasoning.as_ref().filter(|value| value.supported) else {
        return;
    };
    let Some(protocol) = crate::provider::provider_protocol(model.metadata.as_ref()) else {
        return;
    };
    let base = model.config.clone().unwrap_or_default();
    let target = match effort {
        SubagentEffort::Inherit => None,
        SubagentEffort::Low => reasoning_config(&base, snapshot, protocol, "low").ok(),
        SubagentEffort::None => reasoning_config(&base, snapshot, protocol, "none")
            .ok()
            .or_else(|| reasoning_config(&base, snapshot, protocol, "low").ok()),
        SubagentEffort::StepDown => {
            let current = adopted_preferences(&base, protocol)
                .and_then(|preferences| preferences.reasoning_effort)
                .or_else(|| reasoning.default_effort().map(str::to_owned));
            current
                .and_then(|current| step_down_effort(&current, reasoning))
                .and_then(|effort| reasoning_config(&base, snapshot, protocol, &effort).ok())
        }
    };
    if let Some(config) = target {
        model.config = Some(config);
    }
}

/// Applies an explicit reasoning effort override (e.g. from `agent` request)
/// using the model's declared protocol and capability snapshot; unsupported
/// efforts safely fall back to the nearest supported rung or leave unchanged.
pub(crate) fn apply_explicit_effort(model: &mut ModelSelection, effort: &str) {
    let Some(snapshot) = model.capability_snapshot.as_ref() else {
        return;
    };
    if !snapshot.capabilities.reasoning {
        return;
    }
    let Some(reasoning) = snapshot.reasoning.as_ref().filter(|value| value.supported) else {
        return;
    };
    let Some(protocol) = crate::provider::provider_protocol(model.metadata.as_ref()) else {
        return;
    };
    let normalized = effort.trim().to_ascii_lowercase();
    let canonical = if normalized == "off" {
        "none"
    } else {
        normalized.as_str()
    };
    if canonical.is_empty() {
        return;
    }
    let base = model.config.clone().unwrap_or_default();
    if let Ok(config) = reasoning_config(&base, snapshot, protocol, canonical) {
        model.config = Some(config);
        return;
    }
    if let Some(target_rank) = effort_rank(canonical) {
        let offered = reasoning.effort_options.as_deref().unwrap_or(&[]);
        if let Some((nearest, _)) = offered
            .iter()
            .filter_map(|opt| effort_rank(opt).map(|rank| (opt.as_str(), rank)))
            .min_by_key(|(_, rank)| (rank.abs_diff(target_rank), std::cmp::Reverse(*rank)))
            && let Ok(config) = reasoning_config(&base, snapshot, protocol, nearest)
        {
            model.config = Some(config);
        }
    }
}

fn effort_rank(effort: &str) -> Option<u8> {
    match effort.trim().to_ascii_lowercase().as_str() {
        "none" | "off" => Some(0),
        "minimal" => Some(1),
        "low" => Some(2),
        "medium" => Some(3),
        "high" => Some(4),
        "xhigh" | "max" | "ultra" => Some(5),
        _ => None,
    }
}

/// The next lower effort in the model's declared ladder. `max`, `xhigh` and
/// `ultra` share the top rung so they step down to `high`.
fn step_down_effort(
    current: &str,
    reasoning: &lacus_agent_types::ModelReasoning,
) -> Option<String> {
    let current_rank = effort_rank(current)?;
    let offered = reasoning.effort_options.as_deref().unwrap_or(&[]);
    if offered.is_empty() && reasoning.off.is_none() {
        return None;
    }
    let mut candidates: Vec<(&str, u8)> = offered
        .iter()
        .filter_map(|effort| effort_rank(effort).map(|rank| (effort.as_str(), rank)))
        .collect();
    if reasoning.off.is_some() && !offered.iter().any(|effort| effort == "none") {
        candidates.push(("none", 0));
    }
    candidates
        .into_iter()
        .filter(|(_, rank)| *rank < current_rank)
        .max_by_key(|(_, rank)| *rank)
        .map(|(effort, _)| effort.to_owned())
}

struct CachedEfficiency {
    config: RwLock<ModelEfficiencyConfig>,
}

struct Decorator {
    state: Arc<CachedEfficiency>,
}

impl DecorateModelRequest for Decorator {
    fn decorate(
        &self,
        request: Arc<ModelRequest>,
        _cancel: CancellationToken,
    ) -> HostFuture<'_, Arc<ModelRequest>> {
        Box::pin(async move {
            let extended = self
                .state
                .config
                .read()
                .unwrap_or_else(|error| error.into_inner())
                .cache_retention
                == CacheRetention::Extended;
            if !extended {
                let Some(metadata) = request.metadata.as_ref() else {
                    return Ok(request);
                };
                if metadata
                    .extensions
                    .get(PROMPT_CACHE_RETENTION_EXTENSION)
                    .and_then(serde_json::Value::as_str)
                    != Some("extended")
                {
                    return Ok(request);
                }
                let mut metadata = metadata.clone();
                metadata.extensions.remove(PROMPT_CACHE_RETENTION_EXTENSION);
                return Ok(Arc::new(ModelRequest {
                    metadata: Some(metadata),
                    ..(*request).clone()
                }));
            }
            let mut metadata = request.metadata.clone().unwrap_or_default();
            // Respect explicit session-level retention (e.g. short-lived member
            // subagents opting into 5m "default" to avoid 2.0x 1h write tax).
            metadata
                .extensions
                .entry(PROMPT_CACHE_RETENTION_EXTENSION)
                .or_insert_with(|| json!("extended"));
            Ok(Arc::new(ModelRequest {
                metadata: Some(metadata),
                ..(*request).clone()
            }))
        })
    }
}

pub struct ModelEfficiencySettingsPlugin {
    settings: Key<SettingsService>,
}

impl ModelEfficiencySettingsPlugin {
    pub fn new(names: &Names<'_>) -> rutis::Result<Self> {
        Ok(Self {
            settings: names.key()?,
        })
    }
}

fn schema() -> serde_json::Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "properties": {
            "cacheRetention": {
                "type": "string",
                "enum": ["default", "extended"],
                "default": "default"
            },
            "autoCompactWindow": {
                "anyOf": [
                    {"type": "null"},
                    {"type": "integer", "const": 0},
                    {"type": "integer", "minimum": 32000, "maximum": 2000000}
                ],
                "default": null
            },
            "subagentEffort": {
                "type": "string",
                "enum": ["inherit", "step_down", "low", "none"],
                "default": "step_down"
            }
        }
    })
}

impl DynPlugin for ModelEfficiencySettingsPlugin {
    fn name(&self) -> &str {
        "ModelEfficiencySettings"
    }
    fn injects(&self) -> Vec<TypeKey> {
        vec![self.settings.erase()]
    }
    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        Box::pin(async move {
            let settings = ctx.require_at(&self.settings)?;
            settings.register_declared(
                ctx,
                SourceDeclaration {
                    source: SOURCE.into(),
                    user_file: "model-efficiency.json".into(),
                    project_file: None,
                    schema: schema(),
                    user_only: Vec::new(),
                },
            )?;
            let initial = configured(&settings, &ctx.cancellation_token()).await;
            let state = Arc::new(CachedEfficiency {
                config: RwLock::new(initial),
            });
            ctx.provide(ModelRequestDecoratorHost(Arc::new(Decorator {
                state: state.clone(),
            })))?;
            let listener_state = state;
            let listener_settings = settings.clone();
            let listener = ctx
                .listen::<SettingsChanged>()
                .name(settings_changes(SOURCE))
                .on(move |_, _| {
                    let state = listener_state.clone();
                    let settings = listener_settings.clone();
                    async move {
                        let cancel = CancellationToken::new();
                        let config = configured(&settings, &cancel).await;
                        *state
                            .config
                            .write()
                            .unwrap_or_else(|error| error.into_inner()) = config;
                        Ok(None)
                    }
                })?;
            ctx.effect(move || async move {
                drop(listener);
                Ok(())
            })?;
            Ok(Effect::Done)
        })
    }
}
