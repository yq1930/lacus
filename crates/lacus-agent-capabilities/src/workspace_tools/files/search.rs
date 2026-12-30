//! `glob` and `grep` (TS `packages/plugin/src/builtin/grep-glob/`).
//!
//! The TS tools run ripgrep; these use ripgrep's libraries with the same
//! traversal (`--hidden`, ignore files, the default exclusions), the same
//! per-file and preview limits, and the same output.

use super::{
    FileTools, blocking, cancelled, failed, field, js_len, lexical, succeeded, write_output,
};
use crate::host::HostError;
use grep_matcher::Matcher;
use grep_regex::{RegexMatcher, RegexMatcherBuilder};
use grep_searcher::{BinaryDetection, Searcher, SearcherBuilder, Sink, SinkContext, SinkMatch};
use ignore::{WalkBuilder, WalkState, overrides::OverrideBuilder};
use lacus_agent_types::{JsonObject, ToolResult};
use serde::Serialize;
use serde_json::{Value, json};
use std::{
    borrow::Cow,
    collections::{HashMap, VecDeque},
    io::Read,
    path::{Path, PathBuf},
    sync::{
        LazyLock, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::{Duration, Instant, SystemTime},
};
use tokio_util::sync::CancellationToken;

const SEARCH_RESULT_BYTE_LIMIT: usize = 2 * 1024 * 1024;
const GREP_INLINE_MAX_CHARS: usize = 20_000;
const GREP_OFFLOAD_PREVIEW_MAX_BYTES: usize = 6 * 1024;
const GREP_PREVIEW_HEAD_BYTES: usize = 2 * 1024;
const SEARCH_MAX_FILE_SIZE_BYTES: u64 = 10 * 1024 * 1024;
const SEARCH_MAX_RESULTS: u64 = 100;
const GREP_MAX_MATCHES_PER_FILE: usize = 5;
const GREP_MAX_CONTEXT_LINES: u64 = 10;
const GREP_MAX_MULTILINE_CHARS: usize = 2_000;
const MULTILINE_HEAD_BYTES: usize = 4 * 1024;
const GLOB_QUERY_MAX_LENGTH: usize = 256;
const GLOB_DEADLINE: Duration = Duration::from_millis(5_000);
const GLOB_COLLECT_CAP: usize = 20_000;
const GREP_HARD_DEADLINE_MS: u64 = 30_000;
const GREP_DEFAULT_TIMEOUT_MS: u64 = 8_000;
const GREP_MAX_LINE_LENGTH: usize = 500;
const GREP_MAX_CONTEXT_LINE_LENGTH: usize = 300;
const GREP_MAX_REGEX_LENGTH: usize = 512;
const GREP_MAX_NESTING_DEPTH: usize = 32;
const EXCLUDED_DIRS: [&str; 7] = [".git", ".svn", ".hg", ".bzr", ".jj", ".sl", "node_modules"];
const ALWAYS_CACHE_DIRS: [&str; 9] = [
    "__pycache__",
    ".pytest_cache",
    ".mypy_cache",
    ".ruff_cache",
    ".venv",
    ".turbo",
    ".cache",
    ".next",
    ".nuxt",
];
const BUILD_DIRS: [&str; 3] = ["target", "dist", "build"];
const LOCKFILES: [&str; 13] = [
    "package-lock.json",
    "pnpm-lock.yaml",
    "yarn.lock",
    "cargo.lock",
    "bun.lock",
    "bun.lockb",
    "uv.lock",
    "poetry.lock",
    "go.sum",
    "gemfile.lock",
    "composer.lock",
    "flake.lock",
    "podfile.lock",
];

pub(super) fn glob_definition() -> Value {
    json!({
        "name": "glob",
        "description": "Find files with a safe case-insensitive git-style glob. Returns a bounded preview; narrow path or pattern when truncated.",
        "inputSchema": {
            "type": "object",
            "additionalProperties": false,
            "properties": {
                "pattern": {
                    "type": "string",
                    "minLength": 1,
                    "maxLength": 256,
                    "description": "Case-insensitive git-style glob supporting *, ?, component-only **, and character classes. The final component must contain at least two consecutive literal characters, for example *.mjs or **/*.rs. Bare *, **, and **/* are rejected. Do not use a leading ./, an absolute path, .., braces, or backslashes; choose the search directory with path.",
                },
                "path": {
                    "type": "string",
                    "description": "Optional file or directory path to search in. Relative paths resolve against the current working directory.",
                },
                "limit": {
                    "type": "number",
                    "minimum": 1,
                    "maximum": 100,
                    "description": "Optional preview record limit from 1 to 100.",
                },
            },
            "required": ["pattern"],
        },
        "source": "builtin",
        "risk": "read_filesystem",
    })
}

pub(super) fn grep_definition() -> Value {
    let context = |description: &str| json!({ "type": "number", "minimum": 0, "maximum": 10, "description": description });
    json!({
        "name": "grep",
        "description": "Search file contents with smart-case regex or literal matching. Returns a bounded preview with at most 5 matches per file.",
        "inputSchema": {
            "type": "object",
            "additionalProperties": false,
            "properties": {
                "pattern": {
                    "type": "string",
                    "description": "Regex pattern to search for using smart case. Search for several terms in one call with |, for example `foo|bar`. Results are a bounded preview with at most 5 matches per file. Narrow path or include when truncated. Use literal=true for plain text.",
                },
                "path": {
                    "type": "string",
                    "description": "Optional file or directory path to search in. Relative paths resolve against the current working directory.",
                },
                "include": {
                    "type": "string",
                    "description": "Optional glob pattern to limit searched files, for example \"*.{ts,tsx}\".",
                },
                "outputMode": {
                    "type": "string",
                    "enum": ["content", "files"],
                    "description": "Output style. Defaults to \"content\".",
                },
                "beforeContext": context("Number of context lines to show before each match."),
                "afterContext": context("Number of context lines to show after each match."),
                "context": context("Shared context line count used for both beforeContext and afterContext."),
                "lineNumbers": {
                    "type": "boolean",
                    "description": "When true, include line numbers in content output. Defaults to true.",
                },
                "limit": {
                    "type": "number",
                    "minimum": 1,
                    "maximum": 100,
                    "description": "Optional preview record limit from 1 to 100.",
                },
                "multiline": {
                    "type": "boolean",
                    "description": "When true, allow regex matches to span multiple lines.",
                },
                "literal": {
                    "type": "boolean",
                    "description": "When true, treat pattern as a literal string instead of a regex. Regex syntax checks are skipped; the pattern length ceiling still applies.",
                },
                "timeoutMs": {
                    "type": "number",
                    "minimum": 1,
                    "maximum": 30000,
                    "description": "Optional regex search timeout in milliseconds. Defaults to 8000.",
                },
            },
            "required": ["pattern"],
        },
        "source": "builtin",
        "risk": "read_filesystem",
    })
}

enum SearchError {
    /// Rejected input (TS `GrepGlobInputError` / `GrepGlobRegexError`).
    Input(String),
    /// Search failure (TS `GrepGlobExecutorError` codes).
    Search(&'static str, String),
    Cancelled,
}
fn input_error(message: impl Into<String>) -> SearchError {
    SearchError::Input(message.into())
}

async fn run(
    work: impl FnOnce() -> Result<ToolResult, SearchError> + Send + 'static,
) -> Result<ToolResult, HostError> {
    match blocking(work).await? {
        Ok(result) => Ok(result),
        Err(SearchError::Input(message)) => Ok(failed(message, json!({ "code": "invalid_input" }))),
        Err(SearchError::Search(code, message)) => Ok(failed(message, json!({ "code": code }))),
        Err(SearchError::Cancelled) => Err(cancelled()),
    }
}

/// Deadline and cancellation checks inside a blocking search.
struct Active {
    cancel: CancellationToken,
    deadline: Instant,
    timeout_message: &'static str,
}
impl Active {
    fn check(&self) -> Result<(), SearchError> {
        if self.cancel.is_cancelled() {
            return Err(SearchError::Cancelled);
        }
        if Instant::now() >= self.deadline {
            return Err(SearchError::Search(
                "search_timeout",
                self.timeout_message.into(),
            ));
        }
        Ok(())
    }
}

/// TS `Number.isSafeInteger` over a JSON value.
fn safe_integer(value: &Value) -> Option<i64> {
    let number = value.as_f64()?;
    (number.fract() == 0.0 && number.abs() <= 9_007_199_254_740_991.0).then_some(number as i64)
}

fn preview_limit(value: Option<&Value>) -> Result<usize, SearchError> {
    let Some(value) = value else {
        return Ok(SEARCH_MAX_RESULTS as usize);
    };
    match safe_integer(value) {
        Some(limit) if (1..=SEARCH_MAX_RESULTS as i64).contains(&limit) => Ok(limit as usize),
        _ => Err(input_error("limit must be an integer from 1 to 100")),
    }
}

fn optional_path(input: &JsonObject) -> Result<Option<String>, SearchError> {
    match field(input, "path") {
        None => Ok(None),
        Some(Value::String(path)) => Ok(Some(path.clone())),
        Some(_) => Err(input_error("path must be a string")),
    }
}

enum Scope {
    File(PathBuf),
    Directory(PathBuf),
}
impl Scope {
    /// Root that result paths are relative to.
    fn output_root(&self) -> &Path {
        match self {
            Scope::File(path) => path.parent().unwrap_or(path),
            Scope::Directory(path) => path,
        }
    }
}

fn expand_tilde(home: &Path, raw: &str) -> PathBuf {
    if raw == "~" {
        return home.to_path_buf();
    }
    if let Some(rest) = raw.strip_prefix("~/") {
        return home.join(rest);
    }
    #[cfg(windows)]
    if let Some(rest) = raw.strip_prefix("~\\") {
        return home.join(rest);
    }
    PathBuf::from(raw)
}

/// TS `resolveSearchScope`; directory searches must not be the filesystem
/// root or the user home.
fn resolve_scope(cwd: &Path, home: &Path, path: Option<&str>) -> Result<Scope, SearchError> {
    let absolute = match path {
        Some(raw) if raw == "~" || raw.starts_with("~/") || raw.starts_with("~\\") => {
            lexical(&expand_tilde(home, raw))
        }
        _ => lexical(&cwd.join(path.unwrap_or(""))),
    };
    let unreadable = || {
        input_error(format!(
            "Search path is missing or unreadable: {}",
            absolute.display()
        ))
    };
    let metadata = std::fs::metadata(&absolute).map_err(|_| unreadable())?;
    if metadata.is_file() {
        std::fs::File::open(&absolute).map_err(|_| unreadable())?;
        return Ok(Scope::File(absolute));
    }
    if !metadata.is_dir() {
        return Err(input_error(format!(
            "Search path is not a file or directory: {}",
            absolute.display()
        )));
    }
    std::fs::read_dir(&absolute).map_err(|_| unreadable())?;
    let canonical = std::fs::canonicalize(&absolute).map_err(|_| unreadable())?;
    if canonical.parent().is_none() || std::fs::canonicalize(home).ok() == Some(canonical) {
        return Err(input_error(
            "Open-ended searches cannot use the filesystem root or user home",
        ));
    }
    Ok(Scope::Directory(absolute))
}

fn relative(root: &Path, path: &Path) -> String {
    path.strip_prefix(root)
        .unwrap_or(path)
        .components()
        .map(|component| component.as_os_str().to_string_lossy())
        .collect::<Vec<_>>()
        .join("/")
}

/// Orders two paths by the relative string `record` labels them with, without
/// allocating for UTF-8 components.
fn relative_order(root: &Path, left: &Path, right: &Path) -> std::cmp::Ordering {
    let left = left.strip_prefix(root).unwrap_or(left);
    let right = right.strip_prefix(root).unwrap_or(right);
    RelativeBytes::new(left).cmp(RelativeBytes::new(right))
}

struct RelativeBytes<'a> {
    components: std::path::Components<'a>,
    current: Option<Cow<'a, str>>,
    offset: usize,
    separator_pending: bool,
}
impl<'a> RelativeBytes<'a> {
    fn new(path: &'a Path) -> Self {
        let mut components = path.components();
        let current = components
            .next()
            .map(|component| component.as_os_str().to_string_lossy());
        Self {
            components,
            current,
            offset: 0,
            separator_pending: false,
        }
    }
}
impl Iterator for RelativeBytes<'_> {
    type Item = u8;
    fn next(&mut self) -> Option<u8> {
        loop {
            if self.separator_pending {
                self.separator_pending = false;
                return Some(b'/');
            }
            let text = self.current.as_ref()?;
            let bytes = text.as_bytes();
            if self.offset < bytes.len() {
                let byte = bytes[self.offset];
                self.offset += 1;
                return Some(byte);
            }
            self.current = self
                .components
                .next()
                .map(|component| component.as_os_str().to_string_lossy());
            self.offset = 0;
            if self.current.is_some() {
                self.separator_pending = true;
            }
        }
    }
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// Default exclusions of an explicit file target.
fn excluded_file(path: &Path) -> bool {
    file_name(path).ends_with(".min.js")
        || path.parent().is_some_and(|parent| {
            parent.components().any(|component| {
                EXCLUDED_DIRS.contains(&component.as_os_str().to_string_lossy().as_ref())
            })
        })
}

/// A ripgrep-like walk: hidden files included, ignore files honored,
/// `first` as the leading override glob, then the default exclusions.
fn walk_builder(
    root: &Path,
    first: Option<(&str, bool)>,
    max_filesize: Option<u64>,
) -> Result<WalkBuilder, SearchError> {
    let backend = |error: ignore::Error| SearchError::Search("search_backend", error.to_string());
    let mut overrides = OverrideBuilder::new(root);
    if let Some((glob, case_insensitive)) = first {
        overrides
            .case_insensitive(case_insensitive)
            .map_err(backend)?;
        overrides
            .add(glob)
            .map_err(|error| input_error(format!("Invalid glob: {error}")))?;
        overrides.case_insensitive(false).map_err(backend)?;
    }
    for dir in EXCLUDED_DIRS {
        overrides.add(&format!("!{dir}")).map_err(backend)?;
        overrides.add(&format!("!{dir}/**")).map_err(backend)?;
    }
    let explicit = first.map(|(glob, _)| glob.to_ascii_lowercase());
    let explicit_min = explicit
        .as_deref()
        .is_some_and(|glob| glob.contains(".min."));
    let explicit_map = explicit
        .as_deref()
        .is_some_and(|glob| glob.contains(".map"));
    let explicit_lock = explicit.as_deref().is_some_and(glob_targets_lockfile);
    let explicit_bundle = explicit
        .as_deref()
        .is_some_and(|glob| glob.contains(".bundle.") || glob.contains("bundle.js"));
    if !explicit_min {
        overrides.add("!*.min.js").map_err(backend)?;
    }
    if !explicit_bundle {
        overrides.add("!*.bundle.js").map_err(backend)?;
    }
    for (pattern, explicit) in [("!*.min.css", explicit_min), ("!*.map", explicit_map)] {
        if !explicit {
            overrides.add(pattern).map_err(backend)?;
        }
    }
    if !explicit_lock {
        for name in LOCKFILES {
            let actual = match name {
                "cargo.lock" => "Cargo.lock",
                "gemfile.lock" => "Gemfile.lock",
                "podfile.lock" => "Podfile.lock",
                other => other,
            };
            overrides.add(&format!("!{actual}")).map_err(backend)?;
        }
    }
    for dir in ALWAYS_CACHE_DIRS {
        let explicit = first.is_some_and(|(glob, _)| glob_targets_dir(glob, dir));
        if explicit {
            continue;
        }
        overrides.add(&format!("!{dir}")).map_err(backend)?;
        overrides.add(&format!("!{dir}/**")).map_err(backend)?;
    }
    if !root.ancestors().any(|dir| dir.join(".git").exists()) {
        for dir in BUILD_DIRS {
            let explicit = first.is_some_and(|(glob, _)| glob_targets_dir(glob, dir));
            if explicit {
                continue;
            }
            overrides.add(&format!("!{dir}")).map_err(backend)?;
            overrides.add(&format!("!{dir}/**")).map_err(backend)?;
        }
    }
    let mut builder = WalkBuilder::new(root);
    builder
        .hidden(false)
        .overrides(overrides.build().map_err(backend)?)
        .add_custom_ignore_filename(".rgignore")
        .max_filesize(max_filesize);
    Ok(builder)
}

fn is_file(entry: &ignore::DirEntry) -> bool {
    entry.file_type().is_some_and(|kind| kind.is_file())
}

pub(super) async fn glob(
    tools: &FileTools,
    input: &JsonObject,
    cancel: CancellationToken,
) -> Result<ToolResult, HostError> {
    let (cwd, home, input) = (tools.cwd.clone(), tools.home.clone(), input.clone());
    run(move || run_glob(&cwd, &home, &input, cancel)).await
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct GlobFile {
    label: String,
    path: String,
    fs_path: String,
}

fn run_glob(
    cwd: &Path,
    home: &Path,
    input: &JsonObject,
    cancel: CancellationToken,
) -> Result<ToolResult, SearchError> {
    if input.contains_key("sortBy") {
        return Err(input_error("sortBy is no longer supported"));
    }
    let pattern = match field(input, "pattern") {
        Some(Value::String(pattern)) if is_valid_glob_pattern(pattern) => pattern.clone(),
        _ => {
            return Err(input_error(
                "pattern must be a relative git-style glob with at least two consecutive literal characters in its final component, for example *.mjs or **/*.rs; bare *, **, **/*, leading ./, absolute paths, .., braces, and backslashes are not supported. Use path to choose the search directory",
            ));
        }
    };
    let limit = preview_limit(field(input, "limit"))?;
    let scope = resolve_scope(cwd, home, optional_path(input)?.as_deref())?;
    let started = Instant::now();
    let active = Active {
        cancel,
        deadline: started + GLOB_DEADLINE,
        timeout_message: "Glob search deadline expired",
    };
    active.check()?;
    let root = scope.output_root().to_owned();
    let record = |path: &Path| GlobFile {
        label: file_name(path),
        path: relative(&root, path),
        fs_path: path.to_string_lossy().into_owned(),
    };
    let mut files = Vec::new();
    let mut truncated = false;
    match &scope {
        Scope::File(path) => {
            let matcher = globset::GlobBuilder::new(&pattern)
                .case_insensitive(true)
                .literal_separator(true)
                .build()
                .map_err(|error| input_error(format!("Invalid glob: {error}")))?
                .compile_matcher();
            let matched = if pattern.contains('/') {
                matcher.is_match(relative(cwd, path)) || matcher.is_match(relative(&root, path))
            } else {
                matcher.is_match(file_name(path))
            };
            if !excluded_file(path) && matched {
                files.push(record(path));
            }
        }
        Scope::Directory(path) => {
            let glob = if pattern.contains('/') {
                pattern.clone()
            } else {
                format!("**/{pattern}")
            };
            let threads = std::thread::available_parallelism()
                .map(|count| count.get().min(8))
                .unwrap_or(4);
            let mut builder = walk_builder(path, Some((&glob, true)), None)?;
            builder.threads(threads);
            let collect_cap = limit.saturating_mul(40).max(GLOB_COLLECT_CAP);
            let entries = Mutex::new(Vec::<(Option<SystemTime>, PathBuf)>::new());
            let failure = Mutex::new(None);
            let stopped = AtomicBool::new(false);
            let collected = AtomicUsize::new(0);
            let cap_truncated = AtomicBool::new(false);
            builder.build_parallel().run(|| {
                let entries = &entries;
                let failure = &failure;
                let stopped = &stopped;
                let collected = &collected;
                let cap_truncated = &cap_truncated;
                let active = &active;
                let mut local = ThreadEntries {
                    shared: entries,
                    entries: Vec::new(),
                };
                Box::new(move |entry| {
                    if stopped.load(Ordering::Relaxed) {
                        return WalkState::Quit;
                    }
                    if let Err(error) = active.check() {
                        record_failure(failure, stopped, error);
                        return WalkState::Quit;
                    }
                    let Ok(entry) = entry else {
                        return WalkState::Continue;
                    };
                    if !is_file(&entry) {
                        return WalkState::Continue;
                    }
                    if collected.fetch_add(1, Ordering::Relaxed) >= collect_cap {
                        cap_truncated.store(true, Ordering::Relaxed);
                        stopped.store(true, Ordering::Relaxed);
                        return WalkState::Quit;
                    }
                    let modified = entry.metadata().ok().and_then(|m| m.modified().ok());
                    local.entries.push((modified, entry.path().to_path_buf()));
                    WalkState::Continue
                })
            });
            if let Some(error) = failure.into_inner().unwrap() {
                return Err(error);
            }
            let mut collected = entries.into_inner().unwrap();
            truncated = cap_truncated.load(Ordering::Relaxed) || collected.len() > limit;
            let order = |left: &(Option<SystemTime>, PathBuf),
                         right: &(Option<SystemTime>, PathBuf)| {
                right
                    .0
                    .cmp(&left.0)
                    .then_with(|| relative_order(&root, &left.1, &right.1))
            };
            if collected.len() > limit {
                collected.select_nth_unstable_by(limit, order);
                collected.truncate(limit);
            }
            collected.sort_by(order);
            files = collected
                .into_iter()
                .map(|(_, path)| record(&path))
                .collect();
        }
    }
    active.check()?;
    let paths: Vec<&str> = files.iter().map(|file| file.path.as_str()).collect();
    let content = if truncated {
        format!(
            "Matched at least {0} files. Showing {0} files. More files may remain; narrow path or pattern and retry.\n\n{1}",
            files.len(),
            paths.join("\n")
        )
    } else if files.is_empty() {
        "Matched 0 files. Showing 0 files. Not truncated.".to_owned()
    } else {
        format!(
            "Matched {0} files. Showing {0} files. Not truncated.\n\n{1}",
            files.len(),
            paths.join("\n")
        )
    };
    Ok(succeeded(
        content,
        json!({
            "files": files,
            "truncated": truncated,
            "durationMs": started.elapsed().as_millis() as u64,
        }),
    ))
}

struct ThreadEntries<'a> {
    shared: &'a Mutex<Vec<(Option<SystemTime>, PathBuf)>>,
    entries: Vec<(Option<SystemTime>, PathBuf)>,
}
impl Drop for ThreadEntries<'_> {
    fn drop(&mut self) {
        if self.entries.is_empty() {
            return;
        }
        if let Ok(mut shared) = self.shared.lock() {
            shared.append(&mut self.entries);
        }
    }
}

