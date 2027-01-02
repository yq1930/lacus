use crate::{
    history::{
        HistoryEntry, HistoryRenderer, chain_by_id_tail, context_compaction, context_configuration,
        digest_message, newest_chain, rising_chain, truncate_middle, user_message,
    },
    host::*,
    workspace_tools::file_reads::FileReads,
};
use lacus_agent_runtime::{
    ContextHistory, Timeline, TimelineQuery, TimelineQueryDirection, TimelineQueryOrderBy,
    TimelineQueryPredicate, TimelineQueryScope,
};
use lacus_agent_types::*;
use rutis::Ctx;
use rutis::host::{CtxHost, Key};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    num::NonZeroU64,
    sync::{Arc, Mutex},
    time::Instant,
};
use tokio_util::sync::CancellationToken;

/// Share of the input budget a compaction keeps verbatim, the keyed baseline
/// included; provisional (#128, #428).
const RETAINED_SHARE: f64 = 0.25;

/// Share of the input budget the running turn's pinned inputs may take
/// (ContextCompaction §5.9); provisional (#428).
const PINNED_SHARE: f64 = 0.1;

/// Share of the input budget the whole context after a compaction is held
/// to at most (ContextCompaction §5.3); provisional (#428).
const BOUND_SHARE: f64 = 0.5;

/// Share of the input budget the digest part may take (ContextCompaction
/// §5.10); provisional (#428).
const DIGEST_SHARE: f64 = 0.05;

/// Facts one page of the compaction-reuse read keeps.
const REUSE_PAGE: u64 = 64;

/// Characters of a command the digest keeps before the cut is marked (§5.10).
const DIGEST_COMMAND_CHARS: usize = 200;

/// Turn starts one page of a cut order keeps.
const CUT_PAGE: u64 = 64;

/// Events one page of a cut window keeps.
const WINDOW_PAGE: u64 = 256;
const TOOL_RESULT_PRUNE_ABOVE: usize = 12 * 1024;
const TOOL_RESULT_PRUNE_SECONDARY_ABOVE: usize = 4 * 1024;
/// Superseded file reads are stale by definition, so a smaller result already
/// earns a compact placeholder.
const SUPERSEDED_READ_PRUNE_ABOVE: usize = 1024;
/// Share of the threshold at which an already-cold cache can prune stale tool
/// results without paying any KV cache invalidation cost.
const COLD_CACHE_PRUNE_START_SHARE: f64 = 0.50;
/// Input level near the 200K tiered-pricing cliff where hot-cache pruning is
/// justified on windows larger than 200K.
const SOFT_PRUNE_MAX_INPUT: f64 = 175_000.;
/// Minimum reclaim required for cold-cache microcompaction.
const SOFT_PRUNE_MIN_SAVED_TOKENS: f64 = 4_000.;
/// Context windows strictly above 200K can cross the 200K tiered pricing cliff.
const SOFT_PRUNE_MIN_WINDOW: f64 = 200_000.;
/// Above 240K tokens in huge-window models (e.g. 1M context), even with a warm
/// KV cache, pruning >=32K tokens of stale tool output meaningfully combats
/// long-context attention rot instead of waiting until 831K compaction.
const SOFT_PRUNE_HIGH_ROT_INPUT: f64 = 240_000.;
const HOT_ROT_MIN_SAVED_TOKENS: f64 = 32_000.;
/// Minimum reclaim required before invalidating a still-hot KV cache near the
/// 200K cliff, avoiding repeated 4K churn that costs far more to rewrite.
const HOT_CLIFF_MIN_SAVED_TOKENS: f64 = 20_000.;
const HOT_CLIFF_MIN_SAVED_SHARE: f64 = 0.15;
const DEFAULT_CACHE_TTL_MS: u64 = 5 * 60 * 1_000;
const OPENAI_GPT6_CACHE_TTL_MS: u64 = 30 * 60 * 1_000;
const EXTENDED_CACHE_TTL_MS: u64 = 60 * 60 * 1_000;
const OPENAI_24H_CACHE_TTL_MS: u64 = 24 * 60 * 60 * 1_000;
/// Equivalent bytes of one image for tool-result pruning, matching the
/// model estimate of about 1,600 tokens per image.
const TOOL_RESULT_IMAGE_BYTES: usize = 6_400;
const TOOL_RESULT_KEEP: usize = 1536;
const TOOL_RESULT_PRUNE_LIMIT: usize = 64;
const TOOL_RESULT_PRUNE_TARGET_SHARE: f64 = 0.65;
const KEEP_RECENT_TOOL_RESULTS: usize = 6;
const KEEP_RECENT_SECONDARY: usize = 10;

#[derive(Default)]
struct PruneState {
    checkpoint_id: Option<String>,
    /// Pruned `ToolResult` history entries keyed by globally unique `entry.id`.
    pruned_calls: HashSet<String>,
    /// Pruned assistant `ToolUse` parts keyed by `(entry.id, tool_use_id)`.
    pruned_tool_uses: HashSet<(String, String)>,
    /// Resolved `step/tool-use-start` event ids keyed by `ToolResult` `entry.id`.
    call_event_ids: HashMap<String, String>,
    /// `ToolResult` `entry.id`s whose `step/tool-use-start` is absent from the
    /// chain of the current checkpoint epoch, so they are not scanned again.
    missing_call_event_ids: HashSet<String>,
    /// The exact pruned messages by `entry.id` for the current checkpoint
    /// epoch, so redisplaying the same result keeps one `Arc<Message>`.
    pruned_messages: HashMap<String, Arc<Message>>,
    /// Cached pruned assistant `ToolUse` messages keyed by entry id and count
    /// of pruned tool-use ids inside the message, preserving stable `Arc`
    /// pointers across steps.
    pruned_assistant_messages: HashMap<String, (usize, Arc<Message>)>,
    /// Whether the state was hydrated from the latest persisted `model/call`
    /// in this process, so a restored session reuses its pruned prefix.
    hydrated: bool,
}

pub(crate) struct ContextPolicy {
    pub timeline: Arc<Timeline>,
    pub resolver: Arc<dyn ResolveContextModel>,
    pub strategy: Arc<dyn CompactionStrategy>,
    pub history: Arc<HistoryRenderer>,
    /// The latest prepared request and its estimate, so `validate` checks
    /// it without reading the context again; derived, a miss reads it.
    prepared: Mutex<Option<(Arc<ModelRequest>, f64)>>,
    /// Monotonic pre-compaction pruning state for the current checkpoint
    /// epoch.
    prune: Mutex<PruneState>,
    /// The committed `model/call` event the request came from: its sequence
    /// and id place the cached request in a facts list like a store read.
    last_call_event: Mutex<Option<Arc<AgentEvent>>>,
    /// The branch's file read windows, looked up when the policy runs so the
    /// assembly order of WorkspaceTools and this part does not matter.
    file_reads: Option<(Ctx, Key<FileReads>)>,
}
pub(crate) struct Estimate {
    pub input: f64,
    pub source: BaselineSource,
    baseline: Option<f64>,
    delta: Option<f64>,
}

struct PrunedCandidate {
    request: Arc<ModelRequest>,
    newly_pruned: Vec<(String, String, Arc<Message>)>,
    newly_pruned_uses: Vec<(String, String)>,
    estimate: Estimate,
    projected: f64,
}

/// Only Anthropic Claude and Gemini Pro models have a 200K tiered-pricing cliff
/// where invalidating a warm KV cache at 175K–200K saves money; flat-rate 1M
/// models (DeepSeek, GLM, Kimi, Qwen, OpenAI) should preserve their warm cache
/// until the high-rot guard (>=240K) or full compaction threshold.
fn has_200k_pricing_cliff(request: &ModelRequest) -> bool {
    let provider = request.provider_id.to_ascii_lowercase();
    let model = request.model_id.to_ascii_lowercase();
    provider.contains("anthropic")
        || model.contains("claude")
        || (model.contains("gemini") && model.contains("pro"))
}

/// The caller of a compaction step and its reason; the ids and `through`
/// are written into both facts.
pub(crate) struct CompactionStep {
    pub turn_id: Option<String>,
    pub request_id: Option<String>,
    pub command: Option<u64>,
    pub through: u64,
    pub trigger: CompactionTrigger,
    pub provider_budget: Option<ProviderOutputBudgetFacts>,
    pub instructions: Option<String>,
}

/// A request's context at a fixed boundary, projected under the compaction
/// in effect for it.
/// The context a policy preparation consumes. The full history is retained
/// only for compaction snapshots; streamed preparations omit it.
pub(crate) struct PolicyContext {
    configuration: Option<ContextConfiguredData>,
    compaction: Option<ContextCompactionData>,
    full: Option<ContextHistory>,
    /// Root first: how positions compare across branches.
    branches: Vec<String>,
    /// The position of the in-effect cut, when the stream resolved it.
    compaction_cut: Option<TimelinePosition>,
    /// The id of the active completed compaction event, when one exists.
    compaction_id: Option<String>,
}

impl PolicyContext {
    pub fn from_context(context: ContextHistory) -> Self {
        let configuration = context_configuration(&context);
        let compaction = context_compaction(&context).cloned();
        let compaction_id = context
            .events
            .iter()
            .rev()
            .find_map(|event| match &event.kind {
                EventKind::ContextCompaction(data)
                    if matches!(data.outcome, ContextCompactionResult::Completed { .. }) =>
                {
                    Some(event.id.clone())
                }
                _ => None,
            });
        let mut branches: Vec<String> = Vec::new();
        for position in &context.positions {
            if !branches.contains(&position.branch_id) {
                branches.push(position.branch_id.clone());
            }
        }
        Self {
            configuration,
            compaction,
            full: Some(context),
            branches,
            compaction_cut: None,
            compaction_id,
        }
    }

    pub fn from_stream(streamed: &crate::history::StreamedContext) -> Self {
        let compaction = streamed
            .compaction
            .as_ref()
            .and_then(|event| match &event.kind {
                EventKind::ContextCompaction(data) => Some(data.clone()),
                _ => None,
            });
        let compaction_id = match streamed.compaction.as_ref().map(|event| &event.kind) {
            Some(EventKind::ContextCompaction(data))
                if matches!(data.outcome, ContextCompactionResult::Completed { .. }) =>
            {
                streamed.compaction.as_ref().map(|event| event.id.clone())
            }
            _ => None,
        };
        Self {
            configuration: streamed.configuration.clone(),
            compaction,
            full: None,
            branches: streamed.branches.clone(),
            compaction_cut: streamed.compaction_cut.clone(),
            compaction_id,
        }
    }

    pub fn configuration(&self) -> Option<&ContextConfiguredData> {
        self.configuration.as_ref()
    }

    pub fn compaction(&self) -> Option<&ContextCompactionData> {
        self.compaction.as_ref()
    }

    pub fn messages_len(&self, history: &[HistoryEntry]) -> usize {
        crate::history::projected_messages_len(self.compaction(), history)
    }

    pub fn messages(&self, history: &[HistoryEntry]) -> Vec<Arc<Message>> {
        crate::history::projected_messages(self.compaction(), history)
    }

    /// The same messages by reference, for checks that only compare them.
    pub fn message_refs<'a>(
        &'a self,
        history: &'a [HistoryEntry],
    ) -> impl Iterator<Item = &'a Message> + 'a {
        crate::history::projected_message_refs(self.compaction(), history)
    }

    /// The index of the first entry at or after a chain position.
    pub fn position_entry(&self, history: &[HistoryEntry], position: &TimelinePosition) -> usize {
        let rank = |branch: &str| self.branches.iter().position(|name| name == branch);
        let at = (rank(&position.branch_id), position.sequence);
        history
            .iter()
            .position(|entry| (rank(&entry.position.branch_id), entry.position.sequence) >= at)
            .unwrap_or(history.len())
    }

    /// The index of the first entry a cut keeps, when the context places the
    /// cut itself: it is an entry, or the compaction in effect's cut.
    pub fn retained_entry(&self, history: &[HistoryEntry], cut: &str) -> Option<usize> {
        if let Some(index) = history.iter().position(|entry| entry.event_id == cut) {
            return Some(index);
        }
        let position = self.compaction_cut.as_ref().filter(|_| {
            self.compaction.as_ref().is_some_and(|data| {
                matches!(&data.outcome,
                    ContextCompactionResult::Completed { retain_from, .. } if retain_from == cut)
            })
        })?;
        Some(self.position_entry(history, position))
    }

    pub fn full(&self) -> Option<&ContextHistory> {
        self.full.as_ref()
    }
}

/// One fact a request's estimate compares against, with where it sits.
pub(crate) type EstimateEvent = (TimelinePosition, Arc<AgentEvent>);

/// One event a compaction step may cut at, with where it sits.
struct OrderEvent {
    id: String,
    position: TimelinePosition,
    turn_start: bool,
    /// The branch's last event at its bound: the cut that replaces everything.
    boundary: bool,
}

/// The events a compaction step chooses its cuts from: every turn start after
/// the retention rule's window and the branch's last event, in chain order.
struct CutOrder {
    /// Root first: how positions compare across branches.
    branches: Vec<String>,
    events: Vec<OrderEvent>,
}

/// The events a chosen cut needs: where the cut sits, the turn's input window
/// before it, and the tool results of the compaction in effect after it.
struct CutWindow {
    branches: Vec<String>,
    cut_position: Option<TimelinePosition>,
    positions: Vec<TimelinePosition>,
    events: Vec<Arc<AgentEvent>>,
    tool_results: Vec<(TimelinePosition, Arc<AgentEvent>)>,
}

/// The running turn's input events before any cut, fetched once per step so
/// the retention rule can count pinned inputs at every candidate cut.
struct PinWindow {
    branches: Vec<String>,
    positions: Vec<TimelinePosition>,
    events: Vec<Arc<AgentEvent>>,
}

impl PinWindow {
    fn cut_index(&self, cut: &TimelinePosition) -> usize {
        self.positions
            .iter()
            .take_while(|position| earlier(&self.branches, position, cut))
            .count()
    }
}

pub(crate) struct View {
    /// The request as built from the Timeline, with the history prefix.
    pub request: Arc<ModelRequest>,
    prefix_len: usize,
    context: PolicyContext,
    /// The entries from the cut in effect on.
    history: Vec<HistoryEntry>,
    /// The sequence the preparation reads to.
    through: u64,
    /// The events an estimate compares against, oldest first, and the ones a
    /// retry may reuse.
    events: Vec<Arc<AgentEvent>>,
    checkpoint: Option<CompactionCheckpoint>,
    /// The active completed compaction event's id, when one exists.
    checkpoint_id: Option<String>,
    /// `request` projected under `checkpoint`.
    pub prepared: Arc<ModelRequest>,
}

/// The committed result of a step and, when it completed, the request
/// projected on it, or why the committed result cannot be adopted.
pub(crate) struct Compacted {
    pub fact: Arc<AgentEvent>,
    pub request: Option<Result<Arc<ModelRequest>, HostError>>,
}

/// A completed strategy result composed on the view: its cut, the running
/// turn's pins, the projected request and the tokens it counts.
struct Composed {
    retain_from: String,
    replacement: Vec<Message>,
    parts: Option<ReplacementParts>,
    /// The digest's entries as data, when the replacement carries a digest
    /// message (§5.10).
    digest: Option<DigestEntries>,
    /// The `input/message` id of each pinned message, in order (§5.9).
    ids: Option<Vec<String>>,
    baseline: Arc<[ContextBaselineEntry]>,
    /// The index in the view's history of the first kept entry.
    kept: usize,
    tokens: f64,
}

/// What one strategy pass produced, composed or not.
enum StepOutcome {
    Completed {
        composed: Composed,
        diagnostics: StrategyDiagnostics,
    },
    Skipped {
        reason: String,
        diagnostics: StrategyDiagnostics,
    },
    Failed {
        retain_from: Option<String>,
        estimated_output_tokens: Option<f64>,
        error: String,
        diagnostics: Option<StrategyDiagnostics>,
    },
    Cancelled {
        reason: String,
    },
}

/// One pass of a compaction: the view it composes on, the turn it pins, and
/// the entries and cuts it may keep. A re-plan passes the entries from the
/// first result's cut on and starts its kept entries at that result's.
struct Pass<'a> {
    view: &'a View,
    model: &'a dyn ContextModel,
    /// The running turn and the pins it already carries (§5.9).
    turn: Option<(&'a str, Option<&'a CarriedPins>)>,
    recovery: bool,
    history: &'a [HistoryEntry],
    /// The index in the view's history where `history` starts.
    offset: usize,
    cuts: &'a [CompactionCut],
}

impl Pass<'_> {
    fn compose(
        &self,
        window: &CutWindow,
        retain_from: String,
        strategy_messages: Vec<Message>,
    ) -> Result<Composed, &'static str> {
        let within = self.cuts.iter().any(|cut| cut.within_limit);
        let cut = self
            .cuts
            .iter()
            .find(|cut| cut.retain_from == retain_from)
            .ok_or_else(|| {
                if window.events.iter().any(|event| event.id == retain_from) {
                    "Compaction cut separates a tool call from its results or context."
                } else {
                    "Compaction cut is outside the fixed context history."
                }
            })?;
        if !(cut.within_limit || (!within && (self.recovery || cut.entry < self.history.len()))) {
            return Err("Compaction cut lies inside the retained tail.");
        }
        let pinned = pinned_inputs(self.view, Some(window), self.turn, &retain_from, self.model);
        let digest = digest_entries(self.view, window, self.model);
        let message = digest
            .as_ref()
            .map(|digest| digest_message(&digest.entries, digest.dropped));
        let parts =
            (!pinned.messages.is_empty() || message.is_some()).then_some(ReplacementParts {
                strategy: strategy_messages.len() as u64,
                digest: message.is_some() as u64,
            });
        let mut replacement = strategy_messages;
        replacement.extend(message);
        replacement.extend(pinned.messages);
        let kept = self.offset + cut.entry;
        let baseline = self.view.history[kept - 1].baseline.clone();
        let tokens = self
            .view
            .compacted(self.model, kept, &replacement, &baseline)
            .1;
        Ok(Composed {
            retain_from,
            replacement,
            parts,
            digest,
            ids: pinned.ids,
            baseline,
            kept,
            tokens,
        })
    }
}

fn checkpoint(data: &ContextCompactionData) -> Option<CompactionCheckpoint> {
    match &data.outcome {
        ContextCompactionResult::Completed {
            retain_from,
            replacement,
            context_baseline,
            replacement_parts,
            ..
        } => Some(CompactionCheckpoint {
            retain_from: retain_from.clone(),
            replacement: replacement.clone().into(),
            context_baseline: context_baseline.clone().into(),
            replacement_parts: *replacement_parts,
        }),
        _ => None,
    }
}

/// The request a preparation at this boundary would start from: the latest
/// adopted configuration and system with the projected messages. Tools are
/// declared but not bound; nothing executes them.
pub(crate) fn configured_request(
    context: &PolicyContext,
    history: &[HistoryEntry],
) -> Option<Arc<ModelRequest>> {
    let data = context.configuration()?;
    Some(Arc::new(
        ModelSettings {
            provider_id: data.settings.provider_id.clone(),
            model_id: data.settings.model_id.clone(),
            capability_snapshot: data.settings.capability_snapshot.clone(),
            tools: data.settings.tools.clone().map(Arc::new),
            system: data.system.clone().map(Arc::new),
            config: data.settings.config.clone(),
            metadata: data.settings.metadata.clone(),
        }
        .request(context.messages(history)),
    ))
}

fn with_publishing(mut query: TimelineQuery, include_publishing: bool) -> TimelineQuery {
    query.include_publishing = include_publishing;
    query
}

impl ContextPolicy {
    /// The policy exists when both hosts are bound; one without the other
    /// is an assembly defect.
    pub fn bind(
        timeline: &Arc<Timeline>,
        model: &ContextModelHost,
        strategy: &CompactionStrategyHost,
        history: &Arc<HistoryRenderer>,
        file_reads: Option<(Ctx, Key<FileReads>)>,
    ) -> Result<Option<Self>, String> {
        match (&model.0, &strategy.0) {
            (Some(resolver), Some(strategy)) => Ok(Some(Self {
                timeline: timeline.clone(),
                resolver: resolver.clone(),
                strategy: strategy.clone(),
                history: history.clone(),
                prepared: Mutex::new(None),
                prune: Mutex::new(PruneState::default()),
                last_call_event: Mutex::new(None),
                file_reads,
            })),
            (None, None) => Ok(None),
            _ => Err("ContextModelHost and CompactionStrategyHost must be bound together".into()),
        }
    }

    fn file_reads(&self) -> Option<Arc<FileReads>> {
        let (ctx, key) = self.file_reads.as_ref()?;
        ctx.get_at(key)
    }

    pub(crate) fn remember_call_event(&self, event: Arc<AgentEvent>) {
        *self.last_call_event.lock().unwrap() = Some(event);
    }

    fn cached_call_event(&self, request_id: &str) -> Option<Arc<AgentEvent>> {
        let event = self.last_call_event.lock().unwrap();
        let event = event.as_ref()?;
        matches!(&event.kind, EventKind::ModelCall(data) if data.request_id == request_id)
            .then(|| event.clone())
    }

