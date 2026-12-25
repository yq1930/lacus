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
    prompt_registry::PromptRegistry,
    tool_registry::{
        ToolContribution, ToolHandler, ToolProvider, ToolProviderChanged, ToolRegistry,
        ToolSourceSet, tool_provider_changes,
    },
};
use lacus_agent_runtime::{
    CollaborationRole, Names, PartRegistry, PartScope, PromptSourceTarget, SESSION_GROUP,
    SessionConfig,
};
use lacus_agent_types::{
    JsonObject, PromptDelivery, PromptEntry, ToolCall, ToolDefinition, ToolResult, ToolSource,
};
use rutis::Ctx;
use rutis::host::{BoxFuture, CtxHost, DynPlugin, Effect, InstanceId, Key, TypeKey};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    path::{Path, PathBuf},
    process::Stdio,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    io::AsyncWriteExt,
    process::Command,
    sync::{Mutex as AsyncMutex, OnceCell},
};
use tokio_util::sync::CancellationToken;

const SOURCE: &str = "memory";
const TOOL: &str = "memory";
const INSTRUCTIONS: &str = "lacus/memory/instructions";
const INDEX: &str = "lacus/memory/index";
const INDEX_FILE: &str = "MEMORY.md";
const INDEX_LINES: usize = 200;
const INDEX_BYTES: usize = 25_000;
const NAME_LIMIT: usize = 64;
const DESCRIPTION_LIMIT: usize = 200;
const CONTENT_LIMIT: usize = 20_000;
const GIT_TIMEOUT: Duration = Duration::from_secs(5);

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

const DESCRIPTION: &str = "List, read, write or delete memories: facts that last across sessions on this computer. A memory holds one fact, with a name, a one-line description and a type. Writing an existing name replaces that memory. Keys, tokens and passwords in a memory are masked before it is saved.";

const MEMBER_DESCRIPTION: &str = "List or read memories: facts that earlier sessions on this computer saved. Only your leader writes or deletes memories.";

const MEMBER_REFUSED: &str =
    "Only your leader writes or deletes memories; tell it what is worth remembering.";

const NO_PROJECT: &str =
    "This session has no project folder, so it has no project memory; use scope \"user\".";

fn input_schema(member: bool) -> Value {
    let actions: &[&str] = if member {
        &["list", "read"]
    } else {
        &["list", "read", "write", "delete"]
    };
    let mut properties = json!({
        "action": { "type": "string", "enum": actions },
        "scope": {
            "type": "string",
            "enum": ["user", "project"],
            "description": "user: applies in every project. project: applies in this session's project. list shows both when omitted."
        },
        "name": {
            "type": "string",
            "description": "Lowercase words joined by hyphens, such as prefers-pnpm."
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

/// A memory as its folder lists it. A file without front matter lists with
/// an empty description and no type.
#[derive(Serialize)]
struct Entry {
    name: String,
    description: String,
    #[serde(rename = "type", skip_serializing_if = "Option::is_none")]
    kind: Option<Kind>,
}

impl Entry {
    fn line(&self) -> String {
        let kind = self
            .kind
            .map(|kind| format!(" [{}]", kind.as_str()))
            .unwrap_or_default();
        format!("- [{0}]({0}.md){kind} — {1}", self.name, self.description)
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
            content: content.to_owned(),
        })
    }

    fn masked(&self) -> Self {
        Self {
            name: self.name.clone(),
            description: mask_secrets(&self.description),
            kind: self.kind,
            content: mask_secrets(&self.content),
        }
    }

    fn file(&self) -> String {
        format!(
            "---\nname: {}\ndescription: {}\ntype: {}\n---\n\n{}\n",
            self.name,
            self.description,
            self.kind.as_str(),
            self.content
        )
    }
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
    };
    let Some(rest) = text
        .strip_prefix("---\n")
        .or_else(|| text.strip_prefix("---\r\n"))
    else {
        return (entry, text.trim().to_owned());
    };
    let Some(end) = rest.find("\n---") else {
        return (entry, text.trim().to_owned());
    };
    for line in rest[..end].lines() {
        let Some((key, value)) = line.trim().split_once(':') else {
            continue;
        };
        let value = value.trim().trim_matches(['"', '\'']);
        match key.trim() {
            "description" => entry.description = value.to_owned(),
            "type" => entry.kind = Kind::parse(value),
            _ => {}
        }
    }
    let body = rest[end + 4..]
        .split_once('\n')
        .map_or("", |(_, body)| body);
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

    /// Every memory, by name. Files whose name is not a memory name are left
    /// out.
    async fn entries(&self) -> Vec<Entry> {
        let Ok(mut dir) = tokio::fs::read_dir(&self.dir).await else {
            return Vec::new();
        };
        let mut entries = Vec::new();
        while let Ok(Some(item)) = dir.next_entry().await {
            let file = item.file_name();
            let Some(name) = file.to_str().and_then(|file| file.strip_suffix(".md")) else {
                continue;
            };
            if check_name(name).is_err() {
                continue;
            }
            let Ok(text) = tokio::fs::read_to_string(item.path()).await else {
                continue;
            };
            entries.push(parse_file(name, &text).0);
        }
        entries.sort_by(|a, b| a.name.cmp(&b.name));
        entries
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
    /// `INDEX_BYTES` bytes.
    async fn index(&self) -> Option<String> {
        let entries = self.entries().await;
        if entries.is_empty() {
            return None;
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
                "\n… {} more; list them with the memory tool.",
                entries.len() - shown
            ));
        }
        Some(text)
    }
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
}

impl Store {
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
            Some(root) => root,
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
            reply(Memory {
                entry: Entry {
                    name: draft.name,
                    description: draft.description,
                    kind: Some(draft.kind),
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
            reply(Empty {})
        }
        "memory.clear" => {
            let _: Empty = params(value)?;
            let _writing = store.writing.lock().await;
            match tokio::fs::remove_dir_all(&store.root).await {
                Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                    Err(RpcError::invalid(failed(error)))
                }
                _ => reply(Empty {}),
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
            PartRegistry::register(&parts, ctx, PartScope::Session, "Memory", move |mount| {
                Ok(Some(Box::new(MemorySessionPlugin::new(
                    mount.names,
                    store.clone(),
                )?)))
            })?;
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
        let scope = input
            .scope
            .ok_or("This action needs scope: \"user\" or \"project\".")?;
        let name = input.name.as_deref().ok_or("This action needs name.")?;
        let folder = match scope {
            Scope::User => &user,
            Scope::Project => self.project().await.ok_or(NO_PROJECT)?,
        };
        match input.action {
            Action::List => unreachable!("listed above"),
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
                Ok(format!("Deleted {} memory {name}.", scope.as_str()))
            }
        }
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
    Read,
    Write,
    Delete,
}

#[derive(Deserialize)]
struct Input {
    action: Action,
    scope: Option<Scope>,
    name: Option<String>,
    description: Option<String>,
    #[serde(rename = "type")]
    kind: Option<Kind>,
    content: Option<String>,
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
            Some("list" | "read")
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
