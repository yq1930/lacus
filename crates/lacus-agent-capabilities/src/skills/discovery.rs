//! Skill discovery and `SKILL.md` parsing, ported from TS
//! `packages/plugin/src/builtin/skill.ts` and `frontmatter.ts`.
use super::{SkillDefinition, SkillIssue};
use crate::skill_settings::{DefinedCommand, PluginSkills};
use std::{
    collections::{BTreeMap, HashSet},
    path::{Path, PathBuf},
    sync::Arc,
};

const SKILL_FILENAME: &str = "SKILL.md";
const MAX_SCAN_FILES: usize = 1000;
const MAX_DEPTH: usize = 10;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum RootKind {
    User,
    Project,
    /// A source a preview or an installation reads; never catalogued.
    Preview,
}

/// One scanned root: parsed skills in traversal order and per-file issues.
#[derive(Debug, Default)]
pub(crate) struct RootSnapshot {
    pub skills: Vec<Arc<SkillDefinition>>,
    pub issues: Vec<SkillIssue>,
}

/// Scans a whole root. A missing root is empty; an unreadable root fails.
pub(crate) fn scan_root(root: &Path, kind: RootKind) -> Result<RootSnapshot, SkillIssue> {
    let unreadable = |error: std::io::Error| SkillIssue::RootUnreadable {
        root: root.to_owned(),
        reason: error.kind().to_string(),
    };
    match std::fs::metadata(root) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(RootSnapshot::default());
        }
        Err(error) => return Err(unreadable(error)),
        Ok(_) => {}
    }
    std::fs::read_dir(root).map_err(unreadable)?;
    let mut scan = Scan {
        root,
        kind,
        count: 0,
        visited: HashSet::new(),
        snapshot: RootSnapshot::default(),
    };
    scan.walk(root, 0);
    if scan.count >= MAX_SCAN_FILES {
        scan.snapshot.issues.push(SkillIssue::ScanLimitReached {
            root: root.to_owned(),
        });
    }
    Ok(scan.snapshot)
}

struct Scan<'a> {
    root: &'a Path,
    kind: RootKind,
    count: usize,
    visited: HashSet<PathBuf>,
    snapshot: RootSnapshot,
}
impl Scan<'_> {
    fn walk(&mut self, dir: &Path, depth: usize) {
        if self.count >= MAX_SCAN_FILES || depth > MAX_DEPTH {
            return;
        }
        let Ok(real) = dir.canonicalize() else {
            return;
        };
        if !self.visited.insert(real) {
            return;
        }
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        let mut names: Vec<_> = entries
            .filter_map(|entry| entry.ok().map(|entry| entry.file_name()))
            .collect();
        names.sort();
        for name in names {
            if self.count >= MAX_SCAN_FILES {
                return;
            }
            let path = dir.join(name);
            if !std::fs::metadata(&path).is_ok_and(|meta| meta.is_dir()) {
                continue;
            }
            let manifest = path.join(SKILL_FILENAME);
            match std::fs::metadata(&manifest) {
                Ok(meta) if meta.is_file() => {
                    self.count += 1;
                    match parse_skill(&manifest, &path, self.root, &self.kind) {
                        Ok(skill) => self.snapshot.skills.push(Arc::new(skill)),
                        Err(issue) => self.snapshot.issues.push(issue),
                    }
                }
                Ok(_) => {}
                Err(_) => self.walk(&path, depth + 1),
            }
        }
    }
}

/// Mirrors TS `getSkillId`.
fn skill_id(skill_dir: &Path, root: &Path, kind: &RootKind) -> String {
    let rel = skill_dir
        .strip_prefix(root)
        .unwrap_or(skill_dir)
        .components()
        .map(|part| part.as_os_str().to_string_lossy())
        .collect::<Vec<_>>()
        .join("/");
    let rel = if rel.trim().is_empty() {
        ".".into()
    } else {
        rel
    };
    match kind {
        RootKind::User => format!("user:{rel}"),
        RootKind::Project => format!(
            "workspace:{}:{rel}",
            root.to_string_lossy().replace('\\', "/")
        ),
        RootKind::Preview => format!("preview:{rel}"),
    }
}