    /// Projects `request` under the compaction in effect: the context's own,
    /// or a later one of the same source that a retry reuses (`reusable`).
    /// A reused cut the context's order does not carry is placed by one
    /// by-id read: the order holds the anchors, not every turn start.
    pub async fn view(
        &self,
        request: Arc<ModelRequest>,
        context: PolicyContext,
        history: Vec<HistoryEntry>,
        through: u64,
        events: Vec<Arc<AgentEvent>>,
        reusable: Vec<Arc<AgentEvent>>,
    ) -> Result<View, HostError> {
        let prefix_len = context.messages_len(&history);
        let mut reused = None;
        for event in reusable.iter().rev() {
            let EventKind::ContextCompaction(data) = &event.kind else {
                continue;
            };
            let Some(checkpoint) = checkpoint(data) else {
                continue;
            };
            let kept = match context.retained_entry(&history, &checkpoint.retain_from) {
                Some(kept) => kept,
                None => {
                    let Some(position) = self
                        .cut_position(&checkpoint.retain_from, through > self.timeline.sequence())
                        .await?
                    else {
                        continue;
                    };
                    context.position_entry(&history, &position)
                }
            };
            reused = Some((checkpoint, kept, event.id.clone()));
            break;
        }
        let (history, checkpoint, prepared, checkpoint_id) = match reused {
            Some((checkpoint, kept, event_id)) => {
                let history = history[kept..].to_vec();
                let prepared = project(
                    &request,
                    prefix_len,
                    &checkpoint.replacement,
                    &checkpoint.context_baseline,
                    &history,
                );
                (history, Some(checkpoint), prepared, Some(event_id))
            }
            None => (
                history,
                context.compaction().and_then(checkpoint),
                request.clone(),
                context.compaction_id.clone(),
            ),
        };
        let mut events = events;
        events.extend(reusable);
        Ok(View {
            request,
            prefix_len,
            context,
            history,
            through,
            events,
            checkpoint,
            checkpoint_id,
            prepared,
        })
    }

    /// Where the event `cut` sits in the branch chain, read by its id.
    async fn cut_position(
        &self,
        cut: &str,
        include_tail: bool,
    ) -> Result<Option<TimelinePosition>, HostError> {
        self.timeline
            .query(chain_by_id_tail(cut, include_tail))
            .await
            .map(|reply| reply.positions.into_iter().next())
            .map_err(|error| HostError::failed(error.to_string()))
    }

    /// The index of the first entry a cut keeps, resolving a cut the history
    /// and the compaction in effect do not place with one by-id read.
    async fn kept_entry(&self, view: &View, cut: &str) -> Result<usize, HostError> {
        if let Some(kept) = view.context.retained_entry(&view.history, cut) {
            return Ok(kept);
        }
        let include_tail = view.through > self.timeline.sequence();
        let position = self
            .cut_position(cut, include_tail)
            .await?
            .ok_or_else(|| {
                HostError::failed(format!("Compaction cut {cut} is outside the branch chain"))
            })?;
        Ok(view.context.position_entry(&view.history, &position))
    }

    /// The events a compaction step chooses its cuts from: every turn start
    /// after the retention rule's window and the branch's last event at the
    /// preparation's bound, in chain order.
    async fn cut_order(
        &self,
        view: &View,
        model: &dyn ContextModel,
    ) -> Result<CutOrder, HostError> {
        let through = view.through;
        let include_tail = through > self.timeline.sequence();
        let own_branch = self.timeline.branch_id();
        let branches: Vec<String> = self
            .timeline
            .segments(through)
            .map_err(|error| HostError::failed(error.to_string()))?
            .into_iter()
            .map(|(branch, _)| branch)
            .collect();
        let window = cut_window(&view.history, model);
        let mut events = Vec::new();
        let mut cursor = window.map(|entry| entry.event_id.clone());
        let mut boundary: Option<String> = None;
        loop {
            let page = self
                .timeline
                .query(with_publishing(
                    rising_chain(
                        cursor.as_deref(),
                        vec!["turn/start".into()],
                        0,
                        CUT_PAGE + 1,
                    ),
                    include_tail,
                ))
                .await
                .map_err(|error| HostError::failed(error.to_string()))?;
            let short = (page.events.len() as u64) <= CUT_PAGE;
            let mut last_id = None;
            let mut passed = false;
            for (event, position) in page.events.into_iter().zip(page.positions) {
                if boundary.as_deref() == Some(event.id.as_str()) {
                    continue;
                }
                if position.branch_id == own_branch && position.sequence > through {
                    passed = true;
                    break;
                }
                last_id = Some(event.id.clone());
                events.push(OrderEvent {
                    id: event.id.clone(),
                    position,
                    turn_start: true,
                    boundary: false,
                });
            }
            if short || passed {
                break;
            }
            let Some(id) = last_id else {
                break;
            };
            cursor = Some(id.clone());
            boundary = Some(id);
        }
        let page = self
            .timeline
            .query(with_publishing(
                newest_chain(None, Some(through), None, 1),
                include_tail,
            ))
            .await
            .map_err(|error| HostError::failed(error.to_string()))?;
        if let Some((event, position)) = page.events.into_iter().zip(page.positions).next()
            && position.branch_id == own_branch
        {
            events.push(OrderEvent {
                id: event.id.clone(),
                position,
                turn_start: matches!(&event.kind, EventKind::TurnStart(_)),
                boundary: true,
            });
        }
        let rank = |branch: &str| branches.iter().position(|name| name == branch);
        events.sort_by_key(|event| (rank(&event.position.branch_id), event.position.sequence));
        Ok(CutOrder { branches, events })
    }

    /// Whether at least `RETAINED_SHARE × B` of new history has accumulated
    /// since the branch's latest compaction attempt, of any trigger and any
    /// outcome (ContextCompaction §5.6).
    async fn regrown(&self, view: &View, model: &dyn ContextModel) -> Result<bool, HostError> {
        let include_tail = view.through > self.timeline.sequence();
        let page = self
            .timeline
            .query(with_publishing(
                newest_chain(
                    Some("context/compaction-start"),
                    Some(view.through),
                    None,
                    1,
                ),
                include_tail,
            ))
            .await
            .map_err(|error| HostError::failed(error.to_string()))?;
        let start =
            page.events
                .into_iter()
                .zip(page.positions)
                .next()
                .and_then(|(event, position)| match &event.kind {
                    EventKind::ContextCompactionStart(data) => Some((position, data.through)),
                    _ => None,
                });
        Ok(regrown(
            view,
            start.as_ref().map(|(at, through)| (at, *through)),
            model,
        ))
    }

    /// The events a chosen cut needs: where the cut sits, the running turn's
    /// inputs before it, and the tool results since the compaction in effect's
    /// cut. One by-id read for the cut, one page for that compaction, then a
    /// page range for the turn's window and one for the tool results.
    async fn cut_window(
        &self,
        view: &View,
        turn_id: &str,
        cut: &str,
    ) -> Result<CutWindow, HostError> {
        let branches = view.context.branches.clone();
        let include_tail = view.through > self.timeline.sequence();
        let reply = self
            .timeline
            .query(chain_by_id_tail(cut, include_tail))
            .await
            .map_err(|error| HostError::failed(error.to_string()))?;
        let cut_position = reply.positions.first().cloned();
        let mut events: Vec<(TimelinePosition, Arc<AgentEvent>)> =
            reply.positions.into_iter().zip(reply.events).collect();
        let previous = view
            .checkpoint
            .as_ref()
            .map(|checkpoint| checkpoint.retain_from.clone());
        let previous = match &previous {
            Some(previous) => self
                .cut_position(previous, include_tail)
                .await?
                .map(|position| (previous.clone(), position)),
            None => None,
        };
        let turn = if turn_id.is_empty() {
            None
        } else {
            let reply = self
                .timeline
                .query(with_publishing(
                    newest_chain(
                        Some("turn/start"),
                        Some(view.through),
                        Some(TimelineQueryPredicate {
                            path: "turn_id".into(),
                            value: json!(turn_id),
                        }),
                        1,
                    ),
                    include_tail,
                ))
                .await
                .map_err(|error| HostError::failed(error.to_string()))?;
            reply.events.into_iter().zip(reply.positions).next()
        };
        if let (Some((turn, _)), Some(at)) = (&turn, &cut_position) {
            let window = [
                "turn/start".to_owned(),
                "input/message".to_owned(),
                "input/consumed".to_owned(),
            ]
            .to_vec();
            let mut cursor = Some(turn.id.clone());
            let mut boundary: Option<String> = None;
            loop {
                let page = self
                    .timeline
                    .query(with_publishing(
                        rising_chain(
                            cursor.as_deref(),
                            window.clone(),
                            0,
                            WINDOW_PAGE + 1,
                        ),
                        include_tail,
                    ))
                    .await
                    .map_err(|error| HostError::failed(error.to_string()))?;
                let short = (page.events.len() as u64) <= WINDOW_PAGE;
                let mut last_id = None;
                let mut passed = false;
                for (event, position) in page.events.into_iter().zip(page.positions) {
                    if boundary.as_deref() == Some(event.id.as_str()) {
                        continue;
                    }
                    last_id = Some(event.id.clone());
                    if later(&branches, &position, at) {
                        passed = true;
                        break;
                    }
                    events.push((position, event));
                }
                if short || passed {
                    break;
                }
                let Some(id) = last_id else {
                    break;
                };
                cursor = Some(id.clone());
                boundary = Some(id);
            }
            self.supply_inputs(&mut events).await?;
        }
        let tools = previous.as_ref().map(|(cut, _)| cut.as_str());
        let mut tool_results = Vec::new();
        let mut cursor = tools.map(str::to_owned);
        let mut boundary: Option<String> = None;
        loop {
            let page = self
                .timeline
                .query(with_publishing(
                    rising_chain(
                        cursor.as_deref(),
                        vec!["step/tool-result".to_owned()],
                        0,
                        WINDOW_PAGE + 1,
                    ),
                    include_tail,
                ))
                .await
                .map_err(|error| HostError::failed(error.to_string()))?;
            let short = (page.events.len() as u64) <= WINDOW_PAGE;
            let mut last_id = None;
            let mut passed = false;
            for (event, position) in page.events.into_iter().zip(page.positions) {
                if boundary.as_deref() == Some(event.id.as_str()) {
                    continue;
                }
                last_id = Some(event.id.clone());
                if let Some(at) = &cut_position
                    && later(&branches, &position, at)
                {
                    passed = true;
                    break;
                }
                tool_results.push((position, event));
            }
            if short || passed {
                break;
            }
            let Some(id) = last_id else {
                break;
            };
            cursor = Some(id.clone());
            boundary = Some(id);
        }
        events.sort_by_key(|(position, _)| {
            let rank = branches
                .iter()
                .position(|branch| branch == &position.branch_id);
            (rank, position.sequence)
        });
        events.dedup_by(|(_, left), (_, right)| left.id == right.id);
        let (positions, events): (Vec<_>, Vec<_>) = events.into_iter().unzip();
        Ok(CutWindow {
            branches,
            cut_position,
            positions,
            events,
            tool_results,
        })
    }

    /// The running turn's input events through the view's bound, with the
    /// consumed inputs supplied, in chain order.
    async fn pin_window(&self, view: &View, turn_id: &str) -> Result<PinWindow, HostError> {
        let branches = view.context.branches.clone();
        let include_tail = view.through > self.timeline.sequence();
        let own_branch = self.timeline.branch_id();
        let empty = || PinWindow {
            branches: branches.clone(),
            positions: Vec::new(),
            events: Vec::new(),
        };
        if turn_id.is_empty() {
            return Ok(empty());
        }
        let reply = self
            .timeline
            .query(with_publishing(
                newest_chain(
                    Some("turn/start"),
                    Some(view.through),
                    Some(TimelineQueryPredicate {
                        path: "turn_id".into(),
                        value: json!(turn_id),
                    }),
                    1,
                ),
                include_tail,
            ))
            .await
            .map_err(|error| HostError::failed(error.to_string()))?;
        let Some(turn) = reply.events.into_iter().next() else {
            return Ok(empty());
        };
        let mut events: Vec<(TimelinePosition, Arc<AgentEvent>)> = Vec::new();
        let mut cursor = Some(turn.id.clone());
        let mut boundary: Option<String> = None;
        loop {
            let page = self
                .timeline
                .query(with_publishing(
                    rising_chain(
                        cursor.as_deref(),
                        vec![
                            "turn/start".to_owned(),
                            "input/message".to_owned(),
                            "input/consumed".to_owned(),
                        ],
                        0,
                        WINDOW_PAGE + 1,
                    ),
                    include_tail,
                ))
                .await
                .map_err(|error| HostError::failed(error.to_string()))?;
            let short = (page.events.len() as u64) <= WINDOW_PAGE;
            let mut last_id = None;
            let mut passed = false;
            for (event, position) in page.events.into_iter().zip(page.positions) {
                if boundary.as_deref() == Some(event.id.as_str()) {
                    continue;
                }
                if position.branch_id == own_branch && position.sequence > view.through {
                    passed = true;
                    break;
                }
                last_id = Some(event.id.clone());
                events.push((position, event));
            }
            if short || passed {
                break;
            }
            let Some(id) = last_id else {
                break;
            };
            cursor = Some(id.clone());
            boundary = Some(id);
        }
        self.supply_inputs(&mut events).await?;
        events.sort_by_key(|(position, _)| {
            let rank = branches
                .iter()
                .position(|branch| branch == &position.branch_id);
            (rank, position.sequence)
        });
        events.dedup_by(|(_, left), (_, right)| left.id == right.id);
        let (positions, events): (Vec<_>, Vec<_>) = events.into_iter().unzip();
        Ok(PinWindow {
            branches,
            positions,
            events,
        })
    }

