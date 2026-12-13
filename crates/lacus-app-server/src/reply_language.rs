//! The operator's reply language
//! ([PromptSources §3](../../docs/design/plugins/PromptSources.md#3-the-agent-prompt-language-state-source)):
//! the `reply-language` Settings source (`reply-language.json`, user scope)
//! carries the choice, and the `lacus/language` state source of every Session
//! but a member's, whose replies go to another agent rather than to the
//! operator, names it to the model. With no choice there is no entry and the
//! base prompt's rule stands: reply in the user's language. Prompt adopts the
//! entry when a branch opens, so a change reaches the Sessions started after
//! it.
use crate::settings::{SettingsScope, SettingsService, SourceDeclaration};
use lacus_agent_capabilities::{
    context_block,
    host::{HostError, HostFuture, LoadPrompt},
    prompt_registry::PromptRegistry,
};
use lacus_agent_runtime::{
    CollaborationRole, Names, PartRegistry, PartScope, PromptSourceTarget, SessionConfig,
};
use lacus_agent_types::{PromptDelivery, PromptEntry};
use rutis::Ctx;
use rutis::host::{BoxFuture, CtxHost, DynPlugin, Effect, Key, TypeKey};
use serde::Deserialize;
use serde_json::json;
use sha2::{Digest, Sha256};
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

pub const SOURCE: &str = "reply-language";
const PART: &str = "ReplyLanguage";
const PROMPT_SOURCE: &str = "lacus/language";
/// After the environment (200) and the date (210).
const ORDER: i32 = 220;

/// The languages the operator chooses from, by the codes of the interface
/// locales, each with the English name the model reads.
const LANGUAGES: [(&str, &str); 11] = [
    ("en", "English"),
    ("zh-CN", "Simplified Chinese"),
    ("ja", "Japanese"),
    ("ko", "Korean"),
    ("zh-Hant", "Traditional Chinese"),
    ("id", "Bahasa Indonesia"),
    ("de", "German"),
    ("fr", "French"),
    ("es", "Spanish"),
    ("pt-BR", "Portuguese (Brazil)"),
    ("pt-PT", "Portuguese (Portugal)"),
];

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Document {
    #[serde(default)]
    language: Option<String>,
}

/// The English name of the chosen language; `None` when the operator chose
/// none or the source cannot be read.
async fn chosen(settings: &SettingsService, cancel: &CancellationToken) -> Option<&'static str> {
    let snapshot = settings
        .read_declared(SOURCE, SettingsScope::User, cancel)
        .await
        .ok()?;
    let code = serde_json::from_value::<Document>(snapshot.document)
        .ok()?
        .language?;
    LANGUAGES
        .iter()
        .find(|(known, _)| *known == code)
        .map(|(_, name)| *name)
}

/// The state block's body: the setting itself, asking for nothing.
fn body(language: &str) -> String {
    context_block::text(&format!(
        "The operator set this session's reply language to {language}, whatever language their messages, the files or the tool results are in."
    ))
}

/// The `reply-language` process row: declares the Settings source and mounts
/// the Session part that names the language to the model.
pub struct ReplyLanguagePlugin {
    settings: Key<SettingsService>,
    parts: Key<PartRegistry>,
}

impl ReplyLanguagePlugin {
    pub fn new(names: &Names<'_>) -> rutis::Result<Self> {
        Ok(Self {
            settings: names.key()?,
            parts: names.key()?,
        })
    }
}

impl DynPlugin for ReplyLanguagePlugin {
    fn name(&self) -> &str {
        "reply-language"
    }

    fn injects(&self) -> Vec<TypeKey> {
        vec![self.settings.erase(), self.parts.erase()]
    }

    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        Box::pin(async move {
            let codes: Vec<&str> = LANGUAGES.iter().map(|(code, _)| *code).collect();
            ctx.require_at(&self.settings)?.register_declared(
                ctx,
                SourceDeclaration {
                    source: SOURCE.into(),
                    user_file: "reply-language.json".into(),
                    project_file: None,
                    schema: json!({
                        "type": "object",
                        "additionalProperties": false,
                        "properties": {
                            "language": {"default": null, "anyOf": [
                                {"type": "null"},
                                {"type": "string", "enum": codes}
                            ]}
                        }
                    }),
                    user_only: Vec::new(),
                },
            )?;
            let parts = ctx.require_at(&self.parts)?;
            PartRegistry::register(&parts, ctx, PartScope::Session, PART, |mount| {
                Ok(Some(Box::new(ReplyLanguageSessionPlugin::new(
                    mount.names,
                )?)))
            })?;
            Ok(Effect::Done)
        })
    }
}

/// The `ReplyLanguage` Session part: registers `lacus/language`, which a
/// member leaves out.
struct ReplyLanguageSessionPlugin {
    settings: Key<SettingsService>,
    prompts: Key<PromptRegistry>,
    config: Key<SessionConfig>,
}

impl ReplyLanguageSessionPlugin {
    fn new(names: &Names<'_>) -> rutis::Result<Self> {
        Ok(Self {
            settings: names.key()?,
            prompts: names.key()?,
            config: names.key()?,
        })
    }
}

impl DynPlugin for ReplyLanguageSessionPlugin {
    fn name(&self) -> &str {
        PART
    }

    fn injects(&self) -> Vec<TypeKey> {
        vec![
            self.settings.erase(),
            self.prompts.erase(),
            self.config.erase(),
        ]
    }

    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        Box::pin(async move {
            if ctx.require_at(&self.config)?.collaboration_role != CollaborationRole::Member {
                let settings = ctx.require_at(&self.settings)?;
                ctx.require_at(&self.prompts)?.register(
                    ctx,
                    PROMPT_SOURCE,
                    Arc::new(Language(settings)),
                )?;
            }
            Ok(Effect::Done)
        })
    }
}

/// Loads the block from the setting as it stands; no entry while none is
/// chosen.
struct Language(Arc<SettingsService>);

impl LoadPrompt for Language {
    fn load(
        &self,
        target: PromptSourceTarget,
        cancel: CancellationToken,
    ) -> HostFuture<'_, Option<PromptEntry>> {
        Box::pin(async move {
            if cancel.is_cancelled() {
                return Err(HostError::Cancelled("prompt source load cancelled".into()));
            }
            let Some(language) = chosen(&self.0, &cancel).await else {
                return Ok(None);
            };
            let body = body(language);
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
