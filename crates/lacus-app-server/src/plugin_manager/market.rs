//! Plugin marketplaces (PluginManager §3.8): catalogs of plugins in Claude
//! Code's `.claude-plugin/marketplace.json` shape, added from a local
//! directory or from Git, and the sources their entries install from.
use super::acquire::{self, Staging};
use super::record::{self, Definition, Manifest, Source};
use super::{Manager, PluginError};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::{
    collections::BTreeSet,
    io::Read,
    path::{Path, PathBuf},
};

/// A marketplace's catalog, at its root.
pub const MARKET_FILE: &str = ".claude-plugin/marketplace.json";
/// The sparse checkout pattern of a marketplace's catalog (§3.8).
const CATALOG_PATTERN: &str = "/.claude-plugin/";
const RECORD_VERSION: u32 = 1;
/// Most `SKILL.md` files and Markdown commands or agents counted for one
/// plugin, and how deep its skills or commands directories are searched.
const COUNT_LIMIT: usize = 500;
const SKILL_DEPTH: usize = 4;
const MAX_MARKETPLACE_BYTES: u64 = 4 * 1024 * 1024;

/// The marketplace methods of the `plugin` namespace (§3.8).
pub(crate) const MARKET_METHODS: [&str; 4] = [
    "plugin.market.list",
    "plugin.market.add",
    "plugin.market.update",
    "plugin.market.remove",
];

/// `<home>/plugin-markets.json`: the marketplaces added. Configuration only;
/// the catalogs are read from their directories at every call.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Markets {
    pub version: u32,
    #[serde(default)]
    pub markets: Vec<Market>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Market {
    /// The catalog's name when it was added; unique, case ignored.
    pub name: String,
    /// `{path}`, read in place, or `{git, ref?, commit}`, whose sparse
    /// checkout holds only the catalog and the entries' `.json` and `.md`
    /// files, under `<home>/plugins/.markets/<name>/<commit>`.
    pub source: Source,
    pub dir: PathBuf,
    /// Seconds since the Unix epoch of the last add or update.
    pub updated: u64,
}

impl Markets {
    /// A missing file is no marketplaces; one that does not parse, or has
    /// another version, is `record_unreadable` and is never overwritten.
    pub fn read(path: &Path) -> Result<Self, PluginError> {
        let bytes = match std::fs::read(path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(Self {
                    version: RECORD_VERSION,
                    markets: Vec::new(),
                });
            }
            Err(error) => return Err(record::unreadable(path, error)),
        };
        let markets: Self =
            serde_json::from_slice(&bytes).map_err(|error| record::unreadable(path, error))?;
        if markets.version != RECORD_VERSION {
            return Err(record::unreadable(
                path,
                format!("unknown version {}", markets.version),
            ));
        }
        Ok(markets)
    }

    fn write(&self, path: &Path) -> Result<(), PluginError> {
        record::write_atomic(path, self).map_err(|error| {
            PluginError::new("acquire_failed", format!("plugin-markets.json: {error}"))
        })
    }

    fn find(&self, name: &str) -> Result<&Market, PluginError> {
        self.markets
            .iter()
            .find(|market| market.name.eq_ignore_ascii_case(name))
            .ok_or_else(|| market_not_found(name))
    }
}

fn market_not_found(name: &str) -> PluginError {
    PluginError::new("market_not_found", format!("no marketplace {name:?}"))
}

fn invalid_market(reason: impl std::fmt::Display) -> PluginError {
    PluginError::new("invalid_market", reason.to_string())
}

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .unwrap_or_default()
}

/// The directory name of a marketplace: its name lowercased, under the id
/// rule.
fn market_key(name: &str) -> Result<String, PluginError> {
    let key = name.to_lowercase();
    acquire::check_id(&key).map_err(|_| {
        invalid_market(format!(
            "the marketplace name {name:?} must use letters, digits, - and _ only"
        ))
    })?;
    Ok(key)
}

/// A marketplace's catalog as Lacus reads it. Entries without a name are
/// skipped; everything else an entry says is kept for display.
pub struct Catalog {
    pub name: String,
    pub description: Option<String>,
    pub owner: Option<String>,
    pub plugins: Vec<Entry>,
}

pub struct Entry {
    pub name: String,
    pub fields: Map<String, Value>,
    pub source: EntrySource,
}

