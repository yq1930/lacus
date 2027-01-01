//! Claude Code plugin agents (PluginManager §2.6, Collaboration §9):
//! PluginManager hands each plugin's agent files to [`PluginAgentsService`],
//! which reads them and stores them in the `agents-plugins` Settings source;
//! Collaboration offers them as `custom:<plugin>:<name>` agents after the
//! operator's own defined agents, and the `agents.plugins` method lists them
//! to the Web. PluginAgents also lists the user's `~/.claude/agents` agents
//! to the Web through `agents.files`.
use crate::{
    methods::ManagementMethods,
    protocol::Empty,
    settings::{BusinessDocument, SettingsError, SettingsScope, SettingsService},
};
use lacus_agent_capabilities::{
    claude_tools::{self, STANDARD_MEMBER_TOOLS},
    frontmatter::{self, Yaml},
    host_platform::HostPlatform,
    methods::{Interruption, MethodDecl, RpcError, params, reply},
};
use lacus_agent_runtime::Names;
use lacus_agent_types::{AgentProfile, ModelId};
use rutis::Ctx;
use rutis::host::{BoxFuture, CtxHost, DynPlugin, Effect, Key, TypeKey};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    io::Read,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};
use tokio_util::sync::CancellationToken;

const MAX_AGENTS: usize = 100;
const MAX_FILES: usize = 1000;
const MAX_DEPTH: usize = 10;
const MAX_AGENT_FILE_BYTES: u64 = 1024 * 1024;
const MAX_DESCRIPTION_CHARS: usize = 4000;
const MAX_INSTRUCTIONS_CHARS: usize = 100_000;

/// What PluginManager hands over for one plugin: its canonical directory, the
/// agent sources its manifest names (`.md` files, or directories whose `.md`
/// files are read recursively), and the namespace its agents' names start
/// with.
#[derive(Clone, Debug, PartialEq)]
pub struct PluginAgentSources {
    pub dir: PathBuf,
    pub sources: Vec<PathBuf>,
    pub namespace: String,
}

/// One agent a plugin brings, as read from its file.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PluginAgent {
    /// `<namespace>:<name>`, with the names of the folders it is in between;
    /// for an agent file without a namespace, `<folders…>:<name>` or just the
    /// name.
    pub name: String,
    pub description: String,
    /// The file's body, with `${CLAUDE_PLUGIN_ROOT}` and
    /// `${LACUS_PLUGIN_ROOT}` replaced by the plugin directory for a plugin's
    /// agents; left as written in an agent file read by [`read_agent_dir`].
    pub instructions: String,
    /// The Lacus tools it is limited to; absent for every tool.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tools: Option<Vec<String>>,
    /// The model its file names as `providerId/modelId`; absent for inherit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<ModelId>,
    pub file: PathBuf,
}

/// One plugin's directory and the agents it registered.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PluginAgents {
    pub dir: PathBuf,
    pub agents: Vec<PluginAgent>,
}

/// The `agents-plugins` Settings source (user file `agents-plugins.json`):
/// the agents each plugin registered, by plugin id.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentsPluginsDocument {
    #[serde(default)]
    pub plugins: BTreeMap<String, PluginAgents>,
    #[serde(flatten)]
    pub extra: BTreeMap<String, Value>,
}
impl BusinessDocument for AgentsPluginsDocument {
    const NAMESPACE: &'static str = "agents-plugins";
    const USER_FILE: &'static str = "agents-plugins.json";

    fn validate(&self) -> crate::settings::Result<()> {
        let invalid = self.extra.contains_key("plugins")
            || self.plugins.iter().any(|(plugin, registration)| {
                if plugin.trim().is_empty()
                    || !registration.dir.is_absolute()
                    || registration.agents.len() > MAX_AGENTS
                {
                    return true;
                }
                let mut names = BTreeSet::new();
                registration.agents.iter().any(|agent| {
                    agent.name.trim().is_empty()
                        || agent.name.chars().any(char::is_whitespace)
                        || !agent.name.contains(':')
                        || agent.description.trim().is_empty()
                        || agent.instructions.trim().is_empty()
                        || agent
                            .tools
                            .as_ref()
                            .is_some_and(|tools| tools.iter().any(|tool| tool.trim().is_empty()))
                        || agent.model.as_ref().is_some_and(|model| {
                            model.provider_id.trim().is_empty() || model.model_id.trim().is_empty()
                        })
                        || !names.insert(agent.name.as_str())
                })
            });
        if invalid {
            return Err(SettingsError::Invalid("invalid plugin agent registration"));
        }
        Ok(())
    }
}

