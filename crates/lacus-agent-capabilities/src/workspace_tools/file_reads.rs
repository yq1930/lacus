//! Branch-level record of the text files this branch has read.
//!
//! A binding is what the model has seen of a file on this branch: its raw
//! byte revision and the text format `read` resolved (ADR agent-019).
//! Overwriting an existing file requires a binding from this branch whose
//! operation is still in the model's context (#524).

use super::files::requested_encoding_matches;
use crate::{history::chain_by_id, host::HostError};
use lacus_agent_runtime::{
    Names, Timeline, TimelineQuery, TimelineQueryDirection, TimelineQueryOrderBy,
    TimelineQueryScope,
};
use lacus_agent_types::{ContextCompactionResult, EventKind};
use rutis::Ctx;
use rutis::host::{BoxFuture, CtxHost, DynPlugin, Effect, Key, TypeKey};
use std::{
    collections::{HashMap, HashSet},
    num::NonZeroU64,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

/// How many compaction facts one page of the check reads.
const COMPACTION_PAGE: u64 = 8;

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
    compaction_checked_seq: u64,
    latest_compaction: Option<(u64, Option<u64>)>,
}

/// Bindings keyed by canonical path; lives as long as the branch instance.
pub struct FileReads {
    timeline: Arc<Timeline>,
    state: Mutex<State>,
}

impl FileReads {
    pub fn new(timeline: Arc<Timeline>) -> Self {
        Self {
            timeline,
            state: Mutex::new(State {
                bindings: HashMap::new(),
                superseded_calls: HashSet::new(),
                compaction_checked_seq: 0,
                latest_compaction: None,
            }),
        }
    }
    /// The binding `edit` may use: it checks the model's `oldText` against the
    /// file itself, so a compaction does not take it away (#524).
    pub(crate) fn get(&self, path: &Path) -> Option<TextFileBinding> {
        self.state
            .lock()
            .unwrap()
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
        let Some(binding) = self.state.lock().unwrap().bindings.get(path).cloned() else {
            return Ok(WriteBinding::None);
        };
        Ok(if self.in_context(binding.established).await? {
            WriteBinding::Text(binding.text)
        } else {
            WriteBinding::Compacted
        })
    }
    pub(crate) fn set(&self, path: PathBuf, text: TextFileBinding, established: u64) {
        let mut state = self.state.lock().unwrap();
        let previous = state.bindings.remove(&path);
        let (windows, stat, total_lines) = match previous {
            Some(binding) if binding.text.raw_revision == text.raw_revision => {
                (binding.windows, binding.stat, binding.total_lines)
            }
            Some(binding) => {
                for window in binding.windows {
                    state.superseded_calls.extend(window.source_calls);
                }
                (Vec::new(), None, None)
            }
            None => (Vec::new(), None, None),
        };
        state.bindings.insert(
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
    /// The tool calls whose read results an overwrite has made stale.
    pub(crate) fn superseded_calls(&self) -> HashSet<String> {
        let state = self.state.lock().unwrap();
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
        let mut state = self.state.lock().unwrap();
        for call_id in call_ids {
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
        let mut state = self.state.lock().unwrap();
        let Some(binding) = state.bindings.get_mut(path) else {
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
            state.superseded_calls.remove(&source);
        }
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
        let mut state = self.state.lock().unwrap();
        let Some(binding) = state.bindings.get_mut(path) else {
            return;
        };
        if binding.text.raw_revision != *raw_revision {
            return;
        }
        binding.stat = Some(stat);
        binding.total_lines = Some(total_lines);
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
    ) -> Result<Option<(TextFileBinding, u64)>, HostError> {
        if !stat.is_safe_for_fast_hit() {
            return Ok(None);
        }
        let Some((binding, total_lines)) = ({
            let state = self.state.lock().unwrap();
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
    pub(crate) async fn covered(
        &self,
        path: &Path,
        raw_revision: &[u8; 32],
        encoding: &TextEncoding,
        offset: u64,
        limit: u64,
        total_lines: u64,
    ) -> Result<bool, HostError> {
        Ok(self
            .covered_sources(path, raw_revision, encoding, offset, limit, total_lines)
            .await?
            .is_some())
    }
    /// The tool calls carrying the windows that cover `[offset, offset + limit)`
    /// of the text file at `raw_revision` within the uncompacted context.
    pub(crate) async fn covered_sources(
        &self,
        path: &Path,
        raw_revision: &[u8; 32],
        encoding: &TextEncoding,
        offset: u64,
        limit: u64,
        total_lines: u64,
    ) -> Result<Option<Vec<String>>, HostError> {
        let windows: Vec<ReadWindow> = {
            let state = self.state.lock().unwrap();
            let Some(binding) = state.bindings.get(path) else {
                return Ok(None);
            };
            if binding.text.raw_revision != *raw_revision {
                return Ok(None);
            }
            binding
                .windows
                .iter()
                .filter(|window| same_encoding(&window.encoding, encoding))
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
            let state = self.state.lock().unwrap();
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
        let mut state = self.state.lock().unwrap();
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
            .query(chain_by_id(retain_from))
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
                    include_publishing: false,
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
