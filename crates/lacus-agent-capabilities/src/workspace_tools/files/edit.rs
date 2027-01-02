//! `edit` (TS `edit.ts`): exact replacement with EOL, Unicode and recovery fallbacks.

use super::super::file_reads::{
    Eol, FileReads, FileStat, ReadWindow, TextEncoding, TextFileBinding,
};
use super::codec;
use super::write::{write_target, written_lines};
use super::{
    Before, Cancelled, FileTools, NotRegular, blocking, cancelled, failed, field, hex,
    invalid_input, js_len, not_regular, open_regular, record_published, resolve_path, revision,
    wrote,
};
use crate::host::HostError;
use lacus_agent_types::{JsonObject, ToolContent, ToolResult};
use serde_json::{Value, json};
use std::{
    collections::HashSet,
    io::{ErrorKind, Read},
    path::Path,
};
use tokio_util::sync::CancellationToken;

/// Max combined UTF-16 length of oldText + newText.
const EDIT_INPUT_MAX_CHARS: usize = 20_000;
/// Max combined UTF-16 length across all `edits` in one call.
const EDIT_BATCH_MAX_CHARS: usize = 60_000;
/// Max number of edits in one atomic batch.
const EDIT_BATCH_MAX_EDITS: usize = 50;
/// TS limit: min(1 GiB, V8 `MAX_STRING_LENGTH`).
pub(super) const EDIT_TARGET_MAX_BYTES: u64 = 536_870_888;
/// Read size per cancellation check.
const READ_CHUNK_BYTES: usize = 64 * 1024;
/// Context lines around each change in the display diff.
const EDIT_DIFF_CONTEXT: usize = 3;
/// A file larger than this (before or after) gets no display diff, as in
/// `write`.
const EDIT_DIFF_SOURCE_MAX_BYTES: usize = 256 * 1024;
/// Hard cap on a display diff's serialized text.
const EDIT_DIFF_MAX_BYTES: usize = 64 * 1024;
/// A longer file gets no closest-text hint on a refused edit.
const CLOSEST_MAX_FILE_LINES: usize = 100_000;
/// Lines the closest-text hint shows.
const CLOSEST_MAX_LINES: usize = 16;
/// Context lines shown before and after the closest block.
const CLOSEST_CONTEXT_LINES: usize = 2;
/// Candidate window starts scored before choosing the best multi-line window.
const CLOSEST_CANDIDATE_LIMIT: usize = 12;
/// Chars of one line the closest-text hint shows.
const CLOSEST_MAX_LINE_CHARS: usize = 200;
/// Number of match locations shown by a multiple-match error.
const MULTIPLE_MATCH_MAX_LOCATIONS: usize = 8;
/// Chars of one source line previewed by a multiple-match error.
const MULTIPLE_MATCH_PREVIEW_CHARS: usize = 100;

pub(super) fn definition() -> Value {
    json!({
        "name": "edit",
        "description": "Edit an existing file by replacing exact text matches. Read the file first, then derive oldText and newText from the latest read result. Use this tool for ordinary incremental text edits instead of shell commands or Python. For one change pass oldText + newText (optional replaceAll); to change several places in the same file atomically in one round trip, pass edits as an array instead of top-level oldText/newText.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "path": { "type": "string", "description": "File path to edit." },
                "oldText": { "type": "string", "description": "Text to find and replace (exact match)." },
                "newText": { "type": "string", "description": "Replacement text." },
                "replaceAll": { "type": "boolean", "description": "Replace all occurrences (default: false)." },
                "edits": {
                    "type": "array",
                    "minItems": 1,
                    "maxItems": 50,
                    "description": "Sequential replacements applied atomically in a single write. Mutually exclusive with top-level oldText/newText.",
                    "items": {
                        "type": "object",
                        "properties": {
                            "oldText": { "type": "string", "description": "Text to find and replace (exact match)." },
                            "newText": { "type": "string", "description": "Replacement text." },
                            "replaceAll": { "type": "boolean", "description": "Replace all occurrences (default: false)." }
                        },
                        "required": ["oldText", "newText"]
                    }
                },
            },
            "required": ["path"],
        },
        "source": "builtin",
        "risk": "write_filesystem",
        "fileChanges": {
            "preExecutePaths": { "selector": "path" },
            "postExecutePaths": "path",
        },
    })
}

struct EditOp {
    old_text: String,
    new_text: String,
    replace_all: bool,
}

struct Input {
    path: String,
    ops: Vec<EditOp>,
    batch: bool,
}

fn parse(input: &JsonObject) -> Result<Input, ToolResult> {
    let Some(Value::String(path)) = field(input, "path").filter(|path| path.as_str() != Some(""))
    else {
        return Err(invalid_input("edit requires a non-empty string path."));
    };
    let has_edits = field(input, "edits").is_some();
    let has_legacy = field(input, "oldText").is_some()
        || field(input, "newText").is_some()
        || field(input, "replaceAll").is_some();
    if has_edits && has_legacy {
        return Err(invalid_input(
            "edits is mutually exclusive with top-level oldText, newText, and replaceAll; use one form.",
        ));
    }
    if has_edits {
        let Some(items) = field(input, "edits").and_then(Value::as_array) else {
            return Err(invalid_input(format!(
                "edits must be a non-empty array of 1 to {EDIT_BATCH_MAX_EDITS} edits."
            )));
        };
        if items.is_empty() || items.len() > EDIT_BATCH_MAX_EDITS {
            return Err(invalid_input(format!(
                "edits must contain 1 to {EDIT_BATCH_MAX_EDITS} edits."
            )));
        }
        let mut ops = Vec::with_capacity(items.len());
        for (index, item) in items.iter().enumerate() {
            let Some(object) = item.as_object() else {
                return Err(invalid_input(format!(
                    "edit[{index}] must be an object with oldText and newText."
                )));
            };
            let old_text = match object.get("oldText") {
                Some(Value::String(text)) if !text.is_empty() => text.clone(),
                _ => {
                    return Err(invalid_input(format!(
                        "edit[{index}] requires a non-empty string oldText."
                    )));
                }
            };
            let Some(Value::String(new_text)) = object.get("newText") else {
                return Err(invalid_input(format!(
                    "edit[{index}] requires a string newText."
                )));
            };
            let replace_all = match object.get("replaceAll") {
                None | Some(Value::Null) => false,
                Some(Value::Bool(value)) => *value,
                _ => {
                    return Err(invalid_input(format!(
                        "edit[{index}] replaceAll must be a boolean."
                    )));
                }
            };
            if old_text == *new_text {
                return Err(with_batch_index(no_change_error(), index, &[]));
            }
            ops.push(EditOp {
                old_text,
                new_text: new_text.clone(),
                replace_all,
            });
        }
        return Ok(Input {
            path: path.clone(),
            ops,
            batch: true,
        });
    }
    let Some(Value::String(old_text)) = field(input, "oldText") else {
        return Err(invalid_input("edit requires a string oldText."));
    };
    if old_text.is_empty() {
        return Err(invalid_input("oldText must not be empty."));
    }
    let Some(Value::String(new_text)) = field(input, "newText") else {
        return Err(invalid_input("edit requires a string newText."));
    };
    let replace_all = match field(input, "replaceAll") {
        None | Some(Value::Null) => false,
        Some(Value::Bool(value)) => *value,
        _ => return Err(invalid_input("replaceAll must be a boolean.")),
    };
    Ok(Input {
        path: path.clone(),
        ops: vec![EditOp {
            old_text: old_text.clone(),
            new_text: new_text.clone(),
            replace_all,
        }],
        batch: false,
    })
}

