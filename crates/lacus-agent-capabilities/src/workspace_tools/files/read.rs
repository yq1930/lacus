//! `read` (TS `read.ts`), and its image results.

use super::super::file_reads::{
    FileReads, FileStat, ReadWindow, TextEncoding, TextFileBinding, clamped_limit,
};
use super::codec::{self, CodecError};
use super::office::{self, OFFICE_MAX_BYTES, Office, ZIP_MAGIC};
use super::{
    Cancelled, FileTools, NotRegular, blocking, cancelled, failed, field, hex, invalid_input,
    js_len, not_regular, object, open_regular, resolve_path, succeeded, write_output,
};
use crate::host::HostError;
use crate::images::{self, ImageKind, ImageRefusal, ImageSize, ScaledImage, Sniffed};
use base64::{Engine, engine::general_purpose::STANDARD};
use futures_util::StreamExt;
use lacus_agent_types::{
    ContentBlock, ImageSource, ImageSourceType, JsonObject, ToolContent, ToolResult,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    future::Future,
    io::{ErrorKind, Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    sync::{Arc, LazyLock, Mutex},
    task::{Context, Poll, Wake},
    time::{Duration, Instant, SystemTime},
};
use tokio_util::sync::CancellationToken;

/// Maximum lines per read request (policy limit).
const READ_LIMIT_MAX: u64 = 10_000;
/// Most files one `read` call takes in `paths`.
const READ_PATHS_MAX: usize = 20;
/// Maximum UTF-16 units in a single read result content.
const READ_RESULT_MAX_CHARS: usize = 256 * 1024;
/// Maximum UTF-16 units kept inline before the result is written to a file.
pub(super) const READ_INLINE_MAX_CHARS: usize = 30_000;
/// Maximum UTF-16 units of a multi-file read kept inline.
const READ_BATCH_INLINE_MAX_CHARS: usize = 40_000;
/// UTF-16 units of the head and tail returned after a result is written to a file.
const READ_OFFLOAD_HEAD_CHARS: usize = 1_500;
const READ_OFFLOAD_TAIL_CHARS: usize = 1_500;
const READ_OFFLOAD_LONG_LINE_CHARS: usize = 4_000;
/// Bytes inspected for binary detection.
const DETECT_BYTES: usize = 4096;
const CHUNK_BYTES: usize = 64 * 1024;
/// A larger PDF is refused before it is read into memory.
const PDF_MAX_BYTES: u64 = 256 * 1024 * 1024;
/// How long a read waits for a PDF's or an Office file's text.
pub(super) const PARSE_TIMEOUT: Duration = Duration::from_secs(60);
/// PDF objects nest as deep as the file says, and a parser recursing through
/// them must not overflow the stack of the process hosting every Session.
pub(super) const PARSE_STACK_BYTES: usize = 64 * 1024 * 1024;
/// How many document parsers may run at once, including abandoned ones.
pub(super) static PARSE_PERMITS: LazyLock<Arc<tokio::sync::Semaphore>> =
    LazyLock::new(|| Arc::new(tokio::sync::Semaphore::new(4)));

/// Known binary extensions, refused once the head shows the content is not an
/// image.
pub(super) const BINARY_EXTENSIONS: &[&str] = &[
    "zip", "jar", "war", "ear", "apk", "ipa", "whl", "vsix", "epub", "gz", "tar", "bz2", "xz",
    "7z", "rar", "exe", "dll", "so", "dylib", "bin", "wasm", "pdf", "doc", "docx", "xls", "xlsx",
    "ppt", "pptx", "class", "pyc", "pyo", "o", "obj", "a", "lib", "ttf", "otf", "woff", "woff2",
    "eot", "ico", "sqlite", "db",
];

pub(super) fn definition() -> Value {
    json!({
        "name": "read",
        "description": "Read a file from the filesystem. Text comes back with line numbers; use offset and limit for large files. Provide either path or paths (not both). A PNG, JPEG, WebP or GIF image comes back as an image block with one line giving its path and pixel size. A PDF comes back as its extracted text, with a line marking each page; offset and limit count those lines. To read several files, pass them all in paths in one call instead of reading them one by one.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "path": { "type": "string", "description": "File path to read." },
                "paths": {
                    "type": "array",
                    "items": { "type": "string" },
                    "maxItems": READ_PATHS_MAX,
                    "description": "Several file paths to read in one call, instead of path. Each file comes back under a `==> path <==` line; offset, limit and encoding apply to each.",
                },
                "offset": { "type": "number", "description": "Starting line number (1-indexed). Default: 1." },
                "limit": { "type": "number", "description": "Maximum number of lines to return. Default: 2000." },
                "encoding": { "type": "string" },
                "force": { "type": "boolean", "description": "Set true to return full content even if this exact unchanged range is already in context." },
            },
        },
        "source": "builtin",
        "risk": "read_filesystem",
    })
}

struct Input {
    path: String,
    offset: u64,
    limit: u64,
    encoding: Option<String>,
    force: bool,
    /// Whether the caller gave `offset` or `limit`, which images ignore.
    window_given: bool,
}

fn parse(input: &JsonObject) -> Result<Input, ToolResult> {
    let Some(Value::String(path)) = field(input, "path").filter(|path| path.as_str() != Some(""))
    else {
        return Err(invalid_input("read requires a non-empty string path."));
    };
    let offset = match field(input, "offset") {
        None => 1,
        Some(value) => positive_integer(value)
            .ok_or_else(|| invalid_input("read offset must be a positive integer (>= 1)."))?,
    };
    let limit = match field(input, "limit") {
        None => 2000,
        Some(value) => positive_integer(value)
            .ok_or_else(|| invalid_input("read limit must be a positive integer (>= 1)."))?,
    };
    if limit > READ_LIMIT_MAX {
        return Err(invalid_input(format!(
            "read limit must not exceed {READ_LIMIT_MAX}."
        )));
    }
    let encoding = match field(input, "encoding") {
        None => None,
        Some(Value::String(name)) if !name.trim().is_empty() => Some(name.clone()),
        Some(_) => {
            return Err(invalid_input(
                "read encoding must be a non-empty string when provided.",
            ));
        }
    };
    let force = match field(input, "force") {
        None => false,
        Some(Value::Bool(force)) => *force,
        Some(_) => return Err(invalid_input("read force must be a boolean.")),
    };
    Ok(Input {
        path: path.clone(),
        offset,
        limit,
        encoding,
        force,
        window_given: field(input, "offset").is_some() || field(input, "limit").is_some(),
    })
}

/// TS `Number(value)` followed by an integer >= 1 check; numeric strings count.
fn positive_integer(value: &Value) -> Option<u64> {
    let number = match value {
        Value::Number(number) => number.as_f64()?,
        Value::String(text) => text.trim().parse::<f64>().ok()?,
        _ => return None,
    };
    (number.fract() == 0.0 && number >= 1.0 && number <= u64::MAX as f64).then_some(number as u64)
}

/// The files a `paths` call reads, each parsed as if it were a `path` call.
fn parse_paths(input: &JsonObject, paths: &Value) -> Result<Vec<Input>, ToolResult> {
    let Value::Array(paths) = paths else {
        return Err(invalid_input("read paths must be an array of file paths."));
    };
    if field(input, "path").is_some() {
        return Err(invalid_input("read takes either path or paths, not both."));
    }
    if paths.is_empty() || paths.len() > READ_PATHS_MAX {
        return Err(invalid_input(format!(
            "read paths must list 1 to {READ_PATHS_MAX} files."
        )));
    }
    paths
        .iter()
        .map(|path| {
            let mut single = input.clone();
            single.remove("paths");
            single.insert("path".into(), path.clone());
            parse(&single)
        })
        .collect()
}

type ResolvedRead = (PathBuf, Option<FileStat>);
type PreparedRead = (Input, Option<ResolvedRead>, Option<(usize, String)>);