/// Scans one registered plugin: its Skills paths, command paths and defined
/// commands, in that order, into one snapshot.
pub(crate) fn scan_plugin(plugin: &str, registration: &PluginSkills) -> RootSnapshot {
    let mut scan = PluginScan {
        plugin,
        registration,
        count: 0,
        seen_manifests: HashSet::new(),
        seen_commands: HashSet::new(),
        visited_skill_dirs: HashSet::new(),
        visited_command_dirs: HashSet::new(),
        used_ids: HashSet::new(),
        snapshot: RootSnapshot::default(),
    };
    for path in &registration.skills {
        if scan.limit_reached() {
            break;
        }
        scan.scan_skills_path(path);
    }
    for path in &registration.commands {
        if scan.limit_reached() {
            break;
        }
        scan.scan_commands_path(path);
    }
    for defined in &registration.defined {
        if scan.limit_reached() {
            break;
        }
        scan.scan_defined_command(defined);
    }
    if scan.limit_reached() {
        scan.snapshot.issues.push(SkillIssue::ScanLimitReached {
            root: registration.dir.clone(),
        });
    }
    scan.snapshot
}

struct PluginScan<'a> {
    plugin: &'a str,
    registration: &'a PluginSkills,
    count: usize,
    seen_manifests: HashSet<PathBuf>,
    seen_commands: HashSet<PathBuf>,
    visited_skill_dirs: HashSet<PathBuf>,
    visited_command_dirs: HashSet<PathBuf>,
    used_ids: HashSet<String>,
    snapshot: RootSnapshot,
}

