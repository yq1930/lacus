//! Claude Code instruction files (`CLAUDE.md`, `CLAUDE.local.md` and
//! `.claude/rules`), read only when Lacus's own `AGENTS.md` is missing. The
//! project level is read when no `AGENTS.md` exists from cwd upwards (or the
//! found one is `~/AGENTS.md`), and the user level when `~/AGENTS.md` does not
//! exist. Project files come top-down from the highest ancestor to cwd:
//! `CLAUDE.md`, `.claude/CLAUDE.md`, `CLAUDE.local.md` and `.claude/rules`;
//! user files are `~/.claude/CLAUDE.md` and `~/.claude/rules`. `@path` lines
//! import other files, and block-level HTML comments are removed. Rules with
//! `paths` patterns are not inlined: an index lists their files and patterns.
use crate::{
    context_block,
    frontmatter::{Yaml, frontmatter_body, parse_frontmatter},
};
use std::{
    collections::HashSet,
    path::{Path, PathBuf},
};

/// Hops an `@path` import may chain, as in Claude Code.
const MAX_IMPORT_DEPTH: usize = 4;
/// A larger instruction file is left out.
const MAX_FILE_BYTES: u64 = 1024 * 1024;
/// Rule files read under one `.claude/rules` directory, and how deep it is walked.
const MAX_RULE_FILES: usize = 100;
const MAX_RULE_DEPTH: usize = 8;

/// A rule whose frontmatter restricts it to `paths` patterns.
struct PathRule {
    path: PathBuf,
    patterns: Vec<String>,
    base: PathBuf,
}

/// Accumulates sections and path-specific rules for one level.
struct Reader<'a> {
    home: &'a Path,
    read: &'a mut Vec<Option<PathBuf>>,
    sections: Vec<String>,
    path_rules: Vec<PathRule>,
}

impl<'a> Reader<'a> {
    fn new(home: &'a Path, read: &'a mut Vec<Option<PathBuf>>) -> Self {
        Self {
            home,
            read,
            sections: Vec::new(),
            path_rules: Vec::new(),
        }
    }

    fn finish(mut self) -> Vec<String> {
        if !self.path_rules.is_empty() {
            self.sections.push(index_section(&self.path_rules));
        }
        self.sections
    }

    fn file(
        &mut self,
        path: &Path,
        heading: &str,
        rule_base: Option<&Path>,
        base: Option<&Path>,
        depth: usize,
    ) {
        let Ok(canonical) = path.canonicalize() else {
            return;
        };
        let Ok(metadata) = std::fs::metadata(&canonical) else {
            return;
        };
        if !metadata.is_file() {
            return;
        }
        let key = Some(canonical.clone());
        if self.read.contains(&key) {
            return;
        }
        if let Some(base) = base
            && !canonical.starts_with(base)
        {
            tracing::debug!(
                path = %path.display(),
                base = %base.display(),
                "skipping Claude instruction outside its base directory"
            );
            return;
        }
        self.read.push(key);
        if metadata.len() > MAX_FILE_BYTES {
            tracing::debug!(
                path = %path.display(),
                "skipping Claude instruction larger than 1 MiB"
            );
            return;
        }
        let Ok(bytes) = std::fs::read(&canonical) else {
            tracing::debug!(path = %path.display(), "skipping unreadable Claude instruction");
            return;
        };
        let Ok(text) = String::from_utf8(bytes) else {
            tracing::debug!(
                path = %path.display(),
                "skipping Claude instruction that is not valid UTF-8"
            );
            return;
        };
        let body = if let Some(rule_base) = rule_base {
            match parse_frontmatter(&text) {
                Some(frontmatter) => {
                    let patterns = path_patterns(frontmatter.fields.get("paths"));
                    if !patterns.is_empty() {
                        self.path_rules.push(PathRule {
                            path: path.to_path_buf(),
                            patterns,
                            base: rule_base.to_path_buf(),
                        });
                        return;
                    }
                    frontmatter.body
                }
                None => frontmatter_body(&text),
            }
        } else {
            text
        };
        let stripped = strip_html_comments(&body);
        let body = stripped.trim();
        if body.is_empty() {
            return;
        }
        self.sections
            .push(format!("{heading}\n{}", context_block::text(body)));
        if depth < MAX_IMPORT_DEPTH {
            let imports = import_paths(body);
            let directory = path.parent().unwrap_or(Path::new(""));
            for import in imports {
                let target = resolve_import(&import, self.home, directory);
                let shown = target.canonicalize().unwrap_or_else(|_| target.clone());
                let heading = format!(
                    "# Imported instructions ({}; imported by {})",
                    escaped_path(&shown),
                    escaped_path(path)
                );
                self.file(&target, &heading, None, base, depth + 1);
            }
        }
    }
}

