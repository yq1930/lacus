//! PluginManager (docs/design/plugins/PluginManager.md): the plugin
//! configuration of a host, kept in `<home>/plugins.json`. It keeps no
//! runtime state: rows are rutis-loader's, content is its owners'. It
//! carries out a configuration change by giving the loader and the content
//! owners (SkillsCatalog, Mcp, Hooks, Lsp, PluginAgents) commands.
pub(crate) mod acquire;
mod management;
mod market;
mod record;
mod tools;

use crate::hooks_settings::HooksService;
use crate::lsp::LspService;
use crate::mcp::McpService;
use crate::methods::ManagementMethods;
use crate::plugin_agents::{PluginAgentSources, PluginAgentsService};
use crate::settings::{SettingsService, SourceDeclaration};
use acquire::PluginsDir;
use lacus_agent_capabilities::methods::{Interruption, MethodDecl, Progress, RpcError};
use lacus_agent_capabilities::skill_settings::PluginSkills;
use lacus_agent_capabilities::skills::{SkillIssue, SkillsCatalog};
use lacus_agent_runtime::{Names, PartRegistry, PartScope};
use market::MARKET_METHODS;
pub use record::Defaults;
use record::{Choice, Content, Definition, Installed, Kind, Manifest, Origin, Record, Source};
use rutis::Ctx;
use rutis::host::{BoxFuture, CtxHost, DynPlugin, Effect, Key, TypeKey};
use rutis_loader::report::{EntryInfo, EntryStatus};
use rutis_loader::{Loader, LoaderError, Patch, ServiceCatalog};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock},
};

/// The editable loader layer PluginManager's rows and overrides live in.
pub const LAYER: &str = "plugins";

/// A refused call: its wire code (A.2) and message.
#[derive(Debug)]
pub struct PluginError {
    pub code: &'static str,
    pub message: String,
}
impl PluginError {
    pub fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}
impl std::fmt::Display for PluginError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}
impl From<PluginError> for RpcError {
    fn from(error: PluginError) -> Self {
        RpcError::service(error.code, error.message)
    }
}

fn not_found(what: &str) -> PluginError {
    PluginError::new("plugin_not_found", format!("no plugin {what:?}"))
}

async fn read_manifest(
    dir: PathBuf,
    definition: Option<Definition>,
) -> Result<Manifest, PluginError> {
    acquire::spawn_blocking(move || match definition {
        Some(definition) => Manifest::read_defined(&dir, Some(&definition)),
        None => Manifest::read(&dir),
    })
    .await
}

/// The plugin a name uses (§2.2 `names.<name>.use`, resolved).
#[derive(Clone, Debug, PartialEq)]
enum Use {
    Builtin,
    Default,
    Installed(String),
}
impl Use {
    fn wire(&self) -> &str {
        match self {
            Use::Builtin => "builtin",
            Use::Default => "default",
            Use::Installed(id) => id,
        }
    }
}

/// The row id of the plugin a name uses, other than its built-in.
fn row_id(name: &str) -> String {
    format!("plugin:{name}")
}

/// The id a used plugin's own files are named by: its installed id, or a
/// default plugin's name.
fn own_id<'a>(name: &'a str, used: &'a Use) -> Option<&'a str> {
    match used {
        Use::Installed(id) => Some(id),
        Use::Default => Some(name),
        Use::Builtin => None,
    }
}

/// A Python plugin's package: its id with `-` as `_`.
fn python_package(id: &str) -> String {
    id.replace('-', "_")
}

/// A Claude Code plugin's Skill namespace: its name with whitespace and `:`
/// replaced by `-`.
fn namespace(name: &str) -> String {
    name.chars()
        .map(|c| {
            if c.is_whitespace() || c == ':' {
                '-'
            } else {
                c
            }
        })
        .collect()
}

/// The loader module of a plugin's code. A Python entry is
/// `py:<package>.<module>`, imported through the plugin's link under
/// `<home>/plugins/.python/` (§2.5); another entry is its file, which the
/// Node runtime loads.
fn module(id: &str, dir: &Path, code: &record::Code) -> String {
    if code.entry.extension().and_then(|e| e.to_str()) != Some("py") {
        return code.entry.to_string_lossy().into_owned();
    }
    let relative = code.entry.strip_prefix(dir).unwrap_or(&code.entry);
    let module: Vec<_> = relative
        .with_extension("")
        .components()
        .map(|part| part.as_os_str().to_string_lossy().into_owned())
        .collect();
    format!("py:{}.{}", python_package(id), module.join("."))
}

fn is_python(code: &record::Code) -> bool {
    code.entry.extension().and_then(|e| e.to_str()) == Some("py")
}

/// The configuration PluginManager works on; it outlives a generation of
/// its row. What the assembly settles after reading it is set once, before
/// the loader starts.
pub(crate) struct State {
    record_path: PathBuf,
    /// `<home>/plugin-markets.json` (§3.8): the marketplaces added.
    markets_path: PathBuf,
    dirs: PluginsDir,
    /// The canonical `pluginFiles` root, when the host has one.
    files: Option<PathBuf>,
    defaults: Defaults,
    /// The host's row-configuration patches by plugin name (§2.1),
    /// deep-merged over each manifest's `config`.
    configs: BTreeMap<String, Value>,
    record: Mutex<Record>,
    /// Content refusals PluginManager made itself, shared by the startup
    /// owners and every generation of its row (§3.7). In memory only.
    pub(crate) refusals: Arc<Mutex<BTreeMap<(String, Kind), String>>>,
    /// The built-in rows of the assembly.
    builtins: OnceLock<BTreeSet<String>>,
    /// The catalog the runtime started with (§4 `instanceNames`).
    catalog: OnceLock<ServiceCatalog>,
    /// Held while the layer is derived from the record and reconciled, so
    /// the layer reconciled last is derived from the latest record.
    applying: tokio::sync::Mutex<()>,
    /// Held by every marketplace change, so changes run one at a time.
    markets_lock: tokio::sync::Mutex<()>,
    /// Held by plugin install/update/remove mutations to prevent concurrent
    /// directory deletion races.
    plugins_lock: tokio::sync::Mutex<()>,
}

/// The `plugins` layer startup reconciles with (§3.1).
pub(crate) struct StartupLayer {
    pub patches: Vec<Patch>,
    /// Built-in rows that are off: startup does not require them.
    pub off: Vec<String>,
    /// Rows of locked default plugins: startup requires them.
    pub locked: Vec<String>,
}

impl State {
    /// Startup (§3.1), first part: reads `plugins.json` and the default
    /// configuration file, and registers the `instanceNames` and process
    /// names of the plugins that may be used with the catalog. `home` is
    /// canonical.
    pub fn read(
        home: &Path,
        files: Option<&Path>,
        defaults: Option<&Path>,
        configs: &BTreeMap<String, Value>,
        catalog: &mut ServiceCatalog,
    ) -> Result<Arc<Self>, String> {
        let record_path = home.join("plugins.json");
        let record = Record::read(&record_path).map_err(|e| e.to_string())?;
        let mut defaults = match defaults {
            Some(path) => Defaults::read(path)?,
            None => Defaults::default(),
        };
        for (name, dir) in &mut defaults.plugins {
            *dir = std::fs::canonicalize(&*dir)
                .map_err(|error| format!("default plugin {name} at {}: {error}", dir.display()))?;
        }
        let none = BTreeSet::new();
        for name in names(&record, &defaults, &none) {
            let dir = using(&record, &defaults, &none, &name)
                .and_then(|used| dir_of(&record, &defaults, &name, &used));
            if let Some(Ok(Manifest {
                code: Some(code), ..
            })) = dir
                .as_ref()
                .map(|(dir, definition)| Manifest::read_defined(dir, definition.as_ref()))
            {
                register_names(catalog, &code);
            }
        }
        Ok(Arc::new(Self {
            record_path,
            markets_path: home.join("plugin-markets.json"),
            dirs: PluginsDir::new(home),
            files: files.map(Path::to_owned),
            defaults,
            configs: configs.clone(),
            record: Mutex::new(record),
            refusals: Arc::new(Mutex::new(BTreeMap::new())),
            builtins: OnceLock::new(),
            catalog: OnceLock::new(),
            applying: tokio::sync::Mutex::new(()),
            markets_lock: tokio::sync::Mutex::new(()),
            plugins_lock: tokio::sync::Mutex::new(()),
        }))
    }

    /// Startup, second part, once the assembly's rows are known: the
    /// initial `plugins` layer, the built-in rows that are off, and the rows
    /// of locked default plugins, which startup requires as it does the
    /// built-in rows. Locked names must have a plugin.
    pub fn layer(
        &self,
        builtins: BTreeSet<String>,
        catalog: ServiceCatalog,
    ) -> Result<StartupLayer, String> {
        let mut locked_rows = Vec::new();
        for name in &self.defaults.locked {
            if self.defaults.plugins.contains_key(name) && !builtins.contains(name) {
                locked_rows.push(row_id(name));
            } else if !builtins.contains(name) {
                return Err(format!("locked plugin {name} is not part of this build"));
            }
        }
        let _ = self.builtins.set(builtins);
        let _ = self.catalog.set(catalog);
        let record = self.record.lock().unwrap().clone();
        // The content startup that follows reads every manifest again and
        // withdraws there (§3.1), so the unreadable ids are not needed here.
        let (patches, off, _) = self.derive(&record);
        Ok(StartupLayer {
            patches,
            off,
            locked: locked_rows,
        })
    }

    /// The row configuration of the plugin `name` uses: the manifest's
    /// `config` with the host's patch for that name deep-merged over it
    /// (§2.1).
    fn config_of(&self, name: &str, config: &Value) -> Value {
        let mut config = config.clone();
        if let Some(patch) = self.configs.get(name) {
            merge(&mut config, patch);
        }
        config
    }

