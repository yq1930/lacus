//! The data PluginManager reads at its boundary: `plugins.json` (its own
//! record), the default configuration file and plugin manifests
//! (PluginManager §2).
use super::PluginError;
use lacus_agent_capabilities::skill_settings::DefinedCommand;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::{
    collections::BTreeMap,
    io::Write,
    path::{Path, PathBuf},
};

/// The manifest file at a plugin directory's root.
pub const MANIFEST: &str = "lacus-plugin.json";
/// A Claude Code plugin's manifest (§2.6), read when [`MANIFEST`] is absent.
pub const CLAUDE_MANIFEST: &str = ".claude-plugin/plugin.json";
const RECORD_VERSION: u32 = 1;

/// `<home>/plugins.json` (§2.2): configuration only.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Record {
    pub version: u32,
    #[serde(default)]
    pub installed: Vec<Installed>,
    #[serde(default)]
    pub names: BTreeMap<String, Choice>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Installed {
    pub id: String,
    pub name: String,
    pub source: Source,
    pub dir: PathBuf,
    pub kinds: Vec<Kind>,
    /// The marketplace entry it was installed from (§3.8).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<Origin>,
    /// The marketplace entry's definition, recorded at install from a
    /// marketplace (§2.6).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub definition: Option<Definition>,
}

/// What a marketplace entry says about its plugin besides its source (§2.6).
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Definition {
    pub name: String,
    /// `false` when the entry defines the plugin entirely.
    #[serde(default = "strict_by_default", skip_serializing_if = "is_strict")]
    pub strict: bool,
    /// The entry's component members as written: `skills`, `mcpServers`,
    /// `hooks`, `lspServers`, `commands`, `agents`.
    #[serde(default, skip_serializing_if = "Map::is_empty")]
    pub components: Map<String, Value>,
    /// The entry's source is the marketplace's root directory (§2.6).
    #[serde(
        rename = "marketRoot",
        default,
        skip_serializing_if = "std::ops::Not::not"
    )]
    pub market_root: bool,
}

fn strict_by_default() -> bool {
    true
}

fn is_strict(strict: &bool) -> bool {
    *strict
}

/// A marketplace and the name of the plugin in it.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Origin {
    pub market: String,
    pub plugin: String,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(untagged, deny_unknown_fields)]
pub enum Source {
    Path {
        path: PathBuf,
    },
    Git {
        git: String,
        #[serde(rename = "ref", default, skip_serializing_if = "Option::is_none")]
        reference: Option<String>,
        commit: String,
        /// The repository directory the plugin is, when it is not the
        /// root; only that directory is kept (§3.8).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        subdir: Option<String>,
    },
}

/// The user's decision about one name; absent fields are the shipped state.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Choice {
    #[serde(rename = "use", default, skip_serializing_if = "Option::is_none")]
    pub use_: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub off: bool,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Code,
    Skills,
    Mcp,
    Hooks,
    Lsp,
    Agents,
}

impl Record {
    /// Reads `path`; a missing file is the empty record. A file that does not
    /// parse, or has another version, is `record_unreadable` with its path.
    pub fn read(path: &Path) -> Result<Self, PluginError> {
        let bytes = match std::fs::read(path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(Self {
                    version: RECORD_VERSION,
                    ..Self::default()
                });
            }
            Err(error) => return Err(unreadable(path, error)),
        };
        let record: Self =
            serde_json::from_slice(&bytes).map_err(|error| unreadable(path, error))?;
        if record.version != RECORD_VERSION {
            return Err(unreadable(
                path,
                format!("unknown version {}", record.version),
            ));
        }
        Ok(record)
    }

    /// Writes atomically: a temporary file in the same directory, synced
    /// through its own writable handle, renamed over `path` (§2.2).
    pub fn write(&self, path: &Path) -> std::io::Result<()> {
        write_atomic(path, self)
    }

    pub fn installed(&self, id: &str) -> Option<&Installed> {
        self.installed.iter().find(|entry| entry.id == id)
    }
}

