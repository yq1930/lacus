//! Reply blocks the Web workspace draws in place of their code: a fenced code
//! block whose info string is `widget` as a live picture
//! (`docs/design/web-workspace.md` §4.13), one whose info string is `task` as
//! a card that starts the suggested task in a new Session (§4.14), and one
//! whose info string is `choices` as buttons that send a reply to the question
//! the reply ends with (§4.16). The daemon's part is telling the model about
//! them: the `lacus/widget`, `lacus/tasks` and `lacus/choices` system prompt
//! sources of every Session but a member's, whose replies go to another agent
//! rather than to the user.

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
use sha2::{Digest, Sha256};
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

const PART: &str = "Widget";
const SOURCE: &str = "lacus/widget";
/// After the memory guide (40), before the Session's own prompt (50).
const ORDER: i32 = 45;
const TASKS_SOURCE: &str = "lacus/tasks";
/// Right after the widget guide.
const TASKS_ORDER: i32 = 46;
const CHOICES_SOURCE: &str = "lacus/choices";
/// Right after the tasks guide.
const CHOICES_ORDER: i32 = 47;

const GUIDE: &str = "# Visuals

The Lacus workspace draws a fenced code block whose info string is `widget` as a live picture inside your reply, in place of its code. Write an HTML fragment or one `<svg>` in it. Use one when a picture says it better than words: a chart of numbers you have, an architecture or flow diagram, a timeline, a side-by-side comparison, a small calculator or interactive explanation. Do not use one for code or files the user should keep, for what a sentence, list or table says as well, or in a report to another agent; a ```mermaid block draws simple diagrams.

- It is as wide as the reply, at most 768 px and narrower in small windows, and as tall as its content: size it by its content, never with `vh`, and give an `<svg>` a viewBox and `width=\"100%\"`.
- It runs isolated, with no network and nothing of the workspace: no fetch, and no external scripts, stylesheets, fonts or images. Inline every style and script, and draw with SVG, canvas or HTML.
- Its page is transparent, and these CSS variables follow the user's light or dark theme: --foreground, --muted-foreground, --background, --card, --muted, --border, --primary, --accent, --success, --warning, --danger, --font-sans, --font-mono, and --series-1 to --series-7 for data series. Color with them, not fixed colors, so it reads in both themes.
- In a click handler, `sendPrompt(text)` puts text in the user's message box for them to send.
- Plot only data you have, with labelled axes and units. Keep it under 60 KB and refer to it in words: the user sees the picture, not its code.";

const TASKS_GUIDE: &str = "# Suggested tasks

When your work turns up a separate task worth doing later, such as a bug you noticed in passing, a cleanup, or the follow-up your answer recommends, suggest it as a task card instead of only mentioning it. Write a fenced code block whose info string is `task`, holding one JSON object: {\"title\": \"...\", \"prompt\": \"...\"}. The Lacus workspace draws it as a card that starts the task in a new Session in this folder; the user decides whether to start it.

- title: what the task does, under 60 characters, in the user's language.
- prompt: a complete brief, in the user's language, for an agent that has not seen this conversation: what to do, the files or area, what you already found, and what done looks like.
- Suggest only work that stands on its own outside what the user asked for. Never suggest what you are about to do anyway, a step of the current task, or a one-line change: do those, or ask.
- At most three cards in a reply, one per independent task, after your answer. Never write one in a report to another agent.";

const CHOICES_GUIDE: &str = "# Quick replies

When your reply ends with a question that leaves the next step to the user, such as whether to go ahead, which of two ways to take, or whether to commit or push, follow that question with a fenced code block whose info string is `choices`, holding a JSON array of 2 to 4 strings: the replies the user is most likely to send, each worded as the user would say it, in the user's language and under 40 characters, the one you recommend first. The Lacus workspace draws them as buttons under your reply; a click sends that text as the user's message, and the user can still type anything else.

- Put the question alone on the line before the block, and the block last in the reply. At most one block in a reply.
- Only for a decision that is the user's to make. Never for a rhetorical question, for one the user answers with free text such as a name or a description, or in a report to another agent.
- Do not end with a question just to offer buttons: when the next step is clear and yours to take, take it. A question that has to be answered before you can go on with the task belongs to the ask_user tool.";

/// The `Widgets` process row: mounts the Session part.
pub struct WidgetsPlugin {
    parts: Key<PartRegistry>,
}

impl WidgetsPlugin {
    pub fn new(names: &Names<'_>) -> rutis::Result<Self> {
        Ok(Self {
            parts: names.key()?,
        })
    }
}

impl DynPlugin for WidgetsPlugin {
    fn name(&self) -> &str {
        "widgets"
    }

    fn injects(&self) -> Vec<TypeKey> {
        vec![self.parts.erase()]
    }

    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        Box::pin(async move {
            let parts = ctx.require_at(&self.parts)?;
            PartRegistry::register(&parts, ctx, PartScope::Session, PART, |mount| {
                Ok(Some(Box::new(WidgetSessionPlugin::new(mount.names)?)))
            })?;
            Ok(Effect::Done)
        })
    }
}

/// The `Widget` Session part: registers the guides, which a member leaves out.
struct WidgetSessionPlugin {
    prompts: Key<PromptRegistry>,
    config: Key<SessionConfig>,
}

impl WidgetSessionPlugin {
    fn new(names: &Names<'_>) -> rutis::Result<Self> {
        Ok(Self {
            prompts: names.key()?,
            config: names.key()?,
        })
    }
}

impl DynPlugin for WidgetSessionPlugin {
    fn name(&self) -> &str {
        PART
    }

    fn injects(&self) -> Vec<TypeKey> {
        vec![self.prompts.erase(), self.config.erase()]
    }

    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        Box::pin(async move {
            let prompts = ctx.require_at(&self.prompts)?;
            let config = ctx.require_at(&self.config)?;
            if config.collaboration_role != CollaborationRole::Member {
                prompts.register(ctx, SOURCE, Arc::new(Guide(GUIDE, ORDER)))?;
                prompts.register(ctx, TASKS_SOURCE, Arc::new(Guide(TASKS_GUIDE, TASKS_ORDER)))?;
                prompts.register(
                    ctx,
                    CHOICES_SOURCE,
                    Arc::new(Guide(CHOICES_GUIDE, CHOICES_ORDER)),
                )?;
            }
            Ok(Effect::Done)
        })
    }
}

/// A guide's text and its place among the system entries.
struct Guide(&'static str, i32);

impl LoadPrompt for Guide {
    fn load(
        &self,
        target: PromptSourceTarget,
        cancel: CancellationToken,
    ) -> HostFuture<'_, Option<PromptEntry>> {
        let Guide(body, order) = *self;
        Box::pin(async move {
            if cancel.is_cancelled() {
                return Err(HostError::Cancelled("prompt source load cancelled".into()));
            }
            Ok(Some(PromptEntry {
                source: target.source,
                version: format!("sha256:{:x}", Sha256::digest(body.as_bytes())),
                body: body.into(),
                scope: target.scope,
                delivery: PromptDelivery::System,
                order,
            }))
        })
    }
}