    /// The `plugins` layer `record` implies (§3): a row for each name that
    /// uses a default or installed plugin with code, and each built-in row
    /// whose name is off or uses another plugin turned off; with those
    /// built-in names and the ids of the used plugins whose manifest cannot
    /// be read.
    fn derive(&self, record: &Record) -> (Vec<Patch>, Vec<String>, Vec<String>) {
        let builtins = self.builtins.get().expect("set at startup");
        let catalog = self.catalog.get().expect("set at startup");
        let mut rows = Vec::new();
        let mut patches = Vec::new();
        let mut off = Vec::new();
        let mut unreadable = Vec::new();
        for name in names(record, &self.defaults, builtins) {
            let used = using(record, &self.defaults, builtins, &name);
            if builtins.contains(&name) && used != Some(Use::Builtin) {
                patches.push(Patch {
                    id: Some(name.clone()),
                    overrides: [("disabled".to_owned(), Value::Bool(true))]
                        .into_iter()
                        .collect(),
                    ..Default::default()
                });
                off.push(name.clone());
            }
            let Some((dir, definition)) = used
                .as_ref()
                .and_then(|used| dir_of(record, &self.defaults, &name, used))
            else {
                continue;
            };
            match Manifest::read_defined(&dir, definition.as_ref()) {
                Ok(Manifest {
                    code: Some(code), ..
                }) if missing_instance_names(catalog, &code).is_empty() => {
                    let used = used.as_ref().expect("a plugin in use");
                    self.provide_data_dir(&name, used);
                    let id = own_id(&name, used).expect("not a built-in");
                    if is_python(&code)
                        && let Err(error) = self.dirs.python_link(&python_package(id), &dir)
                    {
                        tracing::warn!(%name, %error, "Python plugin link refused");
                    }
                    let config = self.config_of(&name, &code.config);
                    rows.push(row_value(&name, id, &dir, &code, config));
                }
                Ok(_) => {}
                Err(error) => {
                    tracing::warn!(%name, %error, "plugin manifest unreadable");
                    if let Some(plugin) = used.as_ref().and_then(|used| own_id(&name, used)) {
                        unreadable.push(plugin.to_owned());
                    }
                }
            }
        }
        patches.insert(
            0,
            Patch {
                insert: Some(rows),
                ..Default::default()
            },
        );
        (patches, off, unreadable)
    }
}
impl State {
    /// Startup (§3.1), last part, once the process rows are up: brings every
    /// content owner to the record.
    pub(crate) async fn startup_content(&self, owners: &Owners) {
        self.reconcile_content(owners, &CONTENT).await;
    }

    /// Brings what the present owners hold of `kinds` to the record (§3.7):
    /// registers the content of every plugin in use and withdraws it for
    /// every other plugin id an owner holds. Turning an owner's name on calls
    /// it for that owner's kind.
    async fn reconcile_content(&self, owners: &Owners, kinds: &[Kind]) {
        let record = self.record.lock().unwrap().clone();
        let builtins = self.builtins.get().expect("set at startup");
        let mut in_use = BTreeSet::new();
        for name in names(&record, &self.defaults, builtins) {
            let Some(used @ (Use::Default | Use::Installed(_))) =
                using(&record, &self.defaults, builtins, &name)
            else {
                continue;
            };
            let Some((dir, definition)) = dir_of(&record, &self.defaults, &name, &used) else {
                continue;
            };
            let plugin = own_id(&name, &used).expect("not a built-in").to_owned();
            match read_manifest(dir.clone(), definition.clone()).await {
                Ok(manifest) => {
                    let mut outcome = Outcome::default();
                    owners
                        .register(&plugin, &dir, &manifest, kinds, &mut outcome)
                        .await;
                    log_refused(&plugin, &outcome);
                    in_use.insert(plugin);
                }
                Err(error) => {
                    tracing::warn!(%name, %error, "plugin manifest unreadable");
                    owners.withdraw(&plugin, kinds).await;
                }
            }
        }
        for plugin in owners.held(kinds).await {
            if !in_use.contains(&plugin) {
                owners.withdraw(&plugin, kinds).await;
            }
        }
    }

    /// A plugin with code that is turned on gets `<pluginFiles root>/<id>/`
    /// (§2.1): its installed id, or a default plugin's name. It is created
    /// if missing and never deleted. An existing entry is used only if it
    /// is a directory, not a symbolic link, inside the root.
    fn provide_data_dir(&self, name: &str, used: &Use) {
        let (Some(root), Some(id)) = (&self.files, own_id(name, used)) else {
            return;
        };
        if let Err(error) = acquire::check_id(id) {
            tracing::warn!(%name, %error, "no plugin data directory");
            return;
        }
        let dir = root.join(id);
        let result = match std::fs::symlink_metadata(&dir) {
            Ok(meta) if meta.is_dir() && !meta.file_type().is_symlink() => {
                match std::fs::canonicalize(&dir) {
                    Ok(resolved) if resolved == dir => Ok(()),
                    _ => Err("it leaves the plugin files root".to_owned()),
                }
            }
            Ok(_) => Err("it exists and is not a directory".to_owned()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                private_dir(&dir).map_err(|error| error.to_string())
            }
            Err(error) => Err(error.to_string()),
        };
        if let Err(error) = result {
            tracing::warn!(dir = %dir.display(), %error, "plugin data directory refused");
        }
    }
}

/// Creates one directory (not its parents), owner-only on Unix.
fn private_dir(dir: &Path) -> std::io::Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(dir)
}

fn register_names(catalog: &mut ServiceCatalog, code: &record::Code) {
    for (service, group) in &code.instance_names {
        if matches!(
            lacus_agent_runtime::names::registered_key(catalog, service),
            Err(LoaderError::UnknownService(_))
        ) {
            catalog.register_shared_instance(service, group.as_str().unwrap_or_default());
        }
    }
    for service in code.provides.keys() {
        if let Err(LoaderError::UnknownService(_)) =
            lacus_agent_runtime::names::registered_key(catalog, service)
        {
            catalog.register_shared(service);
        }
    }
}

/// `instanceNames` the running catalog does not hold in their group.
fn missing_instance_names(catalog: &ServiceCatalog, code: &record::Code) -> Vec<String> {
    code.instance_names
        .iter()
        .filter(|(service, group)| {
            !matches!(
                lacus_agent_runtime::names::registered_key(catalog, service),
                Err(LoaderError::OutsideInstance { group: held, .. }) if Some(held.as_str()) == group.as_str()
            )
        })
        .map(|(service, _)| service.clone())
        .collect()
}

/// Deep-merges `patch` into `value`: objects merge member by member, and
/// every other value is replaced.
fn merge(value: &mut Value, patch: &Value) {
    match (value, patch) {
        (Value::Object(value), Value::Object(patch)) => {
            for (key, member) in patch {
                match value.get_mut(key) {
                    Some(existing) => merge(existing, member),
                    None => {
                        value.insert(key.clone(), member.clone());
                    }
                }
            }
        }
        (value, patch) => *value = patch.clone(),
    }
}

fn row_value(name: &str, id: &str, dir: &Path, code: &record::Code, config: Value) -> Value {
    json!({
        "id": row_id(name),
        "name": module(id, dir, code),
        "inject": code.inject,
        "config": config,
    })
}

/// Every name PluginManager knows: built-in, default, installed, chosen.
fn names(record: &Record, defaults: &Defaults, builtins: &BTreeSet<String>) -> BTreeSet<String> {
    builtins
        .iter()
        .chain(defaults.plugins.keys())
        .chain(record.installed.iter().map(|entry| &entry.name))
        .chain(record.names.keys())
        .cloned()
        .collect()
}

/// The plugin name shipped with: its built-in, else its default plugin.
fn shipped(defaults: &Defaults, builtins: &BTreeSet<String>, name: &str) -> Option<Use> {
    if builtins.contains(name) {
        Some(Use::Builtin)
    } else if defaults.plugins.contains_key(name) {
        Some(Use::Default)
    } else {
        None
    }
}

/// The plugin `name` uses; `None` when it is off or uses nothing. A locked
/// name always uses what it was shipped with.
fn using(
    record: &Record,
    defaults: &Defaults,
    builtins: &BTreeSet<String>,
    name: &str,
) -> Option<Use> {
    if defaults.locked.iter().any(|locked| locked == name) {
        return shipped(defaults, builtins, name);
    }
    let choice = record.names.get(name).cloned().unwrap_or_default();
    if choice.off {
        return None;
    }
    match choice.use_.as_deref() {
        None => shipped(defaults, builtins, name),
        Some("builtin") => builtins.contains(name).then_some(Use::Builtin),
        Some("default") => {
            if defaults.plugins.contains_key(name) {
                Some(Use::Default)
            } else {
                builtins.contains(name).then_some(Use::Builtin)
            }
        }
        Some(id) => record
            .installed(id)
            .filter(|entry| entry.name == name)
            .map(|_| Use::Installed(id.to_owned())),
    }
}

/// The directory a used plugin is in, with the marketplace entry's
/// definition recorded for it (§2.6).
fn dir_of(
    record: &Record,
    defaults: &Defaults,
    name: &str,
    used: &Use,
) -> Option<(PathBuf, Option<Definition>)> {
    match used {
        Use::Builtin => None,
        Use::Default => defaults.plugins.get(name).cloned().map(|dir| (dir, None)),
        Use::Installed(id) => record
            .installed(id)
            .map(|entry| (entry.dir.clone(), entry.definition.clone())),
    }
}

/// What a command's loader and owner steps came to (A.1 results).
#[derive(Default)]
struct Outcome {
    status: Option<Value>,
    skipped: Vec<Kind>,
    /// Content an owner refused or PluginManager could not read, by kind.
    refused: Vec<Refusal>,
    restart_required: bool,
}
impl Outcome {
    fn into_map(self) -> Map<String, Value> {
        let mut map = self
            .status
            .and_then(|s| s.as_object().cloned())
            .unwrap_or_default();
        if !self.skipped.is_empty() {
            map.insert("skipped".into(), json!(self.skipped));
        }
        if !self.refused.is_empty() {
            map.insert("refused".into(), json!(refused_entries(&self.refused)));
        }
        if self.restart_required {
            map.insert("restartRequired".into(), json!(true));
        }
        map
    }
}

/// What a name used before and after a change of the record.
struct Change {
    before: Option<Use>,
    after: Option<Use>,
}