    /// Adds the `input/message` of every input the window consumed that was
    /// written before the window started, so a pin names what the model saw.
    async fn supply_inputs(
        &self,
        events: &mut Vec<(TimelinePosition, Arc<AgentEvent>)>,
    ) -> Result<(), HostError> {
        let consumed: Vec<String> = events
            .iter()
            .filter_map(|(_, event)| match &event.kind {
                EventKind::InputConsumed(data) => Some(data.input_id.clone()),
                _ => None,
            })
            .collect();
        for id in consumed {
            if events.iter().any(|(_, event)| event.id == id) {
                continue;
            }
            let reply = self
                .timeline
                .query(chain_by_id_tail(&id, true))
                .await
                .map_err(|error| HostError::failed(error.to_string()))?;
            events.extend(reply.positions.into_iter().zip(reply.events));
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn prepare(
        &self,
        request: Arc<ModelRequest>,
        source: &ContextPrepareData,
        context: PolicyContext,
        history: Vec<HistoryEntry>,
        events: Vec<Arc<AgentEvent>>,
        cancel: CancellationToken,
        cancelled: &(dyn Fn() -> String + Sync),
    ) -> Result<Arc<ModelRequest>, HostError> {
        let (request, max_tokens_escalated) = strip_max_tokens_escalated(request);
        let model = self
            .resolver
            .resolve(request.clone(), cancel.clone())
            .await?;
        let request = if max_tokens_escalated {
            request
        } else {
            within_output(request, model.as_ref())
        };
        let (request, input) = self
            .prepare_estimated(
                request,
                model.clone(),
                source,
                context,
                history,
                events,
                cancel,
                cancelled,
            )
            .await?;
        let request = if max_tokens_escalated {
            within_escalated_output(request, model.as_ref(), input)
        } else {
            request
        };
        *self.prepared.lock().unwrap() = Some((request.clone(), input));
        Ok(request)
    }

    /// The prepared request and the trigger's estimate of it.
    #[allow(clippy::too_many_arguments)]
    async fn prepare_estimated(
        &self,
        request: Arc<ModelRequest>,
        model: Arc<dyn ContextModel>,
        source: &ContextPrepareData,
        context: PolicyContext,
        history: Vec<HistoryEntry>,
        events: Vec<Arc<AgentEvent>>,
        cancel: CancellationToken,
        cancelled: &(dyn Fn() -> String + Sync),
    ) -> Result<(Arc<ModelRequest>, f64), HostError> {
        let boundary = history.last().map(|entry| entry.id.clone());
        // An earlier attempt of this turn wrote these facts; they may still be
        // waiting for publication, so the read adds the branch's tail.
        let mut reusable = Vec::new();
        if self.timeline.committed() > source.through {
            let mut from = source.through.saturating_add(1);
            loop {
                let reply = self
                    .timeline
                    .query(TimelineQuery {
                        omit_request_bodies: false,
                        scope: TimelineQueryScope::Branch,
                        include_publishing: true,
                        from_event: None,
                        from_sequence: Some(from),
                        order_by: TimelineQueryOrderBy::Sequence,
                        direction: TimelineQueryDirection::Ascending,
                        kinds: vec!["context/compaction".into(), "context/budget".into()],
                        flags: Vec::new(),
                        event_id: None,
                        predicate: Some(TimelineQueryPredicate {
                            path: "turn_id".into(),
                            value: json!(source.turn_id),
                        }),
                        limit: NonZeroU64::new(REUSE_PAGE)
                            .expect("a page keeps at least one event"),
                        offset: 0,
                    })
                    .await
                    .map_err(|e| HostError::failed(e.to_string()))?;
                let short = (reply.events.len() as u64) < REUSE_PAGE;
                let last = reply.events.last().map(|event| event.sequence);
                reusable.extend(reply.events.into_iter().filter(|event| match &event.kind {
                    EventKind::ContextCompaction(data) => data.through == source.through,
                    EventKind::ContextBudget(_) => true,
                    _ => unreachable!("the read selects the two compaction facts"),
                }));
                match last {
                    Some(last) if !short => from = last + 1,
                    _ => break,
                }
            }
        }
        let mut view = self
            .view(request, context, history, source.through, events, reusable)
            .await?;
        let model = if view.request.provider_id == view.prepared.provider_id
            && view.request.model_id == view.prepared.model_id
            && view.request.capability_snapshot == view.prepared.capability_snapshot
        {
            model
        } else {
            self.resolver
                .resolve(view.prepared.clone(), cancel.clone())
                .await?
        };
        check_cancel(&cancel)?;
        self.apply_pruned(&mut view, source.recovery.is_some())
            .await?;
        let mut estimate = self.estimate(&view.prepared, model.as_ref(), &view.events)?;
        let mut ready = view.prepared.clone();
        let mut pruned_candidate: Option<PrunedCandidate> = None;
        let mut hard_pruned = false;
        if source.recovery.is_none()
            && estimate.input >= model.threshold_tokens()
            && let Some((pruned, newly_pruned, newly_pruned_uses, projected)) = self
                .pruned_request(
                    &view,
                    &source.turn_id,
                    model.as_ref(),
                    estimate.input,
                    0.0,
                    &cancel,
                )
                .await?
        {
            let pruned_estimate = self.estimate(&pruned, model.as_ref(), &view.events)?;
            if !newly_pruned.is_empty() || !newly_pruned_uses.is_empty() {
                if pruned_estimate.input.max(projected) < model.threshold_tokens() {
                    self.commit_pruned(&view, newly_pruned, newly_pruned_uses);
                    view.prepared = pruned.clone();
                    ready = pruned;
                    estimate = pruned_estimate;
                    hard_pruned = true;
                } else {
                    pruned_candidate = Some(PrunedCandidate {
                        request: pruned,
                        newly_pruned,
                        newly_pruned_uses,
                        estimate: pruned_estimate,
                        projected,
                    });
                }
            }
        }
        if !hard_pruned && source.recovery.is_none() && estimate.input < model.threshold_tokens() {
            let threshold = model.threshold_tokens();
            let cache_cold = cache_is_cold(&view.prepared, &view.events);
            let pricing_cliff = has_200k_pricing_cliff(&view.prepared);
            let (eligible, min_saved) = if cache_cold {
                let cold_start = threshold * COLD_CACHE_PRUNE_START_SHARE;
                (
                    estimate.input >= cold_start && cold_start < threshold,
                    SOFT_PRUNE_MIN_SAVED_TOKENS,
                )
            } else if pricing_cliff {
                let hot_eligible = model.context_window() > SOFT_PRUNE_MIN_WINDOW
                    && estimate.input >= SOFT_PRUNE_MAX_INPUT
                    && SOFT_PRUNE_MAX_INPUT < threshold;
                let hot_min_saved =
                    HOT_CLIFF_MIN_SAVED_TOKENS.max(estimate.input * HOT_CLIFF_MIN_SAVED_SHARE);
                (hot_eligible, hot_min_saved)
            } else {
                let hot_eligible = model.context_window() > SOFT_PRUNE_MIN_WINDOW
                    && estimate.input >= SOFT_PRUNE_HIGH_ROT_INPUT
                    && SOFT_PRUNE_HIGH_ROT_INPUT < threshold;
                (hot_eligible, HOT_ROT_MIN_SAVED_TOKENS)
            };
            if eligible
                && let Some((pruned, newly_pruned, newly_pruned_uses, projected)) = self
                    .pruned_request(
                        &view,
                        &source.turn_id,
                        model.as_ref(),
                        estimate.input,
                        min_saved,
                        &cancel,
                    )
                    .await?
            {
                // Measure net token savings on the same FullEstimate basis so
                // ProviderBaseline vs FullEstimate drift never causes false
                // cache invalidations or suppresses real reclaim.
                let before_tokens = model.count_tokens(&view.prepared);
                let after_tokens = model.count_tokens(&pruned);
                let saved_tokens = (before_tokens - after_tokens).max(0.0);
                if (!newly_pruned.is_empty() || !newly_pruned_uses.is_empty())
                    && saved_tokens >= min_saved
                {
                    let pruned_estimate = self.estimate(&pruned, model.as_ref(), &view.events)?;
                    let conservative_input = pruned_estimate.input.max(projected);
                    // In hot-cache mode, commit pruning when it drops a
                    // cliff-priced model below 200K OR when a huge-window
                    // session (>=240K) reclaims a large stale-output block
                    // (>=32K tokens) to prevent long-context attention rot.
                    let breaks_high_rot = estimate.input >= SOFT_PRUNE_HIGH_ROT_INPUT
                        && saved_tokens >= HOT_ROT_MIN_SAVED_TOKENS;
                    if conservative_input < threshold
                        && (cache_cold
                            || (pricing_cliff && conservative_input < SOFT_PRUNE_MIN_WINDOW)
                            || breaks_high_rot)
                    {
                        self.commit_pruned(&view, newly_pruned, newly_pruned_uses);
                        view.prepared = pruned.clone();
                        ready = pruned;
                        estimate = pruned_estimate;
                    }
                }
            }
        }
        let budget = input_budget(model.as_ref());
        if pruned_candidate.as_ref().is_some_and(|candidate| {
            estimate.input > budget && candidate.estimate.input.max(candidate.projected) <= budget
        }) {
            let candidate = pruned_candidate.take().expect("checked candidate");
            self.commit_pruned(&view, candidate.newly_pruned, candidate.newly_pruned_uses);
            self.record_budget(source, &boundary, &candidate.estimate, model.as_ref())?;
            return Ok((candidate.request, candidate.estimate.input));
        }
        let provider_budget = source.recovery.clone().or_else(|| {
            (estimate.input > input_budget(model.as_ref())).then(|| ProviderOutputBudgetFacts {
                input_tokens: estimate.input,
                context_window: model.context_window(),
                requested_max_tokens: model.output_tokens(),
                allowed_max_tokens: (model.context_window() - estimate.input).max(0.),
                ratio: 1.,
            })
        });
        let recovery = provider_budget.is_some();
        if !recovery && estimate.input < model.threshold_tokens() {
            self.record_budget(source, &boundary, &estimate, model.as_ref())?;
            return Ok((ready, estimate.input));
        }
        if !recovery && !self.regrown(&view, model.as_ref()).await? {
            if let Some(candidate) = pruned_candidate.take() {
                self.commit_pruned(&view, candidate.newly_pruned, candidate.newly_pruned_uses);
                ready = candidate.request;
                estimate = candidate.estimate;
            }
            self.record_budget(source, &boundary, &estimate, model.as_ref())?;
            return Ok((ready, estimate.input));
        }
        let step = CompactionStep {
            turn_id: Some(source.turn_id.clone()),
            request_id: Some(source.request_id.clone()),
            command: None,
            through: source.through,
            trigger: if recovery {
                CompactionTrigger::ProviderOutputBudgetExhausted
            } else {
                CompactionTrigger::Threshold
            },
            provider_budget,
            instructions: None,
        };
        self.record_budget(source, &boundary, &estimate, model.as_ref())?;
        let compacted = self
            .compact_step(
                step,
                &view,
                model.clone(),
                &estimate,
                cancel.clone(),
                cancelled,
            )
            .await?;
        check_cancel(&cancel)?;
        let EventKind::ContextCompaction(data) = &compacted.fact.kind else {
            unreachable!("a compaction step commits a compaction")
        };
        match (&data.outcome, compacted.request) {
            (_, Some(request)) => {
                let request = request?;
                let input = model.count_tokens(&request);
                if recovery && input > input_budget(model.as_ref()) {
                    return Err(recovery_overflow(&data.outcome, model.as_ref(), &view));
                }
                Ok((request, input))
            }
            (ContextCompactionResult::Cancelled { reason }, _) => {
                Err(HostError::Cancelled(reason.clone()))
            }
            (ContextCompactionResult::Failed { error, .. }, _) if recovery => {
                Err(HostError::failed(error.clone()))
            }
            (ContextCompactionResult::Skipped { reason, .. }, _) if recovery => Err(
                HostError::failed(format!("Context recovery could not compact: {reason}")),
            ),
            _ => {
                if let Some(candidate) = pruned_candidate.take() {
                    self.commit_pruned(&view, candidate.newly_pruned, candidate.newly_pruned_uses);
                    Ok((candidate.request, candidate.estimate.input))
                } else {
                    Ok((ready, estimate.input))
                }
            }
        }
    }

    fn commit_pruned(
        &self,
        view: &View,
        newly_pruned: Vec<(String, String, Arc<Message>)>,
        newly_pruned_uses: Vec<(String, String)>,
    ) {
        let mut pruned_ids = Vec::new();
        {
            let mut prune = self.prune.lock().unwrap_or_else(|error| error.into_inner());
            if prune.checkpoint_id.as_deref() == view.checkpoint_id() {
                for (entry_id, tool_use_id, message) in newly_pruned {
                    prune.pruned_calls.insert(entry_id.clone());
                    prune.pruned_messages.insert(entry_id, message);
                    pruned_ids.push(tool_use_id);
                }
                for (entry_id, tool_use_id) in newly_pruned_uses {
                    prune
                        .pruned_tool_uses
                        .insert((entry_id, tool_use_id.clone()));
                    pruned_ids.push(tool_use_id);
                }
                if !pruned_ids.is_empty() {
                    let mut live_call_ids = HashSet::new();
                    for (idx, entry) in view.history.iter().enumerate() {
                        if entry.tool_context
                            || entry.message.role != Role::ToolResult
                            || prune.pruned_calls.contains(&entry.id)
                        {
                            continue;
                        }
                        if let MessageContent::Parts(parts) = &entry.message.content {
                            for part in parts {
                                if let MessagePart::ToolResult { tool_use_id, .. } = part {
                                    let use_pruned = view.history[..idx]
                                        .iter()
                                        .rev()
                                        .find_map(|prev| {
                                            if prev.tool_context
                                                || prev.message.role != Role::Assistant
                                            {
                                                return None;
                                            }
                                            let MessageContent::Parts(prev_parts) =
                                                &prev.message.content
                                            else {
                                                return None;
                                            };
                                            prev_parts
                                                .iter()
                                                .any(|p| {
                                                    matches!(
                                                        p,
                                                        MessagePart::ToolUse { id, .. }
                                                            if id == tool_use_id
                                                    )
                                                })
                                                .then(|| {
                                                    prune.pruned_tool_uses.contains(&(
                                                        prev.id.clone(),
                                                        tool_use_id.clone(),
                                                    ))
                                                })
                                        })
                                        .unwrap_or(false);
                                    if !use_pruned {
                                        live_call_ids.insert(tool_use_id.as_str());
                                    }
                                }
                            }
                        }
                    }
                    pruned_ids.retain(|id| !live_call_ids.contains(id.as_str()));
                }
            }
        }
        if !pruned_ids.is_empty()
            && let Some(reads) = self.file_reads()
        {
            reads.invalidate_calls(&pruned_ids);
        }
    }

    fn record_budget(
        &self,
        source: &ContextPrepareData,
        boundary: &Option<String>,
        estimate: &Estimate,
        model: &dyn ContextModel,
    ) -> Result<(), HostError> {
        self.timeline
            .append(
                EventKind::ContextBudget(ContextBudgetData {
                    turn_id: source.turn_id.clone(),
                    request_id: source.request_id.clone(),
                    boundary: boundary.clone(),
                    estimated_input_tokens: estimate.input,
                    baseline_source: estimate.source,
                    baseline_prompt_tokens: estimate.baseline,
                    delta_tokens: estimate.delta,
                    context_window: model.context_window(),
                    output_tokens: model.output_tokens(),
                })
                .into(),
            )
            .map(|_| ())
            .map_err(|e| HostError::failed(e.to_string()))
    }

    async fn pruned_request(
        &self,
        view: &View,
        turn_id: &str,
        model: &dyn ContextModel,
        initial_input: f64,
        target_reclaim: f64,
        cancel: &CancellationToken,
    ) -> Result<
        Option<(
            Arc<ModelRequest>,
            Vec<(String, String, Arc<Message>)>,
            Vec<(String, String)>,
            f64,
        )>,
        HostError,
    > {
        let recall = recall_mounted(&view.prepared);
        let superseded = self
            .file_reads()
            .map(|reads| reads.superseded_calls())
            .unwrap_or_default();
        let appended = view.request.messages.len().saturating_sub(view.prefix_len);
        let Some(first) = view
            .prepared
            .messages
            .len()
            .checked_sub(appended + view.history.len())
        else {
            return Ok(None);
        };
        let candidates: Vec<ToolResultEntry<'_>> = view
            .history
            .iter()
            .enumerate()
            .filter_map(|(index, _)| tool_result_entry(view, index, first))
            .filter(|entry| {
                tool_result_size(entry.content) > TOOL_RESULT_PRUNE_SECONDARY_ABOVE
                    || has_image(entry.content)
                    || (superseded.contains(entry.tool_use_id)
                        && tool_result_size(entry.content) > SUPERSEDED_READ_PRUNE_ABOVE)
            })
            .collect();
        let branches = &view.context.branches;
        let (mut already_pruned, already_pruned_uses, mut event_ids, pruned_messages) = {
            let prune = self.prune.lock().unwrap_or_else(|error| error.into_inner());
            (
                prune.pruned_calls.clone(),
                prune.pruned_tool_uses.clone(),
                prune.call_event_ids.clone(),
                prune.pruned_messages.clone(),
            )
        };
        let has_heavy_tool_uses = view.history.iter().any(|entry| {
            !entry.tool_context
                && entry.message.role == Role::Assistant
                && matches!(&entry.message.content, MessageContent::Parts(parts)
                if parts.iter().any(|part| matches!(
                    part,
                    MessagePart::ToolUse { id, name, input, .. }
                        if !already_pruned_uses.contains(&(entry.id.clone(), id.clone()))
                            && prune_tool_use_input(name, input).is_some()
                )))
        });
        if candidates.is_empty() && !has_heavy_tool_uses {
            return Ok(None);
        }
        let (recent, recent_secondary, earliest_recent_index): (HashSet<usize>, HashSet<usize>, usize) = {
            let tool_results: Vec<usize> = view
                .history
                .iter()
                .enumerate()
                .filter_map(|(index, _)| {
                    tool_result_entry(view, index, first).map(|entry| entry.index)
                })
                .collect();
            let keep_from = tool_results.len().saturating_sub(KEEP_RECENT_TOOL_RESULTS);
            let keep_sec_from = tool_results.len().saturating_sub(KEEP_RECENT_SECONDARY);
            let mut recent_set: HashSet<usize> =
                tool_results[keep_from..].iter().copied().collect();
            let mut recent_sec_set: HashSet<usize> =
                tool_results[keep_sec_from..].iter().copied().collect();
            // Protect the entire latest parallel tool batch (all ToolResult
            // entries after the last Assistant message) even when a batch
            // exceeds KEEP_RECENT_TOOL_RESULTS / KEEP_RECENT_SECONDARY.
            if let Some(last_assistant) = view
                .history
                .iter()
                .rposition(|entry| !entry.tool_context && entry.message.role == Role::Assistant)
            {
                for &idx in tool_results.iter().rev() {
                    if idx > last_assistant {
                        recent_set.insert(idx);
                        recent_sec_set.insert(idx);
                    } else {
                        break;
                    }
                }
            }
            let earliest_recent = recent_set.iter().copied().min().unwrap_or(usize::MAX);
            (recent_set, recent_sec_set, earliest_recent)
        };
        let failed_call_ids: HashSet<&str> = view
            .history
            .iter()
            .enumerate()
            .filter_map(|(index, _)| tool_result_entry(view, index, first))
            .filter(|entry| entry.is_error == Some(true))
            .map(|entry| entry.tool_use_id)
            .collect();
        let threshold = model.threshold_tokens();
        let baseline_count = initial_input.max(model.count_tokens(&view.prepared));
        let stop_at = if initial_input < threshold {
            // Measure soft-prune reclamation on the same token-counter basis as
            // `projected` so provider-vs-local estimator deltas never cause 2-3x
            // over-pruning of active working context.
            let reclaim = target_reclaim.max(SOFT_PRUNE_MIN_SAVED_TOKENS);
            (baseline_count - reclaim).max(0.0)
        } else {
            threshold * TOOL_RESULT_PRUNE_TARGET_SHARE
        };
        let mut projected = baseline_count;
        let mut working: Option<ModelRequest> = None;
        let mut newly_pruned = Vec::new();
        let mut newly_pruned_uses = Vec::new();
        let latest_result_index = view
            .history
            .iter()
            .enumerate()
            .rev()
            .find_map(|(index, _)| tool_result_entry(view, index, first).map(|entry| entry.index));
        if !superseded.is_empty() {
            // Providers can reuse short call IDs (e.g. `call_0`) across turns.
            // Track occurrences across history so Tier 0 only prunes paired
            // `read` results and never prunes the newest occurrence of a reused
            // call ID as superseded.
            let mut call_id_occurrences: HashMap<&str, (usize, usize)> = HashMap::new();
            for index in 0..view.history.len() {
                if let Some(entry) = tool_result_entry(view, index, first) {
                    let slot = call_id_occurrences
                        .entry(entry.tool_use_id)
                        .or_insert((0, entry.index));
                    slot.0 += 1;
                    slot.1 = entry.index;
                }
            }
            // Tier 0: explicitly superseded reads (stale snapshots of edited or
            // re-read files) are reclaimed first even if within the recent window,
            // except the single newest tool result.
            let tier0: Vec<&ToolResultEntry<'_>> = candidates
                .iter()
                .filter(|entry| {
                    superseded.contains(entry.tool_use_id)
                        && tool_result_size(entry.content) > SUPERSEDED_READ_PRUNE_ABOVE
                        && !already_pruned.contains(entry.entry_id)
                        && Some(entry.index) != latest_result_index
                        && paired_tool_call(&view.history, entry.index, entry.tool_use_id)
                            .is_some_and(|(name, _)| name == "read")
                        && !call_id_occurrences
                            .get(entry.tool_use_id)
                            .is_some_and(|&(count, last_index)| {
                                count > 1 && entry.index == last_index
                            })
                })
                .collect();
            if !tier0.is_empty() {
                for entry in &tier0 {
                    if newly_pruned.len() >= TOOL_RESULT_PRUNE_LIMIT || projected <= stop_at {
                        break;
                    }
                    check_cancel(cancel)?;
                    if let Some(pruned) = prune_superseded_result(
                        view,
                        model,
                        entry,
                        &mut working,
                        &mut projected,
                        &pruned_messages,
                    ) {
                        newly_pruned.push(pruned);
                    }
                }
                for (entry_id, _, _) in &newly_pruned {
                    already_pruned.insert(entry_id.clone());
                }
                if newly_pruned.len() >= TOOL_RESULT_PRUNE_LIMIT || projected <= stop_at {
                    check_cancel(cancel)?;
                    return Ok(working.filter(|_| !newly_pruned.is_empty()).map(|request| {
                        (
                            Arc::new(request),
                            newly_pruned,
                            newly_pruned_uses,
                            projected,
                        )
                    }));
                }
            }
        }
        if !recall && !has_heavy_tool_uses {
            check_cancel(cancel)?;
            return Ok(working.filter(|_| !newly_pruned.is_empty()).map(|request| {
                (
                    Arc::new(request),
                    newly_pruned,
                    newly_pruned_uses,
                    projected,
                )
            }));
        }
        let page = self
            .timeline
            .query(newest_chain(
                Some("turn/start"),
                Some(view.through),
                None,
                4,
            ))
            .await
            .map_err(|error| HostError::failed(error.to_string()))?;
        let start = match page
            .events
            .iter()
            .zip(&page.positions)
            .find_map(|(event, position)| match &event.kind {
                EventKind::TurnStart(data) if data.turn_id == turn_id => Some(position.clone()),
                _ => None,
            }) {
            Some(start) => start,
            None => {
                let query = newest_chain(
                    Some("turn/start"),
                    Some(view.through),
                    Some(TimelineQueryPredicate {
                        path: "turn_id".into(),
                        value: json!(turn_id),
                    }),
                    1,
                );
                let turn = self
                    .timeline
                    .query(query)
                    .await
                    .map_err(|error| HostError::failed(error.to_string()))?;
                let Some(start) = turn.positions.first().cloned() else {
                    return Ok(working.filter(|_| !newly_pruned.is_empty()).map(|request| {
                        (
                            Arc::new(request),
                            newly_pruned,
                            newly_pruned_uses,
                            projected,
                        )
                    }));
                };
                start
            }
        };
        let mut large: Vec<&ToolResultEntry<'_>> = if recall {
            candidates
                .iter()
                .filter(|entry| {
                    (tool_result_size(entry.content) > TOOL_RESULT_PRUNE_ABOVE
                        || has_image(entry.content))
                        && earlier(branches, entry.position, &start)
                        && !already_pruned.contains(entry.entry_id)
                        && !recent.contains(&entry.index)
                })
                .collect()
        } else {
            Vec::new()
        };
        large.sort_by_key(|entry| (entry.is_error == Some(true), entry.index));
        let previous_start = page
            .positions
            .iter()
            .find(|position| earlier(branches, position, &start))
            .cloned();
        let mut secondary: Vec<&ToolResultEntry<'_>> = if recall {
            match previous_start {
                Some(previous_start) => candidates
                    .iter()
                    .filter(|entry| {
                        earlier(branches, entry.position, &previous_start)
                            && tool_result_size(entry.content) > TOOL_RESULT_PRUNE_SECONDARY_ABOVE
                            && !already_pruned.contains(entry.entry_id)
                            && !recent.contains(&entry.index)
                    })
                    .collect(),
                None => Vec::new(),
            }
        } else {
            Vec::new()
        };
        secondary.sort_by_key(|entry| (entry.is_error == Some(true), entry.index));
        let mut tertiary: Vec<&ToolResultEntry<'_>> = if recall {
            candidates
                .iter()
                .filter(|entry| {
                    (tool_result_size(entry.content) > TOOL_RESULT_PRUNE_ABOVE
                        || has_image(entry.content))
                        && !earlier(branches, entry.position, &start)
                        && !already_pruned.contains(entry.entry_id)
                        && !recent.contains(&entry.index)
                })
                .collect()
        } else {
            Vec::new()
        };
        tertiary.sort_by_key(|entry| (entry.is_error == Some(true), entry.index));
        // Tier 3b: Single-turn long chains (30–100+ tool calls in one turn) never
        // satisfy `earlier(..., &start)`. Reclaim stale 4KB–12KB current-turn
        // results outside the most recent 10 tool steps, pruning non-errors first
        // so active debugging tracebacks remain intact as long as possible.
        let mut current_turn_secondary: Vec<&ToolResultEntry<'_>> = if recall {
            candidates
                .iter()
                .filter(|entry| {
                    tool_result_size(entry.content) > TOOL_RESULT_PRUNE_SECONDARY_ABOVE
                        && tool_result_size(entry.content) <= TOOL_RESULT_PRUNE_ABOVE
                        && !has_image(entry.content)
                        && !earlier(branches, entry.position, &start)
                        && !already_pruned.contains(entry.entry_id)
                        && !recent_secondary.contains(&entry.index)
                })
                .collect()
        } else {
            Vec::new()
        };
        current_turn_secondary.sort_by_key(|entry| (entry.is_error == Some(true), entry.index));
        if large.is_empty()
            && secondary.is_empty()
            && tertiary.is_empty()
            && current_turn_secondary.is_empty()
            && !has_heavy_tool_uses
        {
            return Ok(working.filter(|_| !newly_pruned.is_empty()).map(|request| {
                (
                    Arc::new(request),
                    newly_pruned,
                    newly_pruned_uses,
                    projected,
                )
            }));
        }
        self.resolve_call_event_ids(
            view,
            cancel,
            &mut event_ids,
            large
                .iter()
                .map(|entry| (entry.entry_id, entry.tool_use_id, entry.position)),
        )
        .await?;
        for entry in &large {
            if newly_pruned.len() >= TOOL_RESULT_PRUNE_LIMIT || projected <= stop_at {
                break;
            }
            check_cancel(cancel)?;
            let Some(event_id) = event_ids.get(entry.entry_id).cloned() else {
                continue;
            };
            if let Some(pruned) = prune_result(
                view,
                model,
                entry,
                &event_id,
                &mut working,
                &mut projected,
                &pruned_messages,
            ) {
                newly_pruned.push(pruned);
            }
        }
        if projected > stop_at && newly_pruned.len() < TOOL_RESULT_PRUNE_LIMIT {
            self.resolve_call_event_ids(
                view,
                cancel,
                &mut event_ids,
                secondary
                    .iter()
                    .map(|entry| (entry.entry_id, entry.tool_use_id, entry.position)),
            )
            .await?;
        }
        for entry in &secondary {
            if newly_pruned.len() >= TOOL_RESULT_PRUNE_LIMIT || projected <= stop_at {
                break;
            }
            if newly_pruned
                .iter()
                .any(|(entry_id, _, _)| entry_id == entry.entry_id)
            {
                continue;
            }
            check_cancel(cancel)?;
            let Some(event_id) = event_ids.get(entry.entry_id).cloned() else {
                continue;
            };
            if let Some(pruned) = prune_result(
                view,
                model,
                entry,
                &event_id,
                &mut working,
                &mut projected,
                &pruned_messages,
            ) {
                newly_pruned.push(pruned);
            }
        }
        if projected > stop_at && newly_pruned.len() < TOOL_RESULT_PRUNE_LIMIT {
            self.resolve_call_event_ids(
                view,
                cancel,
                &mut event_ids,
                tertiary
                    .iter()
                    .map(|entry| (entry.entry_id, entry.tool_use_id, entry.position)),
            )
            .await?;
            for entry in &tertiary {
                if newly_pruned.len() >= TOOL_RESULT_PRUNE_LIMIT || projected <= stop_at {
                    break;
                }
                check_cancel(cancel)?;
                let Some(event_id) = event_ids.get(entry.entry_id).cloned() else {
                    continue;
                };
                if let Some(pruned) = prune_result(
                    view,
                    model,
                    entry,
                    &event_id,
                    &mut working,
                    &mut projected,
                    &pruned_messages,
                ) {
                    newly_pruned.push(pruned);
                }
            }
        }
        if projected > stop_at
            && newly_pruned.len() < TOOL_RESULT_PRUNE_LIMIT
            && !current_turn_secondary.is_empty()
        {
            self.resolve_call_event_ids(
                view,
                cancel,
                &mut event_ids,
                current_turn_secondary
                    .iter()
                    .map(|entry| (entry.entry_id, entry.tool_use_id, entry.position)),
            )
            .await?;
            for entry in &current_turn_secondary {
                if newly_pruned.len() >= TOOL_RESULT_PRUNE_LIMIT || projected <= stop_at {
                    break;
                }
                if newly_pruned
                    .iter()
                    .any(|(entry_id, _, _)| entry_id == entry.entry_id)
                {
                    continue;
                }
                check_cancel(cancel)?;
                let Some(event_id) = event_ids.get(entry.entry_id).cloned() else {
                    continue;
                };
                if let Some(pruned) = prune_result(
                    view,
                    model,
                    entry,
                    &event_id,
                    &mut working,
                    &mut projected,
                    &pruned_messages,
                ) {
                    newly_pruned.push(pruned);
                }
            }
        }
        // Reclaim heavy `write`/`edit` tool-use inputs: first from strictly
        // earlier turns, then stale succeeded calls older than the recent
        // window within the current long turn so single-turn coding chains can
        // reclaim bulky code payloads without losing active edits.
        if has_heavy_tool_uses
            && projected > stop_at
            && (newly_pruned.len() + newly_pruned_uses.len()) < TOOL_RESULT_PRUNE_LIMIT
        {
            for current_turn_pass in [false, true] {
                if (newly_pruned.len() + newly_pruned_uses.len()) >= TOOL_RESULT_PRUNE_LIMIT
                    || projected <= stop_at
                {
                    break;
                }
                for (index, entry) in view.history.iter().enumerate() {
                    if (newly_pruned.len() + newly_pruned_uses.len()) >= TOOL_RESULT_PRUNE_LIMIT
                        || projected <= stop_at
                    {
                        break;
                    }
                    if entry.tool_context || entry.message.role != Role::Assistant {
                        continue;
                    }
                    let is_earlier = earlier(branches, &entry.position, &start);
                    if !current_turn_pass && !is_earlier {
                        continue;
                    }
                    if current_turn_pass && (is_earlier || index >= earliest_recent_index) {
                        continue;
                    }
                    let message_index = first + index;
                    if message_index >= view.prepared.messages.len() {
                        continue;
                    }
                    let current_message = working
                        .as_ref()
                        .map(|req| req.messages[message_index].clone())
                        .unwrap_or_else(|| view.prepared.messages[message_index].clone());
                    let MessageContent::Parts(parts) = &current_message.content else {
                        continue;
                    };
                    let mut candidate_ids = HashSet::new();
                    for part in parts {
                        if let MessagePart::ToolUse {
                            id, name, input, ..
                        } = part
                        {
                            let key = (entry.id.clone(), id.clone());
                            if !already_pruned_uses.contains(&key)
                                && !newly_pruned_uses.contains(&key)
                                && (!current_turn_pass || !failed_call_ids.contains(id.as_str()))
                                && prune_tool_use_input(name, input).is_some()
                            {
                                candidate_ids.insert(id.clone());
                            }
                        }
                    }
                    if candidate_ids.is_empty() {
                        continue;
                    }
                    check_cancel(cancel)?;
                    if let Some(replaced) =
                        prune_assistant_tool_uses(&current_message, &candidate_ids)
                    {
                        let replacement = Arc::new(replaced);
                        let saved = model.count_tokens(&message_request(current_message))
                            - model.count_tokens(&message_request(replacement.clone()));
                        if saved >= 64.0 {
                            let req = working.get_or_insert_with(|| view.prepared.as_ref().clone());
                            req.messages[message_index] = replacement;
                            projected = (projected - saved).max(0.0);
                            newly_pruned_uses.extend(
                                candidate_ids
                                    .into_iter()
                                    .map(|id| (entry.id.clone(), id)),
                            );
                        }
                    }
                }
            }
        }
        check_cancel(cancel)?;
        Ok(working
            .filter(|_| !newly_pruned.is_empty() || !newly_pruned_uses.is_empty())
            .map(|request| {
                (
                    Arc::new(request),
                    newly_pruned,
                    newly_pruned_uses,
                    projected,
                )
            }))
    }

    /// Applies the monotonic pre-compaction pruning state to `view`, so every
    /// request built from the same history reuses the same cached prefix.
    pub(crate) async fn apply_pruned(
        &self,
        view: &mut View,
        recovery: bool,
    ) -> Result<(), HostError> {
        let has_tool_results = view.history.iter().any(|entry| {
            !entry.tool_context
                && (entry.message.role == Role::ToolResult
                    || matches!(
                        (&entry.message.role, &entry.message.content),
                        (Role::Assistant, MessageContent::Parts(parts))
                            if parts.iter().any(|part| matches!(part, MessagePart::ToolUse { .. }))
                    ))
        });
        let (needs_fallback, mut hydrated_now) = {
            let mut prune = self.prune.lock().unwrap_or_else(|error| error.into_inner());
            sync_prune_checkpoint(&mut prune, view);
            let mut hydrated_now = false;
            if !prune.hydrated && !has_tool_results {
                prune.hydrated = true;
                hydrated_now = true;
            }
            (
                !prune.hydrated
                    && prune.pruned_calls.is_empty()
                    && prune.pruned_tool_uses.is_empty(),
                hydrated_now,
            )
        };
        if needs_fallback {
            // Query the newest `model/call` or `context/compaction` directly:
            // `view.events` is anchored to `model/usage`, which can lag behind
            // a newer pruned `model/call` when a turn was interrupted or the
            // provider omitted usage.
            let reply = self
                .timeline
                .query(TimelineQuery {
                    omit_request_bodies: false,
                    scope: TimelineQueryScope::Chain,
                    include_publishing: false,
                    from_event: None,
                    from_sequence: None,
                    order_by: TimelineQueryOrderBy::Sequence,
                    direction: TimelineQueryDirection::Descending,
                    kinds: vec!["model/call".into(), "context/compaction".into()],
                    flags: Vec::new(),
                    event_id: None,
                    predicate: None,
                    limit: NonZeroU64::new(16).expect("non-zero fallback hydration page"),
                    offset: 0,
                })
                .await
                .map_err(|error| HostError::failed(error.to_string()))?;
            let mut prune = self.prune.lock().unwrap_or_else(|error| error.into_inner());
            sync_prune_checkpoint(&mut prune, view);
            if !prune.hydrated && prune.pruned_calls.is_empty() && prune.pruned_tool_uses.is_empty()
            {
                let mut found_latest = false;
                for event in &reply.events {
                    match &event.kind {
                        EventKind::ContextCompaction(data)
                            if matches!(data.outcome, ContextCompactionResult::Completed { .. }) =>
                        {
                            found_latest = true;
                            break;
                        }
                        EventKind::ModelCall(data) => {
                            hydrate_pruned_call(view, &mut prune, data);
                            found_latest = true;
                            break;
                        }
                        _ => {}
                    }
                }
                if !found_latest {
                    hydrate_pruned(view, &mut prune);
                }
                prune.hydrated = true;
                hydrated_now = true;
            }
        }
        let hydrated_calls = {
            let mut prune = self.prune.lock().unwrap_or_else(|error| error.into_inner());
            sync_prune_checkpoint(&mut prune, view);
            // Keep already-committed micro-compaction applied even on recovery paths so
            // `cache_safe_fork` preserves the cached prefix (while `fold()` still reads
            // unpruned `input.history`).
            let _ = recovery;
            if !prune.pruned_calls.is_empty() || !prune.pruned_tool_uses.is_empty() {
                let pruned = {
                    let PruneState {
                        pruned_calls,
                        pruned_tool_uses,
                        call_event_ids,
                        pruned_messages,
                        pruned_assistant_messages,
                        ..
                    } = &mut *prune;
                    apply_pruned_calls(
                        view,
                        pruned_calls,
                        pruned_tool_uses,
                        call_event_ids,
                        pruned_messages,
                        pruned_assistant_messages,
                    )
                };
                if let Some(pruned) = pruned {
                    view.prepared = pruned;
                }
            }
            if hydrated_now && (!prune.pruned_calls.is_empty() || !prune.pruned_tool_uses.is_empty())
            {
                let mut ids: Vec<String> = view
                    .history
                    .iter()
                    .filter(|entry| !entry.tool_context && prune.pruned_calls.contains(&entry.id))
                    .filter_map(|entry| match &entry.message.content {
                        MessageContent::Parts(parts) => match parts.as_slice() {
                            [MessagePart::ToolResult { tool_use_id, .. }] => {
                                Some(tool_use_id.clone())
                            }
                            _ => None,
                        },
                        _ => None,
                    })
                    .collect();
                ids.extend(prune.pruned_tool_uses.iter().map(|(_, id)| id.clone()));
                if !ids.is_empty() {
                    let mut live_call_ids = HashSet::new();
                    for (idx, entry) in view.history.iter().enumerate() {
                        if entry.tool_context
                            || entry.message.role != Role::ToolResult
                            || prune.pruned_calls.contains(&entry.id)
                        {
                            continue;
                        }
                        if let MessageContent::Parts(parts) = &entry.message.content {
                            for part in parts {
                                if let MessagePart::ToolResult { tool_use_id, .. } = part {
                                    let use_pruned = view.history[..idx]
                                        .iter()
                                        .rev()
                                        .find_map(|prev| {
                                            if prev.tool_context
                                                || prev.message.role != Role::Assistant
                                            {
                                                return None;
                                            }
                                            let MessageContent::Parts(prev_parts) =
                                                &prev.message.content
                                            else {
                                                return None;
                                            };
                                            prev_parts
                                                .iter()
                                                .any(|p| {
                                                    matches!(
                                                        p,
                                                        MessagePart::ToolUse { id, .. }
                                                            if id == tool_use_id
                                                    )
                                                })
                                                .then(|| {
                                                    prune.pruned_tool_uses.contains(&(
                                                        prev.id.clone(),
                                                        tool_use_id.clone(),
                                                    ))
                                                })
                                        })
                                        .unwrap_or(false);
                                    if !use_pruned {
                                        live_call_ids.insert(tool_use_id.as_str());
                                    }
                                }
                            }
                        }
                    }
                    ids.retain(|id| !live_call_ids.contains(id.as_str()));
                }
                ids
            } else {
                Vec::new()
            }
        };
        if !hydrated_calls.is_empty()
            && let Some(reads) = self.file_reads()
        {
            reads.invalidate_calls(&hydrated_calls);
        }
        Ok(())
    }

    async fn resolve_call_event_ids<'a>(
        &self,
        view: &View,
        cancel: &CancellationToken,
        event_ids: &mut HashMap<String, String>,
        candidates: impl Iterator<Item = (&'a str, &'a str, &'a TimelinePosition)>,
    ) -> Result<(), HostError> {
        let known_missing = self.prune.lock().unwrap().missing_call_event_ids.clone();
        let mut missing: HashMap<String, (String, TimelinePosition)> = HashMap::new();
        for (entry_id, tool_use_id, position) in candidates {
            if !event_ids.contains_key(entry_id) && !known_missing.contains(entry_id) {
                missing
                    .entry(entry_id.to_owned())
                    .or_insert_with(|| (tool_use_id.to_owned(), position.clone()));
            }
        }
        if missing.is_empty() {
            return Ok(());
        }
        let branches = &view.context.branches;
        let mut fetched = HashMap::new();
        let cursor_seq = view.through;
        let mut cursor: Option<String> = None;
        while !missing.is_empty() {
            check_cancel(cancel)?;
            let page_size = if cursor.is_some() {
                WINDOW_PAGE + 1
            } else {
                WINDOW_PAGE
            };
            let mut query = newest_chain(
                Some("step/tool-use-start"),
                if cursor.is_some() {
                    None
                } else {
                    Some(cursor_seq)
                },
                None,
                page_size,
            );
            query.from_event = cursor.clone();
            let page = self
                .timeline
                .query(query)
                .await
                .map_err(|error| HostError::failed(error.to_string()))?;
            let boundary = cursor.as_deref().is_some_and(|boundary| {
                page.events
                    .first()
                    .is_some_and(|event| event.id == boundary)
            });
            let returned = page.events.len() - usize::from(boundary);
            let short = (returned as u64) < WINDOW_PAGE;
            let mut last = None;
            for (event, event_position) in page
                .events
                .iter()
                .zip(&page.positions)
                .skip(usize::from(boundary))
            {
                last = Some(event.id.clone());
                let EventKind::ToolUseStart(data) = &event.kind else {
                    continue;
                };
                // Because `newest_chain` walks strictly newest-to-oldest, the
                // first matching `ToolUseStart` preceding `target` is the exact
                // start event for that entry even when `call_id` repeats across
                // turns (e.g. `call_0`).
                let matched_entries: Vec<String> = missing
                    .iter()
                    .filter(|(_, (tool_use_id, target))| {
                        tool_use_id == &data.call_id && earlier(branches, event_position, target)
                    })
                    .map(|(entry_id, _)| entry_id.clone())
                    .collect();
                for entry_id in matched_entries {
                    event_ids.insert(entry_id.clone(), event.id.clone());
                    fetched.insert(entry_id.clone(), event.id.clone());
                    missing.remove(&entry_id);
                }
                if missing.is_empty() {
                    break;
                }
            }
            if short || missing.is_empty() {
                break;
            }
            cursor = last;
        }
        if !fetched.is_empty() || !missing.is_empty() {
            let mut prune = self.prune.lock().unwrap();
            for id in fetched.keys() {
                prune.missing_call_event_ids.remove(id);
            }
            prune.call_event_ids.extend(fetched);
            if !missing.is_empty() {
                prune.missing_call_event_ids.extend(missing.into_keys());
            }
        }
        Ok(())
    }

    /// The one compaction path, for the automatic trigger in preparation and
    /// the Loop's manual step: the start, one strategy call, validation of
    /// any strategy's result, the result, then the optional snapshot.
    /// A cancellation before the strategy returns commits `cancelled` with
    /// `cancelled()`'s reason; a result the strategy returned is kept.
    pub async fn compact_step(
        &self,
        step: CompactionStep,
        view: &View,
        model: Arc<dyn ContextModel>,
        estimate: &Estimate,
        cancel: CancellationToken,
        cancelled: &(dyn Fn() -> String + Sync),
    ) -> Result<Compacted, HostError> {
        let started = Instant::now();
        let turn_id = step.turn_id.as_deref();
        let order = self.cut_order(view, model.as_ref()).await?;
        let mut carried = turn_id.and_then(|turn| carried_pins(view, turn));
        if let Some(carried) = carried.as_mut() {
            carried.from_position = match cut_position(view, &order, &carried.from) {
                Some(position) => Some(position),
                None => {
                    self.cut_position(&carried.from, view.through > self.timeline.sequence())
                        .await?
                }
            };
        }
        let turn = turn_id.map(|turn| (turn, carried.as_ref()));
        let manual = step.trigger == CompactionTrigger::Manual;
        let pin_window = match turn_id {
            Some(turn_id) => Some(self.pin_window(view, turn_id).await?),
            None => None,
        };
        let pins = pin_window.as_ref();
        let rule = Retention::new(view, model.as_ref(), turn, manual, &order, pins);
        let mut cuts = legal_cuts(&order, &view.history);
        let limit = rule.limit(
            &view.history,
            &cuts,
            self.strategy.replacement_size(model.as_ref()),
        );
        if let Some(limit) = limit {
            for cut in &mut cuts[..=limit] {
                cut.within_limit = true;
            }
        }
        let limit_from = limit.map(|limit| cuts[limit].retain_from.clone());
        let name = self.strategy.name().to_owned();
        let start = self
            .timeline
            .append(
                EventKind::ContextCompactionStart(ContextCompactionStartData {
                    turn_id: step.turn_id.clone(),
                    request_id: step.request_id.clone(),
                    command: step.command,
                    through: step.through,
                    trigger: step.trigger,
                    strategy: name.clone(),
                })
                .into(),
            )
            .map_err(|e| HostError::failed(e.to_string()))?;
        let input = |history: Vec<HistoryEntry>,
                     checkpoint: Option<CompactionCheckpoint>,
                     retain_limit: Option<String>,
                     cuts: Vec<CompactionCut>,
                     prior: Option<StrategyDiagnostics>| CompactionInput {
            history,
            checkpoint,
            request: view.prepared.clone(),
            model: model.clone(),
            retain_limit,
            cuts,
            trigger: step.trigger,
            estimated_input_tokens: estimate.input,
            baseline_source: estimate.source,
            baseline_prompt_tokens: estimate.baseline,
            delta_tokens: estimate.delta,
            provider_budget: step.provider_budget.clone(),
            prior,
            instructions: step.instructions.clone(),
        };
        let first_input = input(
            view.history.clone(),
            view.checkpoint.clone(),
            limit_from.clone(),
            cuts.clone(),
            None,
        );
        let record = |retain_from: Option<String>,
                      retain_limit: Option<String>,
                      output: Option<f64>,
                      replaced: usize,
                      diagnostics: StrategyDiagnostics,
                      insufficient_space: Option<InsufficientSpace>| {
            Box::new(CompactionDiagnosticsRecord {
                reason: match step.trigger {
                    CompactionTrigger::Manual => CompactionReason::Manual,
                    _ => CompactionReason::Auto,
                },
                trigger: step.trigger,
                retain_from,
                retain_limit,
                estimated_input_tokens: estimate.input,
                estimated_output_tokens: output,
                entries_replaced: replaced as u64,
                model_call_count: diagnostics.model_call_count,
                duration_ms: started.elapsed().as_millis() as u64,
                model_usage: diagnostics.model_usage,
                insufficient_space,
                strategy: diagnostics.record,
            })
        };
        let completed =
            |composed: Composed, diagnostics: StrategyDiagnostics, retain_limit: Option<String>| {
                let mark = insufficient_space(
                    resident_parts(
                        view,
                        model.as_ref(),
                        &composed.baseline,
                        &composed.replacement,
                        composed.parts,
                    ),
                    composed.tokens,
                    BOUND_SHARE * compaction_budget(model.as_ref()),
                );
                ContextCompactionResult::Completed {
                    retain_from: composed.retain_from.clone(),
                    replacement: composed.replacement,
                    strategy: name.clone(),
                    diagnostics: record(
                        Some(composed.retain_from),
                        retain_limit,
                        Some(composed.tokens),
                        composed.kept,
                        diagnostics,
                        mark,
                    ),
                    context_baseline: composed.baseline.to_vec(),
                    replacement_parts: composed.parts,
                    pinned_inputs: composed.ids,
                    digest_entries: composed.digest,
                }
            };
        if step.trigger == CompactionTrigger::Threshold
            && first_input
                .cut()
                .is_some_and(|cut| !self.shrinks(view, model.as_ref(), turn, cut, &order, pins))
        {
            let outcome = ContextCompactionResult::Skipped {
                reason: "nothing_to_compact".into(),
                diagnostics: record(
                    None,
                    limit_from.clone(),
                    None,
                    0,
                    StrategyDiagnostics {
                        model_call_count: 0,
                        model_usage: None,
                        record: CompactionStrategyRecord {
                            kind: name.clone(),
                            details: Default::default(),
                        },
                    },
                    None,
                ),
            };
            return self.commit(step, view, model, start, outcome).await;
        }
        let first = self
            .pass(
                &Pass {
                    view,
                    model: model.as_ref(),
                    turn,
                    recovery: step.provider_budget.is_some(),
                    history: &view.history,
                    offset: 0,
                    cuts: &cuts,
                },
                first_input,
                &cancel,
                cancelled,
            )
            .await;
        let outcome = match first {
            StepOutcome::Completed {
                composed,
                diagnostics,
            } => {
                // A summary that overshoots its planned size is kept, so the
                // result can land above the bound with a removable tail left
                // (§5.2, §5.3). The limit is then recomputed from the
                // replacement's actual size, and a later cut re-runs the
                // strategy once as a rolling continuation of this one.
                let redo = (composed.tokens > BOUND_SHARE * compaction_budget(model.as_ref()))
                    .then(|| replanned(view, model.as_ref(), turn, manual, &composed, &order, pins))
                    .flatten();
                match redo {
                    None => completed(composed, diagnostics, limit_from),
                    Some(redo) => {
                        let redo_limit = Some(redo.cuts[redo.limit].retain_from.clone());
                        let second = self
                            .pass(
                                &Pass {
                                    view,
                                    model: model.as_ref(),
                                    turn: turn_id.map(|turn| (turn, Some(&redo.carried))),
                                    recovery: step.provider_budget.is_some(),
                                    history: &redo.history,
                                    offset: composed.kept,
                                    cuts: &redo.cuts,
                                },
                                input(
                                    redo.history.clone(),
                                    Some(CompactionCheckpoint {
                                        retain_from: composed.retain_from.clone(),
                                        replacement: composed.replacement.clone().into(),
                                        context_baseline: composed.baseline.clone(),
                                        replacement_parts: composed.parts,
                                    }),
                                    redo_limit.clone(),
                                    redo.cuts.clone(),
                                    Some(diagnostics.clone()),
                                ),
                                &cancel,
                                cancelled,
                            )
                            .await;
                        match second {
                            StepOutcome::Completed {
                                composed,
                                diagnostics: second,
                            } => completed(composed, diagnostics.sum(&second), redo_limit),
                            StepOutcome::Skipped { .. } => {
                                completed(composed, diagnostics, limit_from)
                            }
                            StepOutcome::Failed {
                                retain_from,
                                estimated_output_tokens,
                                error,
                                diagnostics: second,
                            } => {
                                let diagnostics = second
                                    .map_or(diagnostics.clone(), |second| diagnostics.sum(&second));
                                ContextCompactionResult::Failed {
                                    error,
                                    diagnostics: Some(record(
                                        retain_from,
                                        redo_limit,
                                        estimated_output_tokens,
                                        0,
                                        diagnostics,
                                        None,
                                    )),
                                }
                            }
                            StepOutcome::Cancelled { reason } => {
                                ContextCompactionResult::Cancelled { reason }
                            }
                        }
                    }
                }
            }
            StepOutcome::Skipped {
                reason,
                diagnostics,
            } => ContextCompactionResult::Skipped {
                reason,
                diagnostics: record(None, limit_from.clone(), None, 0, diagnostics, None),
            },
            StepOutcome::Failed {
                retain_from,
                estimated_output_tokens,
                error,
                diagnostics,
            } => ContextCompactionResult::Failed {
                error,
                diagnostics: diagnostics.map(|diagnostics| {
                    record(
                        retain_from,
                        limit_from.clone(),
                        estimated_output_tokens,
                        0,
                        diagnostics,
                        None,
                    )
                }),
            },
            StepOutcome::Cancelled { reason } => ContextCompactionResult::Cancelled { reason },
        };
        self.commit(step, view, model, start, outcome).await
    }

    /// Whether the entries a compaction at `cut` removes — less the pinned
    /// inputs the replacement carries instead of dropping them, plus the
    /// previous replacement's strategy part, which the next summary reads and
    /// replaces, accounting for the keyed baseline replayed at each cut —
    /// exceed the strategy's planned replacement size
    /// (ContextCompaction §5.3, step 2).
    fn shrinks(
        &self,
        view: &View,
        model: &dyn ContextModel,
        turn: Option<(&str, Option<&CarriedPins>)>,
        cut: &CompactionCut,
        order: &CutOrder,
        pins: Option<&PinWindow>,
    ) -> bool {
        let count =
            |messages: Vec<Message>| model.count_tokens(&ModelRequest::new("", "", messages));
        let empty = count(Vec::new());
        let dropped = count(
            view.history[..cut.entry]
                .iter()
                .map(|entry| entry.message.as_ref().clone())
                .collect(),
        ) - empty;
        let position = cut_position(view, order, &cut.retain_from);
        let pinned = count(pinned_at(view, pins, position.as_ref(), turn, model).messages) - empty;
        let previous = view.checkpoint.as_ref().map_or(0., |checkpoint| {
            let len = checkpoint.replacement.len();
            let strategy = checkpoint
                .replacement_parts
                .map_or(len, |parts| parts.strategy as usize)
                .min(len);
            count(
                checkpoint.replacement[..strategy]
                    .iter()
                    .cloned()
                    .chain(
                        checkpoint
                            .context_baseline
                            .iter()
                            .map(|entry| (*entry.message).clone()),
                    )
                    .collect(),
            ) - empty
        });
        let replayed = count(
            view.history[cut.entry - 1]
                .baseline
                .iter()
                .map(|entry| (*entry.message).clone())
                .collect(),
        ) - empty;
        dropped - pinned + previous - replayed > self.strategy.replacement_size(model)
    }

    /// Appends the result of a compaction step, then re-reads the committed
    /// fact for the request it projects and saves the optional snapshot.
    async fn commit(
        &self,
        step: CompactionStep,
        view: &View,
        model: Arc<dyn ContextModel>,
        start: Arc<AgentEvent>,
        outcome: ContextCompactionResult,
    ) -> Result<Compacted, HostError> {
        let fact = self
            .timeline
            .append(
                EventKind::ContextCompaction(ContextCompactionData {
                    turn_id: step.turn_id,
                    request_id: step.request_id,
                    command: step.command,
                    start: Some(start.sequence),
                    through: step.through,
                    outcome,
                })
                .into(),
            )
            .map_err(|e| HostError::failed(e.to_string()))?;
        let EventKind::ContextCompaction(data) = &fact.kind else {
            unreachable!("before preserves event kind")
        };
        let ContextCompactionResult::Completed {
            retain_from,
            replacement,
            context_baseline,
            ..
        } = &data.outcome
        else {
            return Ok(Compacted {
                fact: fact.clone(),
                request: None,
            });
        };
        let request = match self.kept_entry(view, retain_from).await {
            Ok(kept) => {
                let (request, tokens) =
                    view.compacted(model.as_ref(), kept, replacement, context_baseline);
                view.check_compacted(model.as_ref(), tokens)
                    .map(|()| request)
                    .map_err(HostError::failed)
            }
            Err(error) => Err(error),
        };
        if request.is_ok() {
            let saved = async {
                let snapshot = match view.context.full() {
                    Some(context) => match self.history.snapshot(context, retain_from, &fact) {
                        Ok(snapshot) => Some(snapshot),
                        Err(_) => {
                            let checkpoint = self
                                .history
                                .stream_checkpoint(&self.timeline, view.through, retain_from, 256)
                                .await
                                .map_err(|error| error.to_string())?;
                            Some(self.history.snapshot_from_checkpoint(&checkpoint, &fact)?)
                        }
                    },
                    None => {
                        let checkpoint = self
                            .history
                            .stream_checkpoint(&self.timeline, view.through, retain_from, 256)
                            .await
                            .map_err(|error| error.to_string())?;
                        Some(self.history.snapshot_from_checkpoint(&checkpoint, &fact)?)
                    }
                };
                let Some(snapshot) = snapshot else {
                    return Ok(());
                };
                self.timeline
                    .save_snapshot(snapshot)
                    .await
                    .map_err(|error| error.to_string())
            }
            .await;
            if saved.is_err() {
                tracing::warn!("projection snapshot unavailable; using fact replay");
            }
        }
        Ok(Compacted {
            fact: fact.clone(),
            request: Some(request),
        })
    }

    /// One strategy pass on `pass`'s view, composed for the record: a
    /// completed result is validated and pinned, a skipped or failed one
    /// keeps its own diagnostics, and a cancellation writes the caller's
    /// reason.
    async fn pass(
        &self,
        pass: &Pass<'_>,
        input: CompactionInput,
        cancel: &CancellationToken,
        cancelled: &(dyn Fn() -> String + Sync),
    ) -> StepOutcome {
        match self.strategy.compact(input, cancel.clone()).await {
            Ok(StrategyOutcome::Completed {
                retain_from,
                replacement,
                diagnostics,
            }) => {
                let turn_id = pass.turn.map_or("", |(turn_id, _)| turn_id);
                let window = match self.cut_window(pass.view, turn_id, &retain_from).await {
                    Ok(window) => window,
                    Err(error) => {
                        return StepOutcome::Failed {
                            retain_from: Some(retain_from),
                            estimated_output_tokens: None,
                            error: error.to_string(),
                            diagnostics: Some(diagnostics),
                        };
                    }
                };
                match pass.compose(&window, retain_from.clone(), replacement) {
                    Ok(composed) => match pass.view.check_compacted(pass.model, composed.tokens) {
                        Ok(()) => StepOutcome::Completed {
                            composed,
                            diagnostics,
                        },
                        Err(error) => StepOutcome::Failed {
                            retain_from: Some(retain_from),
                            estimated_output_tokens: Some(composed.tokens),
                            error: error.into(),
                            diagnostics: Some(diagnostics),
                        },
                    },
                    Err(error) => StepOutcome::Failed {
                        retain_from: Some(retain_from),
                        estimated_output_tokens: None,
                        error: error.into(),
                        diagnostics: Some(diagnostics),
                    },
                }
            }
            Ok(StrategyOutcome::Skipped {
                reason,
                diagnostics,
            }) => StepOutcome::Skipped {
                reason,
                diagnostics,
            },
            Ok(StrategyOutcome::Failed { error, diagnostics }) => StepOutcome::Failed {
                retain_from: None,
                estimated_output_tokens: None,
                error,
                diagnostics: Some(diagnostics),
            },
            Err(_) if cancel.is_cancelled() => StepOutcome::Cancelled {
                reason: cancelled(),
            },
            Err(error) => StepOutcome::Failed {
                retain_from: None,
                estimated_output_tokens: None,
                error: error.to_string(),
                diagnostics: None,
            },
        }
    }

    /// Fails with budget facts when the trigger's estimate of `request`,
    /// over the branch's committed events, exceeds the input budget.
    pub async fn validate(
        &self,
        request: Arc<ModelRequest>,
        cancel: CancellationToken,
    ) -> Result<(), HostError> {
        let model = self
            .resolver
            .resolve(request.clone(), cancel.clone())
            .await?;
        check_cancel(&cancel)?;
        let prepared = self
            .prepared
            .lock()
            .unwrap()
            .as_ref()
            .filter(|(prepared, _)| Arc::ptr_eq(prepared, &request) || **prepared == *request)
            .map(|(_, input)| *input);
        let input = match prepared {
            Some(input) => input,
            None => {
                let events: Vec<Arc<AgentEvent>> = estimate_events(&self.timeline, Some(self))
                    .await
                    .map_err(|error| HostError::failed(error.to_string()))?
                    .into_iter()
                    .map(|(_, event)| event)
                    .collect();
                self.estimate(&request, model.as_ref(), &events)?.input
            }
        };
        if input <= input_budget(model.as_ref()) {
            return Ok(());
        }
        Err(HostError::Failed {
            kind: crate::host::HostErrorKind::Other,
            message: "Model input exhausts its context window.".into(),
            budget: Some(ProviderOutputBudgetFacts {
                input_tokens: input,
                context_window: model.context_window(),
                requested_max_tokens: model.output_tokens(),
                allowed_max_tokens: (model.context_window() - input).max(0.),
                ratio: 1.,
            }),
            model: None,
            presentation: None,
        })
    }

    pub fn estimate(
        &self,
        request: &ModelRequest,
        model: &dyn ContextModel,
        events: &[Arc<AgentEvent>],
    ) -> Result<Estimate, HostError> {
        let mut usage: Option<&ModelUsageData> = None;
        for event in events.iter().rev() {
            match &event.kind {
                EventKind::ContextCompaction(data)
                    if usage.is_none()
                        && matches!(data.outcome, ContextCompactionResult::Completed { .. }) =>
                {
                    break;
                }
                EventKind::ModelUsage(data) if usage.is_none() => usage = Some(data),
                EventKind::ModelCall(data)
                    if usage.is_some_and(|u| {
                        u.request_id == data.request_id && u.turn_id == data.turn_id
                    }) =>
                {
                    let value = &usage.expect("matched usage").usage;
                    let previous = &data.request;
                    if value.prompt_tokens > 0.
                        && value.prompt_tokens
                            >= value.cache_read_tokens.unwrap_or(0.)
                                + value.cache_write_tokens.unwrap_or(0.)
                        && previous.provider_id == request.provider_id
                        && previous.model_id == request.model_id
                        && previous.capability_snapshot == request.capability_snapshot
                        && same_arc(&previous.tools, &request.tools)
                        && same_arc(&previous.system, &request.system)
                        && previous.config == request.config
                        && same_request_metadata(
                            previous.metadata.as_ref(),
                            request.metadata.as_ref(),
                        )
                        && starts_with_messages(&request.messages, &previous.messages)
                    {
                        let delta = if previous.messages.len() == request.messages.len() {
                            0.
                        } else {
                            model.count_tokens(&ModelRequest {
                                messages: request.messages[previous.messages.len()..].to_vec(),
                                ..ModelRequest::new(
                                    &request.provider_id,
                                    &request.model_id,
                                    Vec::new(),
                                )
                            })
                        };
                        return Ok(Estimate {
                            input: value.prompt_tokens + delta,
                            source: BaselineSource::ProviderBaseline,
                            baseline: Some(value.prompt_tokens),
                            delta: Some(delta),
                        });
                    }
                    break;
                }
                _ => {}
            }
        }
        Ok(Estimate {
            input: model.count_tokens(request),
            source: BaselineSource::FullEstimate,
            baseline: None,
            delta: None,
        })
    }
}