pub(super) async fn run(
    tools: &FileTools,
    call_id: &str,
    input: &JsonObject,
    reads: &FileReads,
    cancel: CancellationToken,
) -> Result<ToolResult, HostError> {
    let input = match parse(input) {
        Ok(input) => input,
        Err(result) => return Ok(result),
    };
    reads.hydrate(&tools.cwd, &tools.home).await?;
    let established = reads.established();
    let total_chars: usize = input
        .ops
        .iter()
        .map(|op| js_len(&op.old_text) + js_len(&op.new_text))
        .sum();
    if input.batch {
        if total_chars > EDIT_BATCH_MAX_CHARS {
            return Ok(failed(
                format!(
                    "edit input too large: total oldText + newText across all edits is {total_chars} chars, limit is {EDIT_BATCH_MAX_CHARS} chars."
                ),
                json!({ "code": "input_too_large", "chars": total_chars, "limit": EDIT_BATCH_MAX_CHARS }),
            ));
        }
        for (index, op) in input.ops.iter().enumerate() {
            let chars = js_len(&op.old_text) + js_len(&op.new_text);
            if chars > EDIT_INPUT_MAX_CHARS {
                let result = failed(
                    format!(
                        "edit input too large: oldText + newText is {chars} chars, limit is {EDIT_INPUT_MAX_CHARS} chars."
                    ),
                    json!({ "code": "input_too_large", "chars": chars, "limit": EDIT_INPUT_MAX_CHARS }),
                );
                return Ok(with_batch_index(result, index, &[]));
            }
        }
    } else {
        if total_chars > EDIT_INPUT_MAX_CHARS {
            return Ok(failed(
                format!(
                    "edit input too large: oldText + newText is {total_chars} chars, limit is {EDIT_INPUT_MAX_CHARS} chars."
                ),
                json!({ "code": "input_too_large", "chars": total_chars, "limit": EDIT_INPUT_MAX_CHARS }),
            ));
        }
        let op = &input.ops[0];
        if op.old_text == op.new_text {
            return Ok(no_change_error());
        }
    }
    let (cwd, home, requested) = (tools.cwd.clone(), tools.home.clone(), input.path.clone());
    let path = match blocking(move || resolve_path(&cwd, &home, &requested)).await? {
        Ok(path) => path,
        Err(message) => return Ok(invalid_input(message)),
    };
    let _lock = tools.locks.lock(&path, &cancel).await?;
    let binding = reads.get(&path);
    let (target, stop) = (path.clone(), cancel.clone());
    let (_lock, prepared) = blocking(move || {
        let prepared = prepare(&target, &input, binding, &stop);
        (_lock, prepared)
    })
    .await?;
    let mut prepared = match prepared.map_err(|Cancelled| cancelled())? {
        Ok(prepared) => prepared,
        Err(result) => return Ok(result),
    };
    let replaced = std::mem::take(&mut prepared.replaced);
    let before = match tools
        .keep(&prepared.display, Some(replaced), &cancel)
        .await?
    {
        Ok(before) => before,
        Err(result) => return Ok(result),
    };
    let target = path.clone();
    #[cfg(test)]
    let hook = tools.before_commit.clone();
    let (_lock, written) = blocking(move || {
        let written = publish(
            &target,
            prepared,
            &before,
            &cancel,
            #[cfg(test)]
            hook,
        );
        (_lock, written)
    })
    .await?;
    let (result, published) = written.map_err(|Cancelled| cancelled())?;
    if let Some(published) = published {
        let prior_windows = reads
            .in_context_windows(&path, &published.old_revision, &published.old_encoding)
            .await?;
        let raw_revision = published.binding.raw_revision;
        let encoding = published.binding.encoding.clone();
        let total_lines = published.total_lines;
        let legacy = matches!(published.binding.encoding, TextEncoding::Legacy { .. });
        reads.set(path.clone(), published.binding, established);
        let shifted = shift_windows_after_edit(
            prior_windows,
            published.old_total_lines,
            total_lines,
            published.prefix_lines,
            published.suffix_lines,
            published.exact && !legacy && !published.diff_truncated,
            call_id,
            &encoding,
        );
        for window in shifted {
            reads.record_window(&path, &raw_revision, window);
        }
        if let Some(stat) = published.stat {
            reads.record_stat(&path, &raw_revision, stat, total_lines);
        }
    }
    Ok(result)
}

/// Computes the common unchanged leading/trailing line counts between `before`
/// and `after` (both LF-normalized) so unaffected and covered `ReadWindow`s can
/// be shifted across edits of any file size.
fn unchanged_line_bounds(before_lf: &str, after_lf: &str) -> (u64, u64) {
    let old_lines: Vec<&str> = before_lf.lines().collect();
    let new_lines: Vec<&str> = after_lf.lines().collect();
    let min_len = old_lines.len().min(new_lines.len());
    let mut prefix = 0usize;
    while prefix < min_len && old_lines[prefix] == new_lines[prefix] {
        prefix += 1;
    }
    let remaining = (old_lines.len() - prefix).min(new_lines.len() - prefix);
    let mut suffix = 0usize;
    while suffix < remaining
        && old_lines[old_lines.len() - 1 - suffix] == new_lines[new_lines.len() - 1 - suffix]
    {
        suffix += 1;
    }
    (prefix as u64, suffix as u64)
}

#[allow(clippy::too_many_arguments)]
fn shift_windows_after_edit(
    prior_windows: Vec<ReadWindow>,
    old_total_lines: u64,
    new_total_lines: u64,
    prefix_lines: u64,
    suffix_lines: u64,
    preserve_covered_edit: bool,
    call_id: &str,
    encoding: &TextEncoding,
) -> Vec<ReadWindow> {
    if prior_windows.is_empty() {
        return Vec::new();
    }
    if old_total_lines == 0 && new_total_lines == 0 {
        return prior_windows;
    }
    let changed_start = prefix_lines.saturating_add(1);
    let old_changed_end = old_total_lines.saturating_sub(suffix_lines).saturating_add(1);
    let delta = new_total_lines as i128 - old_total_lines as i128;
    let shift_pos = |line: u64| -> Option<u64> {
        let shifted = line as i128 + delta;
        u64::try_from(shifted).ok().filter(|&v| v >= 1)
    };
    let mut next = Vec::with_capacity(prior_windows.len());
    for window in prior_windows {
        if window.limit == 0 {
            continue;
        }
        let w_start = window.offset;
        let w_end = window.offset.saturating_add(window.limit);
        if w_end <= changed_start {
            // Strictly before the edited region: completely untouched.
            next.push(ReadWindow {
                encoding: encoding.clone(),
                ..window
            });
        } else if w_start >= old_changed_end {
            // Strictly after the edited region: untouched, shifted by delta.
            if let (Some(new_start), Some(new_end)) = (shift_pos(w_start), shift_pos(w_end))
                && new_end > new_start
            {
                next.push(ReadWindow {
                    offset: new_start,
                    limit: new_end - new_start,
                    encoding: encoding.clone(),
                    exact_line_numbers: window.exact_line_numbers && delta == 0,
                    ..window
                });
            }
        } else if preserve_covered_edit && w_start <= changed_start && w_end >= old_changed_end {
            // Prior window completely covered the edited lines and the edit was exact:
            // model has both the prior content and the exact edit diff in context.
            if let Some(new_end) = shift_pos(w_end)
                && new_end > w_start
            {
                let mut sources = window.source_calls;
                sources.push(call_id.to_owned());
                sources.sort();
                sources.dedup();
                next.push(ReadWindow {
                    offset: w_start,
                    limit: new_end - w_start,
                    encoding: encoding.clone(),
                    established: window.established,
                    exact_line_numbers: window.exact_line_numbers && delta == 0,
                    source_calls: sources,
                });
            }
        } else {
            // Partial overlap (or recovered/truncated edit): preserve only strictly untouched fragments.
            if w_start < changed_start {
                next.push(ReadWindow {
                    offset: w_start,
                    limit: changed_start - w_start,
                    encoding: encoding.clone(),
                    established: window.established,
                    exact_line_numbers: window.exact_line_numbers,
                    source_calls: window.source_calls.clone(),
                });
            }
            if w_end > old_changed_end
                && let (Some(new_start), Some(new_end)) =
                    (shift_pos(old_changed_end), shift_pos(w_end))
                && new_end > new_start
            {
                next.push(ReadWindow {
                    offset: new_start,
                    limit: new_end - new_start,
                    encoding: encoding.clone(),
                    established: window.established,
                    exact_line_numbers: window.exact_line_numbers && delta == 0,
                    source_calls: window.source_calls,
                });
            }
        }
    }
    next
}

/// An `edit` whose replacement is computed, ready to publish.
struct Prepared {
    display: String,
    original: std::fs::File,
    /// The bytes the publish replaces.
    replaced: Vec<u8>,
    binding: TextFileBinding,
    after: String,
    written: Vec<u8>,
    count: usize,
    edits_applied: Option<usize>,
    recovery: Option<Recovery>,
    diff: String,
    diff_omitted: bool,
    old_total_lines: u64,
    prefix_lines: u64,
    suffix_lines: u64,
}

struct Published {
    binding: TextFileBinding,
    old_revision: [u8; 32],
    old_encoding: TextEncoding,
    old_total_lines: u64,
    total_lines: u64,
    prefix_lines: u64,
    suffix_lines: u64,
    exact: bool,
    diff_truncated: bool,
    stat: Option<FileStat>,
}

