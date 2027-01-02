//! Memory across Sessions: facts the agent keeps as files under
//! `<product home>/memory`, one folder for the user and one per project, each
//! listed in its `MEMORY.md`. A Session reads both indexes when it starts and
//! offers the `memory` tool. Design: `docs/design/plugins/Memory.md`.

use crate::{
    methods::ManagementMethods,
    protocol::Empty,
    secret_mask::mask_secrets,
    settings::{
        SettingsChanged, SettingsScope, SettingsService, SourceDeclaration, settings_changes,
    },
};
use lacus_agent_capabilities::{
    context_block,
    host::{HostError, HostFuture, LoadPrompt, ToolExecutionContext},
    methods::{Interruption, MethodDecl, RpcError, params, reply},
    prompt_registry::{PromptRegistry, targets},
    tool_registry::{
        ToolContribution, ToolHandler, ToolProvider, ToolProviderChanged, ToolRegistry,
        ToolSourceSet, tool_provider_changes,
    },
};
use lacus_agent_runtime::{
    BranchLifecycle, CollaborationRole, ConfigureControl, ConfigureUpdate, Names, PartRegistry,
    PartScope, PromptSourceTarget, SESSION_GROUP, SessionConfig,
};
use lacus_agent_types::{
    JsonObject, PromptDelivery, PromptEntry, ToolCall, ToolDefinition, ToolResult, ToolSource,
};
use rutis::{Ctx, Event};
use rutis::host::{BoxFuture, CtxHost, DynPlugin, Effect, InstanceId, Key, TypeKey};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    path::{Path, PathBuf},
    process::Stdio,
    sync::{Arc, Mutex},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::{
    io::AsyncWriteExt,
    process::Command,
    sync::{Mutex as AsyncMutex, OnceCell, watch},
};
use tokio_util::{sync::CancellationToken, task::TaskTracker};

const SOURCE: &str = "memory";
const TOOL: &str = "memory";
const INSTRUCTIONS: &str = "lacus/memory/instructions";
const INDEX: &str = "lacus/memory/index";
const MEMORY_CHANGES: &str = "memory/changed";
const INDEX_FILE: &str = "MEMORY.md";
const INDEX_LINES: usize = 200;
const INDEX_BYTES: usize = 25_000;
const NAME_LIMIT: usize = 64;
const DESCRIPTION_LIMIT: usize = 200;
const CONTENT_LIMIT: usize = 20_000;
const GIT_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Clone, Debug, Serialize, Deserialize)]
struct MemoryChanged {
    /// Specific memory folder that changed (`None` when user-wide or cleared).
    dir: Option<PathBuf>,
}
impl Event for MemoryChanged {
    const NAME: &'static str = "memory.changed";
    type Value = ();
    fn name(&self) -> &str {
        MEMORY_CHANGES
    }
}

const GUIDE: &str = "# Memory

You have a memory that lasts across sessions on this computer, kept with the `memory` tool. The memory index, delivered as state when a session starts, lists every saved memory: user memories apply in every project, project memories only in the project they belong to.

Each memory holds one fact and has a type:
- user: who the user is: role, expertise, preferences.
- feedback: guidance the user gave on how you should work, both corrections and approaches they confirmed. Add a line starting with `Why:` and one starting with `How to apply:`.
- project: ongoing work, goals or constraints of the project that its code and history do not show. Add `Why:` and `How to apply:` lines, and write dates as absolute dates.
- reference: where to find things outside the project, such as URLs, dashboards or tickets.

Save a memory when the user asks you to remember something, when the user corrects how you work or confirms an approach that was not obvious, and when you learn a lasting fact about the user or the project that later sessions will need. Do not save what the repository already records (code structure, past fixes, git history, AGENTS.md), what only matters to this conversation, or secrets such as keys, tokens and passwords.

Before saving, check the index for a memory that already covers the fact and update that memory instead of adding another. Delete a memory that turns out to be wrong. A memory reflects what was true when it was written: check the files, names and flags it mentions before you rely on them.";

const MEMBER_GUIDE: &str = "# Memory

The memory index, delivered as state when a session starts, lists what earlier sessions on this computer saved: user memories apply in every project, project memories only in the project they belong to. Read a memory with the `memory` tool before relying on its details; it reflects what was true when it was written. Only your leader saves memories: tell it what is worth remembering.";

const DESCRIPTION: &str = "List, search, read, write or delete memories: facts that last across sessions on this computer. A memory holds one fact, with a name, a one-line description and a type. Writing an existing name replaces that memory. Keys, tokens and passwords in a memory are masked before it is saved.";

const MEMBER_DESCRIPTION: &str = "List, search or read memories: facts that earlier sessions on this computer saved. Only your leader writes or deletes memories.";

const MEMBER_REFUSED: &str =
    "Only your leader writes or deletes memories; tell it what is worth remembering.";

const NO_PROJECT: &str =
    "This session has no project folder, so it has no project memory; use scope \"user\".";

fn input_schema(member: bool) -> Value {
    let actions: &[&str] = if member {
        &["list", "search", "read"]
    } else {
        &["list", "search", "read", "write", "delete"]
    };
    let mut properties = json!({
        "action": { "type": "string", "enum": actions },
        "scope": {
            "type": "string",
            "enum": ["user", "project"],
            "description": "user: applies in every project. project: applies in this session's project. list and search cover both when omitted."
        },
        "name": {
            "type": "string",
            "description": "Lowercase words joined by hyphens, such as prefers-pnpm."
        },
        "query": {
            "type": "string",
            "description": "Keywords for action \"search\" to find matching memories across names, descriptions and contents."
        }
    });
    if !member {
        properties["description"] = json!({
            "type": "string",
            "description": "One line that tells a later session whether this memory is relevant."
        });
        properties["type"] = json!({
            "type": "string",
            "enum": ["user", "feedback", "project", "reference"]
        });
        properties["content"] = json!({ "type": "string", "description": "The memory itself." });
    }
    json!({
        "type": "object",
        "properties": properties,
        "required": ["action"],
        "additionalProperties": false
    })
}

fn source_declaration() -> SourceDeclaration {
    SourceDeclaration {
        source: SOURCE.into(),
        user_file: "memory.json".into(),
        project_file: None,
        schema: json!({
            "type": "object",
            "additionalProperties": false,
            "properties": { "enabled": { "type": "boolean", "default": true } }
        }),
        user_only: vec!["/enabled".into()],
    }
}

#[derive(Deserialize)]
struct Document {
    enabled: bool,
}