fn same_arc<T: PartialEq>(left: &Option<Arc<T>>, right: &Option<Arc<T>>) -> bool {
    match (left, right) {
        (Some(left), Some(right)) => Arc::ptr_eq(left, right) || left == right,
        (None, None) => true,
        _ => false,
    }
}

fn same_request_metadata(left: Option<&RequestMetadata>, right: Option<&RequestMetadata>) -> bool {
    match (left, right) {
        (None, None) => true,
        (Some(left), Some(right)) => {
            left.session_id == right.session_id
                && left.run_id == right.run_id
                && left.trace_id == right.trace_id
                && left.startup == right.startup
                && same_extensions(&left.extensions, &right.extensions)
        }
        _ => false,
    }
}

fn effective_cache_ttl_ms(request: &ModelRequest) -> u64 {
    let extended = request
        .metadata
        .as_ref()
        .and_then(|metadata| metadata.extensions.get("promptCacheRetention"))
        .and_then(Value::as_str)
        == Some("extended");
    if !extended {
        return DEFAULT_CACHE_TTL_MS;
    }
    let provider = request.provider_id.to_ascii_lowercase();
    let model = request.model_id.to_ascii_lowercase();
    let base_model = model.rsplit('/').next().unwrap_or(model.as_str());
    if provider.contains("anthropic") || base_model.contains("claude") {
        return EXTENDED_CACHE_TTL_MS;
    }
    if let Some(rest) = base_model.strip_prefix("gpt-") {
        let major_digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
        if let Ok(major) = major_digits.parse::<u32>() {
            let after_major = &rest[major_digits.len()..];
            let is_nano = base_model.contains("nano");
            let is_chat = base_model.contains("chat");
            if major >= 6 {
                return OPENAI_GPT6_CACHE_TTL_MS;
            }
            if (major == 5 && !is_chat && !is_nano)
                || (major == 4 && after_major.starts_with(".1") && !is_nano)
            {
                return OPENAI_24H_CACHE_TTL_MS;
            }
            return DEFAULT_CACHE_TTL_MS;
        }
    }
    DEFAULT_CACHE_TTL_MS
}