fn prepare(
    path: &Path,
    input: &Input,
    binding: Option<TextFileBinding>,
    cancel: &CancellationToken,
) -> Result<Result<Prepared, ToolResult>, Cancelled> {
    let done = |result| Ok(Err(result));
    let display = &input.path;
    Cancelled::check(cancel)?;
    let size = match std::fs::metadata(path) {
        Ok(metadata) if metadata.is_dir() => {
            return done(failed(
                format!("Cannot edit directory: {display}"),
                json!({ "code": "is_directory" }),
            ));
        }
        Ok(metadata) => metadata.len(),
        Err(error) => {
            return done(match error.kind() {
                ErrorKind::NotFound => failed(
                    format!("File not found: {display}"),
                    json!({ "code": "file_not_found" }),
                ),
                ErrorKind::PermissionDenied => failed(
                    format!("Permission denied: {display}"),
                    json!({ "code": "permission_denied" }),
                ),
                _ => failed(
                    format!("Failed to stat file: {error}"),
                    json!({ "code": "stat_error" }),
                ),
            });
        }
    };
    Cancelled::check(cancel)?;
    if size > EDIT_TARGET_MAX_BYTES {
        return done(too_large(size));
    }
    let read_failure = |error: std::io::Error| {
        if error.kind() == ErrorKind::PermissionDenied {
            failed(
                format!("Permission denied: {display}"),
                json!({ "code": "permission_denied" }),
            )
        } else {
            failed(
                format!("Failed to read file: {error}"),
                json!({ "code": "read_error" }),
            )
        }
    };
    let file = match open_regular(path) {
        Ok(Ok(file)) => file,
        Ok(Err(NotRegular)) => return done(not_regular(display)),
        Err(error) => return done(read_failure(error)),
    };
    let Some(binding) = binding else {
        return done(failed(
            format!(
                "Read the file before editing it so its encoding and line endings can be preserved. Call the `read` tool on `{display}` first (`grep`/`glob`/`exec` do not establish a file binding)."
            ),
            json!({ "code": "text_binding_required" }),
        ));
    };
    let mut bytes = Vec::with_capacity(size as usize);
    let mut limited = file.take(EDIT_TARGET_MAX_BYTES + 1);
    let mut chunk = vec![0; READ_CHUNK_BYTES];
    loop {
        Cancelled::check(cancel)?;
        match limited.read(&mut chunk) {
            Ok(0) => break,
            Ok(count) => bytes.extend_from_slice(&chunk[..count]),
            Err(error) if error.kind() == ErrorKind::Interrupted => {}
            Err(error) => return done(read_failure(error)),
        }
    }
    if bytes.len() as u64 > EDIT_TARGET_MAX_BYTES {
        return done(too_large(bytes.len() as u64));
    }
    if revision(&bytes) != binding.raw_revision {
        let mut message =
            "File was modified after it was last read. Use the read tool again before editing."
                .to_owned();
        const STALE_HINT_MAX_BYTES: usize = 256 * 1024;
        if bytes.len() <= STALE_HINT_MAX_BYTES
            && let Ok(current_text) = codec::decode_text(&bytes, &binding)
        {
            let lf_file = to_lf(&current_text);
            let total_lines = lf_file.lines().count();
            message.push_str(&format!("\nCurrent file has {total_lines} lines."));
            if let Some(first_op) = input.ops.first()
                && !first_op.old_text.is_empty()
                && let Some(hint) = closest_lines(&lf_file, &to_lf(&first_op.old_text))
            {
                message.push('\n');
                message.push_str(&hint);
            }
        }
        return done(failed(
            message,
            json!({ "code": "file_modified_since_read" }),
        ));
    }
    let before = match codec::decode_text(&bytes, &binding) {
        Ok(text) => text,
        Err(error) => return done(error.into_result()),
    };
    let old_total_lines = written_lines(&before);
    let eol = match binding.eol {
        Eol::None => Eol::Lf,
        eol => eol,
    };
    let mut current = before.clone();
    let mut count = 0usize;
    let mut recovery = None;
    for (index, op) in input.ops.iter().enumerate() {
        match replace(&current, op, eol) {
            Ok(replaced) => {
                count += replaced.count;
                if recovery.is_none() {
                    recovery = replaced.recovery;
                }
                current = replaced.content;
            }
            Err(result) => {
                let result = if input.batch {
                    let mut extra_failures: Vec<(usize, String)> = Vec::new();
                    for (other_idx, other_op) in input.ops.iter().enumerate().skip(index + 1) {
                        if extra_failures.len() >= 2 {
                            break;
                        }
                        if let Err(other_err) = replace(&before, other_op, eol) {
                            let brief = match &other_err.content {
                                ToolContent::Text(msg) => {
                                    msg.lines().next().unwrap_or(msg).chars().take(180).collect()
                                }
                                ToolContent::Blocks(_) => "failed precheck against disk".into(),
                            };
                            extra_failures.push((other_idx, brief));
                        }
                    }
                    with_batch_index(result, index, &extra_failures)
                } else {
                    result
                };
                return done(result);
            }
        }
    }
    let after = current;
    Cancelled::check(cancel)?;
    let before_lf = to_lf(&before);
    let after_lf = to_lf(&after);
    let (prefix_lines, suffix_lines) = unchanged_line_bounds(&before_lf, &after_lf);
    let diff_omitted = before.len().max(after.len()) > EDIT_DIFF_SOURCE_MAX_BYTES;
    let diff = if !diff_omitted {
        unified_diff(&before_lf, &after_lf)
    } else {
        String::new()
    };
    let written = match codec::encode_text(&after, &binding) {
        Ok(bytes) => bytes,
        Err(error) => return done(error.into_result()),
    };
    Ok(Ok(Prepared {
        display: display.clone(),
        original: limited.into_inner(),
        replaced: bytes,
        binding,
        after,
        written,
        count,
        edits_applied: input.batch.then_some(input.ops.len()),
        recovery,
        diff,
        diff_omitted,
        old_total_lines,
        prefix_lines,
        suffix_lines,
    }))
}

fn publish(
    path: &Path,
    prepared: Prepared,
    before: &Before,
    cancel: &CancellationToken,
    #[cfg(test)] hook: Option<super::CommitHook>,
) -> Result<(ToolResult, Option<Published>), Cancelled> {
    let Prepared {
        display,
        original,
        binding,
        after,
        written,
        count,
        edits_applied,
        recovery,
        diff,
        diff_omitted,
        old_total_lines,
        prefix_lines,
        suffix_lines,
        ..
    } = prepared;
    let old_revision = binding.raw_revision;
    let old_encoding = binding.encoding.clone();
    let exact = recovery.is_none();
    Cancelled::check(cancel)?;
    let raw_revision = revision(&written);
    if let Err(mut result) = write_target(
        path,
        &written,
        &display,
        Some(&original),
        &binding.raw_revision,
        cancel,
        #[cfg(test)]
        hook,
    )? {
        record_published(&mut result, before, &raw_revision);
        return Ok((result, None));
    }
    let binding = TextFileBinding {
        raw_revision,
        eol: codec::detect_eol(&after),
        ..binding
    };
    let total_lines = written_lines(&after);
    let text_chars = js_len(&after);
    let mut structured = json!({
        "path": display,
        "replacementCount": count,
        "revision": hex(&raw_revision),
        "encoding": codec::encoding_json(&binding.encoding),
        "encodingSource": codec::source_str(binding.encoding_source),
        "bom": codec::bom_str(binding.bom),
        "eol": codec::eol_str(binding.eol),
        "lines": total_lines,
        "textChars": text_chars,
        "diff": diff,
    });
    if let Some(edits_applied) = edits_applied {
        structured["editsApplied"] = json!(edits_applied);
    }
    if let Some(recovery) = recovery {
        structured["recovery"] = json!(recovery.code());
    }
    let (summary, summary_diff_truncated) =
        format_edit_summary(&display, recovery, total_lines, &diff);
    let diff_truncated = summary_diff_truncated || diff_omitted;
    if diff_truncated {
        structured["diffTruncated"] = json!(true);
    }
    let effect_path = path.to_string_lossy();
    let result = wrote(summary, structured, &effect_path, before);
    let stat = std::fs::metadata(path)
        .ok()
        .and_then(|metadata| FileStat::from_metadata(&metadata));
    Ok((
        result,
        Some(Published {
            binding,
            old_revision,
            old_encoding,
            old_total_lines,
            total_lines,
            prefix_lines,
            suffix_lines,
            exact,
            diff_truncated,
            stat,
        }),
    ))
}

/// `size` is a lower bound when the file grew while being read.
fn too_large(size: u64) -> ToolResult {
    failed(
        format!(
            "edit target file too large: file is {size} bytes, limit is {EDIT_TARGET_MAX_BYTES} bytes."
        ),
        json!({ "code": "edit_target_file_too_large", "bytes": size, "limit": EDIT_TARGET_MAX_BYTES }),
    )
}

pub(super) fn to_lf(text: &str) -> String {
    text.replace("\r\n", "\n")
}

fn to_crlf(text: &str) -> String {
    text.replace('\n', "\r\n")
}

fn no_change_error() -> ToolResult {
    failed(
        "oldText and newText are identical; no change needed.",
        json!({ "code": "no_change" }),
    )
}