/// TS `isValidGlobPattern`: a safe, anchored git-style glob.
fn is_valid_glob_pattern(value: &str) -> bool {
    let bytes = value.as_bytes();
    if !(1..=GLOB_QUERY_MAX_LENGTH).contains(&js_len(value))
        || value.trim().is_empty()
        || value
            .chars()
            .any(|c| c <= '\u{1f}' || matches!(c, '\u{7f}' | '\\' | '{' | '}'))
        || value.starts_with('/')
        || (bytes.len() >= 3
            && bytes[0].is_ascii_alphabetic()
            && bytes[1] == b':'
            && bytes[2] == b'/')
        || value.starts_with('!')
        || ["?(", "*(", "+(", "@(", "!("]
            .iter()
            .any(|extglob| value.contains(extglob))
    {
        return false;
    }
    let components: Vec<&str> = value.split('/').collect();
    if components
        .iter()
        .any(|component| component.is_empty() || *component == "." || *component == "..")
    {
        return false;
    }
    for component in &components {
        let chars: Vec<char> = component.chars().collect();
        if (component.contains("**") && *component != "**") || !has_valid_classes(&chars) {
            return false;
        }
    }
    let last = components[components.len() - 1];
    last != "**" && has_literal_anchor(&last.chars().collect::<Vec<_>>())
}

