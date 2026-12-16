//! Reply blocks the Web workspace draws in place of their code: a fenced code
//! block whose info string is `widget` as a live picture
//! (`docs/design/web-workspace.md` §4.13), one whose info string is `task` as
//! a card that starts the suggested task in a new Session (§4.14), one whose
//! info string is `choices` as buttons that send a reply to the question the
//! reply ends with (§4.16), and one whose info string is `findings` as review
//! findings the user ticks to have fixed (§4.19); and a Markdown image of a
//! workspace file as the picture itself (§4.18). The daemon's part is telling
//! the model about them: the `lacus/widget`, `lacus/tasks`, `lacus/choices`,
//! `lacus/images` and `lacus/findings` system prompt sources of every Session
//! but a member's, whose replies go to another agent rather than to the user.
//! The same Sessions get `mark_chapter`, whose calls the workspace draws as
//! chapter dividers and lists in its table of contents (§4.17); the tool only
//! checks its input, the call itself is the record.

use lacus_agent_capabilities::{
    host::{HostError, HostFuture, LoadPrompt, ToolExecutionContext},
    prompt_registry::PromptRegistry,
    tool_registry::{ToolContribution, ToolHandler, ToolRegistry, definition},
};
use lacus_agent_runtime::{
    CollaborationRole, Names, PartRegistry, PartScope, PromptSourceTarget, SessionConfig,
};
use lacus_agent_types::{
    PromptDelivery, PromptEntry, ToolCall, ToolDefinition, ToolResult, ToolSource,
};
use rutis::Ctx;
use rutis::host::{BoxFuture, CtxHost, DynPlugin, Effect, Key, TypeKey};
use serde_json::{Map, Value, json};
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
const IMAGES_SOURCE: &str = "lacus/images";
/// Right after the quick replies guide.
const IMAGES_ORDER: i32 = 48;
const FINDINGS_SOURCE: &str = "lacus/findings";
/// Right after the images guide, before the Session's own prompt (50).
const FINDINGS_ORDER: i32 = 49;
/// The tool whose calls mark chapters; `session.prompts` lists them by it.
pub(crate) const CHAPTER_TOOL: &str = "mark_chapter";
/// Characters a chapter's title keeps; the description asks for under 40.
const MAX_CHAPTER_TITLE_CHARS: usize = 80;
/// Characters a chapter's summary keeps.
const MAX_CHAPTER_SUMMARY_CHARS: usize = 200;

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

const IMAGES_GUIDE: &str = "# Images

To show the user an image file, such as a chart you rendered, a screenshot you took or a diagram you saved, embed it in your reply with Markdown image syntax and its path, relative to the working directory or absolute: `![Login page at 360 px wide](screenshots/login-360.png)`. The Lacus workspace draws the picture inside your reply, and a click opens it in the file view. Say in the alt text what the picture shows.

- PNG, JPEG, GIF, WebP and SVG files of the workspace or of the session's output folder show, up to 10 MB; give any other file's path as a link.
- A picture on the web loads only when the user asks for it: do not rely on one, and never put data in an image's address.";

const FINDINGS_GUIDE: &str = "# Review findings

