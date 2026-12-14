//! Skill discovery and `SKILL.md` parsing, ported from TS
//! `packages/plugin/src/builtin/skill.ts` and `frontmatter.ts`.
use super::{SkillDefinition, SkillIssue};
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
    /// A plugin's skills root, registered under the plugin id.
    Plugin(String),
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
        RootKind::Plugin(plugin) => format!("plugin:{plugin}:{rel}"),
        RootKind::Preview => format!("preview:{rel}"),
    }
}

fn parse_skill(
    manifest: &Path,
    skill_dir: &Path,
    root: &Path,
    kind: &RootKind,
) -> Result<SkillDefinition, SkillIssue> {
    let invalid = |reason: &str| SkillIssue::InvalidManifest {
        path: manifest.to_owned(),
        reason: reason.into(),
    };
    let bytes = std::fs::read(manifest).map_err(|error| SkillIssue::Unreadable {
        path: manifest.to_owned(),
        reason: error.kind().to_string(),
    })?;
    let text = String::from_utf8(bytes).map_err(|_| invalid("not valid UTF-8"))?;
    let (data, body) = parse_frontmatter(&text).map_err(|()| invalid("invalid frontmatter"))?;
    let field = |key: &str| match data.get(key) {
        Some(Yaml::Str(value) | Yaml::Scalar(value)) if !value.trim().is_empty() => {
            Some(value.trim().to_owned())
        }
        _ => None,
    };
    let name = match field("name") {
        Some(name) => name,
        None => skill_dir
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .filter(|name| !name.trim().is_empty())
            .ok_or_else(|| invalid("missing name"))?,
    };
    let description = match field("description") {
        Some(description) => description,
        None => body
            .lines()
            .map(str::trim)
            .find(|line| !line.is_empty())
            .map(|line| line.trim_start_matches('#').trim().to_owned())
            .filter(|line| !line.is_empty())
            .ok_or_else(|| invalid("missing description"))?,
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
    let body = body
        .replace("${SKILL_ROOT}", &skill_dir.to_string_lossy())
        .replace("${CLAUDE_SKILL_DIR}", &skill_dir.to_string_lossy())
        .replace("${SKILLS_DIR}", &root.to_string_lossy());
    Ok(SkillDefinition {
        id: skill_id(skill_dir, root, kind),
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
        file_path: manifest.to_owned(),
        body,
    })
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