/// End index of a well-formed character class starting at `start`.
fn class_end(chars: &[char], start: usize) -> Option<usize> {
    let mut body_start = start + 1;
    let negated = matches!(chars.get(body_start), Some('!' | '^'));
    if negated {
        body_start += 1;
    }
    let search_from = body_start + usize::from(chars.get(body_start) == Some(&']'));
    let close = search_from + chars.get(search_from..)?.iter().position(|c| *c == ']')?;
    let body: String = chars[body_start..close].iter().collect();
    if body.is_empty() || body.contains('[') {
        return None;
    }
    let body = match body.strip_prefix(']') {
        Some(rest) => format!("\\]{rest}"),
        None => body,
    };
    let source = format!("[{}{body}]", if negated { "^" } else { "" });
    regex::Regex::new(&source).ok()?;
    Some(close + 1)
}

fn has_valid_classes(chars: &[char]) -> bool {
    let mut index = 0;
    while index < chars.len() {
        match chars[index] {
            ']' => return false,
            '[' => match class_end(chars, index) {
                Some(end) => index = end,
                None => return false,
            },
            _ => index += 1,
        }
    }
    true
}

/// At least two consecutive literal characters in the final component.
fn has_literal_anchor(chars: &[char]) -> bool {
    let mut consecutive = 0;
    let mut index = 0;
    while index < chars.len() {
        match chars[index] {
            '[' => {
                consecutive = 0;
                index = class_end(chars, index).expect("classes were validated");
            }
            '*' | '?' => {
                consecutive = 0;
                index += 1;
            }
            _ => {
                consecutive += 1;
                if consecutive >= 2 {
                    return true;
                }
                index += 1;
            }
        }
    }
    false
}