impl PluginScan<'_> {
    fn limit_reached(&self) -> bool {
        self.count >= MAX_SCAN_FILES
    }

    fn unique_id(&mut self, primary: String, fallback: String) -> Option<String> {
        if self.used_ids.insert(primary.clone()) {
            return Some(primary);
        }
        if self.used_ids.insert(fallback.clone()) {
            return Some(fallback);
        }
        None
    }

    fn scan_skills_path(&mut self, path: &Path) {
        if self.limit_reached() {
            return;
        }
        match std::fs::metadata(path) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return,
            Err(error) => {
                self.snapshot.issues.push(SkillIssue::RootUnreadable {
                    root: path.to_owned(),
                    reason: error.kind().to_string(),
                });
                return;
            }
            Ok(_) => {}
        }
        if let Err(error) = std::fs::read_dir(path) {
            self.snapshot.issues.push(SkillIssue::RootUnreadable {
                root: path.to_owned(),
                reason: error.kind().to_string(),
            });
            return;
        }
        let manifest = path.join(SKILL_FILENAME);
        if std::fs::metadata(&manifest).is_ok_and(|meta| meta.is_file()) {
            self.add_skill(path, &manifest, path, true);
        } else {
            self.walk_skills(path, 0, path);
        }
    }

    fn walk_skills(&mut self, dir: &Path, depth: usize, skills_root: &Path) {
        if self.limit_reached() || depth > MAX_DEPTH {
            return;
        }
        let Ok(real) = dir.canonicalize() else {
            return;
        };
        if !self.visited_skill_dirs.insert(real) {
            return;
        }
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        let mut names: Vec<_> = entries
            .filter_map(|entry| entry.ok().map(|entry| entry.file_name()))
            .collect();
        names.sort();
        for name in names {
            if self.limit_reached() {
                return;
            }
            let name = name.to_string_lossy().into_owned();
            if name.starts_with('.') {
                continue;
            }
            let path = dir.join(&name);
            if !std::fs::metadata(&path).is_ok_and(|meta| meta.is_dir()) {
                continue;
            }
            let manifest = path.join(SKILL_FILENAME);
            match std::fs::metadata(&manifest) {
                Ok(meta) if meta.is_file() => {
                    self.add_skill(&path, &manifest, skills_root, false);
                }
                Ok(_) => {}
                Err(_) => self.walk_skills(&path, depth + 1, skills_root),
            }
        }
    }

    fn add_skill(&mut self, skill_dir: &Path, manifest: &Path, skills_root: &Path, direct: bool) {
        if self.limit_reached() {
            return;
        }
        let canonical = manifest
            .canonicalize()
            .unwrap_or_else(|_| manifest.to_owned());
        if !self.seen_manifests.insert(canonical) {
            return;
        }
        self.count += 1;
        let text = match read_skill_text(manifest) {
            Ok(text) => text,
            Err(issue) => {
                self.snapshot.issues.push(issue);
                return;
            }
        };
        let fallback_name = skill_dir
            .file_name()
            .map(|name| name.to_string_lossy().into_owned());
        let mut parsed = match parse_skill_text(manifest, &text, fallback_name.as_deref(), None) {
            Ok(parsed) => parsed,
            Err(issue) => {
                self.snapshot.issues.push(issue);
                return;
            }
        };
        let rel = if direct {
            let plugin_dir = self.registration.dir.as_path();
            let same_dir = match (skill_dir.canonicalize(), plugin_dir.canonicalize()) {
                (Ok(path), Ok(plugin)) => path == plugin,
                _ => skill_dir == plugin_dir,
            };
            if same_dir {
                ".".to_owned()
            } else {
                skill_dir
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .filter(|name| !name.is_empty())
                    .unwrap_or_else(|| plugin_rel(skill_dir, skills_root))
            }
        } else {
            plugin_rel(skill_dir, skills_root)
        };
        let primary = format!("plugin:{}:{}", self.plugin, rel);
        let fallback = format!(
            "plugin:{}:{}",
            self.plugin,
            plugin_rel(skill_dir, &self.registration.dir)
        );
        let Some(id) = self.unique_id(primary, fallback) else {
            return;
        };
        let base_name = parsed.name;
        parsed.name = apply_namespace(self.registration.namespace.as_deref(), &base_name);
        let definition = build_definition(
            parsed,
            id,
            manifest.to_owned(),
            skill_dir,
            skills_root,
            Some(&self.registration.dir),
        );
        self.snapshot.skills.push(Arc::new(definition));
    }

    fn scan_commands_path(&mut self, path: &Path) {
        if self.limit_reached() {
            return;
        }
        let Ok(meta) = std::fs::metadata(path) else {
            return;
        };
        if meta.is_file() {
            if is_markdown(path) {
                self.add_command_file(path, path, true, &[]);
            }
        } else if meta.is_dir() {
            self.walk_commands(path, 0, path, &[]);
        }
    }

    fn walk_commands(
        &mut self,
        dir: &Path,
        depth: usize,
        commands_root: &Path,
        segments: &[String],
    ) {
        if self.limit_reached() || depth > MAX_DEPTH {
            return;
        }
        let Ok(real) = dir.canonicalize() else {
            return;
        };
        if !self.visited_command_dirs.insert(real) {
            return;
        }
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        let mut names: Vec<_> = entries
            .filter_map(|entry| entry.ok().map(|entry| entry.file_name()))
            .collect();
        names.sort();
        for name in names {
            if self.limit_reached() {
                return;
            }
            let name = name.to_string_lossy().into_owned();
            if name.starts_with('.') {
                continue;
            }
            let path = dir.join(&name);
            let Ok(meta) = std::fs::metadata(&path) else {
                continue;
            };
            if meta.is_dir() {
                let mut child_segments = segments.to_vec();
                child_segments.push(name);
                self.walk_commands(&path, depth + 1, commands_root, &child_segments);
            } else if meta.is_file() && is_markdown(&path) {
                self.add_command_file(&path, commands_root, false, segments);
            }
        }
    }

    fn add_command_file(
        &mut self,
        file: &Path,
        commands_root: &Path,
        direct: bool,
        subdirs: &[String],
    ) {
        if self.limit_reached() {
            return;
        }
        let canonical = file.canonicalize().unwrap_or_else(|_| file.to_owned());
        if !self.seen_commands.insert(canonical) {
            return;
        }
        self.count += 1;
        let text = match read_skill_text(file) {
            Ok(text) => text,
            Err(issue) => {
                self.snapshot.issues.push(issue);
                return;
            }
        };
        let file_name = file
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        let fallback_name = file_name.strip_suffix(".md").unwrap_or(&file_name);
        let mut parsed = match parse_skill_text(file, &text, Some(fallback_name), None) {
            Ok(parsed) => parsed,
            Err(issue) => {
                self.snapshot.issues.push(issue);
                return;
            }
        };
        let base_name = if subdirs.is_empty() {
            parsed.name.clone()
        } else {
            let mut parts = subdirs.to_vec();
            parts.push(parsed.name.clone());
            parts.join(":")
        };
        parsed.name = apply_namespace(self.registration.namespace.as_deref(), &base_name);
        let rel = if direct {
            file.file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_else(|| plugin_rel(file, commands_root))
        } else {
            plugin_rel(file, commands_root)
        };
        let primary = format!("plugin:{}:command:{}", self.plugin, rel);
        let fallback = format!(
            "plugin:{}:command:{}",
            self.plugin,
            plugin_rel(file, &self.registration.dir)
        );
        let Some(id) = self.unique_id(primary, fallback) else {
            return;
        };
        let file_dir = file
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or(if direct {
                Path::new(".")
            } else {
                commands_root
            });
        let skills_dir = if direct { file_dir } else { commands_root };
        let definition = build_definition(
            parsed,
            id,
            file.to_owned(),
            file_dir,
            skills_dir,
            Some(&self.registration.dir),
        );
        self.snapshot.skills.push(Arc::new(definition));
    }

    fn scan_defined_command(&mut self, defined: &DefinedCommand) {
        if self.limit_reached() {
            return;
        }
        self.count += 1;
        let text;
        let issue_path;
        let file_path;
        let skill_dir;
        if let Some(source) = &defined.source {
            text = match read_skill_text(source) {
                Ok(text) => text,
                Err(issue) => {
                    self.snapshot.issues.push(issue);
                    return;
                }
            };
            issue_path = source.clone();
            file_path = source.clone();
            skill_dir = source
                .parent()
                .filter(|parent| !parent.as_os_str().is_empty())
                .map(|parent| parent.to_path_buf())
                .unwrap_or_else(|| self.registration.dir.clone());
        } else if let Some(content) = &defined.content {
            text = content.clone();
            issue_path = self.registration.dir.clone();
            file_path = self.registration.dir.clone();
            skill_dir = self.registration.dir.clone();
        } else {
            self.snapshot.issues.push(SkillIssue::InvalidManifest {
                path: self.registration.dir.clone(),
                reason: "missing source or content".into(),
            });
            return;
        }
        let mut parsed = match parse_skill_text(
            &issue_path,
            &text,
            Some(defined.name.as_str()),
            defined.description.as_deref(),
        ) {
            Ok(parsed) => parsed,
            Err(issue) => {
                self.snapshot.issues.push(issue);
                return;
            }
        };
        parsed.name = defined.name.clone();
        if let Some(hint) = defined.argument_hint.as_deref().map(str::trim)
            && !hint.is_empty()
        {
            parsed.argument_hint = Some(hint.to_owned());
        }
        if !defined.allowed_tools.is_empty() {
            parsed.allowed_tools = normalize_allowed_tool_items(defined.allowed_tools.clone());
        }
        let base_name = parsed.name;
        parsed.name = apply_namespace(self.registration.namespace.as_deref(), &base_name);
        let primary = format!("plugin:{}:command:{}", self.plugin, defined.name);
        let fallback = format!(
            "plugin:{}:command:{}",
            self.plugin,
            plugin_rel(&file_path, &self.registration.dir)
        );
        let Some(id) = self.unique_id(primary, fallback) else {
            return;
        };
        let definition = build_definition(
            parsed,
            id,
            file_path,
            &skill_dir,
            &self.registration.dir,
            Some(&self.registration.dir),
        );
        self.snapshot.skills.push(Arc::new(definition));
    }
}

