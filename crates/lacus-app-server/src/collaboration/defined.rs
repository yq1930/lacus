//! The agents the operator defined (§9): the `agents` Settings source
//! (`agents.json`, user scope) holds each one's description, instructions and,
//! optionally, its tools and model, by name. A leader addresses one by the
//! agentId `custom:<name>`, and the `lacus/agents` state source names them to
//! a leader when its branch opens. Agents from plugins (`agents-plugins`, see
//! `crate::plugin_agents`) come after them, named `<plugin>:<name>`.
use crate::settings::{SettingsScope, SettingsService, SourceDeclaration};
use lacus_agent_capabilities::{
    context_block,
    host::{HostError, HostFuture, LoadPrompt},
};
use lacus_agent_runtime::PromptSourceTarget;
use lacus_agent_types::{AgentProfile, ModelId, PromptDelivery, PromptEntry};
use serde::Deserialize;
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, sync::Arc};
use tokio_util::sync::CancellationToken;

const SOURCE: &str = "agents";
pub(super) const PROMPT_SOURCE: &str = "lacus/agents";
/// After the skill list (300).
const ORDER: i32 = 310;
const ID_PREFIX: &str = "custom:";
/// The longest description the state block carries; `list` and `inspect`
/// give the whole one.
const LISTED_DESCRIPTION_CHARS: usize = 300;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Document {
    #[serde(default)]
    agents: BTreeMap<String, Definition>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Definition {
    description: String,
    instructions: String,
    #[serde(default)]
    tools: Option<Vec<String>>,
    #[serde(default)]
    model: Option<ModelId>,
}

pub(super) fn declaration() -> SourceDeclaration {
    SourceDeclaration {
        source: SOURCE.into(),
        user_file: "agents.json".into(),
        project_file: None,
        schema: json!({
            "type": "object",
            "additionalProperties": false,
            "properties": {
                "agents": {
                    "default": {},
                    "type": "object",
                    "maxProperties": 32,
                    "propertyNames": {"pattern": "^[a-z0-9]+(-[a-z0-9]+)*$", "maxLength": 64},
                    "additionalProperties": {
                        "type": "object",
                        "additionalProperties": false,
                        "required": ["description", "instructions"],
                        "properties": {
                            "description": {"type": "string", "pattern": "\\S", "maxLength": 600},
                            "instructions": {"type": "string", "pattern": "\\S", "maxLength": 32000},
                            "tools": {
                                "type": "array",
                                "minItems": 1,
                                "maxItems": 128,
                                "uniqueItems": true,
                                "items": {"type": "string", "pattern": "^[A-Za-z0-9_.:-]+$", "maxLength": 128}
                            },
                            "model": {
                                "type": "object",
                                "additionalProperties": false,
                                "required": ["providerId", "modelId"],
                                "properties": {
                                    "providerId": {"type": "string", "minLength": 1},
                                    "modelId": {"type": "string", "minLength": 1}
                                }
                            }
                        }
                    }
                }
            }
        }),
        user_only: Vec::new(),
    }
}

/// The defined agents as profiles, in name order, then the agents plugins
/// registered, from the sources as they stand.
pub(super) async fn profiles(
    settings: &SettingsService,
    cancel: &CancellationToken,
) -> Result<Vec<AgentProfile>, String> {
    let snapshot = settings
        .read_declared(SOURCE, SettingsScope::User, cancel)
        .await
        .map_err(|error| error.to_string())?;
    let document: Document =
        serde_json::from_value(snapshot.document).map_err(|error| error.to_string())?;
    let mut profiles: Vec<AgentProfile> = document
        .agents
        .into_iter()
        .map(|(name, definition)| AgentProfile {
            name,
            description: definition.description,
            system_prompt: definition.instructions,
            tools: definition.tools,
            model: definition.model,
        })
        .collect();
    profiles.extend(crate::plugin_agents::profiles(settings, cancel).await);
    Ok(profiles)
}

pub(super) fn id(name: &str) -> String {
    format!("{ID_PREFIX}{name}")
}

/// The name a defined agent's agentId carries; `None` for any other id.
pub(super) fn name(agent_id: &str) -> Option<&str> {
    agent_id.strip_prefix(ID_PREFIX)
}

/// The state block's body: when to use them, then each by name, agentId and
/// description on one line. Names and descriptions are the operator's and
/// are escaped.
fn listing(profiles: &[AgentProfile]) -> String {
    let mut text = String::from(
        "These agents suit particular kinds of work: the operator defined them or installed them with plugins. When a piece of work fits one's description, request that agent by its agentId instead of the default Agent; its instructions, tools and model come from its definition, so your prompt still gives it the task.",
    );
    for profile in profiles {
        let words = profile.description.split_whitespace().collect::<Vec<_>>();
        let mut description = words.join(" ");
        if let Some((cut, _)) = description.char_indices().nth(LISTED_DESCRIPTION_CHARS) {
            description.truncate(cut);
            description.push('…');
        }
        text.push_str(&format!(
            "\n- {} (agentId \"{}\"): {}",
            context_block::text(&profile.name),
            context_block::text(&id(&profile.name)),
            context_block::text(&description)
        ));
    }
    text
}

/// Loads the `lacus/agents` state entry: no entry while none is defined or
/// the source cannot be read.
pub(super) struct Listing(pub(super) Arc<SettingsService>);

impl LoadPrompt for Listing {
    fn load(
        &self,
        target: PromptSourceTarget,
        cancel: CancellationToken,
    ) -> HostFuture<'_, Option<PromptEntry>> {
        Box::pin(async move {
            if cancel.is_cancelled() {
                return Err(HostError::Cancelled("prompt source load cancelled".into()));
            }
            let profiles = match profiles(&self.0, &cancel).await {
                Ok(profiles) if !profiles.is_empty() => profiles,
                _ => return Ok(None),
            };
            let body = listing(&profiles);
            Ok(Some(PromptEntry {
                source: target.source,
                version: format!("sha256:{:x}", Sha256::digest(body.as_bytes())),
                body,
                scope: target.scope,
                delivery: PromptDelivery::State,
                order: ORDER,
            }))
        })
    }
}