pub(super) async fn grep(
    tools: &FileTools,
    call_id: &str,
    input: &JsonObject,
    cancel: CancellationToken,
    offload: bool,
) -> Result<ToolResult, HostError> {
    let (cwd, home, input, output_dir, call_id) = (
        tools.cwd.clone(),
        tools.home.clone(),
        input.clone(),
        tools.output_dir.clone(),
        call_id.to_owned(),
    );
    run(move || run_grep(&cwd, &home, &input, &output_dir, &call_id, offload, cancel)).await
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum OutputMode {
    Content,
    Files,
}

struct GrepRequest {
    pattern: String,
    path: Option<String>,
    include: Option<String>,
    mode: OutputMode,
    before: usize,
    after: usize,
    line_numbers: bool,
    multiline: bool,
    literal: bool,
    limit: usize,
    timeout_ms: u64,
}

/// TS `normalizeGrepInput`, aliases included.
fn normalize_grep_input(input: &JsonObject) -> Result<GrepRequest, SearchError> {
    for removed in ["ignoreCase", "-i", "offset", "headLimit", "head_limit"] {
        if input.contains_key(removed) {
            return Err(input_error(format!("{removed} is no longer supported")));
        }
    }
    let pattern = match field(input, "pattern") {
        Some(Value::String(pattern)) if !pattern.trim().is_empty() => pattern.clone(),
        _ => {
            return Err(input_error(
                "pattern is required and must be a non-empty string",
            ));
        }
    };
    let path = optional_path(input)?;
    let first = |keys: &[&str]| keys.iter().find_map(|key| field(input, key));
    let include = match first(&["include", "glob"]) {
        None => None,
        Some(Value::String(include)) => Some(include.clone()),
        Some(_) => return Err(input_error("include must be a string")),
    };
    let mode = match first(&["outputMode", "output_mode"]) {
        None => OutputMode::Content,
        Some(value) if value == "content" => OutputMode::Content,
        Some(value) if value == "files" => OutputMode::Files,
        Some(_) => return Err(input_error("outputMode must be \"content\" or \"files\"")),
    };
    let shared = first(&["context", "-C"]);
    let context_limit = |value: Option<&Value>, name: &str| match value {
        None => Ok(0),
        Some(value) => match safe_integer(value) {
            Some(lines) if (0..=GREP_MAX_CONTEXT_LINES as i64).contains(&lines) => {
                Ok(lines as usize)
            }
            _ => Err(input_error(format!(
                "{name} must be an integer from 0 to 10"
            ))),
        },
    };
    let before = context_limit(
        shared.or_else(|| first(&["beforeContext", "-B"])),
        "beforeContext",
    )?;
    let after = context_limit(
        shared.or_else(|| first(&["afterContext", "-A"])),
        "afterContext",
    )?;
    let flag = |value: Option<&Value>, name: &str| match value {
        None => Ok(false),
        Some(Value::Bool(flag)) => Ok(*flag),
        Some(_) => Err(input_error(format!("{name} must be a boolean"))),
    };
    let line_numbers = match first(&["lineNumbers", "-n"]) {
        None => true,
        Some(value) => flag(Some(value), "lineNumbers")?,
    };
    let multiline = flag(field(input, "multiline"), "multiline")?;
    let literal = flag(field(input, "literal"), "literal")?;
    let limit = preview_limit(field(input, "limit"))?;
    let timeout_ms = match field(input, "timeoutMs") {
        None => GREP_DEFAULT_TIMEOUT_MS,
        Some(value) => match safe_integer(value) {
            Some(timeout) if (1..=GREP_HARD_DEADLINE_MS as i64).contains(&timeout) => {
                timeout as u64
            }
            _ => {
                return Err(input_error("timeoutMs must be an integer from 1 to 30000"));
            }
        },
    };
    Ok(GrepRequest {
        pattern,
        path,
        include,
        mode,
        before,
        after,
        line_numbers,
        multiline,
        literal,
        limit,
        timeout_ms,
    })
}

static LOOKBEHIND: LazyLock<regex::Regex> =
    LazyLock::new(|| regex::Regex::new(r"\(\?<[=!]([^)]*)\)").unwrap());
static RANGE_QUANTIFIER: LazyLock<regex::Regex> =
    LazyLock::new(|| regex::Regex::new(r"\{[^}]*,").unwrap());

/// TS `validateRegexSafety`, lexically aware of escapes and character classes
/// so literal `\\1`, `(\*)+`, `([a-z*])+`, and `(\w+\.)+` work cleanly while
/// still rejecting backreferences, variable lookbehind, excessive nesting, and
/// nested quantifiers like `(a+)+` or `(.*)+`.
fn validate_regex_safety(pattern: &str) -> Result<(), SearchError> {
    if js_len(pattern) > GREP_MAX_REGEX_LENGTH {
        return Err(input_error(format!(
            "Pattern exceeds maximum length of {GREP_MAX_REGEX_LENGTH} characters"
        )));
    }
    for captures in LOOKBEHIND.captures_iter(pattern) {
        let inner = &captures[1];
        if inner.contains(['*', '+']) || RANGE_QUANTIFIER.is_match(inner) {
            return Err(input_error(
                "Variable-length lookbehind assertions are not allowed",
            ));
        }
    }
    let mut chars = pattern.chars().peekable();
    let mut in_char_class = false;
    let mut class_first = false;
    let (mut depth, mut max_depth) = (0usize, 0usize);
    // Per open group: `(saw_unescaped_quantifier, saw_trailing_literal_after_quantifier)`.
    // Allows separated patterns like `(\w+\.)+` while catching `(a+)+` and `(.*)+`.
    let mut group_stack: Vec<(bool, bool)> = Vec::new();
    while let Some(c) = chars.next() {
        if c == '\\' {
            if let Some(next) = chars.next() {
                if !in_char_class
                    && (matches!(next, '1'..='9') || (next == 'k' && chars.peek() == Some(&'<')))
                {
                    return Err(input_error(
                        "Backreferences (\\1, \\k<name>) are not allowed",
                    ));
                }
                if !in_char_class
                    && let Some(top) = group_stack.last_mut()
                    && top.0
                    && matches!(next, '.' | '/' | ':' | '-' | '_' | ',' | ';')
                {
                    top.1 = true;
                }
            }
            class_first = false;
            continue;
        }
        if in_char_class {
            if c == ']' && !class_first {
                in_char_class = false;
            }
            class_first = false;
            continue;
        }
        match c {
            '[' => {
                in_char_class = true;
                class_first = true;
                if chars.peek() == Some(&'^') {
                    chars.next();
                }
            }
            '(' => {
                depth += 1;
                max_depth = max_depth.max(depth);
                group_stack.push((false, false));
            }
            ')' => {
                depth = depth.saturating_sub(1);
                if let Some((has_quant, has_separator)) = group_stack.pop() {
                    let outer_quant = matches!(chars.peek(), Some('*' | '+'));
                    if has_quant && !has_separator && outer_quant {
                        return Err(input_error(
                            "Potentially catastrophic quantifier pattern detected (group with alternation/wildcard + broad quantifier)",
                        ));
                    }
                    if (has_quant || outer_quant)
                        && let Some(parent) = group_stack.last_mut()
                    {
                        parent.0 = true;
                    }
                }
            }
            '*' | '+' => {
                if let Some(top) = group_stack.last_mut() {
                    top.0 = true;
                    top.1 = false;
                }
            }
            '/' | ':' | '-' | '_' | ',' | ';' => {
                if let Some(top) = group_stack.last_mut()
                    && top.0
                {
                    top.1 = true;
                }
            }
            _ => {}
        }
    }
    if max_depth > GREP_MAX_NESTING_DEPTH {
        return Err(input_error(format!(
            "Pattern nesting depth {max_depth} exceeds maximum of {GREP_MAX_NESTING_DEPTH}"
        )));
    }
    Ok(())
}

#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
struct ContentMatch {
    file: String,
    line: u64,
    #[serde(skip)]
    end_line: Option<u64>,
    column: usize,
    content: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    before_start_line: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    context: Option<MatchContext>,
}
#[derive(Serialize, Clone, Default)]
struct MatchContext {
    before: Vec<String>,
    after: Vec<String>,
}
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct FileCount {
    file: String,
    match_count: usize,
    #[serde(skip)]
    capped: bool,
}
#[derive(Serialize)]
struct SkippedFile {
    file: String,
    reason: &'static str,
}

fn glob_targets_lockfile(glob: &str) -> bool {
    const LOCKFILE_MARKERS: [&str; 7] = [
        ".lock",
        "-lock.",
        "lock.yaml",
        "lock.json",
        "package-lock",
        "pnpm-lock",
        "go.sum",
    ];
    let glob = glob.to_ascii_lowercase();
    if LOCKFILE_MARKERS.iter().any(|marker| glob.contains(marker)) {
        return true;
    }
    let name = glob.rsplit('/').next().unwrap_or(&glob);
    if !name.contains(['*', '?', '[', '{']) {
        return false;
    }
    let stem = name.split(['*', '?', '[', '{']).next().unwrap_or("");
    if stem.is_empty() {
        return false;
    }
    let Ok(matcher) = globset::Glob::new(name).map(|compiled| compiled.compile_matcher()) else {
        return false;
    };
    LOCKFILES.iter().any(|file| matcher.is_match(file))
}

/// Ranks search results: 0 = primary source code, 1 = generated/type-def/docs,
/// 2 = tests, specs, mocks, fixtures, and snapshots. Preserves alphabetical
/// ordering within each tier.
fn path_priority(path: &str) -> u8 {
    let lower = path.to_ascii_lowercase();
    let segments: Vec<&str> = lower.split(['/', '\\']).collect();
    let is_test = segments.iter().any(|segment| {
        matches!(
            *segment,
            "test"
                | "tests"
                | "__tests__"
                | "spec"
                | "specs"
                | "fixtures"
                | "testdata"
                | "__mocks__"
                | "__snapshots__"
        ) || segment.ends_with(".test.ts")
            || segment.ends_with(".test.tsx")
            || segment.ends_with(".test.js")
            || segment.ends_with(".test.mjs")
            || segment.ends_with(".spec.ts")
            || segment.ends_with(".spec.tsx")
            || segment.ends_with(".spec.js")
            || segment.ends_with("_test.rs")
            || segment.ends_with("_test.go")
            || segment.ends_with("_test.py")
            || segment.contains(".mock.")
            || segment.contains(".stories.")
            || segment.starts_with("test_")
    });
    if is_test {
        return 2;
    }
    let is_generated_or_doc = segments.iter().any(|segment| {
        matches!(*segment, "docs" | "doc")
            || segment.ends_with(".d.ts")
            || segment.ends_with(".pb.go")
            || segment.contains(".generated.")
    });
    if is_generated_or_doc { 1 } else { 0 }
}

fn has_regex_metachars(pattern: &str) -> bool {
    pattern
        .chars()
        .any(|c| matches!(c, '(' | ')' | '[' | ']' | '{' | '}' | '+' | '?' | '$' | '^'))
}

fn glob_targets_dir(glob: &str, dir: &str) -> bool {
    let glob = glob.to_ascii_lowercase();
    let dir = dir.to_ascii_lowercase();
    glob.split(['/', '\\'])
        .any(|part| part == dir || part.trim_matches('*') == dir)
}

fn json_len<T: Serialize>(value: &T) -> usize {
    struct CountWriter(usize);
    impl std::io::Write for CountWriter {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0 = self.0.saturating_add(bytes.len());
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut writer = CountWriter(0);
    serde_json::to_writer(&mut writer, value).map_or(usize::MAX, |()| writer.0)
}

/// Serialized size of one result array: element bytes plus separators.
#[derive(Default, Clone, Copy)]
struct ArraySize {
    bytes: usize,
    count: usize,
}
impl ArraySize {
    fn with(self, bytes: usize) -> Self {
        Self {
            bytes: self.bytes + bytes,
            count: self.count + 1,
        }
    }
    fn total(self) -> usize {
        self.bytes + self.count.saturating_sub(1)
    }
}

/// Independent cap on `skippedFiles` metadata so binary/large asset directories
/// never exhaust the match byte budget or abort the search.
const MAX_SKIPPED_FILES: usize = 100;
const SKIPPED_FILES_BYTE_LIMIT: usize = 32 * 1024;

/// Collected results with the TS preview limits and byte budget.
struct Results {
    limit: usize,
    base_bytes: usize,
    matches: Vec<ContentMatch>,
    files: Vec<FileCount>,
    skipped: Vec<SkippedFile>,
    sizes: [ArraySize; 3],
    truncated: bool,
    /// Stop the whole search.
    frozen: bool,
}
fn results_base_bytes(mode: OutputMode) -> usize {
    let base = match mode {
        OutputMode::Content => json!({
            "outputMode": "content", "matches": [], "truncated": true,
            "skippedFiles": [], "durationMs": 9_007_199_254_740_991u64,
        }),
        OutputMode::Files => json!({
            "outputMode": "files", "files": [], "truncated": true,
            "skippedFiles": [], "durationMs": 9_007_199_254_740_991u64,
        }),
    };
    json_len(&base)
}
impl Results {
    fn new(limit: usize, base_bytes: usize) -> Self {
        Self {
            limit,
            base_bytes,
            matches: Vec::new(),
            files: Vec::new(),
            skipped: Vec::new(),
            sizes: [ArraySize::default(); 3],
            truncated: false,
            frozen: false,
        }
    }
    fn fits(&self, sizes: [ArraySize; 3]) -> bool {
        self.base_bytes + sizes.iter().map(|size| size.total()).sum::<usize>()
            <= SEARCH_RESULT_BYTE_LIMIT
    }
    fn stop_for_budget(&mut self) -> Result<bool, SearchError> {
        if self.matches.is_empty() && self.files.is_empty() {
            return Err(SearchError::Search(
                "search_limit",
                "Grep result exceeds byte limit".into(),
            ));
        }
        self.truncated = true;
        self.frozen = true;
        Ok(true)
    }
    /// Returns whether the search must stop.
    fn add_match(&mut self, record: ContentMatch) -> Result<bool, SearchError> {
        if self.matches.len() >= self.limit {
            self.truncated = true;
            self.frozen = true;
            return Ok(true);
        }
        let mut sizes = self.sizes;
        sizes[0] = sizes[0].with(json_len(&record));
        if !self.fits(sizes) {
            return self.stop_for_budget();
        }
        self.sizes = sizes;
        self.matches.push(record);
        Ok(false)
    }
    fn add_file(&mut self, record: FileCount) -> Result<bool, SearchError> {
        if self.files.len() >= self.limit {
            self.truncated = true;
            self.frozen = true;
            return Ok(true);
        }
        let mut sizes = self.sizes;
        sizes[1] = sizes[1].with(json_len(&record));
        if !self.fits(sizes) {
            return self.stop_for_budget();
        }
        self.sizes = sizes;
        self.files.push(record);
        Ok(false)
    }
    fn add_skipped(&mut self, file: String, reason: &'static str) -> Result<bool, SearchError> {
        if self.skipped.len() >= MAX_SKIPPED_FILES {
            return Ok(false);
        }
        let record = SkippedFile { file, reason };
        let mut sizes = self.sizes;
        sizes[2] = sizes[2].with(json_len(&record));
        if sizes[2].total() > SKIPPED_FILES_BYTE_LIMIT || !self.fits(sizes) {
            return Ok(false);
        }
        self.sizes = sizes;
        self.skipped.push(record);
        Ok(false)
    }
}

fn run_grep(
    cwd: &Path,
    home: &Path,
    input: &JsonObject,
    output_dir: &Path,
    call_id: &str,
    offload: bool,
    cancel: CancellationToken,
) -> Result<ToolResult, SearchError> {
    let request = normalize_grep_input(input)?;
    if request.literal {
        if js_len(&request.pattern) > GREP_MAX_REGEX_LENGTH {
            return Err(input_error(format!(
                "Pattern exceeds maximum length of {GREP_MAX_REGEX_LENGTH} characters"
            )));
        }
    } else {
        validate_regex_safety(&request.pattern)?;
    }
    let mut builder = RegexMatcherBuilder::new();
    builder.case_smart(true).fixed_strings(request.literal);
    if request.multiline {
        builder.multi_line(true).dot_matches_new_line(true);
    } else {
        builder.line_terminator(Some(b'\n'));
    }
    let matcher = builder.build(&request.pattern).map_err(|error| {
        let hint = if request.literal {
            ""
        } else {
            " Hint: pass literal: true for plain-text search."
        };
        input_error(format!("Invalid regex pattern: {error}{hint}"))
    })?;
    let scope = resolve_scope(cwd, home, request.path.as_deref())?;
    let started = Instant::now();
    let active = Active {
        cancel,
        deadline: started + Duration::from_millis(request.timeout_ms),
        timeout_message: "Grep search deadline expired",
    };
    active.check()?;
    let root = scope.output_root().to_owned();
    let base_bytes = results_base_bytes(request.mode);
    let (before, after) = match request.mode {
        OutputMode::Files => (0, 0),
        OutputMode::Content => (request.before, request.after),
    };
    let mut results = Results::new(request.limit, base_bytes);
    let mut search = FileSearch {
        request: &request,
        matcher: &matcher,
        active: &active,
        max_per_file: match &scope {
            Scope::File(_) => request.limit,
            Scope::Directory(_) => GREP_MAX_MATCHES_PER_FILE,
        },
        searcher: SearcherBuilder::new()
            .line_number(true)
            .before_context(before)
            .after_context(after)
            .binary_detection(BinaryDetection::quit(b'\x00'))
            .build(),
    };
    match &scope {
        Scope::File(path) => {
            let include_matches = match &request.include {
                None => true,
                Some(include) => {
                    let matcher = globset::GlobBuilder::new(include)
                        .literal_separator(true)
                        .build()
                        .map_err(|error| input_error(format!("Invalid glob: {error}")))?
                        .compile_matcher();
                    if include.contains('/') {
                        matcher.is_match(relative(cwd, path))
                            || matcher.is_match(relative(&root, path))
                    } else {
                        matcher.is_match(file_name(path))
                    }
                }
            };
            if excluded_file(path) || !include_matches {
            } else if std::fs::metadata(path)
                .is_ok_and(|metadata| metadata.len() > SEARCH_MAX_FILE_SIZE_BYTES)
            {
                results.add_skipped(relative(&root, path), "too_large")?;
            } else {
                search.file(path, &root, &mut results)?;
            }
        }
        Scope::Directory(path) => {
            let include = request.include.as_deref().map(|include| (include, false));
            let threads = std::thread::available_parallelism()
                .map(|count| count.get().min(8))
                .unwrap_or(4);
            let mut builder = walk_builder(path, include, Some(SEARCH_MAX_FILE_SIZE_BYTES))?;
            builder.threads(threads);
            let outcomes = Mutex::new(Vec::<FileOutcome>::new());
            let failure = Mutex::new(None);
            let stopped = AtomicBool::new(false);
            let high_prio_bytes = AtomicUsize::new(0);
            let low_prio_bytes = AtomicUsize::new(0);
            let budget_truncated = AtomicBool::new(false);
            let files_cap = request.limit.saturating_mul(10).clamp(500, 5_000);
            let low_prio_cap = (files_cap / 2).max(100);
            let matched_files = AtomicUsize::new(0);
            let low_prio_matched = AtomicUsize::new(0);
            let skipped_only_collected = AtomicUsize::new(0);
            builder.build_parallel().run(|| {
                let mut worker = FileSearch {
                    request: &request,
                    matcher: &matcher,
                    active: &active,
                    max_per_file: GREP_MAX_MATCHES_PER_FILE,
                    searcher: SearcherBuilder::new()
                        .line_number(true)
                        .before_context(before)
                        .after_context(after)
                        .binary_detection(BinaryDetection::quit(b'\x00'))
                        .build(),
                };
                let mut thread_outcomes = ThreadFileOutcomes {
                    shared: &outcomes,
                    outcomes: Vec::new(),
                };
                let failure = &failure;
                let stopped = &stopped;
                let high_prio_bytes = &high_prio_bytes;
                let low_prio_bytes = &low_prio_bytes;
                let budget_truncated = &budget_truncated;
                let matched_files = &matched_files;
                let low_prio_matched = &low_prio_matched;
                let skipped_only_collected = &skipped_only_collected;
                let active = &active;
                let root = &root;
                let request = &request;
                Box::new(move |entry| {
                    if stopped.load(Ordering::Relaxed) {
                        return WalkState::Quit;
                    }
                    if let Err(error) = active.check() {
                        record_failure(failure, stopped, error);
                        return WalkState::Quit;
                    }
                    let Ok(entry) = entry else {
                        return WalkState::Continue;
                    };
                    if !is_file(&entry) {
                        return WalkState::Continue;
                    }
                    // Reserve half of `files_cap` and a dedicated byte budget for
                    // production source files so large tests/docs/fixtures never
                    // exhaust the cap or trigger `WalkState::Quit` before `src/`.
                    let rel_path = relative(root, entry.path());
                    let is_low_prio = path_priority(&rel_path) >= 2;
                    if is_low_prio
                        && (low_prio_matched.load(Ordering::Relaxed) >= low_prio_cap
                            || low_prio_bytes.load(Ordering::Relaxed) >= SEARCH_RESULT_BYTE_LIMIT)
                    {
                        budget_truncated.store(true, Ordering::Relaxed);
                        return WalkState::Continue;
                    }
                    let mut local = Results::new(request.limit, base_bytes);
                    let outcome = worker.file(entry.path(), root, &mut local);
                    match outcome {
                        Ok(()) => {
                            let outcome = FileOutcome {
                                matches: local.matches,
                                files: local.files,
                                skipped: local.skipped,
                                truncated: local.truncated,
                            };
                            if outcome.matches.is_empty()
                                && outcome.files.is_empty()
                                && outcome.skipped.is_empty()
                                && !outcome.truncated
                            {
                                return WalkState::Continue;
                            }
                            let matched = outcome.has_matches();
                            if !matched && !outcome.truncated {
                                // Skipped-only files are capped independently and must
                                // never consume match byte budgets or stop walking.
                                if skipped_only_collected.fetch_add(1, Ordering::Relaxed)
                                    >= MAX_SKIPPED_FILES
                                {
                                    return WalkState::Continue;
                                }
                                thread_outcomes.outcomes.push(outcome);
                                return WalkState::Continue;
                            }
                            if matched && is_low_prio {
                                let prev = low_prio_matched.fetch_add(1, Ordering::Relaxed);
                                if prev >= low_prio_cap {
                                    budget_truncated.store(true, Ordering::Relaxed);
                                    return WalkState::Continue;
                                }
                            }
                            let bytes = outcome.bytes();
                            if is_low_prio {
                                let collected = low_prio_bytes.fetch_add(bytes, Ordering::Relaxed);
                                if collected.saturating_add(bytes) > SEARCH_RESULT_BYTE_LIMIT {
                                    budget_truncated.store(true, Ordering::Relaxed);
                                    return WalkState::Continue;
                                }
                            } else {
                                let collected = high_prio_bytes.fetch_add(bytes, Ordering::Relaxed);
                                if collected.saturating_add(bytes) > SEARCH_RESULT_BYTE_LIMIT * 2 {
                                    // Keep the triggering file's matches (clamped by final merge)
                                    // instead of dropping it and returning 0 matches + truncated.
                                    thread_outcomes.outcomes.push(outcome);
                                    budget_truncated.store(true, Ordering::Relaxed);
                                    stopped.store(true, Ordering::Relaxed);
                                    return WalkState::Quit;
                                }
                            }
                            thread_outcomes.outcomes.push(outcome);
                            if matched
                                && !is_low_prio
                                && matched_files.fetch_add(1, Ordering::Relaxed) >= files_cap
                            {
                                budget_truncated.store(true, Ordering::Relaxed);
                                stopped.store(true, Ordering::Relaxed);
                                return WalkState::Quit;
                            }
                            WalkState::Continue
                        }
                        Err(error) => {
                            record_failure(failure, stopped, error);
                            WalkState::Quit
                        }
                    }
                })
            });
            if let Some(error) = failure.into_inner().unwrap() {
                return Err(error);
            }
            let mut outcomes = outcomes
                .into_inner()
                .unwrap_or_else(|error| error.into_inner());
            outcomes.sort_by(|left, right| {
                let left_file = left.file();
                let right_file = right.file();
                (path_priority(left_file), left_file)
                    .cmp(&(path_priority(right_file), right_file))
            });
            for mut outcome in outcomes {
                outcome
                    .matches
                    .sort_by_key(|record| (record.line, record.column));
                for record in outcome.matches {
                    if results.add_match(record)? {
                        break;
                    }
                }
                if results.frozen {
                    break;
                }
                for record in outcome.files {
                    if results.add_file(record)? {
                        break;
                    }
                }
                if results.frozen {
                    break;
                }
                for record in outcome.skipped {
                    if results.add_skipped(record.file, record.reason)? {
                        break;
                    }
                }
                if outcome.truncated {
                    results.truncated = true;
                }
                if results.frozen {
                    break;
                }
            }
            if budget_truncated.load(Ordering::Relaxed) {
                results.truncated = true;
            }
        }
    }
    active.check()?;
    let duration = started.elapsed().as_millis() as u64;
    let (mut content, structured) = match request.mode {
        OutputMode::Content => (
            format_content(&results.matches, request.line_numbers, results.truncated),
            json!({
                "matches": results.matches,
                "truncated": results.truncated,
                "skippedFiles": results.skipped,
                "durationMs": duration,
            }),
        ),
        OutputMode::Files => (
            format_files(&results.files, results.truncated),
            json!({
                "files": results.files,
                "truncated": results.truncated,
                "skippedFiles": results.skipped,
                "durationMs": duration,
            }),
        ),
    };
    if !request.literal
        && results.matches.is_empty()
        && results.files.is_empty()
        && has_regex_metachars(&request.pattern)
    {
        content.push_str(
            "\nHint: pattern contains regex metacharacters; retry with literal: true for plain-text search.",
        );
    }
    let mut fields = match structured {
        Value::Object(fields) => fields,
        _ => unreachable!("grep structured content is an object"),
    };
    let content = if js_len(&content) > GREP_INLINE_MAX_CHARS
        || content.len() > GREP_INLINE_MAX_CHARS
    {
        if !offload {
            clip_grep_output(&content)
        } else {
            match write_output(output_dir, "grep", call_id, &content) {
                Ok(path) => {
                    let path = path.to_string_lossy().into_owned();
                    let heading = content
                        .split_once("\n\n")
                        .map_or(content.as_str(), |(heading, _)| heading);
                    let preview = grep_preview(&content, &path);
                    let mut file_counts: Vec<(String, usize)> = Vec::new();
                    if let Some(matches) = fields.remove("matches")
                        && let Some(matches) = matches.as_array()
                    {
                        let mut counts = std::collections::BTreeMap::<String, usize>::new();
                        for m in matches {
                            if let Some(f) = m.get("file").and_then(Value::as_str) {
                                *counts.entry(f.to_owned()).or_default() += 1;
                            }
                        }
                        file_counts = counts.into_iter().collect();
                        fields.insert("matchCount".into(), Value::from(matches.len()));
                    }
                    if let Some(files) = fields.remove("files")
                        && let Some(files) = files.as_array()
                    {
                        if file_counts.is_empty() {
                            for entry in files {
                                if let Some(f) = entry.get("file").and_then(Value::as_str) {
                                    let count = entry
                                        .get("matchCount")
                                        .and_then(Value::as_u64)
                                        .unwrap_or(1)
                                        as usize;
                                    file_counts.push((f.to_owned(), count));
                                }
                            }
                        }
                        fields.insert("fileCount".into(), Value::from(files.len()));
                    }
                    let summary_section = if !file_counts.is_empty() {
                        let shown: Vec<String> = file_counts
                            .iter()
                            .take(40)
                            .map(|(f, n)| format!("- {f} ({n})"))
                            .collect();
                        let extra = if file_counts.len() > 40 {
                            format!("\n- ... ({} more files)", file_counts.len() - 40)
                        } else {
                            String::new()
                        };
                        format!("\n\nMatched files ({}):\n{}{extra}", file_counts.len(), shown.join("\n"))
                    } else {
                        String::new()
                    };
                    fields.insert("offloaded".into(), Value::Bool(true));
                    fields.insert("outputPath".into(), Value::String(path.clone()));
                    format!(
                        "{heading}\n\nGrep output too large ({} bytes). Full output: {path}{summary_section}\n\nPreview:\n{preview}",
                        content.len()
                    )
                }
                Err(_) => clip_grep_output(&content),
            }
        }
    } else {
        content
    };
    Ok(succeeded(content, Value::Object(fields)))
}

struct FileOutcome {
    matches: Vec<ContentMatch>,
    files: Vec<FileCount>,
    skipped: Vec<SkippedFile>,
    truncated: bool,
}

struct ThreadFileOutcomes<'a> {
    shared: &'a Mutex<Vec<FileOutcome>>,
    outcomes: Vec<FileOutcome>,
}
impl Drop for ThreadFileOutcomes<'_> {
    fn drop(&mut self) {
        if self.outcomes.is_empty() {
            return;
        }
        self.shared
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .append(&mut self.outcomes);
    }
}

