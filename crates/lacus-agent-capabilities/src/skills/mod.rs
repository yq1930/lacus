//! Skills: process-level discovery and enablement (`SkillsCatalog`), the
//! per-Session view, its list as a prompt source and the `skill` tool, and
//! the per-branch adoption of list changes (`SkillsBranch`).
mod catalog;
pub(crate) mod content;
mod discovery;
mod install;
mod session;

pub use catalog::{
    CatalogChanged, MemorySkillSettings, SkillsCatalog, SkillsCatalogPlugin, catalog_changes,
};
pub use install::selection_path;
pub use session::{SessionSkills, SkillsBranch, SkillsBranchPlugin, SkillsPlugin, operator_words};

use crate::skill_settings::SkillInstallation;
use lacus_agent_runtime::{AgentBuilder, PartRegistry, PartScope};
use rutis::{Ctx, Error};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
    sync::Arc,
};

/// The parts the Skills plugin registers.
const PARTS: [&str; 2] = ["Skills", "SkillsBranch"];

/// Skills' factory configuration: the text that replaces [`INSTRUCTIONS`]
/// ([model-prompts §9.2](../../../docs/design/model-prompts.md#92-every-capability-that-writes-model-facing-text)).
#[derive(Debug, Clone, Default)]
pub struct SkillsConfig {
    /// The how-to-use text in place of [`INSTRUCTIONS`].
    pub instructions: Option<Arc<str>>,
}

/// Requires the Session and branch parts in the profile and adds the
/// per-content extension. The Skills plugin (`SkillsCatalogPlugin`, or a
/// host's plugin that mounts its catalog) registers the parts.
pub fn install(builder: &mut AgentBuilder) {
    install_with_config(builder, SkillsConfig::default());
}

/// As [`install`], with `config` as the factory configuration: the parts it
/// registers deliver the configured instructions instead of the built-in
/// text.
pub fn install_with_config(builder: &mut AgentBuilder, config: SkillsConfig) {
    crate::register_names(builder);
    lacus_agent_runtime::names::register::<SkillsConfig>(
        builder.catalog_mut(),
        Some(lacus_agent_runtime::SESSION_GROUP),
    );
    builder.session_value(Arc::new(config));
    builder.session_extension_part::<content::ContentConfig>(
        content::GROUP,
        "SkillContent",
        |_, config| Ok(Box::new(content::ContentPlugin(config.clone()))),
    );
    for part in PARTS {
        builder.require_part(part);
    }
}

/// Registers the Session and branch parts of Skills on behalf of the plugin
/// that owns `ctx`, which holds the catalog they read.
pub fn register_parts(ctx: &Ctx, parts: &std::sync::Arc<PartRegistry>) -> Result<(), Error> {
    parts.register(ctx, PartScope::Session, PARTS[0], |mount| {
        Ok(Some(Box::new(SkillsPlugin::new(mount.names)?)))
    })?;
    parts.register(ctx, PartScope::Branch, PARTS[1], |mount| {
        Ok(Some(Box::new(SkillsBranchPlugin::new(mount.names)?)))
    })
}

/// A parsed `SKILL.md`; the body is read at scan time with path variables
/// already replaced.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkillDefinition {
    /// TS `getSkillId`: `user:<rel>` or `workspace:<skills dir>:<rel>`; a
    /// plugin's Skill is `plugin:<plugin id>:<rel>` and a plugin command is
    /// `plugin:<plugin id>:command:<rel>`. A user Claude Code directory's Skill
    /// or command is `claude:<rel>` (`claude:skills/<rel>` or
    /// `claude:commands/<rel>.md`); a project Claude Code directory's is
    /// `workspace:<project>/.claude:<rel>`.
    pub id: String,
    pub name: String,
    pub description: String,
    /// Claude Code's `when_to_use`: added after the description in the
    /// model-facing list.
    pub when_to_use: Option<String>,
    /// Descriptive only; never grants permissions.
    pub allowed_tools: Vec<String>,
    pub argument_hint: Option<String>,
    pub arguments: Vec<String>,
    pub model_invocable: bool,
    pub user_invocable: bool,
    pub file_path: PathBuf,
    pub body: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SkillStatus {
    Active,
    Shadowed { by: String },
}