/// Reads one plugin's agents from `sources.sources` in order. A file source
/// is read directly; directories are walked recursively, each level in file
/// name order, hidden entries skipped, folders below the source becoming name
/// segments and only `.md` files read. Returns the agents in source order and
/// the files it could not use as `<path>: <reason>`.
pub fn read_agents(sources: &PluginAgentSources) -> (Vec<PluginAgent>, Vec<String>) {
    let mut reader = Reader {
        dir: &sources.dir,
        namespace: Some(sources.namespace.as_str()),
        root: Some(sources.dir.to_string_lossy().into_owned()),
        agents: Vec::new(),
        issues: Vec::new(),
        names: BTreeSet::new(),
        visited_dirs: BTreeSet::new(),
        entries_visited: 0,
        files: 0,
        stopped: false,
    };
    for source in &sources.sources {
        if reader.stopped {
            break;
        }
        reader.read_source(source);
    }
    (reader.agents, reader.issues)
}

/// Where Claude Code keeps agent files, under the user's home directory and
/// under a project's directory.
pub const AGENT_FILES_DIR: &str = ".claude/agents";

/// The agent files of a Claude Code agents directory: `~/.claude/agents` or a
/// project's `.claude/agents`. Read as [`read_agents`] reads a plugin's, with
/// names that have no namespace (`<folders…>:<name>`, usually just the name)
/// and `${CLAUDE_PLUGIN_ROOT}` left as written. A missing directory has no
/// agents and no issue.
pub fn read_agent_dir(dir: &Path) -> (Vec<PluginAgent>, Vec<String>) {
    let canonical = match std::fs::canonicalize(dir) {
        Ok(canonical) => canonical,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return (Vec::new(), Vec::new());
        }
        Err(error) => {
            return (
                Vec::new(),
                vec![format!("{}: {}", dir.display(), error.kind())],
            );
        }
    };
    if !canonical.is_dir() {
        return (
            Vec::new(),
            vec![format!("{}: not a directory", dir.display())],
        );
    }
    let mut reader = Reader {
        dir: &canonical,
        namespace: None,
        root: None,
        agents: Vec::new(),
        issues: Vec::new(),
        names: BTreeSet::new(),
        visited_dirs: BTreeSet::new(),
        entries_visited: 0,
        files: 0,
        stopped: false,
    };
    reader.visited_dirs.insert(canonical.clone());
    reader.walk(&canonical, &mut Vec::new(), 0);
    (reader.agents, reader.issues)
}

const MAX_SCAN_ENTRIES: usize = 2_000;

