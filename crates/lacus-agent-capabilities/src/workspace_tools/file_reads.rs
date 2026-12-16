//! Branch-level record of the text files this branch has read.
//!
//! A binding is what the model has seen of a file on this branch: its raw
//! byte revision and the text format `read` resolved (ADR agent-019).
//! Overwriting an existing file requires a binding from this branch whose
//! operation is still in the model's context (#524).

use crate::{history::chain_by_id, host::HostError};
use lacus_agent_runtime::{
    Names, Timeline, TimelineQuery, TimelineQueryDirection, TimelineQueryOrderBy,
    TimelineQueryScope,
};
use lacus_agent_types::{ContextCompactionResult, EventKind};
use rutis::Ctx;
use rutis::host::{BoxFuture, CtxHost, DynPlugin, Effect, Key, TypeKey};
use std::{
    collections::HashMap,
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

/// One text window read while the file's raw revision held, with the
/// sequence the branch had reached when the read ran.
#[derive(Debug, Clone)]
pub(crate) struct ReadWindow {
    pub offset: u64,
    pub limit: u64,
    pub encoding: TextEncoding,
    pub established: u64,
}

/// A binding and the sequence the branch had reached when the operation that
/// established it ran.
#[derive(Debug, Clone)]
struct Binding {
    text: TextFileBinding,
    established: u64,
    windows: Vec<ReadWindow>,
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

/// Bindings keyed by canonical path; lives as long as the branch instance.
pub struct FileReads {
    timeline: Arc<Timeline>,
    bindings: Mutex<HashMap<PathBuf, Binding>>,
}

impl FileReads {
    pub fn new(timeline: Arc<Timeline>) -> Self {
        Self {
            timeline,
            bindings: Mutex::new(HashMap::new()),
        }
    }
    /// The binding `edit` may use: it checks the model's `oldText` against the
    /// file itself, so a compaction does not take it away (#524).
    pub(crate) fn get(&self, path: &Path) -> Option<TextFileBinding> {
        self.bindings
            .lock()
            .unwrap()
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
        let Some(binding) = self.bindings.lock().unwrap().get(path).cloned() else {
            return Ok(WriteBinding::None);
        };
        Ok(if self.in_context(binding.established).await? {
            WriteBinding::Text(binding.text)
        } else {
            WriteBinding::Compacted
        })
    }
    pub(crate) fn set(&self, path: PathBuf, text: TextFileBinding, established: u64) {
        let mut bindings = self.bindings.lock().unwrap();
        let windows = match bindings.remove(&path) {
            Some(binding) if binding.text.raw_revision == text.raw_revision => binding.windows,
            _ => Vec::new(),
        };
        bindings.insert(
            path,
            Binding {
                text,
                established,
                windows,
            },
        );
    }
    /// Records a text read window when the binding still has the same raw
    /// revision.
    pub(crate) fn record_window(&self, path: &Path, raw_revision: &[u8; 32], window: ReadWindow) {
        let mut bindings = self.bindings.lock().unwrap();
        let Some(binding) = bindings.get_mut(path) else {
            return;
        };
        if binding.text.raw_revision != *raw_revision {
            return;
        }
        binding.windows.push(window);
        if binding.windows.len() > 64 {
            binding.windows.remove(0);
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
    ) -> Result<bool, HostError> {
        let windows: Vec<ReadWindow> = {
            let bindings = self.bindings.lock().unwrap();
            let Some(binding) = bindings.get(path) else {
                return Ok(false);
            };
            if binding.text.raw_revision != *raw_revision {
                return Ok(false);
            }
            binding
                .windows
                .iter()
                .filter(|window| same_encoding(&window.encoding, encoding))
                .cloned()
                .collect()
        };
        if windows.is_empty() {
            return Ok(false);
        }
        let mut intervals = Vec::with_capacity(windows.len());
        for window in windows {
            if self.in_context(window.established).await? {
                intervals.push((window.offset, window.offset.saturating_add(window.limit)));
            }
        }
        intervals.sort_unstable();
        let end = offset.saturating_add(limit);
        let mut cursor = offset;
        for (start, stop) in intervals {
            if stop <= cursor {
                continue;
            }
            if start > cursor {
                return Ok(false);
            }
            cursor = cursor.max(stop);
            if cursor >= end {
                return Ok(true);
            }
        }
        Ok(cursor >= end)
    }
    /// Whether no completed `context/compaction` on this branch cut at or after
    /// the operation that ran when the branch reached `established`.
    ///
    /// `established` is the branch's last sequence when the operation started,
    /// after its tool call committed, and no legal cut separates a tool call
    /// from its result. So a `retain_from` in this range lies after the
    /// operation's result, and one before it keeps the result (#524). The
    /// compactions this check folds are published before it runs: the model
    /// call that led to the write tool was written after them, and a batch is
    /// published only after every batch committed before it.
    async fn in_context(&self, established: u64) -> Result<bool, HostError> {
        let now = self.timeline.sequence();
        if now <= established {
            return Ok(true);
        }
        let Some(retain_from) = self.latest_completed(established).await? else {
            return Ok(true);
        };
        let cut = self
            .timeline
            .query(chain_by_id(&retain_from))
            .await
            .map_err(|error| {
                HostError::failed(format!("Failed to read the branch timeline: {error}"))
            })?
            .positions
            .into_iter()
            .next();
        Ok(cut.is_none_or(|cut| {
            cut.branch_id != self.timeline.branch_id() || cut.sequence <= established
        }))
    }
    /// The newest completed compaction on this branch above `established`,
    /// read newest first: a compaction that completed earlier always cuts
    /// before a later one, so the newest completed one decides whether the
    /// operation survived.
    async fn latest_completed(&self, established: u64) -> Result<Option<String>, HostError> {
        let mut offset = 0;
        loop {
            let reply = self
                .timeline
                .query(TimelineQuery {
                    scope: TimelineQueryScope::Branch,
                    include_publishing: false,
                    from_event: None,
                    from_sequence: None,
                    order_by: TimelineQueryOrderBy::Sequence,
                    direction: TimelineQueryDirection::Descending,
                    kinds: vec!["context/compaction".into()],
                    flags: Vec::new(),
                    event_id: None,
                    predicate: None,
                    limit: NonZeroU64::new(COMPACTION_PAGE)
                        .expect("a page keeps at least one compaction"),
                    offset,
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
                    return Ok(Some(retain_from.clone()));
                }
            }
            if (reply.events.len() as u64) < COMPACTION_PAGE {
                return Ok(None);
            }
            offset += reply.events.len() as u64;
        }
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