pub(super) async fn run(
    tools: &FileTools,
    call_id: &str,
    input: &JsonObject,
    reads: &FileReads,
    cancel: CancellationToken,
) -> Result<ToolResult, HostError> {
    reads.hydrate(&tools.cwd, &tools.home).await?;
    let Some(paths) = field(input, "paths") else {
        return match parse(input) {
            Ok(input) => {
                let (result, pending) =
                    run_one(tools, call_id, call_id, input, reads, cancel, None).await?;
                if let Some((path, revision, window)) = pending {
                    reads.record_window(&path, &revision, window);
                }
                Ok(result)
            }
            Err(result) => Ok(result),
        };
    };
    let inputs = match parse_paths(input, paths) {
        Ok(inputs) => inputs,
        Err(result) => return Ok(result),
    };
    let (cwd, home) = (tools.cwd.clone(), tools.home.clone());
    let (inputs, resolved_paths, stats, regular_files) = blocking(move || {
        let resolved = inputs
            .iter()
            .map(|input| resolve_path(&cwd, &home, &input.path))
            .collect::<Vec<_>>();
        let mut regular = Vec::with_capacity(resolved.len());
        let mut stats = Vec::with_capacity(resolved.len());
        for path in &resolved {
            let metadata = path
                .as_ref()
                .ok()
                .and_then(|path| std::fs::metadata(path).ok());
            regular.push(metadata.as_ref().is_some_and(|metadata| metadata.is_file()));
            stats.push(metadata.as_ref().and_then(FileStat::from_metadata));
        }
        (inputs, resolved, stats, regular)
    })
    .await?;
    let mut duplicates: Vec<Option<(usize, String)>> = vec![None; inputs.len()];
    for index in 0..inputs.len() {
        if !regular_files[index] {
            continue;
        }
        let Ok(path) = &resolved_paths[index] else {
            continue;
        };
        let input = &inputs[index];
        if let Some(earlier) = (0..index).find(|&earlier| {
            if duplicates[earlier].is_some() || !regular_files[earlier] {
                return false;
            }
            let Ok(earlier_path) = &resolved_paths[earlier] else {
                return false;
            };
            let other = &inputs[earlier];
            earlier_path == path
                && other.offset == input.offset
                && other.limit == input.limit
                && other.encoding == input.encoding
                && other.force == input.force
        }) {
            duplicates[index] = Some((earlier, inputs[earlier].path.clone()));
        }
    }
    let prepared: Vec<PreparedRead> = inputs
        .into_iter()
        .zip(resolved_paths)
        .zip(stats)
        .zip(duplicates)
        .map(|(((input, resolved), stat), duplicate)| {
            (input, resolved.ok().map(|path| (path, stat)), duplicate)
        })
        .collect();
    let mut jobs = Vec::new();
    let mut deferred = Vec::new();
    let mut total = 0usize;
    for (index, (input, resolved, duplicate)) in prepared.into_iter().enumerate() {
        total += 1;
        match duplicate {
            Some((earlier, first_path)) => {
                deferred.push((index, earlier, first_path, input, resolved));
            }
            None => jobs.push((index, input, resolved)),
        }
    }
    type PendingRead = (PathBuf, [u8; 32], ReadWindow);
    let mut settled: Vec<Option<(String, ToolResult, Option<PendingRead>)>> =
        (0..total).map(|_| None).collect();
    let results = futures_util::stream::iter(jobs.into_iter().map(|(index, input, resolved)| {
        let part = format!("{call_id}-{}", index + 1);
        let cancel = cancel.clone();
        async move {
            let path = input.path.clone();
            let (result, pending) =
                run_one(tools, &part, call_id, input, reads, cancel, resolved).await?;
            Ok::<_, HostError>((index, path, result, pending))
        }
    }))
    .buffered(8)
    .collect::<Vec<_>>()
    .await;
    for result in results {
        let (index, path, result, pending) = result?;
        settled[index] = Some((path, result, pending));
    }
    for (index, earlier, first_path, input, resolved) in deferred {
        let first_failed = settled[earlier]
            .as_ref()
            .is_some_and(|(_, result, _)| result.is_error == Some(true));
        let path = input.path.clone();
        let outcome = if first_failed {
            let part = format!("{call_id}-{}", index + 1);
            let (result, pending) = run_one(
                tools,
                &part,
                call_id,
                input,
                reads,
                cancel.clone(),
                resolved,
            )
            .await?;
            (path, result, pending)
        } else {
            (path, duplicate_result(&first_path), None)
        };
        settled[index] = Some(outcome);
    }
    let mut blocks = Vec::new();
    let mut files = Vec::new();
    let mut per_file_text: Vec<(Option<String>, Option<(PathBuf, [u8; 32], ReadWindow)>)> =
        Vec::new();
    let mut pending_windows: Vec<(PathBuf, [u8; 32], ReadWindow)> = Vec::new();
    let mut failed = 0;
    for result in settled {
        let (path, result, pending) = result.expect("every read entry has an outcome");
        let error = result.is_error == Some(true);
        failed += usize::from(error);
        let mut file = result.structured_content.unwrap_or_default();
        file.insert("path".into(), Value::String(path.clone()));
        file.insert("isError".into(), Value::Bool(error));
        files.push(Value::Object(file));
        let header = format!("==> {path} <==\n");
        match result.content {
            ToolContent::Text(text) => {
                per_file_text.push((Some(text.clone()), pending.clone()));
                blocks.push(ContentBlock::Text {
                    text: header + &text,
                });
            }
            ToolContent::Blocks(parts) => {
                per_file_text.push((None, pending.clone()));
                blocks.push(ContentBlock::Text { text: header });
                blocks.extend(parts);
            }
        }
        if let Some(window) = pending {
            pending_windows.push(window);
        }
    }
    let all_text = blocks
        .iter()
        .all(|block| matches!(block, ContentBlock::Text { .. }));
    let text = all_text.then(|| {
        blocks
            .iter()
            .filter_map(|block| match block {
                ContentBlock::Text { text } => Some(text.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n\n")
    });
    let total_chars = text.as_ref().map_or_else(
        || {
            blocks
                .iter()
                .map(|block| match block {
                    ContentBlock::Text { text } => js_len(text),
                    ContentBlock::Image { .. } => 0,
                })
                .sum()
        },
        |text| js_len(text),
    );
    let all_failed = failed == files.len();
    let mut output_path = None;
    let content = if total_chars > READ_BATCH_INLINE_MAX_CHARS {
        let full = text.unwrap_or_else(|| blocks_text(&blocks));
        let path = write_offload(tools, call_id, &full).await?;
        let path = path.to_string_lossy().into_owned();
        let (mut summary, inlined_indices) =
            batch_offload_summary(&files, &per_file_text, &full, total_chars, &path);
        for idx in inlined_indices {
            if let Some(Value::Object(obj)) = files.get_mut(idx) {
                obj.insert("inlined".into(), Value::Bool(true));
            }
            if let Some((_, Some((p, rev, win)))) = per_file_text.get(idx) {
                reads.record_window(p, rev, win.clone());
            }
        }
        let images: Vec<ContentBlock> = blocks
            .into_iter()
            .filter(|block| matches!(block, ContentBlock::Image { .. }))
            .collect();
        output_path = Some(path);
        if images.is_empty() {
            ToolContent::Text(summary)
        } else {
            summary.push_str("\n\nImage files remain attached inline.");
            let mut parts = vec![ContentBlock::Text { text: summary }];
            parts.extend(images);
            ToolContent::Blocks(parts)
        }
    } else if let Some(text) = text {
        ToolContent::Text(text)
    } else {
        ToolContent::Blocks(blocks)
    };
    if total_chars <= READ_BATCH_INLINE_MAX_CHARS {
        for (path, revision, window) in pending_windows {
            reads.record_window(&path, &revision, window);
        }
    }
    let mut structured = object(json!({ "files": files }));
    if let Some(path) = output_path {
        structured.insert("offloaded".into(), Value::Bool(true));
        structured.insert("outputPath".into(), Value::String(path));
    }
    Ok(ToolResult {
        content,
        structured_content: Some(structured),
        is_error: all_failed.then_some(true),
        ..ToolResult::text(String::new())
    })
}

fn duplicate_result(first: &str) -> ToolResult {
    succeeded(
        format!("[Duplicate of earlier entry in this read call: {first}]"),
        json!({ "duplicateOf": first }),
    )
}

fn blocks_text(blocks: &[ContentBlock]) -> String {
    blocks
        .iter()
        .map(|block| match block {
            ContentBlock::Text { text } => text.clone(),
            ContentBlock::Image { .. } => "[image]".to_owned(),
        })
        .collect::<Vec<_>>()
        .join("\n\n")
}

fn batch_offload_summary(
    files: &[Value],
    per_file_text: &[(Option<String>, Option<(PathBuf, [u8; 32], ReadWindow)>)],
    full: &str,
    total_chars: usize,
    output_path: &str,
) -> (String, Vec<usize>) {
    const BATCH_INLINE_BUDGET_CHARS: usize = 30_000;
    const LARGE_FILE_PREVIEW_LINES: usize = 20;
    let mut summary = format!(
        "Read output too large ({} bytes, {total_chars} chars across {} files). Full output: {output_path}\n\nFiles:",
        full.len(),
        files.len()
    );
    for file in files {
        let path = file.get("path").and_then(Value::as_str).unwrap_or_default();
        let mut details = Vec::new();
        if let Some(lines) = file.get("lines").and_then(Value::as_u64) {
            details.push(format!("{lines} lines"));
        }
        if let Some(size) = file.get("size").and_then(Value::as_u64) {
            details.push(format!("{size} bytes"));
        }
        if file.get("isError") == Some(&Value::Bool(true)) {
            details.push("error".into());
        }
        if details.is_empty() {
            summary.push_str(&format!("\n- {path}"));
        } else {
            summary.push_str(&format!("\n- {path}: {}", details.join(", ")));
        }
    }
    // Inline smaller files directly within budget and provide outlines + head
    // previews for oversized files so batch reads never collapse into a barren list.
    let mut remaining = BATCH_INLINE_BUDGET_CHARS;
    let mut inlined = Vec::new();
    let mut sections = Vec::new();
    for (idx, file) in files.iter().enumerate() {
        let path = file.get("path").and_then(Value::as_str).unwrap_or_default();
        let Some((Some(body), _)) = per_file_text.get(idx) else {
            continue;
        };
        let len = js_len(body);
        let path_units = js_len(path);
        if len <= remaining && len <= 12_000 {
            sections.push(format!("==> {path} (inlined) <==\n{body}"));
            remaining = remaining.saturating_sub(len + path_units + 24);
            inlined.push(idx);
        } else if remaining >= 600 {
            let mut excerpt = String::new();
            if let Some(outline) = compact_source_outline(body) {
                excerpt.push_str("Outline:\n");
                excerpt.push_str(&outline);
                excerpt.push_str("\n\n");
            }
            let head: String = body
                .lines()
                .take(LARGE_FILE_PREVIEW_LINES)
                .collect::<Vec<_>>()
                .join("\n");
            if !head.is_empty() {
                excerpt.push_str(&head);
            }
            let clipped = js_prefix(&excerpt, remaining.min(2_800));
            if !clipped.is_empty() {
                sections.push(format!(
                    "==> {path} (excerpt; read with offset/limit for full content) <==\n{clipped}"
                ));
                remaining = remaining.saturating_sub(js_len(clipped) + path_units + 64);
            }
        }
    }
    if !sections.is_empty() {
        summary.push_str("\n\n");
        summary.push_str(&sections.join("\n\n"));
    }
    (summary, inlined)
}

async fn write_offload(tools: &FileTools, call_id: &str, text: &str) -> Result<PathBuf, HostError> {
    let dir = tools.output_dir.clone();
    let call_id = call_id.to_owned();
    let text = text.to_owned();
    blocking(move || write_output(&dir, "read", &call_id, &text))
        .await?
        .map_err(|error| HostError::failed(format!("Failed to write read output: {error}")))
}

async fn run_one(
    tools: &FileTools,
    call_id: &str,
    source_call: &str,
    input: Input,
    reads: &FileReads,
    cancel: CancellationToken,
    resolved: Option<ResolvedRead>,
) -> Result<(ToolResult, Option<(PathBuf, [u8; 32], ReadWindow)>), HostError> {
    let established = reads.established();
    let requested_path = input.path.clone();
    let (offset, limit, force) = (input.offset, input.limit, input.force);
    let (path, stat) = if let Some((path, stat)) = resolved {
        (path, if force { None } else { stat })
    } else {
        let (cwd, home) = (tools.cwd.clone(), tools.home.clone());
        let input_path = input.path.clone();
        match blocking(move || {
            let path = resolve_path(&cwd, &home, &input_path).map_err(invalid_input)?;
            let stat = if force {
                None
            } else {
                std::fs::metadata(&path)
                    .ok()
                    .and_then(|metadata| FileStat::from_metadata(&metadata))
            };
            Ok::<_, ToolResult>((path, stat))
        })
        .await?
        {
            Ok(resolved) => resolved,
            Err(result) => return Ok((offload(tools, call_id, result, true).await?, None)),
        }
    };
    let require_exact_lines = input.window_given;
    let allow_fold = !force && !(require_exact_lines && limit == 1);
    if !force
        && let Some(stat) = stat
        && let Some((binding, total_lines)) = reads
            .fast_covered_hit(
                &path,
                &stat,
                input.encoding.as_deref(),
                offset,
                limit,
                require_exact_lines,
            )
            .await?
    {
        let lines = total_lines;
        let stub = if lines == 0 {
            format!(
                "[Unchanged since previous read in this context: {requested_path} (empty file, 0 lines total). Pass force: true to re-read full content.]"
            )
        } else {
            let end = offset.saturating_add(limit - 1).min(lines);
            format!(
                "[Unchanged since previous read in this context: {requested_path} (lines {offset}-{end}, {lines} lines total). Pass force: true to re-read full content.]"
            )
        };
        let structured = json!({
            "path": requested_path,
            "size": stat.len,
            "revision": hex(&binding.raw_revision),
            "encoding": codec::encoding_json(&binding.encoding),
            "encodingSource": codec::source_str(binding.encoding_source),
            "bom": codec::bom_str(binding.bom),
            "eol": codec::eol_str(binding.eol),
            "kind": "text",
            "lines": total_lines,
            "offset": offset,
            "shownLines": if lines == 0 {
                0
            } else {
                let end = offset
                    .saturating_add(limit.saturating_sub(1))
                    .min(lines);
                end.saturating_sub(offset).saturating_add(1)
            },
            "unchanged": true,
        });
        return Ok((succeeded(stub, structured), None));
    }
    let outcome = blocking(move || read_text(&input, path, &cancel))
        .await?
        .map_err(|Cancelled| cancelled())?;
    let (result, binding) = outcome;
    let Some(ReadOutcome {
        path,
        binding,
        shown_lines,
        total_lines,
        stat,
    }) = binding
    else {
        return Ok((offload(tools, call_id, result, allow_fold).await?, None));
    };
    let revision = binding.raw_revision;
    let encoding = binding.encoding.clone();
    if !force && result.is_error != Some(true) {
        let lines = total_lines;
        let limit = clamped_limit(offset, limit, lines);
        if reads
            .covered(
                &path,
                &binding.raw_revision,
                &binding.encoding,
                offset,
                limit,
                lines,
                require_exact_lines,
            )
            .await?
        {
            let stub = if lines == 0 {
                format!(
                    "[Unchanged since previous read in this context: {requested_path} (empty file, 0 lines total). Pass force: true to re-read full content.]"
                )
            } else {
                let end = offset.saturating_add(limit - 1).min(lines);
                format!(
                    "[Unchanged since previous read in this context: {requested_path} (lines {offset}-{end}, {lines} lines total). Pass force: true to re-read full content.]"
                )
            };
            if let Some(stat) = stat {
                reads.record_stat(&path, &revision, stat, total_lines);
            }
            let mut structured = result.structured_content.clone().unwrap_or_default();
            structured.insert("unchanged".into(), Value::Bool(true));
            return Ok((
                ToolResult {
                    content: ToolContent::Text(stub),
                    structured_content: Some(structured),
                    ..result
                },
                None,
            ));
        }
    }
    let result = offload(tools, call_id, result, allow_fold).await?;
    let offloaded = result
        .structured_content
        .as_ref()
        .and_then(|structured| structured.get("offloaded"))
        .and_then(Value::as_bool)
        == Some(true);
    let folded_long_lines = result
        .structured_content
        .as_ref()
        .and_then(|structured| structured.get("longLinesFolded"))
        .and_then(Value::as_bool)
        == Some(true);
    let pending = (result.is_error != Some(true)
        && !offloaded
        && !folded_long_lines
        && (shown_lines > 0 || total_lines == 0))
        .then(|| {
            (
                path.clone(),
                revision,
                ReadWindow {
                    offset,
                    limit: shown_lines,
                    encoding,
                    established,
                    exact_line_numbers: true,
                    source_calls: vec![source_call.to_owned()],
                },
            )
        });
    reads.set(path.clone(), binding, established);
    if let Some(stat) = stat {
        reads.record_stat(&path, &revision, stat, total_lines);
    }
    Ok((result, pending))
}

/// TS `offloadReadResultIfNeeded`: a successful text result longer than
/// `READ_INLINE_MAX_CHARS` is written to the Session output directory and
/// replaced by its path and a preview. Rust has no blob store; the file sits
/// next to the exec output files and is named in `outputPath`.
async fn offload(
    tools: &FileTools,
    call_id: &str,
    result: ToolResult,
    allow_fold: bool,
) -> Result<ToolResult, HostError> {
    let ToolContent::Text(content) = &result.content else {
        return Ok(result);
    };
    if result.is_error == Some(true) {
        return Ok(result);
    }
    let too_long_lines = minified_or_very_long_lines(content);
    if js_len(content) <= READ_INLINE_MAX_CHARS && !too_long_lines {
        if allow_fold && let Some(folded) = fold_sparse_long_lines(content) {
            let mut structured = result.structured_content.clone().unwrap_or_default();
            structured.insert("longLinesFolded".into(), Value::Bool(true));
            return Ok(ToolResult {
                content: ToolContent::Text(folded),
                structured_content: Some(structured),
                ..result
            });
        }
        return Ok(result);
    }
    let path = write_offload(tools, call_id, content).await?;
    let output_path = path.to_string_lossy().into_owned();
    let preview = offload_preview(content, &output_path);
    let line_count = content.lines().count();
    let outline = if !too_long_lines || line_count >= 20 {
        compact_source_outline(content)
    } else {
        None
    };
    let mut structured = result.structured_content.clone().unwrap_or_default();
    structured.insert("offloaded".into(), Value::Bool(true));
    structured.insert("outputPath".into(), Value::String(output_path.clone()));
    let heading = if too_long_lines {
        "Read output contains minified or very long lines"
    } else {
        "Read output too large"
    };
    let outline_section = outline
        .map(|text| format!("\n\nOutline (jump directly with offset/limit):\n{text}"))
        .unwrap_or_default();
    Ok(ToolResult {
        content: ToolContent::Text(format!(
            "{heading} ({} bytes). Full output: {output_path}{outline_section}\n\nPreview:\n{preview}",
            content.len()
        )),
        structured_content: Some(structured),
        ..result
    })
}

/// Fast, dependency-free symbol outline for offloaded source files so the
/// model can jump directly to any function/type across the full file with
/// `offset`/`limit`.
fn compact_source_outline(content: &str) -> Option<String> {
    const MAX_OUTLINE_ITEMS: usize = 50;
    const MAX_TOP_LEVEL_RESERVED: usize = 30;
    const MAX_LINE_CHARS: usize = 100;

    let mut items: Vec<(bool, String)> = Vec::new();
    let mut md_headings: Vec<String> = Vec::new();
    let mut current_scope: Option<String> = None;

    for raw_line in content.split('\n') {
        let (line_no, code) = match raw_line.split_once('\t') {
            Some((num, rest)) if !num.is_empty() && num.bytes().all(|b| b.is_ascii_digit()) => {
                (num, rest)
            }
            _ => continue,
        };
        let trimmed = code.trim_start();
        let indent = code.len().saturating_sub(trimmed.len());
        if trimmed.is_empty() || trimmed.starts_with("//") {
            continue;
        }
        if indent == 0
            && (trimmed.starts_with("# ")
                || trimmed.starts_with("## ")
                || trimmed.starts_with("### "))
        {
            let clipped: String = trimmed.chars().take(MAX_LINE_CHARS).collect();
            md_headings.push(format!("L{line_no}: {clipped}"));
            continue;
        }
        if indent > 8 || trimmed.starts_with('#') {
            continue;
        }
        if !looks_like_symbol_declaration(trimmed) {
            continue;
        }
        let is_top_level = indent == 0;
        if is_top_level {
            current_scope = extract_scope_label(trimmed);
        }
        let summary = trimmed.split('{').next().unwrap_or(trimmed).trim_end();
        let clipped: String = summary.chars().take(MAX_LINE_CHARS).collect();
        let formatted = if !is_top_level {
            if let Some(scope) = current_scope.as_deref() {
                format!("L{line_no}:   [{scope}] {clipped}")
            } else {
                format!("L{line_no}:   {clipped}")
            }
        } else {
            format!("L{line_no}: {clipped}")
        };
        items.push((is_top_level, formatted));
    }

    if items.len() < 3 {
        if md_headings.len() >= 3 {
            let total = md_headings.len();
            let mut selected = select_evenly_spaced(md_headings, MAX_OUTLINE_ITEMS);
            if total > selected.len() {
                selected.push(format!(
                    "… ({} more headings across file; use offset/limit to read any section)",
                    total - selected.len()
                ));
            }
            return Some(selected.join("\n"));
        }
        return None;
    }

    let total = items.len();
    let mut selected = select_outline_items(items, MAX_OUTLINE_ITEMS, MAX_TOP_LEVEL_RESERVED);
    if total > selected.len() {
        selected.push(format!(
            "… ({} more declarations across file; use offset/limit to read any section)",
            total - selected.len()
        ));
    }
    Some(selected.join("\n"))
}

fn extract_scope_label(trimmed: &str) -> Option<String> {
    const CONTAINER_PREFIXES: &[&str] = &[
        "impl ",
        "impl<",
        "pub struct ",
        "pub(crate) struct ",
        "struct ",
        "pub enum ",
        "pub(crate) enum ",
        "enum ",
        "pub trait ",
        "pub(crate) trait ",
        "trait ",
        "pub mod ",
        "mod ",
        "export class ",
        "export default class ",
        "export abstract class ",
        "class ",
        "export interface ",
        "interface ",
    ];
    if !CONTAINER_PREFIXES
        .iter()
        .any(|prefix| trimmed.starts_with(prefix))
    {
        return None;
    }
    let header = trimmed
        .split('{')
        .next()
        .unwrap_or(trimmed)
        .split(" where ")
        .next()
        .unwrap_or(trimmed)
        .trim_end_matches(|c: char| c.is_whitespace() || c == ';');
    let label: String = header.chars().take(36).collect();
    (!label.is_empty()).then_some(label)
}

fn pick_evenly(indices: &[usize], quota: usize, chosen: &mut [bool]) -> usize {
    if quota == 0 || indices.is_empty() {
        return 0;
    }
    if indices.len() <= quota {
        for &idx in indices {
            chosen[idx] = true;
        }
        return indices.len();
    }
    if quota == 1 {
        chosen[indices[0]] = true;
        return 1;
    }
    let last = indices.len() - 1;
    let mut picked = 0;
    for slot in 0..quota {
        let pos = slot * last / (quota - 1);
        let idx = indices[pos];
        if !chosen[idx] {
            chosen[idx] = true;
            picked += 1;
        }
    }
    picked
}

fn select_evenly_spaced(items: Vec<String>, limit: usize) -> Vec<String> {
    if items.len() <= limit {
        return items;
    }
    let mut chosen = vec![false; items.len()];
    let all: Vec<usize> = (0..items.len()).collect();
    pick_evenly(&all, limit, &mut chosen);
    items
        .into_iter()
        .enumerate()
        .filter_map(|(idx, line)| chosen[idx].then_some(line))
        .collect()
}

fn select_outline_items(
    items: Vec<(bool, String)>,
    limit: usize,
    top_level_reserved: usize,
) -> Vec<String> {
    if items.len() <= limit {
        return items.into_iter().map(|(_, line)| line).collect();
    }
    let len = items.len();
    let mut chosen = vec![false; len];
    // Always anchor the very first and last declarations in the file.
    chosen[0] = true;
    chosen[len - 1] = true;
    let mut count = 2usize;

    let top_level: Vec<usize> = items
        .iter()
        .enumerate()
        .filter_map(|(idx, (is_top, _))| (*is_top && !chosen[idx]).then_some(idx))
        .collect();
    let top_quota = top_level_reserved.min(limit.saturating_sub(count));
    count += pick_evenly(&top_level, top_quota, &mut chosen);

    let remaining_slots = limit.saturating_sub(count);
    if remaining_slots > 0 {
        let rest: Vec<usize> = (0..len).filter(|&idx| !chosen[idx]).collect();
        pick_evenly(&rest, remaining_slots, &mut chosen);
    }

    items
        .into_iter()
        .enumerate()
        .filter_map(|(idx, (_, line))| chosen[idx].then_some(line))
        .collect()
}

fn looks_like_symbol_declaration(trimmed: &str) -> bool {
    const PREFIXES: &[&str] = &[
        "pub fn ",
        "pub async fn ",
        "pub(crate) fn ",
        "pub(crate) async fn ",
        "pub(super) fn ",
        "pub(super) async fn ",
        "pub(in ",
        "async fn ",
        "fn ",
        "pub struct ",
        "pub(crate) struct ",
        "struct ",
        "pub enum ",
        "pub(crate) enum ",
        "enum ",
        "pub trait ",
        "pub(crate) trait ",
        "trait ",
        "pub type ",
        "pub(crate) type ",
        "pub const ",
        "pub static ",
        "pub mod ",
        "mod ",
        "macro_rules! ",
        "impl ",
        "impl<",
        "export function ",
        "export async function ",
        "export default function ",
        "export default class ",
        "export default ",
        "export abstract class ",
        "export class ",
        "export interface ",
        "export type ",
        "export enum ",
        "export const ",
        "export let ",
        "function ",
        "async function ",
        "abstract class ",
        "class ",
        "interface ",
        "public ",
        "private ",
        "protected ",
        "static ",
        "override ",
        "def ",
        "async def ",
        "func ",
        "type ",
        "package ",
        "<script",
        "<template",
        "<style",
    ];
    if PREFIXES.iter().any(|prefix| trimmed.starts_with(prefix)) {
        return true;
    }
    // Match top-level / component TS/JS arrow functions (`const foo = (` / `const foo = async (`).
    (trimmed.starts_with("const ") || trimmed.starts_with("let "))
        && (trimmed.contains(" = (") || trimmed.contains(" = async (") || trimmed.contains(" => {"))
}

/// True when a file is genuinely minified (many long lines or very high
/// average line length). Files with just 1–3 isolated long lines (e.g. an
/// inline SVG or snapshot string) stay inline with per-line middle folding.
fn minified_or_very_long_lines(content: &str) -> bool {
    const MINIFIED_OFFLOAD_MIN_CHARS: usize = 8_000;
    const MINIFIED_LINE_CHARS: usize = 4_000;
    const MINIFIED_AVG_LINE_CHARS: usize = 2_000;
    let total = js_len(content);
    if total <= MINIFIED_OFFLOAD_MIN_CHARS {
        return false;
    }
    let mut lines = 0usize;
    let mut long_lines = 0usize;
    for line in content.split('\n') {
        lines += 1;
        if js_len(line) > MINIFIED_LINE_CHARS {
            long_lines += 1;
        }
    }
    let average = total / lines.max(1);
    long_lines > 3 || average > MINIFIED_AVG_LINE_CHARS
}

/// Folds 1–3 isolated ultra-long lines (> 4,000 UTF-16 units) inside an
/// otherwise normal inline source file so the surrounding code stays readable.
fn fold_sparse_long_lines(content: &str) -> Option<String> {
    const FOLD_THRESHOLD: usize = 4_000;
    const HEAD_CHARS: usize = 1_200;
    const TAIL_CHARS: usize = 400;
    let has_long = content.split('\n').any(|line| js_len(line) > FOLD_THRESHOLD);
    if !has_long {
        return None;
    }
    let mut out = String::with_capacity(content.len().min(READ_INLINE_MAX_CHARS));
    for (idx, line) in content.split('\n').enumerate() {
        if idx > 0 {
            out.push('\n');
        }
        let line_units = js_len(line);
        if line_units <= FOLD_THRESHOLD {
            out.push_str(line);
        } else {
            let head: String = line.chars().take(HEAD_CHARS).collect();
            let tail_chars: Vec<char> = line.chars().rev().take(TAIL_CHARS).collect();
            let tail: String = tail_chars.into_iter().rev().collect();
            out.push_str(&format!(
                "{head} ... [line folded: {line_units} chars total; do not copy ellipsis into edit oldText; pass force: true or offset/limit: 1 to read the full line] ... {tail}"
            ));
        }
    }
    Some(out)
}

fn offload_preview(content: &str, output_path: &str) -> String {
    let head = head_lines_chars(content, READ_OFFLOAD_HEAD_CHARS).trim_end_matches('\n');
    let tail = tail_lines_chars(content, READ_OFFLOAD_TAIL_CHARS);
    let tail = tail.strip_prefix('\n').unwrap_or(tail);
    let omitted = js_len(content).saturating_sub(js_len(head) + js_len(tail));
    let mut preview = String::new();
    if !head.is_empty() {
        preview.push_str(head);
        preview.push('\n');
    }
    preview.push_str(&format!(
        "... ({omitted} chars omitted; full output saved to {output_path}) ..."
    ));
    if let Some(hint) = longest_line_hint(content) {
        preview.push('\n');
        preview.push_str(&hint);
    }
    if !tail.is_empty() {
        preview.push('\n');
        preview.push_str(tail);
    }
    preview
}

fn longest_line_hint(content: &str) -> Option<String> {
    let mut longest: Option<(u64, usize)> = None;
    for (index, line) in content.split('\n').enumerate() {
        let (line_no, text) = line
            .split_once('\t')
            .and_then(|(prefix, text)| prefix.parse::<u64>().ok().map(|number| (number, text)))
            .unwrap_or((index as u64 + 1, line));
        let chars = js_len(text);
        if chars > READ_OFFLOAD_LONG_LINE_CHARS
            && longest.is_none_or(|(_, longest)| chars > longest)
        {
            longest = Some((line_no, chars));
        }
    }
    longest.map(|(line, chars)| format!("Longest line: line {line} ({chars} chars)."))
}

/// The head of `text` within `max` UTF-16 units, keeping whole lines when one
/// fits; a single oversized line is cut on a character boundary.
fn head_lines_chars(text: &str, max: usize) -> &str {
    if js_len(text) <= max {
        return text;
    }
    let mut units = 0;
    let mut end = 0;
    let mut newline = None;
    for (index, ch) in text.char_indices() {
        let width = ch.len_utf16();
        if units + width > max {
            break;
        }
        units += width;
        end = index + ch.len_utf8();
        if ch == '\n' {
            newline = Some(end);
        }
    }
    newline.map_or(&text[..end], |newline| &text[..newline])
}

/// The tail of `text` within `max` UTF-16 units, keeping whole lines when one
/// fits; a single oversized line is cut on a character boundary.
fn tail_lines_chars(text: &str, max: usize) -> &str {
    if js_len(text) <= max {
        return text;
    }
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
    match text[start..].find('\n') {
        Some(index) => &text[start + index + 1..],
        None => &text[start..],
    }
}

/// The longest prefix of at most `units` UTF-16 units (JS `slice(0, n)`
/// without splitting a surrogate pair).
fn js_prefix(text: &str, units: usize) -> &str {
    let mut used = 0;
    for (index, ch) in text.char_indices() {
        used += ch.len_utf16();
        if used > units {
            return &text[..index];
        }
    }
    text
}

struct ReadOutcome {
    path: PathBuf,
    binding: TextFileBinding,
    shown_lines: u64,
    total_lines: u64,
    stat: Option<FileStat>,
}

type Outcome = (ToolResult, Option<ReadOutcome>);

fn read_text(
    input: &Input,
    path: PathBuf,
    cancel: &CancellationToken,
) -> Result<Outcome, Cancelled> {
    let done = |result| Ok((result, None));
    let display = &input.path;
    let metadata = match std::fs::metadata(&path) {
        Ok(metadata) => metadata,
        Err(error) => return done(stat_failure(&error, &path, display)),
    };
    Cancelled::check(cancel)?;
    if metadata.is_dir() {
        return done(failed(
            format!("Cannot read directory: {display}"),
            json!({ "code": "is_directory" }),
        ));
    }
    let mut file = match open_regular(&path) {
        Ok(Ok(file)) => file,
        Ok(Err(NotRegular)) => return done(not_regular(display)),
        Err(error) => return done(open_failure(&error, display)),
    };
    let mut head = Vec::with_capacity(DETECT_BYTES);
    if let Err(error) = (&mut file).take(DETECT_BYTES as u64).read_to_end(&mut head) {
        return done(open_failure(&error, display));
    }
    Cancelled::check(cancel)?;
    if let Some(sniffed) = images::sniff(&head) {
        return match sniffed {
            Sniffed::Image(_) => Ok((
                read_image(&mut file, display, metadata.len(), input, cancel)?,
                None,
            )),
            Sniffed::Unsupported(name) => done(unsupported_image(display, name)),
        };
    }
    if head.starts_with(PDF_MAGIC) {
        return done(read_pdf(
            &mut file,
            &path,
            display,
            &metadata,
            input,
            cancel,
        )?);
    }
    // The extension is a hint against content that is not an image: an image
    // is recognized from its bytes whatever the file is called.
    let extension = path
        .extension()
        .map(|extension| extension.to_string_lossy().to_lowercase());
    if let Some(office) = extension.as_deref().and_then(Office::from_extension) {
        if head.starts_with(ZIP_MAGIC) {
            return done(read_office(
                &mut file,
                &path,
                office,
                display,
                &metadata,
                input,
                cancel,
                None,
            )?);
        }
        if head.starts_with(OLE_MAGIC) {
            return done(failed(
                format!(
                    "{display} is protected by a password or saved in an older binary format, which read cannot open. Save it as an unprotected .{} file and read it again.",
                    office.kind()
                ),
                json!({ "code": "office_unsupported" }),
            ));
        }
    } else if head.starts_with(ZIP_MAGIC)
        && metadata.len() <= OFFICE_MAX_BYTES
        && !extension
            .as_deref()
            .is_some_and(|ext| BINARY_EXTENSIONS.contains(&ext))
    {
        let _ = file.seek(SeekFrom::Start(0));
        if let Some(office) =
            office::office_extension_from_reader(&mut file).and_then(Office::from_extension)
        {
            let _ = file.seek(SeekFrom::Start(0));
            if let Ok(bytes) = read_all(&mut file, OFFICE_MAX_BYTES, display, cancel)? {
                return done(read_office(
                    &mut file,
                    &path,
                    office,
                    display,
                    &metadata,
                    input,
                    cancel,
                    Some(bytes),
                )?);
            }
        }
        let _ = file.seek(SeekFrom::Start(0));
    }
    if extension.is_some_and(|extension| BINARY_EXTENSIONS.contains(&extension.as_str())) {
        return done(binary(display));
    }
    let resolved = match codec::resolve_encoding(&head, input.encoding.as_deref()) {
        Ok(resolved) => resolved,
        Err(error) => return done(error.into_result()),
    };
    if !matches!(
        resolved.encoding,
        TextEncoding::Utf16Le | TextEncoding::Utf16Be
    ) && head.contains(&0)
    {
        return done(binary(display));
    }
    let opened = match file.metadata() {
        Ok(opened) => opened,
        Err(error) => return done(open_failure(&error, display)),
    };
    let size = opened.len();
    let content_bytes = size.saturating_sub(codec::bom_bytes(resolved.bom).len() as u64);
    if content_bytes > 0 && input.offset > content_bytes {
        return done(offset_out_of_range(input.offset, None));
    }
    let text = match stream_text(&mut file, &path, &resolved, input, cancel)? {
        Ok(text) => text,
        Err(result) => return done(result),
    };
    Cancelled::check(cancel)?;
    let binding = TextFileBinding {
        raw_revision: text.revision,
        encoding: resolved.encoding,
        encoding_source: resolved.source,
        bom: resolved.bom,
        eol: text.eol,
    };
    let total_lines = text.total_lines;
    let stat = FileStat::from_metadata(&opened);
    let mut structured = json!({
        "path": display,
        "size": size,
        "revision": hex(&binding.raw_revision),
        "encoding": codec::encoding_json(&binding.encoding),
        "encodingSource": codec::source_str(binding.encoding_source),
        "bom": codec::bom_str(binding.bom),
        "eol": codec::eol_str(binding.eol),
        "offset": input.offset,
    });
    if !text.has_content {
        structured["lines"] = json!(0);
        structured["shownLines"] = json!(0);
        return Ok((
            succeeded("", structured),
            Some(ReadOutcome {
                path,
                binding,
                shown_lines: 0,
                total_lines: 0,
                stat,
            }),
        ));
    }
    if input.offset > total_lines {
        return done(offset_out_of_range(input.offset, Some(total_lines)));
    }
    structured["kind"] = json!("text");
    structured["lines"] = json!(total_lines);
    let (content, shown_lines) = render_window(&text.window, input, total_lines);
    structured["shownLines"] = json!(shown_lines);
    Ok((
        succeeded(content, structured),
        Some(ReadOutcome {
            path,
            binding,
            shown_lines,
            total_lines,
            stat,
        }),
    ))
}

struct StreamedText {
    /// Lines `offset..` of the window, without line ends; collection stops
    /// once the read budget is exceeded and each line is cut at the budget.
    window: Vec<String>,
    has_content: bool,
    revision: [u8; 32],
    total_lines: u64,
    eol: super::super::file_reads::Eol,
}

/// Hashes every byte and decodes strictly, keeping only the lines of the
/// requested window within the read budget: lines before `offset` and after
/// the window are counted, not kept.
fn stream_text(
    file: &mut std::fs::File,
    path: &Path,
    resolved: &codec::ResolvedEncoding,
    input: &Input,
    cancel: &CancellationToken,
) -> Result<Result<StreamedText, ToolResult>, Cancelled> {
    if resolved.encoding == TextEncoding::Utf8 {
        return stream_text_utf8(file, path, resolved, input, cancel);
    }
    let first = input.offset;
    let last_line = input.offset.saturating_add(input.limit - 1);
    let read_error = |error: std::io::Error| {
        failed(
            format!("Failed to read file: {error}"),
            json!({ "code": "read_error" }),
        )
    };
    if let Err(error) = file.seek(SeekFrom::Start(0)) {
        return Ok(Err(read_error(error)));
    }
    let mut decoder = codec::encoding_rs_of(&resolved.encoding).new_decoder_without_bom_handling();
    let mut hash = Sha256::new();
    let mut window: Vec<String> = Vec::new();
    let (mut line_no, mut current, mut current_units, mut kept_units) =
        (1u64, String::new(), 0usize, 0usize);
    let mut decoded = String::new();
    let mut buffer = vec![0; CHUNK_BYTES];
    let mut skip = codec::bom_bytes(resolved.bom).len();
    let (mut lines, mut crlf, mut lone_lf) = (0u64, 0u64, 0u64);
    let (mut has_content, mut last_is_newline, mut previous_cr) = (false, false, false);
    let mut collecting = true;
    let finish_line =
        |line: &mut String, units: &mut usize, kept: &mut usize, window: &mut Vec<String>| {
            let text = std::mem::take(line);
            let text = text.strip_suffix('\r').map(str::to_owned).unwrap_or(text);
            *kept += *units + 1;
            *units = 0;
            window.push(text);
            *kept > READ_RESULT_MAX_CHARS
        };
    loop {
        Cancelled::check(cancel)?;
        let read = match file.read(&mut buffer) {
            Ok(read) => read,
            Err(error) if error.kind() == ErrorKind::Interrupted => continue,
            Err(error) => return Ok(Err(read_error(error))),
        };
        let last = read == 0;
        let chunk = &buffer[..read];
        hash.update(chunk);
        let body = &chunk[skip.min(chunk.len())..];
        skip = skip.saturating_sub(chunk.len());
        decoded.clear();
        if codec::decode_chunk(&mut decoder, body, last, &mut decoded).is_err() {
            return Ok(Err(invalid_bytes(&resolved.encoding).into_result()));
        }
        if decoded.contains('\0') {
            return Ok(Err(binary(&path.display().to_string())));
        }
        if !decoded.is_empty() {
            has_content = true;
            last_is_newline = decoded.ends_with('\n');
        }
        for ch in decoded.chars() {
            let in_window = collecting && line_no >= first && line_no <= last_line;
            if ch == '\n' {
                if previous_cr {
                    crlf += 1;
                } else {
                    lone_lf += 1;
                }
                lines += 1;
                if in_window
                    && finish_line(
                        &mut current,
                        &mut current_units,
                        &mut kept_units,
                        &mut window,
                    )
                {
                    collecting = false;
                }
                line_no += 1;
                if line_no > last_line {
                    collecting = false;
                }
            } else if in_window && current_units <= READ_RESULT_MAX_CHARS {
                current.push(ch);
                current_units += ch.len_utf16();
            }
            previous_cr = ch == '\r';
        }
        if last {
            break;
        }
    }
    if collecting && has_content && !last_is_newline && line_no >= first && line_no <= last_line {
        finish_line(
            &mut current,
            &mut current_units,
            &mut kept_units,
            &mut window,
        );
    }
    let total_lines = match (has_content, last_is_newline) {
        (false, _) => 0,
        (true, true) => lines,
        (true, false) => lines + 1,
    };
    let eol = match (crlf, lone_lf) {
        (0, 0) => super::super::file_reads::Eol::None,
        (_, 0) => super::super::file_reads::Eol::Crlf,
        (0, _) => super::super::file_reads::Eol::Lf,
        _ => super::super::file_reads::Eol::Mixed,
    };
    Ok(Ok(StreamedText {
        window,
        has_content,
        revision: hash.finalize().into(),
        total_lines,
        eol,
    }))
}

/// UTF-8 fast path of [`stream_text`]: validates and hashes bytes strictly,
/// scanning newlines and carriage returns without decoding lines outside the
/// requested window.
fn stream_text_utf8(
    file: &mut std::fs::File,
    path: &Path,
    resolved: &codec::ResolvedEncoding,
    input: &Input,
    cancel: &CancellationToken,
) -> Result<Result<StreamedText, ToolResult>, Cancelled> {
    let first = input.offset;
    let last_line = input.offset.saturating_add(input.limit - 1);
    let read_error = |error: std::io::Error| {
        failed(
            format!("Failed to read file: {error}"),
            json!({ "code": "read_error" }),
        )
    };
    if let Err(error) = file.seek(SeekFrom::Start(0)) {
        return Ok(Err(read_error(error)));
    }
    let mut hash = Sha256::new();
    let mut window: Vec<String> = Vec::new();
    let (mut line_no, mut current, mut current_units, mut kept_units) =
        (1u64, String::new(), 0usize, 0usize);
    let mut carry: Vec<u8> = Vec::new();
    let mut combined: Vec<u8> = Vec::new();
    let mut buffer = vec![0; CHUNK_BYTES];
    let mut skip = codec::bom_bytes(resolved.bom).len();
    let (mut lines, mut crlf, mut lone_lf) = (0u64, 0u64, 0u64);
    let (mut has_content, mut last_is_newline, mut previous_cr) = (false, false, false);
    let mut collecting = true;
    let finish_line =
        |line: &mut String, units: &mut usize, kept: &mut usize, window: &mut Vec<String>| {
            let text = std::mem::take(line);
            let text = text.strip_suffix('\r').map(str::to_owned).unwrap_or(text);
            *kept += *units + 1;
            *units = 0;
            window.push(text);
            *kept > READ_RESULT_MAX_CHARS
        };
    loop {
        Cancelled::check(cancel)?;
        let read = match file.read(&mut buffer) {
            Ok(read) => read,
            Err(error) if error.kind() == ErrorKind::Interrupted => continue,
            Err(error) => return Ok(Err(read_error(error))),
        };
        let last = read == 0;
        let chunk = &buffer[..read];
        hash.update(chunk);
        let body = &chunk[skip.min(chunk.len())..];
        skip = skip.saturating_sub(chunk.len());
        combined.clear();
        combined.extend_from_slice(&carry);
        combined.extend_from_slice(body);
        carry.clear();
        let valid_end = match std::str::from_utf8(&combined) {
            Ok(_) => combined.len(),
            Err(error) => match error.error_len() {
                Some(_) => return Ok(Err(invalid_bytes(&resolved.encoding).into_result())),
                None if last => {
                    return Ok(Err(invalid_bytes(&resolved.encoding).into_result()));
                }
                None => error.valid_up_to(),
            },
        };
        if valid_end < combined.len() {
            carry.extend_from_slice(&combined[valid_end..]);
        }
        let content = &combined[..valid_end];
        if content.contains(&0) {
            return Ok(Err(binary(&path.display().to_string())));
        }
        if !content.is_empty() {
            has_content = true;
            last_is_newline = content.ends_with(b"\n");
        }
        let mut position = 0;
        while position < content.len() {
            let remaining = &content[position..];
            let newline = remaining.iter().position(|&byte| byte == b'\n');
            let segment_end = newline.unwrap_or(remaining.len());
            let segment = &remaining[..segment_end];
            let in_window = collecting && line_no >= first && line_no <= last_line;
            if in_window && current_units <= READ_RESULT_MAX_CHARS && !segment.is_empty() {
                let text = std::str::from_utf8(segment).expect("validated UTF-8");
                for ch in text.chars() {
                    if current_units > READ_RESULT_MAX_CHARS {
                        break;
                    }
                    current.push(ch);
                    current_units += ch.len_utf16();
                }
            }
            if !segment.is_empty() {
                previous_cr = segment.last() == Some(&b'\r');
            }
            if let Some(offset) = newline {
                if previous_cr {
                    crlf += 1;
                } else {
                    lone_lf += 1;
                }
                lines += 1;
                if in_window
                    && finish_line(
                        &mut current,
                        &mut current_units,
                        &mut kept_units,
                        &mut window,
                    )
                {
                    collecting = false;
                }
                line_no += 1;
                if line_no > last_line {
                    collecting = false;
                }
                previous_cr = false;
                position += offset + 1;
            } else {
                position = content.len();
            }
        }
        if last {
            break;
        }
    }
    if collecting && has_content && !last_is_newline && line_no >= first && line_no <= last_line {
        finish_line(
            &mut current,
            &mut current_units,
            &mut kept_units,
            &mut window,
        );
    }
    let total_lines = match (has_content, last_is_newline) {
        (false, _) => 0,
        (true, true) => lines,
        (true, false) => lines + 1,
    };
    let eol = match (crlf, lone_lf) {
        (0, 0) => super::super::file_reads::Eol::None,
        (_, 0) => super::super::file_reads::Eol::Crlf,
        (0, _) => super::super::file_reads::Eol::Lf,
        _ => super::super::file_reads::Eol::Mixed,
    };
    Ok(Ok(StreamedText {
        window,
        has_content,
        revision: hash.finalize().into(),
        total_lines,
        eol,
    }))
}

fn offset_out_of_range(offset: u64, total_lines: Option<u64>) -> ToolResult {
    let message = match total_lines {
        Some(total) => format!("Read offset {offset} exceeds file length (file has {total} lines)."),
        None => format!("Read offset {offset} exceeds file length."),
    };
    let mut data = json!({ "code": "offset_out_of_range" });
    if let Some(total) = total_lines {
        data["lines"] = json!(total);
    }
    failed(message, data)
}

fn invalid_bytes(encoding: &TextEncoding) -> CodecError {
    match encoding {
        TextEncoding::Legacy { name, .. } => CodecError::new(
            "text_encoding_required",
            format!("File bytes are not valid {name} text."),
        ),
        _ => CodecError::new(
            "text_encoding_required",
            "File bytes are not valid for the selected text encoding. Specify the correct encoding and read again.",
        ),
    }
}

/// Numbered lines of the requested window, cut to the safe budget, and how
/// many lines were actually shown to the model.
fn render_window(window: &[String], input: &Input, total_lines: u64) -> (String, u64) {
    let start = input.offset;
    let end = start.saturating_add(input.limit - 1).min(total_lines);
    let records: Vec<String> = window
        .iter()
        .enumerate()
        .map(|(index, line)| format!("{}\t{line}", start + index as u64))
        .collect();
    let mut shown = records.len();
    let mut budget = 0;
    for (index, record) in records.iter().enumerate() {
        budget += js_len(record) + usize::from(index > 0);
        if budget > READ_RESULT_MAX_CHARS {
            if index == 0 {
                return (
                    format!(
                        "Line {start} exceeds the safe read budget and is truncated. The rest of this line is not included; a line-based offset cannot retrieve it. Use exec to inspect it in smaller chunks.\n\n{}",
                        js_prefix(record, READ_RESULT_MAX_CHARS)
                    ),
                    0,
                );
            }
            shown = index;
            break;
        }
    }
    let truncated = (shown as u64) < end - start + 1;
    let shown_lines = if truncated {
        shown as u64
    } else {
        end - start + 1
    };
    let mut content = records[..shown].join("\n");
    if end < total_lines || truncated {
        let actual_end = if truncated {
            start + shown as u64 - 1
        } else {
            end
        };
        content.push_str(&format!(
            "\n\nFile is larger than the safe read budget for one response. Showing lines {start}-{actual_end} of {total_lines}. Continue with read({{ path: \"{}\", offset: {} }}).",
            input.path,
            actual_end + 1
        ));
    }
    (content, shown_lines)
}

const PDF_MAGIC: &[u8] = b"%PDF-";

/// A PDF's result: its extracted text as numbered lines, one line marking each
#[derive(Clone, PartialEq, Eq)]
struct DocumentCacheKey {
    path: PathBuf,
    size: u64,
    modified: Option<SystemTime>,
    #[cfg(unix)]
    dev: u64,
    #[cfg(unix)]
    ino: u64,
    kind: &'static str,
}

impl DocumentCacheKey {
    fn from_metadata(path: PathBuf, metadata: &std::fs::Metadata, kind: &'static str) -> Self {
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt;
        Self {
            path,
            size: metadata.len(),
            modified: metadata.modified().ok(),
            #[cfg(unix)]
            dev: metadata.dev(),
            #[cfg(unix)]
            ino: metadata.ino(),
            kind,
        }
    }
}

#[derive(Clone)]
struct CachedDocument {
    units: usize,
    bytes: usize,
    lines: Arc<Vec<String>>,
}

const DOCUMENT_CACHE_CAPACITY: usize = 8;
const DOCUMENT_CACHE_MAX_BYTES: usize = 32 * 1024 * 1024;
const PDF_MAX_PAGES: u32 = 2_000;
const PDF_MAX_TEXT_BYTES: usize = 64 * 1024 * 1024;

static DOCUMENT_CACHE: LazyLock<Mutex<Vec<(DocumentCacheKey, CachedDocument)>>> =
    LazyLock::new(|| Mutex::new(Vec::new()));

fn cache_get(key: &DocumentCacheKey) -> Option<CachedDocument> {
    let mut cache = DOCUMENT_CACHE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let pos = cache.iter().position(|(k, _)| k == key)?;
    let entry = cache.remove(pos);
    let value = entry.1.clone();
    cache.push(entry);
    Some(value)
}

fn cache_put(key: DocumentCacheKey, value: CachedDocument) {
    if value.bytes > DOCUMENT_CACHE_MAX_BYTES {
        return;
    }
    let mut cache = DOCUMENT_CACHE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some(pos) = cache.iter().position(|(k, _)| k == &key) {
        cache.remove(pos);
    }
    let mut total_bytes: usize = cache.iter().map(|(_, doc)| doc.bytes).sum();
    while !cache.is_empty()
        && (cache.len() >= DOCUMENT_CACHE_CAPACITY
            || total_bytes.saturating_add(value.bytes) > DOCUMENT_CACHE_MAX_BYTES)
    {
        let removed = cache.remove(0);
        total_bytes = total_bytes.saturating_sub(removed.1.bytes);
    }
    cache.push((key, value));
}

fn lines_byte_len(lines: &[String]) -> usize {
    lines.iter().map(String::len).sum()
}

/// page. It binds nothing: `write` and `edit` cannot produce a PDF from text.
fn read_pdf(
    file: &mut std::fs::File,
    path: &Path,
    display: &str,
    metadata: &std::fs::Metadata,
    input: &Input,
    cancel: &CancellationToken,
) -> Result<ToolResult, Cancelled> {
    let size = metadata.len();
    if size > PDF_MAX_BYTES {
        return Ok(failed(
            format!(
                "PDF is too large for read: {display} is {size} bytes, limit is {PDF_MAX_BYTES} bytes."
            ),
            json!({ "code": "pdf_too_large", "bytes": size, "limit": PDF_MAX_BYTES }),
        ));
    }
    let cache_key = DocumentCacheKey::from_metadata(path.to_path_buf(), metadata, "pdf");
    let (count, lines) = if let Some(cached) = cache_get(&cache_key) {
        (cached.units, cached.lines)
    } else {
        let bytes = match read_all(file, PDF_MAX_BYTES, display, cancel)? {
            Ok(bytes) => bytes,
            Err(result) => return Ok(result),
        };
        let pages = match off_thread("lacus-read-pdf", move || parse_pdf(&bytes), cancel)? {
            Ok(pages) => pages,
            Err(reason) => {
                return Ok(failed(
                    format!("Could not read PDF {display}: {reason}."),
                    json!({ "code": "pdf_unreadable" }),
                ));
            }
        };
        let count = pages.len();
        if pages.iter().flatten().all(|page| page.trim().is_empty()) {
            return Ok(failed(
                format!(
                    "PDF {display} has {count} pages and no text to extract; its pages may be scanned images."
                ),
                json!({ "code": "pdf_no_text", "pages": count }),
            ));
        }
        let mut lines = Vec::new();
        for (index, page) in pages.iter().enumerate() {
            let number = index + 1;
            let Some(page) = page else {
                lines.push(format!(
                    "--- Page {number} of {count} (could not be read) ---"
                ));
                continue;
            };
            lines.push(format!("--- Page {number} of {count} ---"));
            let mut blank = true;
            for line in page.lines().map(str::trim_end) {
                if !(blank && line.is_empty()) {
                    lines.push(line.to_owned());
                }
                blank = line.is_empty();
            }
        }
        let bytes = lines_byte_len(&lines);
        let lines = Arc::new(lines);
        cache_put(
            cache_key,
            CachedDocument {
                units: count,
                bytes,
                lines: Arc::clone(&lines),
            },
        );
        (count, lines)
    };
    let total = lines.len() as u64;
    if input.offset > total {
        return Ok(offset_out_of_range(input.offset, Some(total)));
    }
    let window: Vec<String> = lines
        .iter()
        .skip(input.offset as usize - 1)
        .take(input.limit as usize)
        .cloned()
        .collect();
    let (content, _) = render_window(&window, input, total);
    Ok(succeeded(
        content,
        json!({ "kind": "pdf", "path": display, "size": size, "pages": count, "lines": total }),
    ))
}

/// The whole file, read from its start.
fn read_all(
    file: &mut std::fs::File,
    max_bytes: u64,
    display: &str,
    cancel: &CancellationToken,
) -> Result<Result<Vec<u8>, ToolResult>, Cancelled> {
    let metadata = match file.metadata() {
        Ok(metadata) => metadata,
        Err(error) => return Ok(Err(open_failure(&error, display))),
    };
    if !metadata.is_file() {
        return Ok(Err(not_regular(display)));
    }
    let too_large = |bytes: u64| {
        failed(
            format!("{display} is too large for read: {bytes} bytes, limit is {max_bytes} bytes."),
            json!({ "code": "file_too_large", "bytes": bytes, "limit": max_bytes }),
        )
    };
    if metadata.len() > max_bytes {
        return Ok(Err(too_large(metadata.len())));
    }
    if let Err(error) = file.seek(SeekFrom::Start(0)) {
        return Ok(Err(open_failure(&error, display)));
    }
    let mut bytes =
        Vec::with_capacity(usize::try_from(metadata.len().min(4 * 1024 * 1024)).unwrap_or(0));
    let mut chunk = vec![0; CHUNK_BYTES];
    loop {
        Cancelled::check(cancel)?;
        match file.read(&mut chunk) {
            Ok(0) => return Ok(Ok(bytes)),
            Ok(read) => {
                let total = bytes.len().saturating_add(read);
                if u64::try_from(total).unwrap_or(u64::MAX) > max_bytes {
                    return Ok(Err(too_large(u64::try_from(total).unwrap_or(u64::MAX))));
                }
                bytes.extend_from_slice(&chunk[..read]);
            }
            Err(error) if error.kind() == ErrorKind::Interrupted => {}
            Err(error) => return Ok(Err(open_failure(&error, display))),
        }
    }
}

/// `parse` on a thread of its own, since malformed input can make a parser
/// panic or run long; a read cancelled or timed out leaves that thread to
/// finish on its own while it keeps one of the process's parse permits.
fn off_thread<T: Send + 'static>(
    name: &str,
    parse: impl FnOnce() -> Result<T, String> + Send + 'static,
    cancel: &CancellationToken,
) -> Result<Result<T, String>, Cancelled> {
    let unreadable = || "the file could not be parsed".to_owned();
    let permit = block_on(async {
        let semaphore = Arc::clone(&PARSE_PERMITS);
        tokio::select! {
            biased;
            () = cancel.cancelled() => None,
            permit = semaphore.acquire_owned() => permit.ok(),
        }
    });
    let Some(permit) = permit else {
        return Err(Cancelled);
    };
    Cancelled::check(cancel)?;
    let (sender, receiver) = std::sync::mpsc::channel();
    let spawned = std::thread::Builder::new()
        .name(name.into())
        .stack_size(PARSE_STACK_BYTES)
        .spawn(move || {
            let _permit = permit;
            let parsed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(parse));
            let _ = sender.send(parsed);
        });
    if spawned.is_err() {
        return Ok(Err(unreadable()));
    }
    let deadline = Instant::now() + PARSE_TIMEOUT;
    loop {
        Cancelled::check(cancel)?;
        match receiver.recv_timeout(Duration::from_millis(50)) {
            Ok(Ok(parsed)) => return Ok(parsed),
            Ok(Err(_)) | Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                return Ok(Err(unreadable()));
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) if Instant::now() < deadline => {}
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                return Ok(Err("parsing it took too long".to_owned()));
            }
        }
    }
}