/// The definition an entry gives its plugin (§2.6): its name, its `strict`,
/// and the component members it writes.
pub fn definition(entry: &Entry) -> Definition {
    let components = [
        "skills",
        "mcpServers",
        "hooks",
        "lspServers",
        "commands",
        "agents",
    ]
    .into_iter()
    .filter_map(|key| {
        entry
            .fields
            .get(key)
            .map(|value| (key.to_owned(), value.clone()))
    })
    .collect();
    Definition {
        name: entry.name.clone(),
        strict: !matches!(entry.fields.get("strict"), Some(Value::Bool(false))),
        components,
        market_root: matches!(entry.source, EntrySource::Relative(None)),
    }
}

/// Where an entry's plugin comes from.
pub enum EntrySource {
    /// A directory of the marketplace itself; `None` is its root.
    Relative(Option<String>),
    /// A Git repository, at `sha` or the tip of `reference`, the plugin at
    /// `subdir` of it or at its root.
    Git {
        url: String,
        reference: Option<String>,
        sha: Option<String>,
        subdir: Option<String>,
    },
    /// A source kind Lacus does not install from (`npm`, `command`, ...),
    /// or a source that does not check.
    Unsupported(String),
}

impl Catalog {
    pub fn read(dir: &Path) -> Result<Self, PluginError> {
        let path = dir.join(MARKET_FILE);
        let unreadable = |reason: String| invalid_market(format!("{MARKET_FILE}: {reason}"));
        let file = std::fs::File::open(&path).map_err(|error| unreadable(error.to_string()))?;
        let metadata = file
            .metadata()
            .map_err(|error| unreadable(error.to_string()))?;
        let too_large = || unreadable(format!("file is larger than {MAX_MARKETPLACE_BYTES} bytes"));
        if metadata.len() > MAX_MARKETPLACE_BYTES {
            return Err(too_large());
        }
        let mut bytes = Vec::new();
        let mut limited = file.take(MAX_MARKETPLACE_BYTES + 1);
        limited
            .read_to_end(&mut bytes)
            .map_err(|error| unreadable(error.to_string()))?;
        if bytes.len() as u64 > MAX_MARKETPLACE_BYTES {
            return Err(too_large());
        }
        let value: Value = serde_json::from_slice(&bytes)
            .map_err(|error| invalid_market(format!("{MARKET_FILE}: {error}")))?;
        let text = |pointer: &str| {
            value
                .pointer(pointer)
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|text| !text.is_empty())
                .map(str::to_owned)
        };
        let name = text("/name")
            .filter(|name| !name.chars().any(char::is_control))
            .ok_or_else(|| invalid_market(format!("{MARKET_FILE}: a name is required")))?;
        let root = text("/metadata/pluginRoot");
        let plugins = value
            .get("plugins")
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or_default()
            .iter()
            .filter_map(|plugin| {
                let fields = plugin.as_object()?;
                let name = fields
                    .get("name")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|name| !name.is_empty() && !name.chars().any(char::is_control))?
                    .to_owned();
                let source = fields
                    .get("source")
                    .map(|source| entry_source(source, root.as_deref()))
                    .unwrap_or_else(|| EntrySource::Unsupported("missing".into()));
                Some(Entry {
                    name,
                    fields: fields.clone(),
                    source,
                })
            })
            .collect();
        Ok(Self {
            description: text("/description").or_else(|| text("/metadata/description")),
            owner: text("/owner/name"),
            name,
            plugins,
        })
    }
}

/// An entry's `source`: a relative path (under `metadata.pluginRoot` unless
/// it starts with `./`), or an object of kind `github`, `url` or
/// `git-subdir`, as Claude Code writes them.
fn entry_source(source: &Value, root: Option<&str>) -> EntrySource {
    let unsupported = |kind: &str| EntrySource::Unsupported(kind.into());
    match source {
        Value::String(path) => {
            let joined = match root {
                Some(root) if !path.starts_with("./") && !path.starts_with("../") => {
                    format!("{}/{path}", root.trim_end_matches('/'))
                }
                _ => path.clone(),
            };
            match acquire::check_subdir(&joined) {
                Ok(relative) => EntrySource::Relative(relative),
                Err(_) => unsupported("invalid"),
            }
        }
        Value::Object(fields) => {
            let text = |key: &str| {
                fields
                    .get(key)
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|text| !text.is_empty())
            };
            let url = match fields.get("source").and_then(Value::as_str) {
                Some("github") => text("repo").and_then(github_url),
                Some("url") => text("url").and_then(git_url),
                Some("git-subdir") => text("url").and_then(git_url),
                Some(kind) => return unsupported(kind),
                None => return unsupported("missing"),
            };
            let Some(url) = url else {
                return unsupported("invalid");
            };
            let reference = text("ref").map(str::to_owned);
            let sha = text("sha").map(str::to_owned);
            let subdir = match text("path").map(acquire::check_subdir) {
                Some(Ok(subdir)) => subdir,
                Some(Err(_)) => return unsupported("invalid"),
                None => None,
            };
            let checked = acquire::check_git_url(&url).is_ok()
                && reference
                    .as_deref()
                    .is_none_or(|reference| acquire::check_ref(reference).is_ok())
                && sha
                    .as_deref()
                    .is_none_or(|sha| acquire::check_sha(sha).is_ok());
            if !checked {
                return unsupported("invalid");
            }
            EntrySource::Git {
                url,
                reference,
                sha,
                subdir,
            }
        }
        _ => unsupported("invalid"),
    }
}