impl FileOutcome {
    fn has_matches(&self) -> bool {
        !self.matches.is_empty() || !self.files.is_empty()
    }
    fn file(&self) -> &str {
        self.matches
            .first()
            .map(|record| record.file.as_str())
            .or_else(|| self.files.first().map(|record| record.file.as_str()))
            .or_else(|| self.skipped.first().map(|record| record.file.as_str()))
            .unwrap_or_default()
    }
    fn bytes(&self) -> usize {
        self.matches
            .iter()
            .map(|record| {
                record.file.len()
                    + record.content.len()
                    + record
                        .context
                        .iter()
                        .flat_map(|context| context.before.iter().chain(&context.after))
                        .map(String::len)
                        .sum::<usize>()
            })
            .chain(self.files.iter().map(|record| record.file.len()))
            .sum()
    }
}

fn record_failure(failure: &Mutex<Option<SearchError>>, stopped: &AtomicBool, error: SearchError) {
    stopped.store(true, Ordering::Relaxed);
    let mut slot = failure.lock().unwrap();
    if slot.is_none() {
        *slot = Some(error);
    }
}

struct FileSearch<'a> {
    request: &'a GrepRequest,
    matcher: &'a RegexMatcher,
    active: &'a Active,
    max_per_file: usize,
    searcher: Searcher,
}
impl FileSearch<'_> {
    fn file(&mut self, path: &Path, root: &Path, results: &mut Results) -> Result<(), SearchError> {
        if self.request.multiline {
            return self.multiline_file(path, root, results);
        }
        let mut sink = FileSink {
            request: self.request,
            matcher: self.matcher,
            active: self.active,
            results,
            root,
            path,
            file: None,
            max_per_file: self.max_per_file,
            active_file: false,
            raw: 0,
            eligible: 0,
            capped: false,
            current: Vec::new(),
            prefix_committed: false,
            before: VecDeque::new(),
            last: None,
            binary: false,
            failure: None,
        };
        let searched = self.searcher.search_path(self.matcher, path, &mut sink);
        if let Some(failure) = sink.failure.take() {
            return Err(failure);
        }
        if let Err(error) = searched
            && !sink.active_file
        {
            let reason = if error.kind() == std::io::ErrorKind::PermissionDenied {
                "permission_denied"
            } else {
                "read_error"
            };
            let root = sink.root;
            let path = sink.path;
            let file = cached_relative(&mut sink.file, root, path);
            sink.results.add_skipped(file, reason)?;
            return Ok(());
        }
        sink.end()
    }

    /// Multi-line matching over the whole file (the TS JavaScript path).
    fn multiline_file(
        &mut self,
        path: &Path,
        root: &Path,
        results: &mut Results,
    ) -> Result<(), SearchError> {
        let mut file = None::<String>;
        let mut handle = match std::fs::File::open(path) {
            Ok(handle) => handle,
            Err(error) => {
                let reason = if error.kind() == std::io::ErrorKind::PermissionDenied {
                    "permission_denied"
                } else {
                    "read_error"
                };
                let name = cached_relative(&mut file, root, path);
                results.add_skipped(name, reason)?;
                return Ok(());
            }
        };
        match handle.metadata() {
            Ok(metadata) if metadata.is_file() => {}
            Ok(_) => {
                let name = cached_relative(&mut file, root, path);
                results.add_skipped(name, "read_error")?;
                return Ok(());
            }
            Err(error) => {
                let reason = if error.kind() == std::io::ErrorKind::PermissionDenied {
                    "permission_denied"
                } else {
                    "read_error"
                };
                let name = cached_relative(&mut file, root, path);
                results.add_skipped(name, reason)?;
                return Ok(());
            }
        }
        let mut head = [0u8; MULTILINE_HEAD_BYTES];
        let mut filled = 0;
        loop {
            if filled == head.len() {
                break;
            }
            match handle.read(&mut head[filled..]) {
                Ok(0) => break,
                Ok(read) => filled += read,
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(error) => {
                    let reason = if error.kind() == std::io::ErrorKind::PermissionDenied {
                        "permission_denied"
                    } else {
                        "read_error"
                    };
                    let name = cached_relative(&mut file, root, path);
                    results.add_skipped(name, reason)?;
                    return Ok(());
                }
            }
        }
        self.active.check()?;
        if head[..filled].contains(&0) {
            let name = cached_relative(&mut file, root, path);
            results.add_skipped(name, "binary")?;
            return Ok(());
        }
        let mut bytes = Vec::with_capacity(filled);
        bytes.extend_from_slice(&head[..filled]);
        if let Err(error) = handle
            .by_ref()
            .take((SEARCH_MAX_FILE_SIZE_BYTES + 1).saturating_sub(filled as u64))
            .read_to_end(&mut bytes)
        {
            let reason = if error.kind() == std::io::ErrorKind::PermissionDenied {
                "permission_denied"
            } else {
                "read_error"
            };
            let name = cached_relative(&mut file, root, path);
            results.add_skipped(name, reason)?;
            return Ok(());
        }
        self.active.check()?;
        if bytes.len() as u64 > SEARCH_MAX_FILE_SIZE_BYTES {
            let name = cached_relative(&mut file, root, path);
            results.add_skipped(name, "too_large")?;
            return Ok(());
        }
        if bytes.contains(&0) {
            let name = cached_relative(&mut file, root, path);
            results.add_skipped(name, "binary")?;
            return Ok(());
        }
        let text = String::from_utf8_lossy(&bytes);
        let haystack = text.as_bytes();
        let mut found = Vec::new();
        let mut file_capped = false;
        let mut at = 0;
        while at <= haystack.len() {
            self.active.check()?;
            let Ok(Some(found_match)) = self.matcher.find_at(haystack, at) else {
                break;
            };
            if found.len() >= self.max_per_file {
                file_capped = true;
                if self.request.mode != OutputMode::Files {
                    results.truncated = true;
                }
                break;
            }
            let start = text.floor_char_boundary(found_match.start());
            let end = if found_match.is_empty() {
                start
            } else {
                text.ceil_char_boundary(found_match.end())
            };
            let line_start = text[..start].rfind('\n').map_or(0, |index| index + 1);
            let start_line = text[..start].matches('\n').count() as u64 + 1;
            let end_body = text[..end].strip_suffix('\n').unwrap_or(&text[..end]);
            let end_line = (end_body.matches('\n').count() as u64 + 1).max(start_line);
            found.push(ContentMatch {
                file: cached_relative(&mut file, root, path),
                line: start_line,
                end_line: (end_line > start_line).then_some(end_line),
                column: js_len(&text[line_start..start]) + 1,
                content: truncate_multiline_content(&text[start..end]),
                before_start_line: None,
                context: None,
            });
            at = if found_match.is_empty() {
                if found_match.end() >= text.len() {
                    break;
                }
                text.ceil_char_boundary(found_match.end() + 1)
            } else {
                found_match.end()
            };
        }
        if self.request.mode == OutputMode::Files {
            if !found.is_empty() {
                results.add_file(FileCount {
                    file: cached_relative(&mut file, root, path),
                    match_count: found.len(),
                    capped: file_capped,
                })?;
            }
            return Ok(());
        }
        let lines: Vec<&str> = text
            .split('\n')
            .map(|line| line.strip_suffix('\r').unwrap_or(line))
            .collect();
        let (before, after) = (self.request.before as u64, self.request.after as u64);
        let mut last_output = 0u64;
        let mut iter = found.into_iter().peekable();
        while let Some(mut record) = iter.next() {
            let next_line = iter.peek().map(|next| next.line);
            let match_end = record.end_line.unwrap_or(record.line);
            if before > 0 || after > 0 {
                let start = (record.line.saturating_sub(before))
                    .max(1)
                    .max(last_output + 1);
                let mut after_end = (match_end + after).min(lines.len() as u64);
                if let Some(next) = next_line {
                    after_end = after_end.min(next.saturating_sub(1));
                }
                let range = |from: u64, to: u64| -> Vec<String> {
                    (from..=to)
                        .filter(|line| *line >= 1)
                        .map(|line| truncate_context_line(lines[line as usize - 1].to_owned()))
                        .collect()
                };
                let before_lines = if start < record.line {
                    range(start, record.line - 1)
                } else {
                    Vec::new()
                };
                let after_lines = if match_end < after_end {
                    range(match_end + 1, after_end)
                } else {
                    Vec::new()
                };
                last_output = last_output.max(match_end.max(after_end));
                if !before_lines.is_empty() || !after_lines.is_empty() {
                    if !before_lines.is_empty() {
                        record.before_start_line = Some(start);
                    }
                    record.context = Some(MatchContext {
                        before: before_lines,
                        after: after_lines,
                    });
                }
            } else {
                last_output = last_output.max(match_end);
            }
            if results.add_match(record)? {
                return Ok(());
            }
        }
        Ok(())
    }
}