/// Where a Skill was found, as the catalog reports it: `user`, `project` or
/// `plugin:<plugin id>`. Clients group entries by it instead of reading the
/// id.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SkillSource {
    User,
    Project,
    Plugin(String),
}
impl std::fmt::Display for SkillSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::User => f.write_str("user"),
            Self::Project => f.write_str("project"),
            Self::Plugin(plugin) => write!(f, "plugin:{plugin}"),
        }
    }
}

#[derive(Debug, Clone)]
pub struct CatalogEntry {
    pub definition: Arc<SkillDefinition>,
    pub source: SkillSource,
    pub enabled: bool,
    pub status: SkillStatus,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SkillIssue {
    InvalidManifest { path: PathBuf, reason: String },
    Unreadable { path: PathBuf, reason: String },
    RootUnreadable { root: PathBuf, reason: String },
    ScanLimitReached { root: PathBuf },
}

/// Monotonic within the process; changes when a snapshot is replaced or the
/// disabled set changes.
pub type CatalogVersion = u64;

#[derive(Debug, Clone)]
pub struct CatalogView {
    pub version: CatalogVersion,
    pub entries: Vec<CatalogEntry>,
    pub issues: Vec<SkillIssue>,
}

/// An installation id: `[a-z0-9_-]{1,64}`, which is also its directory name
/// under the user skills root.
pub fn valid_installation_id(id: &str) -> bool {
    install::valid_id(id)
}

/// One Skill a preview found; `path` is the selection identity.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreviewSkill {
    pub path: String,
    pub name: String,
    pub description: String,
    pub revision: String,
}

/// A Skill in the user root that already provides one of the selected names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreviewConflict {
    pub path: String,
    pub name: String,
    pub by: String,
}

/// A Skill outside the user root that the installation would hide.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreviewShadow {
    pub path: String,
    pub name: String,
    pub by: String,
}

#[derive(Debug, Clone)]
pub struct SkillPreview {
    pub skills: Vec<PreviewSkill>,
    pub conflicts: Vec<PreviewConflict>,
    pub shadows: Vec<PreviewShadow>,
    pub issues: Vec<SkillIssue>,
}

/// A Skill the caller selected, with the revision it reviewed: `Some` must
/// match the tree, `None` accepts what the source holds (an update).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SelectedSkill {
    pub path: String,
    pub revision: Option<String>,
}

/// What an install may replace at `<user root>/<id>`. Only a directory the
/// record owns is ever replaced; the user root also holds hand-written Skills.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Replace {
    /// Create the installation. A recorded id is [`SkillsError::InstallationExists`].
    Create,
    /// Replace the record the id holds now, or create it (the user confirmed
    /// the overwrite).
    Recorded,
    /// Replace exactly this record. A record that is gone or different is
    /// [`SkillsError::UnknownInstallation`], so an update cannot undo a removal
    /// or another install made while its source was acquired.
    Expected(SkillInstallation),
}