/// `owner/repo` on GitHub.
fn github_url(repo: &str) -> Option<String> {
    let repo = repo.trim_end_matches(".git");
    let (owner, name) = repo.split_once('/')?;
    let part = |part: &str| {
        !part.is_empty()
            && !part.starts_with('.')
            && part
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    };
    (part(owner) && part(name)).then(|| format!("https://github.com/{owner}/{name}.git"))
}

/// A Git URL as Lacus clones it: `https://` and `ssh://` as they are, the
/// `user@host:path` form as `ssh://`, and `owner/repo` on GitHub.
fn git_url(url: &str) -> Option<String> {
    if url.contains("://") {
        return Some(url.to_owned());
    }
    if let Some((user_host, path)) = url.split_once(':')
        && user_host.contains('@')
        && !path.starts_with('/')
        && !path.is_empty()
    {
        return Some(format!("ssh://{user_host}/{path}"));
    }
    github_url(url)
}

/// An entry resolved for installation.
pub enum Resolved {
    /// A directory of a local marketplace, used in place.
    Path(PathBuf),
    Git {
        url: String,
        reference: Option<String>,
        sha: Option<String>,
        subdir: Option<String>,
    },
}

impl Market {
    /// The directory an entry's plugin is in, when it is part of this
    /// marketplace's own files.
    fn local_dir(&self, entry: &Entry) -> Option<PathBuf> {
        let EntrySource::Relative(relative) = &entry.source else {
            return None;
        };
        let dir = match relative {
            Some(relative) => self.dir.join(relative),
            None => self.dir.clone(),
        };
        let dir = std::fs::canonicalize(dir).ok()?;
        (dir.starts_with(&self.dir) && dir.is_dir()).then_some(dir)
    }

    pub fn resolve(&self, entry: &Entry) -> Result<Resolved, PluginError> {
        match &entry.source {
            EntrySource::Relative(relative) => match &self.source {
                Source::Path { .. } => self.local_dir(entry).map(Resolved::Path).ok_or_else(|| {
                    PluginError::new(
                        "invalid_source",
                        format!("{} is not a directory of the marketplace", entry.name),
                    )
                }),
                Source::Git {
                    git,
                    reference,
                    commit,
                    ..
                } => Ok(Resolved::Git {
                    url: git.clone(),
                    reference: reference.clone(),
                    sha: Some(commit.clone()),
                    subdir: relative.clone(),
                }),
            },
            EntrySource::Git {
                url,
                reference,
                sha,
                subdir,
            } => Ok(Resolved::Git {
                url: url.clone(),
                reference: reference.clone(),
                sha: sha.clone(),
                subdir: subdir.clone(),
            }),
            EntrySource::Unsupported(kind) => Err(PluginError::new(
                "unsupported_source",
                format!("{} comes from a {kind:?} source", entry.name),
            )),
        }
    }
}

/// The sparse checkout patterns of a Git marketplace: its catalog, then the
/// `.json` and `.md` files of the entries' own directories, which is what
/// the list reads (§3.8).
fn checkout_patterns(catalog: &Catalog) -> Vec<String> {
    let mut patterns = vec![CATALOG_PATTERN.to_owned()];
    for entry in &catalog.plugins {
        let EntrySource::Relative(dir) = &entry.source else {
            continue;
        };
        let prefix = dir
            .as_deref()
            .map(|dir| format!("/{dir}"))
            .unwrap_or_default();
        for extension in ["json", "md"] {
            let pattern = format!("{prefix}/**/*.{extension}");
            if !patterns.contains(&pattern) {
                patterns.push(pattern);
            }
        }
    }
    patterns
}