When you report what a code review found, such as for /review, a review skill or a user asking you to review changes, give the findings as one fenced code block whose info string is `findings`, in place of a list of them: a JSON array of objects, most severe first, such as {\"severity\": \"high\", \"file\": \"src/session.ts\", \"line\": 42, \"title\": \"...\", \"failure\": \"...\", \"fix\": \"...\"}. The Lacus workspace draws each finding as a card with its location as a link to the line, and the user ticks the ones they want you to fix.

- severity: `critical`, `high`, `medium` or `low`. file: the path relative to the working directory; line: the line the finding is about, left out when there is none.
- title: the defect in one sentence. failure: the concrete input or state and the wrong result it leads to. fix: the change that closes it. All three in the user's language.
- Add \"unsure\": true to a finding that needs a human check, and say in failure what would settle it.
- Put the verdict before the block and anything else, such as what you covered, after it. No block when there are no findings, and never one in a report to another agent.";

const CHAPTER_DESCRIPTION: &str = "Mark the start of a new chapter in this session. The Lacus workspace draws a divider with the title in the transcript and lists the chapters in a table of contents, so the user can see the shape of the work and jump between its parts.

Call it when the work moves to a meaningfully different phase: from exploring to implementing, from a fix that landed to verifying it, or to an unrelated request the user turned to. Use it sparingly: a chapter covers a coherent stretch of work, not a single step, and a typical session has 3 to 8. Do not mark the start of the session's first request. Call it in the same response as the first tool call of the new phase, so it costs no extra round trip.";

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

/// The `Widget` Session part: registers the guides and `mark_chapter`, which
/// a member leaves out.
struct WidgetSessionPlugin {
    prompts: Key<PromptRegistry>,
    config: Key<SessionConfig>,
    tools: Key<ToolRegistry>,
}

impl WidgetSessionPlugin {
    fn new(names: &Names<'_>) -> rutis::Result<Self> {
        Ok(Self {
            prompts: names.key()?,
            config: names.key()?,
            tools: names.key()?,
        })
    }
}

impl DynPlugin for WidgetSessionPlugin {
    fn name(&self) -> &str {
        PART
    }

    fn injects(&self) -> Vec<TypeKey> {
        vec![
            self.prompts.erase(),
            self.config.erase(),
            self.tools.erase(),
        ]
    }

    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        Box::pin(async move {
            let prompts = ctx.require_at(&self.prompts)?;
            let config = ctx.require_at(&self.config)?;
            let tools = ctx.require_at(&self.tools)?;
            if config.collaboration_role != CollaborationRole::Member && config.workspace_ui {
                prompts.register(ctx, SOURCE, Arc::new(Guide(GUIDE, ORDER)))?;
                prompts.register(ctx, TASKS_SOURCE, Arc::new(Guide(TASKS_GUIDE, TASKS_ORDER)))?;
                prompts.register(
                    ctx,
                    CHOICES_SOURCE,
                    Arc::new(Guide(CHOICES_GUIDE, CHOICES_ORDER)),
                )?;
                prompts.register(
                    ctx,
                    IMAGES_SOURCE,
                    Arc::new(Guide(IMAGES_GUIDE, IMAGES_ORDER)),
                )?;
                prompts.register(
                    ctx,
                    FINDINGS_SOURCE,
                    Arc::new(Guide(FINDINGS_GUIDE, FINDINGS_ORDER)),
                )?;
                tools.register(
                    ctx,
                    ToolContribution {
                        definition: chapter_definition(),
                        handler: Arc::new(MarkChapter),
                    },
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

fn chapter_definition() -> ToolDefinition {
    let mut tool = definition(
        CHAPTER_TOOL,
        CHAPTER_DESCRIPTION,
        json!({
            "type": "object",
            "additionalProperties": false,
            "required": ["title"],
            "properties": {
                "title": {"type": "string", "minLength": 1, "maxLength": MAX_CHAPTER_TITLE_CHARS, "description": "A short noun phrase in the user's language, under 40 characters, such as \"Codebase exploration\" or \"Login bug fix\"."},
                "summary": {"type": "string", "maxLength": MAX_CHAPTER_SUMMARY_CHARS, "description": "One line on what the chapter covers."}
            }
        }),
    );
    tool.source = ToolSource::Extension;
    tool.risk = Some("session".into());
    tool
}

/// A chapter as a `mark_chapter` call marks it: its title and summary with
/// their whitespace runs joined into single spaces.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Chapter {
    pub title: String,
    pub summary: Option<String>,
}

/// The chapter a `mark_chapter` call's input marks, or why it marks none: a
/// title is required and neither may run past its length or bring another
/// field. An empty summary is none.
pub(crate) fn chapter(input: &Map<String, Value>) -> Result<Chapter, String> {
    if let Some(field) = input
        .keys()
        .find(|field| !matches!(field.as_str(), "title" | "summary"))
    {
        return Err(format!(
            "mark_chapter takes title and summary only, not {field}."
        ));
    }
    let title = match input.get("title") {
        Some(Value::String(title)) => joined(title),
        _ => String::new(),
    };
    if title.is_empty() {
        return Err("mark_chapter requires title: a short noun phrase.".into());
    }
    if title.chars().count() > MAX_CHAPTER_TITLE_CHARS {
        return Err(format!(
            "The title runs past {MAX_CHAPTER_TITLE_CHARS} characters; keep it under 40."
        ));
    }
    let summary = match input.get("summary") {
        None | Some(Value::Null) => None,
        Some(Value::String(summary)) => Some(joined(summary)).filter(|summary| !summary.is_empty()),
        Some(_) => return Err("summary must be a string.".into()),
    };
    if summary
        .as_ref()
        .is_some_and(|summary| summary.chars().count() > MAX_CHAPTER_SUMMARY_CHARS)
    {
        return Err(format!(
            "The summary runs past {MAX_CHAPTER_SUMMARY_CHARS} characters; keep it to one line."
        ));
    }
    Ok(Chapter { title, summary })
}

fn joined(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// `mark_chapter`: checks the chapter; the recorded call is the chapter.
struct MarkChapter;

impl ToolHandler for MarkChapter {
    fn execute(
        &self,
        call: ToolCall,
        _context: ToolExecutionContext,
        _cancel: CancellationToken,
    ) -> HostFuture<'_, ToolResult> {
        Box::pin(async move {
            Ok(match chapter(&call.input) {
                Ok(chapter) => ToolResult::text(format!(
                    "Chapter \"{}\" marked. Carry on with the work.",
                    chapter.title
                )),
                Err(reason) => ToolResult::error(reason),
            })
        })
    }
}
