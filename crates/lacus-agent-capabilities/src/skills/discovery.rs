//! Skill discovery and `SKILL.md` parsing, ported from TS
//! `packages/plugin/src/builtin/skill.ts`; frontmatter parsing lives in
//! `crate::frontmatter`.
use super::{SkillDefinition, SkillIssue};
use crate::frontmatter::{Frontmatter, Yaml, parse_frontmatter};
use crate::skill_settings::{DefinedCommand, PluginSkills};
use std::{
    collections::HashSet,
    io::Read,
    path::{Path, PathBuf},
    sync::Arc,
};

const SKILL_FILENAME: &str = "SKILL.md";
const MAX_SCAN_FILES: usize = 1000;
const MAX_DEPTH: usize = 10;
const MAX_SKILL_FILE_BYTES: u64 = 1024 * 1024;
const COMPARE_CHUNK_BYTES: usize = 16 * 1024;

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
    let canonical_root = (kind == RootKind::Project)
        .then(|| root.canonicalize().ok())
        .flatten();
    let mut scan = Scan {
        root,
        canonical_root,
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
    canonical_root: Option<PathBuf>,
    kind: RootKind,
    count: usize,
    visited: HashSet<PathBuf>,
    snapshot: RootSnapshot,
}
impl Scan<'_> {
    fn within_project_root(&self, canonical: &Path) -> bool {
        if self.kind != RootKind::Project {
            return true;
        }
        self.canonical_root
            .as_ref()
            .is_some_and(|root| canonical.starts_with(root))
    }

    fn walk(&mut self, dir: &Path, depth: usize) {
        if self.count >= MAX_SCAN_FILES || depth > MAX_DEPTH {
            return;
        }
        let Ok(real) = dir.canonicalize() else {
            return;
        };
        if !self.within_project_root(&real) {
            return;
        }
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
                    if self.kind == RootKind::Project
                        && !manifest
                            .canonicalize()
                            .is_ok_and(|real_manifest| self.within_project_root(&real_manifest))
                    {
                        continue;
                    }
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

/// Appends the Skills and commands of a scope's Claude Code directory
/// (`~/.claude` or a project's `.claude`) to the scope's `snapshot`, after its
/// own root: `skills/` as Skill directories and `commands/` as command files, as
/// Claude Code reads them. A file already found (through a symbolic link) or a
/// Skill whose name and file equal an earlier one's is left out without an
/// issue. A missing directory adds nothing.
pub(crate) fn scan_claude(claude: &Path, kind: &RootKind, snapshot: &mut RootSnapshot) {
    let seen = snapshot
        .skills
        .iter()
        .map(|skill| {
            skill
                .file_path
                .canonicalize()
                .unwrap_or_else(|_| skill.file_path.clone())
        })
        .collect();
    let canonical_claude = (*kind == RootKind::Project)
        .then(|| claude.canonicalize().ok())
        .flatten();
    let mut scan = ClaudeScan {
        claude,
        canonical_claude,
        kind,
        count: 0,
        seen,
        visited: HashSet::new(),
        snapshot,
    };
    scan.scan_skills_root();
    scan.scan_commands_root();
    if scan.count >= MAX_SCAN_FILES {
        scan.snapshot.issues.push(SkillIssue::ScanLimitReached {
            root: claude.to_owned(),
        });
    }
}

struct ClaudeScan<'a> {
    claude: &'a Path,
    canonical_claude: Option<PathBuf>,
    kind: &'a RootKind,
    count: usize,
    seen: HashSet<PathBuf>,
    visited: HashSet<PathBuf>,
    snapshot: &'a mut RootSnapshot,
}