fn cache_is_cold(request: &ModelRequest, events: &[Arc<AgentEvent>]) -> bool {
    let Some(last_usage) = events
        .iter()
        .rev()
        .find(|event| matches!(event.kind, EventKind::ModelUsage(_)))
    else {
        return false;
    };
    let ttl_ms = effective_cache_ttl_ms(request);
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    now_ms.saturating_sub(last_usage.create_at) >= ttl_ms
}

fn same_extensions(left: &JsonObject, right: &JsonObject) -> bool {
    let comparable = |key: &str| key != "requestId" && key != "promptCacheRetention";
    left.iter().filter(|(key, _)| comparable(key)).count()
        == right.iter().filter(|(key, _)| comparable(key)).count()
        && left
            .iter()
            .filter(|(key, _)| comparable(key))
            .all(|(key, value)| right.get(key) == Some(value))
}

fn starts_with_messages(left: &[Arc<Message>], right: &[Arc<Message>]) -> bool {
    left.len() >= right.len()
        && left
            .iter()
            .zip(right)
            .all(|(left, right)| Arc::ptr_eq(left, right) || left == right)
}

impl View {
    pub fn events(&self) -> &[Arc<AgentEvent>] {
        &self.events
    }
    fn checkpoint_id(&self) -> Option<&str> {
        self.checkpoint_id.as_deref()
    }
    /// The request with `history[..kept]` replaced and its token estimate.
    fn compacted(
        &self,
        model: &dyn ContextModel,
        kept: usize,
        replacement: &[Message],
        baseline: &[ContextBaselineEntry],
    ) -> (Arc<ModelRequest>, f64) {
        let request = project(
            &self.request,
            self.prefix_len,
            replacement,
            baseline,
            &self.history[kept..],
        );
        let tokens = model.count_tokens(&request);
        (request, tokens)
    }

    fn check_compacted(&self, model: &dyn ContextModel, tokens: f64) -> Result<(), &'static str> {
        if tokens < model.count_tokens(&self.prepared) {
            if tokens < model.context_window() {
                Ok(())
            } else {
                Err("Compacted context does not fit the model window.")
            }
        } else {
            Err("Compacted context does not reduce input.")
        }
    }
}

/// The replay rule applied to a request: the replacement, the keyed
/// baseline, the kept entries, then what preparation appended.
fn project(
    request: &Arc<ModelRequest>,
    prefix_len: usize,
    replacement: &[Message],
    baseline: &[ContextBaselineEntry],
    kept: &[HistoryEntry],
) -> Arc<ModelRequest> {
    let mut result = (**request).clone();
    let new_head_len = replacement.len() + baseline.len() + kept.len();
    result.messages = replacement
        .iter()
        .cloned()
        .map(Arc::new)
        .chain(baseline.iter().map(|entry| entry.message.clone()))
        .chain(kept.iter().map(|entry| entry.message.clone()))
        .chain(request.messages[prefix_len..].iter().cloned())
        .collect();
    if let Some(metadata) = result.metadata.as_mut()
        && let Some(old_prefix) = metadata
            .extensions
            .get("cachePrefixMessages")
            .and_then(serde_json::Value::as_u64)
            .map(|n| n as usize)
    {
        let mapped = if old_prefix >= prefix_len {
            new_head_len.saturating_add(old_prefix - prefix_len)
        } else {
            new_head_len
        }
        .min(result.messages.len());
        metadata
            .extensions
            .insert("cachePrefixMessages".into(), serde_json::json!(mapped));
    }
    Arc::new(result)
}

/// One input the running turn consumed, as the model saw it: its
/// `input/message` id when the record that carried it names it, and the
/// messages the renderer placed for it (ContextCompaction §5.9).
#[derive(Clone)]
struct Pin {
    id: Option<String>,
    messages: Vec<Message>,
}

/// The running turn's pinned messages and, per message, the `input/message`
/// id it came from; absent ids mean the arriving record could not name them
/// (ContextCompaction §5.9).
#[derive(Default)]
struct Pinned {
    messages: Vec<Message>,
    ids: Option<Vec<String>>,
}

/// The pins of the compaction in effect, when it ran in the turn still
/// running: its replacement's pinned part, the ids its record names, and the
/// event index the turn's new inputs are read from — its cut, so nothing
/// before it is read again. An input consumed at the cut itself was kept by
/// that compaction's tail, so a later cut may still replace it and pin it
/// (ContextCompaction §5.3, §5.9).
struct CarriedPins {
    pins: Vec<Pin>,
    /// The event id of the in-effect compaction's cut.
    from: String,
    /// Chain position of `from`, so `pinned_from` locates the boundary even
    /// when `from` is not one of the input events present in the pin window.
    from_position: Option<TimelinePosition>,
}

impl CarriedPins {
    fn new(
        retain_from: &str,
        replacement: &[Message],
        parts: Option<&ReplacementParts>,
        ids: Option<&[String]>,
    ) -> Self {
        let pinned = parts.map_or(&[][..], |parts| {
            let from = ((parts.strategy + parts.digest) as usize).min(replacement.len());
            &replacement[from..]
        });
        let ids = ids.filter(|ids| ids.len() == pinned.len());
        let pins = group_pins(pinned, ids);
        Self {
            pins,
            from: retain_from.to_owned(),
            from_position: None,
        }
    }
}

/// Pins grouped from stored messages and their per-message ids: consecutive
/// messages with the same id are one input; without ids each message stands
/// alone, and a truncation of it has no handle to name.
fn group_pins(messages: &[Message], ids: Option<&[String]>) -> Vec<Pin> {
    let mut pins: Vec<Pin> = Vec::new();
    for (index, message) in messages.iter().enumerate() {
        let id = ids.map(|ids| ids[index].clone());
        match pins.last_mut() {
            Some(last) if id.is_some() && last.id == id => last.messages.push(message.clone()),
            _ => pins.push(Pin {
                id,
                messages: vec![message.clone()],
            }),
        }
    }
    pins
}