/// Per-file consumer of line-oriented search events (TS ripgrep JSON consumer).
struct FileSink<'a, 'p> {
    request: &'a GrepRequest,
    matcher: &'a RegexMatcher,
    active: &'a Active,
    results: &'a mut Results,
    root: &'p Path,
    path: &'p Path,
    file: Option<String>,
    max_per_file: usize,
    /// A match or context line was reported (ripgrep's `begin`).
    active_file: bool,
    raw: usize,
    eligible: usize,
    capped: bool,
    current: Vec<ContentMatch>,
    prefix_committed: bool,
    before: VecDeque<(u64, String)>,
    last: Option<usize>,
    binary: bool,
    failure: Option<SearchError>,
}
impl FileSink<'_, '_> {
    fn fail(&mut self, error: SearchError) -> bool {
        self.failure = Some(error);
        false
    }
    /// Maps a stop decision to the sink's continue flag.
    fn step(&mut self, outcome: Result<bool, SearchError>) -> bool {
        match outcome {
            Ok(stop) => !stop,
            Err(error) => self.fail(error),
        }
    }
    fn commit_current(&mut self) -> Result<bool, SearchError> {
        for record in std::mem::take(&mut self.current) {
            if self.results.add_match(record)? {
                return Ok(true);
            }
        }
        Ok(false)
    }
    fn commit_file(&mut self) -> Result<bool, SearchError> {
        if self.eligible == 0 {
            return Ok(false);
        }
        let (root, path) = (self.root, self.path);
        self.results.add_file(FileCount {
            file: cached_relative(&mut self.file, root, path),
            match_count: self.eligible,
            capped: self.capped,
        })
    }
    fn commit(&mut self) -> Result<bool, SearchError> {
        match self.request.mode {
            OutputMode::Content => self.commit_current(),
            OutputMode::Files => self.commit_file(),
        }
    }
    /// The per-file match ceiling was reached: keep the prefix, mark truncation
    /// (in `Files` mode the file itself is included, so only per-file `capped`
    /// is set without marking the file list globally truncated).
    fn commit_prefix(&mut self) -> Result<bool, SearchError> {
        self.capped = true;
        let stopped = self.commit()?;
        self.prefix_committed = true;
        if self.request.mode != OutputMode::Files {
            self.results.truncated = true;
        }
        self.last = None;
        self.before.clear();
        Ok(stopped)
    }
    fn end(mut self) -> Result<(), SearchError> {
        if !self.active_file || self.prefix_committed {
            return Ok(());
        }
        if self.binary {
            let (root, path) = (self.root, self.path);
            let file = cached_relative(&mut self.file, root, path);
            self.results.add_skipped(file, "binary")?;
            return Ok(());
        }
        self.commit()?;
        Ok(())
    }
    fn line_text(bytes: &[u8]) -> String {
        let bytes = bytes.strip_suffix(b"\n").unwrap_or(bytes);
        let bytes = bytes.strip_suffix(b"\r").unwrap_or(bytes);
        String::from_utf8_lossy(bytes).into_owned()
    }
    fn after_of_last(&self, line: u64) -> Option<usize> {
        self.last.filter(|index| {
            let last = self.current[*index].line;
            line > last && line <= last + self.request.after as u64
        })
    }
    fn on_match(&mut self, line: u64, bytes: &[u8]) -> Result<bool, SearchError> {
        // Only mark per-file truncation when match #(max_per_file + 1) actually
        // exists; an exact `max_per_file` match count is complete, not truncated.
        if self.raw >= self.max_per_file {
            self.commit_prefix()?;
            return Ok(true);
        }
        self.raw += 1;
        self.eligible += 1;
        if self.request.mode == OutputMode::Content {
            let text = Self::line_text(bytes);
            let start = self
                .matcher
                .find(text.as_bytes())
                .ok()
                .flatten()
                .map_or(0, |found| found.start());
            let start = text.floor_char_boundary(start);
            let column = js_len(&text[..start]) + 1;
            let content = truncate_match_line(text, start, GREP_MAX_LINE_LENGTH);
            let owned: Vec<(u64, String)> = self
                .before
                .drain(..)
                .filter(|(number, _)| {
                    *number + self.request.before as u64 >= line && *number < line
                })
                .collect();
            let file = cached_relative(&mut self.file, self.root, self.path);
            let mut record = ContentMatch {
                file,
                line,
                end_line: None,
                column,
                content,
                before_start_line: None,
                context: None,
            };
            if let Some((first, _)) = owned.first() {
                record.before_start_line = Some(*first);
                record.context = Some(MatchContext {
                    before: owned.into_iter().map(|(_, text)| text).collect(),
                    after: Vec::new(),
                });
            }
            self.current.push(record);
            self.last = Some(self.current.len() - 1);
            if self.results.matches.len() + self.current.len() > self.request.limit {
                return self.commit_current();
            }
        }
        Ok(false)
    }
    fn on_context(&mut self, line: u64, bytes: &[u8]) -> Result<bool, SearchError> {
        if self.request.mode != OutputMode::Content || self.prefix_committed {
            return Ok(false);
        }
        let text = truncate_context_line(Self::line_text(bytes));
        if let Some(index) = self.after_of_last(line) {
            self.current[index]
                .context
                .get_or_insert_with(MatchContext::default)
                .after
                .push(text);
        } else if self.raw < self.max_per_file {
            self.before.push_back((line, text));
            if self.before.len() > self.request.before {
                self.before.pop_front();
            }
        }
        Ok(false)
    }
}
impl Sink for FileSink<'_, '_> {
    type Error = std::io::Error;