/// Polls one cancellation-aware permit future without a runtime context.
pub(super) fn block_on<F: Future>(future: F) -> F::Output {
    struct ThreadWaker(std::thread::Thread);
    impl Wake for ThreadWaker {
        fn wake(self: Arc<Self>) {
            self.0.unpark();
        }
        fn wake_by_ref(self: &Arc<Self>) {
            self.0.unpark();
        }
    }
    let mut future = std::pin::pin!(future);
    let waker = std::task::Waker::from(Arc::new(ThreadWaker(std::thread::current())));
    let mut context = Context::from_waker(&waker);
    loop {
        match future.as_mut().poll(&mut context) {
            Poll::Ready(output) => return output,
            Poll::Pending => std::thread::park(),
        }
    }
}

fn parse_pdf(bytes: &[u8]) -> Result<Vec<Option<String>>, String> {
    let mut document = pdf_extract::Document::load_mem(bytes)
        .map_err(|_| "the file could not be parsed".to_owned())?;
    if document.is_encrypted() && document.decrypt("").is_err() {
        return Err("it is protected by a password".to_owned());
    }
    let pages = document.get_pages().len();
    if pages > PDF_MAX_PAGES as usize {
        return Err(format!(
            "it has {pages} pages, exceeding the {PDF_MAX_PAGES}-page limit"
        ));
    }
    let pages = pages as u32;
    let mut cumulative_bytes = 0usize;
    let mut extracted = Vec::with_capacity(pages as usize);
    for page in 1..=pages {
        let text = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let mut text = String::new();
            let mut output = pdf_extract::PlainTextOutput::new(&mut text);
            pdf_extract::output_doc_page(&document, &mut output, page).ok()?;
            Some(text)
        }))
        .ok()
        .flatten();
        if let Some(ref content) = text {
            cumulative_bytes = cumulative_bytes.saturating_add(content.len());
            if cumulative_bytes > PDF_MAX_TEXT_BYTES {
                return Err(format!(
                    "extracted text exceeds the {} MiB limit",
                    PDF_MAX_TEXT_BYTES / (1024 * 1024)
                ));
            }
        }
        extracted.push(text);
    }
    Ok(extracted)
}

