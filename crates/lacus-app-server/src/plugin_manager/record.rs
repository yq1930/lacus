//! The data PluginManager reads at its boundary: `plugins.json` (its own
//! record), the default configuration file and plugin manifests
//! (PluginManager §2).
use super::PluginError;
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
        let mut file = std::fs::File::create(&temporary)?;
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
    pub skills: Option<PathBuf>,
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
            skills: path(file.skills, "skills")?,
            mcp: path(file.mcp, "mcp")?.map(Content::File),
            hooks: path(file.hooks, "hooks")?.map(Content::File),
            lsp: None,
            claude: false,
        })
    }

    /// A Claude Code plugin (§2.6): its manifest or its marketplace entry
    /// names it, and its content is where they point or else at the
    /// conventional places, `skills/`, `.mcp.json`, `hooks/hooks.json` and
    /// `.lsp.json`. Commands and agents are not content kinds Lacus
    /// registers.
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
        let skills = match first_path(
            member(
                file.as_ref().and_then(|file| file.skills.as_ref()),
                definition,
                "skills",
            ),
            "skills",
        )? {
            Some(relative) => Some(inside(dir, relative, "skills")?),
            None => conventional(dir, "skills", true),
        };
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
            (self.skills.is_some(), Kind::Skills),
            (self.mcp.is_some(), Kind::Mcp),
            (self.hooks.is_some(), Kind::Hooks),
            (self.lsp.is_some(), Kind::Lsp),
        ]
        .into_iter()
        .filter_map(|(present, kind)| present.then_some(kind))
        .collect()
    }
}

/// The fields of a Claude Code manifest Lacus reads; the others (version,
/// author, commands, agents and so on) are left alone.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ClaudeManifestFile {
    name: String,
    #[serde(default)]
    skills: Option<Value>,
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