impl ClaudeScan<'_> {
    fn within_project_root(&self, canonical: &Path) -> bool {
        if *self.kind != RootKind::Project {
            return true;
        }
        self.canonical_claude
            .as_ref()
            .is_some_and(|root| canonical.starts_with(root))
    }

    fn limit_reached(&self) -> bool {
        self.count >= MAX_SCAN_FILES
    }

    fn check_root_dir(&mut self, path: &Path) -> bool {
        match std::fs::metadata(path) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return false,
            Err(error) => {
                self.snapshot.issues.push(SkillIssue::RootUnreadable {
                    root: path.to_owned(),
                    reason: error.kind().to_string(),
                });
                return false;
            }
            Ok(meta) if !meta.is_dir() => return false,
            Ok(_) => {}
        }
        if let Err(error) = std::fs::read_dir(path) {
            self.snapshot.issues.push(SkillIssue::RootUnreadable {
                root: path.to_owned(),
                reason: error.kind().to_string(),
            });
            return false;
        }
        true
    }

    fn scan_skills_root(&mut self) {
        if self.limit_reached() {
            return;
        }
        let root = self.claude.join("skills");
        if !self.check_root_dir(&root) {
            return;
        }
        self.walk_skills(&root, 0, &root);
    }

    fn walk_skills(&mut self, dir: &Path, depth: usize, skills_root: &Path) {
        if self.limit_reached() || depth > MAX_DEPTH {
            return;
        }
        let Ok(real) = dir.canonicalize() else {
            return;
        };
        if !self.within_project_root(&real) {
            return;
        }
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
            if depth == 0 && name.eq_ignore_ascii_case("synced") {
                continue;
            }
            let manifest = path.join(SKILL_FILENAME);
            match std::fs::metadata(&manifest) {
                Ok(meta) if meta.is_file() => {
                    self.add_skill(&path, &manifest, skills_root);
                }
                Ok(_) => {}
                Err(_) => self.walk_skills(&path, depth + 1, skills_root),
            }
        }
    }

    fn add_skill(&mut self, skill_dir: &Path, manifest: &Path, skills_root: &Path) {
        if self.limit_reached() {
            return;
        }
        let canonical = match manifest.canonicalize() {
            Ok(path) => path,
            Err(_) if *self.kind == RootKind::Project => return,
            Err(_) => manifest.to_owned(),
        };
        if !self.within_project_root(&canonical) {
            return;
        }
        if !self.seen.insert(canonical) {
            return;
        }
        self.count += 1;
        let mut skill = match parse_skill(manifest, skill_dir, skills_root, self.kind) {
            Ok(skill) => skill,
            Err(issue) => {
                self.snapshot.issues.push(issue);
                return;
            }
        };
        if self.same_content(&skill.name, manifest) {
            return;
        }
        skill.id = claude_id(skill_dir, self.claude, self.kind);
        self.snapshot.skills.push(Arc::new(skill));
    }

    fn scan_commands_root(&mut self) {
        if self.limit_reached() {
            return;
        }
        let root = self.claude.join("commands");
        if !self.check_root_dir(&root) {
            return;
        }
        self.visited.clear();
        self.walk_commands(&root, 0, &root, &[]);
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
        if !self.within_project_root(&real) {
            return;
        }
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
                self.add_command_file(&path, commands_root, segments);
            }
        }
    }

    fn add_command_file(&mut self, file: &Path, commands_root: &Path, segments: &[String]) {
        if self.limit_reached() {
            return;
        }
        let canonical = match file.canonicalize() {
            Ok(path) => path,
            Err(_) if *self.kind == RootKind::Project => return,
            Err(_) => file.to_owned(),
        };
        if !self.within_project_root(&canonical) {
            return;
        }
        if !self.seen.insert(canonical) {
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
        let stem = file_name.strip_suffix(".md").unwrap_or(&file_name);
        let mut parsed = match parse_skill_text(file, &text, Some(stem), None) {
            Ok(parsed) => parsed,
            Err(issue) => {
                self.snapshot.issues.push(issue);
                return;
            }
        };
        let mut name_parts = segments.to_vec();
        name_parts.push(stem.to_owned());
        parsed.name = name_parts.join(":");
        if self.same_content(&parsed.name, file) {
            return;
        }
        let file_dir = file.parent().unwrap_or(commands_root);
        let definition = build_definition(
            parsed,
            claude_id(file, self.claude, self.kind),
            file.to_owned(),
            file_dir,
            commands_root,
            None,
        );
        self.snapshot.skills.push(Arc::new(definition));
    }

    fn same_content(&self, name: &str, file: &Path) -> bool {
        if !self.snapshot.skills.iter().any(|skill| skill.name == name) {
            return false;
        }
        let Ok(metadata) = std::fs::metadata(file) else {
            return false;
        };
        if !metadata.is_file() || metadata.len() > MAX_SKILL_FILE_BYTES {
            return false;
        }
        let size = metadata.len();
        self.snapshot.skills.iter().any(|skill| {
            skill.name == name
                && std::fs::metadata(&skill.file_path)
                    .is_ok_and(|other| other.is_file() && other.len() == size)
                && same_file_content(file, &skill.file_path)
        })
    }
}