    fn matched(&mut self, _: &Searcher, found: &SinkMatch<'_>) -> Result<bool, Self::Error> {
        if let Err(error) = self.active.check() {
            return Ok(self.fail(error));
        }
        self.active_file = true;
        let outcome = self.on_match(found.line_number().unwrap_or(0), found.bytes());
        Ok(self.step(outcome) && !self.results.frozen)
    }

    fn context(&mut self, _: &Searcher, context: &SinkContext<'_>) -> Result<bool, Self::Error> {
        if let Err(error) = self.active.check() {
            return Ok(self.fail(error));
        }
        self.active_file = true;
        let outcome = self.on_context(context.line_number().unwrap_or(0), context.bytes());
        Ok(self.step(outcome) && !self.results.frozen)
    }

    fn binary_data(&mut self, _: &Searcher, _: u64) -> Result<bool, Self::Error> {
        self.binary = true;
        Ok(false)
    }
}

fn cached_relative(cache: &mut Option<String>, root: &Path, path: &Path) -> String {
    cache.get_or_insert_with(|| relative(root, path)).clone()
}

/// The prefix of `text` within `max` UTF-16 code units, on a char boundary.
fn js_prefix(text: &str, max: usize) -> (&str, usize) {
    let mut units = 0;
    let mut end = 0;
    for (index, ch) in text.char_indices() {
        let width = ch.len_utf16();
        if units + width > max {
            break;
        }
        units += width;
        end = index + ch.len_utf8();
    }
    (&text[..end], units)
}