fn format_edit_summary(
    display: &str,
    recovery: Option<Recovery>,
    total_lines: u64,
    diff: &str,
) -> (String, bool) {
    const MAX_DIFF_LINES: usize = 18;
    const MAX_DIFF_CHARS: usize = 1_200;
    let mut header = match recovery {
        Some(recovery) => format!("Edited {display} ({total_lines} lines). {}", recovery.note()),
        None => format!("Edited {display} ({total_lines} lines)"),
    };
    if diff.is_empty() {
        return (header, false);
    }
    let hunk_lines: Vec<&str> = diff
        .lines()
        .filter(|line| !line.starts_with("--- ") && !line.starts_with("+++ "))
        .collect();
    if hunk_lines.is_empty() {
        return (header, false);
    }
    let mut snippet = String::new();
    let mut emitted = 0usize;
    let mut truncated = false;
    for line in &hunk_lines {
        if emitted >= MAX_DIFF_LINES || snippet.len() + line.len() + 1 > MAX_DIFF_CHARS {
            let remaining = hunk_lines.len().saturating_sub(emitted);
            if remaining > 0 {
                snippet.push_str(&format!("\n... ({remaining} more diff lines)"));
                truncated = true;
            }
            break;
        }
        if !snippet.is_empty() {
            snippet.push('\n');
        }
        snippet.push_str(line);
        emitted += 1;
    }
    if !snippet.is_empty() {
        header.push('\n');
        header.push_str(&snippet);
    }
    (header, truncated)
}

fn with_batch_index(
    mut result: ToolResult,
    index: usize,
    extra_failures: &[(usize, String)],
) -> ToolResult {
    if let ToolContent::Text(text) = &mut result.content {
        *text = format!(
            "edit[{index}] failed (batch rolled back; file on disk is unchanged — line hints reflect prior edits 0..{index} in memory): {text}"
        );
        if !extra_failures.is_empty() {
            text.push_str("\nAdditional failing edits in this batch (checked against disk):");
            for (other_idx, brief) in extra_failures {
                text.push_str(&format!("\n- edit[{other_idx}]: {brief}"));
            }
        }
    }
    if let Some(structured) = result.structured_content.as_mut() {
        structured.insert("failedEditIndex".into(), json!(index));
        if !extra_failures.is_empty() {
            let mut indices = vec![index];
            indices.extend(extra_failures.iter().map(|(idx, _)| *idx));
            structured.insert("failedEditIndices".into(), json!(indices));
        }
    }
    result
}

fn line_number_at(text: &str, byte_offset: usize) -> usize {
    text.as_bytes()[..byte_offset.min(text.len())]
        .iter()
        .filter(|byte| **byte == b'\n')
        .count()
        + 1
}

fn match_locations(
    matched_in: &str,
    source_lines: &str,
    positions: impl IntoIterator<Item = usize>,
) -> Vec<(usize, String)> {
    let lines: Vec<&str> = source_lines.split('\n').collect();
    let collected: Vec<usize> = positions
        .into_iter()
        .take(MULTIPLE_MATCH_MAX_LOCATIONS)
        .collect();
    let with_context = collected.len() <= 5;
    collected
        .into_iter()
        .map(|position| {
            let line = line_number_at(matched_in, position);
            let idx = line.saturating_sub(1);
            let clip = |text: &str| {
                text.chars()
                    .take(MULTIPLE_MATCH_PREVIEW_CHARS)
                    .collect::<String>()
            };
            let current = lines.get(idx).map(|text| clip(text)).unwrap_or_default();
            if !with_context {
                return (line, current);
            }
            let mut block = Vec::with_capacity(3);
            if idx > 0
                && let Some(prev) = lines.get(idx - 1)
            {
                block.push(format!("{}: {}", line - 1, clip(prev)));
            }
            block.push(format!("> {line}: {current}"));
            if let Some(next) = lines.get(idx + 1) {
                block.push(format!("{}: {}", line + 1, clip(next)));
            }
            (line, block.join("\n    "))
        })
        .collect()
}

fn multiple_matches(matches: usize, locations: &[(usize, String)]) -> ToolResult {
    let listed = locations
        .iter()
        .take(MULTIPLE_MATCH_MAX_LOCATIONS)
        .map(|(line, _)| line.to_string())
        .collect::<Vec<_>>();
    let mut message = if listed.is_empty() {
        format!("oldText matched {matches} times")
    } else {
        format!(
            "oldText matched {matches} times (at lines {}).",
            listed.join(", ")
        )
    };
    if listed.is_empty() {
        message.push('.');
    }
    message.push_str(
        " Provide more surrounding context to make oldText unique, or set replaceAll to true:",
    );
    for (line, preview) in locations.iter().take(MULTIPLE_MATCH_MAX_LOCATIONS) {
        message.push_str(&format!("\n  {line}: {preview}"));
    }
    let lines = locations
        .iter()
        .take(MULTIPLE_MATCH_MAX_LOCATIONS)
        .map(|(line, _)| *line)
        .collect::<Vec<_>>();
    failed(
        message,
        json!({ "code": "multiple_matches", "matches": matches, "lines": lines }),
    )
}

/// How `oldText` was located after it did not match as given.
#[derive(Clone, Copy)]
enum Recovery {
    LineNumbers,
    Escapes,
    LineWhitespace {
        start: usize,
        end: usize,
        reindented: bool,
    },
}

impl Recovery {
    fn code(self) -> &'static str {
        match self {
            Self::LineNumbers => "line_numbers",
            Self::Escapes => "escapes",
            Self::LineWhitespace { .. } => "line_whitespace",
        }
    }

    fn note(self) -> String {
        match self {
            Self::LineNumbers => {
                "oldText matched after removing the line numbers read adds.".to_owned()
            }
            Self::Escapes => {
                "oldText matched after unescaping it; newText was unescaped the same way."
                    .to_owned()
            }
            Self::LineWhitespace {
                start,
                end,
                reindented,
            } => format!(
                "oldText matched lines {start}-{end} ignoring each line's surrounding whitespace{}.",
                if reindented {
                    "; newText was re-indented to those lines"
                } else {
                    ""
                }
            ),
        }
    }
}

struct Replaced {
    content: String,
    count: usize,
    recovery: Option<Recovery>,
}

/// As given first; then, only when that finds nothing, the mistakes a model
/// makes copying text: `read`'s line numbers, one level of escaping, and each
/// line's surrounding whitespace. A recovered match must be as unique as an
/// exact one, and the result says which recovery located it.
fn replace(file: &str, op: &EditOp, eol: Eol) -> Result<Replaced, ToolResult> {
    let lf_file = to_lf(file);
    let lf_old = to_lf(&op.old_text);
    let lf_new = to_lf(&op.new_text);
    let replace_all = op.replace_all;
    let replaced = |found: Option<(String, usize)>, recovery| {
        found.map(|(content, count)| Replaced {
            content,
            count,
            recovery,
        })
    };
    if let Some(found) = replaced(
        replace_text(file, &lf_file, &lf_old, &lf_new, replace_all, eol)?,
        None,
    ) {
        return Ok(found);
    }
    if let Some(old) = without_line_numbers(&lf_old) {
        let new = without_line_numbers(&lf_new).unwrap_or_else(|| lf_new.clone());
        let found = replace_text(file, &lf_file, &old, &new, replace_all, eol)?;
        if let Some(found) = replaced(found, Some(Recovery::LineNumbers)) {
            return changed(file, found);
        }
        if !replace_all
            && let Some(mut found) = replace_line_block(file, &lf_file, &old, &new, eol)?
        {
            found.recovery = Some(Recovery::LineNumbers);
            return changed(file, found);
        }
    }
    if let Some(old) = unescaped(&lf_old) {
        let new = unescaped(&lf_new).unwrap_or_else(|| lf_new.clone());
        let found = replace_text(file, &lf_file, &old, &new, replace_all, eol)?;
        if let Some(found) = replaced(found, Some(Recovery::Escapes)) {
            return changed(file, found);
        }
        if !replace_all
            && let Some(mut found) = replace_line_block(file, &lf_file, &old, &new, eol)?
        {
            found.recovery = Some(Recovery::Escapes);
            return changed(file, found);
        }
    }
    if !replace_all && let Some(found) = replace_line_block(file, &lf_file, &lf_old, &lf_new, eol)?
    {
        return changed(file, found);
    }
    Err(not_found(&lf_file, &lf_old))
}

/// A recovered `oldText` can already read as `newText`: a model re-indenting a
/// block it copied without its indentation, say.
fn changed(file: &str, replaced: Replaced) -> Result<Replaced, ToolResult> {
    if replaced.content == file {
        return Err(failed(
            "The target text already reads as newText; no change needed.",
            json!({ "code": "no_change" }),
        ));
    }
    Ok(replaced)
}