/// The digest for a cut (ContextCompaction §5.10): the entries of the
/// compaction in effect rolled forward from its record, then the declarations
/// of the `step/tool-result` events between that record's cut and this one,
/// one entry per path or command with its latest outcome. Beyond
/// `DIGEST_SHARE` of the input budget the least recently declared entries are
/// dropped, and `dropped` stays set once anything was; with every entry
/// dropped the note alone is the digest, written even when it alone is over
/// the bound so that later digests keep it. None when the cut has no event in
/// the view, or when the record's cut is one the view can place neither among
/// its events nor as the compaction it applies.
fn digest_entries(
    view: &View,
    window: &CutWindow,
    model: &dyn ContextModel,
) -> Option<DigestEntries> {
    // The compaction in effect is the latest completed record of the view,
    // wherever the new cut falls: a record is written after the events it
    // keeps, so it can sit after the new cut, and a retry reads records from
    // the reusable events too.
    let previous = view
        .events
        .iter()
        .rev()
        .find_map(|event| match &event.kind {
            EventKind::ContextCompaction(data)
                if matches!(data.outcome, ContextCompactionResult::Completed { .. }) =>
            {
                Some(data)
            }
            _ => None,
        });
    {
        let (mut entries, mut dropped) = match previous {
            Some(data) => {
                let ContextCompactionResult::Completed { digest_entries, .. } = &data.outcome
                else {
                    unreachable!("matched a completed compaction")
                };
                (
                    digest_entries
                        .as_ref()
                        .map(|digest| digest.entries.clone())
                        .unwrap_or_default(),
                    digest_entries.as_ref().is_some_and(|digest| digest.dropped),
                )
            }
            None => (Vec::new(), false),
        };
        // The window places the cut and every tool result by chain position: it
        // merges ancestor and current-branch results, so raw sequences do not
        // order them. A result at or after the cut is not part of it.
        let rank = |branch: &str| view.context.branches.iter().position(|name| name == branch);
        let cut = window
            .cut_position
            .as_ref()
            .map(|cut| (rank(&cut.branch_id), cut.sequence));
        for (position, event) in &window.tool_results {
            let after_cut =
                cut.is_none_or(|cut| (rank(&position.branch_id), position.sequence) >= cut);
            if after_cut {
                continue;
            }
            let EventKind::ToolResult(data) = &event.kind else {
                continue;
            };
            for result in &data.results {
                for effect in result.result.effects.iter().flatten() {
                    let entry = shortened(effect);
                    let key = digest_key(&entry);
                    if let Some(index) = entries
                        .iter()
                        .position(|existing| digest_key(existing) == key)
                    {
                        entries.remove(index);
                    }
                    entries.push(entry);
                }
            }
        }
        let empty = model.count_tokens(&ModelRequest::new("", "", Vec::new()));
        let count = |entries: &[ToolEffect], dropped: bool| {
            model.count_tokens(&ModelRequest::new(
                "",
                "",
                vec![digest_message(entries, dropped)],
            )) - empty
        };
        let limit = DIGEST_SHARE * compaction_budget(model);
        if (dropped || !entries.is_empty()) && count(&entries, dropped) > limit {
            dropped = true;
            let fits = |kept: usize| count(&entries[kept..], true) <= limit;
            let (mut low, mut high) = (0, entries.len());
            if fits(high) {
                while high - low > 1 {
                    let middle = low + (high - low) / 2;
                    if fits(middle) {
                        high = middle;
                    } else {
                        low = middle;
                    }
                }
            }
            entries = entries.split_off(high);
        }
        (dropped || !entries.is_empty()).then_some(DigestEntries { entries, dropped })
    }
}

/// A command keeps its first `DIGEST_COMMAND_CHARS` characters, counted
/// before escaping; a longer one is cut there and marked with `…`. A path
/// stays verbatim, an exact identifier (§5.10).
fn shortened(effect: &ToolEffect) -> ToolEffect {
    match effect {
        ToolEffect::CommandRun {
            command,
            exit_code,
            signal,
        } => {
            let command = match command.char_indices().nth(DIGEST_COMMAND_CHARS) {
                Some((index, _)) => format!("{}…", &command[..index]),
                None => command.clone(),
            };
            ToolEffect::CommandRun {
                command,
                exit_code: *exit_code,
                signal: signal.clone(),
            }
        }
        other => other.clone(),
    }
}

/// An entry's key: its kind together with its path or shortened command.
fn digest_key(effect: &ToolEffect) -> (u8, &str) {
    match effect {
        ToolEffect::FileWritten { path } => (0, path),
        ToolEffect::CommandRun { command, .. } => (1, command),
    }
}

/// The pins of the latest completed compaction in the view, when it ran in
/// the turn still running; otherwise the turn's pins start at its own
/// `turn/start` (ContextCompaction §5.9). A snapshot is only a cache, so
/// this lookup does not depend on one.
fn carried_pins(view: &View, turn_id: &str) -> Option<CarriedPins> {
    let data = view
        .events
        .iter()
        .rev()
        .find_map(|event| match &event.kind {
            EventKind::ContextCompaction(data)
                if data.turn_id.as_deref() == Some(turn_id)
                    && matches!(data.outcome, ContextCompactionResult::Completed { .. }) =>
            {
                Some(data)
            }
            _ => None,
        })?;
    let ContextCompactionResult::Completed {
        retain_from,
        replacement,
        replacement_parts,
        pinned_inputs,
        ..
    } = &data.outcome
    else {
        unreachable!("matched a completed compaction")
    };
    Some(CarriedPins::new(
        retain_from,
        replacement,
        replacement_parts.as_ref(),
        pinned_inputs.as_deref(),
    ))
}

fn cut_position(view: &View, order: &CutOrder, retain_from: &str) -> Option<TimelinePosition> {
    order
        .events
        .iter()
        .find(|event| event.id == retain_from)
        .map(|event| event.position.clone())
        .or_else(|| {
            view.history
                .iter()
                .find(|entry| entry.event_id == retain_from)
                .map(|entry| entry.position.clone())
        })
}

/// The running turn's inputs the cut replaces, as the model saw them
/// (ContextCompaction §5.9): the pins the compaction in effect already
/// carries, then the inputs the turn consumed at or after that compaction's
/// cut and before `retain_from`, in event order. Without one, they are every
/// input the turn consumed since its `turn/start`. The user content and every
/// keyless raw block of each input, as the renderer places it; keyed blocks
/// are excluded, because the keyed baseline replays them. The messages take
/// at most `PINNED_SHARE` of the input budget, beyond which each input keeps
/// its head and tail with a marker naming its `input/message` event id.
fn pinned_inputs(
    view: &View,
    window: Option<&CutWindow>,
    turn: Option<(&str, Option<&CarriedPins>)>,
    retain_from: &str,
    model: &dyn ContextModel,
) -> Pinned {
    let Some(window) = window else {
        return Pinned::default();
    };
    let events = &window.events;
    let Some(cut) = events.iter().position(|event| event.id == retain_from) else {
        return Pinned::default();
    };
    pinned_from(
        view,
        &window.branches,
        &window.positions,
        events,
        cut,
        turn,
        model,
    )
}

fn pinned_at(
    view: &View,
    window: Option<&PinWindow>,
    cut: Option<&TimelinePosition>,
    turn: Option<(&str, Option<&CarriedPins>)>,
    model: &dyn ContextModel,
) -> Pinned {
    let (Some(window), Some(cut)) = (window, cut) else {
        return Pinned::default();
    };
    let cut = window.cut_index(cut);
    pinned_from(
        view,
        &window.branches,
        &window.positions,
        &window.events,
        cut,
        turn,
        model,
    )
}

fn pinned_from(
    view: &View,
    branches: &[String],
    positions: &[TimelinePosition],
    events: &[Arc<AgentEvent>],
    cut: usize,
    turn: Option<(&str, Option<&CarriedPins>)>,
    model: &dyn ContextModel,
) -> Pinned {
    let Some((turn_id, carried)) = turn else {
        return Pinned::default();
    };
    let start = events[..cut].iter().rposition(
        |event| matches!(&event.kind, EventKind::TurnStart(data) if data.turn_id == turn_id),
    );
    let carried_from = carried.and_then(|carried| {
        events
            .iter()
            .position(|event| event.id == carried.from)
            .or_else(|| {
                carried.from_position.as_ref().map(|from_pos| {
                    positions
                        .iter()
                        .take_while(|position| earlier(branches, position, from_pos))
                        .count()
                })
            })
    });
    let from = match (carried_from, start) {
        (Some(carried), Some(start)) => carried.max(start + 1),
        (Some(carried), None) => carried,
        (None, Some(start)) => start + 1,
        (None, None) => return Pinned::default(),
    };
    let messages: HashMap<&str, &InputMessageData> = events[..cut]
        .iter()
        .filter_map(|event| match &event.kind {
            EventKind::InputMessage(data) => Some((event.id.as_str(), data)),
            _ => None,
        })
        .collect();
    let checkpointed = view
        .context
        .full()
        .and_then(|context| context.checkpoint.as_ref())
        .map(|checkpoint| checkpoint.state.inputs.as_slice())
        .unwrap_or_default();
    let mut pins = carried
        .map(|carried| carried.pins.clone())
        .unwrap_or_default();
    for event in &events[from.min(cut)..cut] {
        let EventKind::InputConsumed(data) = &event.kind else {
            continue;
        };
        let input = messages.get(data.input_id.as_str()).copied().or_else(|| {
            checkpointed
                .iter()
                .find(|(id, _)| id == &data.input_id)
                .map(|(_, input)| input)
        });
        let Some(input) = input else {
            continue;
        };
        let mut rendered = Vec::new();
        for block in &input.blocks {
            if let InputBlock::Raw {
                text, key: None, ..
            } = block
            {
                rendered.push(Message::text(Role::User, text));
            }
        }
        if let Some(user) = &input.user {
            rendered.push(user_message(user));
        }
        if !rendered.is_empty() {
            pins.push(Pin {
                id: Some(data.input_id.clone()),
                messages: rendered,
            });
        }
    }
    if pins.is_empty() {
        return Pinned::default();
    }
    let count = |messages: &[Message]| {
        model.count_tokens(&ModelRequest::new("", "", messages.to_vec()))
            - model.count_tokens(&ModelRequest::new("", "", Vec::new()))
    };
    let limit = PINNED_SHARE * compaction_budget(model);
    let total: f64 = pins.iter().map(|pin| count(&pin.messages)).sum();
    let share = if total <= limit {
        limit
    } else {
        limit / pins.len() as f64
    };
    let mut messages = Vec::new();
    let mut ids = Vec::new();
    for pin in pins {
        if count(&pin.messages) <= share {
            ids.extend(std::iter::repeat_n(pin.id.clone(), pin.messages.len()));
            messages.extend(pin.messages);
        } else {
            let text = pin_text(&pin.messages);
            messages.push(truncate_pin(pin.id.as_deref(), &text, share, model));
            ids.push(pin.id);
        }
    }
    Pinned {
        messages,
        ids: ids.into_iter().collect(),
    }
}

/// The text of one input's messages, without the handle a previous
/// truncation appended: the truncation here adds its own.
fn pin_text(messages: &[Message]) -> String {
    let text = messages
        .iter()
        .map(|message| match &message.content {
            MessageContent::Text(text) => text.clone(),
            MessageContent::Parts(parts) => parts
                .iter()
                .filter_map(|part| match part {
                    MessagePart::Text { text, .. } => Some(text.clone()),
                    _ => None,
                })
                .collect::<Vec<_>>()
                .join("\n"),
        })
        .collect::<Vec<_>>()
        .join("\n");
    match text.rfind("\n[input ") {
        Some(index) if text[index + 1..].ends_with(']') && !text[index + 1..].contains('\n') => {
            text[..index].to_owned()
        }
        _ => text,
    }
}

/// One input's head and tail within `share`, with a marker naming the
/// `input/message` event id Recall opens when the input has one; a share too
/// small for the marker keeps the marker alone.
fn truncate_pin(id: Option<&str>, text: &str, share: f64, model: &dyn ContextModel) -> Message {
    let build = |keep: usize| {
        let body = truncate_middle(text, keep);
        Message::text(
            Role::User,
            match id {
                Some(id) => format!("{body}\n[input {id}]"),
                None => body,
            },
        )
    };
    let count = |message: &Message| {
        model.count_tokens(&ModelRequest::new("", "", vec![message.clone()]))
            - model.count_tokens(&ModelRequest::new("", "", Vec::new()))
    };
    if count(&build(0)) > share {
        return match id {
            Some(id) => Message::text(Role::User, format!("[input {id}]")),
            None => build(0),
        };
    }
    let (mut low, mut high) = (0, text.len());
    while low < high {
        let middle = (low + high).div_ceil(2);
        if count(&build(middle)) <= share {
            low = middle;
        } else {
            high = middle - 1;
        }
    }
    build(low)
}

/// Whether at least `RETAINED_SHARE × B` of new history has accumulated
/// since the branch's latest compaction attempt, of any trigger and any
/// outcome (ContextCompaction §5.6): the entries placed by events after that
/// attempt's start `through`, counted with `count_tokens` each and summed. A
/// branch with no start has all its history new. Automatic compaction runs
/// only when this holds; budget recovery is exempt.
///
/// `through` is a sequence of the branch that wrote the start, so it is
/// mapped through `positions` to that branch's last event at or before it,
/// and an entry is new when its own event follows that one in the context's
/// order: a child branch's smaller local sequences are still new after an
/// inherited attempt.
fn regrown(view: &View, start: Option<(&TimelinePosition, u64)>, model: &dyn ContextModel) -> bool {
    let Some((at, through)) = start else {
        return true;
    };
    let rank = |branch: &str| view.context.branches.iter().position(|name| name == branch);
    let boundary = rank(&at.branch_id);
    let count = |messages: Vec<Message>| model.count_tokens(&ModelRequest::new("", "", messages));
    let empty = count(Vec::new());
    let new: f64 = view
        .history
        .iter()
        .filter(|entry| match rank(&entry.position.branch_id) {
            Some(index) => match boundary {
                Some(boundary) => {
                    index > boundary || (index == boundary && entry.position.sequence > through)
                }
                None => true,
            },
            None => true,
        })
        .map(|entry| count(vec![entry.message.as_ref().clone()]) - empty)
        .sum();
    new >= RETAINED_SHARE * compaction_budget(model)
}

pub(crate) const MAX_TOKENS_ESCALATED_METADATA: &str = "lacusMaxTokensEscalated";

fn strip_max_tokens_escalated(request: Arc<ModelRequest>) -> (Arc<ModelRequest>, bool) {
    let escalated = request
        .metadata
        .as_ref()
        .and_then(|meta| meta.extensions.get(MAX_TOKENS_ESCALATED_METADATA))
        .and_then(serde_json::Value::as_bool)
        == Some(true);
    if !escalated {
        return (request, false);
    }
    let mut request = Arc::unwrap_or_clone(request);
    if let Some(meta) = request.metadata.as_mut() {
        meta.extensions.remove(MAX_TOKENS_ESCALATED_METADATA);
        if meta.session_id.is_none()
            && meta.run_id.is_none()
            && meta.trace_id.is_none()
            && meta.turn_id.is_none()
            && meta.startup.is_none()
            && meta.extensions.is_empty()
        {
            request.metadata = None;
        }
    }
    (Arc::new(request), true)
}

/// Keeps explicit thinking `budget_tokens` strictly below `max_tokens` when
/// Lacus clamps output allowance, preventing Bedrock Converse HTTP 400 errors
/// and Anthropic context-window overshoots.
pub(crate) fn clamp_thinking_budget_to_max_tokens(config: &mut ModelConfig, max_tokens: f64) {
    if !max_tokens.is_finite() {
        return;
    }
    if max_tokens <= 1_024.0 {
        if let Some(reasoning) = config.reasoning.as_mut()
            && reasoning.budget_tokens.is_some()
        {
            reasoning.budget_tokens = None;
            reasoning.enabled = None;
        }
        if let Some(thinking) = config
            .provider_options
            .as_mut()
            .and_then(|opts| opts.anthropic.as_mut())
            .and_then(|anthropic| anthropic.thinking.as_mut())
            && thinking.budget_tokens.is_some()
        {
            thinking.budget_tokens = None;
            thinking.thinking_type = Some(lacus_agent_types::AnthropicThinkingType::Disabled);
        }
        return;
    }
    let cap = (max_tokens - 1_024.0).floor().max(1_024.0);
    if let Some(reasoning) = config.reasoning.as_mut()
        && let Some(budget) = reasoning.budget_tokens
        && budget.is_finite()
        && budget >= max_tokens
    {
        reasoning.budget_tokens = Some(cap);
    }
    if let Some(thinking) = config
        .provider_options
        .as_mut()
        .and_then(|opts| opts.anthropic.as_mut())
        .and_then(|anthropic| anthropic.thinking.as_mut())
        && let Some(budget) = thinking.budget_tokens
        && budget.is_finite()
        && budget >= max_tokens
    {
        thinking.budget_tokens = Some(cap);
    }
}

fn within_escalated_output(
    request: Arc<ModelRequest>,
    model: &dyn ContextModel,
    estimated_input: f64,
) -> Arc<ModelRequest> {
    let model_max = request
        .capability_snapshot
        .as_ref()
        .map(|snap| snap.capabilities.max_output_tokens as f64)
        .filter(|&limit| limit > 0.0)
        .unwrap_or_else(|| model.output_tokens());
    let remaining = (model.context_window() - estimated_input).floor().max(0.0);
    let allowance = model_max.min(remaining).max(model.output_tokens().min(remaining));
    let over = request
        .config
        .as_ref()
        .and_then(|config| config.max_tokens)
        .is_some_and(|max| max > allowance);
    if !over || allowance <= 0.0 {
        return request;
    }
    let mut request = Arc::unwrap_or_clone(request);
    if let Some(config) = request.config.as_mut() {
        config.max_tokens = Some(allowance);
        clamp_thinking_budget_to_max_tokens(config, allowance);
    }
    Arc::new(request)
}

/// `request` with its `maxTokens` within the output allowance, so a request
/// below the threshold leaves room for its output.
pub(crate) fn within_output(
    request: Arc<ModelRequest>,
    model: &dyn ContextModel,
) -> Arc<ModelRequest> {
    let allowance = model.output_tokens();
    let over = request
        .config
        .as_ref()
        .and_then(|config| config.max_tokens)
        .is_some_and(|max| max > allowance);
    if !over {
        return request;
    }
    let mut request = Arc::unwrap_or_clone(request);
    if let Some(config) = request.config.as_mut() {
        config.max_tokens = Some(allowance);
        clamp_thinking_budget_to_max_tokens(config, allowance);
    }
    Arc::new(request)
}

/// The input budget `context_window − output_tokens` (physical hard capacity).
fn input_budget(model: &dyn ContextModel) -> f64 {
    (model.context_window() - model.output_tokens()).max(0.)
}

/// The compaction planning budget: `auto_compact_window − output_tokens` when a
/// custom/smart compaction window is active, else the full `input_budget`.
/// Keeping this distinct from `input_budget` prevents huge-window (1M) sessions
/// with a ~220K smart ceiling from skipping compaction as `nothing_to_compact`.
fn compaction_budget(model: &dyn ContextModel) -> f64 {
    let full = input_budget(model);
    model.auto_compact_window().map_or(full, |window| {
        (window as f64 - model.output_tokens()).clamp(0., full)
    })
}

/// The tokens `history[index..]` counts for every index.
fn tail_tokens(history: &[HistoryEntry], empty: f64, model: &dyn ContextModel) -> Vec<f64> {
    let mut tail = vec![0.; history.len() + 1];
    for (index, entry) in history.iter().enumerate().rev() {
        let message = ModelRequest::new("", "", vec![entry.message.as_ref().clone()]);
        tail[index] = tail[index + 1] + model.count_tokens(&message) - empty;
    }
    tail
}

/// The history entry after which a turn start can be the first cut the
/// retention rule keeps: the last entry whose retained tail still exceeds
/// `RETAINED_SHARE` of the input budget. The rule keeps the first cut whose
/// tail fits `min(RETAINED_SHARE × B, BOUND_SHARE × B − resident)`; a cut
/// keeping fewer entries keeps a larger tail too, so no cut before this
/// position can be kept (ContextCompaction §5.3).
fn cut_window<'a>(
    history: &'a [HistoryEntry],
    model: &dyn ContextModel,
) -> Option<&'a HistoryEntry> {
    let empty = model.count_tokens(&ModelRequest::new("", "", Vec::new()));
    let tail = tail_tokens(history, empty, model);
    let budget = RETAINED_SHARE * compaction_budget(model);
    let last = tail[..history.len()]
        .iter()
        .rposition(|tokens| *tokens > budget)?;
    history.get(last)
}

/// The retention rule of one compaction step (ContextCompaction §5.3): the
/// request frame and the running turn's pins are fixed for the step, so the
/// rule measures them once and answers each cut with its resident parts.
struct Retention<'a> {
    view: &'a View,
    model: &'a dyn ContextModel,
    /// The running turn and the pins it already carries (§5.9).
    turn: Option<(&'a str, Option<&'a CarriedPins>)>,
    manual: bool,
    /// The order the step's cuts come from: its turn starts are the manual
    /// limit's candidate.
    order: &'a CutOrder,
    pins: Option<&'a PinWindow>,
    empty: f64,
    frame: f64,
}

impl<'a> Retention<'a> {
    fn new(
        view: &'a View,
        model: &'a dyn ContextModel,
        turn: Option<(&'a str, Option<&'a CarriedPins>)>,
        manual: bool,
        order: &'a CutOrder,
        pins: Option<&'a PinWindow>,
    ) -> Self {
        let empty = model.count_tokens(&ModelRequest::new("", "", Vec::new()));
        // The frame is the same at every cut: the system prompt, the tool
        // declarations and the preparation's appended messages.
        let mut frame = (*view.request).clone();
        frame.messages = view
            .request
            .messages
            .get(view.prefix_len..)
            .unwrap_or_default()
            .to_vec();
        Self {
            view,
            model,
            turn,
            manual,
            order,
            pins,
            empty,
            frame: model.count_tokens(&frame),
        }
    }