/// An OLE compound file: an encrypted Office file, or a `.doc`, `.xls` or `.ppt`.
const OLE_MAGIC: &[u8] = b"\xD0\xCF\x11\xE0\xA1\xB1\x1A\xE1";

/// A Word, Excel or PowerPoint file's result: its text as numbered lines, a
/// line marking each sheet or slide. It binds nothing: `write` and `edit`
/// cannot produce one from text.
#[allow(clippy::too_many_arguments)]
fn read_office(
    file: &mut std::fs::File,
    path: &Path,
    office: Office,
    display: &str,
    metadata: &std::fs::Metadata,
    input: &Input,
    cancel: &CancellationToken,
    prefetched: Option<Vec<u8>>,
) -> Result<ToolResult, Cancelled> {
    let size = metadata.len();
    if size > OFFICE_MAX_BYTES {
        return Ok(failed(
            format!(
                "{} is too large for read: {display} is {size} bytes, limit is {OFFICE_MAX_BYTES} bytes.",
                office.noun()
            ),
            json!({ "code": "office_too_large", "bytes": size, "limit": OFFICE_MAX_BYTES }),
        ));
    }
    let cache_key = DocumentCacheKey::from_metadata(path.to_path_buf(), metadata, office.kind());
    let (units, lines) = if let Some(cached) = cache_get(&cache_key) {
        (cached.units, cached.lines)
    } else {
        let bytes = match prefetched {
            Some(bytes) => bytes,
            None => match read_all(file, OFFICE_MAX_BYTES, display, cancel)? {
                Ok(bytes) => bytes,
                Err(result) => return Ok(result),
            },
        };
        let text = match off_thread(
            "lacus-read-office",
            move || office::extract(office, &bytes),
            cancel,
        )? {
            Ok(text) => text,
            Err(reason) => {
                return Ok(failed(
                    format!("Could not read {} {display}: {reason}.", office.noun()),
                    json!({ "code": "office_unreadable" }),
                ));
            }
        };
        if !text.has_text {
            return Ok(failed(
                format!("{} {display} has no text to extract.", office.noun()),
                json!({ "code": "office_no_text", office.unit(): text.units }),
            ));
        }
        let bytes = lines_byte_len(&text.lines);
        let lines = Arc::new(text.lines);
        cache_put(
            cache_key,
            CachedDocument {
                units: text.units,
                bytes,
                lines: Arc::clone(&lines),
            },
        );
        (text.units, lines)
    };
    let total = lines.len() as u64;
    if input.offset > total {
        return Ok(offset_out_of_range(input.offset, Some(total)));
    }
    let window: Vec<String> = lines
        .iter()
        .skip(input.offset as usize - 1)
        .take(input.limit as usize)
        .cloned()
        .collect();
    let (content, _) = render_window(&window, input, total);
    Ok(succeeded(
        content,
        json!({ "kind": office.kind(), "path": display, "size": size, office.unit(): units, "lines": total }),
    ))
}