/// Logs each content refusal of a reconcile at `warn` (§3.7), with the
/// plugin id, the kind and the error.
fn log_refused(plugin: &str, outcome: &Outcome) {
    for (kind, error) in &outcome.refused {
        // The kind's name as the replies show it: its `Serialize`, the one
        // place the names are written.
        let name = serde_json::to_value(kind).unwrap_or_default();
        tracing::warn!(
            %plugin,
            kind = name.as_str().unwrap_or_default(),
            %error,
            "plugin content refused",
        );
    }
}

/// The operations of one PluginManager generation.
#[derive(Clone)]
pub(crate) struct Manager {
    state: Arc<State>,
    loader: Arc<Loader>,
    ctx: Ctx,
    runtimes: Key<crate::runtime_manager::RuntimeService>,
    owners: Owners,
    settings: Key<SettingsService>,
}

/// The content owners, read only if present (§1): an absent owner skips
/// only its kind of content.
#[derive(Clone)]
pub(crate) struct Owners {
    ctx: Ctx,
    skills: Key<SkillsCatalog>,
    mcp: Key<McpService>,
    hooks: Key<HooksService>,
    lsp: Key<LspService>,
    agents: Key<PluginAgentsService>,
    /// Content refusals PluginManager made itself, by plugin id and kind
    /// (§3.7). In memory only.
    refusals: Arc<Mutex<BTreeMap<(String, Kind), String>>>,
}

/// The row names of the content owners and the kind each takes.
const OWNERS: [(&str, Kind); 5] = [
    ("SkillsCatalog", Kind::Skills),
    ("Mcp", Kind::Mcp),
    ("HooksSettings", Kind::Hooks),
    ("lsp", Kind::Lsp),
    ("PluginAgents", Kind::Agents),
];

/// A content refusal: the kind and the error it came with (§3.7).
type Refusal = (Kind, String);

/// What a reply's or `plugin.list`'s `refused` holds (A.1): `{kind, error}`.
fn refused_entries(refusals: &[Refusal]) -> Vec<Value> {
    refusals
        .iter()
        .map(|(kind, error)| json!({"kind": kind, "error": error}))
        .collect()
}

fn refused(kind: Kind, error: impl std::fmt::Display) -> Refusal {
    (kind, error.to_string())
}

/// A plugin's JSON content document of `kind` (§3.7): the one read and
/// parse for every kind whose owner takes one. The error names the file. A
/// Claude Code plugin's document is brought to Lacus's shape (§2.6).
fn read_content(
    manifest: &Manifest,
    kind: Kind,
    content: &Content,
    dir: &Path,
) -> Result<Value, String> {
    let mut document = content.read()?;
    if manifest.claude {
        match kind {
            Kind::Mcp => claude_mcp(&mut document, dir),
            Kind::Hooks => claude_hooks(&mut document),
            Kind::Code | Kind::Skills | Kind::Lsp | Kind::Agents => {}
        }
    }
    Ok(document)
}

/// The variable a Claude Code plugin names its own directory with.
const CLAUDE_ROOT: &str = "${CLAUDE_PLUGIN_ROOT}";

/// A Claude Code `.mcp.json` may list its servers without the `mcpServers`
/// member, and names its directory `${CLAUDE_PLUGIN_ROOT}`: the servers get
/// the member, the variable the directory, and a `cwd` under it the same
/// place relative to the directory, where stdio entries run.
fn claude_mcp(document: &mut Value, dir: &Path) {
    if let Value::Object(fields) = document
        && !fields.contains_key("mcpServers")
    {
        *document = json!({"mcpServers": std::mem::take(fields)});
    }
    if let Some(Value::Object(servers)) = document.get_mut("mcpServers") {
        for server in servers.values_mut().filter_map(Value::as_object_mut) {
            let Some(rest) = server
                .get("cwd")
                .and_then(Value::as_str)
                .and_then(|cwd| cwd.strip_prefix(CLAUDE_ROOT))
            else {
                continue;
            };
            let rest = rest.trim_start_matches('/').to_owned();
            if rest.is_empty() {
                server.remove("cwd");
            } else {
                server.insert("cwd".into(), json!(rest));
            }
        }
    }
    replace_root(document, &dir.to_string_lossy());
}

fn replace_root(value: &mut Value, root: &str) {
    match value {
        Value::String(text) if text.contains(CLAUDE_ROOT) => {
            *text = text.replace(CLAUDE_ROOT, root);
        }
        Value::Array(items) => items.iter_mut().for_each(|item| replace_root(item, root)),
        Value::Object(fields) => fields
            .values_mut()
            .for_each(|item| replace_root(item, root)),
        _ => {}
    }
}

/// What a Claude Code plugin's hook command runs after: the variables its
/// commands and scripts read, from the ones Lacus sets (Hooks A.3).
const CLAUDE_HOOK_ENV: &str =
    "export CLAUDE_PLUGIN_ROOT=\"$LACUS_PLUGIN_ROOT\" CLAUDE_PROJECT_DIR=\"$LACUS_PROJECT_DIR\"; ";

/// Claude Code hook commands and their scripts read `CLAUDE_PLUGIN_ROOT`
/// and `CLAUDE_PROJECT_DIR`, which Lacus does not set (Hooks G.2): a
/// Claude Code plugin's commands export them first. The command as written
/// stays the Windows command when the plugin gives none, as `export` is a
/// POSIX shell's.
fn claude_hooks(document: &mut Value) {
    let Some(Value::Object(events)) = document.get_mut("hooks") else {
        return;
    };
    for group in events
        .values_mut()
        .filter_map(Value::as_array_mut)
        .flatten()
    {
        let Some(handlers) = group.get_mut("hooks").and_then(Value::as_array_mut) else {
            continue;
        };
        for handler in handlers.iter_mut().filter_map(Value::as_object_mut) {
            let Some(command) = handler.get("command").and_then(Value::as_str) else {
                continue;
            };
            let command = command.to_owned();
            handler
                .entry("commandWindows")
                .or_insert_with(|| json!(command));
            handler.insert(
                "command".into(),
                json!(format!("{CLAUDE_HOOK_ENV}{command}")),
            );
        }
    }
}

fn skill_issues(issues: Vec<SkillIssue>) -> Option<String> {
    let issues: Vec<String> = issues
        .into_iter()
        .map(|issue| match issue {
            SkillIssue::InvalidManifest { path, reason }
            | SkillIssue::Unreadable { path, reason } => format!("{}: {reason}", path.display()),
            SkillIssue::RootUnreadable { root, reason } => {
                format!("{}: {reason}", root.display())
            }
            SkillIssue::ScanLimitReached { root } => {
                format!("{}: Skill scan limit reached", root.display())
            }
        })
        .collect();
    (!issues.is_empty()).then(|| issues.join("; "))
}

impl Owners {
    /// The owners as `ctx` reads them, keyed from `names`, keeping their
    /// refusals in `refusals`.
    pub fn new(
        ctx: Ctx,
        names: &Names<'_>,
        refusals: Arc<Mutex<BTreeMap<(String, Kind), String>>>,
    ) -> rutis::Result<Self> {
        Ok(Self {
            ctx,
            skills: names.key()?,
            mcp: names.key()?,
            hooks: names.key()?,
            lsp: names.key()?,
            agents: names.key()?,
            refusals,
        })
    }

    /// The plugin ids the present owners hold content of `kinds` for.
    async fn held(&self, kinds: &[Kind]) -> BTreeSet<String> {
        let mut held = BTreeSet::new();
        if kinds.contains(&Kind::Skills)
            && let Some(catalog) = self.ctx.get_at(&self.skills)
        {
            match catalog.plugins().await {
                Ok(plugins) => held.extend(plugins),
                Err(error) => tracing::warn!(%error, "Skills plugin roots unreadable"),
            }
        }
        if kinds.contains(&Kind::Mcp)
            && let Some(mcp) = self.ctx.get_at(&self.mcp)
        {
            match mcp.plugins(&self.ctx.cancellation_token()).await {
                Ok(plugins) => held.extend(plugins),
                Err(error) => tracing::warn!(%error, "MCP plugin documents unreadable"),
            }
        }
        if kinds.contains(&Kind::Hooks)
            && let Some(hooks) = self.ctx.get_at(&self.hooks)
        {
            match hooks.plugins(&self.ctx.cancellation_token()).await {
                Ok(plugins) => held.extend(plugins),
                Err(error) => tracing::warn!(%error, "Hooks plugin documents unreadable"),
            }
        }
        if kinds.contains(&Kind::Lsp)
            && let Some(lsp) = self.ctx.get_at(&self.lsp)
        {
            match lsp.plugins(&self.ctx.cancellation_token()).await {
                Ok(plugins) => held.extend(plugins),
                Err(error) => tracing::warn!(%error, "Language server plugin documents unreadable"),
            }
        }
        if kinds.contains(&Kind::Agents)
            && let Some(agents) = self.ctx.get_at(&self.agents)
        {
            match agents.plugins(&self.ctx.cancellation_token()).await {
                Ok(plugins) => held.extend(plugins),
                Err(error) => tracing::warn!(%error, "Plugin agent documents unreadable"),
            }
        }
        held
    }