fn apply_namespace(namespace: Option<&str>, name: &str) -> String {
    match namespace {
        Some(namespace) => format!("{namespace}:{name}"),
        None => name.to_owned(),
    }
}

fn plugin_rel(path: &Path, base: &Path) -> String {
    let rel = path.strip_prefix(base).unwrap_or(path);
    let joined = rel
        .components()
        .map(|part| part.as_os_str().to_string_lossy())
        .collect::<Vec<_>>()
        .join("/");
    if joined.is_empty() {
        ".".into()
    } else {
        joined
    }
}

fn is_markdown(path: &Path) -> bool {
    path.extension().and_then(|extension| extension.to_str()) == Some("md")
}

struct ParsedSkillText {
    name: String,
    description: String,
    allowed_tools: Vec<String>,
    argument_hint: Option<String>,
    arguments: Vec<String>,
    model_invocable: bool,
    user_invocable: bool,
    body: String,
}

fn read_skill_text(path: &Path) -> Result<String, SkillIssue> {
    let bytes = std::fs::read(path).map_err(|error| SkillIssue::Unreadable {
        path: path.to_owned(),
        reason: error.kind().to_string(),
    })?;
    String::from_utf8(bytes).map_err(|_| SkillIssue::InvalidManifest {
        path: path.to_owned(),
        reason: "not valid UTF-8".into(),
    })
}

