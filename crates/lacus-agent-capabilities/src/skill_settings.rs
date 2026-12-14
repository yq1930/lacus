//! Product-owned Skill enablement storage. Discovery and effective Skill views
//! belong to Skills; this port has no filesystem or app-server dependency.
use rutis::host::BoxFuture;
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
    sync::Arc,
};
use tokio_util::sync::CancellationToken;

/// The Settings source holding Skill enablement. A host whose storage changes
/// outside the catalog announces each write as `settings.changed` on
/// `settings_changes(SOURCE)`; the catalog reads `skills()` again after each.
pub const SOURCE: &str = "skills";

/// Opaque source revision, not a notification counter.
pub type SettingsVersion = String;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkillSettingsSnapshot {
    pub version: SettingsVersion,
    pub disabled: BTreeSet<String>,
    /// What plugins registered, by plugin id.
    pub plugins: BTreeMap<String, PluginSkills>,
    /// The installations the user made from a local directory or a Git
    /// repository, by installation id.
    pub installations: BTreeMap<String, SkillInstallation>,
}

/// What a plugin registered with the Skills catalog.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginSkills {
    /// The plugin's directory, which `${CLAUDE_PLUGIN_ROOT}` and
    /// `${LACUS_PLUGIN_ROOT}` name in its Skills and commands.
    pub dir: PathBuf,
    /// Skills roots or Skill directories, scanned in order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skills: Vec<PathBuf>,
    /// Command files (`.md`) or directories of them, scanned in order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub commands: Vec<PathBuf>,
    /// Commands the plugin's manifest defines by name.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub defined: Vec<DefinedCommand>,
    /// The prefix of every name, `<namespace>:<name>`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub namespace: Option<String>,
}

/// A command a plugin manifest defines by name: a Markdown file (`source`)
/// or its text (`content`), exactly one of the two.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DefinedCommand {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub argument_hint: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allowed_tools: Vec<String>,
}

impl PluginSkills {
    /// A registration of one skills root and nothing else, as plugins
    /// registered before commands: the root is also the directory.
    pub fn root(root: PathBuf) -> Self {
        Self {
            dir: root.clone(),
            skills: vec![root],
            commands: Vec::new(),
            defined: Vec::new(),
            namespace: None,
        }
    }

    /// Whether it registers nothing.
    pub fn is_empty(&self) -> bool {
        self.skills.is_empty() && self.commands.is_empty() && self.defined.is_empty()
    }
}

/// Where an installation was acquired from. A Git source keeps the URL as the
/// user gave it, like `plugins.json`; replies project it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SkillInstallation {
    pub source: SkillInstallSource,
    /// The revision of the installed selection, in install order.
    pub revision: String,
    /// Source-relative Skill directories, in install order.
    pub skills: Vec<String>,
    #[serde(flatten)]
    pub extra: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum SkillInstallSource {
    Path {
        path: PathBuf,
    },
    Git {
        git: String,
        #[serde(rename = "ref", default, skip_serializing_if = "Option::is_none")]
        reference: Option<String>,
        commit: String,
    },
}

impl SkillInstallSource {
    /// The installation id a source gets when the caller names none: the last
    /// path component, so a credential-bearing and a clean URL of the same
    /// repository derive the same id.
    pub fn default_id(&self) -> String {
        let (value, git) = match self {
            Self::Path { path } => (path.to_string_lossy().into_owned(), false),
            Self::Git { git, .. } => (git.clone(), true),
        };
        let mut name = value
            .trim_end_matches(['/', '\\'])
            .rsplit(['/', '\\'])
            .next()
            .unwrap_or_default()
            .to_owned();
        if git && name.to_ascii_lowercase().ends_with(".git") {
            name.truncate(name.len() - 4);
        }
        let mut id: String = name
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() {
                    c.to_ascii_lowercase()
                } else if c == '_' || c == '-' {
                    c
                } else {
                    '-'
                }
            })
            .collect();
        id.truncate(64);
        let id = id.trim_matches('-');
        if id.is_empty() {
            "skills".into()
        } else {
            id.to_owned()
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum SkillSettingsError {
    #[error("Skill settings changed; read the current version before updating")]
    Conflict,
    #[error("invalid Skill settings: {0}")]
    Invalid(String),
    #[error("Skill settings operation cancelled")]
    Cancelled,
    #[error("Skill settings service is closed")]
    Closed,
    #[error("Skill settings: {0}")]
    Failed(String),
}

pub trait SkillSettings: Send + Sync + 'static {
    fn skills(
        &self,
        cancel: CancellationToken,
    ) -> BoxFuture<'_, Result<SkillSettingsSnapshot, SkillSettingsError>>;

    /// Change one ID while preserving other IDs and extension fields. A stale
    /// expected version conflicts even if the requested state already matches.
    fn update_skills(
        self: Arc<Self>,
        expected: SettingsVersion,
        id: String,
        enabled: bool,
        cancel: CancellationToken,
    ) -> BoxFuture<'static, Result<SettingsVersion, SkillSettingsError>>;

    /// Records `registration` as what `plugin` registered with the Skills
    /// catalog, or forgets the plugin when `registration` is `None`,
    /// preserving every other field. It applies to the current version,
    /// whatever it is.
    fn set_plugin(
        self: Arc<Self>,
        plugin: String,
        registration: Option<PluginSkills>,
        cancel: CancellationToken,
    ) -> BoxFuture<'static, Result<SettingsVersion, SkillSettingsError>>;

    /// Records the installation `id`, or forgets it when `installation` is
    /// `None`, preserving every other field. It applies to the current
    /// version, whatever it is.
    fn set_installation(
        self: Arc<Self>,
        id: String,
        installation: Option<SkillInstallation>,
        cancel: CancellationToken,
    ) -> BoxFuture<'static, Result<SettingsVersion, SkillSettingsError>>;
}

/// Storage port supplied to the catalog by its embedding host. A standalone
/// catalog plugin injects this service; a host mounting the catalog may pass it
/// privately without publishing a separate service or adapter plugin.
pub struct SkillSettingsHost(pub Arc<dyn SkillSettings>);