    /// The tokens a compaction at `cut` cannot shrink: the frame, the keyed
    /// baseline at the cut, the pinned inputs at the cut's own size, the
    /// digest at its bound (its entries depend on the cut being chosen,
    /// §5.10) and the strategy's replacement.
    fn resident(
        &self,
        history: &[HistoryEntry],
        cut: &CompactionCut,
        replacement_size: f64,
    ) -> f64 {
        let count = |messages: Vec<Message>| {
            self.model
                .count_tokens(&ModelRequest::new("", "", messages))
        };
        let baseline = count(
            history[cut.entry - 1]
                .baseline
                .iter()
                .map(|entry| entry.message.as_ref().clone())
                .collect(),
        ) - self.empty;
        let position = cut_position(self.view, self.order, &cut.retain_from);
        let pins = count(
            pinned_at(
                self.view,
                self.pins,
                position.as_ref(),
                self.turn,
                self.model,
            )
            .messages,
        ) - self.empty;
        self.frame + baseline + pins + DIGEST_SHARE * compaction_budget(self.model) + replacement_size
    }

    /// The tokens `messages` count, beyond the empty list's own bytes.
    fn tokens(&self, messages: &[Message]) -> f64 {
        self.model
            .count_tokens(&ModelRequest::new("", "", messages.to_vec()))
            - self.empty
    }

    /// The index in `cuts` of the earliest cut whose kept tail fits
    /// `min(RETAINED_SHARE × B, BOUND_SHARE × B − resident)`; for a manual
    /// step, the latest turn's start when it keeps less. The cut that
    /// replaces everything fits whenever the resident parts fit half the
    /// budget, so the compaction reaches the bound by keeping no tail
    /// (§5.3). None when no cut qualifies.
    fn limit(
        &self,
        history: &[HistoryEntry],
        cuts: &[CompactionCut],
        replacement_size: f64,
    ) -> Option<usize> {
        let tail = tail_tokens(history, self.empty, self.model);
        let budget = compaction_budget(self.model);
        let fits = cuts.iter().position(|cut| {
            let resident_tokens = self.resident(history, cut, replacement_size);
            tail[cut.entry] <= (RETAINED_SHARE * budget).min(BOUND_SHARE * budget - resident_tokens)
        });
        let latest_turn = self
            .manual
            .then(|| {
                let start = self.order.events.iter().rfind(|event| event.turn_start)?;
                cuts.iter().position(|cut| cut.retain_from == start.id)
            })
            .flatten();
        fits.max(latest_turn)
    }
}

/// A re-plan of a completed compaction that overshoots the bound: the
/// entries from the first result's cut on, its legal cuts marked against a
/// limit recomputed from the replacement's actual size, that limit's index
/// and the pins the first result already carries (ContextCompaction §5.3).
struct Replan {
    history: Vec<HistoryEntry>,
    cuts: Vec<CompactionCut>,
    limit: usize,
    carried: CarriedPins,
}

/// The re-plan of `first`, or None when its overshoot is not curable by a
/// later cut: no cut fits the bound at the replacement's actual size, or the
/// limit it allows is not later than the first result's cut.
fn replanned(
    view: &View,
    model: &dyn ContextModel,
    turn: Option<(&str, Option<&CarriedPins>)>,
    manual: bool,
    first: &Composed,
    order: &CutOrder,
    pins: Option<&PinWindow>,
) -> Option<Replan> {
    let mut carried = CarriedPins::new(
        &first.retain_from,
        &first.replacement,
        first.parts.as_ref(),
        first.ids.as_deref(),
    );
    carried.from_position = cut_position(view, order, &first.retain_from);
    let rule = Retention::new(
        view,
        model,
        turn.map(|(turn, _)| (turn, Some(&carried))),
        manual,
        order,
        pins,
    );
    let history = &view.history[first.kept..];
    let mut cuts = legal_cuts(order, history);
    let strategy = first
        .parts
        .map_or(first.replacement.len(), |parts| parts.strategy as usize)
        .min(first.replacement.len());
    let limit = rule.limit(history, &cuts, rule.tokens(&first.replacement[..strategy]))?;
    if cuts[limit].entry == 0 {
        return None;
    }
    for cut in &mut cuts[..=limit] {
        cut.within_limit = true;
    }
    Some(Replan {
        history: history.to_vec(),
        cuts,
        limit,
        carried,
    })
}

/// The resident parts of a completed compaction, measured on the result
/// (ContextCompaction §5.3 step 5): the frame, the keyed baseline, and the
/// replacement's summary, digest and pinned inputs at their actual sizes.
fn resident_parts(
    view: &View,
    model: &dyn ContextModel,
    baseline: &[ContextBaselineEntry],
    replacement: &[Message],
    parts: Option<ReplacementParts>,
) -> Vec<(InsufficientSpacePartName, f64)> {
    let count = |messages: Vec<Message>| model.count_tokens(&ModelRequest::new("", "", messages));
    let base = count(Vec::new());
    let only = |system: Option<Arc<SystemPrompt>>, tools: Option<Arc<Vec<ToolDefinition>>>| {
        let mut request = ModelRequest::new("", "", Vec::new());
        request.system = system;
        request.tools = tools;
        model.count_tokens(&request) - base
    };
    let (strategy, digest) = parts.map_or((replacement.len(), 0), |parts| {
        (
            (parts.strategy as usize).min(replacement.len()),
            parts.digest as usize,
        )
    });
    let after_digest = (strategy + digest).min(replacement.len());
    vec![
        (
            InsufficientSpacePartName::SystemPrompt,
            only(view.request.system.clone(), None),
        ),
        (
            InsufficientSpacePartName::Tools,
            only(None, view.request.tools.clone()),
        ),
        (
            InsufficientSpacePartName::AppendedMessages,
            count(
                view.request.messages[view.prefix_len..]
                    .iter()
                    .map(|message| (**message).clone())
                    .collect(),
            ) - base,
        ),
        (
            InsufficientSpacePartName::KeyedBaseline,
            count(
                baseline
                    .iter()
                    .map(|entry| entry.message.as_ref().clone())
                    .collect(),
            ) - base,
        ),
        (
            InsufficientSpacePartName::Summary,
            count(replacement[..strategy].to_vec()) - base,
        ),
        (
            InsufficientSpacePartName::Digest,
            count(replacement[strategy..after_digest].to_vec()) - base,
        ),
        (
            InsufficientSpacePartName::PinnedInputs,
            count(replacement[after_digest..].to_vec()) - base,
        ),
    ]
}

/// The mark of a completed compaction whose request exceeds `bound`: the
/// named parts, largest first, until their sizes cover the excess
/// (ContextCompaction §5.3 step 5). The excess is measured from the total
/// the record reports, so a result whose resident parts fit but whose kept
/// tail, or a summary beyond its planned size, leaves it above the bound is
/// marked too; there the largest parts still cover the excess.
fn insufficient_space(
    parts: Vec<(InsufficientSpacePartName, f64)>,
    total: f64,
    bound: f64,
) -> Option<InsufficientSpace> {
    let mut excess: f64 = total - bound;
    if excess <= 0. {
        return None;
    }
    let mut sorted = parts;
    sorted.sort_by(|a, b| b.1.total_cmp(&a.1));
    let mut marked = Vec::new();
    for (part, tokens) in sorted {
        if excess <= 0. {
            break;
        }
        marked.push(InsufficientSpacePart { part, tokens });
        excess -= tokens;
    }
    Some(InsufficientSpace { parts: marked })
}

/// A terminal recovery error naming the resident parts or uncuttable
/// entries that still exceed the input budget (ContextCompaction §5.3).
fn recovery_overflow(
    outcome: &ContextCompactionResult,
    model: &dyn ContextModel,
    view: &View,
) -> HostError {
    let message = match outcome {
        ContextCompactionResult::Completed {
            replacement,
            context_baseline,
            replacement_parts,
            ..
        } => {
            let parts = resident_parts(
                view,
                model,
                context_baseline,
                replacement,
                *replacement_parts,
            );
            let resident: f64 = parts.iter().map(|(_, tokens)| tokens).sum();
            match insufficient_space(parts, resident, input_budget(model)) {
                Some(mark) => format!(
                    "Context recovery could not fit the request; too large: {}",
                    mark.parts
                        .iter()
                        .map(|part| format!("{} {:.0} tokens", part.part.name(), part.tokens))
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
                None => "Context recovery could not fit the request; the entries the last \
                         event placed cannot be cut."
                    .into(),
            }
        }
        _ => "Context recovery could not fit the request.".into(),
    };
    HostError::failed(message)
}

/// Every event boundary that replaces at least one entry without separating
/// a tool call from its results or context: turn starts, the events that
/// place entries and the boundary's own last event (replacing everything),
/// in order. None is marked within the retention limit yet.
fn legal_cuts(order: &CutOrder, history: &[HistoryEntry]) -> Vec<CompactionCut> {
    let rank = |branch: &str| order.branches.iter().position(|name| name == branch);
    let position = |branch: &str, sequence: u64| (rank(branch).unwrap_or(usize::MAX), sequence);
    let mut candidates: Vec<((usize, u64), String)> = order
        .events
        .iter()
        .filter(|event| event.turn_start || event.boundary)
        .map(|event| {
            (
                position(&event.position.branch_id, event.position.sequence),
                event.id.clone(),
            )
        })
        .chain(history.iter().map(|entry| {
            (
                position(&entry.position.branch_id, entry.position.sequence),
                entry.event_id.clone(),
            )
        }))
        .collect();
    candidates.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.cmp(&b.1)));
    candidates.dedup_by(|a, b| a.1 == b.1);
    let mut cuts = Vec::new();
    for (at, id) in candidates {
        let kept = history
            .iter()
            .filter(|entry| position(&entry.position.branch_id, entry.position.sequence) < at)
            .count();
        if kept == 0 || !separates_nothing(history, kept) {
            continue;
        }
        cuts.push(CompactionCut {
            retain_from: id,
            entry: kept,
            within_limit: false,
        });
    }
    cuts
}

/// No kept entry closes an open (unclosed) tool call from before `kept`, and
/// the first kept entry is not the context of a replaced result.
fn separates_nothing(history: &[HistoryEntry], kept: usize) -> bool {
    let mut open_before: HashMap<&str, usize> = HashMap::new();
    for entry in &history[..kept] {
        let MessageContent::Parts(parts) = &entry.message.content else {
            continue;
        };
        for part in parts {
            match part {
                MessagePart::ToolUse { id, .. } => {
                    *open_before.entry(id.as_str()).or_insert(0) += 1;
                }
                MessagePart::ToolResult { tool_use_id, .. } => {
                    if let Some(count) = open_before.get_mut(tool_use_id.as_str()) {
                        *count -= 1;
                        if *count == 0 {
                            open_before.remove(tool_use_id.as_str());
                        }
                    }
                }
                _ => {}
            }
        }
    }
    !history[kept..]
        .iter()
        .any(|entry| match &entry.message.content {
            MessageContent::Parts(parts) => parts.iter().any(|part| {
                matches!(part, MessagePart::ToolResult { tool_use_id, .. }
                if open_before.contains_key(tool_use_id.as_str()))
            }),
            MessageContent::Text(_) => false,
        })
        && !history.get(kept).is_some_and(|entry| entry.tool_context)
}

fn recall_mounted(request: &ModelRequest) -> bool {
    request.tools.as_ref().is_some_and(|tools| {
        tools
            .iter()
            .any(|tool| tool.name == crate::recall::RECALL_TOOL)
    })
}

fn structured_size(structured_content: &Option<JsonObject>) -> usize {
    structured_content.as_ref().map_or(0, |value| {
        serde_json::to_string(value).map_or(0, |text| text.len())
    })
}

fn tool_result_size(content: &ToolContent) -> usize {
    match content {
        ToolContent::Text(text) => text.len(),
        ToolContent::Blocks(blocks) => blocks
            .iter()
            .map(|block| match block {
                ContentBlock::Text { text } => text.len(),
                ContentBlock::Image { .. } => TOOL_RESULT_IMAGE_BYTES,
            })
            .sum(),
    }
}

fn has_image(content: &ToolContent) -> bool {
    matches!(
        content,
        ToolContent::Blocks(blocks)
            if blocks
                .iter()
                .any(|block| matches!(block, ContentBlock::Image { .. }))
    )
}

struct ToolResultEntry<'a> {
    index: usize,
    message_index: usize,
    entry_id: &'a str,
    position: &'a TimelinePosition,
    tool_use_id: &'a str,
    content: &'a ToolContent,
    structured_content: &'a Option<JsonObject>,
    is_error: Option<bool>,
}

fn tool_result_entry<'a>(
    view: &'a View,
    index: usize,
    first: usize,
) -> Option<ToolResultEntry<'a>> {
    let entry = view.history.get(index)?;
    if entry.tool_context || entry.message.role != Role::ToolResult {
        return None;
    }
    let MessageContent::Parts(parts) = &entry.message.content else {
        return None;
    };
    let [
        MessagePart::ToolResult {
            tool_use_id,
            content,
            structured_content,
            is_error,
        },
    ] = parts.as_slice()
    else {
        return None;
    };
    Some(ToolResultEntry {
        index,
        message_index: first + index,
        entry_id: &entry.id,
        position: &entry.position,
        tool_use_id,
        content,
        structured_content,
        is_error: *is_error,
    })
}

fn paired_tool_call<'a>(
    history: &'a [HistoryEntry],
    before_index: usize,
    tool_use_id: &str,
) -> Option<(&'a str, &'a JsonObject)> {
    for entry in history[..before_index.min(history.len())].iter().rev() {
        let MessageContent::Parts(parts) = &entry.message.content else {
            continue;
        };
        for part in parts {
            if let MessagePart::ToolUse {
                id, name, input, ..
            } = part
                && id == tool_use_id
            {
                return Some((name.as_str(), input));
            }
        }
    }
    None
}

fn prune_result(
    view: &View,
    model: &dyn ContextModel,
    entry: &ToolResultEntry<'_>,
    event_id: &str,
    working: &mut Option<ModelRequest>,
    projected: &mut f64,
    pruned_messages: &HashMap<String, Arc<Message>>,
) -> Option<(String, String, Arc<Message>)> {
    if entry.message_index >= view.prepared.messages.len() {
        return None;
    }
    let replacement = match pruned_messages.get(entry.entry_id) {
        Some(message) => message.clone(),
        None => {
            let tool_call = paired_tool_call(&view.history, entry.index, entry.tool_use_id);
            let part = pruned_part(
                entry.tool_use_id,
                entry.content,
                entry.structured_content,
                entry.is_error,
                event_id,
                tool_call,
            )?;
            Arc::new(Message {
                role: Role::ToolResult,
                content: MessageContent::Parts(vec![part]),
            })
        }
    };
    let original = message_request(view.history[entry.index].message.clone());
    let pruned = message_request(replacement.clone());
    let saved = model.count_tokens(&original) - model.count_tokens(&pruned);
    const MIN_PRUNE_SAVED_TOKENS: f64 = 64.0;
    if saved < MIN_PRUNE_SAVED_TOKENS {
        return None;
    }
    let request = working.get_or_insert_with(|| view.prepared.as_ref().clone());
    request.messages[entry.message_index] = replacement.clone();
    *projected = (*projected - saved).max(0.0);
    Some((
        entry.entry_id.to_owned(),
        entry.tool_use_id.to_owned(),
        replacement,
    ))
}

/// Replaces a superseded read with a concise placeholder that needs no recall
/// lookup, since a newer read or edit of the same file supersedes it.
fn prune_superseded_result(
    view: &View,
    model: &dyn ContextModel,
    entry: &ToolResultEntry<'_>,
    working: &mut Option<ModelRequest>,
    projected: &mut f64,
    pruned_messages: &HashMap<String, Arc<Message>>,
) -> Option<(String, String, Arc<Message>)> {
    if entry.message_index >= view.prepared.messages.len() {
        return None;
    }
    let replacement = match pruned_messages.get(entry.entry_id) {
        Some(message) => message.clone(),
        None => {
            let structured_content = (structured_size(entry.structured_content)
                <= TOOL_RESULT_KEEP)
                .then(|| entry.structured_content.clone())
                .flatten();
            let part = MessagePart::ToolResult {
                tool_use_id: entry.tool_use_id.to_owned(),
                content: ToolContent::Text(
                    "[Superseded by later edit/read of this file; content omitted.]".to_owned(),
                ),
                structured_content,
                is_error: entry.is_error,
            };
            Arc::new(Message {
                role: Role::ToolResult,
                content: MessageContent::Parts(vec![part]),
            })
        }
    };
    let original = message_request(view.history[entry.index].message.clone());
    let pruned = message_request(replacement.clone());
    let saved = model.count_tokens(&original) - model.count_tokens(&pruned);
    const MIN_PRUNE_SAVED_TOKENS: f64 = 64.0;
    if saved < MIN_PRUNE_SAVED_TOKENS {
        return None;
    }
    let request = working.get_or_insert_with(|| view.prepared.as_ref().clone());
    request.messages[entry.message_index] = replacement.clone();
    *projected = (*projected - saved).max(0.0);
    Some((
        entry.entry_id.to_owned(),
        entry.tool_use_id.to_owned(),
        replacement,
    ))
}

fn message_request(message: Arc<Message>) -> ModelRequest {
    ModelRequest {
        messages: vec![message],
        ..ModelRequest::new("", "", Vec::new())
    }
}

fn pruned_text_body(
    text: &str,
    structured_content: &Option<JsonObject>,
    is_error: Option<bool>,
    tool_call: Option<(&str, &JsonObject)>,
) -> String {
    let header_prefix = structured_content
        .as_ref()
        .and_then(|map| {
            if let Some(path) = map.get("path").and_then(Value::as_str) {
                if let Some(count) = map.get("replacementCount").and_then(Value::as_u64) {
                    return Some(format!("[Pruned edit: {path}, {count} replacement(s)]\n"));
                }
                if let Some(bytes) = map.get("bytesWritten").and_then(Value::as_u64) {
                    return Some(format!("[Pruned write: {path}, {bytes} bytes]\n"));
                }
                let offset = map.get("offset").and_then(Value::as_u64);
                let lines = map
                    .get("lines")
                    .or_else(|| map.get("totalLines"))
                    .and_then(Value::as_u64);
                let detail = match (offset, lines) {
                    (Some(off), Some(total)) => format!("lines {off}.. ({total} total)"),
                    (Some(off), None) => format!("from line {off}"),
                    (None, Some(total)) => format!("{total} lines"),
                    (None, None) => return Some(format!("[Pruned read: {path}]\n")),
                };
                return Some(format!("[Pruned read: {path}, {detail}]\n"));
            }
            if let Some(files) = map.get("files").and_then(Value::as_array) {
                let names: Vec<&str> = files
                    .iter()
                    .filter_map(|f| {
                        f.get("path")
                            .or_else(|| f.get("file"))
                            .and_then(Value::as_str)
                    })
                    .take(5)
                    .collect();
                if !names.is_empty() {
                    let more = files.len().saturating_sub(names.len());
                    let suffix = if more > 0 {
                        format!(", +{more} more")
                    } else {
                        String::new()
                    };
                    return Some(format!("[Pruned batch: {}{suffix}]\n", names.join(", ")));
                }
            }
            if map.contains_key("exitCode") || map.contains_key("outputPath") {
                let exit = map
                    .get("exitCode")
                    .and_then(Value::as_i64)
                    .map(|c| format!("exit {c}"))
                    .unwrap_or_else(|| "exec".into());
                let out = map
                    .get("outputPath")
                    .and_then(Value::as_str)
                    .map(|p| format!(", output: {p}"))
                    .unwrap_or_default();
                return Some(format!("[Pruned exec ({exit}){out}]\n"));
            }
            None
        })
        .or_else(|| {
            // `HistoryRenderer` strips `structured_content` from rendered tool
            // results, so derive the pruned summary header from the paired ToolUse.
            let (name, input) = tool_call?;
            if let Some(path) = input
                .get("path")
                .or_else(|| input.get("file_path"))
                .and_then(Value::as_str)
            {
                return match name {
                    "read" => {
                        let offset = input.get("offset").and_then(Value::as_u64);
                        let limit = input.get("limit").and_then(Value::as_u64);
                        match (offset, limit) {
                            (Some(off), Some(lim)) => Some(format!(
                                "[Pruned read: {path}, lines {off}..{}]\n",
                                off.saturating_add(lim)
                            )),
                            (Some(off), None) => Some(format!("[Pruned read: {path}, from line {off}]\n")),
                            _ => Some(format!("[Pruned read: {path}]\n")),
                        }
                    }
                    "edit" => Some(format!("[Pruned edit: {path}]\n")),
                    "write" => Some(format!("[Pruned write: {path}]\n")),
                    _ => Some(format!("[Pruned {name}: {path}]\n")),
                };
            }
            if matches!(name, "exec" | "execute" | "shell" | "terminal_run")
                && let Some(cmd) = input.get("command").and_then(Value::as_str)
            {
                let brief: String = cmd.trim().chars().take(80).collect();
                let status = if is_error == Some(true) { "failed" } else { "ok" };
                return Some(format!("[Pruned {name} ({status}): {brief}]\n"));
            }
            None
        });
    let prefix = header_prefix.as_deref().unwrap_or("");
    let budget = TOOL_RESULT_KEEP.saturating_sub(prefix.len());
    if is_error == Some(true)
        && let Some(pos) = text.find("Key failure lines:")
    {
        let highlights = &text[pos..];
        let clipped_highlights = if highlights.len() > budget * 2 / 3 {
            truncate_middle(highlights, budget * 2 / 3)
        } else {
            highlights.to_owned()
        };
        let head_budget = budget.saturating_sub(clipped_highlights.len() + 24);
        if head_budget >= 160 && pos > 0 {
            let head = truncate_middle(&text[..pos], head_budget);
            return format!("{prefix}{head}\n\n{clipped_highlights}");
        }
        return format!("{prefix}{clipped_highlights}");
    }
    if is_error == Some(true)
        && let Some(extracted) = extract_high_signal_error_excerpt(text, budget.max(256))
    {
        return format!("{prefix}{extracted}");
    }
    format!("{prefix}{}", truncate_middle(text, budget.max(256)))
}

