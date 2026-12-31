//! The `sessions` tool: the model looks through the operator's other Sessions
//! on this computer, as Claude Code searches its session transcripts
//! ([web workspace §4.20](../../../docs/design/web-workspace.md#420-past-sessions)).
//! `list` names the Sessions active last, `search` finds the messages that
//! hold some words, and `read` returns one Session's conversation: the
//! operator's messages and the model's replies, without tool calls. It covers
//! what the Session switcher's message search covers, top-level Sessions that
//! are not archived (`read` also opens an archived one or a member's), and it
//! only reads. A member's work is its leader's task, so a member has no such
//! tool.

use crate::agents::AgentIndex;
use crate::protocol::{Catalog, PROTOCOL_VERSION, SessionSummary};
use crate::secret_mask::hide_secrets;
use crate::storage::{TranscriptHit, TranscriptMessage};
use lacus_agent_capabilities::{
    host::{HostFuture, ToolExecutionContext},
    tool_registry::{ToolContribution, ToolHandler, ToolRegistry},
};
use lacus_agent_runtime::{
    CollaborationRole, Names, PartRegistry, PartScope, SessionConfig, SessionIdentity,
};
use lacus_agent_types::{JsonObject, ToolCall, ToolDefinition, ToolResult, ToolSource};
use rutis::Ctx;
use rutis::host::{BoxFuture, CtxHost, DynPlugin, Effect, Key, TypeKey};
use serde_json::{Value, json};
use std::{
    fmt::Write as _,
    sync::{Arc, Weak},
    time::{SystemTime, UNIX_EPOCH},
};
use tokio_util::sync::CancellationToken;

const PLUGIN: &str = "SessionHistory";
/// The Session part's name.
const PART: &str = "SessionHistoryTool";
const NAME: &str = "sessions";
/// The Sessions a list names, and the messages a read returns, by default.
const DEFAULT_LIMIT: usize = 20;
const MAX_LIMIT: usize = 50;
/// The characters a search query has at most, as the Session switcher's.
const MAX_QUERY: usize = 128;
/// The matches a search asks the index for, before it leaves out this
/// Session and other folders.
const SEARCH_HITS: usize = 80;
/// The Sessions a search names at most, and the matches it shows of each.
const SEARCH_SESSIONS: usize = 10;
const HITS_PER_SESSION: usize = 3;
/// A list reads the catalog this many Sessions at a time, and this many
/// pages at most, past members and other folders.
const CATALOG_PAGE: usize = 100;
const CATALOG_PAGES: usize = 5;
/// The characters of a Session's first message a list shows.
const PREVIEW_CHARS: usize = 120;
/// The characters of one message a read shows at most.
const MESSAGE_CHARS: usize = 4_000;
/// The bytes of messages a read returns at most.
const TEXT_LIMIT: usize = 40_000;

const DESCRIPTION: &str = "Look through the user's other Lacus sessions on this computer: what was asked and answered there. list names the sessions active most recently, with their ids, titles and folders; search finds the messages that contain some words, across every session's conversation; read returns one session's conversation, the user's messages and the assistant's replies, without tool calls. Use it when the user refers to earlier work, such as what was done yesterday or a fix from another session, or when the history of a decision matters; lasting facts belong in memories. Search with the distinctive words of what you look for, then read around a match by its number (#). It only reads.";

fn schema() -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["action"],
        "properties": {
            "action": {
                "type": "string",
                "enum": ["list", "search", "read"],
                "description": "list names recent sessions; search finds messages by their words; read returns one session's conversation."
            },
            "query": {
                "type": "string",
                "maxLength": MAX_QUERY,
                "description": "For search: the words to find, as a message would contain them. For list: only sessions whose title, folder or first message contains it."
            },
            "folder": {
                "type": "string",
                "description": "For list and search: only sessions in this folder or below it, an absolute path."
            },
            "session": {
                "type": "string",
                "description": "For read: the session's id, as list and search give it."
            },
            "around": {
                "type": "integer",
                "minimum": 0,
                "description": "For read: a message's number (#), as search gives it; read returns the messages around it."
            },
            "before": {
                "type": "integer",
                "minimum": 0,
                "description": "For read: return the messages before this message number, to page back."
            },
            "after": {
                "type": "integer",
                "minimum": 0,
                "description": "For read: return the messages after this message number, to page forward."
            },
            "limit": {
                "type": "integer",
                "minimum": 1,
                "maximum": MAX_LIMIT,
                "description": "For list: how many sessions (20 by default). For read: how many messages (20 by default; the last ones when no number is given)."
            }
        }
    })
}