/// Sections of Claude Code project instructions from the highest directory
/// down to `cwd`, plus the index of path-specific rules.
pub(crate) fn project_sections(
    cwd: &Path,
    home: &Path,
    read: &mut Vec<Option<PathBuf>>,
) -> Vec<String> {
    let mut reader = Reader::new(home, read);
    let mut directories: Vec<&Path> = cwd
        .ancestors()
        .filter(|directory| directory.parent().is_some())
        .collect();
    directories.reverse();
    for directory in directories {
        let is_home = same_directory(directory, home);
        let base = directory
            .canonicalize()
            .unwrap_or_else(|_| directory.to_path_buf());
        let base = base.as_path();
        let path = directory.join("CLAUDE.md");
        let heading = project_instructions_heading(&path);
        reader.file(&path, &heading, None, Some(base), 0);
        let path = directory.join(".claude").join("CLAUDE.md");
        if is_home {
            tracing::debug!(
                path = %path.display(),
                "skipping user-level Claude instructions in project sections"
            );
        } else {
            let heading = project_instructions_heading(&path);
            reader.file(&path, &heading, None, Some(base), 0);
        }
        let path = directory.join("CLAUDE.local.md");
        let heading = personal_instructions_heading(&path);
        reader.file(&path, &heading, None, Some(base), 0);
        let rules = directory.join(".claude").join("rules");
        if is_home {
            tracing::debug!(
                path = %rules.display(),
                "skipping user-level Claude rules in project sections"
            );
        } else {
            for path in rule_files(&rules, Some(base)) {
                let heading = format!("# Project rule ({})", escaped_path(&path));
                reader.file(&path, &heading, Some(directory), Some(base), 0);
            }
        }
    }
    reader.finish()
}

/// Sections of Claude Code user instructions: `~/.claude/CLAUDE.md`, rules
/// and the index of path-specific rules.
pub(crate) fn user_sections(
    home: &Path,
    cwd: &Path,
    read: &mut Vec<Option<PathBuf>>,
) -> Vec<String> {
    let mut reader = Reader::new(home, read);
    let claude = home.join(".claude").join("CLAUDE.md");
    reader.file(
        &claude,
        "# User instructions (~/.claude/CLAUDE.md)",
        None,
        None,
        0,
    );
    let rules = home.join(".claude").join("rules");
    for path in rule_files(&rules, None) {
        let heading = format!("# User rule ({})", escaped_path(&path));
        reader.file(&path, &heading, Some(cwd), None, 0);
    }
    reader.finish()
}

fn project_instructions_heading(path: &Path) -> String {
    format!(
        "# Project instructions ({}; applies to this directory and below)",
        escaped_path(path)
    )
}

fn personal_instructions_heading(path: &Path) -> String {
    format!(
        "# Personal project instructions ({}; applies to this directory and below)",
        escaped_path(path)
    )
}

/// Path text escaped for a section heading.
fn escaped_path(path: &Path) -> String {
    context_block::text(&path.display().to_string())
}

/// Whether two paths name the same directory, falling back to lexical
/// comparison when canonicalization fails.
fn same_directory(a: &Path, b: &Path) -> bool {
    match (a.canonicalize(), b.canonicalize()) {
        (Ok(a), Ok(b)) => a == b,
        _ => a == b,
    }
}