struct Reader<'a> {
    dir: &'a Path,
    namespace: Option<&'a str>,
    root: Option<String>,
    agents: Vec<PluginAgent>,
    issues: Vec<String>,
    names: BTreeSet<String>,
    visited_dirs: BTreeSet<PathBuf>,
    entries_visited: usize,
    files: usize,
    stopped: bool,
}
impl Reader<'_> {
    fn issue(&mut self, path: &Path, reason: impl std::fmt::Display) {
        self.issues.push(format!("{}: {reason}", path.display()));
    }

    fn read_source(&mut self, path: &Path) {
        let Some((canonical, metadata)) = self.resolve(path) else {
            return;
        };
        if metadata.is_dir() {
            if self.visited_dirs.insert(canonical) {
                self.walk(path, &mut Vec::new(), 0);
            }
        } else if metadata.is_file() {
            self.read_file(path, &[]);
        }
    }

    /// Canonicalizes `path`, checks that it stays inside the reader's root
    /// directory and returns its canonical path and metadata.
    fn resolve(&mut self, path: &Path) -> Option<(PathBuf, std::fs::Metadata)> {
        let canonical = match std::fs::canonicalize(path) {
            Ok(canonical) => canonical,
            Err(error) => {
                self.issue(path, error.kind());
                return None;
            }
        };
        if !canonical.starts_with(self.dir) {
            let reason = if self.namespace.is_some() {
                "leaves the plugin directory"
            } else {
                "leaves the agents directory"
            };
            self.issue(path, reason);
            return None;
        }
        match std::fs::metadata(&canonical) {
            Ok(metadata) => Some((canonical, metadata)),
            Err(error) => {
                self.issue(path, error.kind());
                None
            }
        }
    }

    fn walk(&mut self, dir: &Path, folders: &mut Vec<String>, depth: usize) {
        if self.stopped {
            return;
        }
        let entries = match std::fs::read_dir(dir) {
            Ok(entries) => entries,
            Err(error) => {
                self.issue(dir, error.kind());
                return;
            }
        };
        let mut names = Vec::new();
        for entry in entries {
            match entry {
                Ok(entry) => names.push(entry.file_name()),
                Err(error) => self.issue(dir, error.kind()),
            }
        }
        names.sort();
        for name in names {
            if self.stopped {
                return;
            }
            if name.to_string_lossy().starts_with('.') {
                continue;
            }
            if self.entries_visited >= MAX_SCAN_ENTRIES {
                self.issues
                    .push(format!("{}: agent scan limit reached", self.dir.display()));
                self.stopped = true;
                return;
            }
            self.entries_visited += 1;
            let path = dir.join(&name);
            let Some((canonical, metadata)) = self.resolve(&path) else {
                continue;
            };
            if metadata.is_dir() {
                if depth >= MAX_DEPTH {
                    continue;
                }
                if !self.visited_dirs.insert(canonical) {
                    continue;
                }
                let folder = match name.to_str() {
                    Some(folder) if valid_segment(folder) => folder.to_owned(),
                    _ => {
                        self.issue(&path, "invalid agent folder name");
                        continue;
                    }
                };
                folders.push(folder);
                self.walk(&path, folders, depth + 1);
                folders.pop();
            } else if metadata.is_file() && is_markdown(&path) {
                self.read_file(&path, folders.as_slice());
            }
        }
    }

    fn read_file(&mut self, path: &Path, folders: &[String]) {
        if self.files >= MAX_FILES {
            self.issues
                .push(format!("{}: agent scan limit reached", self.dir.display()));
            self.stopped = true;
            return;
        }
        self.files += 1;
        let bytes = match read_agent_file(path) {
            Ok(bytes) => bytes,
            Err(reason) => {
                self.issue(path, reason);
                return;
            }
        };
        let Ok(text) = String::from_utf8(bytes) else {
            self.issue(path, "not valid UTF-8");
            return;
        };
        let (fields, body) = match frontmatter::parse_frontmatter(&text) {
            Some(parsed) => (parsed.fields, parsed.body),
            None => (BTreeMap::new(), frontmatter::frontmatter_body(&text)),
        };
        let name = match fields.get("name").and_then(Yaml::text) {
            Some(name) if valid_segment(name) => name.to_owned(),
            _ => {
                let stem = path
                    .file_stem()
                    .map(|stem| stem.to_string_lossy().into_owned())
                    .unwrap_or_default();
                if !valid_segment(&stem) {
                    self.issue(path, "invalid agent name");
                    return;
                }
                stem
            }
        };
        let full_name = {
            let mut parts = Vec::with_capacity(folders.len() + 2);
            if let Some(namespace) = self.namespace {
                parts.push(namespace);
            }
            parts.extend(folders.iter().map(String::as_str));
            parts.push(name.as_str());
            parts.join(":")
        };
        if body.is_empty() {
            self.issue(path, "empty body");
            return;
        }
        let description = fields
            .get("description")
            .and_then(Yaml::text)
            .map(str::to_owned)
            .or_else(|| {
                body.lines()
                    .map(str::trim)
                    .find(|line| !line.is_empty())
                    .map(|line| line.trim_start_matches('#').trim().to_owned())
            })
            .filter(|description| !description.is_empty())
            .unwrap_or_else(|| full_name.clone());
        let description = truncate_description(&description);
        let instructions = match &self.root {
            Some(root) => body
                .replace("${CLAUDE_PLUGIN_ROOT}", root.as_str())
                .replace("${LACUS_PLUGIN_ROOT}", root.as_str()),
            None => body,
        };
        if instructions.chars().count() > MAX_INSTRUCTIONS_CHARS {
            self.issue(path, "instructions too long");
            return;
        }
        let tools = agent_tools(&fields);
        let model = agent_model(&fields, path);
        if !self.names.insert(full_name.clone()) {
            self.issue(path, format!("duplicate agent name {full_name}"));
            return;
        }
        if self.agents.len() >= MAX_AGENTS {
            self.issue(path, format!("more than {MAX_AGENTS} agents"));
            self.stopped = true;
            return;
        }
        self.agents.push(PluginAgent {
            name: full_name,
            description,
            instructions,
            tools,
            model,
            file: path.to_owned(),
        });
    }
}