/// The process row: registers the Session part when the index stores
/// Sessions, which every search and read needs.
pub(crate) struct SessionHistoryPlugin {
    index: Key<AgentIndex>,
    parts: Key<PartRegistry>,
}

impl SessionHistoryPlugin {
    pub(crate) fn new(names: &Names<'_>) -> rutis::Result<Self> {
        Ok(Self {
            index: names.key()?,
            parts: names.key()?,
        })
    }
}

impl DynPlugin for SessionHistoryPlugin {
    fn name(&self) -> &str {
        PLUGIN
    }

    fn injects(&self) -> Vec<TypeKey> {
        vec![self.index.erase(), self.parts.erase()]
    }

    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        Box::pin(async move {
            let index = ctx.require_at(&self.index)?;
            if !index.stores_sessions() {
                return Ok(Effect::Done);
            }
            // The index owns the Sessions whose tools hold this: a weak
            // reference keeps them from keeping it alive.
            let index = Arc::downgrade(&index);
            let parts = ctx.require_at(&self.parts)?;
            PartRegistry::register(&parts, ctx, PartScope::Session, PART, move |mount| {
                Ok(Some(Box::new(SessionHistorySessionPlugin {
                    identity: mount.names.key()?,
                    config: mount.names.key()?,
                    tools: mount.names.key()?,
                    index: index.clone(),
                })))
            })?;
            Ok(Effect::Done)
        })
    }
}

/// The Session part: the `sessions` tool of every Session but a member's.
struct SessionHistorySessionPlugin {
    identity: Key<SessionIdentity>,
    config: Key<SessionConfig>,
    tools: Key<ToolRegistry>,
    index: Weak<AgentIndex>,
}

impl DynPlugin for SessionHistorySessionPlugin {
    fn name(&self) -> &str {
        PART
    }

    fn injects(&self) -> Vec<TypeKey> {
        vec![
            self.identity.erase(),
            self.config.erase(),
            self.tools.erase(),
        ]
    }

    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        Box::pin(async move {
            if ctx.require_at(&self.config)?.collaboration_role == CollaborationRole::Member {
                return Ok(Effect::Done);
            }
            let identity = ctx.require_at(&self.identity)?;
            ctx.require_at(&self.tools)?.register(
                ctx,
                ToolContribution {
                    definition: ToolDefinition {
                        name: NAME.into(),
                        description: DESCRIPTION.into(),
                        input_schema: serde_json::from_value(schema()).expect("valid tool schema"),
                        source: ToolSource::Extension,
                        risk: Some("read_filesystem".into()),
                        file_changes: None,
                        metadata: None,
                    },
                    handler: Arc::new(SessionsTool {
                        own: identity.session_id.clone(),
                        index: self.index.clone(),
                    }),
                },
            )?;
            Ok(Effect::Done)
        })
    }
}

struct SessionsTool {
    /// This Session's id: a list and a search leave it out.
    own: String,
    index: Weak<AgentIndex>,
}

impl ToolHandler for SessionsTool {
    fn is_read_only_hint(&self) -> bool {
        true
    }

