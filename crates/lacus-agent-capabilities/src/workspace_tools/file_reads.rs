//! Branch-level record of the text files this branch has read.
//!
//! A binding is what the model has seen of a file on this branch: its raw
//! byte revision and the text format `read` resolved (ADR agent-019).
//! Overwriting an existing file requires a binding from this branch whose
//! operation is still in the model's context (#524).

use super::files::{requested_encoding_matches, resolve_path};
use crate::{history::chain_by_id_tail, host::HostError};
use lacus_agent_runtime::{
    Names, Timeline, TimelineQuery, TimelineQueryDirection, TimelineQueryOrderBy,
    TimelineQueryPredicate, TimelineQueryScope,
};
use lacus_agent_types::{ContextCompactionResult, EventKind, JsonObject, ToolResultData};
use rutis::Ctx;
use rutis::host::{BoxFuture, CtxHost, DynPlugin, Effect, Key, TypeKey};
use serde_json::Value;
use std::{
    collections::{HashMap, HashSet},
    num::NonZeroU64,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

/// How many compaction facts one page of the check reads.
const COMPACTION_PAGE: u64 = 8;
/// Events one page of the idle hydration scan keeps.
const HYDRATE_PAGE: u64 = 256;
/// Matches `read`'s inline threshold: an edit or write records a full-file
/// read window only while its text stayed inline.
const HYDRATE_INLINE_MAX_CHARS: u64 = 30_000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TextEncoding {
    Utf8,
    Utf16Le,
    Utf16Be,
    /// Only established by an explicit `read.encoding`; never guessed.
    Legacy {
        /// The requested name, lowercased, as echoed to the model.
        name: String,
        encoding: &'static encoding_rs::Encoding,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EncodingSource {
    Bom,
    User,
    Utf8Policy,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Bom {
    None,
    Utf8,
    Utf16Le,
    Utf16Be,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Eol {
    None,
    Lf,
    Crlf,
    Mixed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextFileBinding {
    /// SHA-256 of the raw file bytes.
    pub raw_revision: [u8; 32],
    pub encoding: TextEncoding,
    pub encoding_source: EncodingSource,
    pub bom: Bom,
    pub eol: Eol,
}

/// A file's metadata when a read established its binding, compared with the
/// metadata stat before a fast hit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct FileStat {
    pub(crate) len: u64,
    modified_secs: i64,
    modified_nanos: u32,
    #[cfg(unix)]
    dev: u64,
    #[cfg(unix)]
    ino: u64,
    #[cfg(unix)]
    ctime_secs: i64,
    #[cfg(unix)]
    ctime_nanos: u32,
    #[cfg(unix)]
    mode: u32,
}

impl FileStat {
    pub(crate) fn from_metadata(metadata: &std::fs::Metadata) -> Option<Self> {
        if !metadata.is_file() {
            return None;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            Some(Self {
                len: metadata.len(),
                modified_secs: metadata.mtime(),
                modified_nanos: u32::try_from(metadata.mtime_nsec()).ok()?,
                dev: metadata.dev(),
                ino: metadata.ino(),
                ctime_secs: metadata.ctime(),
                ctime_nanos: u32::try_from(metadata.ctime_nsec()).ok()?,
                mode: metadata.mode(),
            })
        }
        #[cfg(not(unix))]
        {
            let modified = metadata.modified().ok()?;
            let elapsed = modified.duration_since(std::time::UNIX_EPOCH).ok()?;
            Some(Self {
                len: metadata.len(),
                modified_secs: i64::try_from(elapsed.as_secs()).ok()?,
                modified_nanos: elapsed.subsec_nanos(),
            })
        }
    }

    /// A large file whose modification time is at least two seconds old can
    /// be trusted to match its cached binding (the racy-git rule).
    pub(crate) fn is_safe_for_fast_hit(&self) -> bool {
        #[cfg(not(unix))]
        const FAST_HIT_MIN_BYTES: u64 = 64 * 1024;
        const RACY_GIT_SECS: i64 = 2;
        #[cfg(not(unix))]
        if self.len < FAST_HIT_MIN_BYTES {
            return false;
        }
        let Ok(now) = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH) else {
            return false;
        };
        let Ok(now_secs) = i64::try_from(now.as_secs()) else {
            return false;
        };
        let Some(delta) = now_secs.checked_sub(self.modified_secs) else {
            return false;
        };
        delta > RACY_GIT_SECS
            || (delta == RACY_GIT_SECS && now.subsec_nanos() >= self.modified_nanos)
    }
}

/// One text window read while the file's raw revision held, with the
/// sequence the branch had reached when the read ran.
#[derive(Debug, Clone)]
pub(crate) struct ReadWindow {
    pub offset: u64,
    pub limit: u64,
    pub encoding: TextEncoding,
    pub established: u64,
    /// Whether the model saw explicit line numbers for this window (true for
    /// `read`, false for `write` and line-shifted post-edit suffixes).
    pub exact_line_numbers: bool,
    /// The tool calls whose results carry this window in the model's context.
    pub(crate) source_calls: Vec<String>,
}

/// A binding and the sequence the branch had reached when the operation that
/// established it ran.
#[derive(Debug, Clone)]
struct Binding {
    text: TextFileBinding,
    established: u64,
    windows: Vec<ReadWindow>,
    stat: Option<FileStat>,
    total_lines: Option<u64>,
}

/// What `write` may replace an existing file with.
#[derive(Debug)]
pub(crate) enum WriteBinding {
    /// No operation on this branch bound the file.
    None,
    /// The operation that bound the file was compacted out of the context.
    Compacted,
    /// The binding of an operation still in the model's context.
    Text(TextFileBinding),
}

struct State {
    bindings: HashMap<PathBuf, Binding>,
    superseded_calls: HashSet<String>,
    pruned_calls: HashSet<String>,
    /// Last externally-modified stat already reported to the model per path,
    /// preventing unrelated subsequent `exec` commands from re-reporting the
    /// same stale modification notice forever.
    reported_external_stats: HashMap<PathBuf, FileStat>,
    compaction_checked_seq: u64,
    latest_compaction: Option<(u64, Option<u64>)>,
    hydrated: bool,
}

impl State {
    /// Installs a binding, carrying windows and stats over only while the raw
    /// revision is unchanged; otherwise the replaced windows' calls become
    /// superseded.
    fn install_binding(&mut self, path: PathBuf, text: TextFileBinding, established: u64) {
        self.reported_external_stats.remove(&path);
        let previous = self.bindings.remove(&path);
        let (windows, stat, total_lines) = match previous {
            Some(binding) if binding.text.raw_revision == text.raw_revision => {
                (binding.windows, binding.stat, binding.total_lines)
            }
            Some(binding) => {
                for window in binding.windows {
                    self.superseded_calls.extend(window.source_calls);
                }
                (Vec::new(), None, None)
            }
            None => (Vec::new(), None, None),
        };
        self.bindings.insert(
            path,
            Binding {
                text,
                established,
                windows,
                stat,
                total_lines,
            },
        );
    }

    /// Adds a read window to the binding when its revision still matches.
    fn add_window(&mut self, path: &Path, raw_revision: &[u8; 32], window: ReadWindow) {
        let Some(binding) = self.bindings.get_mut(path) else {
            return;
        };
        if binding.text.raw_revision != *raw_revision {
            return;
        }
        let sources = window.source_calls.clone();
        binding.windows.push(window);
        if binding.windows.len() > 64 {
            binding.windows.remove(0);
        }
        for source in sources {
            self.superseded_calls.remove(&source);
        }
    }
}

/// Bindings keyed by canonical path; lives as long as the branch instance.
pub struct FileReads {
    timeline: Arc<Timeline>,
    state: Mutex<State>,
    hydration: tokio::sync::Mutex<()>,
}

impl FileReads {
    pub fn new(timeline: Arc<Timeline>) -> Self {
        Self {
            timeline,
            state: Mutex::new(State {
                bindings: HashMap::new(),
                superseded_calls: HashSet::new(),
                pruned_calls: HashSet::new(),
                reported_external_stats: HashMap::new(),
                compaction_checked_seq: 0,
                latest_compaction: None,
                hydrated: false,
            }),
            hydration: tokio::sync::Mutex::new(()),
        }
    }
    /// Restores this branch's bindings, windows and superseded calls from the
    /// persisted file tool results of the current compaction epoch once, when
    /// the in-memory state is empty after an idle unload or restart.
    pub(crate) async fn hydrate(&self, cwd: &Path, home: &Path) -> Result<(), HostError> {
        if self
            .state
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .hydrated
        {
            return Ok(());
        }
        let _guard = self.hydration.lock().await;
        {
            let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
            if state.hydrated {
                return Ok(());
            }
            if !state.bindings.is_empty() || !state.superseded_calls.is_empty() {
                state.hydrated = true;
                return Ok(());
            }
        }
        let (records, latest_compaction, checked) = match self.scan_hydration().await {
            Ok(scanned) => scanned,
            Err(error) => {
                tracing::debug!(%error, "file read hydration skipped an unreadable timeline");
                self.state
                    .lock()
                    .unwrap_or_else(|error| error.into_inner())
                    .hydrated = true;
                return Ok(());
            }
        };
        let mut paths = Vec::new();
        let mut seen = HashSet::new();
        for record in &records {
            if seen.insert(record.path.clone()) {
                paths.push(record.path.clone());
            }
        }
        let cwd = cwd.to_path_buf();
        let home = home.to_path_buf();
        let resolved = tokio::task::spawn_blocking(move || {
            let mut resolved = HashMap::new();
            for path in paths {
                if let Ok(target) = resolve_path(&cwd, &home, &path) {
                    resolved.insert(path, target);
                }
            }
            resolved
        })
        .await
        .map_err(|error| HostError::failed(format!("file read hydration task failed: {error}")))?;
        let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        if state.hydrated {
            return Ok(());
        }
        if state.bindings.is_empty() && state.superseded_calls.is_empty() {
            apply_hydrated_records(&mut state, records, &resolved, latest_compaction);
            if checked > state.compaction_checked_seq {
                state.compaction_checked_seq = checked;
            }
            if let Some((compaction, cut)) = latest_compaction
                && state
                    .latest_compaction
                    .as_ref()
                    .is_none_or(|(current, _)| *current < compaction)
            {
                state.latest_compaction = Some((compaction, cut));
            }
        }
        state.hydrated = true;
        Ok(())
    }
    async fn scan_hydration(
        &self,
    ) -> Result<(Vec<HydratedRecord>, Option<(u64, Option<u64>)>, u64), HostError> {
        // Snapshot committed before querying with `include_publishing: true` so
        // every event at or below `committed` is visible to the queries below
        // and `compaction_checked_seq` never skips an unpublished compaction.
        let committed = self.timeline.committed();
        let compaction = self
            .timeline
            .query(TimelineQuery {
                omit_request_bodies: true,
                scope: TimelineQueryScope::Branch,
                include_publishing: true,
                from_event: None,
                from_sequence: None,
                order_by: TimelineQueryOrderBy::Sequence,
                direction: TimelineQueryDirection::Descending,
                kinds: vec!["context/compaction".into()],
                flags: Vec::new(),
                event_id: None,
                predicate: Some(TimelineQueryPredicate {
                    path: "status".into(),
                    value: serde_json::json!("completed"),
                }),
                limit: NonZeroU64::MIN,
                offset: 0,
            })
            .await
            .map_err(|error| {
                HostError::failed(format!("Failed to read the branch timeline: {error}"))
            })?;
        let mut latest_compaction = None;
        if let Some(event) = compaction.events.first()
            && let EventKind::ContextCompaction(data) = &event.kind
            && let ContextCompactionResult::Completed { retain_from, .. } = &data.outcome
        {
            let cut = self.compaction_cut(retain_from).await?;
            latest_compaction = Some((event.sequence, cut));
        }
        // Scan the full branch so pre-compaction edit bindings (#524),
        // WriteBinding::Compacted state, and cross-branch compactions whose
        // retain_from lives on an ancestor branch all hydrate faithfully.
        let mut records = Vec::new();
        let mut from_sequence: Option<u64> = None;
        loop {
            let page = self
                .timeline
                .query(TimelineQuery {
                    omit_request_bodies: true,
                    scope: TimelineQueryScope::Branch,
                    include_publishing: true,
                    from_event: None,
                    from_sequence: from_sequence.filter(|sequence| *sequence > 0),
                    order_by: TimelineQueryOrderBy::Sequence,
                    direction: TimelineQueryDirection::Ascending,
                    kinds: vec![
                        "step/tool-result".into(),
                        "context/compaction".into(),
                        "input/message".into(),
                    ],
                    flags: Vec::new(),
                    event_id: None,
                    predicate: None,
                    limit: NonZeroU64::new(HYDRATE_PAGE).expect("a page keeps at least one event"),
                    offset: 0,
                })
                .await
                .map_err(|error| {
                    HostError::failed(format!("Failed to read the branch timeline: {error}"))
                })?;
            let short = (page.events.len() as u64) < HYDRATE_PAGE;
            let mut last = None;
            for event in page.events {
                last = Some(event.sequence);
                match &event.kind {
                    EventKind::ToolResult(data) => {
                        collect_hydrated_records(event.sequence, data, &mut records);
                    }
                    EventKind::InputMessage(data) => {
                        collect_hydrated_rewinds(event.sequence, data, &mut records);
                    }
                    _ => {}
                }
            }
            if short {
                break;
            }
            let Some(last) = last else {
                break;
            };
            let Some(next) = last.checked_add(1) else {
                break;
            };
            from_sequence = Some(next);
        }
        Ok((records, latest_compaction, committed))
    }
    /// The binding `edit` may use: it checks the model's `oldText` against the
    /// file itself, so a compaction does not take it away (#524).
    pub(crate) fn get(&self, path: &Path) -> Option<TextFileBinding> {
        self.state
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .bindings
            .get(path)
            .map(|binding| binding.text.clone())
    }
    /// The branch's last sequence: the operation starting now is cut out by
    /// every later compaction whose `retain_from` is a later event.
    pub(crate) fn established(&self) -> u64 {
        self.timeline.committed()
    }
    /// The binding `write` may use: only while the operation that established
    /// it is still in the model's context.
    pub(crate) async fn write_binding(&self, path: &Path) -> Result<WriteBinding, HostError> {
        let Some(binding) = self
            .state
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .bindings
            .get(path)
            .cloned()
        else {
            return Ok(WriteBinding::None);
        };
        Ok(if self.in_context(binding.established).await? {
            WriteBinding::Text(binding.text)
        } else {
            WriteBinding::Compacted
        })
    }
    pub(crate) fn set(&self, path: PathBuf, text: TextFileBinding, established: u64) {
        let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        state.install_binding(path, text, established);
    }
    /// Removes bindings for rewound/deleted files and marks their prior read
    /// windows' source calls as superseded so microcompaction can reclaim them.
    pub(crate) fn invalidate_paths(&self, paths: &[PathBuf]) {
        if paths.is_empty() {
            return;
        }
        let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        for path in paths {
            state.reported_external_stats.remove(path);
            if let Some(binding) = state.bindings.remove(path) {
                for window in binding.windows {
                    state.superseded_calls.extend(window.source_calls);
                }
            }
        }
    }
    /// All read windows on `path` matching `raw_revision` and `encoding` that
    /// are still in the uncompacted context, allowing incremental edits to
    /// preserve and shift unaffected or covered line ranges.
    pub(crate) async fn in_context_windows(
        &self,
        path: &Path,
        raw_revision: &[u8; 32],
        encoding: &TextEncoding,
    ) -> Result<Vec<ReadWindow>, HostError> {
        let windows: Vec<ReadWindow> = {
            let state = self.state.lock().unwrap_or_else(|error| error.into_inner());
            let Some(binding) = state.bindings.get(path) else {
                return Ok(Vec::new());
            };
            if binding.text.raw_revision != *raw_revision {
                return Ok(Vec::new());
            }
            binding
                .windows
                .iter()
                .filter(|window| same_encoding(&window.encoding, encoding))
                .cloned()
                .collect()
        };
        if windows.is_empty() {
            return Ok(Vec::new());
        }
        let min_established = windows
            .iter()
            .map(|window| window.established)
            .min()
            .expect("a window exists");
        let latest = self.latest_compaction_cut(min_established).await?;
        Ok(windows
            .into_iter()
            .filter(|window| match latest {
                None => true,
                Some((compaction, cut)) => {
                    compaction <= window.established
                        || cut.is_none_or(|cut| cut <= window.established)
                }
            })
            .collect())
    }
    /// The tool calls whose read results an overwrite has made stale.
    pub(crate) fn superseded_calls(&self) -> HashSet<String> {
        let state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        let live: HashSet<&str> = state
            .bindings
            .values()
            .flat_map(|binding| &binding.windows)
            .flat_map(|window| window.source_calls.iter().map(String::as_str))
            .collect();
        state
            .superseded_calls
            .iter()
            .filter(|source| !live.contains(source.as_str()))
            .cloned()
            .collect()
    }
    /// Drops every read window carried by a compacted tool result, and forgets
    /// the pruned calls as superseded.
    pub(crate) fn invalidate_calls(&self, call_ids: &[String]) {
        if call_ids.is_empty() {
            return;
        }
        let ids: HashSet<&str> = call_ids.iter().map(String::as_str).collect();
        let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        for call_id in call_ids {
            state.pruned_calls.insert(call_id.clone());
            state.superseded_calls.remove(call_id);
        }
        for binding in state.bindings.values_mut() {
            binding.windows.retain(|window| {
                !window
                    .source_calls
                    .iter()
                    .any(|source| ids.contains(source.as_str()))
            });
        }
    }
    /// Records a text read window when the binding still has the same raw
    /// revision.
    pub(crate) fn record_window(&self, path: &Path, raw_revision: &[u8; 32], window: ReadWindow) {
        let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        state.add_window(path, raw_revision, window);
    }
    /// Records the metadata and line count of a successful text read while the
    /// binding still has the same raw revision.
    pub(crate) fn record_stat(
        &self,
        path: &Path,
        raw_revision: &[u8; 32],
        stat: FileStat,
        total_lines: u64,
    ) {
        let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        let Some(binding) = state.bindings.get_mut(path) else {
            return;
        };
        if binding.text.raw_revision != *raw_revision {
            return;
        }
        binding.stat = Some(stat);
        binding.total_lines = Some(total_lines);
        state.reported_external_stats.remove(path);
    }
    /// Detects previously read files whose on-disk content changed externally
    /// (for example, formatted or rewritten by an `exec` command), verifying
    /// SHA-256 on files <= 2 MiB to filter out mtime-only false positives and
    /// marking stale read windows as superseded for microcompaction.
    pub(crate) async fn externally_modified_paths(&self, cwd: &Path) -> Vec<String> {
        const MAX_REPORTED: usize = 8;
        const HASH_VERIFY_LIMIT: u64 = 2 * 1024 * 1024;
        let tracked: Vec<(PathBuf, FileStat, [u8; 32], u64, Option<FileStat>)> = {
            let state = self.state.lock().unwrap_or_else(|error| error.into_inner());
            state
                .bindings
                .iter()
                .filter_map(|(path, binding)| {
                    binding.stat.map(|stat| {
                        (
                            path.clone(),
                            stat,
                            binding.text.raw_revision,
                            binding.established,
                            state.reported_external_stats.get(path).copied(),
                        )
                    })
                })
                .collect()
        };
        if tracked.is_empty() {
            return Vec::new();
        }
        let cwd = cwd.to_path_buf();
        let (found, deleted, unchanged_stats): (
            Vec<(PathBuf, [u8; 32], FileStat, String)>,
            Vec<(PathBuf, FileStat, [u8; 32], u64, String)>,
            Vec<(PathBuf, [u8; 32], FileStat)>,
        ) =
            tokio::task::spawn_blocking(move || {
                use sha2::{Digest, Sha256};
                let mut changed = Vec::new();
                let mut deleted = Vec::new();
                let mut unchanged = Vec::new();
                for (path, old_stat, old_rev, old_established, last_reported) in tracked {
                    let meta = match std::fs::metadata(&path) {
                        Ok(meta) => meta,
                        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                            let display = path
                                .strip_prefix(&cwd)
                                .unwrap_or(&path)
                                .to_string_lossy()
                                .into_owned();
                            deleted.push((path, old_stat, old_rev, old_established, display));
                            if changed.len() + deleted.len() >= MAX_REPORTED {
                                break;
                            }
                            continue;
                        }
                        Err(_) => continue,
                    };
                    let Some(now_stat) = FileStat::from_metadata(&meta) else {
                        continue;
                    };
                    if now_stat == old_stat || last_reported == Some(now_stat) {
                        continue;
                    }
                    if meta.len() <= HASH_VERIFY_LIMIT
                        && let Ok(bytes) = std::fs::read(&path)
                    {
                        let digest: [u8; 32] = Sha256::digest(&bytes).into();
                        if digest == old_rev {
                            unchanged.push((path, old_rev, now_stat));
                            continue;
                        }
                    }
                    let display = path
                        .strip_prefix(&cwd)
                        .unwrap_or(&path)
                        .to_string_lossy()
                        .into_owned();
                    changed.push((path, old_rev, now_stat, display));
                    if changed.len() + deleted.len() >= MAX_REPORTED {
                        break;
                    }
                }
                (changed, deleted, unchanged)
            })
            .await
            .unwrap_or_default();
        if found.is_empty() && deleted.is_empty() && unchanged_stats.is_empty() {
            return Vec::new();
        }
        let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        for (path, old_rev, now_stat) in unchanged_stats {
            if let Some(binding) = state.bindings.get_mut(&path)
                && binding.text.raw_revision == old_rev
            {
                binding.stat = Some(now_stat);
            }
        }
        let mut display_paths = Vec::with_capacity(found.len() + deleted.len());
        for (path, old_rev, now_stat, display) in found {
            let Some(binding) = state.bindings.get_mut(&path) else {
                continue;
            };
            // A concurrent tool call (`read`/`edit`/`write`) already updated
            // this binding to a newer revision; do not overwrite its stat or
            // drain its fresh read windows.
            if binding.text.raw_revision != old_rev {
                continue;
            }
            let old_calls: Vec<String> = binding
                .windows
                .drain(..)
                .flat_map(|window| window.source_calls)
                .collect();
            state.reported_external_stats.insert(path, now_stat);
            state.superseded_calls.extend(old_calls);
            display_paths.push(display);
        }
        for (path, old_stat, old_rev, old_established, display) in deleted {
            let matches = state.bindings.get(&path).is_some_and(|binding| {
                binding.text.raw_revision == old_rev
                    && binding.stat == Some(old_stat)
                    && binding.established == old_established
            });
            if !matches {
                continue;
            }
            if let Some(binding) = state.bindings.remove(&path) {
                let old_calls: Vec<String> = binding
                    .windows
                    .into_iter()
                    .flat_map(|window| window.source_calls)
                    .collect();
                state.superseded_calls.extend(old_calls);
            }
            state.reported_external_stats.remove(&path);
            display_paths.push(format!("{display} (deleted)"));
        }
        display_paths.sort();
        display_paths
    }
    /// Whether the unchanged large file at `stat` already has the requested
    /// window in context and may return its unchanged stub without opening it.
    pub(crate) async fn fast_covered_hit(
        &self,
        path: &Path,
        stat: &FileStat,
        requested_encoding: Option<&str>,
        offset: u64,
        limit: u64,
        require_exact_line_numbers: bool,
    ) -> Result<Option<(TextFileBinding, u64)>, HostError> {
        if !stat.is_safe_for_fast_hit() {
            return Ok(None);
        }
        let Some((binding, total_lines)) = ({
            let state = self.state.lock().unwrap_or_else(|error| error.into_inner());
            match state.bindings.get(path) {
                Some(binding)
                    if binding.stat.as_ref() == Some(stat) && binding.total_lines.is_some() =>
                {
                    Some((binding.text.clone(), binding.total_lines.unwrap()))
                }
                _ => None,
            }
        }) else {
            return Ok(None);
        };
        let encoding_matches = match requested_encoding {
            None => binding.encoding_source != EncodingSource::User,
            Some(name) => {
                (binding.bom != Bom::None || binding.encoding_source == EncodingSource::User)
                    && requested_encoding_matches(&binding, name)
            }
        };
        if !encoding_matches || (total_lines != 0 && offset > total_lines) {
            return Ok(None);
        }
        let limit = clamped_limit(offset, limit, total_lines);
        if self
            .covered(
                path,
                &binding.raw_revision,
                &binding.encoding,
                offset,
                limit,
                total_lines,
                require_exact_line_numbers,
            )
            .await?
        {
            Ok(Some((binding, total_lines)))
        } else {
            Ok(None)
        }
    }
    /// Whether `[offset, offset + limit)` of the text file at `raw_revision`
    /// in `encoding` was already read within the uncompacted context.
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn covered(
        &self,
        path: &Path,
        raw_revision: &[u8; 32],
        encoding: &TextEncoding,
        offset: u64,
        limit: u64,
        total_lines: u64,
        require_exact_line_numbers: bool,
    ) -> Result<bool, HostError> {
        Ok(self
            .covered_sources(
                path,
                raw_revision,
                encoding,
                offset,
                limit,
                total_lines,
                require_exact_line_numbers,
            )
            .await?
            .is_some())
    }
    /// The tool calls carrying the windows that cover `[offset, offset + limit)`
    /// of the text file at `raw_revision` within the uncompacted context.
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn covered_sources(
        &self,
        path: &Path,
        raw_revision: &[u8; 32],
        encoding: &TextEncoding,
        offset: u64,
        limit: u64,
        total_lines: u64,
        require_exact_line_numbers: bool,
    ) -> Result<Option<Vec<String>>, HostError> {
        let windows: Vec<ReadWindow> = {
            let state = self.state.lock().unwrap_or_else(|error| error.into_inner());
            let Some(binding) = state.bindings.get(path) else {
                return Ok(None);
            };
            if binding.text.raw_revision != *raw_revision {
                return Ok(None);
            }
            binding
                .windows
                .iter()
                .filter(|window| {
                    same_encoding(&window.encoding, encoding)
                        && (!require_exact_line_numbers || window.exact_line_numbers)
                })
                .cloned()
                .collect()
        };
        if windows.is_empty() {
            return Ok(None);
        }
        let min_established = windows
            .iter()
            .map(|window| window.established)
            .min()
            .expect("a window exists");
        let latest = self.latest_compaction_cut(min_established).await?;
        let mut intervals = Vec::with_capacity(windows.len());
        let mut empty_windows = Vec::new();
        for window in windows {
            let in_context = match latest {
                None => true,
                Some((compaction, cut)) => {
                    compaction <= window.established
                        || cut.is_none_or(|cut| cut <= window.established)
                }
            };
            if in_context {
                if window.offset == 1 && window.limit == 0 {
                    empty_windows.push(window.clone());
                }
                intervals.push((
                    window.offset,
                    window.offset.saturating_add(window.limit),
                    window,
                ));
            }
        }
        if total_lines == 0 {
            if offset != 1 || empty_windows.is_empty() {
                return Ok(None);
            }
            let mut calls = Vec::new();
            for window in empty_windows {
                calls.extend(window.source_calls);
            }
            calls.sort();
            calls.dedup();
            return Ok(Some(calls));
        }
        intervals.sort_unstable_by_key(|(start, stop, _)| (*start, *stop));
        let end = offset.saturating_add(limit);
        let mut cursor = offset;
        let mut calls = Vec::new();
        for (start, stop, window) in intervals {
            if stop <= cursor {
                continue;
            }
            if start > cursor {
                return Ok(None);
            }
            cursor = cursor.max(stop);
            calls.extend(window.source_calls);
            if cursor >= end {
                calls.sort();
                calls.dedup();
                return Ok(Some(calls));
            }
        }
        Ok(None)
    }
    /// Whether no completed `context/compaction` on this branch cut at or after
    /// the operation that ran when the branch reached `established` (#524).
    async fn in_context(&self, established: u64) -> Result<bool, HostError> {
        let Some((compaction, cut)) = self.latest_compaction_cut(established).await? else {
            return Ok(true);
        };
        Ok(compaction <= established || cut.is_none_or(|cut| cut <= established))
    }
    /// The newest completed `context/compaction` above `min_established`, with
    /// the sequence of its event and the branch-local cut it names.
    async fn latest_compaction_cut(
        &self,
        min_established: u64,
    ) -> Result<Option<(u64, Option<u64>)>, HostError> {
        let now = self.timeline.committed();
        if now <= min_established {
            return Ok(None);
        }
        let checked = {
            let state = self.state.lock().unwrap_or_else(|error| error.into_inner());
            if now <= state.compaction_checked_seq {
                return Ok(state
                    .latest_compaction
                    .filter(|(compaction, _)| *compaction > min_established));
            }
            state.compaction_checked_seq
        };
        let newest = match self.latest_completed(checked).await? {
            Some((compaction, retain_from)) => {
                let cut = self.compaction_cut(&retain_from).await?;
                Some((compaction, cut))
            }
            None => None,
        };
        let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        if now > state.compaction_checked_seq {
            state.compaction_checked_seq = now;
        }
        if let Some((compaction, cut)) = newest
            && state
                .latest_compaction
                .as_ref()
                .is_none_or(|(current, _)| *current < compaction)
        {
            state.latest_compaction = Some((compaction, cut));
        }
        Ok(state
            .latest_compaction
            .filter(|(compaction, _)| *compaction > min_established))
    }
    async fn compaction_cut(&self, retain_from: &str) -> Result<Option<u64>, HostError> {
        let cut = self
            .timeline
            .query(chain_by_id_tail(retain_from, true))
            .await
            .map_err(|error| {
                HostError::failed(format!("Failed to read the branch timeline: {error}"))
            })?
            .positions
            .into_iter()
            .next();
        Ok(cut
            .filter(|cut| cut.branch_id == self.timeline.branch_id())
            .map(|cut| cut.sequence))
    }
    /// The newest completed compaction on this branch above `established`,
    /// read newest first: a compaction that completed earlier always cuts
    /// before a later one, so the newest completed one decides whether the
    /// operation survived.
    async fn latest_completed(&self, established: u64) -> Result<Option<(u64, String)>, HostError> {
        let mut before = None;
        loop {
            let reply = self
                .timeline
                .query(TimelineQuery {
                    omit_request_bodies: false,
                    scope: TimelineQueryScope::Branch,
                    include_publishing: true,
                    from_event: None,
                    from_sequence: before,
                    order_by: TimelineQueryOrderBy::Sequence,
                    direction: TimelineQueryDirection::Descending,
                    kinds: vec!["context/compaction".into()],
                    flags: Vec::new(),
                    event_id: None,
                    predicate: None,
                    limit: NonZeroU64::new(COMPACTION_PAGE)
                        .expect("a page keeps at least one compaction"),
                    offset: 0,
                })
                .await
                .map_err(|error| {
                    HostError::failed(format!("Failed to read the branch timeline: {error}"))
                })?;
            for event in &reply.events {
                if event.sequence <= established {
                    return Ok(None);
                }
                if let EventKind::ContextCompaction(data) = &event.kind
                    && let ContextCompactionResult::Completed { retain_from, .. } = &data.outcome
                {
                    return Ok(Some((event.sequence, retain_from.clone())));
                }
            }
            if (reply.events.len() as u64) < COMPACTION_PAGE {
                return Ok(None);
            }
            let Some(last) = reply.events.last() else {
                return Ok(None);
            };
            if last.sequence <= established || last.sequence <= 1 {
                return Ok(None);
            }
            before = Some(last.sequence - 1);
        }
    }
}

/// The requested window clamped to the lines the file actually has.
pub(crate) fn clamped_limit(offset: u64, limit: u64, total_lines: u64) -> u64 {
    if total_lines > 0 && offset <= total_lines {
        limit.min(total_lines - offset + 1)
    } else {
        limit
    }
}

fn same_encoding(left: &TextEncoding, right: &TextEncoding) -> bool {
    match (left, right) {
        (
            TextEncoding::Legacy { encoding: left, .. },
            TextEncoding::Legacy {
                encoding: right, ..
            },
        ) => std::ptr::eq(*left, *right),
        _ => left == right,
    }
}

struct HydratedRecord {
    sequence: u64,
    call_id: String,
    path: String,
    op: HydratedOp,
}

enum HydratedOp {
    Read(HydratedRead),
    Edit(HydratedEdit),
    Write(HydratedWrite),
    Rewind,
}

struct HydratedBinding {
    encoding: TextEncoding,
    encoding_source: EncodingSource,
    bom: Bom,
    eol: Eol,
}

struct HydratedRead {
    binding: TextFileBinding,
    lines: u64,
    /// Present only when the persisted result carried explicit `offset` and
    /// `shownLines` and was neither offloaded nor an unchanged stub.
    window: Option<(u64, u64)>,
}

struct HydratedEdit {
    revision: [u8; 32],
    binding: Option<HydratedBinding>,
    lines: Option<u64>,
    text_chars: Option<u64>,
    exact: bool,
}

struct HydratedWrite {
    revision: [u8; 32],
    binding: Option<HydratedBinding>,
    lines: Option<u64>,
    text_chars: Option<u64>,
    bytes_written: Option<u64>,
}

fn unescape_context_text(value: &str) -> String {
    value
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&")
}

fn collect_hydrated_rewinds(
    sequence: u64,
    data: &lacus_agent_types::InputMessageData,
    records: &mut Vec<HydratedRecord>,
) {
    let open_tag = format!("<{}>", super::files::rewind::MARKER);
    let close_tag = format!("</{}>", super::files::rewind::MARKER);
    for block in &data.blocks {
        let lacus_agent_types::InputBlock::Raw { text, .. } = block;
        let Some(start) = text.find(&open_tag) else {
            continue;
        };
        let body = &text[start + open_tag.len()..];
        let Some(end) = body.find(&close_tag) else {
            continue;
        };
        for line in body[..end].lines() {
            let trimmed = line.trim();
            let path = trimmed
                .strip_prefix("restored ")
                .or_else(|| trimmed.strip_prefix("removed "));
            if let Some(path) = path.map(str::trim).filter(|p| !p.is_empty()) {
                records.push(HydratedRecord {
                    sequence,
                    call_id: String::new(),
                    path: unescape_context_text(path),
                    op: HydratedOp::Rewind,
                });
            }
        }
    }
}

fn collect_hydrated_records(
    sequence: u64,
    data: &ToolResultData,
    records: &mut Vec<HydratedRecord>,
) {
    for item in &data.results {
        if item.result.is_error == Some(true) {
            continue;
        }
        let Some(fields) = item.result.structured_content.as_ref() else {
            continue;
        };
        if let Some(files) = fields.get("files").and_then(Value::as_array) {
            let batch_offloaded = fields
                .get("offloaded")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            for file in files {
                let Some(fields) = file.as_object() else {
                    continue;
                };
                if fields.get("isError").and_then(Value::as_bool) == Some(true) {
                    continue;
                }
                let Some(path) = fields.get("path").and_then(Value::as_str) else {
                    continue;
                };
                let Some(read) = parse_hydrated_read(fields, batch_offloaded) else {
                    continue;
                };
                records.push(HydratedRecord {
                    sequence,
                    call_id: item.call_id.clone(),
                    path: path.to_owned(),
                    op: HydratedOp::Read(read),
                });
            }
            continue;
        }
        let Some(path) = fields.get("path").and_then(Value::as_str) else {
            continue;
        };
        if fields.contains_key("replacementCount") {
            let Some(edit) = parse_hydrated_edit(fields) else {
                continue;
            };
            records.push(HydratedRecord {
                sequence,
                call_id: item.call_id.clone(),
                path: path.to_owned(),
                op: HydratedOp::Edit(edit),
            });
        } else if fields.contains_key("bytesWritten") {
            let Some(write) = parse_hydrated_write(fields) else {
                continue;
            };
            records.push(HydratedRecord {
                sequence,
                call_id: item.call_id.clone(),
                path: path.to_owned(),
                op: HydratedOp::Write(write),
            });
        } else if let Some(read) = parse_hydrated_read(fields, false) {
            records.push(HydratedRecord {
                sequence,
                call_id: item.call_id.clone(),
                path: path.to_owned(),
                op: HydratedOp::Read(read),
            });
        }
    }
}

fn parse_hydrated_read(fields: &JsonObject, parent_offloaded: bool) -> Option<HydratedRead> {
    let revision = parse_revision(fields.get("revision")?.as_str()?)?;
    let binding = parse_hydrated_binding(fields)?;
    let lines = fields.get("lines").and_then(Value::as_u64)?;
    let inlined = fields
        .get("inlined")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let own_offloaded = fields
        .get("offloaded")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let offloaded = (parent_offloaded && !inlined) || own_offloaded;
    let unchanged = fields
        .get("unchanged")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let long_lines_folded = fields
        .get("longLinesFolded")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let window = if offloaded || unchanged || long_lines_folded {
        None
    } else {
        fields
            .get("offset")
            .and_then(Value::as_u64)
            .zip(fields.get("shownLines").and_then(Value::as_u64))
    };
    Some(HydratedRead {
        binding: TextFileBinding {
            raw_revision: revision,
            encoding: binding.encoding,
            encoding_source: binding.encoding_source,
            bom: binding.bom,
            eol: binding.eol,
        },
        lines,
        window,
    })
}

fn parse_hydrated_edit(fields: &JsonObject) -> Option<HydratedEdit> {
    let revision = parse_revision(fields.get("revision")?.as_str()?)?;
    Some(HydratedEdit {
        revision,
        binding: parse_hydrated_binding(fields),
        lines: fields.get("lines").and_then(Value::as_u64),
        text_chars: fields.get("textChars").and_then(Value::as_u64),
        exact: !fields.contains_key("recovery")
            && fields.get("diffTruncated").and_then(Value::as_bool) != Some(true),
    })
}

fn parse_hydrated_write(fields: &JsonObject) -> Option<HydratedWrite> {
    let revision = parse_revision(fields.get("revision")?.as_str()?)?;
    Some(HydratedWrite {
        revision,
        binding: parse_hydrated_binding(fields),
        lines: fields.get("lines").and_then(Value::as_u64),
        text_chars: fields.get("textChars").and_then(Value::as_u64),
        bytes_written: fields.get("bytesWritten").and_then(Value::as_u64),
    })
}

fn parse_hydrated_binding(fields: &JsonObject) -> Option<HydratedBinding> {
    let encoding = parse_encoding(fields.get("encoding")?)?;
    let encoding_source = match fields.get("encodingSource")?.as_str()? {
        "bom" => EncodingSource::Bom,
        "user" => EncodingSource::User,
        "utf8-policy" => EncodingSource::Utf8Policy,
        _ => return None,
    };
    let bom = match fields.get("bom")?.as_str()? {
        "none" => Bom::None,
        "utf8" => Bom::Utf8,
        "utf16le" => Bom::Utf16Le,
        "utf16be" => Bom::Utf16Be,
        _ => return None,
    };
    let eol = match fields.get("eol")?.as_str()? {
        "none" => Eol::None,
        "lf" => Eol::Lf,
        "crlf" => Eol::Crlf,
        "mixed" => Eol::Mixed,
        _ => return None,
    };
    Some(HydratedBinding {
        encoding,
        encoding_source,
        bom,
        eol,
    })
}

fn parse_encoding(value: &Value) -> Option<TextEncoding> {
    let fields = value.as_object()?;
    match fields.get("kind")?.as_str()? {
        "utf8" => Some(TextEncoding::Utf8),
        "utf16le" => Some(TextEncoding::Utf16Le),
        "utf16be" => Some(TextEncoding::Utf16Be),
        "legacy" => {
            let name = fields.get("name")?.as_str()?.to_lowercase();
            let canonical: String = name.chars().filter(char::is_ascii_alphanumeric).collect();
            let encoding = match canonical.as_str() {
                "cp936" => Some(encoding_rs::GBK),
                "cp932" => Some(encoding_rs::SHIFT_JIS),
                "cp949" => Some(encoding_rs::EUC_KR),
                "cp950" => Some(encoding_rs::BIG5),
                _ => encoding_rs::Encoding::for_label(name.as_bytes()),
            }?;
            Some(TextEncoding::Legacy { name, encoding })
        }
        _ => None,
    }
}

fn parse_revision(value: &str) -> Option<[u8; 32]> {
    let bytes = value.as_bytes();
    if bytes.len() != 64 {
        return None;
    }
    let digit = |byte: u8| match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    };
    let mut revision = [0u8; 32];
    for (index, slot) in revision.iter_mut().enumerate() {
        *slot = (digit(bytes[index * 2])? << 4) | digit(bytes[index * 2 + 1])?;
    }
    Some(revision)
}

fn window_in_context(established: u64, latest_compaction: Option<(u64, Option<u64>)>) -> bool {
    match latest_compaction {
        None => true,
        Some((compaction, cut)) => {
            compaction <= established || cut.is_none_or(|cut| cut <= established)
        }
    }
}

fn covered_sources_in_binding(
    binding: &Binding,
    encoding: &TextEncoding,
    offset: u64,
    limit: u64,
    total_lines: u64,
    latest_compaction: Option<(u64, Option<u64>)>,
) -> Option<(Vec<String>, u64, bool)> {
    let windows: Vec<&ReadWindow> = binding
        .windows
        .iter()
        .filter(|window| {
            same_encoding(&window.encoding, encoding)
                && window_in_context(window.established, latest_compaction)
        })
        .collect();
    if windows.is_empty() {
        return None;
    }
    let cover = |pool: &[&ReadWindow]| -> Option<(Vec<String>, u64)> {
        if pool.is_empty() {
            return None;
        }
        if total_lines == 0 {
            if offset != 1 {
                return None;
            }
            let mut calls = Vec::new();
            let mut min_established = u64::MAX;
            for window in pool {
                if window.offset == 1 && window.limit == 0 {
                    min_established = min_established.min(window.established);
                    calls.extend(window.source_calls.iter().cloned());
                }
            }
            if calls.is_empty() {
                return None;
            }
            calls.sort();
            calls.dedup();
            return Some((calls, min_established));
        }
        let mut intervals: Vec<(u64, u64, &ReadWindow)> = pool
            .iter()
            .map(|window| {
                (
                    window.offset,
                    window.offset.saturating_add(window.limit),
                    *window,
                )
            })
            .collect();
        intervals.sort_unstable_by_key(|(start, stop, _)| (*start, *stop));
        let end = offset.saturating_add(limit);
        let mut cursor = offset;
        let mut calls = Vec::new();
        let mut min_established = u64::MAX;
        for (start, stop, window) in intervals {
            if stop <= cursor {
                continue;
            }
            if start > cursor {
                return None;
            }
            cursor = cursor.max(stop);
            min_established = min_established.min(window.established);
            calls.extend(window.source_calls.iter().cloned());
            if cursor >= end {
                calls.sort();
                calls.dedup();
                return Some((calls, min_established));
            }
        }
        None
    };
    let exact_windows: Vec<&ReadWindow> = windows
        .iter()
        .copied()
        .filter(|window| window.exact_line_numbers)
        .collect();
    if let Some((calls, min_established)) = cover(&exact_windows) {
        return Some((calls, min_established, true));
    }
    cover(&windows).map(|(calls, min_established)| (calls, min_established, false))
}

fn apply_hydrated_records(
    state: &mut State,
    records: Vec<HydratedRecord>,
    resolved: &HashMap<String, PathBuf>,
    latest_compaction: Option<(u64, Option<u64>)>,
) {
    for record in records {
        let Some(path) = resolved.get(&record.path).cloned() else {
            continue;
        };
        match record.op {
            HydratedOp::Rewind => {
                if let Some(binding) = state.bindings.remove(&path) {
                    for window in binding.windows {
                        state.superseded_calls.extend(window.source_calls);
                    }
                }
            }
            HydratedOp::Read(read) => {
                let raw_revision = read.binding.raw_revision;
                let encoding = read.binding.encoding.clone();
                state.install_binding(path.clone(), read.binding, record.sequence);
                if let Some(binding) = state.bindings.get_mut(&path) {
                    binding.total_lines = Some(read.lines);
                }
                if !state.pruned_calls.contains(&record.call_id)
                    && let Some((offset, shown_lines)) = read.window
                    && (shown_lines > 0 || read.lines == 0)
                {
                    state.add_window(
                        &path,
                        &raw_revision,
                        ReadWindow {
                            offset,
                            limit: shown_lines,
                            encoding,
                            established: record.sequence,
                            exact_line_numbers: true,
                            source_calls: vec![record.call_id],
                        },
                    );
                }
            }
            HydratedOp::Edit(edit) => {
                let previous = state.bindings.get(&path).cloned();
                let fallback = previous.as_ref().map(|binding| &binding.text);
                let encoding = edit
                    .binding
                    .as_ref()
                    .map(|binding| binding.encoding.clone())
                    .or_else(|| fallback.map(|binding| binding.encoding.clone()))
                    .unwrap_or(TextEncoding::Utf8);
                let encoding_source = edit
                    .binding
                    .as_ref()
                    .map(|binding| binding.encoding_source)
                    .or_else(|| fallback.map(|binding| binding.encoding_source))
                    .unwrap_or(EncodingSource::Utf8Policy);
                let bom = edit
                    .binding
                    .as_ref()
                    .map(|binding| binding.bom)
                    .or_else(|| fallback.map(|binding| binding.bom))
                    .unwrap_or(Bom::None);
                let eol = edit
                    .binding
                    .as_ref()
                    .map(|binding| binding.eol)
                    .or_else(|| fallback.map(|binding| binding.eol))
                    .unwrap_or(Eol::None);
                let record_sources = if edit.exact
                    && edit
                        .text_chars
                        .is_none_or(|chars| chars <= HYDRATE_INLINE_MAX_CHARS)
                    && !matches!(encoding, TextEncoding::Legacy { .. })
                    && let Some(previous) = &previous
                    && let Some(old_lines) = previous.total_lines
                    && let Some((mut sources, min_established, all_exact)) =
                        covered_sources_in_binding(
                            previous,
                            &previous.text.encoding,
                            1,
                            old_lines,
                            old_lines,
                            latest_compaction,
                        )
                {
                    sources.push(record.call_id.clone());
                    sources.sort();
                    sources.dedup();
                    Some((old_lines, sources, min_established, all_exact))
                } else {
                    None
                };
                let binding = TextFileBinding {
                    raw_revision: edit.revision,
                    encoding: encoding.clone(),
                    encoding_source,
                    bom,
                    eol,
                };
                state.install_binding(path.clone(), binding, record.sequence);
                if let Some(lines) = edit.lines
                    && let Some(binding) = state.bindings.get_mut(&path)
                {
                    binding.total_lines = Some(lines);
                }
                if !state.pruned_calls.contains(&record.call_id)
                    && let Some((old_lines, sources, min_established, all_exact)) = record_sources
                    && !sources
                        .iter()
                        .any(|source| state.pruned_calls.contains(source))
                {
                    state.add_window(
                        &path,
                        &edit.revision,
                        ReadWindow {
                            offset: 1,
                            limit: edit.lines.unwrap_or(old_lines),
                            encoding,
                            established: min_established,
                            exact_line_numbers: all_exact && edit.lines == Some(old_lines),
                            source_calls: sources,
                        },
                    );
                }
            }
            HydratedOp::Write(write) => {
                let encoding = write
                    .binding
                    .as_ref()
                    .map(|binding| binding.encoding.clone())
                    .unwrap_or(TextEncoding::Utf8);
                let encoding_source = write
                    .binding
                    .as_ref()
                    .map(|binding| binding.encoding_source)
                    .unwrap_or(EncodingSource::Utf8Policy);
                let bom = write
                    .binding
                    .as_ref()
                    .map(|binding| binding.bom)
                    .unwrap_or(Bom::None);
                let eol = write
                    .binding
                    .as_ref()
                    .map(|binding| binding.eol)
                    .unwrap_or(Eol::None);
                let inline = match write.text_chars {
                    Some(chars) => chars <= HYDRATE_INLINE_MAX_CHARS,
                    None => write
                        .bytes_written
                        .is_none_or(|bytes| bytes <= HYDRATE_INLINE_MAX_CHARS),
                };
                let binding = TextFileBinding {
                    raw_revision: write.revision,
                    encoding: encoding.clone(),
                    encoding_source,
                    bom,
                    eol,
                };
                state.install_binding(path.clone(), binding, record.sequence);
                if let Some(lines) = write.lines
                    && let Some(binding) = state.bindings.get_mut(&path)
                {
                    binding.total_lines = Some(lines);
                }
                if inline
                    && !state.pruned_calls.contains(&record.call_id)
                    && let Some(lines) = write.lines
                {
                    state.add_window(
                        &path,
                        &write.revision,
                        ReadWindow {
                            offset: 1,
                            limit: lines,
                            encoding,
                            established: record.sequence,
                            exact_line_numbers: false,
                            source_calls: vec![record.call_id],
                        },
                    );
                }
            }
        }
    }
}

pub struct FileReadsPlugin {
    reads: Key<FileReads>,
    timeline: Key<Timeline>,
}
impl FileReadsPlugin {
    pub fn new(names: &Names<'_>) -> rutis::Result<Self> {
        Ok(Self {
            reads: names.key()?,
            timeline: names.key()?,
        })
    }
}
impl DynPlugin for FileReadsPlugin {
    fn name(&self) -> &str {
        "FileReads"
    }
    fn injects(&self) -> Vec<TypeKey> {
        vec![self.timeline.erase()]
    }
    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        Box::pin(async move {
            let timeline = ctx.require_at(&self.timeline)?;
            ctx.provide_at(self.reads.clone(), Arc::new(FileReads::new(timeline)))?;
            Ok(Effect::Done)
        })
    }
}