/// The `paths` patterns of a rule, empty when it has none.
fn path_patterns(value: Option<&Yaml>) -> Vec<String> {
    match value {
        Some(Yaml::List(items)) => items
            .iter()
            .map(String::as_str)
            .map(str::trim)
            .filter(|pattern| !pattern.is_empty())
            .map(str::to_owned)
            .collect(),
        Some(Yaml::Str(value) | Yaml::Scalar(value)) => value
            .split(',')
            .map(str::trim)
            .filter(|pattern| !pattern.is_empty())
            .map(str::to_owned)
            .collect(),
        _ => Vec::new(),
    }
}

/// The index section listing rules selected by `paths` patterns.
fn index_section(rules: &[PathRule]) -> String {
    let mut lines = vec![
        "# Path-specific rules".to_owned(),
        "Each rule below applies only to files matching its patterns. Read the rule file before you read, create or change a matching file.".to_owned(),
    ];
    for rule in rules {
        let patterns = rule
            .patterns
            .iter()
            .map(String::as_str)
            .map(context_block::text)
            .collect::<Vec<_>>()
            .join(", ");
        lines.push(format!(
            "- {}: {patterns} (relative to {})",
            escaped_path(&rule.path),
            escaped_path(&rule.base)
        ));
    }
    lines.join("\n")
}

/// Removes block-level HTML comments outside fenced code blocks.
fn strip_html_comments(text: &str) -> String {
    let lines: Vec<&str> = text.split('\n').collect();
    let mut output: Vec<&str> = Vec::new();
    let mut fence = None;
    let mut index = 0;
    while index < lines.len() {
        let line = lines[index];
        if fence_line(&mut fence, line) {
            output.push(line);
            index += 1;
            continue;
        }
        if !line.trim_start().starts_with("<!--") {
            output.push(line);
            index += 1;
            continue;
        }
        let start = line.len() - line.trim_start().len();
        let mut closing = None;
        let mut cursor = index;
        let mut search_from = start + 4;
        while cursor < lines.len() {
            if let Some(offset) = lines[cursor][search_from..].find("-->") {
                closing = Some((cursor, search_from + offset));
                break;
            }
            cursor += 1;
            search_from = 0;
        }
        let Some((end_line, end_offset)) = closing else {
            output.extend_from_slice(&lines[index..]);
            break;
        };
        let rest = &lines[end_line][end_offset + 3..];
        if !rest.trim().is_empty() {
            output.push(rest);
        }
        index = end_line + 1;
    }
    output.join("\n")
}

/// Tracks fenced code blocks: returns true for a fence line or a line inside
/// one, and updates `fence` on opening and matching closing lines.
fn fence_line(fence: &mut Option<&'static str>, line: &str) -> bool {
    let trimmed = line.trim();
    match *fence {
        Some(symbol) => {
            if trimmed.starts_with(symbol) {
                *fence = None;
            }
            true
        }
        None if trimmed.starts_with("```") => {
            *fence = Some("```");
            true
        }
        None if trimmed.starts_with("~~~") => {
            *fence = Some("~~~");
            true
        }
        None => false,
    }
}

/// Paths named by `@path` imports, in order of appearance.
fn import_paths(text: &str) -> Vec<String> {
    let mut imports = Vec::new();
    let mut fence = None;
    for line in text.lines() {
        if fence_line(&mut fence, line) {
            continue;
        }
        let bytes = line.as_bytes();
        let mut index = 0;
        while index < bytes.len() {
            if bytes[index] == b'`' {
                let start = index;
                while index < bytes.len() && bytes[index] == b'`' {
                    index += 1;
                }
                if let Some(end) = closing_backticks(bytes, index, index - start) {
                    index = end;
                }
                continue;
            }
            let at_import = bytes[index] == b'@'
                && (index == 0
                    || line[..index]
                        .chars()
                        .next_back()
                        .is_some_and(char::is_whitespace));
            if at_import {
                let rest = &line[index + 1..];
                let (path, consumed) = import_token(rest);
                if !path.is_empty()
                    && path != "~"
                    && !path.starts_with('"')
                    && !path.starts_with('\'')
                {
                    imports.push(path);
                    index += 1 + consumed;
                } else {
                    index += 1;
                }
                continue;
            }
            index += line[index..].chars().next().map_or(1, char::len_utf8);
        }
    }
    imports
}