    fn execute(
        &self,
        call: ToolCall,
        _context: ToolExecutionContext,
        cancel: CancellationToken,
    ) -> HostFuture<'_, ToolResult> {
        Box::pin(async move {
            Ok(self
                .run(&call.input, cancel)
                .await
                .unwrap_or_else(ToolResult::error))
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Window {
    Last,
    Around(u64),
    Before(u64),
    After(u64),
}

#[derive(Debug, PartialEq)]
enum Request {
    List {
        query: Option<String>,
        folder: Option<String>,
        limit: usize,
    },
    Search {
        query: String,
        folder: Option<String>,
    },
    Read {
        session: String,
        window: Window,
        limit: usize,
    },
}

impl Request {
    fn parse(input: &JsonObject) -> Result<Self, String> {
        let text = |key: &str| -> Result<Option<String>, String> {
            match input.get(key) {
                None | Some(Value::Null) => Ok(None),
                Some(Value::String(value)) => {
                    let value = value.trim();
                    Ok((!value.is_empty()).then(|| value.to_owned()))
                }
                Some(_) => Err(format!("{key} must be text.")),
            }
        };
        let number = |key: &str| -> Result<Option<u64>, String> {
            match input.get(key) {
                None | Some(Value::Null) => Ok(None),
                Some(value) => value
                    .as_u64()
                    .map(Some)
                    .ok_or_else(|| format!("{key} must be a message number, as search gives it.")),
            }
        };
        let limit = match input.get("limit") {
            None | Some(Value::Null) => DEFAULT_LIMIT,
            Some(value) => value
                .as_u64()
                .filter(|limit| (1..=MAX_LIMIT as u64).contains(limit))
                .ok_or_else(|| format!("limit must be a whole number from 1 to {MAX_LIMIT}."))?
                as usize,
        };
        let query = text("query")?
            .map(|query| query.split_whitespace().collect::<Vec<_>>().join(" "))
            .filter(|query| !query.is_empty());
        if let Some(query) = &query
            && (query.chars().count() > MAX_QUERY || query.contains('\0'))
        {
            return Err(format!("query must be at most {MAX_QUERY} characters."));
        }
        let folder = match text("folder")? {
            Some(folder) if !folder.starts_with('/') && !is_windows_path(&folder) => {
                return Err("folder must be an absolute path.".into());
            }
            folder => folder.map(|folder| trim_folder(&folder).to_owned()),
        };
        match input.get("action").and_then(Value::as_str) {
            Some("list") => Ok(Self::List {
                query,
                folder,
                limit,
            }),
            Some("search") => Ok(Self::Search {
                query: query.ok_or("search needs a query: the words to find.")?,
                folder,
            }),
            Some("read") => {
                let session = text("session")?
                    .ok_or("read needs a session: its id, as list and search give it.")?;
                let windows = [
                    number("around")?.map(Window::Around),
                    number("before")?.map(Window::Before),
                    number("after")?.map(Window::After),
                ];
                let mut given = windows.into_iter().flatten();
                let window = given.next().unwrap_or(Window::Last);
                if given.next().is_some() {
                    return Err("Give at most one of around, before and after.".into());
                }
                Ok(Self::Read {
                    session,
                    window,
                    limit,
                })
            }
            _ => Err("action must be list, search or read.".into()),
        }
    }
}

fn is_windows_path(path: &str) -> bool {
    let bytes = path.as_bytes();
    bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && matches!(bytes[2], b'\\' | b'/')
}

/// `folder` without the separators it ends with, but a root's.
fn trim_folder(folder: &str) -> &str {
    let trimmed = folder.trim_end_matches(['/', '\\']);
    let is_windows_drive = trimmed.len() == 2
        && trimmed.as_bytes()[0].is_ascii_alphabetic()
        && trimmed.as_bytes()[1] == b':';
    if trimmed.len() < folder.len() && (trimmed.is_empty() || is_windows_drive) {
        &folder[..trimmed.len() + 1]
    } else {
        trimmed
    }
}

/// Whether `cwd` is `folder` or a folder below it.
fn within(cwd: &str, folder: &str) -> bool {
    let cwd = trim_folder(cwd);
    cwd == folder
        || cwd
            .strip_prefix(folder)
            .is_some_and(|rest| folder.ends_with(['/', '\\']) || rest.starts_with(['/', '\\']))
}

impl SessionsTool {
    async fn run(
        &self,
        input: &JsonObject,
        cancel: CancellationToken,
    ) -> Result<ToolResult, String> {
        let request = Request::parse(input)?;
        let index = self
            .index
            .upgrade()
            .ok_or("Lacus is restarting its sessions; try again in a moment.")?;
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |since| since.as_millis() as u64);
        let text = match request {
            Request::List {
                query,
                folder,
                limit,
            } => self.list(&index, query, folder, limit, now, cancel).await?,
            Request::Search { query, folder } => {
                self.search(&index, &query, folder.as_deref(), now, cancel)
                    .await?
            }
            Request::Read {
                session,
                window,
                limit,
            } => {
                let Some((summary, messages)) = index
                    .stored_transcript(&session, cancel)
                    .await
                    .map_err(|error| error.to_string())?
                else {
                    return Err(format!(
                        "No session has the id {session}; list and search give the ids."
                    ));
                };
                read(&summary, &messages, window, limit, &self.own, now)
            }
        };
        Ok(ToolResult::text(text))
    }

    async fn list(
        &self,
        index: &AgentIndex,
        query: Option<String>,
        folder: Option<String>,
        limit: usize,
        now: u64,
        cancel: CancellationToken,
    ) -> Result<String, String> {
        let mut shown = Vec::new();
        let mut cursor = None;
        // Whether a Session past the shown ones qualifies, and whether the
        // catalog ended before the pages a list reads did.
        let (mut more, mut exhausted) = (false, false);
        for _ in 0..CATALOG_PAGES {
            let page = index
                .session_catalog(
                    Catalog {
                        archived: Some(false),
                        limit: Some(CATALOG_PAGE),
                        cursor: cursor.take(),
                        query: query.clone(),
                        with_preview: true,
                        with_acp_sessions: true,
                        ..Default::default()
                    },
                    None,
                    PROTOCOL_VERSION,
                    false,
                    cancel.clone(),
                )
                .await
                .map_err(|error| error.to_string())?;
            for summary in page.sessions {
                if summary.session.parent_session_id.is_some()
                    || summary.session.session_id == self.own
                    || folder
                        .as_deref()
                        .is_some_and(|folder| !within(&summary.session.cwd, folder))
                {
                    continue;
                }
                if shown.len() == limit {
                    more = true;
                    break;
                }
                shown.push(summary);
            }
            cursor = page.next_cursor;
            if more {
                break;
            }
            if cursor.is_none() {
                exhausted = true;
                break;
            }
        }
        let scope = match (&query, &folder) {
            (None, None) => String::new(),
            (Some(query), None) => format!(" matching \"{}\"", hide_secrets(query)),
            (None, Some(folder)) => format!(" in {}", hide_secrets(folder)),
            (Some(query), Some(folder)) => format!(
                " matching \"{}\" in {}",
                hide_secrets(query),
                hide_secrets(folder)
            ),
        };
        if shown.is_empty() {
            return Ok(format!(
                "No other session{scope} has messages{}. Archived sessions are not listed.",
                if exhausted {
                    ""
                } else {
                    " among the ones active last"
                }
            ));
        }
        let mut text = format!(
            "{}{scope}, most recently active first; this session is left out:",
            match shown.len() {
                1 => "1 session".to_owned(),
                count => format!("{count} sessions"),
            }
        );
        for summary in &shown {
            let _ = write!(text, "\n- {}", describe(summary, now));
            // A title made from the first message would only repeat it.
            if let Some(preview) = summary.preview.as_deref().map(str::trim)
                && !preview.is_empty()
                && title(summary).is_none_or(|title| one_line(title) != one_line(preview))
            {
                let _ = write!(
                    text,
                    "; first message: \"{}\"",
                    clip(&hide_secrets(&one_line(preview)), PREVIEW_CHARS)
                );
            }
        }
        if more {
            text.push_str(
                "\n\nMore sessions are older; a larger limit, a query or a folder finds them.",
            );
        } else if !exhausted {
            let _ = write!(
                text,
                "\n\nOnly the {} sessions active last were looked through; a query finds older ones.",
                CATALOG_PAGE * CATALOG_PAGES
            );
        }
        text.push_str("\n\nRead one with read and its id, or search their messages with search.");
        Ok(text)
    }

    async fn search(
        &self,
        index: &AgentIndex,
        query: &str,
        folder: Option<&str>,
        now: u64,
        cancel: CancellationToken,
    ) -> Result<String, String> {
        let (sessions, hits) = index
            .search_history(
                query,
                SEARCH_HITS,
                |summary| {
                    summary.session.session_id != self.own
                        && folder.is_none_or(|folder| within(&summary.session.cwd, folder))
                },
                cancel,
            )
            .await
            .map_err(|error| error.to_string())?;
        let mut groups: Vec<(&SessionSummary, Vec<&TranscriptHit>)> = Vec::new();
        for hit in &hits {
            if hit.session_id == self.own {
                continue;
            }
            if let Some((_, matches)) = groups
                .iter_mut()
                .find(|(summary, _)| summary.session.session_id == hit.session_id)
            {
                matches.push(hit);
                continue;
            }
            let Some(summary) = sessions
                .iter()
                .find(|summary| summary.session.session_id == hit.session_id)
            else {
                continue;
            };
            if folder.is_some_and(|folder| !within(&summary.session.cwd, folder)) {
                continue;
            }
            groups.push((summary, vec![hit]));
        }
        let quoted = hide_secrets(query);
        let place = folder.map_or(String::new(), |folder| {
            format!(" in {}", hide_secrets(folder))
        });
        if groups.is_empty() {
            return Ok(format!(
                "No message of the other sessions{place} contains \"{quoted}\". Search with other words, or list the recent sessions; archived sessions are not searched."
            ));
        }
        let found: usize = groups.iter().map(|(_, matches)| matches.len()).sum();
        let mut text = format!(
            "{} in {}{place} {} \"{quoted}\", best match first:",
            if found == 1 {
                "1 message".to_owned()
            } else {
                format!("{found} messages")
            },
            if groups.len() == 1 {
                "1 session".to_owned()
            } else {
                format!("{} sessions", groups.len())
            },
            if found == 1 { "contains" } else { "contain" }
        );
        let mut left = 0;
        for (summary, matches) in groups.iter().take(SEARCH_SESSIONS) {
            let _ = write!(text, "\n\n{}:", describe(summary, now));
            for hit in matches.iter().take(HITS_PER_SESSION) {
                let _ = write!(
                    text,
                    "\n- #{}, {}: {}",
                    hit.sequence,
                    if hit.from_user { "user" } else { "assistant" },
                    hide_secrets(&hit.snippet)
                );
            }
            left += matches.len().saturating_sub(HITS_PER_SESSION);
        }
        let mut notes = Vec::new();
        if left > 0 {
            notes.push(format!(
                "{left} more {} in these sessions.",
                if left == 1 { "match" } else { "matches" }
            ));
        }
        if groups.len() > SEARCH_SESSIONS {
            notes.push(format!(
                "{} more sessions match; narrow the search with more words or a folder.",
                groups.len() - SEARCH_SESSIONS
            ));
        }
        notes.push(
            "Read the conversation around a match with read, the session's id and around set to its number."
                .into(),
        );
        text.push_str("\n\n");
        text.push_str(&notes.join("\n"));
        Ok(text)
    }
}

/// `Title (id …), in folder, active … ago`: a Session as a list and a search
/// name it.
fn describe(summary: &SessionSummary, now: u64) -> String {
    format!(
        "{} (id {}), in {}, active {}",
        title(summary).map_or_else(
            || "Untitled".to_owned(),
            |title| hide_secrets(&one_line(title))
        ),
        summary.session.session_id,
        hide_secrets(&summary.session.cwd),
        ago(summary.updated_at, now)
    )
}

/// A Session's title, when it has one.
fn title(summary: &SessionSummary) -> Option<&str> {
    summary
        .session
        .title
        .as_ref()
        .and_then(|fields| fields.title.as_deref())
        .map(str::trim)
        .filter(|title| !title.is_empty())
}

/// How long before `now` the moment `at` was, both in milliseconds.
fn ago(at: u64, now: u64) -> String {
    let seconds = now.saturating_sub(at) / 1000;
    let (count, unit) = match seconds {
        0..60 => return "just now".into(),
        60..3_600 => (seconds / 60, "minute"),
        3_600..86_400 => (seconds / 3_600, "hour"),
        _ => (seconds / 86_400, "day"),
    };
    format!("{count} {unit}{} ago", if count == 1 { "" } else { "s" })
}

fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// `text`'s first `chars` characters, with an ellipsis when it is longer.
fn clip(text: &str, chars: usize) -> String {
    match text.char_indices().nth(chars) {
        Some((end, _)) => format!("{}…", &text[..end]),
        None => text.to_owned(),
    }
}

/// The messages a read returns: `limit` of them where `window` places them,
/// fewer when their text passes [`TEXT_LIMIT`].
fn read(
    summary: &SessionSummary,
    messages: &[TranscriptMessage],
    window: Window,
    limit: usize,
    own: &str,
    now: u64,
) -> String {
    let total = messages.len();
    let mut header = format!(
        "Session {}, started {}",
        describe(summary, now),
        ago(summary.session.created_at, now)
    );
    if summary.session.session_id == own {
        header.push_str("; it is this session");
    }
    if summary.archived {
        header.push_str("; the user archived it");
    }
    if total == 0 {
        header.push_str(". It has no messages yet.");
        return header;
    }
    // Messages stand in the order the model saw them; a queued message's
    // number can be lower than the reply before it.
    let first = |past: &dyn Fn(u64) -> bool| {
        messages
            .iter()
            .position(|message| past(message.sequence))
            .unwrap_or(total)
    };
    // The number a note gives to page with is a message's own: paging from
    // its place, not from the numbers around it, skips none of the messages
    // whose numbers are out of order.
    let place = |number: u64| {
        messages
            .iter()
            .position(|message| message.sequence == number)
    };
    // The window, and the message an around read keeps at its middle.
    let (mut start, mut end, anchor) = match window {
        Window::Last => (total.saturating_sub(limit), total, None),
        Window::Before(number) => {
            let end = place(number).unwrap_or_else(|| first(&|sequence| sequence >= number));
            (end.saturating_sub(limit), end, None)
        }
        Window::After(number) => {
            let start = place(number)
                .map_or_else(|| first(&|sequence| sequence > number), |index| index + 1);
            (start, (start + limit).min(total), None)
        }
        Window::Around(number) => {
            let center = messages
                .iter()
                .enumerate()
                .min_by_key(|(_, message)| message.sequence.abs_diff(number))
                .map_or(0, |(index, _)| index);
            let start = center
                .saturating_sub((limit - 1) / 2)
                .min(total.saturating_sub(limit));
            (start, (start + limit).min(total), Some(center))
        }
    };
    if start >= end {
        return format!(
            "{header}. It has {total} {}, none {} that number; read without a number for its last ones.",
            if total == 1 { "message" } else { "messages" },
            if matches!(window, Window::Before(_)) {
                "before"
            } else {
                "after"
            }
        );
    }
    let base = start;
    let rendered: Vec<String> = messages[start..end]
        .iter()
        .map(|message| {
            format!(
                "[#{}] {}:\n{}",
                message.sequence,
                // A user message dates the turn it starts.
                if message.from_user {
                    format!("user, {}", ago(message.time, now))
                } else {
                    "assistant".to_owned()
                },
                cut(&hide_secrets(&message.text))
            )
        })
        .collect();
    let size_of = |index: usize| rendered[index - base].len() + 2;
    let mut size: usize = (start..end).map(size_of).sum();
    let mut shortened = false;
    while size > TEXT_LIMIT && end - start > 1 {
        // Keep the messages nearest what the read asked for.
        let drop_first = match anchor {
            Some(anchor) => anchor - start > end - 1 - anchor,
            None => !matches!(window, Window::After(_)),
        };
        if drop_first {
            size -= size_of(start);
            start += 1;
        } else {
            end -= 1;
            size -= size_of(end);
        }
        shortened = true;
    }
    let shown = end - start;
    let mut text = format!(
        "{header}. {}:\n\n{}",
        if shown == total {
            if total == 1 {
                "Its only message".to_owned()
            } else {
                format!("All {total} of its messages")
            }
        } else {
            format!(
                "Messages #{} to #{}, {shown} of {total}",
                messages[start].sequence,
                messages[end - 1].sequence
            )
        },
        rendered[start - base..end - base].join("\n\n")
    );
    let mut notes = Vec::new();
    if start > 0 {
        notes.push(format!(
            "{start} earlier {}: read with before={}.",
            if start == 1 { "message" } else { "messages" },
            messages[start].sequence
        ));
    }
    if end < total {
        notes.push(format!(
            "{} later {}: read with after={}.",
            total - end,
            if total - end == 1 {
                "message"
            } else {
                "messages"
            },
            messages[end - 1].sequence
        ));
    }
    if shortened {
        notes.push(format!(
            "Fewer messages than asked are shown: a read returns {TEXT_LIMIT} bytes at most."
        ));
    }
    if !notes.is_empty() {
        text.push_str("\n\n");
        text.push_str(&notes.join("\n"));
    }
    text
}

/// A message's text, its first [`MESSAGE_CHARS`] characters when longer.
fn cut(text: &str) -> String {
    match text.char_indices().nth(MESSAGE_CHARS) {
        Some((end, _)) => format!(
            "{}\n… ({} more characters)",
            &text[..end],
            text[end..].chars().count()
        ),
        None => text.to_owned(),
    }
}