fn parse_skill(
    manifest: &Path,
    skill_dir: &Path,
    root: &Path,
    kind: &RootKind,
) -> Result<SkillDefinition, SkillIssue> {
    let text = read_skill_text(manifest)?;
    let fallback_name = skill_dir
        .file_name()
        .map(|name| name.to_string_lossy().into_owned());
    let parsed = parse_skill_text(manifest, &text, fallback_name.as_deref(), None)?;
    Ok(build_definition(
        parsed,
        skill_id(skill_dir, root, kind),
        manifest.to_owned(),
        skill_dir,
        root,
        None,
    ))
}

fn parse_skill_text(
    path: &Path,
    input: &str,
    fallback_name: Option<&str>,
    description_override: Option<&str>,
) -> Result<ParsedSkillText, SkillIssue> {
    let invalid = |reason: &str| SkillIssue::InvalidManifest {
        path: path.to_owned(),
        reason: reason.into(),
    };
    let (data, body) = parse_frontmatter(input).map_err(|()| invalid("invalid frontmatter"))?;
    let field = |key: &str| match data.get(key) {
        Some(Yaml::Str(value) | Yaml::Scalar(value)) if !value.trim().is_empty() => {
            Some(value.trim().to_owned())
        }
        _ => None,
    };
    let name = match field("name") {
        Some(name) => name,
        None => match fallback_name.filter(|name| !name.trim().is_empty()) {
            Some(name) => name.to_owned(),
            None => return Err(invalid("missing name")),
        },
    };
    let description = match description_override
        .map(str::trim)
        .filter(|description| !description.is_empty())
    {
        Some(description) => description.to_owned(),
        None => match field("description") {
            Some(description) => description,
            None => body
                .lines()
                .map(str::trim)
                .find(|line| !line.is_empty())
                .map(|line| line.trim_start_matches('#').trim().to_owned())
                .filter(|line| !line.is_empty())
                .ok_or_else(|| invalid("missing description"))?,
        },
    };
    let arguments = match data.get("arguments") {
        None => Vec::new(),
        Some(Yaml::List(items)) => items.clone(),
        Some(Yaml::Str(value)) | Some(Yaml::Scalar(value)) => {
            value.split_whitespace().map(str::to_owned).collect()
        }
        Some(Yaml::Other) => return Err(invalid("invalid arguments")),
    };
    if arguments.iter().any(|name| !valid_argument_name(name)) {
        return Err(invalid("invalid arguments"));
    }
    let model_invocable = match data.get("disable-model-invocation") {
        Some(value) => {
            !yaml_bool(value).ok_or_else(|| invalid("invalid disable-model-invocation"))?
        }
        None => true,
    };
    let user_invocable = match data.get("user-invocable") {
        Some(value) => yaml_bool(value).ok_or_else(|| invalid("invalid user-invocable"))?,
        None => true,
    };
    if body.is_empty() {
        return Err(invalid("empty body"));
    }
    Ok(ParsedSkillText {
        name,
        description,
        allowed_tools: normalize_allowed_tools(
            data.get("allowedTools")
                .or_else(|| data.get("allowed-tools")),
        ),
        argument_hint: parse_argument_hint(data.get("argument-hint")),
        arguments,
        model_invocable,
        user_invocable,
        body,
    })
}

fn build_definition(
    parsed: ParsedSkillText,
    id: String,
    file_path: PathBuf,
    skill_dir: &Path,
    skills_dir: &Path,
    plugin_dir: Option<&Path>,
) -> SkillDefinition {
    let body = substitute_body(&parsed.body, skill_dir, skills_dir, plugin_dir);
    SkillDefinition {
        id,
        name: parsed.name,
        description: parsed.description,
        allowed_tools: parsed.allowed_tools,
        argument_hint: parsed.argument_hint,
        arguments: parsed.arguments,
        model_invocable: parsed.model_invocable,
        user_invocable: parsed.user_invocable,
        file_path,
        body,
    }
}

fn substitute_body(
    body: &str,
    skill_dir: &Path,
    skills_dir: &Path,
    plugin_dir: Option<&Path>,
) -> String {
    let skill_dir = skill_dir.to_string_lossy();
    let skills_dir = skills_dir.to_string_lossy();
    let mut body = body
        .replace("${SKILL_ROOT}", &skill_dir)
        .replace("${CLAUDE_SKILL_DIR}", &skill_dir)
        .replace("${SKILLS_DIR}", &skills_dir);
    if let Some(plugin_dir) = plugin_dir {
        let plugin_dir = plugin_dir.to_string_lossy();
        body = body
            .replace("${CLAUDE_PLUGIN_ROOT}", &plugin_dir)
            .replace("${LACUS_PLUGIN_ROOT}", &plugin_dir);
    }
    body
}