async fn enabled(settings: &SettingsService, cancel: &CancellationToken) -> bool {
    match settings
        .read_declared(SOURCE, SettingsScope::User, cancel)
        .await
    {
        Ok(snapshot) => serde_json::from_value::<Document>(snapshot.document)
            .is_ok_and(|document| document.enabled),
        Err(_) => false,
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
enum Scope {
    User,
    Project,
}

impl Scope {
    fn as_str(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Project => "project",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
enum Kind {
    User,
    Feedback,
    Project,
    Reference,
}

impl Kind {
    fn as_str(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Feedback => "feedback",
            Self::Project => "project",
            Self::Reference => "reference",
        }
    }

    fn parse(value: &str) -> Option<Self> {
        [Self::User, Self::Feedback, Self::Project, Self::Reference]
            .into_iter()
            .find(|kind| kind.as_str() == value)
    }
}

/// Formats a `SystemTime` as a UTC `YYYY-MM-DD` date string (Howard Hinnant's civil-from-days).
fn format_utc_date(time: SystemTime) -> Option<String> {
    let secs = time.duration_since(UNIX_EPOCH).ok()?.as_secs();
    let days = (secs / 86_400) as i64;
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + i64::from(m <= 2);
    Some(format!("{year:04}-{m:02}-{d:02}"))
}

fn today_utc_date() -> String {
    format_utc_date(SystemTime::now()).unwrap_or_else(|| "1970-01-01".to_owned())
}

/// A memory as its folder lists it. A file without front matter lists with
/// an empty description and no type.
#[derive(Serialize)]
struct Entry {
    name: String,
    description: String,
    #[serde(rename = "type", skip_serializing_if = "Option::is_none")]
    kind: Option<Kind>,
    #[serde(skip_serializing_if = "Option::is_none")]
    updated: Option<String>,
}

impl Entry {
    fn line(&self) -> String {
        let meta = match (self.kind, self.updated.as_deref()) {
            (Some(kind), Some(date)) => format!(" [{}, {date}]", kind.as_str()),
            (Some(kind), None) => format!(" [{}]", kind.as_str()),
            (None, Some(date)) => format!(" [{date}]"),
            (None, None) => String::new(),
        };
        format!("- [{0}]({0}.md){meta} — {1}", self.name, self.description)
    }
}

#[derive(Serialize)]
struct Memory {
    #[serde(flatten)]
    entry: Entry,
    content: String,
}

/// What a write saves; the name is valid and the texts are in bounds.
struct Draft {
    name: String,
    description: String,
    kind: Kind,
    updated: String,
    content: String,
}

impl Draft {
    fn new(name: &str, description: &str, kind: Kind, content: &str) -> Result<Self, String> {
        check_name(name)?;
        let description = description.split_whitespace().collect::<Vec<_>>().join(" ");
        if description.is_empty() || description.chars().count() > DESCRIPTION_LIMIT {
            return Err(format!(
                "description must be one line of 1 to {DESCRIPTION_LIMIT} characters."
            ));
        }
        let content = content.trim();
        if content.is_empty() || content.chars().count() > CONTENT_LIMIT {
            return Err(format!(
                "content must have 1 to {CONTENT_LIMIT} characters."
            ));
        }
        Ok(Self {
            name: name.to_owned(),
            description,
            kind,
            updated: today_utc_date(),
            content: content.to_owned(),
        })
    }

    fn masked(&self) -> Self {
        Self {
            name: self.name.clone(),
            description: mask_secrets(&self.description),
            kind: self.kind,
            updated: self.updated.clone(),
            content: mask_secrets(&self.content),
        }
    }

    fn file(&self) -> String {
        let desc = encode_yaml_scalar(&self.description);
        format!(
            "---\nname: {}\ndescription: {}\ntype: {}\nupdated: {}\n---\n\n{}\n",
            self.name,
            desc,
            self.kind.as_str(),
            self.updated,
            self.content
        )
    }
}

fn encode_yaml_scalar(value: &str) -> String {
    let single_line = value.replace(['\r', '\n'], " ");
    let trimmed = single_line.trim();
    let needs_quotes = trimmed.is_empty()
        || trimmed.starts_with(['"', '\'', '-', ':', '?', '[', ']', '{', '}', '#', '&', '*', '!', '|', '>', '%', '@', '`'])
        || trimmed.ends_with(['"', '\''])
        || trimmed.contains(": ");
    if needs_quotes {
        serde_json::to_string(trimmed).unwrap_or_else(|_| trimmed.to_owned())
    } else {
        trimmed.to_owned()
    }
}

fn decode_yaml_scalar(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.starts_with('"')
        && trimmed.ends_with('"')
        && trimmed.len() >= 2
        && let Ok(parsed) = serde_json::from_str::<String>(trimmed)
    {
        return parsed;
    }
    if trimmed.starts_with('\'') && trimmed.ends_with('\'') && trimmed.len() >= 2 {
        return trimmed[1..trimmed.len() - 1].replace("''", "'");
    }
    trimmed.to_owned()
}

/// `memory` is refused because `MEMORY.md` takes that file name on a
/// case-insensitive file system.
fn check_name(name: &str) -> Result<(), String> {
    let valid = name.len() <= NAME_LIMIT
        && name != "memory"
        && name.split('-').all(|word| {
            !word.is_empty()
                && word
                    .bytes()
                    .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
        });
    if valid {
        Ok(())
    } else {
        Err(format!(
            "name must be lowercase words joined by hyphens, at most {NAME_LIMIT} characters, and not \"memory\"."
        ))
    }
}

/// A memory file split into its entry and its body.
fn parse_file(name: &str, text: &str) -> (Entry, String) {
    let mut entry = Entry {
        name: name.to_owned(),
        description: String::new(),
        kind: None,
        updated: None,
    };
    let trimmed_bom = text.trim_start_matches('\u{feff}');
    let Some(rest) = trimmed_bom
        .strip_prefix("---\n")
        .or_else(|| trimmed_bom.strip_prefix("---\r\n"))
    else {
        return (entry, trimmed_bom.trim().to_owned());
    };
    let mut offset = 0usize;
    let mut close_range: Option<(usize, usize)> = None;
    while offset <= rest.len() {
        let slice = &rest[offset..];
        let (line, next_offset) = match slice.find('\n') {
            Some(rel) => (&slice[..rel], offset + rel + 1),
            None => (slice, rest.len()),
        };
        if line.trim_end_matches('\r').trim_end() == "---" {
            close_range = Some((offset, next_offset));
            break;
        }
        if next_offset == rest.len() && slice.find('\n').is_none() {
            break;
        }
        offset = next_offset;
    }
    let Some((header_end, body_start)) = close_range else {
        return (entry, trimmed_bom.trim().to_owned());
    };
    for line in rest[..header_end].lines() {
        let Some((key, value)) = line.trim().split_once(':') else {
            continue;
        };
        let value = decode_yaml_scalar(value);
        match key.trim() {
            "description" => entry.description = value,
            "type" => entry.kind = Kind::parse(&value),
            "updated" if !value.is_empty() => entry.updated = Some(value),
            _ => {}
        }
    }
    let body = rest.get(body_start..).unwrap_or("");
    (entry, body.trim().to_owned())
}

/// A folder of memories: the user's, or a project's with its root.
struct Folder {
    dir: PathBuf,
    root: Option<String>,
}

impl Folder {
    fn path(&self, name: &str) -> PathBuf {
        self.dir.join(format!("{name}.md"))
    }

    /// Every memory, by name. Reads only the frontmatter prefix (first 4 KiB)
    /// so listing/indexing stays fast even with many large memory files.
    async fn entries(&self) -> Vec<Entry> {
        use tokio::io::AsyncReadExt;
        const FRONTMATTER_READ_BYTES: usize = 4_096;
        let Ok(mut dir) = tokio::fs::read_dir(&self.dir).await else {
            return Vec::new();
        };
        let mut items = Vec::new();
        while let Ok(Some(item)) = dir.next_entry().await {
            let file = item.file_name();
            let Some(name) = file.to_str().and_then(|file| file.strip_suffix(".md")) else {
                continue;
            };
            if check_name(name).is_err() {
                continue;
            }
            let path = item.path();
            let Ok(mut fh) = tokio::fs::File::open(&path).await else {
                continue;
            };
            let meta = fh.metadata().await.ok();
            if meta.as_ref().is_some_and(|m| !m.is_file()) {
                continue;
            }
            let mut buf = vec![0u8; FRONTMATTER_READ_BYTES];
            let mut total = 0usize;
            let mut read_failed = false;
            while total < buf.len() {
                match fh.read(&mut buf[total..]).await {
                    Ok(0) => break,
                    Ok(n) => total += n,
                    Err(_) => {
                        read_failed = true;
                        break;
                    }
                }
            }
            if read_failed {
                continue;
            }
            let text = String::from_utf8_lossy(&buf[..total]);
            let (mut entry, _) = parse_file(name, &text);
            if entry.updated.is_none()
                && let Some(modified) = meta.and_then(|m| m.modified().ok())
            {
                entry.updated = format_utc_date(modified);
            }
            items.push(entry);
        }
        items.sort_by(|a, b| a.name.cmp(&b.name));
        items
    }

    async fn entries_with_body(&self) -> Vec<(Entry, String)> {
        let Ok(mut dir) = tokio::fs::read_dir(&self.dir).await else {
            return Vec::new();
        };
        let mut items = Vec::new();
        while let Ok(Some(item)) = dir.next_entry().await {
            let file = item.file_name();
            let Some(name) = file.to_str().and_then(|file| file.strip_suffix(".md")) else {
                continue;
            };
            if check_name(name).is_err() {
                continue;
            }
            let path = item.path();
            let Ok(text) = tokio::fs::read_to_string(&path).await else {
                continue;
            };
            let (mut entry, body) = parse_file(name, &text);
            if entry.updated.is_none()
                && let Ok(meta) = tokio::fs::metadata(&path).await
                && let Ok(modified) = meta.modified()
            {
                entry.updated = format_utc_date(modified);
            }
            items.push((entry, body));
        }
        items.sort_by(|a, b| a.0.name.cmp(&b.0.name));
        items
    }

    async fn read(&self, scope: Scope, name: &str) -> Result<String, String> {
        check_name(name)?;
        tokio::fs::read_to_string(self.path(name))
            .await
            .map_err(|_| format!("No {} memory named {name}.", scope.as_str()))
    }

    async fn write(&self, draft: &Draft) -> Result<(), String> {
        private_dir(&self.dir).await.map_err(failed)?;
        write_private(&self.path(&draft.name), &draft.file())
            .await
            .map_err(failed)?;
        self.reindex().await
    }

    async fn delete(&self, scope: Scope, name: &str) -> Result<(), String> {
        check_name(name)?;
        tokio::fs::remove_file(self.path(name))
            .await
            .map_err(|_| format!("No {} memory named {name}.", scope.as_str()))?;
        self.reindex().await
    }

    /// Writes `MEMORY.md` from the folder's memories, or removes it when
    /// there are none.
    async fn reindex(&self) -> Result<(), String> {
        let entries = self.entries().await;
        let path = self.dir.join(INDEX_FILE);
        if entries.is_empty() {
            return match tokio::fs::remove_file(&path).await {
                Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(failed(error)),
                _ => Ok(()),
            };
        }
        let lines: Vec<String> = entries.iter().map(Entry::line).collect();
        write_private(&path, &format!("# Memory\n\n{}\n", lines.join("\n")))
            .await
            .map_err(failed)
    }

    /// The index lines as a Session reads them, cut at `INDEX_LINES` lines or
    /// `INDEX_BYTES` bytes. When all entries fit, alphabetical order is kept for
    /// stable prompt caching; when truncated, most recently updated memories win.
    async fn index(&self) -> Option<String> {
        let mut entries = self.entries().await;
        if entries.is_empty() {
            return None;
        }
        let total_bytes: usize = entries.iter().map(|e| e.line().len() + 1).sum();
        if entries.len() > INDEX_LINES || total_bytes > INDEX_BYTES {
            // Prioritize high-leverage `feedback` (user corrections) and `project`
            // (architecture constraints) ahead of bulk `reference` memories when
            // truncating, keeping recency order within each bucket.
            let priority = |kind: Option<Kind>| match kind {
                Some(Kind::Feedback) => 0u8,
                Some(Kind::Project) => 1u8,
                Some(Kind::User) => 2u8,
                Some(Kind::Reference) => 3u8,
                None => 4u8,
            };
            entries.sort_by(|a, b| {
                priority(a.kind)
                    .cmp(&priority(b.kind))
                    .then_with(|| {
                        b.updated
                            .as_deref()
                            .unwrap_or("")
                            .cmp(a.updated.as_deref().unwrap_or(""))
                    })
                    .then_with(|| a.name.cmp(&b.name))
            });
        }
        let mut text = String::new();
        let mut shown = 0;
        for entry in &entries {
            let line = entry.line();
            if shown == INDEX_LINES || text.len() + line.len() + 1 > INDEX_BYTES {
                break;
            }
            if shown > 0 {
                text.push('\n');
            }
            text.push_str(&line);
            shown += 1;
        }
        if shown < entries.len() {
            text.push_str(&format!(
                "\n… {} more; use memory action \"search\" with a keyword to inspect them.",
                entries.len() - shown
            ));
        }
        Some(text)
    }
}

fn count_term_hits(haystack: &str, term: &str, cap: usize) -> usize {
    if term.is_empty() || cap == 0 {
        return 0;
    }
    if !(term.len() <= 3 && term.is_ascii()) {
        return haystack.matches(term).count().min(cap);
    }
    let bytes = haystack.as_bytes();
    let tlen = term.len();
    let mut hits = 0usize;
    let mut start = 0usize;
    while let Some(rel) = haystack[start..].find(term) {
        let pos = start + rel;
        let end = pos + tlen;
        let left_ok = pos == 0 || !bytes[pos - 1].is_ascii_alphanumeric();
        let right_ok = end == bytes.len() || !bytes[end].is_ascii_alphanumeric();
        if left_ok && right_ok {
            hits += 1;
            if hits >= cap {
                break;
            }
        }
        start = pos + 1;
    }
    hits
}

fn failed(error: impl std::fmt::Display) -> String {
    format!("The memory folder cannot be written: {error}.")
}

async fn private_dir(dir: &Path) -> std::io::Result<()> {
    let mut builder = tokio::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    builder.mode(0o700);
    builder.create(dir).await
}

/// Replaces `path` with `text` in one step, readable only by this user.
async fn write_private(path: &Path, text: &str) -> std::io::Result<()> {
    let temporary = path.with_extension(format!("tmp-{}", uuid::Uuid::new_v4()));
    let mut options = tokio::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    options.mode(0o600);
    let written = async {
        let mut file = options.open(&temporary).await?;
        file.write_all(text.as_bytes()).await?;
        file.flush().await?;
        drop(file);
        tokio::fs::rename(&temporary, path).await
    }
    .await;
    if written.is_err() {
        let _ = tokio::fs::remove_file(&temporary).await;
    }
    written
}

/// The main worktree of the Git repository that holds `dir`.
async fn git_main(dir: &Path) -> Option<PathBuf> {
    let output = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args([
            "rev-parse",
            "--path-format=absolute",
            "--show-toplevel",
            "--git-common-dir",
        ])
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env_remove("GIT_DIR")
        .env_remove("GIT_COMMON_DIR")
        .env_remove("GIT_WORK_TREE")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .output();
    let output = tokio::time::timeout(GIT_TIMEOUT, output).await.ok()?.ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8(output.stdout).ok()?;
    let mut lines = text.lines();
    let top = PathBuf::from(lines.next()?);
    let common = Path::new(lines.next()?);
    Some(match common.file_name() {
        Some(name) if name == ".git" => common.parent().map_or(top, Path::to_path_buf),
        _ => top,
    })
}

/// A project folder's name: the project directory's name and a hash of its
/// path, so two projects of the same name keep apart.
fn project_key(root: &str) -> String {
    let name: String = Path::new(root)
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default()
        .chars()
        .map(|c| if c.is_alphanumeric() { c } else { '-' })
        .take(40)
        .collect();
    let hash: String = Sha256::digest(root.as_bytes())[..6]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    match name.trim_matches('-') {
        "" => hash,
        name => format!("{name}-{hash}"),
    }
}

/// `<product home>/memory`. Writes run one at a time, so each `MEMORY.md`
/// matches its folder.
struct Store {
    root: PathBuf,
    scratch: PathBuf,
    writing: AsyncMutex<()>,
    events: Ctx,
}

impl Store {
    fn notify_changed(&self, dir: Option<PathBuf>) {
        if let Err(error) = self.events.emit(MemoryChanged { dir }) {
            tracing::warn!(%error, "Memory change notification was not emitted");
        }
    }
    fn user(&self) -> Folder {
        Folder {
            dir: self.root.join("user"),
            root: None,
        }
    }

    /// The folder of the project that holds `cwd`: the main worktree of its
    /// Git repository, else the directory itself. A Session without a folder
    /// has none.
    async fn project(&self, cwd: &str) -> Option<Folder> {
        let dir = Path::new(cwd);
        if !dir.is_absolute() {
            return None;
        }
        let root = match git_main(dir).await {
            Some(root) => tokio::fs::canonicalize(&root).await.unwrap_or(root),
            None => tokio::fs::canonicalize(dir)
                .await
                .unwrap_or_else(|_| dir.to_path_buf()),
        };
        if root.starts_with(&self.scratch) {
            return None;
        }
        let root = root.to_string_lossy().into_owned();
        Some(Folder {
            dir: self.root.join("projects").join(project_key(&root)),
            root: Some(root),
        })
    }

    async fn folder(&self, scope: Scope, cwd: Option<&str>) -> Result<Folder, String> {
        match scope {
            Scope::User => Ok(self.user()),
            Scope::Project => match cwd {
                Some(cwd) => self
                    .project(cwd)
                    .await
                    .ok_or_else(|| "This folder has no project memory.".to_owned()),
                None => Err("Project memory needs cwd.".into()),
            },
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ListRequest {
    #[serde(default)]
    cwd: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct NameRequest {
    scope: Scope,
    #[serde(default)]
    cwd: Option<String>,
    name: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct WriteRequest {
    scope: Scope,
    #[serde(default)]
    cwd: Option<String>,
    name: String,
    description: String,
    #[serde(rename = "type")]
    kind: Kind,
    content: String,
}

#[derive(Serialize)]
struct ListReply {
    user: Vec<Entry>,
    #[serde(skip_serializing_if = "Option::is_none")]
    project: Option<ProjectReply>,
}

#[derive(Serialize)]
struct ProjectReply {
    root: String,
    entries: Vec<Entry>,
}

async fn manage(store: &Store, method: &str, value: Value) -> Result<Value, RpcError> {
    match method {
        "memory.list" => {
            let request: ListRequest = params(value)?;
            let project = match request.cwd.as_deref() {
                Some(cwd) => store.project(cwd).await,
                None => None,
            };
            let project = match project {
                Some(folder) => Some(ProjectReply {
                    entries: folder.entries().await,
                    root: folder.root.unwrap_or_default(),
                }),
                None => None,
            };
            reply(ListReply {
                user: store.user().entries().await,
                project,
            })
        }
        "memory.read" => {
            let request: NameRequest = params(value)?;
            let folder = store
                .folder(request.scope, request.cwd.as_deref())
                .await
                .map_err(RpcError::invalid)?;
            let text = folder
                .read(request.scope, &request.name)
                .await
                .map_err(RpcError::invalid)?;
            let (entry, content) = parse_file(&request.name, &text);
            reply(Memory { entry, content })
        }
        "memory.write" => {
            let request: WriteRequest = params(value)?;
            let draft = Draft::new(
                &request.name,
                &request.description,
                request.kind,
                &request.content,
            )
            .map_err(RpcError::invalid)?
            .masked();
            let folder = store
                .folder(request.scope, request.cwd.as_deref())
                .await
                .map_err(RpcError::invalid)?;
            let _writing = store.writing.lock().await;
            folder.write(&draft).await.map_err(RpcError::invalid)?;
            store.notify_changed((request.scope == Scope::Project).then(|| folder.dir.clone()));
            reply(Memory {
                entry: Entry {
                    name: draft.name,
                    description: draft.description,
                    kind: Some(draft.kind),
                    updated: Some(draft.updated),
                },
                content: draft.content,
            })
        }
        "memory.delete" => {
            let request: NameRequest = params(value)?;
            let folder = store
                .folder(request.scope, request.cwd.as_deref())
                .await
                .map_err(RpcError::invalid)?;
            let _writing = store.writing.lock().await;
            folder
                .delete(request.scope, &request.name)
                .await
                .map_err(RpcError::invalid)?;
            store.notify_changed((request.scope == Scope::Project).then(|| folder.dir.clone()));
            reply(Empty {})
        }
        "memory.clear" => {
            let _: Empty = params(value)?;
            let _writing = store.writing.lock().await;
            match tokio::fs::remove_dir_all(&store.root).await {
                Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                    Err(RpcError::invalid(failed(error)))
                }
                _ => {
                    store.notify_changed(None);
                    reply(Empty {})
                }
            }
        }
        _ => unreachable!("registered memory management method"),
    }
}

/// The `memory` process row: the Settings source, the `memory.*` methods
/// and the Session part, over `<product home>/memory`.
pub struct MemoryPlugin {
    settings: Key<SettingsService>,
    methods: Key<ManagementMethods>,
    parts: Key<PartRegistry>,
    home: PathBuf,
}

impl MemoryPlugin {
    pub fn new(names: &Names<'_>, home: PathBuf) -> rutis::Result<Self> {
        Ok(Self {
            settings: names.key()?,
            methods: names.key()?,
            parts: names.key()?,
            home,
        })
    }
}

impl DynPlugin for MemoryPlugin {
    fn name(&self) -> &str {
        "memory"
    }

    fn injects(&self) -> Vec<TypeKey> {
        vec![
            self.settings.erase(),
            self.methods.erase(),
            self.parts.erase(),
        ]
    }

    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        Box::pin(async move {
            let settings = ctx.require_at(&self.settings)?;
            let methods = ctx.require_at(&self.methods)?;
            let parts = ctx.require_at(&self.parts)?;
            let home = tokio::fs::canonicalize(&self.home)
                .await
                .unwrap_or_else(|_| self.home.clone());
            let store = Arc::new(Store {
                root: home.join("memory"),
                scratch: home.join("scratch"),
                writing: AsyncMutex::new(()),
                events: ctx.clone(),
            });
            settings.register_declared(ctx, source_declaration())?;
            let managed = store.clone();
            methods.register(
                ctx,
                "memory",
                vec![
                    MethodDecl::new("memory.list", false, Interruption::Report),
                    MethodDecl::new("memory.read", false, Interruption::Report),
                    MethodDecl::new("memory.write", true, Interruption::Report),
                    MethodDecl::new("memory.delete", true, Interruption::Report),
                    MethodDecl::new("memory.clear", true, Interruption::Report),
                ],
                Arc::new(move |method, value, _, _| {
                    let store = managed.clone();
                    Box::pin(async move { manage(&store, &method, value).await })
                }),
            )?;
            let session_store = store.clone();
            PartRegistry::register(&parts, ctx, PartScope::Session, "Memory", move |mount| {
                Ok(Some(Box::new(MemorySessionPlugin::new(
                    mount.names,
                    session_store.clone(),
                )?)))
            })?;
            let branch_store = store.clone();
            PartRegistry::register(
                &parts,
                ctx,
                PartScope::Branch,
                "MemoryBranch",
                move |mount| {
                    if !mount.names.registered::<dyn ConfigureControl>() {
                        return Ok(None);
                    }
                    Ok(Some(Box::new(MemoryBranchPlugin::new(
                        mount.names,
                        branch_store.clone(),
                    )?)))
                },
            )?;
            Ok(Effect::Done)
        })
    }
}

/// A Session's memory: the user's folder and its project's, and whether it
/// is a member, which only reads.
struct SessionMemory {
    store: Arc<Store>,
    settings: Arc<SettingsService>,
    cwd: String,
    project: OnceCell<Option<Folder>>,
    member: bool,
}

impl SessionMemory {
    async fn project(&self) -> Option<&Folder> {
        self.project
            .get_or_init(|| self.store.project(&self.cwd))
            .await
            .as_ref()
    }

    async fn run(&self, call: ToolCall, cancel: CancellationToken) -> Result<String, String> {
        let input = parse_input(&call.input)?;
        if !enabled(&self.settings, &cancel).await {
            return Err("Memory is turned off in Settings.".into());
        }
        if self.member && matches!(input.action, Action::Write | Action::Delete) {
            return Err(MEMBER_REFUSED.into());
        }
        let user = self.store.user();
        if input.action == Action::List {
            return Ok(self.list(&user, input.scope).await);
        }
        if input.action == Action::Search {
            let query = input
                .query
                .as_deref()
                .map(str::trim)
                .filter(|q| !q.is_empty())
                .ok_or("search needs a non-empty query.")?;
            return Ok(self.search(&user, input.scope, query).await);
        }
        let scope = input
            .scope
            .ok_or("This action needs scope: \"user\" or \"project\".")?;
        let name = input.name.as_deref().ok_or("This action needs name.")?;
        let folder = match scope {
            Scope::User => &user,
            Scope::Project => self.project().await.ok_or(NO_PROJECT)?,
        };
        match input.action {
            Action::List | Action::Search => unreachable!("handled above"),
            Action::Read => folder.read(scope, name).await,
            Action::Write => {
                let (Some(description), Some(kind), Some(content)) =
                    (input.description, input.kind, input.content)
                else {
                    return Err("write needs description, type and content.".into());
                };
                let draft = Draft::new(name, &description, kind, &content)?;
                let saved = draft.masked();
                let masked =
                    saved.description != draft.description || saved.content != draft.content;
                let _writing = self.store.writing.lock().await;
                folder.write(&saved).await?;
                self.store
                    .notify_changed((scope == Scope::Project).then(|| folder.dir.clone()));
                Ok(format!(
                    "Saved {} memory {name}.{}",
                    scope.as_str(),
                    if masked {
                        " Secrets in it were masked."
                    } else {
                        ""
                    }
                ))
            }
            Action::Delete => {
                let _writing = self.store.writing.lock().await;
                folder.delete(scope, name).await?;
                self.store
                    .notify_changed((scope == Scope::Project).then(|| folder.dir.clone()));
                Ok(format!("Deleted {} memory {name}.", scope.as_str()))
            }
        }
    }

    async fn search(&self, user: &Folder, scope: Option<Scope>, query: &str) -> String {
        let terms = memory_query_terms(query);
        if terms.is_empty() {
            return format!("No memories matched \"{query}\".");
        }
        let mut docs: Vec<(Scope, Entry, String)> = Vec::new();
        if scope != Some(Scope::Project) {
            for (entry, body) in user.entries_with_body().await {
                docs.push((Scope::User, entry, body));
            }
        }
        if scope != Some(Scope::User)
            && let Some(project) = self.project().await
        {
            for (entry, body) in project.entries_with_body().await {
                docs.push((Scope::Project, entry, body));
            }
        }
        if docs.is_empty() {
            return format!("No memories matched \"{query}\".");
        }
        let doc_count = docs.len();
        let mut doc_freqs = vec![0usize; terms.len()];
        let lowered_docs: Vec<(String, String, String)> = docs
            .iter()
            .map(|(_, entry, body)| {
                let name = entry.name.to_lowercase();
                let desc = entry.description.to_lowercase();
                let content = body.to_lowercase();
                for (i, term) in terms.iter().enumerate() {
                    if count_term_hits(&name, term, 1) > 0
                        || count_term_hits(&desc, term, 1) > 0
                        || count_term_hits(&content, term, 1) > 0
                    {
                        doc_freqs[i] += 1;
                    }
                }
                (name, desc, content)
            })
            .collect();
        let today_days = format_utc_date(std::time::SystemTime::now())
            .as_deref()
            .and_then(parse_ymd_days);
        let mut scored: Vec<(usize, usize)> = Vec::new();
        for (idx, (name, desc, content)) in lowered_docs.iter().enumerate() {
            let mut score = 0usize;
            let mut matched_terms = 0usize;
            for (i, term) in terms.iter().enumerate() {
                let df = doc_freqs[i].max(1);
                let idf = 10 + (doc_count * 10) / (df + 1);
                let name_hits = count_term_hits(name, term, 3);
                let desc_hits = count_term_hits(desc, term, 3);
                let body_hits = count_term_hits(content, term, 5);
                let term_score = (name_hits * 8 + desc_hits * 4 + body_hits) * idf;
                if term_score > 0 {
                    matched_terms += 1;
                    score += term_score;
                }
            }
            if score > 0 {
                if terms.len() > 1 && matched_terms > 0 {
                    score = (score * (100 + (40 * matched_terms) / terms.len())) / 100;
                }
                let (entry_scope, entry, _) = &docs[idx];
                // Boost current project memories, user feedback corrections,
                // project constraints, and recently updated facts.
                if *entry_scope == Scope::Project {
                    score = (score * 130) / 100;
                }
                match entry.kind {
                    Some(Kind::Feedback) => score = (score * 125) / 100,
                    Some(Kind::Project) => score = (score * 115) / 100,
                    _ => {}
                }
                if let (Some(today), Some(entry_days)) = (
                    today_days,
                    entry.updated.as_deref().and_then(parse_ymd_days),
                ) {
                    let age = today.saturating_sub(entry_days);
                    if age <= 7 {
                        score = (score * 120) / 100;
                    } else if age <= 30 {
                        score = (score * 110) / 100;
                    }
                }
                scored.push((score, idx));
            }
        }
        if scored.is_empty() {
            return format!("No memories matched \"{query}\".");
        }
        scored.sort_by(|a, b| {
            b.0.cmp(&a.0).then_with(|| {
                docs[b.1]
                    .1
                    .updated
                    .as_deref()
                    .unwrap_or("")
                    .cmp(docs[a.1].1.updated.as_deref().unwrap_or(""))
            })
        });
        let mut lines = Vec::new();
        for (rank, (_, idx)) in scored.into_iter().take(10).enumerate() {
            let (entry_scope, entry, body) = &docs[idx];
            let mut meta = vec![entry_scope.as_str().to_owned()];
            if let Some(kind) = entry.kind {
                meta.push(kind.as_str().to_owned());
            }
            if let Some(date) = &entry.updated {
                meta.push(date.clone());
            }
            let excerpt_limit = if rank < 3 { 480 } else { 160 };
            let trimmed_body = body.trim();
            let excerpt: String = if rank < 3 && trimmed_body.chars().count() <= excerpt_limit {
                trimmed_body.replace('\n', " / ")
            } else {
                let matched_idx = body.lines().position(|line| {
                    let lower = line.to_lowercase();
                    terms
                        .iter()
                        .any(|term| count_term_hits(&lower, term, 1) > 0)
                });
                match matched_idx {
                    Some(hit) if rank < 3 => body
                        .lines()
                        .skip(hit.saturating_sub(1))
                        .take(5)
                        .map(str::trim)
                        .filter(|l| !l.is_empty())
                        .collect::<Vec<_>>()
                        .join(" / ")
                        .chars()
                        .take(excerpt_limit)
                        .collect(),
                    Some(hit) => body
                        .lines()
                        .nth(hit)
                        .unwrap_or("")
                        .trim()
                        .chars()
                        .take(excerpt_limit)
                        .collect(),
                    None => body
                        .lines()
                        .find(|line| !line.trim().is_empty())
                        .unwrap_or("")
                        .trim()
                        .chars()
                        .take(excerpt_limit)
                        .collect(),
                }
            };
            let mut line = format!(
                "- {} [{}] — {}",
                entry.name,
                meta.join(", "),
                entry.description
            );
            if !excerpt.is_empty() {
                line.push_str(&format!("\n  > {excerpt}"));
            }
            lines.push(line);
        }
        format!("Matching memories for \"{query}\":\n{}", lines.join("\n"))
    }

    async fn list(&self, user: &Folder, scope: Option<Scope>) -> String {
        let mut sections = Vec::new();
        if scope != Some(Scope::Project) {
            sections.push(format!(
                "User memory:\n{}",
                user.index().await.unwrap_or_else(|| "(none)".into())
            ));
        }
        if scope != Some(Scope::User) {
            sections.push(match self.project().await {
                Some(project) => format!(
                    "Project memory ({}):\n{}",
                    project.root.as_deref().unwrap_or_default(),
                    project.index().await.unwrap_or_else(|| "(none)".into())
                ),
                None => NO_PROJECT.into(),
            });
        }
        sections.join("\n\n")
    }

    /// Both indexes as one state block, or none when nothing is saved.
    async fn index(&self) -> Option<String> {
        let mut sections = Vec::new();
        if let Some(index) = self.store.user().index().await {
            sections.push(format!("User memory:\n{index}"));
        }
        if let Some(project) = self.project().await
            && let Some(index) = project.index().await
        {
            sections.push(format!(
                "Project memory ({}):\n{index}",
                project.root.as_deref().unwrap_or_default()
            ));
        }
        (!sections.is_empty()).then(|| context_block::text(&sections.join("\n\n")))
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Action {
    List,
    Search,
    Read,
    Write,
    Delete,
}

#[derive(Deserialize)]
struct Input {
    action: Action,
    scope: Option<Scope>,
    name: Option<String>,
    query: Option<String>,
    description: Option<String>,
    #[serde(rename = "type")]
    kind: Option<Kind>,
    content: Option<String>,
}

fn is_memory_stopword(word: &str) -> bool {
    matches!(
        word,
        "a" | "an" | "the" | "and" | "or" | "of" | "to" | "in" | "on" | "for" | "with" | "by"
            | "is" | "are" | "was" | "were" | "be" | "this" | "that" | "from" | "as" | "at"
    )
}

fn memory_query_terms(query: &str) -> Vec<String> {
    let chars: Vec<char> = query.chars().collect();
    let mut terms = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let mut push = |term: String| {
        if !term.is_empty() && !is_memory_stopword(&term) && seen.insert(term.clone()) {
            terms.push(term);
        }
    };
    let is_cjk = |ch: char| {
        matches!(
            ch as u32,
            0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xF900..=0xFAFF | 0x20000..=0x2EBEF
        )
    };
    let mut i = 0;
    while i < chars.len() {
        let ch = chars[i];
        if ch.is_ascii_alphanumeric() {
            let start = i;
            while i < chars.len() && chars[i].is_ascii_alphanumeric() {
                i += 1;
            }
            let raw = &chars[start..i];
            let full: String = raw.iter().collect::<String>().to_lowercase();
            push(full);
            // Split camelCase / PascalCase identifiers so `cachePrefix` matches `cache_prefix`.
            let mut seg_start = 0;
            for idx in 1..raw.len() {
                let prev = raw[idx - 1];
                let curr = raw[idx];
                let boundary = (prev.is_ascii_lowercase() && curr.is_ascii_uppercase())
                    || (prev.is_ascii_uppercase()
                        && curr.is_ascii_uppercase()
                        && raw
                            .get(idx + 1)
                            .is_some_and(|next| next.is_ascii_lowercase()))
                    || (prev.is_ascii_alphabetic() && curr.is_ascii_digit())
                    || (prev.is_ascii_digit() && curr.is_ascii_alphabetic());
                if boundary {
                    let part: String = raw[seg_start..idx].iter().collect::<String>().to_lowercase();
                    if part.len() >= 2 {
                        push(part);
                    }
                    seg_start = idx;
                }
            }
            if seg_start > 0 {
                let part: String = raw[seg_start..].iter().collect::<String>().to_lowercase();
                if part.len() >= 2 {
                    push(part);
                }
            }
        } else if is_cjk(ch) {
            let start = i;
            while i < chars.len() && is_cjk(chars[i]) {
                i += 1;
            }
            let seg = &chars[start..i];
            push(seg.iter().collect());
            if seg.len() >= 2 {
                for pair in seg.windows(2) {
                    push(pair.iter().collect());
                }
            }
        } else if ch.is_alphanumeric() {
            let start = i;
            while i < chars.len()
                && chars[i].is_alphanumeric()
                && !chars[i].is_ascii_alphanumeric()
                && !is_cjk(chars[i])
            {
                i += 1;
            }
            push(chars[start..i].iter().collect::<String>().to_lowercase());
        } else {
            i += 1;
        }
    }
    terms
}

fn parse_input(input: &JsonObject) -> Result<Input, String> {
    serde_json::from_value(Value::Object(input.clone()))
        .map_err(|error| format!("Invalid arguments: {error}."))
}

/// The guide in the system prompt and the indexes as state, while memory is
/// on.
struct Prompts(Arc<SessionMemory>);

impl LoadPrompt for Prompts {
    fn load(
        &self,
        target: PromptSourceTarget,
        cancel: CancellationToken,
    ) -> HostFuture<'_, Option<PromptEntry>> {
        Box::pin(async move {
            if cancel.is_cancelled() {
                return Err(HostError::Cancelled("prompt source load cancelled".into()));
            }
            if !enabled(&self.0.settings, &cancel).await {
                return Ok(None);
            }
            let (body, delivery, order) = if target.source == INSTRUCTIONS {
                let guide = if self.0.member { MEMBER_GUIDE } else { GUIDE };
                (guide.to_owned(), PromptDelivery::System, 40)
            } else {
                let Some(index) = self.0.index().await else {
                    return Ok(None);
                };
                (index, PromptDelivery::State, 310)
            };
            Ok(Some(PromptEntry {
                source: target.source,
                version: version(&body),
                body,
                scope: target.scope,
                delivery,
                order,
            }))
        })
    }
}

fn version(text: &str) -> String {
    format!("sha256:{:x}", Sha256::digest(text.as_bytes()))
}

struct MemorySessionPlugin {
    session: InstanceId,
    settings: Key<SettingsService>,
    tools: Key<ToolRegistry>,
    prompts: Key<PromptRegistry>,
    config: Key<SessionConfig>,
    store: Arc<Store>,
}

impl MemorySessionPlugin {
    fn new(names: &Names<'_>, store: Arc<Store>) -> rutis::Result<Self> {
        Ok(Self {
            session: names.instance(SESSION_GROUP)?,
            settings: names.key()?,
            tools: names.key()?,
            prompts: names.key()?,
            config: names.key()?,
            store,
        })
    }
}

impl DynPlugin for MemorySessionPlugin {
    fn name(&self) -> &str {
        "Memory"
    }

    fn injects(&self) -> Vec<TypeKey> {
        vec![
            self.settings.erase(),
            self.tools.erase(),
            self.prompts.erase(),
            self.config.erase(),
        ]
    }

    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        Box::pin(async move {
            let settings = ctx.require_at(&self.settings)?;
            let tools = ctx.require_at(&self.tools)?;
            let prompts = ctx.require_at(&self.prompts)?;
            let config = ctx.require_at(&self.config)?;
            let memory = Arc::new(SessionMemory {
                store: self.store.clone(),
                settings: settings.clone(),
                cwd: config.cwd.clone(),
                project: OnceCell::new(),
                member: config.collaboration_role == CollaborationRole::Member,
            });
            let loader: Arc<dyn LoadPrompt> = Arc::new(Prompts(memory.clone()));
            prompts.register(ctx, INSTRUCTIONS, loader.clone())?;
            prompts.register(ctx, INDEX, loader)?;
            let offer = Arc::new(Offer {
                memory,
                sets: Mutex::default(),
            });
            offer.update(&settings, &ctx.cancellation_token()).await;
            tools.register_source(ctx, SOURCE, offer.clone())?;
            let changed = {
                let (owner, session) = (ctx.clone(), self.session);
                ctx.listen::<SettingsChanged>()
                    .name(settings_changes(SOURCE))
                    .on(move |_, _| {
                        let (offer, settings, owner) =
                            (offer.clone(), settings.clone(), owner.clone());
                        async move {
                            if offer.update(&settings, &owner.cancellation_token()).await {
                                owner.emit(ToolProviderChanged {
                                    name: tool_provider_changes(session),
                                })?;
                            }
                            Ok(None)
                        }
                    })?
            };
            ctx.effect(move || async move {
                drop(changed);
                Ok(())
            })?;
            Ok(Effect::Done)
        })
    }
}

/// The Session's `memory` tool source: the tool while memory is on.
struct Offer {
    memory: Arc<SessionMemory>,
    sets: Mutex<Vec<Arc<ToolSourceSet>>>,
}

impl Offer {
    /// Offers the tool as the source says now; whether that changed the offer.
    async fn update(&self, settings: &SettingsService, cancel: &CancellationToken) -> bool {
        let on = enabled(settings, cancel).await;
        let mut sets = self.sets.lock().unwrap();
        if on == !sets.is_empty() {
            return false;
        }
        let member = self.memory.member;
        *sets = if on {
            vec![Arc::new(ToolSourceSet {
                key: SOURCE.into(),
                version: uuid::Uuid::new_v4().to_string(),
                tools: vec![Arc::new(ToolContribution {
                    definition: ToolDefinition {
                        name: TOOL.into(),
                        description: if member {
                            MEMBER_DESCRIPTION
                        } else {
                            DESCRIPTION
                        }
                        .into(),
                        input_schema: serde_json::from_value(input_schema(member))
                            .expect("valid tool schema"),
                        source: ToolSource::Extension,
                        risk: Some("session".into()),
                        file_changes: None,
                        metadata: None,
                    },
                    handler: Arc::new(MemoryTool(self.memory.clone())),
                })],
            })]
        } else {
            Vec::new()
        };
        true
    }
}

impl ToolProvider for Offer {
    fn sets(&self) -> Vec<Arc<ToolSourceSet>> {
        self.sets.lock().unwrap().clone()
    }
}

struct MemoryTool(Arc<SessionMemory>);

impl ToolHandler for MemoryTool {
    fn is_read_only_call(&self, call: &ToolCall) -> bool {
        matches!(
            call.input.get("action").and_then(Value::as_str),
            Some("list" | "search" | "read")
        )
    }
    fn execute(
        &self,
        call: ToolCall,
        _: ToolExecutionContext,
        cancel: CancellationToken,
    ) -> HostFuture<'_, ToolResult> {
        let memory = self.0.clone();
        Box::pin(async move {
            Ok(match memory.run(call, cancel).await {
                Ok(text) => ToolResult::text(text),
                Err(error) => ToolResult::error(error),
            })
        })
    }
}

fn parse_ymd_days(ymd: &str) -> Option<u64> {
    let mut parts = ymd.trim().split('-');
    let y: i64 = parts.next()?.parse().ok()?;
    let m: u32 = parts.next()?.parse().ok()?;
    let d: u32 = parts.next()?.parse().ok()?;
    if parts.next().is_some() || !(1970..=9999).contains(&y) || !(1..=12).contains(&m) {
        return None;
    }
    let is_leap = (y % 4 == 0 && y % 100 != 0) || (y % 400 == 0);
    let max_day = match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if is_leap => 29,
        2 => 28,
        _ => return None,
    };
    if d == 0 || d > max_day {
        return None;
    }
    // Howard Hinnant's civil-to-days algorithm (days since 1970-01-01).
    let y_adj = y - i64::from(m <= 2);
    let era = y_adj.div_euclid(400);
    let yoe = y_adj.rem_euclid(400) as u64;
    let m_u64 = u64::from(m);
    let doy = (153 * (if m_u64 > 2 { m_u64 - 3 } else { m_u64 + 9 }) + 2) / 5 + u64::from(d) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + (doe as i64) - 719_468;
    u64::try_from(days).ok()
}

/// Branch part that refreshes `lacus/memory/index` whenever memories or memory
/// settings change mid-session, keeping `<lacus-state source="lacus/memory/index">`
/// live without requiring a session restart.
struct MemoryBranchPlugin {
    phase: Key<BranchLifecycle>,
    configure: Key<dyn ConfigureControl>,
    config: Key<SessionConfig>,
    store: Arc<Store>,
}

impl MemoryBranchPlugin {
    fn new(names: &Names<'_>, store: Arc<Store>) -> rutis::Result<Self> {
        Ok(Self {
            phase: names.key()?,
            configure: names.key()?,
            config: names.key()?,
            store,
        })
    }
}

impl DynPlugin for MemoryBranchPlugin {
    fn name(&self) -> &str {
        "MemoryBranch"
    }

    fn injects(&self) -> Vec<TypeKey> {
        vec![self.phase.erase(), self.configure.erase(), self.config.erase()]
    }

    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        Box::pin(async move {
            let phase = ctx.require_at(&self.phase)?;
            let configure = ctx.require_at(&self.configure)?;
            let cwd = ctx.get_at(&self.config).map(|cfg| cfg.cwd.clone());
            let own_project_dir = match cwd.as_deref() {
                Some(dir) => self.store.project(dir).await.map(|folder| folder.dir),
                None => None,
            };
            let lifecycle = ctx.cancellation_token();
            let (wake, mut changed) = watch::channel(());
            let refresh_instructions = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let wake_mem = wake.clone();
            let sub_mem = ctx
                .listen::<MemoryChanged>()
                .name(MEMORY_CHANGES)
                .on(move |event, _| {
                    let relevant = match &event.dir {
                        None => true,
                        Some(changed_dir) => own_project_dir.as_ref() == Some(changed_dir),
                    };
                    if relevant {
                        wake_mem.send_replace(());
                    }
                    async { Ok(None) }
                })?;
            let refresh_on_settings = refresh_instructions.clone();
            let sub_settings = ctx
                .listen::<SettingsChanged>()
                .name(settings_changes(SOURCE))
                .on(move |_, _| {
                    refresh_on_settings.store(true, std::sync::atomic::Ordering::SeqCst);
                    wake.send_replace(());
                    async { Ok(None) }
                })?;
            changed.mark_unchanged();
            let tasks = TaskTracker::new();
            tasks.spawn(async move {
                tokio::select! {
                    _ = lifecycle.cancelled() => return,
                    active = phase.activated() => if !active { return },
                }
                loop {
                    tokio::select! {
                        _ = lifecycle.cancelled() => return,
                        _ = phase.closing() => return,
                        result = changed.changed() => if result.is_err() { return },
                    }
                    let include_instructions =
                        refresh_instructions.swap(false, std::sync::atomic::Ordering::SeqCst);
                    let sources = if include_instructions {
                        targets([INSTRUCTIONS, INDEX])
                    } else {
                        targets([INDEX])
                    };
                    let update = ConfigureUpdate {
                        sources,
                        model: None,
                    };
                    tokio::select! {
                        _ = lifecycle.cancelled() => return,
                        result = configure.clone().configure(update) => if let Err(error) = result {
                            tracing::warn!(%error, "Memory index refresh was not adopted");
                        },
                    }
                }
            });
            ctx.effect(move || async move {
                drop(sub_mem);
                drop(sub_settings);
                tasks.close();
                tasks.wait().await;
                Ok(())
            })?;
            Ok(Effect::Done)
        })
    }
}