#[derive(Debug, Clone)]
pub struct InstallOutcome {
    pub installation: SkillInstallation,
    pub previous: Option<SkillInstallation>,
    pub version: CatalogVersion,
    pub issues: Vec<SkillIssue>,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SkillsError {
    #[error("Skills catalog is closed")]
    Closed,
    #[error("unknown skill: {0}")]
    UnknownSkill(String),
    #[error("Skill installation {0:?} already exists; confirm overwrite or choose another id")]
    InstallationExists(String),
    #[error("unknown Skill installation: {0}")]
    UnknownInstallation(String),
    /// `<user root>/<id>` holds something no record owns, which is never
    /// replaced: the user root is where hand-written Skills live.
    #[error("{0}")]
    UnmanagedDirectory(String),
    #[error("Skill {path:?} changed since the preview: reviewed {expected}, found {found}")]
    StalePreview {
        path: String,
        expected: String,
        found: String,
    },
    #[error("invalid Skill selection: {0}")]
    SelectionInvalid(String),
    #[error("Skill {0:?} is already provided by another Skill")]
    InstallConflict(String),
    #[error("Skill installation failed: {0}")]
    InstallIo(String),
    #[error("Skill removal failed: {0}")]
    RemoveFailed(String),
    #[error("Skill settings changed; retry")]
    SettingsConflict,
    #[error("Skill settings read failed: {0}")]
    SettingsRead(String),
    #[error("Skill settings write failed: {0}")]
    SettingsWrite(String),
    /// The write succeeded but reading the settings back failed; the catalog
    /// retries on its next query.
    #[error("Skill settings were saved but the catalog could not read them back: {0}")]
    SettingsSync(String),
    #[error("Skill root is unreadable: {reason}")]
    RootUnreadable { root: PathBuf, reason: String },
}

/// Which roots an explicit refresh rescans.
#[derive(Debug, Clone, Default)]
pub struct RefreshTarget {
    pub user: bool,
    /// The Session cwd whose project root is rescanned.
    pub project: Option<PathBuf>,
}

/// What a Session's model may see and load. `version` digests every Skill's
/// identity and body, so a body-only change is a new view.
#[derive(Debug)]
pub struct SkillView {
    pub version: String,
    pub skills: BTreeMap<String, Arc<SkillDefinition>>,
    pub disabled: BTreeSet<String>,
    /// Rendered list state; `None` when no Skill is enabled.
    pub list: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SkillSummary {
    pub id: String,
    pub name: String,
    pub description: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub argument_hint: Option<String>,
    pub user_invocable: bool,
    pub model_invocable: bool,
}

/// Characters of descriptions the model-facing list holds: Claude Code's
/// fallback listing budget.
const METADATA_BUDGET_CHARS: usize = 8000;
/// Claude Code's cap on one entry's description and `when_to_use` together.
const ENTRY_MAX_CHARS: usize = 1536;
/// A description that would be shortened below this is left out.
const MIN_SHORTENED_CHARS: usize = 24;

impl SkillView {
    pub(crate) fn from_contributions(
        skills: BTreeMap<String, Arc<SkillDefinition>>,
        disabled: BTreeSet<String>,
    ) -> Self {
        let list = skills
            .values()
            .any(|skill| skill.model_invocable)
            .then(|| render_skill_metadata(&skills));
        let identity = serde_json::json!({
            "skills": skills.values().map(|skill| serde_json::json!([
                skill.id,
                skill.name,
                skill.description,
                skill.when_to_use,
                skill.allowed_tools,
                skill.argument_hint,
                skill.arguments,
                skill.model_invocable,
                skill.user_invocable,
                skill.file_path.to_string_lossy(),
                skill.body,
            ])).collect::<Vec<_>>(),
            "disabled": disabled,
        });
        Self {
            version: crate::prompt_sources::sha256_version(&identity.to_string()),
            skills,
            disabled,
            list,
        }
    }

