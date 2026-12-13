//! The operator's output style
//! ([PromptSources §3.1](../../docs/design/plugins/PromptSources.md#31-the-output-style-source)):
//! how the model writes to the operator while it works, as Claude Code's
//! output styles. The `output-style` Settings source (`output-style.json`,
//! user scope) carries the choice, and the `lacus/output-style` system source
//! of every Session but a member's, whose replies go to another agent rather
//! than to the operator, adds the chosen style's guidance after the base
//! prompt. The default style has no entry, so the base prompt's tone stands.
//! Prompt adopts the entry when a branch opens, so a change reaches the
//! Sessions started after it and never forks a running Session's cached
//! prefix.
use crate::settings::{SettingsScope, SettingsService, SourceDeclaration};
use lacus_agent_capabilities::{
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

pub const SOURCE: &str = "output-style";
const PART: &str = "OutputStyle";
const PROMPT_SOURCE: &str = "lacus/output-style";
/// After the base prompt (0), whose tone it adjusts, and before the memory
/// guide (40).
const ORDER: i32 = 20;

const EXPLANATORY: &str = "# Output style: Explanatory

The operator chose the Explanatory output style: besides getting the task done, help them understand the code and the choices you make. As you work, add a short insight where it teaches something about this codebase or this change: a pattern the code follows, a trade-off you weighed, why one approach fits here and another does not. Write each insight as a tip block, which the Lacus workspace draws as a callout:

> [!TIP]
> Two or three short points.

- Make insights specific to this code, not general programming knowledge, and keep them in the conversation, never in the code.
- They add to your work, never replace any of it: work as thoroughly as you otherwise would. Insights are the one exception to keeping replies concise; the rest of a reply stays as brief as usual.";

const LEARNING: &str = "# Output style: Learning

The operator chose the Learning output style: they want to learn by doing, with you as a mentor who still gets the task done.

- Explain as you go: where it teaches something about this codebase or this change, add a short insight as a tip block (`> [!TIP]` on its own line, then the points as quoted lines), which the Lacus workspace draws as a callout. Keep insights specific to this code and out of the code itself.
- Hand them the parts worth learning from. When the task needs a small, meaningful piece of code, about 2 to 10 lines, such as a design decision, a core piece of logic or how an error is handled, do not write it yourself: prepare everything around it, put a `TODO(human)` comment where it goes, and say what it must do, what it receives and returns, and the trade-offs to weigh. Then end your turn and wait for them. Ask for one piece at a time.
- When they have written it, read it, say what works and what could be better, and carry on.
- Do the boilerplate, the configuration and repetitive edits yourself, and when the operator asks you to just do something, do it.";

/// The styles besides the default, by the code the setting stores, each with
/// the guidance the model reads.
const STYLES: [(&str, &str); 2] = [("explanatory", EXPLANATORY), ("learning", LEARNING)];

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Document {
    #[serde(default)]
    style: Option<String>,
}

/// The chosen style's guidance; `None` for the default style or when the
/// source cannot be read.
async fn chosen(settings: &SettingsService, cancel: &CancellationToken) -> Option<&'static str> {
    let snapshot = settings
        .read_declared(SOURCE, SettingsScope::User, cancel)
        .await
        .ok()?;
    let code = serde_json::from_value::<Document>(snapshot.document)
        .ok()?
        .style?;
    STYLES
        .iter()
        .find(|(known, _)| *known == code)
        .map(|(_, guidance)| *guidance)
}

/// The `output-style` process row: declares the Settings source and mounts
/// the Session part that gives the model the chosen style.
pub struct OutputStylePlugin {
    settings: Key<SettingsService>,
    parts: Key<PartRegistry>,
}

impl OutputStylePlugin {
    pub fn new(names: &Names<'_>) -> rutis::Result<Self> {
        Ok(Self {
            settings: names.key()?,
            parts: names.key()?,
        })
    }
}

impl DynPlugin for OutputStylePlugin {
    fn name(&self) -> &str {
        "output-style"
    }

    fn injects(&self) -> Vec<TypeKey> {
        vec![self.settings.erase(), self.parts.erase()]
    }

    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        Box::pin(async move {
            let codes: Vec<&str> = STYLES.iter().map(|(code, _)| *code).collect();
            ctx.require_at(&self.settings)?.register_declared(
                ctx,
                SourceDeclaration {
                    source: SOURCE.into(),
                    user_file: "output-style.json".into(),
                    project_file: None,
                    schema: json!({
                        "type": "object",
                        "additionalProperties": false,
                        "properties": {
                            "style": {"default": null, "anyOf": [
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
                Ok(Some(Box::new(OutputStyleSessionPlugin::new(mount.names)?)))
            })?;
            Ok(Effect::Done)
        })
    }
}

/// The `OutputStyle` Session part: registers `lacus/output-style`, which a
/// member leaves out.
struct OutputStyleSessionPlugin {
    settings: Key<SettingsService>,
    prompts: Key<PromptRegistry>,
    config: Key<SessionConfig>,
}

impl OutputStyleSessionPlugin {
    fn new(names: &Names<'_>) -> rutis::Result<Self> {
        Ok(Self {
            settings: names.key()?,
            prompts: names.key()?,
            config: names.key()?,
        })
    }
}

impl DynPlugin for OutputStyleSessionPlugin {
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
                    Arc::new(Style(settings)),
                )?;
            }
            Ok(Effect::Done)
        })
    }
}

/// Loads the chosen style's guidance from the setting as it stands; no entry
/// for the default style.
struct Style(Arc<SettingsService>);

impl LoadPrompt for Style {
    fn load(
        &self,
        target: PromptSourceTarget,
        cancel: CancellationToken,
    ) -> HostFuture<'_, Option<PromptEntry>> {
        Box::pin(async move {
            if cancel.is_cancelled() {
                return Err(HostError::Cancelled("prompt source load cancelled".into()));
            }
            let Some(guidance) = chosen(&self.0, &cancel).await else {
                return Ok(None);
            };
            Ok(Some(PromptEntry {
                source: target.source,
                version: format!("sha256:{:x}", Sha256::digest(guidance.as_bytes())),
                body: guidance.into(),
                scope: target.scope,
                delivery: PromptDelivery::System,
                order: ORDER,
            }))
        })
    }
}