/// Exact match in LF space first, then the Unicode/trailing-whitespace
/// fallback. `eol` is never `None` here.
///
/// `newText` is always inserted literally. TS single replacement goes through
/// JS `String.replace`, which expands `$&`, `$$`, `` $` `` and `$'` in the
/// replacement, while its `replaceAll` and fuzzy paths do not; that is a JS
/// API accident, not a tool contract, and it corrupts code that contains
/// `$$` or `$&` (shell, PHP, regex docs), so Rust keeps every path literal.
fn replace_text(
    file: &str,
    lf_file: &str,
    lf_old: &str,
    lf_new: &str,
    replace_all: bool,
    eol: Eol,
) -> Result<Option<(String, usize)>, ToolResult> {
    if lf_old.is_empty() {
        return Ok(None);
    }
    let exact = lf_file.matches(lf_old).count();
    if exact > 0 {
        if !replace_all && exact > 1 {
            let locations = match_locations(
                lf_file,
                lf_file,
                lf_file.match_indices(lf_old).map(|(position, _)| position),
            );
            return Err(multiple_matches(exact, &locations));
        }
        let limit = if replace_all { usize::MAX } else { 1 };
        let content = match eol {
            Eol::Mixed => replace_lf_matches_in_raw(file, lf_old, lf_new, replace_all),
            Eol::Crlf => to_crlf(&lf_file.replacen(lf_old, lf_new, limit)),
            _ => lf_file.replacen(lf_old, lf_new, limit),
        };
        return Ok(Some((content, if replace_all { exact } else { 1 })));
    }

    let normalized_file = normalize(lf_file);
    let normalized_old = normalize(lf_old);
    let matches = if normalized_old.is_empty() {
        0
    } else {
        normalized_file.matches(normalized_old.as_str()).count()
    };
    if matches > 0 {
        if !replace_all && matches > 1 {
            let locations = match_locations(
                &normalized_file,
                lf_file,
                normalized_file
                    .match_indices(normalized_old.as_str())
                    .map(|(position, _)| position),
            );
            return Err(multiple_matches(matches, &locations));
        }
        let content = replace_by_normalized_positions(
            file,
            &normalized_file,
            &normalized_old,
            lf_new,
            replace_all,
            eol,
        );
        return Ok(Some((content, if replace_all { matches } else { 1 })));
    }
    Ok(None)
}

/// `text` without a line-number prefix, when every non-blank line carries one:
/// `read`'s `<n><tab>`, `cat -n`'s padded form, or `<n>: `.
fn without_line_numbers(lf_text: &str) -> Option<String> {
    let lines = lf_text
        .split('\n')
        .map(|line| {
            if line.trim().is_empty() {
                return Some(line);
            }
            let digits = line.trim_start_matches(' ');
            let rest = digits.trim_start_matches(|c: char| c.is_ascii_digit());
            (rest.len() < digits.len())
                .then(|| rest.strip_prefix('\t').or_else(|| rest.strip_prefix(": ")))
                .flatten()
        })
        .collect::<Option<Vec<_>>>()?;
    let stripped = lines.join("\n");
    (!stripped.is_empty() && stripped != lf_text).then_some(stripped)
}

/// `text` with one level of backslash escaping undone, when it has any: a
/// tool-call argument encoded twice carries `\n` and `\"` as two characters.
fn unescaped(lf_text: &str) -> Option<String> {
    let mut result = String::with_capacity(lf_text.len());
    let mut chars = lf_text.chars().peekable();
    while let Some(c) = chars.next() {
        let unescaped = (c == '\\')
            .then(|| chars.peek().copied())
            .flatten()
            .and_then(|next| match next {
                'n' => Some('\n'),
                't' => Some('\t'),
                'r' => Some('\r'),
                '"' | '\'' | '`' | '\\' | '$' => Some(next),
                _ => None,
            });
        match unescaped {
            Some(unescaped) => {
                chars.next();
                result.push(unescaped);
            }
            None => result.push(c),
        }
    }
    (result != lf_text).then(|| to_lf(&result))
}

fn normalized_line(line: &str) -> String {
    line.chars().map(normalize_char).collect::<String>()
}

/// The one block of whole lines that matches `oldText` once each line's
/// surrounding whitespace is ignored. A block that differs from `oldText` by a
/// uniform indentation shift takes `newText` with that shift applied.
fn replace_line_block(
    file: &str,
    lf_file: &str,
    lf_old: &str,
    lf_new: &str,
    eol: Eol,
) -> Result<Option<Replaced>, ToolResult> {
    let old_lines: Vec<&str> = lf_old
        .strip_suffix('\n')
        .unwrap_or(lf_old)
        .split('\n')
        .collect();
    if old_lines.iter().all(|line| line.trim().is_empty()) {
        return Ok(None);
    }
    let wanted: Vec<String> = old_lines
        .iter()
        .map(|line| normalized_line(line).trim().to_owned())
        .collect();
    let lines: Vec<&str> = lf_file.split('\n').collect();
    let have: Vec<String> = lines
        .iter()
        .map(|line| normalized_line(line).trim().to_owned())
        .collect();
    let starts: Vec<usize> = have
        .windows(wanted.len())
        .enumerate()
        .filter(|(_, window)| *window == wanted.as_slice())
        .map(|(start, _)| start)
        .collect();
    let start = match starts.as_slice() {
        [] => return Ok(None),
        [start] => *start,
        _ => {
            let locations = starts
                .iter()
                .take(MULTIPLE_MATCH_MAX_LOCATIONS)
                .map(|start| {
                    let preview = lines
                        .get(*start)
                        .map(|text| {
                            text.chars()
                                .take(MULTIPLE_MATCH_PREVIEW_CHARS)
                                .collect::<String>()
                        })
                        .unwrap_or_default();
                    (start + 1, preview)
                })
                .collect::<Vec<_>>();
            return Err(multiple_matches(starts.len(), &locations));
        }
    };
    let block = &lines[start..start + wanted.len()];
    let lf_start: usize = lines[..start].iter().map(|line| line.len() + 1).sum();
    let mut lf_end = lf_start + block.join("\n").len();
    let reindented = reindent(lf_new, &old_lines, block);
    // Guard against silently corrupting indentation (e.g. Tab vs Space or 2 vs 4
    // spaces in Python/YAML/Makefile/Go) when leading whitespace differed and
    // no safe indentation mapping succeeded. Allow pure deletions (`lf_new.is_empty()`).
    if reindented.is_none() && !lf_new.is_empty() {
        let old_leading_differs = old_lines.iter().zip(block).any(|(old_l, blk_l)| {
            !old_l.trim().is_empty() && leading_ws(old_l) != leading_ws(blk_l)
        });
        let new_lines: Vec<&str> = lf_new.split('\n').collect();
        let block_indent = common_indent(block);
        let block_uses_tabs = block
            .iter()
            .any(|line| !line.trim().is_empty() && leading_ws(line).contains('\t'));
        let block_uses_spaces = block
            .iter()
            .any(|line| !line.trim().is_empty() && leading_ws(line).contains(' '));
        let new_matches_block = common_indent(&new_lines) == block_indent
            && new_lines.iter().all(|line| {
                if line.trim().is_empty() {
                    return true;
                }
                let ws = leading_ws(line);
                if block_uses_tabs && !block_uses_spaces && ws.contains(' ') {
                    return false;
                }
                if block_uses_spaces && !block_uses_tabs && ws.contains('\t') {
                    return false;
                }
                true
            });
        if old_leading_differs && !new_matches_block {
            return Ok(None);
        }
    }
    let new_text = reindented.as_deref().unwrap_or(lf_new);
    // Only consume the trailing line-break after the matched block when the
    // replacement is a deletion or already carries its own trailing newline,
    // preventing accidentally concatenating the following line onto `new_text`.
    if lf_old.ends_with('\n')
        && lf_file[lf_end..].starts_with('\n')
        && (new_text.is_empty() || new_text.ends_with('\n'))
    {
        lf_end += 1;
    }
    let content = match eol {
        Eol::Mixed => {
            let view = LfView::new(file);
            let (raw_start, raw_end) = (view.boundaries[lf_start], view.boundaries[lf_end]);
            let local = apply_local_eol(new_text, file, raw_start, raw_end);
            let mut result = file.to_owned();
            result.replace_range(raw_start..raw_end, &local);
            result
        }
        _ => {
            let mut result = lf_file.to_owned();
            result.replace_range(lf_start..lf_end, new_text);
            if matches!(eol, Eol::Crlf) {
                to_crlf(&result)
            } else {
                result
            }
        }
    };
    Ok(Some(Replaced {
        content,
        count: 1,
        recovery: Some(Recovery::LineWhitespace {
            start: start + 1,
            end: start + wanted.len(),
            reindented: reindented.is_some(),
        }),
    }))
}

/// The leading whitespace every non-blank line shares.
fn common_indent<'a>(lines: &[&'a str]) -> &'a str {
    let mut lines = lines.iter().filter(|line| !line.trim().is_empty());
    let Some(first) = lines.next() else {
        return "";
    };
    let mut indent = &first[..first.len() - first.trim_start().len()];
    for line in lines {
        let shared = indent
            .char_indices()
            .zip(line.chars())
            .take_while(|((_, a), b)| a == b)
            .last()
            .map_or(0, |((index, a), _)| index + a.len_utf8());
        indent = &indent[..shared];
    }
    indent
}