/// Writes `value` as pretty JSON to a temporary file in `path`'s directory,
/// synced through its own writable handle, then renames it over `path`.
pub(super) fn write_atomic(path: &Path, value: &impl Serialize) -> std::io::Result<()> {
    let directory = path.parent().expect("a configuration file has a directory");
    let file_name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let temporary = directory.join(format!(".{file_name}.{}", uuid::Uuid::new_v4()));
    let result = (|| {
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&temporary)?;
        let mut text = serde_json::to_vec_pretty(value).expect("configuration serializes");
        text.push(b'\n');
        file.write_all(&text)?;
        file.sync_all()?;
        drop(file);
        std::fs::rename(&temporary, path)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&temporary);
    }
    result
}

pub(super) fn unreadable(path: &Path, error: impl std::fmt::Display) -> PluginError {
    PluginError::new("record_unreadable", format!("{}: {error}", path.display()))
}

/// The default configuration file (§2.3), shipped read-only.
#[derive(Clone, Debug, Default)]
pub struct Defaults {
    /// Each default plugin's name and directory, resolved against the file.
    pub plugins: BTreeMap<String, PathBuf>,
    pub locked: Vec<String>,
    /// RuntimeManager's preset (RuntimeManager §2.2).
    pub runtimes: crate::runtime_manager::Choices,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DefaultsFile {
    #[serde(default)]
    plugins: BTreeMap<String, PathBuf>,
    #[serde(default)]
    locked: Vec<String>,
    #[serde(default)]
    runtimes: crate::runtime_manager::Choices,
}

impl Defaults {
    pub fn read(path: &Path) -> Result<Self, String> {
        let bytes = std::fs::read(path).map_err(|error| format!("{}: {error}", path.display()))?;
        let file: DefaultsFile = serde_json::from_slice(&bytes)
            .map_err(|error| format!("{}: {error}", path.display()))?;
        let base = path.parent().unwrap_or(Path::new("."));
        Ok(Self {
            plugins: file
                .plugins
                .into_iter()
                .map(|(name, dir)| (name, base.join(dir)))
                .collect(),
            locked: file.locked,
            runtimes: file.runtimes,
        })
    }
}

/// A plugin manifest, read and checked at its boundary (§2.1): every path
/// it names is resolved inside the plugin directory.
#[derive(Clone, Debug, PartialEq)]
pub struct Manifest {
    pub name: String,
    pub code: Option<Code>,
    pub skills: Vec<PathBuf>,
    pub commands: Vec<PathBuf>,
    pub defined: Vec<DefinedCommand>,
    /// Claude Code agent sources (§2.6): `.md` files, and directories whose
    /// `.md` files are read recursively.
    pub agents: Vec<PathBuf>,
    pub mcp: Option<Content>,
    pub hooks: Option<Content>,
    pub lsp: Option<Content>,
    /// Read as a Claude Code plugin (§2.6): its MCP, hook and language
    /// server documents are in Claude Code's shape.
    pub claude: bool,
}

/// A JSON content document a manifest names: a file inside the plugin, or
/// a document a Claude Code manifest writes in place (§2.6).
#[derive(Clone, Debug, PartialEq)]
pub enum Content {
    File(PathBuf),
    Inline(Value),
}

impl Content {
    /// The document; the error names the file.
    pub fn read(&self) -> Result<Value, String> {
        match self {
            Self::Inline(value) => Ok(value.clone()),
            Self::File(path) => std::fs::read(path)
                .map_err(|error| error.to_string())
                .and_then(|bytes| serde_json::from_slice(&bytes).map_err(|error| error.to_string()))
                .map_err(|error| format!("{}: {error}", path.display())),
        }
    }
}

/// The rutis row fields of a plugin's code, with `entry` resolved.
#[derive(Clone, Debug, PartialEq)]
pub struct Code {
    pub entry: PathBuf,
    pub inject: Vec<String>,
    pub provides: Map<String, Value>,
    pub instance_names: Map<String, Value>,
    pub config: Value,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ManifestFile {
    name: String,
    #[serde(default)]
    #[allow(dead_code)]
    description: Option<String>,
    code: Option<CodeFile>,
    skills: Option<String>,
    mcp: Option<String>,
    hooks: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct CodeFile {
    entry: String,
    #[serde(default)]
    inject: Vec<String>,
    #[serde(default)]
    provides: Map<String, Value>,
    #[serde(default)]
    instance_names: Map<String, Value>,
    #[serde(default)]
    config: Option<Value>,
}

fn invalid(field: &str, reason: impl std::fmt::Display) -> PluginError {
    PluginError::new("invalid_manifest", format!("{field}: {reason}"))
}

impl Manifest {
    /// Reads `<dir>/lacus-plugin.json`, or, when there is none, a Claude
    /// Code plugin's `.claude-plugin/plugin.json` (§2.6). `dir` is
    /// canonical.
    pub fn read(dir: &Path) -> Result<Self, PluginError> {
        Self::read_defined(dir, None)
    }

    /// Reads a plugin's manifest with the marketplace entry's `definition`
    /// (§2.6): the entry supplies what the manifest does not say, or all of
    /// the plugin when it is not strict and no manifest is there.
    pub fn read_defined(dir: &Path, definition: Option<&Definition>) -> Result<Self, PluginError> {
        let missing = |path: &Path| {
            std::fs::symlink_metadata(path)
                .is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound)
        };
        if !missing(&dir.join(MANIFEST)) {
            return Self::read_lacus(dir);
        }
        let file = if missing(&dir.join(CLAUDE_MANIFEST)) {
            None
        } else {
            let path = inside(dir, CLAUDE_MANIFEST, CLAUDE_MANIFEST)?;
            let bytes = std::fs::read(&path).map_err(|error| invalid(CLAUDE_MANIFEST, error))?;
            Some(serde_json::from_slice(&bytes).map_err(|error| invalid(CLAUDE_MANIFEST, error))?)
        };
        if file.is_some() || definition.is_some() {
            return Self::read_claude(dir, file, definition);
        }
        Self::read_lacus(dir)
    }

    /// Reads `<dir>/lacus-plugin.json`.
    fn read_lacus(dir: &Path) -> Result<Self, PluginError> {
        let path = inside(dir, MANIFEST, MANIFEST)?;
        let bytes = std::fs::read(&path).map_err(|error| invalid(MANIFEST, error))?;
        let file: ManifestFile =
            serde_json::from_slice(&bytes).map_err(|error| invalid(MANIFEST, error))?;
        if file.name.is_empty() || file.name.chars().any(char::is_control) {
            return Err(invalid("name", "must be a non-empty name"));
        }
        let code = file
            .code
            .map(|code| {
                for (service, group) in &code.instance_names {
                    if !matches!(group.as_str(), Some("session" | "branch")) {
                        return Err(invalid(
                            &format!("code.instanceNames.{service}"),
                            "must be \"session\" or \"branch\"",
                        ));
                    }
                }
                let entry = inside(dir, &code.entry, "code.entry")?;
                if !entry.is_file() {
                    return Err(invalid("code.entry", "is not a file"));
                }
                Ok(Code {
                    entry,
                    inject: code.inject,
                    provides: code.provides,
                    instance_names: code.instance_names,
                    config: code.config.unwrap_or_else(|| Value::Object(Map::new())),
                })
            })
            .transpose()?;
        let path = |value: Option<String>, field| {
            value.map(|value| inside(dir, &value, field)).transpose()
        };
        Ok(Self {
            name: file.name,
            code,
            skills: path(file.skills, "skills")?.into_iter().collect(),
            commands: Vec::new(),
            defined: Vec::new(),
            agents: Vec::new(),
            mcp: path(file.mcp, "mcp")?.map(Content::File),
            hooks: path(file.hooks, "hooks")?.map(Content::File),
            lsp: None,
            claude: false,
        })
    }

    /// A Claude Code plugin (§2.6): its manifest or its marketplace entry
    /// names it, and its skills, commands, agents, MCP, hook and language
    /// server content is where they point or else at the conventional
    /// places, `skills/`, `commands/`, `agents/`, `.mcp.json`,
    /// `hooks/hooks.json` and `.lsp.json`. Skills, commands and agents are
    /// registered.
    fn read_claude(
        dir: &Path,
        file: Option<ClaudeManifestFile>,
        definition: Option<&Definition>,
    ) -> Result<Self, PluginError> {
        let name = match &file {
            Some(file) => file.name.clone(),
            None => definition
                .map(|definition| definition.name.clone())
                .unwrap_or_default(),
        };
        if name.is_empty() || name.chars().any(char::is_control) {
            return Err(invalid("name", "must be a non-empty name"));
        }
        let skill_values = members(
            file.as_ref().and_then(|file| file.skills.as_ref()),
            definition,
            "skills",
        );
        let mut listed_skills = Vec::new();
        for value in skill_values.iter().copied() {
            match value {
                Value::String(relative) => skill_path(dir, relative, &mut listed_skills)?,
                Value::Array(items) => {
                    if items.iter().any(|item| !item.is_string()) {
                        return Err(invalid("skills", "must name paths"));
                    }
                    for item in items {
                        let relative = item.as_str().expect("a string item");
                        skill_path(dir, relative, &mut listed_skills)?;
                    }
                }
                _ => return Err(invalid("skills", "must be a path")),
            }
        }
        let entry_skills = definition
            .and_then(|definition| definition.components.get("skills"))
            .filter(|value| !value.is_null());
        let market_root_skills =
            definition.is_some_and(|definition| definition.market_root) && entry_skills.is_some();
        let mut skills = Vec::new();
        if !market_root_skills && let Some(default) = conventional(dir, "skills", true) {
            skills.push(default);
        }
        skills.extend(listed_skills);
        if skills.is_empty()
            && skill_values.is_empty()
            && !dir.join("skills").is_dir()
            && dir.join("SKILL.md").is_file()
        {
            skills.push(dir.to_owned());
        }
        let skills = dedupe_paths(skills);
        let command_values = members(
            file.as_ref().and_then(|file| file.commands.as_ref()),
            definition,
            "commands",
        );
        let mut commands = Vec::new();
        let mut defined = Vec::new();
        if command_values.is_empty() {
            if let Some(default) = conventional(dir, "commands", true) {
                commands.push(default);
            }
        } else {
            for value in command_values.iter().copied() {
                match value {
                    Value::String(relative) => command_path(dir, relative, &mut commands)?,
                    Value::Array(items) => {
                        if items.iter().any(|item| !item.is_string()) {
                            return Err(invalid("commands", "must name paths"));
                        }
                        for item in items {
                            let relative = item.as_str().expect("a string item");
                            command_path(dir, relative, &mut commands)?;
                        }
                    }
                    Value::Object(fields) => {
                        for (key, value) in fields {
                            let field = format!("commands.{key}");
                            if key.is_empty()
                                || key.chars().any(|c| c.is_whitespace() || c.is_control())
                            {
                                return Err(invalid(&field, "must be a command name"));
                            }
                            let Some(values) = value.as_object() else {
                                return Err(invalid(&field, "must be an object"));
                            };
                            let (source, content) =
                                match (values.get("source"), values.get("content")) {
                                    (Some(Value::String(source)), None) => {
                                        let source_field = format!("{field}.source");
                                        let path = inside(dir, source, &source_field)?;
                                        if !path.is_file() {
                                            return Err(invalid(&source_field, "is not a file"));
                                        }
                                        (Some(path), None)
                                    }
                                    (None, Some(Value::String(content))) => {
                                        (None, Some(content.clone()))
                                    }
                                    _ => {
                                        return Err(invalid(
                                            &field,
                                            "must set one of source or content",
                                        ));
                                    }
                                };
                            let string_field = |name: &str| -> Result<Option<String>, PluginError> {
                                match values.get(name) {
                                    None => Ok(None),
                                    Some(Value::String(value)) => Ok(Some(value.clone())),
                                    Some(_) => {
                                        Err(invalid(&format!("{field}.{name}"), "must be a string"))
                                    }
                                }
                            };
                            let description = string_field("description")?;
                            let argument_hint = string_field("argumentHint")?;
                            let allowed_tools = match values.get("allowedTools") {
                                None => Vec::new(),
                                Some(Value::Array(items)) if items.iter().all(Value::is_string) => {
                                    items
                                        .iter()
                                        .map(|item| {
                                            item.as_str().expect("a string tool").to_owned()
                                        })
                                        .collect()
                                }
                                Some(_) => {
                                    return Err(invalid(
                                        &format!("{field}.allowedTools"),
                                        "must name tools",
                                    ));
                                }
                            };
                            defined.push(DefinedCommand {
                                name: key.clone(),
                                source,
                                content,
                                description,
                                argument_hint,
                                allowed_tools,
                            });
                        }
                    }
                    _ => return Err(invalid("commands", "must name paths or commands")),
                }
            }
        }
        let commands = dedupe_paths(commands);
        let agent_values = members(
            file.as_ref().and_then(|file| file.agents.as_ref()),
            definition,
            "agents",
        );
        let mut agents = Vec::new();
        if agent_values.is_empty() {
            if let Some(default) = conventional(dir, "agents", true) {
                agents.push(default);
            }
        } else {
            for value in agent_values.iter().copied() {
                match value {
                    Value::String(relative) => agent_path(dir, relative, &mut agents)?,
                    Value::Array(items) => {
                        if items.iter().any(|item| !item.is_string()) {
                            return Err(invalid("agents", "must name paths"));
                        }
                        for item in items {
                            let relative = item.as_str().expect("a string item");
                            agent_path(dir, relative, &mut agents)?;
                        }
                    }
                    _ => return Err(invalid("agents", "must name paths")),
                }
            }
        }
        let agents = dedupe_paths(agents);
        let content = |value: Option<&Value>, field: &str, default: &str| {
            Ok::<_, PluginError>(match value {
                Some(Value::Object(_)) => Some(Content::Inline(value.cloned().unwrap())),
                Some(Value::Array(items)) if items.first().is_some_and(Value::is_object) => {
                    Some(Content::Inline(items[0].clone()))
                }
                value => match first_path(value, field)? {
                    Some(relative) => Some(Content::File(inside(dir, relative, field)?)),
                    None => conventional(dir, default, false).map(Content::File),
                },
            })
        };
        Ok(Self {
            name,
            code: None,
            skills,
            commands,
            defined,
            agents,
            mcp: content(
                member(
                    file.as_ref().and_then(|file| file.mcp_servers.as_ref()),
                    definition,
                    "mcpServers",
                ),
                "mcpServers",
                ".mcp.json",
            )?,
            hooks: content(
                member(
                    file.as_ref().and_then(|file| file.hooks.as_ref()),
                    definition,
                    "hooks",
                ),
                "hooks",
                "hooks/hooks.json",
            )?,
            lsp: content(
                member(
                    file.as_ref().and_then(|file| file.lsp_servers.as_ref()),
                    definition,
                    "lspServers",
                ),
                "lspServers",
                ".lsp.json",
            )?,
            claude: true,
        })
    }

    pub fn kinds(&self) -> Vec<Kind> {
        [
            (self.code.is_some(), Kind::Code),
            (self.has_skills(), Kind::Skills),
            (self.mcp.is_some(), Kind::Mcp),
            (self.hooks.is_some(), Kind::Hooks),
            (self.lsp.is_some(), Kind::Lsp),
            (!self.agents.is_empty(), Kind::Agents),
        ]
        .into_iter()
        .filter_map(|(present, kind)| present.then_some(kind))
        .collect()
    }

    /// Whether the manifest carries anything SkillsCatalog registers.
    pub fn has_skills(&self) -> bool {
        !self.skills.is_empty() || !self.commands.is_empty() || !self.defined.is_empty()
    }
}

/// The fields of a Claude Code manifest Lacus reads: its name, skills,
/// commands and agents, and its MCP, hooks and language server documents;
/// the others (version, author and so on) are left alone.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ClaudeManifestFile {
    name: String,
    #[serde(default)]
    skills: Option<Value>,
    #[serde(default)]
    commands: Option<Value>,
    #[serde(default)]
    agents: Option<Value>,
    #[serde(default)]
    mcp_servers: Option<Value>,
    #[serde(default)]
    hooks: Option<Value>,
    #[serde(default)]
    lsp_servers: Option<Value>,
}

/// The value a manifest member takes: the entry's when the entry is not
/// strict, else the file's, else the entry's.
fn member<'a>(
    file: Option<&'a Value>,
    definition: Option<&'a Definition>,
    key: &str,
) -> Option<&'a Value> {
    let file = file.filter(|value| !value.is_null());
    match definition {
        Some(definition) if !definition.strict => definition.components.get(key),
        Some(definition) => file.or_else(|| definition.components.get(key)),
        None => file,
    }
}