/// An image file's result: the image block and one line naming the path, the
/// pixel size and, when the image was re-encoded, the size sent.
fn read_image(
    file: &mut std::fs::File,
    display: &str,
    size: u64,
    input: &Input,
    cancel: &CancellationToken,
) -> Result<ToolResult, Cancelled> {
    if let Err(error) = file.seek(SeekFrom::Start(0)) {
        return Ok(open_failure(&error, display));
    }
    Cancelled::check(cancel)?;
    // The source is the file itself: `scale_image` reads the header, runs the
    // pixel guard and only then decodes, so the file is never all in memory.
    let source = std::io::BufReader::new(&mut *file);
    let scaled = images::scale_image(source, images::TOOL_IMAGE_BASE64_BYTES);
    Ok(match scaled {
        Ok(image) => image_result(display, size, input, image),
        Err(ImageRefusal::NotAnImage) => binary(display),
        Err(ImageRefusal::UnsupportedFormat(name)) => unsupported_image(display, name),
        Err(ImageRefusal::TooManyPixels(dimensions)) => image_too_large(display, dimensions),
        Err(ImageRefusal::Invalid { kind, reason }) => invalid_image(display, kind, &reason),
    })
}

fn image_result(display: &str, size: u64, input: &Input, image: ScaledImage) -> ToolResult {
    let mut line = format!(
        "Read image: {display} ({}x{} px).",
        image.original.width, image.original.height
    );
    if image.animated {
        line.push_str(&format!(
            " Animated {}: only the first frame was sent.",
            image.kind.name()
        ));
    }
    if image.scaled {
        line.push_str(&format!(
            " Sent {}x{} px as {} ({} bytes).",
            image.sent.width,
            image.sent.height,
            image.media_type,
            image.bytes.len()
        ));
    }
    if input.window_given {
        line.push_str(" Offset and limit do not apply to images.");
    }
    let mut structured = json!({
        "kind": "image",
        "path": display,
        "size": size,
        "format": image.kind.name(),
        "mediaType": image.media_type,
        "width": image.original.width,
        "height": image.original.height,
    });
    if image.scaled {
        structured["sentWidth"] = json!(image.sent.width);
        structured["sentHeight"] = json!(image.sent.height);
        structured["sentBytes"] = json!(image.bytes.len());
    }
    if image.animated {
        structured["animated"] = json!(true);
    }
    let source = ImageSource {
        source_type: ImageSourceType::Base64,
        media_type: image.media_type.to_string(),
        data: Some(STANDARD.encode(&image.bytes)),
        url: None,
    };
    ToolResult {
        content: ToolContent::Blocks(vec![
            ContentBlock::Text { text: line },
            ContentBlock::Image { source },
        ]),
        structured_content: Some(object(structured)),
        is_error: None,
        blob_refs: None,
        background_task: None,
        context_messages: None,
        effects: None,
    }
}