    /// The Skill `name` names: the one of that name, else the one Skill whose
    /// name ends with `:<name>`, else a unique case/hyphen/underscore normalized
    /// match (full name or suffix after `:`), so minor punctuation/casing slips
    /// still load the right skill.
    pub fn find(&self, name: &str) -> Option<&Arc<SkillDefinition>> {
        if name.is_empty() {
            return None;
        }
        if let Some(skill) = self.skills.get(name) {
            return Some(skill);
        }
        let suffix = format!(":{name}");
        let mut matches = self
            .skills
            .values()
            .filter(|skill| skill.name.ends_with(&suffix));
        if let Some(found) = matches.next() {
            return matches.next().is_none().then_some(found);
        }
        let target = normalize_skill_name(name);
        if target.is_empty() {
            return None;
        }
        let mut normalized = self.skills.values().filter(|skill| {
            normalize_skill_name(&skill.name) == target
                || skill
                    .name
                    .rsplit_once(':')
                    .is_some_and(|(_, tail)| normalize_skill_name(tail) == target)
        });
        let found = normalized.next()?;
        if normalized.next().is_some() {
            return None;
        }
        Some(found)
    }

    /// Top `max` similar model-invocable skill names for error recovery.
    pub fn suggest(&self, name: &str, max: usize) -> Vec<&str> {
        let target = normalize_skill_name(name);
        if target.is_empty() || max == 0 {
            return Vec::new();
        }
        let target_tokens: Vec<&str> = target.split('-').filter(|t| !t.is_empty()).collect();
        let mut scored: Vec<(usize, &str)> = self
            .skills
            .values()
            .filter(|skill| skill.model_invocable)
            .filter_map(|skill| {
                let candidate = normalize_skill_name(&skill.name);
                let tail = skill
                    .name
                    .rsplit_once(':')
                    .map(|(_, t)| normalize_skill_name(t))
                    .unwrap_or_else(|| candidate.clone());
                let mut score = 0usize;
                if candidate.contains(&target) || target.contains(&tail) {
                    score += 100;
                }
                for token in &target_tokens {
                    if candidate.contains(token) {
                        score += 25;
                    }
                }
                let dist = skill_edit_distance(&target, &tail);
                let limit = (target.len().max(tail.len()) / 3).max(2);
                if dist <= limit {
                    score += 60usize.saturating_sub(dist * 15);
                }
                (score > 0).then_some((score, skill.name.as_str()))
            })
            .collect();
        scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(b.1)));
        scored.into_iter().take(max).map(|(_, name)| name).collect()
    }
}

fn normalize_skill_name(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    let mut prev_sep = false;
    for ch in name.trim().chars() {
        if matches!(ch, '-' | '_' | ' ' | '\t') {
            if !prev_sep && !out.is_empty() {
                out.push('-');
                prev_sep = true;
            }
        } else {
            out.push(ch.to_ascii_lowercase());
            prev_sep = false;
        }
    }
    while out.ends_with('-') {
        out.pop();
    }
    out
}

fn skill_edit_distance(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    if a.is_empty() {
        return b.len();
    }
    if b.is_empty() {
        return a.len();
    }
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    let mut curr = vec![0; b.len() + 1];
    for (i, &ca) in a.iter().enumerate() {
        curr[0] = i + 1;
        for (j, &cb) in b.iter().enumerate() {
            let cost = usize::from(ca != cb);
            curr[j + 1] = (prev[j + 1] + 1).min(curr[j] + 1).min(prev[j] + cost);
        }
        std::mem::swap(&mut prev, &mut curr);
    }
    prev[b.len()]
}