/// The values a list-type member takes, in order, skipping `null`: the
/// entry's alone when the entry is not strict and sets it; otherwise the
/// file's and then the entry's, each when it has one.
fn members<'a>(
    file: Option<&'a Value>,
    definition: Option<&'a Definition>,
    key: &str,
) -> Vec<&'a Value> {
    let entry = definition
        .and_then(|definition| definition.components.get(key))
        .filter(|value| !value.is_null());
    if definition.is_some_and(|definition| !definition.strict) && entry.is_some() {
        return entry.into_iter().collect();
    }
    file.filter(|value| !value.is_null())
        .into_iter()
        .chain(entry)
        .collect()
}

/// A Skill path resolved inside `dir`; it must be a directory.
fn skill_path(dir: &Path, relative: &str, skills: &mut Vec<PathBuf>) -> Result<(), PluginError> {
    let path = inside(dir, relative, "skills")?;
    if !path.is_dir() {
        return Err(invalid("skills", "is not a directory"));
    }
    skills.push(path);
    Ok(())
}

/// A command path resolved inside `dir`; it must be a directory or a
/// Markdown file.
fn command_path(
    dir: &Path,
    relative: &str,
    commands: &mut Vec<PathBuf>,
) -> Result<(), PluginError> {
    let path = inside(dir, relative, "commands")?;
    let is_directory = path.is_dir();
    let is_markdown = path.is_file() && path.extension().is_some_and(|extension| extension == "md");
    if !is_directory && !is_markdown {
        return Err(invalid("commands", "must name .md files or directories"));
    }
    commands.push(path);
    Ok(())
}