fn same_file_content(left: &Path, right: &Path) -> bool {
    let (Ok(mut left), Ok(mut right)) = (std::fs::File::open(left), std::fs::File::open(right))
    else {
        return false;
    };
    let mut left_buffer = [0u8; COMPARE_CHUNK_BYTES];
    let mut right_buffer = [0u8; COMPARE_CHUNK_BYTES];
    let mut total = 0u64;
    loop {
        let left_read = match fill_chunk(&mut left, &mut left_buffer) {
            Ok(read) => read,
            Err(_) => return false,
        };
        let right_read = match fill_chunk(&mut right, &mut right_buffer) {
            Ok(read) => read,
            Err(_) => return false,
        };
        if left_read != right_read {
            return false;
        }
        if left_read == 0 {
            return true;
        }
        total = total.saturating_add(left_read as u64);
        if total > MAX_SKILL_FILE_BYTES {
            return false;
        }
        if left_buffer[..left_read] != right_buffer[..right_read] {
            return false;
        }
    }
}

fn fill_chunk(file: &mut std::fs::File, buffer: &mut [u8]) -> std::io::Result<usize> {
    let mut filled = 0;
    while filled < buffer.len() {
        match file.read(&mut buffer[filled..]) {
            Ok(0) => break,
            Ok(read) => filled += read,
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
    Ok(filled)
}

/// The id of a Skill or command under a scope's Claude Code directory.
fn claude_id(path: &Path, claude: &Path, kind: &RootKind) -> String {
    let rel = plugin_rel(path, claude);
    match kind {
        RootKind::User => format!("claude:{rel}"),
        RootKind::Project | RootKind::Preview => format!(
            "workspace:{}:{rel}",
            claude.to_string_lossy().replace('\\', "/")
        ),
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
    when_to_use: Option<String>,
    allowed_tools: Vec<String>,
    argument_hint: Option<String>,
    arguments: Vec<String>,
    model_invocable: bool,
    user_invocable: bool,
    body: String,
}

fn read_skill_text(path: &Path) -> Result<String, SkillIssue> {
    let unreadable = |reason: String| SkillIssue::Unreadable {
        path: path.to_owned(),
        reason,
    };
    let file = std::fs::File::open(path).map_err(|error| unreadable(error.kind().to_string()))?;
    let metadata = file
        .metadata()
        .map_err(|error| unreadable(error.kind().to_string()))?;
    let too_large = || {
        unreadable(format!(
            "a file larger than {MAX_SKILL_FILE_BYTES} bytes is not read"
        ))
    };
    if metadata.len() > MAX_SKILL_FILE_BYTES {
        return Err(too_large());
    }
    let mut bytes = Vec::new();
    let mut limited = file.take(MAX_SKILL_FILE_BYTES + 1);
    limited
        .read_to_end(&mut bytes)
        .map_err(|error| unreadable(error.kind().to_string()))?;
    if bytes.len() as u64 > MAX_SKILL_FILE_BYTES {
        return Err(too_large());
    }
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
    let Frontmatter { fields: data, body } =
        parse_frontmatter(input).ok_or_else(|| invalid("invalid frontmatter"))?;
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
        when_to_use: field("when_to_use"),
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
        when_to_use: parsed.when_to_use,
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
        Some(Yaml::Str(item)) => crate::claude_tools::split_tool_list(item),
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