fn unsupported_image(display: &str, name: &str) -> ToolResult {
    failed(
        format!("{name} images are not supported by read: {display}."),
        json!({ "code": "binary_unsupported" }),
    )
}

fn image_too_large(display: &str, size: ImageSize) -> ToolResult {
    failed(
        format!(
            "Image is too large for read: {display} is {}x{} pixels. Make a smaller copy and read that.",
            size.width, size.height
        ),
        json!({ "code": "binary_unsupported" }),
    )
}

fn invalid_image(display: &str, kind: ImageKind, reason: &str) -> ToolResult {
    failed(
        format!(
            "read could not decode the {} image {display}: {reason}",
            kind.name()
        ),
        json!({ "code": "binary_unsupported" }),
    )
}

fn binary(display: &str) -> ToolResult {
    failed(
        format!("Binary file is not supported by read: {display}."),
        json!({ "code": "binary_unsupported" }),
    )
}

fn stat_failure(error: &std::io::Error, path: &Path, display: &str) -> ToolResult {
    match error.kind() {
        ErrorKind::NotFound => {
            let suggestions = similar_files(path);
            let message = if suggestions.is_empty() {
                format!("File not found: {display}")
            } else {
                format!(
                    "File not found: {display}\nDid you mean: {}",
                    suggestions.join(", ")
                )
            };
            failed(message, json!({ "code": "file_not_found" }))
        }
        ErrorKind::PermissionDenied => failed(
            format!("Permission denied: {display}"),
            json!({ "code": "permission_denied" }),
        ),
        _ if is_symlink_loop(error) => failed(
            format!("Symlink loop detected: {display}"),
            json!({ "code": "symlink_loop" }),
        ),
        _ => failed(
            format!("Failed to read file: {error}"),
            json!({ "code": "read_error" }),
        ),
    }
}