fn leading_ws(line: &str) -> &str {
    &line[..line.len() - line.trim_start().len()]
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum IndentUnit {
    Tab,
    Spaces(usize),
}

impl IndentUnit {
    fn render(self, levels: usize) -> String {
        match self {
            Self::Tab => "\t".repeat(levels),
            Self::Spaces(width) => " ".repeat(width * levels),
        }
    }
}

fn indent_level(ws: &str, unit: IndentUnit) -> Option<usize> {
    match unit {
        IndentUnit::Tab => ws.bytes().all(|b| b == b'\t').then_some(ws.len()),
        IndentUnit::Spaces(width) => {
            (width > 0 && ws.bytes().all(|b| b == b' ') && ws.len().is_multiple_of(width))
                .then_some(ws.len() / width)
        }
    }
}

fn gcd_usize(mut a: usize, mut b: usize) -> usize {
    while b != 0 {
        let r = a % b;
        a = b;
        b = r;
    }
    a
}

/// Infers the space-indentation step exhibited by `new_lines` when it introduces
/// multiple space-only depths (e.g., 4-space base + 8-space child -> `Some(4)`).
fn inferred_new_space_step(new_lines: &[&str]) -> Option<usize> {
    let mut min_spaces: Option<usize> = None;
    let mut depths = Vec::new();
    for line in new_lines {
        if line.trim().is_empty() {
            continue;
        }
        let ws = leading_ws(line);
        if ws.contains('\t') {
            return None;
        }
        let n = ws.len();
        min_spaces = Some(min_spaces.map_or(n, |cur| cur.min(n)));
        depths.push(n);
    }
    let base = min_spaces?;
    let mut step = 0usize;
    for depth in depths {
        let delta = depth - base;
        if delta > 0 {
            step = if step == 0 {
                delta
            } else {
                gcd_usize(step, delta)
            };
        }
    }
    (step > 0).then_some(step)
}

/// Attempts proportional indentation mapping across styles (`Tab <-> 2/4/8 spaces`
/// or `2 spaces <-> 4 spaces`), preserving both base shift and nested child levels.
fn reindent_proportional(new_lines: &[&str], old: &[&str], block: &[&str]) -> Option<String> {
    const UNITS: [IndentUnit; 4] = [
        IndentUnit::Tab,
        IndentUnit::Spaces(2),
        IndentUnit::Spaces(4),
        IndentUnit::Spaces(8),
    ];
    let new_space_step = inferred_new_space_step(new_lines);
    // Pass 1 prefers zero level offset (`old_lvl == blk_lvl`, e.g. 8 spaces -> 2 tabs
    // via Spaces(4) rather than Spaces(2) with offset -2) so nested child lines keep
    // exact proportional indentation even when `old` only contains a single depth.
    // Pass 2 permits non-zero base shift only when `old` exhibits >= 2 distinct depths.
    for require_zero_offset in [true, false] {
        for old_unit in UNITS {
            for block_unit in UNITS {
                if old_unit == block_unit {
                    continue;
                }
                let mut offset: Option<isize> = None;
                let mut matched = true;
                let mut distinct_old_levels = std::collections::HashSet::new();
                let mut any_non_zero_indent = false;
                for (old_l, blk_l) in old.iter().zip(block) {
                    if old_l.trim().is_empty() {
                        continue;
                    }
                    let Some(old_lvl) = indent_level(leading_ws(old_l), old_unit) else {
                        matched = false;
                        break;
                    };
                    let Some(blk_lvl) = indent_level(leading_ws(blk_l), block_unit) else {
                        matched = false;
                        break;
                    };
                    distinct_old_levels.insert(old_lvl);
                    if old_lvl > 0 || blk_lvl > 0 {
                        any_non_zero_indent = true;
                    }
                    let diff = blk_lvl as isize - old_lvl as isize;
                    match offset {
                        None => offset = Some(diff),
                        Some(prev) if prev != diff => {
                            matched = false;
                            break;
                        }
                        _ => {}
                    }
                }
                let Some(level_offset) = offset else {
                    continue;
                };
                if !matched || !any_non_zero_indent {
                    continue;
                }
                if require_zero_offset {
                    if level_offset != 0 {
                        continue;
                    }
                } else if level_offset == 0 || distinct_old_levels.len() < 2 {
                    continue;
                }
                // When `old` has only a single depth and `new_lines` introduces
                // deeper space-indented lines, require `old_unit` to match the
                // inferred step in `new_lines` so e.g. 4-space base + 8-space
                // child is not misread as `Spaces(2)` (which would double child
                // tab counts).
                if distinct_old_levels.len() < 2
                    && let IndentUnit::Spaces(width) = old_unit
                    && let Some(step) = new_space_step
                    && matches!(step, 2 | 4 | 8)
                    && width != step
                {
                    continue;
                }
                let mut out = Vec::with_capacity(new_lines.len());
                let mut valid = true;
                for line in new_lines {
                    if line.trim().is_empty() {
                        out.push((*line).to_owned());
                        continue;
                    }
                    let ws = leading_ws(line);
                    let Some(old_lvl) = indent_level(ws, old_unit) else {
                        valid = false;
                        break;
                    };
                    let target_lvl = old_lvl as isize + level_offset;
                    if target_lvl < 0 {
                        valid = false;
                        break;
                    }
                    let rest = &line[ws.len()..];
                    out.push(format!("{}{rest}", block_unit.render(target_lvl as usize)));
                }
                if valid {
                    return Some(out.join("\n"));
                }
            }
        }
    }
    None
}

/// `new_text` moved by the indentation shift between `old` and `block`, when
/// every line of the block shows that same shift or a consistent proportional
/// style mapping (e.g. tabs vs spaces, 2-space vs 4-space).
fn reindent(new_text: &str, old: &[&str], block: &[&str]) -> Option<String> {
    let (old_indent, block_indent) = (common_indent(old), common_indent(block));
    let new_lines: Vec<&str> = new_text.split('\n').collect();
    if old
        .iter()
        .zip(block)
        .all(|(o, b)| o.trim().is_empty() || leading_ws(o) == leading_ws(b))
    {
        return None;
    }
    let style_differs = old_indent.contains('\t') != block_indent.contains('\t');
    let has_deeper_new_lines = new_lines.iter().any(|line| {
        !line.trim().is_empty() && leading_ws(line).len() > old_indent.len()
    });
    if style_differs && has_deeper_new_lines {
        return reindent_proportional(&new_lines, old, block);
    }
    let shifted = |line: &str, indent: &str| {
        normalized_line(line.strip_prefix(indent).unwrap_or(line))
            .trim_end()
            .to_owned()
    };
    let uniform = old_indent != block_indent
        && old.iter().zip(block).all(|(old, block)| {
            old.trim().is_empty() || shifted(old, old_indent) == shifted(block, block_indent)
        });
    if uniform {
        if common_indent(&new_lines) == block_indent {
            return None;
        }
        if !new_lines
            .iter()
            .all(|line| line.trim().is_empty() || line.strip_prefix(old_indent).is_some())
        {
            return None;
        }
        return Some(
            new_lines
                .iter()
                .map(|line| match line.strip_prefix(old_indent) {
                    Some(rest) if !line.trim().is_empty() => format!("{block_indent}{rest}"),
                    _ => (*line).to_owned(),
                })
                .collect::<Vec<_>>()
                .join("\n"),
        );
    }
    if common_indent(&new_lines) == block_indent
        && !block_indent.is_empty()
        && new_lines.iter().all(|line| {
            line.trim().is_empty()
                || (leading_ws(line).contains('\t') == block_indent.contains('\t'))
        })
    {
        return None;
    }
    reindent_proportional(&new_lines, old, block)
}

/// The not-found refusal, naming the lines that come closest so the model can
/// correct `oldText` from what the file holds now without guessing.
fn not_found(lf_file: &str, lf_old: &str) -> ToolResult {
    let mut message = "oldText was not found in the target file.".to_owned();
    if let Some(closest) = closest_lines(lf_file, lf_old) {
        message.push(' ');
        message.push_str(&closest);
    }
    failed(message, json!({ "code": "oldtext_not_found" }))
}

fn is_cjk(c: char) -> bool {
    matches!(
        c as u32,
        0x1100..=0x11FF
            | 0x3040..=0x30FF
            | 0x3130..=0x318F
            | 0x3400..=0x4DBF
            | 0x4E00..=0x9FFF
            | 0xAC00..=0xD7AF
            | 0xF900..=0xFAFF
            | 0x20000..=0x2A6DF
            | 0x2A700..=0x2EBEF
            | 0x2F800..=0x2FA1F
    )
}

/// Streams fuzzy-matching tokens of a line without heap allocation: ASCII
/// alphanumeric/underscore slices directly, plus CJK single chars and
/// adjacent bigrams via an 8-byte stack buffer.
fn visit_words(line: &str, mut visit: impl FnMut(&str)) {
    let mut word_start: Option<usize> = None;
    let mut prev_cjk: Option<char> = None;
    let mut pair_buf = [0u8; 8];
    let mut char_buf = [0u8; 4];
    for (byte_index, c) in line.char_indices() {
        if is_cjk(c) {
            if let Some(start) = word_start.take() {
                visit(&line[start..byte_index]);
            }
            let single = c.encode_utf8(&mut char_buf);
            visit(single);
            if let Some(prev) = prev_cjk {
                let first_len = prev.encode_utf8(&mut pair_buf[..4]).len();
                let second_len = c.encode_utf8(&mut pair_buf[first_len..]).len();
                if let Ok(pair) = std::str::from_utf8(&pair_buf[..first_len + second_len]) {
                    visit(pair);
                }
            }
            prev_cjk = Some(c);
        } else if c.is_alphanumeric() || c == '_' {
            prev_cjk = None;
            word_start.get_or_insert(byte_index);
        } else {
            prev_cjk = None;
            if let Some(start) = word_start.take() {
                visit(&line[start..byte_index]);
            }
        }
    }
    if let Some(start) = word_start {
        visit(&line[start..]);
    }
}

/// The lines around the file block sharing the most words with `oldText`.
fn closest_lines(lf_file: &str, lf_old: &str) -> Option<String> {
    let lines: Vec<&str> = lf_file.split('\n').collect();
    if lines.len() > CLOSEST_MAX_FILE_LINES {
        return None;
    }
    let old_lines: Vec<&str> = lf_old.trim_end_matches('\n').split('\n').collect();
    let mut anchors: Vec<(usize, HashSet<String>)> = old_lines
        .iter()
        .enumerate()
        .filter_map(|(index, line)| {
            let mut set = HashSet::new();
            visit_words(line, |token| {
                if !set.contains(token) {
                    set.insert(token.to_owned());
                }
            });
            (!set.is_empty()).then_some((index, set))
        })
        .collect();
    if anchors.is_empty() {
        return None;
    }
    anchors.sort_by(|left, right| {
        right
            .1
            .len()
            .cmp(&left.1.len())
            .then_with(|| left.0.cmp(&right.0))
    });
    anchors.truncate(3);
    let start = match closest_window_start(&lines, &anchors) {
        Some(start) => start,
        None if lines.len() <= 2_000 => {
            let lower_file = lf_file.to_ascii_lowercase();
            let lower_lines: Vec<&str> = lower_file.split('\n').collect();
            let lower_anchors: Vec<(usize, HashSet<String>)> = anchors
                .iter()
                .map(|(idx, set)| {
                    (
                        *idx,
                        set.iter().map(|token| token.to_ascii_lowercase()).collect(),
                    )
                })
                .collect();
            closest_window_start(&lower_lines, &lower_anchors)?
        }
        None => return None,
    };
    let block_end = (start + old_lines.len()).min(lines.len());
    let context_start = start.saturating_sub(CLOSEST_CONTEXT_LINES);
    let context_end = (block_end + CLOSEST_CONTEXT_LINES).min(lines.len());
    let diff_offset = old_lines.iter().enumerate().find_map(|(offset, expected)| {
        let actual = lines.get(start + offset).copied().unwrap_or("");
        (*expected != actual).then_some(offset)
    });
    let (show_start, show_end) = match diff_offset {
        Some(offset) if start + offset >= context_start + CLOSEST_MAX_LINES => {
            let center = (start + offset).min(lines.len().saturating_sub(1));
            let s = center.saturating_sub(CLOSEST_MAX_LINES / 2);
            let e = (s + CLOSEST_MAX_LINES).min(lines.len());
            (s, e)
        }
        _ => (context_start, (context_start + CLOSEST_MAX_LINES).min(context_end)),
    };
    let shown = lines[show_start..show_end]
        .iter()
        .enumerate()
        .map(|(index, line)| {
            let line: String = line.chars().take(CLOSEST_MAX_LINE_CHARS).collect();
            format!("{}\t{line}", show_start + index + 1)
        })
        .collect::<Vec<_>>()
        .join("\n");
    let difference = first_difference_hint(&lines, start, &old_lines).unwrap_or_default();
    Some(format!(
        "The closest text is at line {}; derive oldText from it:\n{shown}{difference}",
        start + 1
    ))
}

fn shared_words_indexed(
    line: &str,
    indexed: &std::collections::HashMap<&str, usize>,
    seen: &mut Vec<bool>,
) -> usize {
    seen.clear();
    seen.resize(indexed.len(), false);
    let mut score = 0usize;
    visit_words(line, |token| {
        if let Some(&slot) = indexed.get(token)
            && !seen[slot]
        {
            seen[slot] = true;
            score += 1;
        }
    });
    score
}

fn closest_window_start(lines: &[&str], anchors: &[(usize, HashSet<String>)]) -> Option<usize> {
    // Map each distinct token across the top-3 anchors to a compact slot id so
    // the file scan visits every line once with zero per-line heap allocations.
    let mut token_ids: std::collections::HashMap<&str, (usize, u8)> =
        std::collections::HashMap::new();
    let mut anchor_maps: Vec<(usize, std::collections::HashMap<&str, usize>)> =
        Vec::with_capacity(anchors.len());
    for (anchor_pos, (anchor_index, anchor_words)) in anchors.iter().enumerate() {
        let bit = 1u8 << anchor_pos;
        let mut map = std::collections::HashMap::with_capacity(anchor_words.len());
        for (slot, word) in anchor_words.iter().enumerate() {
            map.insert(word.as_str(), slot);
            let next_id = token_ids.len();
            let entry = token_ids.entry(word.as_str()).or_insert((next_id, 0));
            entry.1 |= bit;
        }
        anchor_maps.push((*anchor_index, map));
    }
    let mut seen = vec![0u32; token_ids.len()];
    let mut generation = 0u32;
    let mut candidates: std::collections::HashMap<usize, usize> = std::collections::HashMap::new();
    for (line_index, line) in lines.iter().enumerate() {
        generation = generation.wrapping_add(1);
        if generation == 0 {
            seen.fill(0);
            generation = 1;
        }
        let mut scores = [0usize; 3];
        visit_words(line, |token| {
            if let Some(&(id, mask)) = token_ids.get(token)
                && seen[id] != generation
            {
                seen[id] = generation;
                for (pos, score) in scores.iter_mut().enumerate().take(anchors.len()) {
                    if (mask & (1u8 << pos)) != 0 {
                        *score += 1;
                    }
                }
            }
        });
        for (pos, (anchor_index, _)) in anchor_maps.iter().enumerate() {
            let score = scores[pos];
            if score == 0 {
                continue;
            }
            let start = line_index.saturating_sub(*anchor_index);
            *candidates.entry(start).or_default() += score;
        }
    }
    let mut starts: Vec<(usize, usize)> = candidates.into_iter().collect();
    starts.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    starts.truncate(CLOSEST_CANDIDATE_LIMIT);
    let mut scratch = Vec::new();
    let mut best: Option<(usize, usize)> = None;
    for (start, _) in starts {
        let mut score = 0usize;
        for (anchor_index, map) in &anchor_maps {
            if let Some(file_line) = lines.get(start + *anchor_index) {
                score += shared_words_indexed(file_line, map, &mut scratch);
            }
        }
        match best {
            Some((best_score, best_start))
                if score < best_score || (score == best_score && start >= best_start) => {}
            _ => best = Some((score, start)),
        }
    }
    let (score, start) = best?;
    let anchored = anchor_maps.iter().any(|(anchor_index, map)| {
        lines.get(start + *anchor_index).is_some_and(|line| {
            shared_words_indexed(line, map, &mut scratch) * 2 >= map.len().max(1)
        })
    });
    let total: usize = anchors.iter().map(|(_, words)| words.len()).sum();
    if !anchored && score * 2 < total {
        return None;
    }
    Some(start)
}

fn first_difference_hint(lines: &[&str], start: usize, old_lines: &[&str]) -> Option<String> {
    let (offset, expected, actual) =
        old_lines
            .iter()
            .enumerate()
            .find_map(|(offset, expected)| {
                let actual = lines.get(start + offset).copied().unwrap_or("");
                (*expected != actual).then_some((offset, *expected, actual))
            })?;
    let line_number = start + offset + 1;
    let (expected_indent, actual_indent) = (leading_indent(expected), leading_indent(actual));
    let note = if expected_indent == actual_indent {
        ""
    } else if expected_indent.contains('\t') != actual_indent.contains('\t') {
        " (tabs vs spaces)"
    } else {
        " (indentation shift)"
    };
    let preview = |line: &str| {
        let line: String = line.chars().take(CLOSEST_MAX_LINE_CHARS).collect();
        if line.is_empty() {
            "<empty line>".to_owned()
        } else {
            line
        }
    };
    let actual = if actual.is_empty() && lines.get(start + offset).is_none() {
        "<end of file>".to_owned()
    } else {
        preview(actual)
    };
    Some(format!(
        "\nFirst difference at line {line_number}{note}:\n- expected (line {line_number}): {}\n+ actual (line {line_number}): {actual}",
        preview(expected)
    ))
}

fn leading_indent(line: &str) -> &str {
    &line[..line.len() - line.trim_start().len()]
}

/// Smart quotes, Unicode dashes and special spaces map to ASCII one char to
/// one char, so positions within a line carry over by char index.
fn normalize_char(c: char) -> char {
    match c {
        '\u{2018}' | '\u{2019}' | '\u{201A}' | '\u{201B}' => '\'',
        '\u{201C}' | '\u{201D}' | '\u{201E}' | '\u{201F}' => '"',
        '\u{2012}' | '\u{2013}' | '\u{2014}' | '\u{2015}' | '\u{2212}' => '-',
        '\u{00A0}' | '\u{2002}'..='\u{200A}' | '\u{202F}' | '\u{205F}' => ' ',
        c => c,
    }
}

/// Unicode normalization plus per-line trailing space/tab trim.
fn normalize(lf_text: &str) -> String {
    lf_text
        .split('\n')
        .map(|line| {
            line.chars()
                .map(normalize_char)
                .collect::<String>()
                .trim_end_matches([' ', '\t'])
                .to_owned()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn match_positions(haystack: &str, needle: &str, all: bool) -> Vec<usize> {
    let positions = haystack.match_indices(needle).map(|(index, _)| index);
    if all {
        positions.collect()
    } else {
        positions.take(1).collect()
    }
}

fn replace_by_normalized_positions(
    file: &str,
    normalized_file: &str,
    normalized_old: &str,
    new_text: &str,
    replace_all: bool,
    eol: Eol,
) -> String {
    let lf_file = to_lf(file);
    let lf_lines: Vec<&str> = lf_file.split('\n').collect();
    let norm_lines: Vec<&str> = normalized_file.split('\n').collect();
    let starts = |lines: &[&str]| {
        let mut offset = 0;
        lines
            .iter()
            .map(|line| {
                let start = offset;
                offset += line.len() + 1;
                start
            })
            .collect::<Vec<_>>()
    };
    let (lf_starts, norm_starts) = (starts(&lf_lines), starts(&norm_lines));
    let to_lf_offset = |position: usize| {
        let line = norm_starts.partition_point(|start| *start <= position) - 1;
        let within = position - norm_starts[line];
        let (norm_line, lf_line) = (norm_lines[line], lf_lines[line]);
        if within >= norm_line.len() {
            return lf_starts[line] + lf_line.len() + (within - norm_line.len());
        }
        let chars = norm_line[..within].chars().count();
        lf_starts[line]
            + lf_line
                .char_indices()
                .nth(chars)
                .map_or(lf_line.len(), |(index, _)| index)
    };
    let view = matches!(eol, Eol::Mixed).then(|| LfView::new(file));
    let mut result = if view.is_some() {
        file.to_owned()
    } else {
        lf_file.clone()
    };
    for position in match_positions(normalized_file, normalized_old, replace_all)
        .into_iter()
        .rev()
    {
        let lf_start = to_lf_offset(position);
        let lf_end = to_lf_offset(position + normalized_old.len());
        match &view {
            Some(view) => {
                let (raw_start, raw_end) = (view.boundaries[lf_start], view.boundaries[lf_end]);
                let local = apply_local_eol(new_text, file, raw_start, raw_end);
                result.replace_range(raw_start..raw_end, &local);
            }
            None => result.replace_range(lf_start..lf_end, new_text),
        }
    }
    if matches!(eol, Eol::Crlf) {
        to_crlf(&result)
    } else {
        result
    }
}

/// Mixed-EOL files are edited in the raw text so untouched line endings keep
/// their bytes.
fn replace_lf_matches_in_raw(raw: &str, lf_old: &str, lf_new: &str, replace_all: bool) -> String {
    let view = LfView::new(raw);
    let mut result = raw.to_owned();
    for position in match_positions(&view.text, lf_old, replace_all)
        .into_iter()
        .rev()
    {
        let (raw_start, raw_end) = (
            view.boundaries[position],
            view.boundaries[position + lf_old.len()],
        );
        let replacement = apply_local_eol(lf_new, raw, raw_start, raw_end);
        result.replace_range(raw_start..raw_end, &replacement);
    }
    result
}

/// LF view of raw text with each LF byte offset mapped to its raw offset.
struct LfView {
    text: String,
    boundaries: Vec<usize>,
}
impl LfView {
    fn new(raw: &str) -> Self {
        let bytes = raw.as_bytes();
        let mut text = Vec::with_capacity(bytes.len());
        let mut boundaries = vec![0];
        let mut index = 0;
        while index < bytes.len() {
            if bytes[index] == b'\r' && bytes.get(index + 1) == Some(&b'\n') {
                text.push(b'\n');
                index += 2;
            } else {
                text.push(bytes[index]);
                index += 1;
            }
            boundaries.push(index);
        }
        Self {
            text: String::from_utf8(text).expect("CRLF folding keeps UTF-8 valid"),
            boundaries,
        }
    }
}

/// New line breaks follow the matched region's style, else the nearest one.
fn apply_local_eol(replacement: &str, raw: &str, start: usize, end: usize) -> String {
    match detect_local_eol(&raw[start..end]).or_else(|| nearest_eol(raw, start, end)) {
        Some(Eol::Crlf) => to_crlf(&to_lf(replacement)),
        Some(_) => to_lf(replacement),
        None => replacement.to_owned(),
    }
}

fn eol_at(bytes: &[u8], newline: usize) -> Eol {
    if newline > 0 && bytes[newline - 1] == b'\r' {
        Eol::Crlf
    } else {
        Eol::Lf
    }
}

fn detect_local_eol(text: &str) -> Option<Eol> {
    let newline = text.find('\n')?;
    Some(eol_at(text.as_bytes(), newline))
}

fn nearest_eol(text: &str, start: usize, end: usize) -> Option<Eol> {
    let bytes = text.as_bytes();
    let before_end = (start.saturating_sub(1) + 1).min(bytes.len());
    let previous = bytes[..before_end].iter().rposition(|byte| *byte == b'\n');
    let next = bytes
        .get(end..)
        .and_then(|rest| rest.iter().position(|byte| *byte == b'\n'))
        .map(|index| index + end);
    let chosen = match (previous, next) {
        (None, None) => return None,
        (None, Some(next)) => next,
        (Some(previous), None) => previous,
        (Some(previous), Some(next)) => {
            if start as isize - previous as isize <= (next - end) as isize {
                previous
            } else {
                next
            }
        }
    };
    Some(eol_at(bytes, chosen))
}

/// Appends one line to a capped diff, truncating it on a character boundary
/// when it does not fit. Returns `false` once the cap is reached.
fn append_diff_line(output: &mut String, line: &str) -> bool {
    if output.len() >= EDIT_DIFF_MAX_BYTES {
        return false;
    }
    let separator = usize::from(!output.is_empty());
    if output.len() + separator + line.len() <= EDIT_DIFF_MAX_BYTES {
        if separator == 1 {
            output.push('\n');
        }
        output.push_str(line);
        return true;
    }
    let mut remaining = EDIT_DIFF_MAX_BYTES - output.len();
    if separator == 1 {
        output.push('\n');
        remaining -= 1;
    }
    let mut end = remaining.min(line.len());
    while end > 0 && !line.is_char_boundary(end) {
        end -= 1;
    }
    output.push_str(&line[..end]);
    false
}

/// Display-only unified diff hunks in LF space.
pub(super) fn unified_diff(before: &str, after: &str) -> String {
    let diff = similar::TextDiff::from_lines(before, after);
    let mut output = String::new();
    'hunks: for hunk in diff
        .unified_diff()
        .context_radius(EDIT_DIFF_CONTEXT)
        .iter_hunks()
    {
        let ops = hunk.ops();
        let (Some(first), Some(last)) = (ops.first(), ops.last()) else {
            continue;
        };
        let range = |start: usize, end: usize| {
            let len = end - start;
            format!("{},{len}", if len == 0 { start } else { start + 1 })
        };
        let header = format!(
            "@@ -{} +{} @@",
            range(first.old_range().start, last.old_range().end),
            range(first.new_range().start, last.new_range().end),
        );
        if !append_diff_line(&mut output, &header) {
            break 'hunks;
        }
        for change in hunk.iter_changes() {
            let sign = match change.tag() {
                similar::ChangeTag::Delete => '-',
                similar::ChangeTag::Insert => '+',
                similar::ChangeTag::Equal => ' ',
            };
            let value = change.value();
            let line = format!("{sign}{}", value.strip_suffix('\n').unwrap_or(value));
            if !append_diff_line(&mut output, &line) {
                break 'hunks;
            }
        }
    }
    output
}