/// What Lacus can read of a plugin it has the files of: the content kinds
/// it registers. A Git marketplace's checkout holds only `.json` and `.md`
/// files, so when `partial` is set a manifest that cannot be read there is
/// unknown (`None`) rather than empty.
fn components(dir: &Path, entry: &Entry, partial: bool) -> Option<Value> {
    let manifest = match Manifest::read_defined(dir, Some(&definition(entry))) {
        Ok(manifest) => Some(manifest),
        Err(_) if partial => return None,
        Err(_) => None,
    };
    let skills = manifest
        .as_ref()
        .map(|manifest| count_manifest_skills(&manifest.skills))
        .unwrap_or_default();
    let commands = manifest
        .as_ref()
        .map(count_manifest_commands)
        .unwrap_or_default();
    Some(json!({
        "manifest": manifest.is_some(),
        "skills": skills,
        "mcp": manifest.as_ref().is_some_and(|manifest| manifest.mcp.is_some()),
        "hooks": manifest.as_ref().is_some_and(|manifest| manifest.hooks.is_some()),
        "code": manifest.as_ref().is_some_and(|manifest| manifest.code.is_some()),
        "commands": commands,
        "agents": manifest
            .as_ref()
            .map(|manifest| count_markdown_paths(&manifest.agents))
            .unwrap_or_default(),
        "lsp": manifest.as_ref().is_some_and(|manifest| manifest.lsp.is_some()),
    }))
}

fn count_manifest_skills(paths: &[PathBuf]) -> usize {
    let mut seen = BTreeSet::new();
    let mut count = 0;
    for path in paths {
        count = (count + count_skills_at(path, &mut seen)).min(COUNT_LIMIT);
        if count >= COUNT_LIMIT {
            break;
        }
    }
    count
}

fn count_skills_at(path: &Path, seen: &mut BTreeSet<PathBuf>) -> usize {
    let skill = path.join("SKILL.md");
    if std::fs::symlink_metadata(&skill).is_ok_and(|meta| meta.is_file()) {
        return if mark_seen(skill, seen) { 1 } else { 0 };
    }
    let mut visited_dirs = 0usize;
    count_skills(path, 0, seen, &mut visited_dirs)
}

const MAX_SKILL_SCAN_DIRS: usize = COUNT_LIMIT * 4;