fn open_failure(error: &std::io::Error, display: &str) -> ToolResult {
    if error.kind() == ErrorKind::PermissionDenied {
        return failed(
            format!("Permission denied: {display}"),
            json!({ "code": "permission_denied" }),
        );
    }
    failed(
        format!("Failed to read file: {error}"),
        json!({ "code": "read_error" }),
    )
}

fn is_symlink_loop(error: &std::io::Error) -> bool {
    #[cfg(unix)]
    return error.raw_os_error() == Some(libc::ELOOP);
    #[cfg(not(unix))]
    return {
        let _ = error;
        false
    };
}

/// Suggests at most three likely sibling filenames when a path is missing:
/// 1) exact case-insensitive matches, 2) same stem with a different extension
/// (e.g. `.ts` vs `.tsx`), 3) short edit distance (<= 2) in the same directory.
fn similar_files(path: &Path) -> Vec<String> {
    let (Some(parent), Some(name)) = (path.parent(), path.file_name()) else {
        return Vec::new();
    };
    let name = name.to_string_lossy();
    let lower = name.to_lowercase();
    let stem_lower = Path::new(name.as_ref())
        .file_stem()
        .map(|s| s.to_string_lossy().to_lowercase());
    let Ok(entries) = std::fs::read_dir(parent) else {
        return Vec::new();
    };
    let mut ranked: Vec<(u8, String)> = Vec::new();
    for entry in entries.filter_map(Result::ok).take(512) {
        let candidate = entry.file_name().to_string_lossy().into_owned();
        if candidate == name {
            continue;
        }
        let cand_lower = candidate.to_lowercase();
        if cand_lower == lower {
            ranked.push((0, candidate));
            continue;
        }
        if let Some(ref stem) = stem_lower
            && !stem.is_empty()
            && Path::new(&candidate)
                .file_stem()
                .is_some_and(|s| s.to_string_lossy().to_lowercase() == *stem)
        {
            ranked.push((1, candidate));
            continue;
        }
        if let Some(dist) = bounded_edit_distance(&lower, &cand_lower, 2) {
            ranked.push((1 + dist as u8, candidate));
        }
    }
    ranked.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    ranked.into_iter().take(3).map(|(_, name)| name).collect()
}

fn bounded_edit_distance(a: &str, b: &str, max_dist: usize) -> Option<usize> {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    if a.len().abs_diff(b.len()) > max_dist || a.is_empty() || b.is_empty() {
        return None;
    }
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    let mut curr = vec![0usize; b.len() + 1];
    for (i, &ca) in a.iter().enumerate() {
        curr[0] = i + 1;
        let mut row_min = curr[0];
        for (j, &cb) in b.iter().enumerate() {
            let cost = usize::from(ca != cb);
            curr[j + 1] = (prev[j + 1] + 1).min(curr[j] + 1).min(prev[j] + cost);
            row_min = row_min.min(curr[j + 1]);
        }
        if row_min > max_dist {
            return None;
        }
        std::mem::swap(&mut prev, &mut curr);
    }
    let dist = prev[b.len()];
    (dist <= max_dist).then_some(dist)
}