fn read_agent_file(path: &Path) -> Result<Vec<u8>, String> {
    let file = std::fs::File::open(path).map_err(|error| error.kind().to_string())?;
    let metadata = file.metadata().map_err(|error| error.kind().to_string())?;
    let too_large = || format!("file is larger than {MAX_AGENT_FILE_BYTES} bytes");
    if metadata.len() > MAX_AGENT_FILE_BYTES {
        return Err(too_large());
    }
    let mut bytes = Vec::new();
    let mut limited = file.take(MAX_AGENT_FILE_BYTES + 1);
    limited
        .read_to_end(&mut bytes)
        .map_err(|error| error.kind().to_string())?;
    if bytes.len() as u64 > MAX_AGENT_FILE_BYTES {
        return Err(too_large());
    }
    Ok(bytes)
}

fn valid_segment(segment: &str) -> bool {
    !segment.is_empty()
        && segment.chars().count() <= 128
        && !segment.starts_with('-')
        && segment != "."
        && segment != ".."
        && !segment
            .chars()
            .any(|c| matches!(c, ':' | '/' | '\\') || c.is_whitespace() || c.is_control())
}

fn is_markdown(path: &Path) -> bool {
    path.extension().and_then(|extension| extension.to_str()) == Some("md")
}

fn truncate_description(text: &str) -> String {
    if text.chars().count() <= MAX_DESCRIPTION_CHARS {
        return text.to_owned();
    }
    let mut truncated: String = text.chars().take(MAX_DESCRIPTION_CHARS).collect();
    truncated.push('…');
    truncated
}

fn agent_model(fields: &BTreeMap<String, Yaml>, path: &Path) -> Option<ModelId> {
    let raw = fields.get("model").and_then(Yaml::text)?.trim();
    if raw.is_empty() || raw.eq_ignore_ascii_case("inherit") || raw.eq_ignore_ascii_case("default")
    {
        return None;
    }
    let parsed = raw.split_once('/').and_then(|(provider_id, model_id)| {
        let (provider_id, model_id) = (provider_id.trim(), model_id.trim());
        (!provider_id.is_empty() && !model_id.is_empty()).then(|| ModelId {
            provider_id: provider_id.to_owned(),
            model_id: model_id.to_owned(),
        })
    });
    if parsed.is_none() {
        tracing::warn!(
            path = %path.display(),
            model = raw,
            "agent model is not a providerId/modelId pair; ignoring it"
        );
    }
    parsed
}

fn tool_list(value: Option<&Yaml>) -> Option<Vec<String>> {
    match value? {
        Yaml::Str(value) | Yaml::Scalar(value) => Some(claude_tools::split_tool_list(value)),
        Yaml::List(items) => Some(items.clone()),
        Yaml::Other => None,
    }
}

fn agent_tools(fields: &BTreeMap<String, Yaml>) -> Option<Vec<String>> {
    let tools = tool_list(fields.get("tools"));
    let disallowed: BTreeSet<String> = tool_list(
        fields
            .get("disallowedTools")
            .or_else(|| fields.get("disallowed-tools")),
    )
    .map(claude_tools::lacus_tool_names)
    .unwrap_or_default()
    .into_iter()
    .collect();
    match tools {
        Some(tools) => Some(
            claude_tools::lacus_tool_names(tools)
                .into_iter()
                .filter(|tool| !disallowed.contains(tool))
                .collect(),
        ),
        None if !disallowed.is_empty() => Some(
            STANDARD_MEMBER_TOOLS
                .iter()
                .map(|tool| (*tool).to_owned())
                .filter(|tool| !disallowed.contains(tool))
                .collect(),
        ),
        None => None,
    }
}