fn count_skills(
    dir: &Path,
    depth: usize,
    seen: &mut BTreeSet<PathBuf>,
    visited_dirs: &mut usize,
) -> usize {
    if depth > SKILL_DEPTH || *visited_dirs >= MAX_SKILL_SCAN_DIRS {
        return 0;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    let mut count = 0;
    for entry in entries.flatten() {
        if *visited_dirs >= MAX_SKILL_SCAN_DIRS {
            break;
        }
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if !file_type.is_dir() {
            continue;
        }
        *visited_dirs += 1;
        let path = entry.path();
        let skill = path.join("SKILL.md");
        count += if std::fs::symlink_metadata(&skill).is_ok_and(|meta| meta.is_file()) {
            if mark_seen(skill, seen) { 1 } else { 0 }
        } else {
            count_skills(&path, depth + 1, seen, visited_dirs)
        };
        if count >= COUNT_LIMIT {
            return COUNT_LIMIT;
        }
    }
    count
}

fn count_manifest_commands(manifest: &Manifest) -> usize {
    (count_markdown_paths(&manifest.commands) + manifest.defined.len()).min(COUNT_LIMIT)
}

fn count_markdown_paths(paths: &[PathBuf]) -> usize {
    let mut seen = BTreeSet::new();
    let mut count = 0;
    for path in paths {
        if count >= COUNT_LIMIT {
            break;
        }
        if path.is_file() {
            if mark_seen(path.clone(), &mut seen) {
                count += 1;
            }
        } else if path.is_dir() {
            count = (count + count_command_dir(path, 0, &mut seen)).min(COUNT_LIMIT);
        }
    }
    count
}

fn count_command_dir(dir: &Path, depth: usize, seen: &mut BTreeSet<PathBuf>) -> usize {
    if depth > SKILL_DEPTH {
        return 0;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    let mut count = 0;
    for entry in entries.flatten() {
        if entry.file_name().to_string_lossy().starts_with('.') {
            continue;
        }
        let path = entry.path();
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if kind.is_dir() {
            count += count_command_dir(&path, depth + 1, seen);
        } else if kind.is_file()
            && path.extension().is_some_and(|extension| extension == "md")
            && mark_seen(path, seen)
        {
            count += 1;
        }
        if count >= COUNT_LIMIT {
            return COUNT_LIMIT;
        }
    }
    count
}

/// Records a counted file by canonical path; `true` when it was not counted
/// yet.
fn mark_seen(path: PathBuf, seen: &mut BTreeSet<PathBuf>) -> bool {
    let canonical = std::fs::canonicalize(&path).unwrap_or(path);
    seen.insert(canonical)
}

/// Whether the content of `manifest` is anything Lacus runs.
pub fn usable(manifest: &Manifest) -> Result<(), PluginError> {
    if manifest.kinds().is_empty() {
        return Err(PluginError::new(
            "unsupported_plugin",
            format!(
                "{} has no skills, commands, agents, MCP servers, hooks, language servers or plugin code Lacus runs",
                manifest.name
            ),
        ));
    }
    Ok(())
}

/// A source as a client may see it: Git URLs without credentials.
fn source_view(source: &Source) -> Value {
    match source {
        Source::Path { path } => json!({"path": path}),
        Source::Git {
            git,
            reference,
            commit,
            ..
        } => {
            let mut view = json!({"git": acquire::git_url_safe(git), "commit": commit});
            if let Some(reference) = reference {
                view["ref"] = json!(reference);
            }
            view
        }
    }
}

fn entry_view(market: &Market, entry: &Entry, installed: Vec<String>) -> Value {
    let mut view = Map::new();
    view.insert("name".into(), json!(entry.name));
    for key in [
        "displayName",
        "description",
        "version",
        "category",
        "homepage",
    ] {
        if let Some(text) = entry.fields.get(key).and_then(Value::as_str) {
            view.insert(key.into(), json!(text));
        }
    }
    let author = match entry.fields.get("author") {
        Some(Value::String(name)) => Some(name.as_str()),
        Some(author) => author.get("name").and_then(Value::as_str),
        None => None,
    };
    if let Some(author) = author {
        view.insert("author".into(), json!(author));
    }
    let keywords: Vec<&str> = ["keywords", "tags"]
        .iter()
        .filter_map(|key| entry.fields.get(*key).and_then(Value::as_array))
        .flatten()
        .filter_map(Value::as_str)
        .take(12)
        .collect();
    if !keywords.is_empty() {
        view.insert("keywords".into(), json!(keywords));
    }
    let source = match &entry.source {
        EntrySource::Relative(_) => json!({"kind": "market"}),
        EntrySource::Git { url, subdir, .. } => {
            let mut source = json!({"kind": "git", "url": acquire::git_url_safe(url)});
            if let Some(subdir) = subdir {
                source["subdir"] = json!(subdir);
            }
            source
        }
        EntrySource::Unsupported(kind) => json!({"kind": "unsupported", "type": kind}),
    };
    view.insert("source".into(), source);
    let partial = matches!(market.source, Source::Git { .. });
    let components = market
        .local_dir(entry)
        .and_then(|dir| components(&dir, entry, partial));
    let usable = components.as_ref().is_none_or(|components| {
        ["mcp", "hooks", "lsp", "code"]
            .iter()
            .any(|key| components[*key] == true)
            || components["skills"].as_u64().unwrap_or_default() > 0
            || components["commands"].as_u64().unwrap_or_default() > 0
            || components["agents"].as_u64().unwrap_or_default() > 0
    });
    let reason = match &entry.source {
        EntrySource::Unsupported(_) => Some("unsupported_source"),
        _ if !usable => Some("nothing_usable"),
        _ => None,
    };
    if let Some(components) = components {
        view.insert("components".into(), components);
    }
    view.insert("installable".into(), json!(reason.is_none()));
    if let Some(reason) = reason {
        view.insert("reason".into(), json!(reason));
    }
    view.insert("installed".into(), json!(installed));
    Value::Object(view)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct AddParams {
    source: AddSource,
}

#[derive(Deserialize)]
#[serde(untagged, deny_unknown_fields)]
enum AddSource {
    Path {
        path: PathBuf,
    },
    Git {
        git: String,
        #[serde(rename = "ref")]
        reference: Option<String>,
    },
    GitHub {
        github: String,
        #[serde(rename = "ref")]
        reference: Option<String>,
    },
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct NameParams {
    pub name: String,
}

/// Clones `git` at `reference` into `staging` and reads its catalog: only
/// the catalog's `.claude-plugin/` directory is checked out first, then the
/// `.json` and `.md` files of the entries' own directories (§3.8). When the
/// fetched commit equals `unchanged`, the recorded commit of an update, it
/// returns `None` without reading the catalog or widening the checkout.
async fn checkout_market(
    git: &str,
    reference: Option<&str>,
    unchanged: Option<&str>,
    staging: &Staging,
    phase: &(dyn Fn(&str) + Sync),
) -> Result<Option<(String, Catalog)>, PluginError> {
    let commit =
        acquire::fetch_sparse(git, reference, &[CATALOG_PATTERN.to_owned()], staging).await?;
    if unchanged == Some(commit.as_str()) {
        return Ok(None);
    }
    let staging_dir = acquire::work_dir(staging);
    let catalog = tokio::task::spawn_blocking(move || -> Result<Catalog, PluginError> {
        let work = std::fs::canonicalize(&staging_dir)
            .map_err(|error| PluginError::new("acquire_failed", error.to_string()))?;
        Catalog::read(&work)
    })
    .await
    .map_err(task_failed)??;
    acquire::widen_sparse(&checkout_patterns(&catalog), staging).await?;
    phase("check");
    Ok(Some((commit, catalog)))
}

fn task_failed(error: tokio::task::JoinError) -> PluginError {
    PluginError::new("acquire_failed", error.to_string())
}

impl Manager {
    fn markets_path(&self) -> PathBuf {
        self.state.markets_path.clone()
    }

    /// `plugin.market.list` (§3.8): every marketplace with its entries, each
    /// with the installed plugins it was installed as.
    pub(super) async fn market_list(&self) -> Result<Value, PluginError> {
        let path = self.markets_path();
        let record = self.state.record.lock().unwrap().clone();
        tokio::task::spawn_blocking(move || {
            let markets = Markets::read(&path)?;
            let views = markets
                .markets
                .iter()
                .map(|market| {
                    let mut view = json!({
                        "name": market.name,
                        "source": source_view(&market.source),
                        "updated": market.updated,
                    });
                    match Catalog::read(&market.dir) {
                        Ok(catalog) => {
                            if let Some(description) = &catalog.description {
                                view["description"] = json!(description);
                            }
                            if let Some(owner) = &catalog.owner {
                                view["owner"] = json!(owner);
                            }
                            view["plugins"] = catalog
                                .plugins
                                .iter()
                                .map(|entry| {
                                    let installed = record
                                        .installed
                                        .iter()
                                        .filter(|installed| {
                                            installed.origin.as_ref().is_some_and(|origin| {
                                                origin.market.eq_ignore_ascii_case(&market.name)
                                                    && origin.plugin == entry.name
                                            })
                                        })
                                        .map(|installed| installed.id.clone())
                                        .collect();
                                    entry_view(market, entry, installed)
                                })
                                .collect();
                        }
                        Err(error) => {
                            view["plugins"] = json!([]);
                            view["error"] = json!(error.to_string());
                        }
                    }
                    view
                })
                .collect::<Vec<_>>();
            Ok(json!({"markets": views}))
        })
        .await
        .map_err(task_failed)?
    }

    /// `plugin.market.add` (§3.8).
    pub(super) async fn market_add(
        &self,
        params: AddParams,
        phase: &(dyn Fn(&str) + Sync),
    ) -> Result<Value, PluginError> {
        let _markets = self.state.markets_lock.lock().await;
        let path = self.markets_path();
        let read_path = path.clone();
        let mut markets = tokio::task::spawn_blocking(move || Markets::read(&read_path))
            .await
            .map_err(task_failed)??;
        phase("fetch");
        let (catalog, source, dir) = match params.source {
            AddSource::Path { path: source_path } => {
                let display_path = source_path.clone();
                let dir = tokio::task::spawn_blocking(move || {
                    std::fs::canonicalize(&source_path).map_err(|error| {
                        PluginError::new(
                            "invalid_source",
                            format!("{}: {error}", display_path.display()),
                        )
                    })
                })
                .await
                .map_err(task_failed)??;
                phase("check");
                let catalog_dir = dir.clone();
                let catalog = tokio::task::spawn_blocking(move || Catalog::read(&catalog_dir))
                    .await
                    .map_err(task_failed)??;
                (catalog, Source::Path { path: dir.clone() }, dir)
            }
            AddSource::Git { git, reference } => {
                self.fetch_market(&markets, git, reference, phase).await?
            }
            AddSource::GitHub { github, reference } => {
                let git = github_url(&github).ok_or_else(|| {
                    PluginError::new(
                        "invalid_source",
                        format!("{github:?} is not a GitHub owner/repo"),
                    )
                })?;
                self.fetch_market(&markets, git, reference, phase).await?
            }
        };
        let name = catalog.name.clone();
        let plugins = catalog.plugins.len();
        let write_name = name.clone();
        let write_source = source.clone();
        let write_dir = dir.clone();
        let written = tokio::task::spawn_blocking(move || {
            market_key(&write_name)?;
            if markets.find(&write_name).is_ok() {
                return Err(PluginError::new(
                    "market_exists",
                    format!("a marketplace named {write_name:?} is added"),
                ));
            }
            markets.markets.push(Market {
                name: write_name,
                source: write_source,
                dir: write_dir,
                updated: now(),
            });
            markets.write(&path)
        })
        .await
        .map_err(task_failed)?;
        if let Err(error) = written {
            if matches!(source, Source::Git { .. }) {
                self.delete_market_dir(&dir).await;
            }
            return Err(error);
        }
        Ok(json!({"name": name, "plugins": plugins}))
    }

    /// Fetches a marketplace from Git into its sparse checkout and reads
    /// its catalog. A marketplace of the same name refuses it before
    /// anything is placed.
    async fn fetch_market(
        &self,
        markets: &Markets,
        git: String,
        reference: Option<String>,
        phase: &(dyn Fn(&str) + Sync),
    ) -> Result<(Catalog, Source, PathBuf), PluginError> {
        let staging = self.state.dirs.stage_async().await?;
        let outcome = async {
            let Some((commit, catalog)) =
                checkout_market(&git, reference.as_deref(), None, &staging, phase).await?
            else {
                return Err(PluginError::new(
                    "acquire_failed",
                    "the marketplace checkout was not read",
                ));
            };
            let key = market_key(&catalog.name)?;
            if markets.find(&catalog.name).is_ok() {
                return Err(PluginError::new(
                    "market_exists",
                    format!("a marketplace named {:?} is added", catalog.name),
                ));
            }
            let dir = self.place_market(&staging, &key, &commit).await?;
            let source = Source::Git {
                git,
                reference,
                commit,
                subdir: None,
            };
            Ok((catalog, source, dir))
        }
        .await;
        staging.remove_async().await;
        outcome
    }

    /// Moves a marketplace's sparse checkout, the catalog and the entries'
    /// `.json` and `.md` files, to `<home>/plugins/.markets/<key>/<commit>`
    /// without its Git directory, which nothing reads again.
    async fn place_market(
        &self,
        staging: &Staging,
        key: &str,
        commit: &str,
    ) -> Result<PathBuf, PluginError> {
        let dirs = self.state.dirs.clone();
        let git_dir = acquire::work_dir(staging).join(".git");
        let key = key.to_owned();
        let commit = commit.to_owned();
        let target = tokio::task::spawn_blocking(move || {
            let _ = std::fs::remove_dir_all(git_dir);
            let target = dirs.market_dir(&key, &commit)?;
            if target.exists() {
                dirs.delete(&target)?;
            }
            Ok::<_, PluginError>(target)
        })
        .await
        .map_err(task_failed)??;
        staging.place_async(&self.state.dirs, &target).await
    }

    /// Deletes a marketplace checkout, and its name's directory once empty.
    async fn delete_market_dir(&self, dir: &Path) {
        let dirs = self.state.dirs.clone();
        let dir = dir.to_path_buf();
        let _ = tokio::task::spawn_blocking(move || {
            if dirs.delete(&dir).is_ok()
                && let Some(parent) = dir.parent()
                && std::fs::read_dir(parent).is_ok_and(|mut entries| entries.next().is_none())
            {
                let _ = std::fs::remove_dir(parent);
            }
        })
        .await;
    }

    /// `plugin.market.update` (§3.8): a Git marketplace fetches its tip
    /// again; a local one is read again. Installed plugins are not changed:
    /// `plugin.update` takes each to its entry's new source.
    pub(super) async fn market_update(
        &self,
        name: &str,
        phase: &(dyn Fn(&str) + Sync),
    ) -> Result<Value, PluginError> {
        let _markets = self.state.markets_lock.lock().await;
        let path = self.markets_path();
        let read_path = path.clone();
        let mut markets = tokio::task::spawn_blocking(move || Markets::read(&read_path))
            .await
            .map_err(task_failed)??;
        let market = markets.find(name)?.clone();
        let git_source = match &market.source {
            Source::Git {
                git,
                reference,
                commit,
                ..
            } => Some((git.clone(), reference.clone(), commit.clone())),
            _ => None,
        };
        let Some((git, reference, old)) = git_source else {
            phase("check");
            let (name, plugins) = tokio::task::spawn_blocking(move || {
                let catalog = Catalog::read(&market.dir)?;
                touch_market(&mut markets, &market.name, None, &path)?;
                Ok::<_, PluginError>((market.name, catalog.plugins.len()))
            })
            .await
            .map_err(task_failed)??;
            return Ok(json!({"name": name, "changed": false, "plugins": plugins}));
        };
        phase("fetch");
        let staging = self.state.dirs.stage_async().await?;
        let fetched = async {
            let Some((commit, catalog)) = checkout_market(
                &git,
                reference.as_deref(),
                Some(old.as_str()),
                &staging,
                phase,
            )
            .await?
            else {
                return Ok::<_, PluginError>(None);
            };
            let key = market_key(&market.name)?;
            let dir = self.place_market(&staging, &key, &commit).await?;
            Ok(Some((commit, catalog, dir)))
        }
        .await;
        staging.remove_async().await;
        let Some((commit, catalog, dir)) = fetched? else {
            phase("check");
            let (name, plugins) = tokio::task::spawn_blocking(move || {
                let catalog = Catalog::read(&market.dir)?;
                touch_market(&mut markets, &market.name, None, &path)?;
                Ok::<_, PluginError>((market.name, catalog.plugins.len()))
            })
            .await
            .map_err(task_failed)??;
            return Ok(json!({"name": name, "changed": false, "plugins": plugins}));
        };
        let source = Source::Git {
            git,
            reference,
            commit,
            subdir: None,
        };
        let name = market.name.clone();
        let plugins = catalog.plugins.len();
        let cleanup_dir = dir.clone();
        let written = tokio::task::spawn_blocking(move || {
            touch_market(&mut markets, &name, Some((source, dir)), &path)
        })
        .await
        .map_err(task_failed)?;
        if let Err(error) = written {
            self.delete_market_dir(&cleanup_dir).await;
            return Err(error);
        }
        if market.dir != cleanup_dir {
            self.delete_market_dir(&market.dir).await;
        }
        Ok(json!({"name": market.name, "changed": true, "plugins": plugins}))
    }

    /// `plugin.market.remove` (§3.8): the plugins installed from it stay
    /// installed, from their own sources.
    pub(super) async fn market_remove(&self, name: &str) -> Result<Value, PluginError> {
        let _markets = self.state.markets_lock.lock().await;
        let path = self.markets_path();
        let name = name.to_owned();
        let market = tokio::task::spawn_blocking(move || {
            let mut markets = Markets::read(&path)?;
            let market = markets.find(&name)?.clone();
            markets
                .markets
                .retain(|current| current.name != market.name);
            markets.write(&path)?;
            Ok::<_, PluginError>(market)
        })
        .await
        .map_err(task_failed)??;
        if matches!(market.source, Source::Git { .. }) {
            self.delete_market_dir(&market.dir).await;
        }
        Ok(json!({"name": market.name}))
    }

    /// The source an entry of an added marketplace installs from.
    pub(super) async fn market_entry(
        &self,
        market: &str,
        plugin: &str,
    ) -> Result<(String, Resolved, Definition), PluginError> {
        let path = self.markets_path();
        let market = market.to_owned();
        let plugin = plugin.to_owned();
        tokio::task::spawn_blocking(move || {
            let markets = Markets::read(&path)?;
            let market = markets.find(&market)?;
            let catalog = Catalog::read(&market.dir)?;
            let entry = catalog
                .plugins
                .iter()
                .find(|entry| entry.name == plugin)
                .ok_or_else(|| {
                    PluginError::new(
                        "plugin_not_found",
                        format!("{plugin:?} is not in the marketplace {:?}", market.name),
                    )
                })?;
            Ok((
                market.name.clone(),
                market.resolve(entry)?,
                definition(entry),
            ))
        })
        .await
        .map_err(task_failed)?
    }
}

/// Stamps the marketplace `name` as updated now, with its new source and
/// directory when it has them, and writes the record.
fn touch_market(
    markets: &mut Markets,
    name: &str,
    replaced: Option<(Source, PathBuf)>,
    path: &Path,
) -> Result<(), PluginError> {
    let market = markets
        .markets
        .iter_mut()
        .find(|market| market.name == name)
        .ok_or_else(|| market_not_found(name))?;
    market.updated = now();
    if let Some((source, dir)) = replaced {
        market.source = source;
        market.dir = dir;
    }
    markets.write(path)
}