fn valid_argument_name(name: &str) -> bool {
    let mut chars = name.chars();
    matches!(chars.next(), Some(c) if c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn parse_argument_hint(raw: Option<&Yaml>) -> Option<String> {
    match raw {
        Some(Yaml::Str(value) | Yaml::Scalar(value)) => {
            let value = value.trim();
            (!value.is_empty()).then(|| value.to_owned())
        }
        Some(Yaml::List(items)) if !items.is_empty() => Some(format!("[{}]", items.join(", "))),
        _ => None,
    }
}

fn yaml_bool(value: &Yaml) -> Option<bool> {
    let raw = match value {
        Yaml::Str(value) | Yaml::Scalar(value) => value.trim(),
        _ => return None,
    };
    match raw.to_ascii_lowercase().as_str() {
        "true" | "yes" | "on" | "1" => Some(true),
        "false" | "no" | "off" | "0" => Some(false),
        _ => None,
    }
}

/// Mirrors TS `normalizeAllowedTools`; descriptive only.
fn normalize_allowed_tools(raw: Option<&Yaml>) -> Vec<String> {
    let items: Vec<String> = match raw {
        Some(Yaml::Str(item)) => split_allowed_tools(item),
        Some(Yaml::List(items)) => items.clone(),
        _ => return Vec::new(),
    };
    normalize_allowed_tool_items(items)
}

/// Normalizes raw tool names like frontmatter `allowed-tools`; descriptive
/// only.
fn normalize_allowed_tool_items(items: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut result = std::collections::BTreeSet::new();
    for item in items {
        let trimmed = item.trim();
        if trimmed.is_empty() {
            continue;
        }
        let mut name = trimmed;
        if let Some(open) = trimmed.find('(')
            && trimmed.ends_with(')')
            && open > 0
            && open + 2 < trimmed.len()
            && trimmed[..open]
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_')
        {
            name = &trimmed[..open];
        }
        let name = name.to_lowercase();
        result.insert(match name.as_str() {
            "bash" | "shell" => "exec".to_owned(),
            _ => name,
        });
    }
    result.into_iter().collect()
}

/// Splits an `allowed-tools` string at commas or whitespace outside
/// parentheses.
fn split_allowed_tools(value: &str) -> Vec<String> {
    let mut items = Vec::new();
    let mut current = String::new();
    let mut depth = 0usize;
    for c in value.chars() {
        if c == '(' {
            depth += 1;
            current.push(c);
        } else if c == ')' {
            depth = depth.saturating_sub(1);
            current.push(c);
        } else if depth == 0 && (c == ',' || c.is_whitespace()) {
            let trimmed = current.trim();
            if !trimmed.is_empty() {
                items.push(trimmed.to_owned());
            }
            current.clear();
        } else {
            current.push(c);
        }
    }
    let trimmed = current.trim();
    if !trimmed.is_empty() {
        items.push(trimmed.to_owned());
    }
    items
}

#[derive(Debug, Clone, PartialEq)]
enum Yaml {
    Str(String),
    Scalar(String),
    List(Vec<String>),
    Other,
}

/// Mirrors TS `parseSkillFile` over `parseFrontmatter`: frontmatter is
/// optional; a file that starts with `---` must close it and parse.
fn parse_frontmatter(input: &str) -> Result<(BTreeMap<String, Yaml>, String), ()> {
    let text = input.trim_start_matches('\u{feff}').trim_start();
    if !text.starts_with("---") {
        return Ok((BTreeMap::new(), text.trim().to_owned()));
    }
    let after_open = 3 + text[3..].find('\n').ok_or(())?;
    let close = after_open + text[after_open..].find("\n---").ok_or(())?;
    let block = text.get(after_open + 1..close).unwrap_or("");
    let body = text.get(close + 4..).unwrap_or("").trim().to_owned();
    let data = parse_simple_yaml(block).ok_or(())?;
    Ok((data, body))
}

/// Mirrors TS `parseSimpleYaml`; `None` where TS throws.
fn parse_simple_yaml(block: &str) -> Option<BTreeMap<String, Yaml>> {
    let lines: Vec<&str> = block.split('\n').collect();
    let mut result = BTreeMap::new();
    let mut i = 0;
    while i < lines.len() {
        let trimmed = lines[i].trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            i += 1;
            continue;
        }
        let Some(colon) = trimmed.find(':') else {
            i += 1;
            continue;
        };
        let key = trimmed[..colon].trim().to_owned();
        let raw = strip_inline_comment(trimmed[colon + 1..].trim());
        if matches!(raw, "|" | "|-" | ">" | ">-") {
            let (collected, next) = collect_indented_block(&lines, i + 1);
            let value = if raw.starts_with('|') {
                collected.join("\n")
            } else {
                collected
                    .join(" ")
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ")
            };
            let value = if raw.ends_with('-') {
                value
            } else {
                format!("{value}\n")
            };
            result.insert(key, Yaml::Str(value));
            i = next;
            continue;
        }
        if raw.is_empty() {
            let mut items = Vec::new();
            let mut j = i + 1;
            while j < lines.len() {
                let next = lines[j].trim();
                if let Some(item) = next.strip_prefix("- ") {
                    items.push(unquote(strip_inline_comment(item)).to_owned());
                    j += 1;
                } else if next.is_empty() || next.starts_with('#') {
                    j += 1;
                } else {
                    break;
                }
            }
            if items.is_empty() {
                result.insert(key, Yaml::Str(String::new()));
                i += 1;
            } else {
                result.insert(key, Yaml::List(items));
                i = j;
            }
            continue;
        }
        if raw.starts_with('[') {
            let inner = raw.strip_suffix(']')?;
            let inner = &inner[1..];
            let items = if inner.trim().is_empty() {
                Vec::new()
            } else {
                inner
                    .split(',')
                    .map(|item| unquote(item.trim()).to_owned())
                    .collect()
            };
            result.insert(key, Yaml::List(items));
            i += 1;
            continue;
        }
        result.insert(key, parse_scalar(raw));
        i += 1;
    }
    Some(result)
}

/// Strips a YAML inline comment from one single-line value: a leading `#`
/// yields an empty value, a quoted value ends at its closing quote when only
/// a comment or whitespace follows, and an unquoted value ends at the first
/// `#` preceded by whitespace.
fn strip_inline_comment(raw: &str) -> &str {
    let value = raw.trim();
    if value.starts_with('#') {
        return "";
    }
    if value.starts_with('"') || value.starts_with('\'') {
        let quote = value.as_bytes()[0] as char;
        if let Some(offset) = value[1..].find(quote) {
            let end = 1 + offset + 1;
            let rest = value[end..].trim();
            if rest.is_empty() || rest.starts_with('#') {
                return &value[..end];
            }
        }
        return value;
    }
    let mut previous_whitespace = false;
    for (index, ch) in value.char_indices() {
        if ch == '#' && index > 0 && previous_whitespace {
            return value[..index].trim();
        }
        previous_whitespace = ch.is_whitespace();
    }
    value
}

fn collect_indented_block(lines: &[&str], start: usize) -> (Vec<String>, usize) {
    let mut collected = Vec::new();
    let mut indent = None;
    let mut j = start;
    while j < lines.len() {
        let raw = lines[j];
        if raw.trim().is_empty() {
            collected.push(String::new());
            j += 1;
            continue;
        }
        let leading = raw.len() - raw.trim_start().len();
        let indent = *indent.get_or_insert(leading);
        if leading < indent {
            break;
        }
        collected.push(raw[indent..].to_owned());
        j += 1;
    }
    while collected.last().is_some_and(String::is_empty) {
        collected.pop();
    }
    (collected, j)
}

fn parse_scalar(raw: &str) -> Yaml {
    if matches!(raw, "null" | "~") {
        return Yaml::Other;
    }
    let unquoted = unquote(raw);
    if unquoted.len() != raw.len() {
        return Yaml::Str(unquoted.to_owned());
    }
    if matches!(raw, "true" | "false") || raw.parse::<f64>().is_ok_and(|number| !number.is_nan()) {
        return Yaml::Scalar(raw.to_owned());
    }
    Yaml::Str(raw.to_owned())
}

fn unquote(s: &str) -> &str {
    if s.len() >= 2
        && ((s.starts_with('"') && s.ends_with('"')) || (s.starts_with('\'') && s.ends_with('\'')))
    {
        &s[1..s.len() - 1]
    } else {
        s
    }
}