/// PluginAgents' owner operations (PluginManager §3.7): PluginManager
/// registers and withdraws a plugin's agents here, and PluginAgents keeps
/// them in `agents-plugins`.
pub struct PluginAgentsService {
    settings: Arc<SettingsService>,
    /// What the last registration of a plugin could not use, or why it was
    /// refused, by plugin id.
    refused: Mutex<BTreeMap<String, String>>,
}
impl PluginAgentsService {
    /// Adds or replaces the agents of `plugin` (a plugin id, PluginManager
    /// §3.7) from `sources`; PluginManager hands over the agent files. The
    /// registration is kept in `agents-plugins.json` and survives
    /// PluginAgents' reload; a file that cannot be read is reported and does
    /// not keep the others from being used. Returns the files it could not
    /// use; a failed write or those files are also reported by
    /// [`Self::plugin_refusal`].
    pub async fn register_plugin(
        &self,
        plugin: String,
        sources: PluginAgentSources,
        cancel: &CancellationToken,
    ) -> crate::settings::Result<Vec<String>> {
        let dir = sources.dir.clone();
        let (agents, issues) = tokio::task::spawn_blocking(move || read_agents(&sources)).await?;
        let registration = (!agents.is_empty()).then_some(PluginAgents { dir, agents });
        let result = self.set_plugin(plugin.clone(), registration, cancel).await;
        let refusal = match &result {
            Err(error) => Some(error.to_string()),
            Ok(()) if !issues.is_empty() => Some(issues.join("; ")),
            Ok(()) => None,
        };
        let mut refused = self.refused.lock().unwrap();
        match refusal {
            Some(reason) => {
                refused.insert(plugin, reason);
            }
            None => {
                refused.remove(&plugin);
            }
        }
        result.map(|()| issues)
    }

    /// Withdraws the agents of `plugin`; nothing when it registered none.
    pub async fn withdraw_plugin(
        &self,
        plugin: String,
        cancel: &CancellationToken,
    ) -> crate::settings::Result<()> {
        self.refused.lock().unwrap().remove(&plugin);
        self.set_plugin(plugin, None, cancel).await
    }

    /// What the last registration of `plugin` could not use, or why it was
    /// refused.
    pub fn plugin_refusal(&self, plugin: &str) -> Option<String> {
        self.refused.lock().unwrap().get(plugin).cloned()
    }

    /// The plugin ids whose agents PluginAgents holds.
    pub async fn plugins(
        &self,
        cancel: &CancellationToken,
    ) -> crate::settings::Result<Vec<String>> {
        Ok(self
            .settings
            .read::<AgentsPluginsDocument>(SettingsScope::User, cancel)
            .await?
            .document
            .plugins
            .into_keys()
            .collect())
    }

    /// Registers or withdraws one entry. Registrations of different plugins
    /// commute, so a lost race on the shared document is retried rather than
    /// reported as a conflict the caller cannot observe.
    async fn set_plugin(
        &self,
        plugin: String,
        registration: Option<PluginAgents>,
        cancel: &CancellationToken,
    ) -> crate::settings::Result<()> {
        loop {
            let current = self
                .settings
                .read::<AgentsPluginsDocument>(SettingsScope::User, cancel)
                .await?;
            let mut document = current.document;
            if document.plugins.get(&plugin) == registration.as_ref() {
                return Ok(());
            }
            match &registration {
                Some(registration) => {
                    document
                        .plugins
                        .insert(plugin.clone(), registration.clone());
                }
                None => {
                    document.plugins.remove(&plugin);
                }
            }
            match self
                .settings
                .update(SettingsScope::User, &current.revision, document, cancel)
                .await
            {
                Ok(_) => return Ok(()),
                Err(SettingsError::Conflict) => continue,
                Err(error) => return Err(error),
            }
        }
    }
}

/// The agents plugins registered, as profiles: by plugin id, each plugin's in
/// file order, a name an earlier plugin took left out. A source that cannot
/// be read gives none: PluginAgents may be off.
pub(crate) async fn profiles(
    settings: &SettingsService,
    cancel: &CancellationToken,
) -> Vec<AgentProfile> {
    let snapshot = match settings
        .read::<AgentsPluginsDocument>(SettingsScope::User, cancel)
        .await
    {
        Ok(snapshot) => snapshot,
        Err(SettingsError::UnknownSource) => {
            tracing::debug!("plugin agents source is not registered");
            return Vec::new();
        }
        Err(error) => {
            tracing::warn!(%error, "plugin agents are unavailable");
            return Vec::new();
        }
    };
    let mut seen = BTreeSet::new();
    snapshot
        .document
        .plugins
        .into_values()
        .flat_map(|plugin| plugin.agents)
        .filter_map(|agent| {
            if !seen.insert(agent.name.clone()) {
                return None;
            }
            Some(AgentProfile {
                name: agent.name,
                description: agent.description,
                system_prompt: agent.instructions,
                tools: agent.tools,
                model: agent.model,
            })
        })
        .collect()
}

