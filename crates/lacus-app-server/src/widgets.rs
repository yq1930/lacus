//! Widgets: a reply's fenced code block whose info string is `widget`, which
//! the Web workspace draws as a live picture in place of its code
//! (`docs/design/web-workspace.md` §4.13). The daemon's part is telling the
//! model about it: the `lacus/widget` system prompt source of every Session
//! but a member's, whose replies go to another agent rather than to the user.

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

const GUIDE: &str = "# Visuals

The Lacus workspace draws a fenced code block whose info string is `widget` as a live picture inside your reply, in place of its code. Write an HTML fragment or one `<svg>` in it. Use one when a picture says it better than words: a chart of numbers you have, an architecture or flow diagram, a timeline, a side-by-side comparison, a small calculator or interactive explanation. Do not use one for code or files the user should keep, for what a sentence, list or table says as well, or in a report to another agent; a ```mermaid block draws simple diagrams.

- It is as wide as the reply, at most 768 px and narrower in small windows, and as tall as its content: size it by its content, never with `vh`, and give an `<svg>` a viewBox and `width=\"100%\"`.
- It runs isolated, with no network and nothing of the workspace: no fetch, and no external scripts, stylesheets, fonts or images. Inline every style and script, and draw with SVG, canvas or HTML.
- Its page is transparent, and these CSS variables follow the user's light or dark theme: --foreground, --muted-foreground, --background, --card, --muted, --border, --primary, --accent, --success, --warning, --danger, --font-sans, --font-mono, and --series-1 to --series-7 for data series. Color with them, not fixed colors, so it reads in both themes.
- In a click handler, `sendPrompt(text)` puts text in the user's message box for them to send.
- Plot only data you have, with labelled axes and units. Keep it under 60 KB and refer to it in words: the user sees the picture, not its code.";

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

/// The `Widget` Session part: registers the guide, which a member leaves out.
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
                prompts.register(ctx, SOURCE, Arc::new(Guide))?;
            }
            Ok(Effect::Done)
        })
    }
}

struct Guide;

impl LoadPrompt for Guide {
    fn load(
        &self,
        target: PromptSourceTarget,
        cancel: CancellationToken,
    ) -> HostFuture<'_, Option<PromptEntry>> {
        Box::pin(async move {
            if cancel.is_cancelled() {
                return Err(HostError::Cancelled("prompt source load cancelled".into()));
            }
            Ok(Some(PromptEntry {
                source: target.source,
                version: format!("sha256:{:x}", Sha256::digest(GUIDE.as_bytes())),
                body: GUIDE.into(),
                scope: target.scope,
                delivery: PromptDelivery::System,
                order: ORDER,
            }))
        })
    }
}