/// Renders the model-facing Skill list: every model-invocable Skill's name is
/// listed; each description, with `when_to_use` after ` - ` and both cut to
/// 1,536 characters, is shown whole when the 8,000-character budget allows,
/// otherwise shortened to an equal share of what is left, shortest first,
/// ending with `…`, or left out when that share is under 24 characters. Names
/// and descriptions come from SKILL.md files and are escaped.
fn render_skill_metadata(skills: &BTreeMap<String, Arc<SkillDefinition>>) -> String {
    let mut by_cost = BTreeMap::new();
    for skill in skills.values().filter(|skill| skill.model_invocable) {
        let text = listing_text(skill);
        let cost = 2 + text.encode_utf16().count();
        by_cost.insert((cost, skill.name.as_str()), text);
    }
    let mut remaining = METADATA_BUDGET_CHARS;
    let mut left = by_cost.len();
    let mut described = BTreeMap::new();
    for ((cost, name), text) in by_cost {
        let share = remaining / left;
        if cost <= share {
            remaining -= cost;
            described.insert(name, text);
        } else if share >= 2 + MIN_SHORTENED_CHARS {
            let shortened = shorten(&text, share - 2);
            remaining -= 2 + shortened.encode_utf16().count();
            described.insert(name, shortened);
        }
        left -= 1;
    }
    let list = skills
        .values()
        .filter(|skill| skill.model_invocable)
        .map(|skill| {
            let name = crate::context_block::text(&skill.name);
            match described.get(skill.name.as_str()) {
                Some(description) => {
                    format!("- {name}: {}", crate::context_block::text(description))
                }
                None => format!("- {name}"),
            }
        })
        .collect::<Vec<_>>()
        .join("\n");
    format!("\n{list}\n")
}

/// The listing text of one Skill: its whitespace-collapsed description and,
/// when present, `when_to_use` after ` - `, cut to [`ENTRY_MAX_CHARS`].
fn listing_text(skill: &SkillDefinition) -> String {
    let mut text = skill
        .description
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if let Some(when_to_use) = &skill.when_to_use {
        let when_to_use = when_to_use.split_whitespace().collect::<Vec<_>>().join(" ");
        text.push_str(" - ");
        text.push_str(&when_to_use);
    }
    shorten(&text, ENTRY_MAX_CHARS)
}

/// Cuts `text` to at most `max` UTF-16 code units, ending with `…` when cut;
/// returns the empty string when `max` is zero.
fn shorten(text: &str, max: usize) -> String {
    if max == 0 {
        return String::new();
    }
    if text.encode_utf16().count() <= max {
        return text.to_owned();
    }
    let limit = max - 1;
    let mut shortened = String::new();
    let mut used = 0;
    for character in text.chars() {
        let width = character.len_utf16();
        if used + width > limit {
            break;
        }
        shortened.push(character);
        used += width;
    }
    let trimmed = shortened.trim_end().len();
    shortened.truncate(trimmed);
    shortened.push('…');
    shortened
}

/// How to use Skills (TS `renderSkillMetadata`'s instructions): fixed text,
/// part of the system prompt while Skills is installed. The list itself is
/// state (`lacus/skills/list`).
pub(crate) const INSTRUCTIONS: &str = "<skills_instructions>
## Skills
A skill is a local instruction bundle stored in a SKILL.md file. Use the `skill` tool to load the full instructions before applying a skill.

### How to use skills
- Discovery: The latest <lacus-state source=\"lacus/skills/list\"> lists the skills available in this session, each with a name and, when space allows, a description; a description that ends with … was shortened to fit.
- Trigger rules: When the user's request matches an available skill, calling the `skill` tool is a BLOCKING REQUIREMENT. A request matches a skill when the user names the skill or the request clearly aligns with the skill name or description. Invoke the relevant `skill` tool BEFORE generating any response about the task. A `$skill: name` marker names the exact skill to load.
- Loading: Use `skill({ \"skill_name\": \"<name>\" })` to load the full SKILL.md instructions. Pass any arguments the user gave for the skill as \"arguments\". After the tool returns, follow the loaded instructions. A `$skill: name` marker followed in the same message by a `<lacus-skill name=\"name\">` block means that skill is already loaded: follow the block and do not call `skill` for it. A marker without such a block is loaded with the tool.
- Multiple matches: When multiple skills apply, load the smallest set that covers the request and apply them in a practical order.
- Missing or blocked: If a named skill is unavailable or cannot be loaded, say so briefly and continue with the best fallback.
- Context hygiene: Load full skill instructions only for skills you will use for the current request.
- Safety and fallback: If a loaded skill cannot be applied cleanly, state the issue briefly and continue with the next-best approach.
</skills_instructions>";