fn is_high_signal_error_line(line: &str) -> bool {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return false;
    }
    let lower = trimmed.to_ascii_lowercase();
    lower.contains("error[")
        || lower.starts_with("error:")
        || lower.contains(": error:")
        || lower.contains("failed")
        || lower.contains("assertionerror")
        || lower.contains("assertion `")
        || lower.contains("panicked at")
        || lower.starts_with("traceback")
        || lower.starts_with("--> ")
        || lower.contains("typeerror:")
        || lower.contains("syntaxerror:")
        || lower.contains("referenceerror:")
        || lower.contains("exception:")
        || lower.contains("undefined reference")
}

fn extract_high_signal_error_excerpt(text: &str, budget: usize) -> Option<String> {
    let lines: Vec<&str> = text.lines().collect();
    let mut selected = Vec::new();
    let mut signal_bytes = 0usize;
    let signal_budget = (budget * 2 / 3).max(200);
    let mut include_next = false;
    for line in &lines {
        let hit = is_high_signal_error_line(line);
        if hit || include_next {
            include_next = hit;
            let trimmed_end = line.trim_end();
            if trimmed_end.is_empty() {
                continue;
            }
            let clipped: String = trimmed_end.chars().take(240).collect();
            if signal_bytes + clipped.len() + 1 > signal_budget {
                break;
            }
            signal_bytes += clipped.len() + 1;
            selected.push(clipped);
            if selected.len() >= 18 {
                break;
            }
        }
    }
    if selected.is_empty() {
        return None;
    }
    let signals = format!("Key error lines:\n{}", selected.join("\n"));
    let tail_budget = budget.saturating_sub(signals.len() + 24);
    if tail_budget >= 160 {
        let tail_lines: Vec<&str> = lines
            .iter()
            .rev()
            .take(8)
            .copied()
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();
        let tail = truncate_middle(&tail_lines.join("\n"), tail_budget);
        if !tail.trim().is_empty() {
            return Some(format!("{signals}\n\nTail:\n{tail}"));
        }
    }
    Some(signals)
}

fn pruned_part(
    tool_use_id: &str,
    content: &ToolContent,
    structured_content: &Option<JsonObject>,
    is_error: Option<bool>,
    event_id: &str,
    tool_call: Option<(&str, &JsonObject)>,
) -> Option<MessagePart> {
    let hint = format!("Use recall with open=\"{event_id}\" to read the complete tool result.");
    let content = match content {
        ToolContent::Text(text) => {
            if text.len() <= TOOL_RESULT_KEEP {
                return None;
            }
            let body = pruned_text_body(text, structured_content, is_error, tool_call);
            let candidate = format!("{body}\n{hint}");
            if candidate.len() >= text.len() {
                return None;
            }
            ToolContent::Text(candidate)
        }
        ToolContent::Blocks(blocks) => {
            let contains_image = blocks
                .iter()
                .any(|block| matches!(block, ContentBlock::Image { .. }));
            let mut combined = String::new();
            for block in blocks {
                if let ContentBlock::Text { text } = block {
                    if !combined.is_empty() {
                        combined.push_str("\n\n");
                    }
                    combined.push_str(text);
                }
            }
            if !contains_image && combined.len() <= TOOL_RESULT_KEEP {
                return None;
            }
            let text = if combined.is_empty() {
                hint
            } else if combined.len() <= TOOL_RESULT_KEEP {
                format!("{combined}\n{hint}")
            } else {
                format!(
                    "{}\n{hint}",
                    pruned_text_body(&combined, structured_content, is_error, tool_call)
                )
            };
            let mut pruned = Vec::with_capacity(blocks.len());
            let mut text_placed = false;
            let image_placeholder = "[Image omitted from earlier tool result]";
            for block in blocks {
                match block {
                    ContentBlock::Text { .. } => {
                        if !text_placed {
                            pruned.push(ContentBlock::Text { text: text.clone() });
                            text_placed = true;
                        }
                    }
                    ContentBlock::Image { .. } => pruned.push(ContentBlock::Text {
                        text: image_placeholder.to_owned(),
                    }),
                }
            }
            if !text_placed {
                pruned.push(ContentBlock::Text { text });
            }
            ToolContent::Blocks(pruned)
        }
    };
    let structured_content = (structured_size(structured_content) <= TOOL_RESULT_KEEP)
        .then(|| structured_content.clone())
        .flatten();
    Some(MessagePart::ToolResult {
        tool_use_id: tool_use_id.to_owned(),
        content,
        structured_content,
        is_error,
    })
}

fn apply_pruned_calls(
    view: &View,
    pruned_calls: &HashSet<String>,
    pruned_tool_uses: &HashSet<(String, String)>,
    call_event_ids: &HashMap<String, String>,
    pruned_messages: &mut HashMap<String, Arc<Message>>,
    pruned_assistant_messages: &mut HashMap<String, (usize, Arc<Message>)>,
) -> Option<Arc<ModelRequest>> {
    let appended = view.request.messages.len().saturating_sub(view.prefix_len);
    let first = view
        .prepared
        .messages
        .len()
        .checked_sub(appended + view.history.len())?;
    let mut request: Option<ModelRequest> = None;
    for (index, entry) in view.history.iter().enumerate() {
        if entry.tool_context {
            continue;
        }
        if entry.message.role == Role::Assistant && !pruned_tool_uses.is_empty() {
            let entry_ids: HashSet<String> = match &entry.message.content {
                MessageContent::Parts(parts) => parts
                    .iter()
                    .filter_map(|part| match part {
                        MessagePart::ToolUse { id, .. }
                            if pruned_tool_uses.contains(&(entry.id.clone(), id.clone())) =>
                        {
                            Some(id.clone())
                        }
                        _ => None,
                    })
                    .collect(),
                _ => HashSet::new(),
            };
            let matched = entry_ids.len();
            if matched > 0 {
                let message = match pruned_assistant_messages.get(&entry.id) {
                    Some((cached_count, cached_msg)) if *cached_count == matched => {
                        Some(cached_msg.clone())
                    }
                    _ => prune_assistant_tool_uses(&entry.message, &entry_ids).map(|replaced| {
                        let arc = Arc::new(replaced);
                        pruned_assistant_messages.insert(entry.id.clone(), (matched, arc.clone()));
                        arc
                    }),
                };
                if let Some(message) = message {
                    let message_index = first + index;
                    let req = request.get_or_insert_with(|| view.prepared.as_ref().clone());
                    if message_index < req.messages.len() {
                        req.messages[message_index] = message;
                    }
                }
            }
            continue;
        }
        if entry.message.role != Role::ToolResult {
            continue;
        }
        let MessageContent::Parts(parts) = &entry.message.content else {
            continue;
        };
        let [
            MessagePart::ToolResult {
                tool_use_id,
                content,
                structured_content,
                is_error,
            },
        ] = parts.as_slice()
        else {
            continue;
        };
        if !pruned_calls.contains(&entry.id) {
            continue;
        }
        let message = if let Some(message) = pruned_messages.get(&entry.id) {
            message.clone()
        } else {
            let Some(event_id) = call_event_ids.get(&entry.id) else {
                continue;
            };
            let tool_call = paired_tool_call(&view.history, index, tool_use_id);
            let Some(part) = pruned_part(
                tool_use_id,
                content,
                structured_content,
                *is_error,
                event_id,
                tool_call,
            ) else {
                continue;
            };
            let message = Arc::new(Message {
                role: Role::ToolResult,
                content: MessageContent::Parts(vec![part]),
            });
            pruned_messages.insert(entry.id.clone(), message.clone());
            message
        };
        let message_index = first + index;
        let request = request.get_or_insert_with(|| view.prepared.as_ref().clone());
        if message_index < request.messages.len() {
            request.messages[message_index] = message;
        }
    }
    request.map(Arc::new)
}

/// Rebuilds the pruning state of this checkpoint epoch from the latest
/// persisted `model/call`: the stored request carries the exact pruned
/// `Arc<Message>` blocks that were sent, so a restored session reproduces the
/// same prefix without a new event or a database schema change.
fn sync_prune_checkpoint(prune: &mut PruneState, view: &View) {
    if prune.checkpoint_id.as_deref() != view.checkpoint_id() {
        prune.checkpoint_id = view.checkpoint_id().map(str::to_owned);
        prune.pruned_calls.clear();
        prune.pruned_tool_uses.clear();
        prune.call_event_ids.clear();
        prune.missing_call_event_ids.clear();
        prune.pruned_messages.clear();
        prune.pruned_assistant_messages.clear();
        prune.hydrated = false;
    }
}

fn hydrate_pruned(view: &View, prune: &mut PruneState) {
    let mut call = None;
    for event in view.events.iter().rev() {
        match &event.kind {
            EventKind::ContextCompaction(data)
                if matches!(data.outcome, ContextCompactionResult::Completed { .. }) =>
            {
                return;
            }
            EventKind::ModelCall(data) => {
                call = Some(data);
                break;
            }
            _ => {}
        }
    }
    let Some(call) = call else {
        return;
    };
    hydrate_pruned_call(view, prune, call);
}

fn hydrate_pruned_call(
    view: &View,
    prune: &mut PruneState,
    call: &lacus_agent_types::ModelCallData,
) {
    // Preserve chronological order per `tool_use_id` so repeated provider ids
    // (e.g. `call_0` across turns) align 1-to-1 with their exact `HistoryEntry`.
    let mut history: HashMap<&str, std::collections::VecDeque<(&str, &Message)>> = HashMap::new();
    let mut history_uses: HashMap<&str, std::collections::VecDeque<(&str, &JsonObject)>> =
        HashMap::new();
    for entry in &view.history {
        if entry.tool_context {
            continue;
        }
        let MessageContent::Parts(parts) = &entry.message.content else {
            continue;
        };
        match entry.message.role {
            Role::ToolResult => {
                if let [MessagePart::ToolResult { tool_use_id, .. }] = parts.as_slice() {
                    history
                        .entry(tool_use_id.as_str())
                        .or_default()
                        .push_back((entry.id.as_str(), entry.message.as_ref()));
                }
            }
            Role::Assistant => {
                for part in parts {
                    if let MessagePart::ToolUse { id, input, .. } = part {
                        history_uses
                            .entry(id.as_str())
                            .or_default()
                            .push_back((entry.id.as_str(), input));
                    }
                }
            }
            _ => {}
        }
    }
    for message in &call.request.messages {
        let MessageContent::Parts(parts) = &message.content else {
            continue;
        };
        if message.role == Role::Assistant {
            for part in parts {
                if let MessagePart::ToolUse {
                    id, name, input, ..
                } = part
                    && let Some((entry_id, original)) = history_uses
                        .get_mut(id.as_str())
                        .and_then(std::collections::VecDeque::pop_front)
                    && original != input
                    && has_tool_use_pruning_marker(name, input)
                {
                    prune
                        .pruned_tool_uses
                        .insert((entry_id.to_owned(), id.clone()));
                }
            }
            continue;
        }
        if message.role != Role::ToolResult {
            continue;
        }
        let [
            MessagePart::ToolResult {
                tool_use_id,
                content,
                ..
            },
        ] = parts.as_slice()
        else {
            continue;
        };
        let Some((entry_id, original)) = history
            .get_mut(tool_use_id.as_str())
            .and_then(std::collections::VecDeque::pop_front)
        else {
            continue;
        };
        if original.content == message.content || !has_pruning_marker(content) {
            continue;
        }
        prune.pruned_calls.insert(entry_id.to_owned());
        prune
            .pruned_messages
            .insert(entry_id.to_owned(), message.clone());
    }
}

const WRITE_TOOL_USE_PRUNE_ABOVE: usize = 4_096;
const EDIT_TOOL_USE_PRUNE_ABOVE: usize = 6_144;
const EDIT_FIELD_PRUNE_ABOVE: usize = 256;

fn prune_tool_use_input(name: &str, input: &JsonObject) -> Option<JsonObject> {
    match name {
        "write" => {
            let content = input.get("content").and_then(Value::as_str)?;
            if content.len() <= WRITE_TOOL_USE_PRUNE_ABOVE {
                return None;
            }
            let path = input
                .get("path")
                .and_then(Value::as_str)
                .unwrap_or("<file>");
            let lines = content.split('\n').count();
            let mut next = input.clone();
            next.insert(
                "content".into(),
                Value::String(format!(
                    "[Content omitted ({} chars, {lines} lines); written to {path}. Use read or recall.]",
                    content.len()
                )),
            );
            Some(next)
        }
        "edit" => {
            let total = edit_input_payload_len(input);
            if total <= EDIT_TOOL_USE_PRUNE_ABOVE {
                return None;
            }
            let mut next = input.clone();
            let mut changed = false;
            for key in ["oldText", "newText"] {
                if let Some(text) = next.get(key).and_then(Value::as_str)
                    && text.len() > EDIT_FIELD_PRUNE_ABOVE
                {
                    next.insert(key.into(), Value::String(format_omitted_edit_snippet(text)));
                    changed = true;
                }
            }
            if let Some(Value::Array(edits)) = next.get_mut("edits") {
                for item in edits.iter_mut() {
                    let Some(obj) = item.as_object_mut() else {
                        continue;
                    };
                    for key in ["oldText", "newText"] {
                        if let Some(text) = obj.get(key).and_then(Value::as_str)
                            && text.len() > EDIT_FIELD_PRUNE_ABOVE
                        {
                            obj.insert(
                                key.into(),
                                Value::String(format_omitted_edit_snippet(text)),
                            );
                            changed = true;
                        }
                    }
                }
            }
            changed.then_some(next)
        }
        _ => None,
    }
}

fn format_omitted_edit_snippet(text: &str) -> String {
    let lines = text.split('\n').count();
    let head = text
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map(|line| line.chars().take(90).collect::<String>());
    let tail = text
        .lines()
        .rev()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map(|line| line.chars().take(90).collect::<String>());
    match (head, tail) {
        (Some(h), Some(t)) if h != t => {
            format!("[Omitted ({} chars, {lines} lines); head: `{h}` ... tail: `{t}`]", text.len())
        }
        (Some(h), _) => format!("[Omitted ({} chars, {lines} lines); head: `{h}`]", text.len()),
        _ => format!("[Omitted ({} chars, {lines} lines)]", text.len()),
    }
}

fn edit_input_payload_len(input: &JsonObject) -> usize {
    let mut total = 0usize;
    for key in ["oldText", "newText"] {
        if let Some(text) = input.get(key).and_then(Value::as_str) {
            total += text.len();
        }
    }
    if let Some(Value::Array(edits)) = input.get("edits") {
        for item in edits {
            if let Some(obj) = item.as_object() {
                for key in ["oldText", "newText"] {
                    if let Some(text) = obj.get(key).and_then(Value::as_str) {
                        total += text.len();
                    }
                }
            }
        }
    }
    total
}

fn prune_assistant_tool_uses(message: &Message, pruned_ids: &HashSet<String>) -> Option<Message> {
    let MessageContent::Parts(parts) = &message.content else {
        return None;
    };
    let mut changed = false;
    let next_parts: Vec<MessagePart> = parts
        .iter()
        .map(|part| match part {
            MessagePart::ToolUse {
                id,
                name,
                input,
                provider_metadata,
                start_time,
            } if pruned_ids.contains(id) => {
                if let Some(next_input) = prune_tool_use_input(name, input) {
                    changed = true;
                    MessagePart::ToolUse {
                        id: id.clone(),
                        name: name.clone(),
                        input: next_input,
                        provider_metadata: provider_metadata.clone(),
                        start_time: start_time.clone(),
                    }
                } else {
                    part.clone()
                }
            }
            _ => part.clone(),
        })
        .collect();
    changed.then_some(Message {
        role: Role::Assistant,
        content: MessageContent::Parts(next_parts),
    })
}

fn has_tool_use_pruning_marker(name: &str, input: &JsonObject) -> bool {
    match name {
        "write" => input
            .get("content")
            .and_then(Value::as_str)
            .is_some_and(|text| text.starts_with("[Content omitted (")),
        "edit" => {
            let direct = ["oldText", "newText"].iter().any(|key| {
                input
                    .get(*key)
                    .and_then(Value::as_str)
                    .is_some_and(|text| text.starts_with("[Omitted ("))
            });
            let nested = input
                .get("edits")
                .and_then(Value::as_array)
                .is_some_and(|edits| {
                    edits.iter().any(|item| {
                        item.as_object().is_some_and(|obj| {
                            ["oldText", "newText"].iter().any(|key| {
                                obj.get(*key)
                                    .and_then(Value::as_str)
                                    .is_some_and(|text| text.starts_with("[Omitted ("))
                            })
                        })
                    })
                });
            direct || nested
        }
        _ => false,
    }
}

fn has_pruning_marker(content: &ToolContent) -> bool {
    const MARKERS: [&str; 3] = [
        "Use recall with open=\"",
        "[Superseded by later edit/read of this file; content omitted.]",
        "[Image omitted from earlier tool result]",
    ];
    let marked = |text: &str| MARKERS.iter().any(|marker| text.contains(marker));
    match content {
        ToolContent::Text(text) => marked(text),
        ToolContent::Blocks(blocks) => blocks.iter().any(|block| match block {
            ContentBlock::Text { text } => marked(text),
            ContentBlock::Image { .. } => false,
        }),
    }
}

pub(crate) fn check_cancel(cancel: &CancellationToken) -> Result<(), HostError> {
    if cancel.is_cancelled() {
        Err(HostError::Cancelled("Operation cancelled".into()))
    } else {
        Ok(())
    }
}

/// Whether `left` sits before `right` in the branch chain.
fn earlier(branches: &[String], left: &TimelinePosition, right: &TimelinePosition) -> bool {
    let rank = |branch: &str| branches.iter().position(|name| name == branch);
    (rank(&left.branch_id), left.sequence) < (rank(&right.branch_id), right.sequence)
}

/// Whether `left` sits after `right` in the branch chain.
fn later(branches: &[String], left: &TimelinePosition, right: &TimelinePosition) -> bool {
    earlier(branches, right, left)
}

/// The facts a request's estimate compares against, oldest first on the
/// chain: the newest provider usage, the model call it measured, the newest
/// completed compaction and the newest adopted configuration. One page each.
pub(crate) async fn estimate_events(
    timeline: &Timeline,
    policy: Option<&ContextPolicy>,
) -> lacus_agent_runtime::Result<Vec<EstimateEvent>> {
    let mut facts: Vec<EstimateEvent> = Vec::new();
    let usage = timeline
        .query(newest_chain(Some("model/usage"), None, None, 1))
        .await?;
    if let Some((usage_event, usage_position)) = usage.events.into_iter().zip(usage.positions).next()
    {
        let EventKind::ModelUsage(data) = &usage_event.kind else {
            unreachable!("the read selects one model/usage")
        };
        let request_id = data.request_id.clone();
        let usage_branch = usage_position.branch_id.clone();
        let usage_sequence = usage_position.sequence;
        facts.push((usage_position, usage_event));
        let cached = policy.and_then(|policy| {
            let event = policy.cached_call_event(&request_id)?;
            (usage_branch == timeline.branch_id() && event.sequence < usage_sequence)
                .then_some(event)
        });
        if let Some(event) = cached {
            facts.push((
                TimelinePosition {
                    branch_id: timeline.branch_id(),
                    sequence: event.sequence,
                },
                event,
            ));
        } else {
            let call = timeline
                .query(newest_chain(
                    Some("model/call"),
                    None,
                    Some(TimelineQueryPredicate {
                        path: "request_id".into(),
                        value: json!(request_id),
                    }),
                    1,
                ))
                .await?;
            facts.extend(call.positions.into_iter().zip(call.events));
        }
    }
    let compaction = timeline
        .query(newest_chain(
            Some("context/compaction"),
            None,
            Some(TimelineQueryPredicate {
                path: "status".into(),
                value: json!("completed"),
            }),
            1,
        ))
        .await?;
    facts.extend(compaction.positions.into_iter().zip(compaction.events));
    let configured = timeline
        .query(newest_chain(Some("context/configured"), None, None, 1))
        .await?;
    facts.extend(configured.positions.into_iter().zip(configured.events));
    let branches: Vec<String> = timeline
        .ancestors()
        .into_iter()
        .map(|(branch, _)| branch)
        .chain(std::iter::once(timeline.branch_id()))
        .collect();
    facts.sort_by_key(|(position, _)| {
        let rank = branches
            .iter()
            .position(|branch| branch == &position.branch_id);
        (rank, position.sequence)
    });
    Ok(facts)
}
