//! The agents the operator defined (§9): the `agents` Settings source
//! (`agents.json`, user scope) holds each one's description, instructions and,
//! optionally, its tools and model, by name. A leader addresses one by the
//! agentId `custom:<name>`, and the `lacus/agents` state source names them to
//! a leader when its branch opens. Agents from plugins (`agents-plugins`, see
//! `crate::plugin_agents`) are named `<plugin>:<name>`. Agent files in the
//! user's `~/.claude/agents` and the leader's project `.claude/agents` (see
//! `crate::plugin_agents::read_agent_dir`) have names without a prefix.
//! Profiles come in the order project files, defined agents, user files,
//! plugin agents; when two share a name, the first keeps it.
use crate::{
    plugin_agents::{AGENT_FILES_DIR, PluginAgent, read_agent_dir},
    settings::{SettingsScope, SettingsService, SourceDeclaration},
};
use lacus_agent_capabilities::{
    context_block,
    host::{HostError, HostFuture, LoadPrompt},
};
use lacus_agent_runtime::PromptSourceTarget;
use lacus_agent_types::{AgentProfile, ModelId, PromptDelivery, PromptEntry};
use serde::Deserialize;
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
    sync::Arc,
};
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

/// The agents available as profiles: the project's agent files, the agents
/// the operator defined in settings (in name order), the user's agent files,
/// then the agents plugins registered, from the sources as they stand. A name
/// an earlier profile took is left out.
pub(super) async fn profiles(
    settings: &SettingsService,
    files: &AgentFiles,
    cancel: &CancellationToken,
) -> Result<Vec<AgentProfile>, String> {
    let snapshot = settings
        .read_declared(SOURCE, SettingsScope::User, cancel)
        .await
        .map_err(|error| error.to_string())?;
    let document: Document =
        serde_json::from_value(snapshot.document).map_err(|error| error.to_string())?;
    let defined: Vec<AgentProfile> = document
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
    let user = files.home.as_ref().map(|home| home.join(AGENT_FILES_DIR));
    let project_cwd = files.cwd.clone();
    let project = project_cwd.as_ref().map(|cwd| cwd.join(AGENT_FILES_DIR));
    let read = tokio::task::spawn_blocking(move || {
        // Ensure symlinked `.claude/agents` inside an untrusted repository
        // cannot escape the workspace root to read arbitrary host Markdown files.
        let project = project.filter(|dir| {
            let Some(cwd) = project_cwd.as_deref() else {
                return false;
            };
            matches!(
                (std::fs::canonicalize(cwd), std::fs::canonicalize(dir)),
                (Ok(cwd_canon), Ok(dir_canon)) if dir_canon.starts_with(&cwd_canon)
            )
        });
        let same = user
            .as_ref()
            .zip(project.as_ref())
            .is_some_and(|(user, project)| {
                matches!(
                    (std::fs::canonicalize(user), std::fs::canonicalize(project)),
                    (Ok(user), Ok(project)) if user == project
                )
            });
        let project = if same { None } else { project };
        let read_dir = |dir: Option<PathBuf>| {
            let Some(dir) = dir.filter(|dir| dir.is_dir()) else {
                return Vec::new();
            };
            let (agents, issues) = read_agent_dir(&dir);
            for issue in &issues {
                tracing::debug!(%issue, "agent file not used");
            }
            agents
        };
        (read_dir(project), read_dir(user))
    })
    .await;
    let (project_files, user_files) = match read {
        Ok(result) => result,
        Err(error) => {
            tracing::warn!(%error, "agent files could not be read");
            (Vec::new(), Vec::new())
        }
    };
    let plugin_profiles = crate::plugin_agents::profiles(settings, cancel).await;
    let mut seen = BTreeSet::new();
    let profiles = project_files
        .into_iter()
        .map(file_profile)
        .chain(defined)
        .chain(user_files.into_iter().map(file_profile))
        .chain(plugin_profiles)
        .filter_map(|profile| {
            if !seen.insert(profile.name.clone()) {
                return None;
            }
            Some(profile)
        })
        .collect();
    Ok(profiles)
}

fn file_profile(agent: PluginAgent) -> AgentProfile {
    AgentProfile {
        name: agent.name,
        description: agent.description,
        system_prompt: agent.instructions,
        tools: agent.tools,
        model: agent.model,
    }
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
        "These agents suit particular kinds of work: the operator defined them, wrote them as agent files or installed them with plugins. When a piece of work fits one's description, request that agent by its agentId instead of the default Agent; its instructions, tools and model come from its definition, so your prompt still gives it the task.",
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

/// Where agent files are read besides the operator's source (§9): the user's
/// `~/.claude/agents` and the leader's project `.claude/agents`.
#[derive(Clone, Debug, Default)]
pub(super) struct AgentFiles {
    /// The user's home directory, as the host platform reports it.
    pub(super) home: Option<PathBuf>,
    /// The leader Session's directory.
    pub(super) cwd: Option<PathBuf>,
}

/// Loads the `lacus/agents` state entry: no entry while no agent is available
/// or the source cannot be read.
pub(super) struct Listing {
    pub(super) settings: Arc<SettingsService>,
    pub(super) files: AgentFiles,
}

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
            let profiles = match profiles(&self.settings, &self.files, &cancel).await {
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