    /// Registers each content kind `manifest` carries with its owner, and
    /// withdraws the kinds it does not carry (§3.7). `kinds` limits the
    /// owners called.
    async fn register(
        &self,
        plugin: &str,
        dir: &Path,
        manifest: &Manifest,
        kinds: &[Kind],
        outcome: &mut Outcome,
    ) {
        let cancel = self.ctx.cancellation_token();
        if kinds.contains(&Kind::Skills) {
            match (self.ctx.get_at(&self.skills), manifest.has_skills()) {
                (None, true) => outcome.skipped.push(Kind::Skills),
                (None, false) => {}
                (Some(catalog), true) => {
                    let registration = PluginSkills {
                        dir: dir.to_owned(),
                        skills: manifest.skills.clone(),
                        commands: manifest.commands.clone(),
                        defined: manifest.defined.clone(),
                        namespace: manifest.claude.then(|| namespace(&manifest.name)),
                    };
                    match catalog.register_plugin(plugin, registration).await {
                        Ok(issues) => {
                            if let Some(error) = skill_issues(issues) {
                                outcome.refused.push(refused(Kind::Skills, error));
                            }
                        }
                        Err(error) => outcome.refused.push(refused(Kind::Skills, error)),
                    }
                }
                (Some(catalog), false) => {
                    if let Err(error) = catalog.withdraw_plugin(plugin).await {
                        tracing::warn!(%plugin, %error, "Skills withdrawal refused");
                    }
                }
            }
        }
        if kinds.contains(&Kind::Mcp) {
            // Only a failed read keeps PluginManager's refusal of the kind.
            // Every other outcome clears it: the document read and handed
            // over, the kind not carried by the manifest, and the kind
            // skipped because its owner is absent, which read nothing
            // (§3.7).
            self.clear_refusal(plugin, Kind::Mcp);
            match (self.ctx.get_at(&self.mcp), &manifest.mcp) {
                (None, Some(_)) => outcome.skipped.push(Kind::Mcp),
                (None, None) => {}
                (Some(mcp), Some(content)) => match read_content(manifest, Kind::Mcp, content, dir)
                {
                    Ok(document) => {
                        if let Err(error) = mcp
                            .register_plugin(plugin.into(), dir.into(), document, &cancel)
                            .await
                        {
                            outcome.refused.push(refused(Kind::Mcp, error.to_string()));
                        }
                    }
                    Err(error) => {
                        let _ = mcp.withdraw_plugin(plugin.into(), &cancel).await;
                        self.keep_refusal(plugin, Kind::Mcp, &error);
                        outcome.refused.push(refused(Kind::Mcp, error));
                    }
                },
                (Some(mcp), None) => {
                    if let Err(error) = mcp.withdraw_plugin(plugin.into(), &cancel).await {
                        tracing::warn!(%plugin, %error, "MCP withdrawal refused");
                    }
                }
            }
        }
        if kinds.contains(&Kind::Hooks) {
            // Only a failed read keeps PluginManager's refusal of the kind.
            // Every other outcome clears it: the document read and handed
            // over, the kind not carried by the manifest, and the kind
            // skipped because its owner is absent, which read nothing
            // (§3.7).
            self.clear_refusal(plugin, Kind::Hooks);
            match (self.ctx.get_at(&self.hooks), &manifest.hooks) {
                (None, Some(_)) => outcome.skipped.push(Kind::Hooks),
                (None, None) => {}
                (Some(hooks), Some(content)) => {
                    match read_content(manifest, Kind::Hooks, content, dir) {
                        Ok(document) => {
                            if let Err(error) = hooks
                                .register_plugin(plugin.into(), dir.into(), document, &cancel)
                                .await
                            {
                                outcome
                                    .refused
                                    .push(refused(Kind::Hooks, error.to_string()));
                            }
                        }
                        Err(error) => {
                            let _ = hooks.withdraw_plugin(plugin.into(), &cancel).await;
                            self.keep_refusal(plugin, Kind::Hooks, &error);
                            outcome.refused.push(refused(Kind::Hooks, error));
                        }
                    }
                }
                (Some(hooks), None) => {
                    if let Err(error) = hooks.withdraw_plugin(plugin.into(), &cancel).await {
                        tracing::warn!(%plugin, %error, "Hooks withdrawal refused");
                    }
                }
            }
        }
        if kinds.contains(&Kind::Lsp) {
            // Only a failed read keeps PluginManager's refusal of the kind.
            // Every other outcome clears it: the document read and handed
            // over, the kind not carried by the manifest, and the kind
            // skipped because its owner is absent, which read nothing
            // (§3.7).
            self.clear_refusal(plugin, Kind::Lsp);
            match (self.ctx.get_at(&self.lsp), &manifest.lsp) {
                (None, Some(_)) => outcome.skipped.push(Kind::Lsp),
                (None, None) => {}
                (Some(lsp), Some(content)) => {
                    match read_content(manifest, Kind::Lsp, content, dir) {
                        Ok(document) => {
                            if let Err(error) = lsp
                                .register_plugin(plugin.into(), dir.into(), document, &cancel)
                                .await
                            {
                                outcome.refused.push(refused(Kind::Lsp, error.to_string()));
                            }
                        }
                        Err(error) => {
                            let _ = lsp.withdraw_plugin(plugin.into(), &cancel).await;
                            self.keep_refusal(plugin, Kind::Lsp, &error);
                            outcome.refused.push(refused(Kind::Lsp, error));
                        }
                    }
                }
                (Some(lsp), None) => {
                    if let Err(error) = lsp.withdraw_plugin(plugin.into(), &cancel).await {
                        tracing::warn!(%plugin, %error, "LSP withdrawal refused");
                    }
                }
            }
        }
        if kinds.contains(&Kind::Agents) {
            match (self.ctx.get_at(&self.agents), manifest.agents.is_empty()) {
                (None, false) => outcome.skipped.push(Kind::Agents),
                (None, true) => {}
                (Some(agents), false) => {
                    let sources = PluginAgentSources {
                        dir: dir.to_owned(),
                        sources: manifest.agents.clone(),
                        namespace: namespace(&manifest.name),
                    };
                    match agents
                        .register_plugin(plugin.into(), sources, &cancel)
                        .await
                    {
                        Ok(issues) if issues.is_empty() => {}
                        Ok(issues) => outcome
                            .refused
                            .push(refused(Kind::Agents, issues.join("; "))),
                        Err(error) => outcome.refused.push(refused(Kind::Agents, error)),
                    }
                }
                (Some(agents), true) => {
                    if let Err(error) = agents.withdraw_plugin(plugin.into(), &cancel).await {
                        tracing::warn!(%plugin, %error, "Plugin agents withdrawal refused");
                    }
                }
            }
        }
    }

    /// Withdraws `plugin`'s content of `kinds` from each present owner, and
    /// the refusals that go with it.
    async fn withdraw(&self, plugin: &str, kinds: &[Kind]) {
        for kind in kinds {
            self.clear_refusal(plugin, *kind);
        }
        let cancel = self.ctx.cancellation_token();
        if kinds.contains(&Kind::Skills)
            && let Some(catalog) = self.ctx.get_at(&self.skills)
            && let Err(error) = catalog.withdraw_plugin(plugin).await
        {
            tracing::warn!(%plugin, %error, "Skills withdrawal refused");
        }
        if kinds.contains(&Kind::Mcp)
            && let Some(mcp) = self.ctx.get_at(&self.mcp)
            && let Err(error) = mcp.withdraw_plugin(plugin.into(), &cancel).await
        {
            tracing::warn!(%plugin, %error, "MCP withdrawal refused");
        }
        if kinds.contains(&Kind::Hooks)
            && let Some(hooks) = self.ctx.get_at(&self.hooks)
            && let Err(error) = hooks.withdraw_plugin(plugin.into(), &cancel).await
        {
            tracing::warn!(%plugin, %error, "Hooks withdrawal refused");
        }
        if kinds.contains(&Kind::Lsp)
            && let Some(lsp) = self.ctx.get_at(&self.lsp)
            && let Err(error) = lsp.withdraw_plugin(plugin.into(), &cancel).await
        {
            tracing::warn!(%plugin, %error, "LSP withdrawal refused");
        }
        if kinds.contains(&Kind::Agents)
            && let Some(agents) = self.ctx.get_at(&self.agents)
            && let Err(error) = agents.withdraw_plugin(plugin.into(), &cancel).await
        {
            tracing::warn!(%plugin, %error, "Plugin agents withdrawal refused");
        }
    }

    /// PluginManager's own refusal of `kind` for `plugin` (§3.7).
    fn keep_refusal(&self, plugin: &str, kind: Kind, error: &str) {
        self.refusals
            .lock()
            .unwrap()
            .insert((plugin.to_owned(), kind), error.to_owned());
    }

    /// Drops PluginManager's refusal of `kind` for `plugin`: its document
    /// was handed over, the kind was withdrawn, or the plugin was removed.
    fn clear_refusal(&self, plugin: &str, kind: Kind) {
        self.refusals
            .lock()
            .unwrap()
            .remove(&(plugin.to_owned(), kind));
    }