fn error(error: SettingsError) -> RpcError {
    let kind = match &error {
        SettingsError::Closed => return RpcError::reloading(),
        SettingsError::Cancelled => "operation_interrupted",
        _ => "agents_failed",
    };
    RpcError::app(-32000, kind, error.to_string())
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct PluginsView {
    plugins: Vec<PluginView>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct FilesView {
    dir: PathBuf,
    agents: Vec<AgentView>,
    issues: Vec<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct PluginView {
    plugin: String,
    agents: Vec<AgentView>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct AgentView {
    name: String,
    description: String,
    instructions: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    tools: Option<Vec<String>>,
}

/// The process row that owns the `agents-plugins` source, provides
/// [`PluginAgentsService`] to PluginManager and answers `agents.plugins` and
/// `agents.files` for the Web.
pub struct PluginAgentsPlugin {
    settings: Key<SettingsService>,
    platform: Key<HostPlatform>,
    methods: Key<ManagementMethods>,
}
impl PluginAgentsPlugin {
    pub fn new(names: &Names<'_>) -> rutis::Result<Self> {
        Ok(Self {
            settings: names.key()?,
            platform: names.key()?,
            methods: names.key()?,
        })
    }
}
impl DynPlugin for PluginAgentsPlugin {
    fn name(&self) -> &str {
        "PluginAgents"
    }
    fn injects(&self) -> Vec<TypeKey> {
        vec![
            self.settings.erase(),
            self.platform.erase(),
            self.methods.erase(),
        ]
    }
    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        Box::pin(async move {
            let settings = ctx.require_at(&self.settings)?;
            let home = ctx.require_at(&self.platform)?.home.clone();
            let methods = ctx.require_at(&self.methods)?;
            settings.register::<AgentsPluginsDocument>(ctx)?;
            let service = Arc::new(PluginAgentsService {
                settings: settings.clone(),
                refused: Mutex::default(),
            });
            ctx.provide_as::<PluginAgentsService>(service)?;
            methods.register(
                ctx,
                "agents",
                vec![
                    MethodDecl::new("agents.plugins", false, Interruption::Report),
                    MethodDecl::new("agents.files", false, Interruption::Report),
                ],
                Arc::new(move |method, value, stopping, _| {
                    let settings = settings.clone();
                    let home = home.clone();
                    Box::pin(async move {
                        match method.as_str() {
                            "agents.plugins" => {
                                let _: Empty = params(value)?;
                                let snapshot = settings
                                    .read::<AgentsPluginsDocument>(SettingsScope::User, &stopping)
                                    .await
                                    .map_err(error)?;
                                let plugins = snapshot
                                    .document
                                    .plugins
                                    .into_iter()
                                    .map(|(plugin, registration)| PluginView {
                                        plugin,
                                        agents: registration
                                            .agents
                                            .into_iter()
                                            .map(|agent| AgentView {
                                                name: agent.name,
                                                description: agent.description,
                                                instructions: agent.instructions,
                                                tools: agent.tools,
                                            })
                                            .collect(),
                                    })
                                    .collect();
                                reply(PluginsView { plugins })
                            }
                            "agents.files" => {
                                let _: Empty = params(value)?;
                                let dir = home.join(AGENT_FILES_DIR);
                                let (agents, issues) =
                                    tokio::task::spawn_blocking(move || read_agent_dir(&dir))
                                        .await
                                        .map_err(|_| {
                                            RpcError::app(
                                                -32000,
                                                "agents_failed",
                                                "agent files could not be read".to_owned(),
                                            )
                                        })?;
                                let agents = agents
                                    .into_iter()
                                    .map(|agent| AgentView {
                                        name: agent.name,
                                        description: agent.description,
                                        instructions: agent.instructions,
                                        tools: agent.tools,
                                    })
                                    .collect();
                                reply(FilesView {
                                    dir: home.join(AGENT_FILES_DIR),
                                    agents,
                                    issues,
                                })
                            }
                            _ => unreachable!("registered plugin agents management method"),
                        }
                    })
                }),
            )?;
            Ok(Effect::Done)
        })
    }
}