/// The suffix of `text` within `max` UTF-16 code units, on a char boundary.
fn js_suffix(text: &str, max: usize) -> (&str, usize) {
    let mut units = 0;
    let mut start = text.len();
    for (index, ch) in text.char_indices().rev() {
        let width = ch.len_utf16();
        if units + width > max {
            break;
        }
        units += width;
        start = index;
    }
    (&text[start..], units)
}

fn truncate_context_line(text: String) -> String {
    if js_len(&text) <= GREP_MAX_CONTEXT_LINE_LENGTH {
        return text;
    }
    let (prefix, _) = js_prefix(&text, GREP_MAX_CONTEXT_LINE_LENGTH - 1);
    format!("{prefix}…")
}

fn truncate_multiline_content(text: &str) -> String {
    if text.char_indices().nth(GREP_MAX_MULTILINE_CHARS).is_none() {
        return text.to_owned();
    }
    let mut truncated: String = text.chars().take(GREP_MAX_MULTILINE_CHARS - 1).collect();
    truncated.push('…');
    truncated
}

fn truncate_match_line(text: String, match_start: usize, max: usize) -> String {
    let total = js_len(&text);
    if total <= max {
        return text;
    }
    let match_start = text.floor_char_boundary(match_start.min(text.len()));
    let before = &text[..match_start];
    let after = &text[match_start..];
    let match_units = js_len(before);
    let after_units = total - match_units;
    let (left, left_units) = js_suffix(before, max / 2);
    let mut left_cut = left.len() < before.len();
    let remaining = max
        .saturating_sub(left_units)
        .saturating_sub(usize::from(left_cut));
    let mut output = String::with_capacity(max * 4);
    if after_units <= remaining {
        let extra = remaining - after_units;
        let left = if extra > 0 && left_cut {
            let (expanded, _) = js_suffix(before, left_units + extra);
            left_cut = expanded.len() < before.len();
            expanded
        } else {
            left
        };
        if left_cut {
            output.push('…');
        }
        output.push_str(left);
        output.push_str(after);
        return clip_js_len(output, max);
    }
    let right_units = remaining.saturating_sub(1);
    let (right, _) = js_prefix(after, right_units);
    if left_cut {
        output.push('…');
    }
    output.push_str(left);
    output.push_str(right);
    output.push('…');
    clip_js_len(output, max)
}

/// Keeps the output within `max` UTF-16 code units when a tiny budget cannot fit both ellipses.
fn clip_js_len(output: String, max: usize) -> String {
    if js_len(&output) <= max {
        return output;
    }
    let (prefix, _) = js_prefix(&output, max);
    prefix.to_owned()
}

fn clip_grep_output(text: &str) -> String {
    let mut units = 0;
    let mut end = 0;
    for (index, ch) in text.char_indices() {
        let width = ch.len_utf16();
        let next_end = index + ch.len_utf8();
        if units + width > GREP_INLINE_MAX_CHARS || next_end > GREP_INLINE_MAX_CHARS {
            break;
        }
        units += width;
        end = next_end;
    }
    format!(
        "{}\n\n[Output truncated at {GREP_INLINE_MAX_CHARS} chars; narrow path or pattern to see more.]",
        &text[..end]
    )
}

fn grep_head_lines(text: &str, max: usize) -> &str {
    if text.len() <= max {
        return text;
    }
    let mut end = max;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    match text[..end].rfind('\n') {
        Some(index) => &text[..=index],
        None => &text[..end],
    }
}

fn grep_tail_lines(text: &str, max: usize) -> &str {
    if text.len() <= max {
        return text;
    }
    let mut start = text.len() - max;
    while !text.is_char_boundary(start) {
        start += 1;
    }
    match text[start..].find('\n') {
        Some(index) => &text[start + index + 1..],
        None => &text[start..],
    }
}

fn grep_preview(content: &str, output_path: &str) -> String {
    let head = grep_head_lines(content, GREP_PREVIEW_HEAD_BYTES).trim_end_matches('\n');
    let marker = |omitted: usize| {
        format!("... ({omitted} bytes omitted; full output saved to {output_path}) ...")
    };
    let reserve = marker(content.len()).len() + 2;
    let tail_budget = GREP_OFFLOAD_PREVIEW_MAX_BYTES.saturating_sub(head.len() + reserve);
    let tail = grep_tail_lines(content, tail_budget);
    let tail = tail.strip_prefix('\n').unwrap_or(tail);
    let omitted = content.len().saturating_sub(head.len() + tail.len());
    let mut preview = String::new();
    if !head.is_empty() {
        preview.push_str(head);
        preview.push('\n');
    }
    preview.push_str(&marker(omitted));
    if !tail.is_empty() {
        preview.push('\n');
        preview.push_str(tail);
    }
    preview
}

fn format_content(matches: &[ContentMatch], line_numbers: bool, truncated: bool) -> String {
    let mut shown: Vec<&str> = Vec::new();
    let mut grouped: HashMap<&str, Vec<&ContentMatch>> = HashMap::new();
    for record in matches {
        grouped
            .entry(record.file.as_str())
            .or_insert_with(|| {
                shown.push(&record.file);
                Vec::new()
            })
            .push(record);
    }
    let heading = if truncated {
        format!(
            "Matched at least {} records in {} shown files. More matches may remain; narrow path or include and retry.",
            matches.len(),
            shown.len()
        )
    } else {
        format!(
            "Matched {} records in {} shown files. Not truncated.",
            matches.len(),
            shown.len()
        )
    };
    if matches.is_empty() {
        return heading;
    }
    let render = |number: u64, text: &str| {
        if line_numbers {
            format!("  {number}| {text}")
        } else {
            format!("  {text}")
        }
    };
    let mut lines = Vec::new();
    for file in shown {
        lines.push(file.to_owned());
        let mut last_rendered_line = 0u64;
        let mut last_entry_line = 0u64;
        let mut last_entry_is_context = false;
        let has_context = grouped[file].iter().any(|record| {
            record
                .context
                .as_ref()
                .is_some_and(|context| !context.before.is_empty() || !context.after.is_empty())
        });
        for record in &grouped[file] {
            let empty = MatchContext::default();
            let context = record.context.as_ref().unwrap_or(&empty);
            let before_start = record
                .before_start_line
                .unwrap_or(record.line - context.before.len() as u64);
            let emit_context = |line: u64,
                                text: &str,
                                lines: &mut Vec<String>,
                                last_rendered: &mut u64,
                                last_entry: &mut u64,
                                is_context: &mut bool| {
                if line <= *last_rendered {
                    return;
                }
                if has_context && *last_rendered > 0 && line > *last_rendered + 1 {
                    lines.push("--".to_owned());
                }
                lines.push(render(line, text));
                *last_rendered = line;
                *last_entry = line;
                *is_context = true;
            };
            for (index, text) in context.before.iter().enumerate() {
                emit_context(
                    before_start + index as u64,
                    text,
                    &mut lines,
                    &mut last_rendered_line,
                    &mut last_entry_line,
                    &mut last_entry_is_context,
                );
            }
            let match_end = record.end_line.unwrap_or(record.line);
            if record.line <= last_rendered_line {
                if record.line == last_entry_line
                    && last_entry_is_context
                    && let Some(last) = lines.last_mut()
                {
                    *last = render(record.line, &record.content);
                    last_entry_is_context = false;
                } else {
                    lines.push(render(record.line, &record.content));
                    last_entry_line = record.line;
                    last_entry_is_context = false;
                }
            } else {
                if has_context && last_rendered_line > 0 && record.line > last_rendered_line + 1 {
                    lines.push("--".to_owned());
                }
                lines.push(render(record.line, &record.content));
                last_entry_line = record.line;
                last_entry_is_context = false;
            }
            last_rendered_line = last_rendered_line.max(match_end);
            for (index, text) in context.after.iter().enumerate() {
                emit_context(
                    match_end + index as u64 + 1,
                    text,
                    &mut lines,
                    &mut last_rendered_line,
                    &mut last_entry_line,
                    &mut last_entry_is_context,
                );
            }
        }
    }
    format!("{heading}\n\n{}", lines.join("\n"))
}

fn format_files(files: &[FileCount], truncated: bool) -> String {
    let heading = if truncated {
        format!(
            "Matched at least {0} files in {0} shown files. More matches may remain; narrow path or include and retry.",
            files.len()
        )
    } else {
        format!(
            "Matched {0} files in {0} shown files. Not truncated.",
            files.len()
        )
    };
    if files.is_empty() {
        return heading;
    }
    let lines: Vec<String> = files
        .iter()
        .map(|file| {
            let plus = if file.capped { "+" } else { "" };
            format!("{}: {}{plus} matches", file.file, file.match_count)
        })
        .collect();
    format!("{heading}\n\n{}", lines.join("\n"))
}