/// The end of the next run of exactly `len` backticks at or after `start`.
fn closing_backticks(bytes: &[u8], start: usize, len: usize) -> Option<usize> {
    let mut index = start;
    while index < bytes.len() {
        if bytes[index] == b'`' {
            let run_start = index;
            while index < bytes.len() && bytes[index] == b'`' {
                index += 1;
            }
            if index - run_start == len {
                return Some(index);
            }
        } else {
            index += 1;
        }
    }
    None
}

/// The import path after `@` and how many bytes of `rest` it used.
fn import_token(rest: &str) -> (String, usize) {
    let mut path = String::new();
    let mut consumed = 0;
    let mut chars = rest.char_indices();
    while let Some((offset, ch)) = chars.next() {
        if ch == '\\' && rest[offset + 1..].starts_with(' ') {
            path.push(' ');
            chars.next();
            consumed = offset + 2;
            continue;
        }
        if ch.is_whitespace() {
            consumed = offset;
            break;
        }
        path.push(ch);
        consumed = offset + ch.len_utf8();
    }
    (path, consumed)
}

/// Resolves an import against `home` or the importing file's directory.
fn resolve_import(import: &str, home: &Path, directory: &Path) -> PathBuf {
    if let Some(rest) = import.strip_prefix("~/") {
        home.join(rest)
    } else if Path::new(import).is_absolute() {
        PathBuf::from(import)
    } else {
        directory.join(import)
    }
}

/// Markdown rule files under `dir`, sorted per directory and capped.
fn rule_files(dir: &Path, base: Option<&Path>) -> Vec<PathBuf> {
    let mut files = Vec::new();
    let mut seen = HashSet::new();
    collect_rule_files(dir, base, 0, &mut seen, &mut files);
    files
}

fn collect_rule_files(
    dir: &Path,
    base: Option<&Path>,
    depth: usize,
    seen: &mut HashSet<PathBuf>,
    files: &mut Vec<PathBuf>,
) {
    if depth > MAX_RULE_DEPTH || files.len() >= MAX_RULE_FILES {
        return;
    }
    let Ok(metadata) = std::fs::metadata(dir) else {
        return;
    };
    if !metadata.is_dir() {
        return;
    }
    let Ok(canonical) = dir.canonicalize() else {
        return;
    };
    if let Some(base) = base
        && !canonical.starts_with(base)
    {
        tracing::debug!(
            path = %dir.display(),
            base = %base.display(),
            "skipping Claude rules directory outside its base directory"
        );
        return;
    }
    if !seen.insert(canonical) {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut names: Vec<_> = entries
        .filter_map(Result::ok)
        .map(|entry| entry.file_name())
        .collect();
    names.sort();
    for name in names {
        if files.len() >= MAX_RULE_FILES {
            return;
        }
        if name.to_string_lossy().starts_with('.') {
            continue;
        }
        let path = dir.join(&name);
        let Ok(metadata) = std::fs::metadata(&path) else {
            continue;
        };
        if metadata.is_dir() {
            collect_rule_files(&path, base, depth + 1, seen, files);
            continue;
        }
        if !metadata.is_file()
            || path.extension().and_then(|extension| extension.to_str()) != Some("md")
        {
            continue;
        }
        let Ok(canonical) = path.canonicalize() else {
            continue;
        };
        if let Some(base) = base
            && !canonical.starts_with(base)
        {
            tracing::debug!(
                path = %path.display(),
                base = %base.display(),
                "skipping Claude rule outside its base directory"
            );
            continue;
        }
        files.push(path);
    }
}