/// An agent path resolved inside `dir`; it must be a directory or a
/// Markdown file.
fn agent_path(dir: &Path, relative: &str, agents: &mut Vec<PathBuf>) -> Result<(), PluginError> {
    let path = inside(dir, relative, "agents")?;
    let is_directory = path.is_dir();
    let is_markdown = path.is_file() && path.extension().is_some_and(|extension| extension == "md");
    if !is_directory && !is_markdown {
        return Err(invalid("agents", "must name .md files or directories"));
    }
    agents.push(path);
    Ok(())
}

/// Removes repeated paths, keeping the first of each.
fn dedupe_paths(paths: Vec<PathBuf>) -> Vec<PathBuf> {
    let mut unique = Vec::with_capacity(paths.len());
    for path in paths {
        if !unique.contains(&path) {
            unique.push(path);
        }
    }
    unique
}

/// A manifest member naming one path, or a list of them whose first one is
/// taken; anything else is `invalid_manifest`.
fn first_path<'a>(value: Option<&'a Value>, field: &str) -> Result<Option<&'a str>, PluginError> {
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(path)) => Ok(Some(path)),
        Some(Value::Array(items)) => match items.first() {
            None => Ok(None),
            Some(Value::String(path)) => Ok(Some(path)),
            Some(_) => Err(invalid(field, "must name paths")),
        },
        Some(_) => Err(invalid(field, "must be a path")),
    }
}

/// A conventional content place of a Claude Code plugin, when it is there
/// and stays inside `dir`.
fn conventional(dir: &Path, relative: &str, directory: bool) -> Option<PathBuf> {
    let found = inside(dir, relative, relative).ok()?;
    let meta = std::fs::metadata(&found).ok()?;
    (if directory {
        meta.is_dir()
    } else {
        meta.is_file()
    })
    .then_some(found)
}

/// `relative` resolved inside the canonical `dir` after following symbolic
/// links; anything that leaves it is `invalid_manifest`.
fn inside(dir: &Path, relative: &str, field: &str) -> Result<PathBuf, PluginError> {
    let path = Path::new(relative);
    if relative.is_empty() || path.is_absolute() || path.has_root() {
        return Err(invalid(field, "must be a relative path"));
    }
    let resolved = std::fs::canonicalize(dir.join(path)).map_err(|error| invalid(field, error))?;
    if !resolved.starts_with(dir) {
        return Err(invalid(field, "leaves the plugin directory"));
    }
    Ok(resolved)
}