    /// What is refused for `plugin` now (§3.7): PluginManager's own refusal
    /// of a kind it could not read, else what that kind's owner reports.
    /// Nothing for a kind whose owner is absent, as turning it off runs no
    /// `register`: its content is not there to be refused.
    async fn refused(&self, plugin: &str, manifest: &Manifest) -> Vec<Refusal> {
        let mut found = Vec::new();
        if manifest.has_skills()
            && let Some(catalog) = self.ctx.get_at(&self.skills)
        {
            match catalog.plugin_issues(plugin).await {
                Ok(issues) => found.extend(skill_issues(issues).map(|e| refused(Kind::Skills, e))),
                Err(error) => found.push(refused(Kind::Skills, error)),
            }
        }
        if manifest.mcp.is_some()
            && let Some(mcp) = self.ctx.get_at(&self.mcp)
        {
            let error = self
                .refusals
                .lock()
                .unwrap()
                .get(&(plugin.to_owned(), Kind::Mcp))
                .cloned()
                .or_else(|| mcp.plugin_refusal(plugin));
            if let Some(error) = error {
                found.push(refused(Kind::Mcp, error));
            }
        }
        if manifest.hooks.is_some()
            && let Some(hooks) = self.ctx.get_at(&self.hooks)
        {
            let error = self
                .refusals
                .lock()
                .unwrap()
                .get(&(plugin.to_owned(), Kind::Hooks))
                .cloned()
                .or_else(|| hooks.plugin_refusal(plugin));
            if let Some(error) = error {
                found.push(refused(Kind::Hooks, error));
            }
        }
        if manifest.lsp.is_some()
            && let Some(lsp) = self.ctx.get_at(&self.lsp)
        {
            let error = self
                .refusals
                .lock()
                .unwrap()
                .get(&(plugin.to_owned(), Kind::Lsp))
                .cloned()
                .or_else(|| lsp.plugin_refusal(plugin));
            if let Some(error) = error {
                found.push(refused(Kind::Lsp, error));
            }
        }
        if !manifest.agents.is_empty()
            && let Some(agents) = self.ctx.get_at(&self.agents)
            && let Some(error) = agents.plugin_refusal(plugin)
        {
            found.push(refused(Kind::Agents, error));
        }
        found
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct InstallParams {
    source: SourceParams,
    id: Option<String>,
    enable: Option<bool>,
}
#[derive(Deserialize)]
#[serde(untagged, deny_unknown_fields)]
enum SourceParams {
    Path {
        path: PathBuf,
    },
    Git {
        git: String,
        #[serde(rename = "ref")]
        reference: Option<String>,
    },
    Market {
        market: String,
        plugin: String,
    },
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NameParams {
    name: String,
    #[serde(rename = "use")]
    use_: Option<String>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct IdParams {
    id: String,
    #[serde(rename = "ref")]
    reference: Option<String>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Empty {}

fn decode<T: for<'de> Deserialize<'de>>(params: Value) -> Result<T, PluginError> {
    serde_json::from_value(params)
        .map_err(|error| PluginError::new("invalid_params", error.to_string()))
}

/// The methods of the `plugin` namespace (A.1), shared with the tools.
pub(crate) const METHODS: [&str; 7] = [
    "plugin.list",
    "plugin.install",
    "plugin.enable",
    "plugin.disable",
    "plugin.reload",
    "plugin.update",
    "plugin.remove",
];

impl Manager {
    fn builtins(&self) -> &BTreeSet<String> {
        self.state
            .builtins
            .get()
            .expect("built-in rows are set before the loader starts")
    }

    fn locked(&self, name: &str) -> bool {
        self.state
            .defaults
            .locked
            .iter()
            .any(|locked| locked == name)
    }

    fn using(&self, record: &Record, name: &str) -> Option<Use> {
        using(record, &self.state.defaults, self.builtins(), name)
    }

    fn shipped(&self, name: &str) -> Option<Use> {
        shipped(&self.state.defaults, self.builtins(), name)
    }

    /// Changes the in-memory record with `change`, writes it, and returns
    /// `change`'s value and what the name uses before and afterwards. A
    /// failed write leaves the table as it was.
    fn commit<T>(
        &self,
        name: impl Fn(&Record, &T) -> String,
        change: impl FnOnce(&mut Record) -> Result<T, PluginError>,
    ) -> Result<(T, Change), PluginError> {
        let mut record = self.state.record.lock().unwrap();
        let mut next = record.clone();
        let value = change(&mut next)?;
        let name = name(&next, &value);
        let change = Change {
            before: self.using(&record, &name),
            after: self.using(&next, &name),
        };
        next.write(&self.state.record_path).map_err(|error| {
            PluginError::new("acquire_failed", format!("plugins.json: {error}"))
        })?;
        *record = next;
        Ok((value, change))
    }

    pub async fn call(
        &self,
        method: &str,
        params: Value,
        progress: Option<&Progress>,
    ) -> Result<Value, PluginError> {
        let phase = |phase: &str| {
            if let Some(progress) = progress {
                progress.send(json!({"phase": phase}));
            }
        };
        match method {
            "plugin.list" => {
                let Empty {} = decode(params)?;
                Ok(self.list().await)
            }
            "plugin.install" => self.install(decode(params)?, &phase).await,
            "plugin.enable" => self.enable(decode(params)?).await,
            "plugin.disable" => {
                let NameParams { name, use_: None } = decode(params)? else {
                    return Err(PluginError::new("invalid_params", "disable takes no use"));
                };
                self.disable(&name).await
            }
            "plugin.reload" => {
                let NameParams { name, use_: None } = decode(params)? else {
                    return Err(PluginError::new("invalid_params", "reload takes no use"));
                };
                self.reload(&name).await
            }
            "plugin.update" => self.update(decode(params)?, &phase).await,
            "plugin.remove" => {
                let IdParams {
                    id,
                    reference: None,
                } = decode(params)?
                else {
                    return Err(PluginError::new("invalid_params", "remove takes no ref"));
                };
                self.remove(&id).await
            }
            "plugin.market.list" => {
                let Empty {} = decode(params)?;
                self.market_list().await
            }
            "plugin.market.add" => self.market_add(decode(params)?, &phase).await,
            "plugin.market.update" => {
                let market::NameParams { name } = decode(params)?;
                self.market_update(&name, &phase).await
            }
            "plugin.market.remove" => {
                let market::NameParams { name } = decode(params)?;
                self.market_remove(&name).await
            }
            _ => Err(PluginError::new("unknown_method", method.to_owned())),
        }
    }

    /// `plugin.install` (§3.2).
    async fn install(
        &self,
        params: InstallParams,
        phase: &(dyn Fn(&str) + Sync),
    ) -> Result<Value, PluginError> {
        let _plugins = self.state.plugins_lock.lock().await;
        let enable = params.enable.unwrap_or(true);
        if let Some(id) = &params.id {
            acquire::check_id(id)?;
            self.refuse_installed(id)?;
        }
        phase("fetch");
        let mut placed: Option<PathBuf> = None;
        let result = async {
            let (id, manifest, source, dir, origin, definition) = match params.source {
                SourceParams::Path { path } => {
                    let source_path = path.clone();
                    let dir = acquire::spawn_blocking(move || {
                        std::fs::canonicalize(&source_path).map_err(|error| {
                            PluginError::new(
                                "invalid_source",
                                format!("{}: {error}", source_path.display()),
                            )
                        })
                    })
                    .await?;
                    phase("check");
                    let manifest = read_manifest(dir.clone(), None).await?;
                    let id = self.new_id(params.id.as_deref(), &manifest)?;
                    (
                        id,
                        manifest,
                        Source::Path { path: dir.clone() },
                        dir,
                        None,
                        None,
                    )
                }
                SourceParams::Git { git, reference } => {
                    acquire::check_git_url(&git)?;
                    let staging = self.state.dirs.stage_async().await?;
                    let prepared = async {
                        let commit = acquire::clone(&git, reference.as_deref(), &staging).await?;
                        phase("check");
                        let manifest = acquire::manifest_of_async(&staging).await?;
                        let id = self.new_id(params.id.as_deref(), &manifest)?;
                        let target = self.state.dirs.clone_dir(&id, &commit)?;
                        let dir = staging.place_async(&self.state.dirs, &target).await?;
                        placed = Some(dir.clone());
                        let manifest = read_manifest(dir.clone(), None).await?;
                        Ok::<_, PluginError>((id, manifest, commit, dir))
                    }
                    .await;
                    staging.remove_async().await;
                    let (id, manifest, commit, dir) = prepared?;
                    let source = Source::Git {
                        git,
                        reference,
                        commit,
                        subdir: None,
                    };
                    (id, manifest, source, dir, None, None)
                }
                SourceParams::Market { market, plugin } => {
                    let (market, resolved, definition) =
                        self.market_entry(&market, &plugin).await?;
                    let origin = Some(Origin { market, plugin });
                    match resolved {
                        market::Resolved::Path(dir) => {
                            phase("check");
                            let manifest =
                                read_manifest(dir.clone(), Some(definition.clone())).await?;
                            market::usable(&manifest)?;
                            let id = self.new_id(params.id.as_deref(), &manifest)?;
                            (
                                id,
                                manifest,
                                Source::Path { path: dir.clone() },
                                dir,
                                origin,
                                Some(definition),
                            )
                        }
                        market::Resolved::Git {
                            url,
                            reference,
                            sha,
                            subdir,
                        } => {
                            let staging = self.state.dirs.stage_async().await?;
                            let prepared = async {
                                let commit = acquire::fetch(
                                    &url,
                                    reference.as_deref(),
                                    sha.as_deref(),
                                    subdir.as_deref(),
                                    &staging,
                                )
                                .await?;
                                phase("check");
                                let manifest = acquire::manifest_at_async(
                                    &staging,
                                    subdir.as_deref(),
                                    Some(&definition),
                                )
                                .await?;
                                market::usable(&manifest)?;
                                let id = self.new_id(params.id.as_deref(), &manifest)?;
                                let target = self.state.dirs.clone_dir(&id, &commit)?;
                                let dir = staging
                                    .place_from_async(&self.state.dirs, subdir.as_deref(), &target)
                                    .await?;
                                placed = Some(dir.clone());
                                let manifest =
                                    read_manifest(dir.clone(), Some(definition.clone())).await?;
                                Ok::<_, PluginError>((id, manifest, commit, dir))
                            }
                            .await;
                            staging.remove_async().await;
                            let (id, manifest, commit, dir) = prepared?;
                            (
                                id,
                                manifest,
                                Source::Git {
                                    git: url,
                                    reference,
                                    commit,
                                    subdir,
                                },
                                dir,
                                origin,
                                Some(definition),
                            )
                        }
                    }
                }
            };
            let entry = Installed {
                id: id.clone(),
                name: manifest.name.clone(),
                source,
                dir,
                kinds: manifest.kinds(),
                origin,
                definition,
            };
            let locked = self.locked(&manifest.name);
            let turn_on = enable && !locked;
            let ((), change) = self.commit(
                |_, ()| manifest.name.clone(),
                |record| {
                    if record.installed(&id).is_some() {
                        return Err(PluginError::new(
                            "plugin_exists",
                            format!("{id} is installed"),
                        ));
                    }
                    record.installed.push(entry);
                    if turn_on {
                        record.names.insert(
                            manifest.name.clone(),
                            Choice {
                                use_: Some(id.clone()),
                                off: false,
                            },
                        );
                    }
                    Ok(())
                },
            )?;
            Ok::<_, PluginError>((id, manifest.name, locked, change))
        }
        .await;
        let (id, name, locked, change) = match result {
            Ok(done) => done,
            Err(error) => {
                if let Some(dir) = placed {
                    let _ = self.state.dirs.delete_async(&dir).await;
                    if let Some(parent) = dir.parent() {
                        let parent = parent.to_path_buf();
                        let check_parent = parent.clone();
                        let empty = acquire::spawn_blocking(move || {
                            Ok(std::fs::read_dir(&check_parent)
                                .is_ok_and(|mut entries| entries.next().is_none()))
                        })
                        .await
                        .unwrap_or(false);
                        if empty {
                            let _ = self.state.dirs.delete_async(&parent).await;
                        }
                    }
                }
                return Err(error);
            }
        };
        phase("load");
        let enabled = change.after == Some(Use::Installed(id.clone()));
        let outcome = self.switch(&name, change).await;
        let mut reply = outcome.into_map();
        reply.insert("id".into(), json!(id));
        reply.insert("name".into(), json!(name));
        reply.insert("enabled".into(), json!(enabled));
        if locked {
            reply.insert("locked".into(), json!(true));
        }
        Ok(Value::Object(reply))
    }

    fn refuse_installed(&self, id: &str) -> Result<(), PluginError> {
        if self.state.record.lock().unwrap().installed(id).is_some() {
            return Err(PluginError::new(
                "plugin_exists",
                format!("{id} is installed"),
            ));
        }
        Ok(())
    }

    fn new_id(&self, given: Option<&str>, manifest: &Manifest) -> Result<String, PluginError> {
        match given {
            Some(id) => Ok(id.to_owned()),
            None => {
                let id = manifest.name.to_lowercase();
                acquire::check_id(&id)?;
                self.refuse_installed(&id)?;
                Ok(id)
            }
        }
    }

    /// Whether `name` is a name PluginManager knows.
    fn known(&self, record: &Record, name: &str) -> bool {
        self.shipped(name).is_some() || record.installed.iter().any(|entry| entry.name == name)
    }

    /// `plugin.enable` (§3.3).
    async fn enable(&self, params: NameParams) -> Result<Value, PluginError> {
        let NameParams { name, use_ } = params;
        if self.locked(&name) {
            let current = self.shipped(&name).map(|used| used.wire().to_owned());
            if use_.is_some() && use_ != current {
                return Err(PluginError::new(
                    "plugin_locked",
                    format!("{name} is locked"),
                ));
            }
            return Ok(Value::Object(
                self.status_of(&name, self.shipped(&name).as_ref())
                    .into_map(),
            ));
        }
        let ((), change) = self.commit(
            |_, ()| name.clone(),
            |record| {
                if !self.known(record, &name) {
                    return Err(not_found(&name));
                }
                let choice = record.names.entry(name.clone()).or_default();
                if let Some(use_) = &use_ {
                    choice.use_ = Some(use_.clone());
                }
                choice.off = false;
                let choice = choice.clone();
                if self.using(record, &name).is_none() {
                    return Err(match &choice.use_ {
                        Some(use_) => not_found(use_),
                        None => PluginError::new(
                            "plugin_not_found",
                            format!("{name} has no plugin to use: give one with use"),
                        ),
                    });
                }
                if choice == Choice::default() {
                    record.names.remove(&name);
                }
                Ok(())
            },
        )?;
        Ok(Value::Object(self.switch(&name, change).await.into_map()))
    }

    /// `plugin.disable` (§3.3).
    async fn disable(&self, name: &str) -> Result<Value, PluginError> {
        if self.locked(name) {
            return Err(PluginError::new(
                "plugin_locked",
                format!("{name} is locked"),
            ));
        }
        let ((), change) = self.commit(
            |_, ()| name.to_owned(),
            |record| {
                if !self.known(record, name) {
                    return Err(not_found(name));
                }
                record.names.entry(name.to_owned()).or_default().off = true;
                Ok(())
            },
        )?;
        self.switch(name, change).await;
        Ok(json!({}))
    }

    /// `plugin.remove` (§3.6).
    async fn remove(&self, id: &str) -> Result<Value, PluginError> {
        let _plugins = self.state.plugins_lock.lock().await;
        if id == "builtin" || id == "default" {
            return Err(PluginError::new(
                "not_removable",
                "built-in and default plugins can be turned off, not removed",
            ));
        }
        let (entry, change) = self.commit(
            |_, entry: &Installed| entry.name.clone(),
            |record| {
                let index = record
                    .installed
                    .iter()
                    .position(|entry| entry.id == id)
                    .ok_or_else(|| not_found(id))?;
                let entry = record.installed.remove(index);
                if let Some(choice) = record.names.get_mut(&entry.name)
                    && choice.use_.as_deref() == Some(id)
                {
                    choice.use_ = None;
                    if self.shipped(&entry.name).is_none() || *choice == Choice::default() {
                        record.names.remove(&entry.name);
                    }
                }
                Ok(entry)
            },
        )?;
        self.switch(&entry.name, change).await;
        let dirs = self.state.dirs.clone();
        let package = python_package(&entry.id);
        let _ = acquire::spawn_blocking(move || {
            dirs.remove_python_link(&package);
            Ok(())
        })
        .await;
        if let Source::Git { .. } = entry.source {
            let dir = self.state.dirs.id_dir(&entry.id)?;
            self.state.dirs.delete_async(&dir).await?;
        }
        Ok(json!({}))
    }

    /// `plugin.reload` (§3.4).
    async fn reload(&self, name: &str) -> Result<Value, PluginError> {
        let (used, dir, definition, local_market) = {
            let record = self.state.record.lock().unwrap();
            if !self.known(&record, name) {
                return Err(not_found(name));
            }
            let used = self.using(&record, name);
            match used {
                None => {
                    return Err(PluginError::new(
                        "plugin_not_found",
                        format!("{name} is off"),
                    ));
                }
                Some(Use::Builtin) => {
                    return Err(PluginError::new(
                        "not_reloadable",
                        format!("{name} is built in: it needs a rebuild; replace it instead"),
                    ));
                }
                Some(used) => {
                    let Some((dir, definition)) =
                        dir_of(&record, &self.state.defaults, name, &used)
                    else {
                        return Err(not_found(name));
                    };
                    let local_market = match &used {
                        Use::Installed(id) => record.installed(id).and_then(|entry| {
                            if matches!(&entry.source, Source::Path { .. }) {
                                entry.origin.clone()
                            } else {
                                None
                            }
                        }),
                        _ => None,
                    };
                    (used, dir, definition, local_market)
                }
            }
        };
        // A plugin whose directory is the local marketplace's is read with
        // the entry's definition as the marketplace has it now (§2.6, §3.8).
        let definition = match local_market {
            Some(origin) => match self.market_entry(&origin.market, &origin.plugin).await {
                Ok((_, market::Resolved::Path(path), definition)) if path == dir => {
                    Some(definition)
                }
                _ => definition,
            },
            None => definition,
        };
        let manifest = read_manifest(dir.clone(), definition.clone()).await?;
        if manifest.name != name {
            return Err(PluginError::new(
                "name_changed",
                format!(
                    "the manifest now names {:?}; install it again",
                    manifest.name
                ),
            ));
        }
        if let Use::Installed(id) = &used {
            let kinds = manifest.kinds();
            let id = id.clone();
            self.commit(
                |_, ()| name.to_owned(),
                |record| {
                    if let Some(entry) = record.installed.iter_mut().find(|entry| entry.id == id) {
                        entry.kinds = kinds;
                        entry.definition = definition;
                    }
                    Ok(())
                },
            )?;
        }
        let _applying = self.state.applying.lock().await;
        {
            let record = self.state.record.lock().unwrap();
            let still_same = self.using(&record, name).as_ref() == Some(&used)
                && dir_of(&record, &self.state.defaults, name, &used)
                    .is_some_and(|(current_dir, _)| current_dir == dir);
            if !still_same {
                return Err(PluginError::new(
                    "plugin_changed",
                    format!("{name} changed while reloading"),
                ));
            }
        }
        let mut outcome = Outcome::default();
        let plugin = own_id(name, &used).expect("not a built-in");
        self.owners
            .register(plugin, &dir, &manifest, &CONTENT, &mut outcome)
            .await;
        let row = row_id(name);
        match &manifest.code {
            None => self.apply_locked().await,
            Some(code)
                if !missing_instance_names(
                    self.state.catalog.get().expect("set at startup"),
                    code,
                )
                .is_empty() =>
            {
                outcome.restart_required = true;
            }
            Some(code) => {
                let current = self.loader.get(&row);
                let module = module(own_id(name, &used).expect("not a built-in"), &dir, code);
                let same = current.as_ref().is_some_and(|entry| {
                    entry.options["name"] == json!(module)
                        && entry.options.get("inject").cloned().unwrap_or(json!([]))
                            == json!(code.inject)
                        && entry.options.get("config")
                            == Some(&self.state.config_of(name, &code.config))
                });
                if same {
                    if let Err(error) = self.loader.reload(&row).await {
                        tracing::warn!(%row, %error, "plugin reload refused");
                    }
                } else {
                    let same_module = current
                        .as_ref()
                        .is_some_and(|entry| entry.options["name"] == json!(module));
                    self.apply_locked().await;
                    if same_module
                        && let Err(error) = self.loader.reload(&row).await
                    {
                        tracing::warn!(%row, %error, "plugin reload refused");
                    }
                }
            }
        }
        if manifest.code.is_some() {
            outcome.status = Some(self.status(&row));
        }
        Ok(Value::Object(outcome.into_map()))
    }

    /// `plugin.update` (§3.5).
    async fn update(
        &self,
        params: IdParams,
        phase: &(dyn Fn(&str) + Sync),
    ) -> Result<Value, PluginError> {
        let _plugins = self.state.plugins_lock.lock().await;
        let IdParams { id, reference } = params;
        let entry = self
            .state
            .record
            .lock()
            .unwrap()
            .installed(&id)
            .cloned()
            .ok_or_else(|| not_found(&id))?;
        let Source::Git {
            git,
            reference: recorded,
            commit: old,
            subdir: recorded_subdir,
        } = &entry.source
        else {
            return Err(PluginError::new(
                "not_updatable",
                format!("{id} is a local directory: reload it"),
            ));
        };
        // A plugin installed from a marketplace follows its entry's Git
        // source, which may pin a commit, unless the caller gives a ref;
        // every other update fetches the recorded source again (§3.8).
        let market_source = if reference.is_none()
            && let Some(origin) = &entry.origin
        {
            self.market_entry(&origin.market, &origin.plugin).await.ok()
        } else {
            None
        };
        let (url, reference, sha, subdir, definition) = if let Some((
            _,
            market::Resolved::Git {
                url,
                reference,
                sha,
                subdir,
            },
            definition,
        )) = market_source
        {
            (url, reference, sha, subdir, Some(definition))
        } else {
            (
                git.clone(),
                reference.or_else(|| recorded.clone()),
                None,
                recorded_subdir.clone(),
                entry.definition.clone(),
            )
        };
        phase("fetch");
        let staging = self.state.dirs.stage_async().await?;
        enum UpdateStep {
            Done(Value),
            Place {
                commit: String,
                manifest: Box<Manifest>,
                dir: PathBuf,
                backup: Option<PathBuf>,
            },
        }
        let outcome = async {
            // An entry pinned to the installed commit with unchanged subdir/url has nothing to fetch.
            let source_changed = subdir != *recorded_subdir || url != *git;
            let pinned = (!source_changed)
                .then(|| {
                    sha.as_deref()
                        .filter(|sha| old.starts_with(&sha.to_ascii_lowercase()))
                })
                .flatten();
            let commit = if pinned.is_some() {
                old.clone()
            } else if entry.origin.is_none() && subdir.is_none() && !source_changed {
                acquire::clone(git, reference.as_deref(), &staging).await?
            } else {
                acquire::fetch(
                    &url,
                    reference.as_deref(),
                    sha.as_deref(),
                    subdir.as_deref(),
                    &staging,
                )
                .await?
            };
            if &commit == old && !source_changed {
                if definition == entry.definition {
                    if &reference != recorded {
                        self.commit(
                            |_, ()| entry.name.clone(),
                            |record| {
                                if let Some(Installed {
                                    source:
                                        Source::Git {
                                            reference: stored, ..
                                        },
                                    ..
                                }) = record.installed.iter_mut().find(|current| current.id == id)
                                {
                                    stored.clone_from(&reference);
                                }
                                Ok(())
                            },
                        )?;
                    }
                    return Ok(UpdateStep::Done(json!({"commit": commit})));
                }
                // The entry's definition changed while its commit did not: the
                // plugin's content may differ even though nothing was fetched.
                let manifest = read_manifest(entry.dir.clone(), definition.clone()).await?;
                if manifest.name != entry.name {
                    return Err(PluginError::new(
                        "name_changed",
                        format!("the entry now names {:?}; install it again", manifest.name),
                    ));
                }
                let kinds = manifest.kinds();
                let ((), change) = self.commit(
                    |_, ()| entry.name.clone(),
                    |record| {
                        let current = record
                            .installed
                            .iter_mut()
                            .find(|current| current.id == id)
                            .ok_or_else(|| not_found(&id))?;
                        if let Source::Git {
                            reference: stored, ..
                        } = &mut current.source
                            && &reference != recorded
                        {
                            stored.clone_from(&reference);
                        }
                        current.definition = definition.clone();
                        current.kinds = kinds;
                        Ok(())
                    },
                )?;
                let mut reply = if change.after == Some(Use::Installed(id.clone())) {
                    let mut outcome = Outcome::default();
                    self.owners
                        .register(&id, &entry.dir, &manifest, &CONTENT, &mut outcome)
                        .await;
                    outcome.into_map()
                } else {
                    Map::new()
                };
                reply.insert("commit".into(), json!(commit));
                return Ok(UpdateStep::Done(Value::Object(reply)));
            }
            phase("check");
            let manifest =
                acquire::manifest_at_async(&staging, subdir.as_deref(), definition.as_ref())
                    .await?;
            if manifest.name != entry.name {
                return Err(PluginError::new(
                    "name_changed",
                    format!("the new commit names {:?}; install it again", manifest.name),
                ));
            }
            let target = self.state.dirs.clone_dir(&id, &commit)?;
            let backup = if target == entry.dir && source_changed && target.exists() {
                // Same commit with a new subdir or repository URL: move the
                // active `<id>/<commit>` directory aside first so any failure
                // during placement, manifest verification, or commit can
                // restore it cleanly without damaging the installed plugin.
                let bak = target.with_file_name(format!(".backup-{}", uuid::Uuid::new_v4()));
                tokio::fs::rename(&target, &bak)
                    .await
                    .map_err(|error| PluginError::new("update_failed", error.to_string()))?;
                Some(bak)
            } else {
                None
            };
            let dir = match staging
                .place_from_async(&self.state.dirs, subdir.as_deref(), &target)
                .await
            {
                Ok(dir) => dir,
                Err(error) => {
                    if let Some(bak) = &backup {
                        let _ = tokio::fs::rename(bak, &target).await;
                    }
                    return Err(error);
                }
            };
            let manifest = match read_manifest(dir.clone(), definition.clone()).await {
                Ok(manifest) => manifest,
                Err(error) => {
                    let _ = self.state.dirs.delete_async(&dir).await;
                    if let Some(bak) = &backup {
                        let _ = tokio::fs::rename(bak, &target).await;
                    }
                    return Err(error);
                }
            };
            Ok(UpdateStep::Place {
                commit,
                manifest: Box::new(manifest),
                dir,
                backup,
            })
        }
        .await;
        staging.remove_async().await;
        let (commit, manifest, dir, backup) = match outcome? {
            UpdateStep::Done(reply) => return Ok(reply),
            UpdateStep::Place {
                commit,
                manifest,
                dir,
                backup,
            } => (commit, *manifest, dir, backup),
        };
        let committed = self.commit(
            |_, ()| entry.name.clone(),
            |record| {
                let current = record
                    .installed
                    .iter_mut()
                    .find(|current| current.id == id)
                    .ok_or_else(|| not_found(&id))?;
                current.source = Source::Git {
                    git: url.clone(),
                    reference: reference.clone(),
                    commit: commit.clone(),
                    subdir: subdir.clone(),
                };
                current.dir = dir.clone();
                current.kinds = manifest.kinds();
                current.definition = definition;
                Ok(())
            },
        );
        let ((), change) = match committed {
            Ok(done) => {
                if let Some(bak) = &backup {
                    let _ = tokio::fs::remove_dir_all(bak).await;
                }
                done
            }
            Err(error) => {
                let _ = self.state.dirs.delete_async(&dir).await;
                if let Some(bak) = &backup {
                    let _ = tokio::fs::rename(bak, &dir).await;
                }
                return Err(error);
            }
        };
        phase("load");
        let mut reply = Map::new();
        if change.after == Some(Use::Installed(id.clone())) {
            let row = row_id(&entry.name);
            let previous_module = self
                .loader
                .get(&row)
                .and_then(|loaded| loaded.options.get("name").cloned());
            let mut outcome = self.switch(&entry.name, change).await;
            if manifest.code.is_some()
                && !outcome.restart_required
                && previous_module.is_some()
                && self
                    .loader
                    .get(&row)
                    .and_then(|loaded| loaded.options.get("name").cloned())
                    == previous_module
            {
                if let Err(error) = self.loader.reload(&row).await {
                    tracing::warn!(%row, %error, "plugin reload refused after update");
                }
                outcome.status = Some(self.status(&row));
            }
            reply = outcome.into_map();
        }
        let still_referenced = self
            .state
            .record
            .lock()
            .unwrap()
            .installed
            .iter()
            .any(|installed| installed.dir == entry.dir);
        if !still_referenced {
            let _ = self.state.dirs.delete_async(&entry.dir).await;
        }
        reply.insert("commit".into(), json!(commit));
        Ok(Value::Object(reply))
    }

    /// Brings the loader to the record (§3): derives the `plugins` layer
    /// from `plugins.json` and reconciles it. A row rutis refuses stays in
    /// the loader with its reason, as after a restart. A used plugin whose
    /// manifest cannot be read gets no row, so it runs none of its content
    /// either (§3.1). Caller must hold `self.state.applying`.
    async fn apply_locked(&self) {
        let record = self.state.record.lock().unwrap().clone();
        let state = self.state.clone();
        let derive_record = record.clone();
        let (patches, _, unreadable) =
            match acquire::spawn_blocking(move || Ok(state.derive(&derive_record))).await {
                Ok(derived) => derived,
                Err(_) => self.state.derive(&record),
            };
        let mut layers = self.loader.layers();
        match layers.iter_mut().find(|layer| layer.name == LAYER) {
            Some(layer) => layer.patches = patches,
            None => layers.push(rutis_loader::Layer::new(LAYER, patches)),
        }
        if let Err(error) = self.loader.reconcile(layers, None).await {
            tracing::warn!(%error, "plugin layer reconcile refused");
        }
        for plugin in unreadable {
            self.owners.withdraw(&plugin, &CONTENT).await;
        }
    }

    /// Applies the record, moves the name's content from the plugin it used
    /// to the one it uses now (§3.7), and says what that came to: its row's
    /// status, the content kinds skipped or refused, `restartRequired`. A
    /// content owner's name turned on gets that kind of content of every
    /// plugin.
    async fn switch(&self, name: &str, change: Change) -> Outcome {
        let _applying = self.state.applying.lock().await;
        self.apply_locked().await;
        // Read the authoritative post-lock state so a stale `enable` racing
        // with a newer `disable`/`uninstall` cannot resurrect withdrawn content.
        let current_use = {
            let record = self.state.record.lock().unwrap();
            self.using(&record, name)
        };
        let before = change.before.as_ref().and_then(|used| own_id(name, used));
        let requested_after = change.after.as_ref().and_then(|used| own_id(name, used));
        let active_after = current_use.as_ref().and_then(|used| own_id(name, used));
        if let Some(before) = before
            && Some(before) != active_after
        {
            self.owners.withdraw(before, &CONTENT).await;
        }
        if let Some(requested) = requested_after
            && Some(requested) != active_after
        {
            self.owners.withdraw(requested, &CONTENT).await;
        }
        if current_use.is_some()
            && let Some((_, kind)) = OWNERS.iter().find(|(owner, _)| *owner == name)
        {
            self.state.reconcile_content(&self.owners, &[*kind]).await;
        }
        let used = current_use.as_ref();
        let Some(used @ (Use::Default | Use::Installed(_))) = used else {
            return self.status_of(name, used);
        };
        let dir = {
            let record = self.state.record.lock().unwrap();
            dir_of(&record, &self.state.defaults, name, used)
        };
        let Some((dir, definition)) = dir else {
            return Outcome::default();
        };
        let manifest = match read_manifest(dir.clone(), definition).await {
            Ok(manifest) => manifest,
            // `apply_locked` above already withdrew a plugin whose manifest it
            // could not read.
            Err(error) => {
                return Outcome {
                    status: Some(json!({"status": "failed", "error": error.to_string()})),
                    ..Default::default()
                };
            }
        };
        let mut outcome = Outcome::default();
        let plugin = own_id(name, used).expect("not a built-in");
        self.owners
            .register(plugin, &dir, &manifest, &CONTENT, &mut outcome)
            .await;
        if let Some(code) = &manifest.code {
            // RuntimeManager R1: a Python plugin turned on asks for the Python runtime.
            if is_python(code)
                && let Some(runtimes) = self.ctx.get_at(&self.runtimes)
                && let Err(error) = runtimes.install(crate::runtime_manager::Kind::Python)
            {
                tracing::warn!(%error, "the Python runtime configuration did not read");
            }
            if missing_instance_names(self.state.catalog.get().expect("set at startup"), code)
                .is_empty()
            {
                outcome.status = Some(self.status(&row_id(name)));
            } else {
                outcome.restart_required = true;
            }
        }
        outcome
    }

    fn status_of(&self, name: &str, used: Option<&Use>) -> Outcome {
        let row = match used {
            Some(Use::Builtin) => name.to_owned(),
            Some(_) => row_id(name),
            None => return Outcome::default(),
        };
        Outcome {
            status: Some(self.status(&row)),
            ..Default::default()
        }
    }

    /// A row's status as A.1 shows it, read from the loader now.
    fn status(&self, row: &str) -> Value {
        let Some(entry) = self.loader.get(row) else {
            return json!({"status": "failed", "error": "the row is not loaded"});
        };
        status_value(&self.loader, &entry)
    }

    /// Settings, if present, and the declared sources the plugin `name`
    /// uses registered (§6 `config`, §9 R4); none when the name is off or
    /// its row is not running.
    pub(crate) fn sources(
        &self,
        name: &str,
    ) -> Result<(Option<Arc<SettingsService>>, Vec<SourceDeclaration>), PluginError> {
        let record = self.state.record.lock().unwrap().clone();
        if !names(&record, &self.state.defaults, self.builtins()).contains(name) {
            return Err(not_found(name));
        }
        let row = match self.using(&record, name) {
            None => return Ok((None, Vec::new())),
            Some(Use::Builtin) => name.to_owned(),
            Some(_) => row_id(name),
        };
        let Some(settings) = self.ctx.get_at(&self.settings) else {
            return Ok((None, Vec::new()));
        };
        let sources = self
            .loader
            .get(&row)
            .and_then(|entry| entry.view)
            .map(|view| settings.declared_by(view.instance()))
            .unwrap_or_default();
        Ok((Some(settings), sources))
    }

    /// `plugin.list` (§3.6).
    async fn list(&self) -> Value {
        let record = self.state.record.lock().unwrap().clone();
        let mut items = Vec::new();
        for name in names(&record, &self.state.defaults, self.builtins()) {
            items.push({
                let choice = record.names.get(&name).cloned().unwrap_or_default();
                let used = self.using(&record, &name);
                let mut candidates = Vec::new();
                if self.builtins().contains(&name) {
                    candidates.push(json!({"id": "builtin", "kinds": ["code"]}));
                }
                if let Some(dir) = self.state.defaults.plugins.get(&name) {
                    let kinds = read_manifest(dir.clone(), None)
                        .await
                        .map(|m| m.kinds())
                        .unwrap_or_default();
                    candidates.push(json!({"id": "default", "kinds": kinds}));
                }
                for entry in record.installed.iter().filter(|entry| entry.name == name) {
                    let mut candidate =
                        json!({"id": entry.id, "source": entry.source, "kinds": entry.kinds});
                    if let Some(origin) = &entry.origin {
                        candidate["origin"] =
                            json!({"market": origin.market, "plugin": origin.plugin});
                    }
                    candidates.push(candidate);
                }
                let mut item = json!({
                    "name": name,
                    "use": used.as_ref().map(Use::wire),
                    "off": choice.off && !self.locked(&name),
                    "locked": self.locked(&name),
                    "candidates": candidates,
                });
                let fields = item.as_object_mut().unwrap();
                match &used {
                    None if choice.off => {
                        fields.insert("status".into(), json!("off"));
                    }
                    None => {}
                    Some(Use::Builtin) => fields.extend(object(self.status(&name))),
                    Some(used) => {
                        let manifest = match dir_of(&record, &self.state.defaults, &name, used) {
                            Some((dir, definition)) => Some(read_manifest(dir, definition).await),
                            None => None,
                        };
                        match manifest {
                            Some(Ok(manifest)) => {
                                if manifest.code.is_some() {
                                    fields.extend(object(self.status(&row_id(&name))));
                                }
                                let plugin = own_id(&name, used).expect("not a built-in");
                                let refused = self.owners.refused(plugin, &manifest).await;
                                if !refused.is_empty() {
                                    fields
                                        .insert("refused".into(), json!(refused_entries(&refused)));
                                }
                            }
                            Some(Err(error)) => {
                                fields.insert("status".into(), json!("failed"));
                                fields.insert("error".into(), json!(error.to_string()));
                            }
                            None => {}
                        }
                    }
                }
                item
            });
        }
        Value::Array(items)
    }
}

fn object(value: Value) -> Map<String, Value> {
    match value {
        Value::Object(map) => map,
        _ => Map::new(),
    }
}

/// The content kinds PluginManager registers with owners.
const CONTENT: [Kind; 5] = [
    Kind::Skills,
    Kind::Mcp,
    Kind::Hooks,
    Kind::Lsp,
    Kind::Agents,
];

fn status_value(loader: &Loader, entry: &EntryInfo) -> Value {
    let pending = || {
        let waiting: Vec<_> = loader
            .waits(entry)
            .into_iter()
            .map(|wait| wait.service)
            .collect();
        json!({"status": "pending", "waitingFor": waiting})
    };
    match &entry.status {
        EntryStatus::Disabled => json!({"status": "off"}),
        EntryStatus::Inactive => pending(),
        EntryStatus::Unresolved(error) => json!({"status": "failed", "error": error.to_string()}),
        EntryStatus::Running(snapshot) => match snapshot.state {
            rutis::host::FiberState::Active => json!({"status": "running"}),
            rutis::host::FiberState::Failed => json!({
                "status": "failed",
                "error": snapshot.error.as_ref().map(|e| e.to_string()),
            }),
            _ => pending(),
        },
        EntryStatus::Stopped => json!({"status": "stopped"}),
        _ => json!({"status": "unknown"}),
    }
}

/// PluginManager's process row (§1): registers the `plugin` namespace and
/// the `PluginTools` Session part. It is locked.
pub(crate) struct PluginManagerPlugin {
    state: Arc<State>,
    loader: Key<Loader>,
    methods: Key<ManagementMethods>,
    parts: Key<PartRegistry>,
    skills: Key<SkillsCatalog>,
    mcp: Key<McpService>,
    hooks: Key<HooksService>,
    lsp: Key<LspService>,
    agents: Key<PluginAgentsService>,
    runtimes: Key<crate::runtime_manager::RuntimeService>,
    settings: Key<SettingsService>,
}

impl PluginManagerPlugin {
    pub fn new(names: &Names<'_>, state: Arc<State>) -> rutis::Result<Self> {
        Ok(Self {
            state,
            loader: names.key()?,
            methods: names.key()?,
            parts: names.key()?,
            skills: names.key()?,
            mcp: names.key()?,
            hooks: names.key()?,
            lsp: names.key()?,
            agents: names.key()?,
            runtimes: names.key()?,
            settings: names.key()?,
        })
    }
}

impl DynPlugin for PluginManagerPlugin {
    fn name(&self) -> &str {
        "PluginManager"
    }
    fn injects(&self) -> Vec<TypeKey> {
        vec![
            self.loader.erase(),
            self.methods.erase(),
            self.parts.erase(),
        ]
    }
    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        Box::pin(async move {
            let manager = Manager {
                state: self.state.clone(),
                loader: ctx.require_at(&self.loader)?,
                owners: Owners {
                    ctx: ctx.clone(),
                    skills: self.skills.clone(),
                    mcp: self.mcp.clone(),
                    hooks: self.hooks.clone(),
                    lsp: self.lsp.clone(),
                    agents: self.agents.clone(),
                    refusals: self.state.refusals.clone(),
                },
                ctx: ctx.clone(),
                runtimes: self.runtimes.clone(),
                settings: self.settings.clone(),
            };
            let keep: Vec<PathBuf> = manager
                .state
                .record
                .lock()
                .unwrap()
                .installed
                .iter()
                .map(|entry| entry.dir.clone())
                .collect();
            let clean_state = manager.state.clone();
            let _ = acquire::spawn_blocking(move || {
                clean_state.dirs.clean(&keep);
                Ok(())
            })
            .await;
            let methods = ctx.require_at(&self.methods)?;
            let handler = manager.clone();
            methods.register(
                ctx,
                "plugin",
                METHODS
                    .iter()
                    .chain(MARKET_METHODS.iter())
                    .map(|name| MethodDecl {
                        progress: matches!(
                            *name,
                            "plugin.install"
                                | "plugin.update"
                                | "plugin.market.add"
                                | "plugin.market.update"
                        ),
                        ..MethodDecl::new(
                            name,
                            !matches!(*name, "plugin.list" | "plugin.market.list"),
                            Interruption::Report,
                        )
                    })
                    .collect(),
                Arc::new(move |method, params, _stopping, progress| {
                    let manager = handler.clone();
                    Box::pin(async move {
                        manager
                            .call(&method, params, Some(&progress))
                            .await
                            .map(|value| management::reply(&method, value))
                            .map_err(management::error)
                    })
                }),
            )?;
            let parts = ctx.require_at(&self.parts)?;
            parts.register(ctx, PartScope::Session, "PluginTools", move |mount| {
                Ok(Some(Box::new(tools::PluginTools::new(
                    mount.names,
                    manager.clone(),
                )?)))
            })?;
            Ok(Effect::Done)
        })
    }
}
