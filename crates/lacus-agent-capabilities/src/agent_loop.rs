use crate::{
    context_policy::{
        CompactionStep, ContextPolicy, MAX_TOKENS_ESCALATED_METADATA, configured_request,
        within_output,
    },
    context_preparation::ContextPreparation,
    history::HistoryRenderer,
    host::{CompactionStrategyHost, ContextModelHost, HostError, PrepareModelHost},
    steer::REPLACED_BY_STEER,
    tool_binding::ToolBinding,
};
use futures_util::FutureExt;
use lacus_agent_runtime::{
    AgentError, CAPABILITY_RELOADING, Dispatcher, LoopPhase, LoopSnapshot, LoopState,
    ModelProgress, ModelRetry, Names, Result, RetryCause, StateCell, Timeline, TimelineIdentity,
    rebuild_facts_without_request_bodies,
};
use lacus_agent_types::*;
use rutis::Ctx;
use rutis::host::{BoxFuture, CtxHost, DynPlugin, Effect, ErrorKind, Key, TypeKey};
use std::collections::{HashSet, VecDeque};
use std::panic::AssertUnwindSafe;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicU64, Ordering},
};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio_util::{sync::CancellationToken, task::TaskTracker};

#[derive(PartialEq)]
enum Stage {
    Preparing,
    Model,
    Tools,
}
struct Request {
    id: String,
    stage: Stage,
    calls: Vec<ToolCall>,
    call_event_id: Option<String>,
    source: Option<ContextPrepareData>,
    preparation: Option<CancellationToken>,
    /// Calls of this request in the order they started (`step/tool-use-start`).
    started: Vec<String>,
    /// Whether this request committed any text block (`step/text`).
    has_text: bool,
    /// Whether this request committed non-whitespace visible text.
    has_visible_text: bool,
    /// Whether this request committed a thinking block (`step/thinking`).
    has_thinking: bool,
    /// A steer was consumed while this Loop still owned the request, before
    /// its `context/prepare`: it ends Cancelled instead of being handed over.
    replaced: bool,
}
const MAX_TOKENS_ESCALATION_RETRIES: u8 = 2;
const MAX_TURN_TOKENS_ESCALATION_RETRIES: u8 = 6;
const MAX_MALFORMED_TOOL_RETRIES: u8 = 2;
const MAX_TURN_MALFORMED_TOOL_RETRIES: u8 = 6;
const MAX_EMPTY_REPLY_RETRIES: u8 = 2;
const MAX_TURN_EMPTY_REPLY_RETRIES: u8 = 6;
const MAX_CONSECUTIVE_TRANSIENT_RETRIES: u8 = 4;
const MAX_TURN_TRANSIENT_RETRIES: u8 = 12;

struct Turn {
    id: String,
    /// `turn/start` was dispatched; before that the turn only guards
    /// against a second start and is not published as running.
    open: bool,
    request: Option<Request>,
    ending: bool,
    interrupted: Option<String>,
    /// Set for a turn rebuilt after a reload: it ends Failed once its
    /// outstanding operations have terminals, and starts no new work.
    failed: Option<String>,
    /// Consecutive automatic `max_tokens` escalations since the last clean
    /// step completion; resets on `Completed` / `ToolResult`.
    consecutive_max_tokens_retries: u8,
    /// Hard safety cap on total `max_tokens` recoveries within one turn.
    total_max_tokens_retries: u8,
    /// Consecutive automatic recoveries when the model emits malformed tool
    /// call arguments; resets on `Completed` / `ToolResult`.
    consecutive_malformed_tool_retries: u8,
    /// Hard safety cap on total malformed-tool recoveries within one turn.
    total_malformed_tool_retries: u8,
    /// Consecutive automatic retries when a thinking model ends with thinking
    /// only (zero visible text and zero tool calls); resets on completion.
    consecutive_empty_reply_retries: u8,
    /// Hard safety cap on total empty-reply retries within one turn.
    total_empty_reply_retries: u8,
    /// Consecutive automatic recoveries on transient stream/transport/provider
    /// errors; resets to 0 whenever a model call completes cleanly.
    consecutive_transient_retries: u8,
    /// Hard safety cap on total transient recoveries within a single turn.
    total_transient_retries: u8,
    /// One-shot `max_tokens` override applied on the next fresh preparation
    /// after a partial-output `max_tokens` truncation.
    max_tokens_override: Option<f64>,
    /// Cumulative reasoning step-downs applied during consecutive output-starved
    /// retries (`max_tokens` at ceiling or thinking-only empty replies); resets
    /// to 0 on clean completion / `ToolResult`.
    reasoning_step_downs: u8,
    /// One-shot cache-safe trailing user nudge appended after `prefix_len`
    /// (not persisted to timeline) to guide recovery from empty/malformed output.
    retry_nudge: Option<String>,
    /// One-shot cancellable backoff delay + status notice before preparing the next retry.
    retry_delay: Option<(Duration, ModelRetry)>,
}
#[derive(PartialEq, Eq)]
enum ModelPartsKey {
    Configured(String),
    Prepared,
}
#[derive(Default)]
struct ModelPartsCache {
    key: Option<ModelPartsKey>,
    tools: Option<Arc<Vec<ToolDefinition>>>,
    system: Option<Arc<SystemPrompt>>,
}
/// An applied input waiting for this Loop to consume it.
struct Applied {
    id: String,
    /// Sequence of its `input/applied`.
    sequence: u64,
    mode: InputMode,
}
impl Applied {
    fn new(event: &AgentEvent, data: &InputAppliedData) -> Self {
        Self {
            id: data.input_id.clone(),
            sequence: event.sequence,
            mode: data.mode.unwrap_or_default(),
        }
    }
}
/// The one outstanding manual compaction command: written and without a
/// result. Repeated requests join it (`AgentLoop::compact`); deduplication
/// belongs to the interaction boundary, not to a queue of commands.
struct Command {
    sequence: u64,
    /// The Loop has consumed the command; it starts at the next boundary.
    consumed: bool,
    /// The running step's cancellation.
    running: Option<CancellationToken>,
    /// Optional operator focus supplied via `/compact <focus>`.
    instructions: Option<String>,
}
#[derive(Default)]
struct CompactionSlot {
    command: Option<Command>,
    /// Why an interrupt cancelled the running step.
    stop_reason: Option<String>,
}
impl CompactionSlot {
    fn running(&self) -> bool {
        self.command
            .as_ref()
            .is_some_and(|command| command.running.is_some())
    }
    /// Consumed and waiting for a boundary.
    fn waiting(&self) -> bool {
        self.command
            .as_ref()
            .is_some_and(|command| command.consumed && command.running.is_none())
    }
}
/// The reason a `context/compact` consumed while another command is
/// outstanding is skipped.
pub const ALREADY_IN_PROGRESS: &str = "a compaction is already in progress";
pub struct AgentLoop {
    turn: Mutex<Option<Turn>>,
    /// Locked after `turn`.
    compaction: Mutex<CompactionSlot>,
    observable: Arc<StateCell<LoopSnapshot>>,
    timeline: Arc<Timeline>,
    /// Sequence of the last `stop/interrupt`. Inputs applied before it that
    /// were not consumed no longer drive a turn by themselves; they join the
    /// next turn that a later input starts.
    interrupted_at: AtomicU64,
    /// Applied inputs not yet consumed, in order. Folded from this Loop's
    /// own events.
    pending: Mutex<Vec<Applied>>,
    /// Inputs this Loop wrote `input/consumed` for, until that event is dispatched.
    claimed: Mutex<HashSet<String>>,
    prepare: Arc<PrepareModelHost>,
    /// Fixes each request's tools; released when its calls settle or its
    /// turn ends.
    binding: Arc<ToolBinding>,
    history: Arc<HistoryRenderer>,
    /// The request's tool and system arcs, reused while the adopted
    /// configuration they come from is unchanged.
    model_parts: Mutex<ModelPartsCache>,
    /// The Session's guide entries, for the host-prepared path.
    guide: Arc<crate::prompt_guide::GuideEntries>,
    /// This Session's timeline identity.
    session: String,
    /// This branch's timeline id, which selects the entries in force.
    branch: String,
    /// Compaction is bound: budget recovery and manual steps run.
    policy: Option<Arc<ContextPolicy>>,
    ctx: Ctx,
    context_preparation: Option<Key<ContextPreparation>>,
    model_progress: Key<StateCell<ModelProgress>>,
    tasks: TaskTracker,
    lifecycle: CancellationToken,
    dispatcher: Arc<Dispatcher>,
}
impl AgentLoop {
    fn publish(&self, slot: &Option<Turn>) {
        let compaction = self.compaction.lock().unwrap();
        self.publish_with(slot, &compaction);
    }
    fn publish_with(&self, slot: &Option<Turn>, compaction: &CompactionSlot) {
        let open = slot.as_ref().filter(|turn| turn.open);
        let phase = match slot {
            Some(turn) if turn.interrupted.is_some() => LoopPhase::Stopping,
            Some(turn) if turn.open => LoopPhase::Running,
            _ if compaction.running() => {
                if compaction.stop_reason.is_some() {
                    LoopPhase::Stopping
                } else {
                    LoopPhase::Running
                }
            }
            _ => LoopPhase::Idle,
        };
        self.observable.set(LoopSnapshot {
            phase,
            turn_id: open.map(|turn| turn.id.clone()),
        });
    }
    /// Whether an unclaimed applied input asks to run: a steer or queue
    /// input applied after the last interrupt. Append inputs never drive;
    /// they join whatever request is built next.
    fn driven(&self) -> bool {
        let interrupted_at = self.interrupted_at.load(Ordering::Acquire);
        let claimed = self.claimed.lock().unwrap();
        self.pending.lock().unwrap().iter().any(|input| {
            input.mode != InputMode::Append
                && input.sequence > interrupted_at
                && !claimed.contains(&input.id)
        })
    }
    /// The only writer of `context/compact`. With a command outstanding
    /// (written and without a result) it writes nothing and returns that
    /// command's sequence, so every caller waits for the same result;
    /// otherwise it appends the command and returns its sequence.
    pub fn compact(&self) -> Result<u64> {
        self.compact_with_instructions(None)
    }
    /// Like [`Self::compact`], optionally attaching user focus instructions
    /// (from `/compact <focus>`) for the summarizer.
    pub fn compact_with_instructions(&self, instructions: Option<String>) -> Result<u64> {
        let mut compaction = self.compaction.lock().unwrap();
        if let Some(command) = &compaction.command {
            return Ok(command.sequence);
        }
        let sequence = self
            .timeline
            .append(EventKind::ContextCompact(ContextCompactData {}).into())?
            .sequence;
        compaction.command = Some(Command {
            sequence,
            consumed: false,
            running: None,
            instructions,
        });
        Ok(sequence)
    }
    /// Starts a turn when idle and an applied input drives one; nothing
    /// starts while a compaction step runs.
    fn try_start(&self, slot: &mut Option<Turn>) -> Result<()> {
        if slot.is_some() || self.compaction.lock().unwrap().running() {
            return Ok(());
        }
        if !self.driven() {
            return Ok(());
        }
        let id = uuid::Uuid::new_v4().to_string();
        *slot = Some(Turn {
            id: id.clone(),
            open: false,
            request: None,
            ending: false,
            interrupted: None,
            failed: None,
            consecutive_max_tokens_retries: 0,
            total_max_tokens_retries: 0,
            consecutive_malformed_tool_retries: 0,
            total_malformed_tool_retries: 0,
            consecutive_empty_reply_retries: 0,
            total_empty_reply_retries: 0,
            consecutive_transient_retries: 0,
            total_transient_retries: 0,
            max_tokens_override: None,
            reasoning_step_downs: 0,
            retry_nudge: None,
            retry_delay: None,
        });
        self.timeline
            .append(EventKind::TurnStart(TurnStartData { turn_id: id }).into())?;
        Ok(())
    }
    fn end(&self, turn: &mut Turn, outcome: TurnOutcome) -> Result<()> {
        if turn.ending {
            return Err(AgentError::fault("Loop", "turn ended twice"));
        }
        turn.ending = true;
        let outcome = match &turn.failed {
            Some(error) => TurnOutcome::Failed {
                error: error.clone(),
            },
            None => outcome,
        };
        let mut events = Vec::new();
        // Calls of a completed output that were never dispatched are closed
        // here, in the turn end's batch (ADR agent-029 decision 3).
        if let Some(request) = turn.request.as_ref().filter(|request| {
            request.stage == Stage::Tools
                && request.call_event_id.is_none()
                && !request.calls.is_empty()
        }) {
            let reason = match &outcome {
                TurnOutcome::Completed { reason } | TurnOutcome::Cancelled { reason } => reason,
                TurnOutcome::Failed { error } => error,
            };
            let mut calls: Vec<&ToolCall> = request.calls.iter().collect();
            calls.sort_by_key(|call| request.started.iter().position(|id| *id == call.id));
            events.push(
                EventKind::ToolResult(ToolResultData {
                    turn_id: turn.id.clone(),
                    request_id: request.id.clone(),
                    call_event_id: None,
                    results: calls
                        .into_iter()
                        .map(|call| ToolCallResult {
                            call_id: call.id.clone(),
                            result: ToolResult::error(format!("Tool was not executed: {reason}")),
                        })
                        .collect(),
                })
                .into(),
            );
        }
        events.push(
            EventKind::TurnEnd(TurnEndData {
                turn_id: turn.id.clone(),
                outcome,
            })
            .into(),
        );
        self.timeline.append_batch_registered(events, |_| Ok(()))?;
        Ok(())
    }
    /// A step boundary unless `source` retries a request: a pending
    /// compaction step runs before the next request, which waits for it.
    fn next_model(
        self: &Arc<Self>,
        turn: &mut Turn,
        source: Option<ContextPrepareData>,
        at: u64,
    ) -> Result<()> {
        if let Some(error) = turn.failed.clone() {
            return self.end(turn, TurnOutcome::Failed { error });
        }
        if let Some(reason) = &turn.interrupted {
            return self.end(
                turn,
                TurnOutcome::Cancelled {
                    reason: reason.clone(),
                },
            );
        }
        if source.is_none() {
            let mut compaction = self.compaction.lock().unwrap();
            if compaction.running() {
                turn.request = None;
                return Ok(());
            }
            if compaction.waiting() {
                turn.request = None;
                self.start_step(&mut compaction, Some(turn.id.clone()), at);
                return Ok(());
            }
        }
        self.start_request(turn, source)
    }
    /// Starts the waiting step in a tracked task; its result resumes the Loop.
    fn start_step(
        self: &Arc<Self>,
        compaction: &mut CompactionSlot,
        turn_id: Option<String>,
        through: u64,
    ) {
        if self.lifecycle.is_cancelled() {
            return;
        }
        let cancel = self.lifecycle.child_token();
        let command = compaction.command.as_mut().expect("a waiting step");
        command.running = Some(cancel.clone());
        let instructions = command.instructions.clone();
        let command = command.sequence;
        compaction.stop_reason = None;
        let owner = self.clone();
        self.tasks.spawn(async move {
            let result =
                AssertUnwindSafe(owner.run_step(turn_id, command, through, instructions, cancel))
                    .catch_unwind()
                    .await
                .map_err(|panic| {
                    AgentError::fault("Loop", lacus_agent_runtime::panic_message(panic))
                })
                .and_then(|result| result);
            if let Err(error) = result {
                owner.dispatcher.fail(error);
            }
        });
    }
    /// Builds the request as a preparation would and runs the one compaction
    /// path. A request that cannot be built ends the command without a start.
    async fn run_step(
        &self,
        turn_id: Option<String>,
        command: u64,
        through: u64,
        instructions: Option<String>,
        cancel: CancellationToken,
    ) -> Result<()> {
        let unstarted = |outcome| {
            self.timeline.append(
                EventKind::ContextCompaction(ContextCompactionData {
                    turn_id: turn_id.clone(),
                    request_id: None,
                    command: Some(command),
                    start: None,
                    through,
                    outcome,
                })
                .into(),
            )?;
            Ok(())
        };
        let failed = |error: String| {
            unstarted(ContextCompactionResult::Failed {
                error,
                diagnostics: None,
            })
        };
        let cancelled = || {
            if self.lifecycle.is_cancelled() {
                return CAPABILITY_RELOADING.to_owned();
            }
            self.compaction
                .lock()
                .unwrap()
                .stop_reason
                .clone()
                .unwrap_or_else(|| "Operation cancelled".to_owned())
        };
        let shared = self
            .context_preparation
            .as_ref()
            .and_then(|key| self.ctx.get_at(key))
            .and_then(|preparation| preparation.shared_policy());
        let policy = shared.as_deref().or(self.policy.as_deref());
        let Some(policy) = policy else {
            return failed("Context compaction is not available".into());
        };
        let (context, history) = self
            .history
            .rendered_context(&self.timeline, through)
            .await?;
        let Some(request) = configured_request(
            &crate::context_policy::PolicyContext::from_context(context.clone()),
            &history,
        ) else {
            return failed("Context is not configured; adopt a model first".into());
        };
        let events: Vec<Arc<AgentEvent>> =
            crate::context_policy::estimate_events(&self.timeline, Some(policy))
                .await?
                .into_iter()
                .map(|(_, event)| event)
                .collect();
        let mut view = policy
            .view(
                request,
                crate::context_policy::PolicyContext::from_context(context),
                history,
                through,
                events,
                Vec::new(),
            )
            .await
            .map_err(|error| AgentError::fault("Loop", error.to_string()))?;
        let model = match policy
            .resolver
            .resolve(view.prepared.clone(), cancel.clone())
            .await
        {
            Ok(_) | Err(_) if cancel.is_cancelled() => {
                return unstarted(ContextCompactionResult::Cancelled {
                    reason: cancelled(),
                });
            }
            Ok(model) => model,
            Err(error) => return failed(error.to_string()),
        };
        view.request = within_output(view.request.clone(), model.as_ref());
        view.prepared = within_output(view.prepared.clone(), model.as_ref());
        policy
            .apply_pruned(&mut view, false)
            .await
            .map_err(|error| AgentError::fault("Loop", error.to_string()))?;
        let estimate = policy
            .estimate(&view.prepared, model.as_ref(), view.events())
            .map_err(|error| AgentError::fault("Loop", error.to_string()))?;
        policy
            .compact_step(
                CompactionStep {
                    turn_id,
                    request_id: None,
                    command: Some(command),
                    through,
                    trigger: CompactionTrigger::Manual,
                    provider_budget: None,
                    instructions,
                },
                &view,
                model,
                &estimate,
                cancel,
                &cancelled,
            )
            .await
            .map_err(|error| match error {
                HostError::Cancelled(reason) => AgentError::Cancelled(reason),
                error => AgentError::fault("Loop", error.to_string()),
            })?;
        Ok(())
    }
    /// Writes the inputs the next request consumes, then its `step/model-start`.
    fn start_request(&self, turn: &mut Turn, source: Option<ContextPrepareData>) -> Result<()> {
        let chosen: Vec<String> = match source {
            Some(_) => Vec::new(),
            None => {
                let claimed = self.claimed.lock().unwrap();
                self.pending
                    .lock()
                    .unwrap()
                    .iter()
                    .map(|input| input.id.clone())
                    .filter(|id| !claimed.contains(id))
                    .collect()
            }
        };
        let id = uuid::Uuid::new_v4().to_string();
        let mut events: Vec<EventDraft> = chosen
            .iter()
            .map(|input_id| {
                EventKind::InputConsumed(InputConsumedData {
                    input_id: input_id.clone(),
                })
                .into()
            })
            .collect();
        events.push(
            EventKind::ModelStart(ModelStartData {
                turn_id: turn.id.clone(),
                request_id: id.clone(),
            })
            .into(),
        );
        self.claimed.lock().unwrap().extend(chosen);
        for event in events {
            self.timeline.append(event)?;
        }
        turn.request = Some(Request {
            id,
            stage: Stage::Preparing,
            calls: Vec::new(),
            call_event_id: None,
            source,
            preparation: None,
            started: Vec::new(),
            has_text: false,
            has_visible_text: false,
            has_thinking: false,
            replaced: false,
        });
        Ok(())
    }
    /// An input applied while a turn runs joins it as soon as the request
    /// allows. Every case waits for the request's terminal: a request this
    /// Loop still owns (not yet handed over with `context/prepare`) ends
    /// Cancelled now; one handed over is replaced by its current owner unless
    /// it already received model output; a tool batch carries the input with
    /// its results (ADR agent-029 decision 5).
    fn steer(&self, turn: &mut Turn) {
        if !turn.open
            || turn.ending
            || turn.interrupted.is_some()
            || turn.failed.is_some()
            || !self.driven()
        {
            return;
        }
        let Some(request) = turn
            .request
            .as_mut()
            .filter(|request| request.stage != Stage::Tools)
        else {
            return;
        };
        request.replaced = true;
        if let Some(cancel) = &request.preparation {
            cancel.cancel();
        }
    }
    /// Rebuilds the current turn from this branch's committed local events.
    /// An unfinished turn is marked failed; with nothing outstanding it ends now.
    /// A command without a result (its step running, or waiting) is settled
    /// `cancelled` once, with its start if it had one; it is not resumed.
    fn rebuild(&self, slot: &mut Option<Turn>, events: &[Arc<AgentEvent>]) -> Result<()> {
        let mut commands: Vec<u64> = Vec::new();
        let mut starts: Vec<(u64, ContextCompactionStartData)> = Vec::new();
        for event in events {
            match &event.kind {
                EventKind::ContextCompact(_) => commands.push(event.sequence),
                EventKind::ContextCompactionStart(data) if data.command.is_some() => {
                    starts.push((event.sequence, data.clone()))
                }
                EventKind::ContextCompaction(data) => {
                    commands.retain(|command| Some(*command) != data.command);
                    starts.retain(|(sequence, _)| Some(*sequence) != data.start);
                }
                EventKind::InputApplied(data) => {
                    self.pending.lock().unwrap().push(Applied::new(event, data))
                }
                EventKind::InputConsumed(data) => self
                    .pending
                    .lock()
                    .unwrap()
                    .retain(|input| input.id != data.input_id),
                EventKind::StopInterrupt(data) => {
                    self.interrupted_at.store(event.sequence, Ordering::Release);
                    if let Some(turn) = slot.as_mut() {
                        turn.interrupted = Some(data.reason.clone());
                    }
                }
                EventKind::TurnStart(data) => {
                    *slot = Some(Turn {
                        id: data.turn_id.clone(),
                        open: true,
                        request: None,
                        ending: false,
                        interrupted: None,
                        failed: None,
                        consecutive_max_tokens_retries: 0,
                        total_max_tokens_retries: 0,
                        consecutive_malformed_tool_retries: 0,
                        total_malformed_tool_retries: 0,
                        consecutive_empty_reply_retries: 0,
                        total_empty_reply_retries: 0,
                        consecutive_transient_retries: 0,
                        total_transient_retries: 0,
                        max_tokens_override: None,
                        reasoning_step_downs: 0,
                        retry_nudge: None,
                        retry_delay: None,
                    });
                }
                EventKind::TurnEnd(_) => *slot = None,
                _ => {
                    let Some(turn) = slot.as_mut() else { continue };
                    match &event.kind {
                        EventKind::ModelStart(data) => {
                            turn.request = Some(Request {
                                id: data.request_id.clone(),
                                stage: Stage::Model,
                                calls: Vec::new(),
                                call_event_id: None,
                                source: None,
                                preparation: None,
                                started: Vec::new(),
                                has_text: false,
                                has_visible_text: false,
                                has_thinking: false,
                                replaced: false,
                            });
                        }
                        EventKind::ContextPrepare(data) => {
                            if let Some(request) = turn.request.as_mut() {
                                request.source = Some(data.clone());
                            }
                        }
                        EventKind::Thinking(_) => {
                            if let Some(request) = turn.request.as_mut() {
                                request.has_thinking = true;
                            }
                        }
                        EventKind::Text(data) => {
                            if let Some(request) = turn.request.as_mut() {
                                request.has_text = true;
                                if !data.delta.trim().is_empty() {
                                    request.has_visible_text = true;
                                }
                            }
                        }
                        EventKind::ToolUseStart(data) => {
                            if let Some(request) = turn.request.as_mut() {
                                request.started.push(data.call_id.clone());
                            }
                        }
                        EventKind::ToolUse(data) => {
                            if let Some(request) = turn.request.as_mut() {
                                request.calls.push(data.call.clone());
                            }
                        }
                        EventKind::ModelOutputEnd(data) => match data.outcome {
                            ModelOutputOutcome::Completed { .. } => {
                                if let Some(request) = turn.request.as_mut() {
                                    request.stage = Stage::Tools;
                                }
                            }
                            _ => turn.request = None,
                        },
                        EventKind::ToolCall(_) => {
                            if let Some(request) = turn.request.as_mut() {
                                request.call_event_id = Some(event.id.clone());
                            }
                        }
                        // Results without a dispatch close calls; they settle
                        // no batch (ADR agent-029).
                        EventKind::ToolResult(data) if data.call_event_id.is_some() => {
                            turn.request = None
                        }
                        _ => {}
                    }
                }
            }
        }
        for (start, data) in starts {
            let command = data.command.expect("a manual start");
            commands.retain(|unsettled| *unsettled != command);
            self.timeline.append(
                EventKind::ContextCompaction(ContextCompactionData {
                    turn_id: data.turn_id,
                    request_id: None,
                    command: Some(command),
                    start: Some(start),
                    through: data.through,
                    outcome: ContextCompactionResult::Cancelled {
                        reason: CAPABILITY_RELOADING.into(),
                    },
                })
                .into(),
            )?;
        }
        for command in commands {
            self.timeline.append(
                EventKind::ContextCompaction(ContextCompactionData {
                    turn_id: None,
                    request_id: None,
                    command: Some(command),
                    start: None,
                    through: command,
                    outcome: ContextCompactionResult::Cancelled {
                        reason: CAPABILITY_RELOADING.into(),
                    },
                })
                .into(),
            )?;
        }
        self.publish(slot);
        let Some(turn) = slot.as_mut() else {
            return self.try_start(slot);
        };
        turn.failed = Some(CAPABILITY_RELOADING.into());
        if let Some(request) = turn
            .request
            .as_ref()
            .filter(|request| request.stage == Stage::Model && request.source.is_none())
        {
            self.timeline.append(
                EventKind::ModelOutputEnd(ModelOutputEndData {
                    turn_id: turn.id.clone(),
                    request_id: request.id.clone(),
                    outcome: ModelOutputOutcome::Failed {
                        error: CAPABILITY_RELOADING.into(),
                        budget: None,
                        presentation: None,
                    },
                })
                .into(),
            )?;
            return Ok(());
        }
        let outstanding = turn.request.as_ref().is_some_and(|request| {
            request.stage == Stage::Model
                || (request.stage == Stage::Tools && request.call_event_id.is_some())
        });
        if !outstanding {
            self.end(
                turn,
                TurnOutcome::Failed {
                    error: CAPABILITY_RELOADING.into(),
                },
            )?;
        }
        Ok(())
    }
    fn start_preparation(
        self: &Arc<Self>,
        through: u64,
        turn_id: String,
        request_id: String,
        recovery: Option<ContextPrepareData>,
        max_tokens_override: Option<f64>,
        reasoning_step_downs: u8,
        retry_nudge: Option<String>,
        retry_delay: Option<(Duration, ModelRetry)>,
    ) -> CancellationToken {
        let cancel = self.lifecycle.child_token();
        let result_cancel = cancel.clone();
        let owner = self.clone();
        self.tasks.spawn(async move {
            let work = AssertUnwindSafe(async {
                if let Some((delay, notice)) = retry_delay {
                    struct ClearRetry(Option<Arc<StateCell<ModelProgress>>>);
                    impl Drop for ClearRetry {
                        fn drop(&mut self) {
                            if let Some(progress) = &self.0 {
                                progress.update(|state| state.retry = None);
                            }
                        }
                    }
                    let progress = owner
                        .ctx
                        .get_at(&owner.model_progress)
                        .or_else(|| owner.ctx.get::<StateCell<ModelProgress>>());
                    if let Some(progress) = &progress {
                        progress.update(|state| state.retry = Some(notice));
                    }
                    let _clear = ClearRetry(progress);
                    tokio::select! {
                        biased;
                        _ = cancel.cancelled() => {
                            return Err(AgentError::Cancelled("Operation cancelled".into()));
                        }
                        _ = tokio::time::sleep(delay) => {}
                    }
                }
                if let Some(mut source) = recovery {
                    owner
                        .binding
                        .transfer(&source.request_id, &request_id)
                        .map_err(AgentError::InvalidInput)?;
                    source.turn_id = turn_id.clone();
                    source.request_id = request_id.clone();
                    return Ok((source, None));
                }
                let adopted_seq = owner.binding.wait_initial_providers(&cancel).await?;
                let streamed = owner
                    .history
                    .rendered_stream(&owner.timeline, through, 256)
                    .await?;
                let prefix = crate::context_policy::PolicyContext::from_stream(&streamed);
                let mut configuration = streamed.configuration.clone();
                let prompt = streamed.prompt.clone();
                let mut bind_through = through;
                if let Some(sequence) = adopted_seq.filter(|sequence| *sequence > through) {
                    let page = owner
                        .timeline
                        .query(crate::history::newest_chain(
                            Some("context/configured"),
                            Some(sequence),
                            None,
                            1,
                        ))
                        .await?;
                    if let Some(data) = page.events.iter().find_map(|event| match &event.kind {
                        EventKind::ContextConfigured(data) => Some(data.clone()),
                        _ => None,
                    }) {
                        configuration = Some(data);
                        bind_through = through.max(sequence);
                    }
                }
                let history = prefix.messages(&streamed.history);
                let settings = match &configuration {
                    Some(data) => {
                        let key = ModelPartsKey::Configured(data.revision.clone());
                        let cached = {
                            let cache = owner.model_parts.lock().unwrap();
                            (cache.key.as_ref() == Some(&key))
                                .then(|| (cache.tools.clone(), cache.system.clone()))
                        };
                        let tools = match &data.settings.tools {
                            Some(declared) => {
                                owner
                                    .binding
                                    .bind(
                                        &request_id,
                                        bind_through,
                                        declared,
                                        &data.settings.tool_sources,
                                    )
                                    .map_err(AgentError::InvalidInput)?;
                                match cached.as_ref().and_then(|(tools, _)| tools.clone()) {
                                    Some(tools) => Some(tools),
                                    None => Some(Arc::new(declared.clone())),
                                }
                            }
                            None => {
                                let declared = owner
                                    .binding
                                    .bind_current(&request_id, None)
                                    .map_err(AgentError::InvalidInput)?;
                                match cached.as_ref().and_then(|(tools, _)| tools.clone()) {
                                    Some(tools) if tools.as_slice() == declared.as_slice() => {
                                        Some(tools)
                                    }
                                    _ => Some(Arc::new(declared)),
                                }
                            }
                        };
                        let system = data.system.as_ref().map(|system| {
                            cached
                                .as_ref()
                                .and_then(|(_, cached)| cached.clone())
                                .unwrap_or_else(|| Arc::new(system.clone()))
                        });
                        {
                            let mut cache = owner.model_parts.lock().unwrap();
                            cache.key = Some(key);
                            cache.tools = tools.clone();
                            cache.system = system.clone();
                        }
                        crate::host::ModelSettings {
                            provider_id: data.settings.provider_id.clone(),
                            model_id: data.settings.model_id.clone(),
                            capability_snapshot: data.settings.capability_snapshot.clone(),
                            tools,
                            system,
                            config: data.settings.config.clone(),
                            metadata: data.settings.metadata.clone(),
                        }
                    }
                    None => {
                        let mut settings = owner
                            .binding
                            .prepare(&request_id, |tools| {
                                owner
                                    .prepare
                                    .0
                                    .prepare(&turn_id, &request_id, &history, tools)
                                    .map_err(|error| AgentError::fault("Loop", error.to_string()))
                            })?;
                        let system = owner.guide.compose_system(
                            &owner.branch,
                            settings.system.as_deref().cloned(),
                        );
                        settings.system = Some(Arc::new(system));
                        let key = ModelPartsKey::Prepared;
                        let mut cache = owner.model_parts.lock().unwrap();
                        let hit = cache.key.as_ref() == Some(&key);
                        let tools = settings.tools.take().map(|tools| {
                            match hit.then(|| cache.tools.clone()).flatten() {
                                Some(cached) if cached == tools => cached,
                                _ => tools,
                            }
                        });
                        let system = settings.system.take().map(|system| {
                            match hit.then(|| cache.system.clone()).flatten() {
                                Some(cached) if cached == system => cached,
                                _ => system,
                            }
                        });
                        settings.tools = tools.clone();
                        settings.system = system.clone();
                        cache.key = Some(key);
                        cache.tools = tools;
                        cache.system = system;
                        settings
                    }
                };
                let mut model_request = settings.request(history);
                if let Some(next_max) = max_tokens_override {
                    model_request.config.get_or_insert_default().max_tokens = Some(next_max);
                    model_request
                        .metadata
                        .get_or_insert_default()
                        .extensions
                        .insert(MAX_TOKENS_ESCALATED_METADATA.into(), serde_json::json!(true));
                }
                for _ in 0..reasoning_step_downs {
                    if !step_down_request_reasoning(&mut model_request) {
                        break;
                    }
                }
                if let Some(nudge) = retry_nudge {
                    let prefix_len = model_request.messages.len();
                    model_request
                        .metadata
                        .get_or_insert_default()
                        .extensions
                        .insert("cachePrefixMessages".into(), serde_json::json!(prefix_len));
                    model_request.messages.push(Arc::new(Message::text(
                        Role::User,
                        format!("<lacus-retry>{nudge}</lacus-retry>"),
                    )));
                }
                let source = ContextPrepareData {
                    turn_id: turn_id.clone(),
                    request_id: request_id.clone(),
                    through,
                    request: Arc::new(model_request),
                    configuration: configuration.map(|data| PromptReference {
                        timeline: data.timeline,
                        revision: data.revision,
                    }),
                    prompt,
                    recovery: None,
                };
                Ok((source, Some(streamed)))
            }).catch_unwind();
            let result = tokio::select! {
                biased;
                _ = cancel.cancelled() => Ok(Err(AgentError::Cancelled("Context read cancelled".into()))),
                result = work => result,
            };
            let result: Result<(
                ContextPrepareData,
                Option<crate::history::StreamedContext>,
            )> = match result {
                Ok(result) => result,
                Err(panic) => {
                    owner.dispatcher.fail(AgentError::fault(
                        "Loop",
                        lacus_agent_runtime::panic_message(panic),
                    ));
                    return;
                }
            };
            let submitted = (|| {
                let mut slot = owner.turn.lock().unwrap();
                let Some(turn) = slot
                    .as_mut()
                    .filter(|turn| turn.id == turn_id && !turn.ending)
                else {
                    return Ok(());
                };
                let Some(request) = turn
                    .request
                    .as_mut()
                    .filter(|request| request.id == request_id)
                else {
                    return Ok(());
                };
                let reason = turn
                    .interrupted
                    .clone()
                    .or_else(|| {
                        owner
                            .lifecycle
                            .is_cancelled()
                            .then(|| CAPABILITY_RELOADING.to_owned())
                    })
                    .or_else(|| request.replaced.then(|| REPLACED_BY_STEER.to_owned()));
                request.preparation = None;
                let (kind, streamed) = match reason {
                    Some(reason) => (
                        EventKind::ModelOutputEnd(ModelOutputEndData {
                            turn_id,
                            request_id,
                            outcome: ModelOutputOutcome::Cancelled { reason },
                        }),
                        None,
                    ),
                    None => match result {
                        Ok((source, streamed)) => {
                            request.source = Some(source.clone());
                            (EventKind::ContextPrepare(source), streamed)
                        }
                        Err(error) => (
                            EventKind::ModelOutputEnd(ModelOutputEndData {
                                turn_id,
                                request_id,
                                outcome: ModelOutputOutcome::Failed {
                                    error: error.to_string(),
                                    budget: None,
                                    presentation: None,
                                },
                            }),
                            None,
                        ),
                    },
                };
                if let Some(streamed) = streamed {
                    owner.history.store_stream(&owner.session, &owner.branch, through, streamed);
                }
                if let Err(error) = owner.timeline.append(kind.into()) {
                    owner.history.take_stream(&owner.session, &owner.branch, through);
                    return Err(error);
                }
                Ok(())
            })();
            if let Err(error) = submitted {
                owner.dispatcher.fail(error);
            }
        });
        result_cancel
    }
    fn on_event(self: &Arc<Self>, event: Arc<AgentEvent>) -> Result<()> {
        let mut slot = self.turn.lock().unwrap();
        match &event.kind {
            EventKind::InputApplied(data) => {
                let input = Applied::new(&event, data);
                let drives = input.mode != InputMode::Append;
                self.pending.lock().unwrap().push(input);
                match slot.as_mut() {
                    None => return self.try_start(&mut slot),
                    Some(turn) if drives => self.steer(turn),
                    Some(_) => {}
                }
                return Ok(());
            }
            EventKind::InputConsumed(data) => {
                self.pending
                    .lock()
                    .unwrap()
                    .retain(|input| input.id != data.input_id);
                self.claimed.lock().unwrap().remove(&data.input_id);
                return Ok(());
            }
            EventKind::StopInterrupt(data) => {
                self.interrupted_at.store(event.sequence, Ordering::Release);
                {
                    let mut compaction = self.compaction.lock().unwrap();
                    match compaction.command.as_ref() {
                        Some(Command {
                            running: Some(cancel),
                            ..
                        }) => {
                            cancel.cancel();
                            compaction.stop_reason = Some(data.reason.clone());
                        }
                        Some(Command {
                            sequence,
                            consumed: true,
                            ..
                        }) => {
                            self.timeline.append(
                                EventKind::ContextCompaction(ContextCompactionData {
                                    turn_id: slot.as_ref().map(|turn| turn.id.clone()),
                                    request_id: None,
                                    command: Some(*sequence),
                                    start: None,
                                    through: event.sequence,
                                    outcome: ContextCompactionResult::Cancelled {
                                        reason: data.reason.clone(),
                                    },
                                })
                                .into(),
                            )?;
                            compaction.command = None;
                        }
                        _ => {}
                    }
                }
                if let Some(turn) = slot.as_mut() {
                    turn.interrupted = Some(data.reason.clone());
                    if let Some(cancel) = turn
                        .request
                        .as_ref()
                        .and_then(|request| request.preparation.as_ref())
                    {
                        cancel.cancel();
                    }
                }
                self.publish(&slot);
                return Ok(());
            }
            EventKind::TurnStart(data) => {
                let turn = slot
                    .as_mut()
                    .filter(|turn| {
                        turn.id == data.turn_id && turn.request.is_none() && !turn.ending
                    })
                    .ok_or_else(|| AgentError::fault("Loop", "invalid turn/start"))?;
                turn.open = true;
                let result = self.next_model(turn, None, event.sequence);
                self.publish(&slot);
                return result;
            }
            EventKind::TurnEnd(data) => {
                if !slot
                    .as_ref()
                    .is_some_and(|turn| turn.id == data.turn_id && turn.ending)
                {
                    return Err(AgentError::fault("Loop", "unexpected turn/end"));
                }
                *slot = None;
                self.binding.retain_only(None);
                let mut compaction = self.compaction.lock().unwrap();
                if compaction.waiting() {
                    self.start_step(&mut compaction, None, event.sequence);
                    self.publish_with(&slot, &compaction);
                    return Ok(());
                }
                self.publish_with(&slot, &compaction);
                drop(compaction);
                return self.try_start(&mut slot);
            }
            EventKind::ContextCompact(_) => {
                let mut compaction = self.compaction.lock().unwrap();
                match compaction.command.as_mut() {
                    Some(command) if command.sequence == event.sequence => command.consumed = true,
                    Some(_) => {
                        self.timeline.append(
                            EventKind::ContextCompaction(ContextCompactionData {
                                turn_id: slot.as_ref().map(|turn| turn.id.clone()),
                                request_id: None,
                                command: Some(event.sequence),
                                start: None,
                                through: event.sequence,
                                outcome: ContextCompactionResult::Skipped {
                                    reason: ALREADY_IN_PROGRESS.into(),
                                    diagnostics: Box::new(CompactionDiagnosticsRecord {
                                        reason: CompactionReason::Manual,
                                        trigger: CompactionTrigger::Manual,
                                        retain_from: None,
                                        retain_limit: None,
                                        estimated_input_tokens: 0.,
                                        estimated_output_tokens: None,
                                        entries_replaced: 0,
                                        model_call_count: 0,
                                        duration_ms: 0,
                                        model_usage: None,
                                        insufficient_space: None,
                                        strategy: CompactionStrategyRecord {
                                            kind: self.policy.as_ref().map_or_else(
                                                || "none".to_owned(),
                                                |policy| policy.strategy.name().to_owned(),
                                            ),
                                            details: JsonObject::new(),
                                        },
                                    }),
                                },
                            })
                            .into(),
                        )?;
                        return Ok(());
                    }
                    None => {
                        compaction.command = Some(Command {
                            sequence: event.sequence,
                            consumed: true,
                            running: None,
                            instructions: None,
                        })
                    }
                }
                if slot
                    .as_ref()
                    .is_none_or(|turn| turn.request.is_none() && !turn.ending)
                {
                    let turn_id = slot.as_ref().map(|turn| turn.id.clone());
                    self.start_step(&mut compaction, turn_id, event.sequence);
                    self.publish_with(&slot, &compaction);
                }
                return Ok(());
            }
            EventKind::ContextCompaction(data) => {
                let mut compaction = self.compaction.lock().unwrap();
                let Some(command) = compaction
                    .command
                    .take_if(|command| Some(command.sequence) == data.command)
                else {
                    return Ok(());
                };
                compaction.stop_reason = None;
                self.publish_with(&slot, &compaction);
                drop(compaction);
                if command.running.is_none() {
                    return Ok(());
                }
                return match slot.as_mut() {
                    Some(turn) if turn.open && !turn.ending => {
                        self.next_model(turn, None, event.sequence)
                    }
                    Some(_) => Ok(()),
                    None => self.try_start(&mut slot),
                };
            }
            // Results closing calls that were never dispatched settle no batch
            // (ADR agent-029); Loop writes some of them with its turn end.
            EventKind::ToolResult(data) if data.call_event_id.is_none() => return Ok(()),
            _ => {}
        }
        let turn = slot
            .as_mut()
            .ok_or_else(|| AgentError::fault("Loop", "step outside a turn"))?;
        let request = turn
            .request
            .as_mut()
            .ok_or_else(|| AgentError::fault("Loop", "step outside a request"))?;
        let (turn_id, request_id) = match &event.kind {
            EventKind::ModelStart(d) => (&d.turn_id, &d.request_id),
            EventKind::Thinking(d) => (&d.turn_id, &d.request_id),
            EventKind::Text(d) => (&d.turn_id, &d.request_id),
            EventKind::ToolUseStart(d) => (&d.turn_id, &d.request_id),
            EventKind::ToolUse(d) => (&d.turn_id, &d.request_id),
            EventKind::ModelOutputEnd(d) => (&d.turn_id, &d.request_id),
            EventKind::ToolStart(d) => (&d.turn_id, &d.request_id),
            EventKind::ToolCompleted(d) => (&d.turn_id, &d.request_id),
            EventKind::ToolResult(d) => (&d.turn_id, &d.request_id),
            _ => return Ok(()),
        };
        if turn.ending || turn.id != *turn_id || request.id != *request_id {
            return Err(AgentError::fault(
                "Loop",
                "event does not belong to the active request",
            ));
        }
        match &event.kind {
            EventKind::ModelStart(_) => {
                if request.stage != Stage::Preparing {
                    return Err(AgentError::fault("Loop", "duplicate model-start"));
                }
                request.stage = Stage::Model;
                let reason = turn
                    .interrupted
                    .clone()
                    .or_else(|| request.replaced.then(|| REPLACED_BY_STEER.to_owned()));
                if let Some(reason) = reason {
                    turn.max_tokens_override = None;
                    turn.reasoning_step_downs = 0;
                    turn.retry_nudge = None;
                    turn.retry_delay = None;
                    self.timeline.append(
                        EventKind::ModelOutputEnd(ModelOutputEndData {
                            turn_id: turn.id.clone(),
                            request_id: request.id.clone(),
                            outcome: ModelOutputOutcome::Cancelled { reason },
                        })
                        .into(),
                    )?;
                    return Ok(());
                }
                request.preparation = Some(self.start_preparation(
                    event.sequence,
                    turn.id.clone(),
                    request.id.clone(),
                    request.source.clone(),
                    turn.max_tokens_override.take(),
                    turn.reasoning_step_downs,
                    turn.retry_nudge.take(),
                    turn.retry_delay.take(),
                ));
            }
            EventKind::Thinking(_) if request.stage == Stage::Model => {
                request.has_thinking = true;
            }
            EventKind::Text(data) if request.stage == Stage::Model => {
                request.has_text = true;
                if !data.delta.trim().is_empty() {
                    request.has_visible_text = true;
                }
            }
            EventKind::ToolUseStart(data) if request.stage == Stage::Model => {
                request.started.push(data.call_id.clone())
            }
            EventKind::ToolUse(data) if request.stage == Stage::Model => {
                request.calls.push(data.call.clone())
            }
            EventKind::ModelOutputEnd(data) if request.stage == Stage::Model => {
                match &data.outcome {
                    ModelOutputOutcome::Failed {
                        error,
                        budget,
                        presentation,
                    } => {
                        let mut recovered = false;
                        if self.policy.is_some()
                            && budget.is_some()
                            && request
                                .source
                                .as_ref()
                                .is_some_and(|s| s.recovery.is_none())
                        {
                            let mut source = request.source.clone().expect("checked source");
                            source.recovery = budget.clone();
                            self.next_model(turn, Some(source), event.sequence)?;
                            recovered = true;
                        } else if self.policy.is_some()
                            && turn.interrupted.is_none()
                            && turn.failed.is_none()
                            && request
                                .source
                                .as_ref()
                                .is_some_and(|s| s.recovery.is_none())
                            && is_context_limit_error(error)
                        {
                            // Automatically compact and retry when an upstream router reports
                            // context-length overflow without structured budget facts.
                            let mut source = request.source.clone().expect("checked source");
                            let snapshot = source.request.capability_snapshot.as_ref();
                            let context_window = snapshot
                                .map(|s| s.capabilities.context_window as f64)
                                .filter(|v| *v > 0.0)
                                .unwrap_or(200_000.0);
                            let requested_max = source
                                .request
                                .config
                                .as_ref()
                                .and_then(|c| c.max_tokens)
                                .filter(|v| *v > 0.0)
                                .or_else(|| {
                                    snapshot.map(|s| s.capabilities.max_output_tokens as f64)
                                })
                                .unwrap_or(8_192.0);
                            source.recovery = Some(ProviderOutputBudgetFacts {
                                input_tokens: context_window,
                                context_window,
                                requested_max_tokens: requested_max,
                                allowed_max_tokens: 0.0,
                                ratio: 1.0,
                            });
                            self.next_model(turn, Some(source), event.sequence)?;
                            recovered = true;
                        } else if self.policy.is_some()
                            && turn.consecutive_max_tokens_retries < MAX_TOKENS_ESCALATION_RETRIES
                            && turn.total_max_tokens_retries < MAX_TURN_TOKENS_ESCALATION_RETRIES
                            && presentation
                                .as_ref()
                                .is_some_and(|info| info.reason == "max_tokens")
                            && let Some(mut source) = request.source.clone()
                        {
                            let next_max = escalated_max_tokens(
                                &source.request,
                                turn.consecutive_max_tokens_retries,
                            );
                            if request.calls.is_empty()
                                && request.started.is_empty()
                                && !request.has_text
                                && source.recovery.is_some()
                            {
                                // The previous request already ran compaction recovery;
                                // never reuse its stale `source` (which still carries
                                // `recovery: Some(...)` and pre-compaction `through`).
                                // Rebuild cleanly from `event.sequence` only when we can
                                // actually escalate `max_tokens` or step down reasoning.
                                let can_step_down = next_max.is_none()
                                    && step_down_request_reasoning(
                                        &mut (*source.request).clone(),
                                    );
                                if next_max.is_some() || can_step_down {
                                    turn.max_tokens_override = next_max.or_else(|| {
                                        source
                                            .request
                                            .config
                                            .as_ref()
                                            .and_then(|config| config.max_tokens)
                                    });
                                    if can_step_down {
                                        turn.reasoning_step_downs =
                                            turn.reasoning_step_downs.saturating_add(1).min(2);
                                    }
                                    turn.consecutive_max_tokens_retries += 1;
                                    turn.total_max_tokens_retries += 1;
                                    self.binding.release(&request.id);
                                    self.next_model(turn, None, event.sequence)?;
                                    recovered = true;
                                }
                            } else if request.calls.is_empty()
                                && request.started.is_empty()
                                && !request.has_text
                            {
                                if let Some(next_max) = next_max {
                                    let req = Arc::make_mut(&mut source.request);
                                    req.config.get_or_insert_default().max_tokens = Some(next_max);
                                    req.metadata
                                        .get_or_insert_default()
                                        .extensions
                                        .insert(
                                            MAX_TOKENS_ESCALATED_METADATA.into(),
                                            serde_json::json!(true),
                                        );
                                    turn.consecutive_max_tokens_retries += 1;
                                    turn.total_max_tokens_retries += 1;
                                    self.next_model(turn, Some(source), event.sequence)?;
                                    recovered = true;
                                } else if step_down_request_reasoning(Arc::make_mut(
                                    &mut source.request,
                                )) {
                                    // 1M models whose max_tokens is already at ceiling can still
                                    // exhaust output budget in reasoning at max effort; stepping
                                    // effort down one level leaves room for visible output/tools.
                                    let req = Arc::make_mut(&mut source.request);
                                    req.metadata
                                        .get_or_insert_default()
                                        .extensions
                                        .insert(
                                            MAX_TOKENS_ESCALATED_METADATA.into(),
                                            serde_json::json!(true),
                                        );
                                    turn.consecutive_max_tokens_retries += 1;
                                    turn.total_max_tokens_retries += 1;
                                    self.next_model(turn, Some(source), event.sequence)?;
                                    recovered = true;
                                }
                            } else if source.request.capability_snapshot.is_some() {
                                // Partial text or truncated tool calls have already been closed
                                // cleanly on the timeline; continue from the updated history with
                                // an escalated output limit (or stepped-down reasoning if already
                                // at max ceiling) and a concise continuation nudge.
                                turn.max_tokens_override = next_max.or_else(|| {
                                    source
                                        .request
                                        .config
                                        .as_ref()
                                        .and_then(|config| config.max_tokens)
                                });
                                if next_max.is_none() {
                                    turn.reasoning_step_downs =
                                        turn.reasoning_step_downs.saturating_add(1).min(2);
                                }
                                turn.retry_nudge = Some(
                                    "Your previous response hit the output token limit before finishing. Continue directly from where you left off with concise output or smaller atomic tool calls.".into(),
                                );
                                turn.consecutive_max_tokens_retries += 1;
                                turn.total_max_tokens_retries += 1;
                                self.binding.release(&request.id);
                                self.next_model(turn, None, event.sequence)?;
                                recovered = true;
                            }
                        } else if turn.interrupted.is_none()
                            && turn.failed.is_none()
                            && error == crate::output::EMPTY_REPLY
                            && request.calls.is_empty()
                            && request.started.is_empty()
                            && !request.has_visible_text
                            && turn.consecutive_empty_reply_retries < MAX_EMPTY_REPLY_RETRIES
                            && turn.total_empty_reply_retries < MAX_TURN_EMPTY_REPLY_RETRIES
                        {
                            // Self-heal thinking-only empty replies (common on high-effort
                            // thinking models). Keep reasoning intact on retry #1 for cache hit;
                            // step down reasoning on retry #2 so output tokens are not starved.
                            turn.consecutive_empty_reply_retries += 1;
                            turn.total_empty_reply_retries += 1;
                            if turn.consecutive_empty_reply_retries >= 2 {
                                turn.reasoning_step_downs =
                                    turn.reasoning_step_downs.saturating_add(1).min(2);
                            }
                            turn.retry_nudge = Some(
                                "Your previous attempt produced no visible text or tool calls. Emit the next concrete tool call or your concise final answer now.".into(),
                            );
                            self.binding.release(&request.id);
                            self.next_model(turn, None, event.sequence)?;
                            recovered = true;
                        } else if turn.interrupted.is_none()
                            && turn.failed.is_none()
                            && turn.consecutive_malformed_tool_retries < MAX_MALFORMED_TOOL_RETRIES
                            && turn.total_malformed_tool_retries < MAX_TURN_MALFORMED_TOOL_RETRIES
                            && is_recoverable_malformed_tool_error(error)
                        {
                            // Self-heal transient malformed/incomplete tool calls with the
                            // exact failure reason so the model fixes schema/tool name instead
                            // of blindly repeating the same mistake.
                            turn.consecutive_malformed_tool_retries += 1;
                            turn.total_malformed_tool_retries += 1;
                            let brief_err: String = error.chars().take(240).collect();
                            turn.retry_nudge = Some(format!(
                                "Your previous tool call could not be executed ({brief_err}). Retry using ONLY a declared tool name with valid JSON object arguments matching its schema."
                            ));
                            self.binding.release(&request.id);
                            self.next_model(turn, None, event.sequence)?;
                            recovered = true;
                        } else if turn.interrupted.is_none()
                            && turn.failed.is_none()
                            && (!request.started.is_empty()
                                || request.has_text
                                || request.has_thinking)
                            && turn.consecutive_transient_retries
                                < MAX_CONSECUTIVE_TRANSIENT_RETRIES
                            && turn.total_transient_retries < MAX_TURN_TRANSIENT_RETRIES
                            && is_recoverable_transient_error(error)
                        {
                            // Mid-stream continuation for transient stream/provider errors after
                            // output or thinking has already been committed (where `recovery::invoke`
                            // cannot transparently replay because `replay_safe` is false).
                            let attempt = turn.consecutive_transient_retries;
                            turn.consecutive_transient_retries += 1;
                            turn.total_transient_retries += 1;
                            let delay = transient_retry_delay(error, attempt);
                            let notice = mid_stream_retry_notice(
                                error,
                                turn.consecutive_transient_retries + 1,
                                MAX_CONSECUTIVE_TRANSIENT_RETRIES + 1,
                                delay,
                            );
                            turn.retry_delay = Some((delay, notice));
                            turn.retry_nudge = Some(
                                "Your previous response stream was interrupted mid-output by a transient network/provider error. Any partial or unexecuted tool calls were closed cleanly. Continue directly from where you left off without repeating already completed steps.".into(),
                            );
                            self.binding.release(&request.id);
                            self.next_model(turn, None, event.sequence)?;
                            recovered = true;
                        }
                        if !recovered {
                            self.end(
                                turn,
                                TurnOutcome::Failed {
                                    error: error.clone(),
                                },
                            )?;
                        }
                    }
                    ModelOutputOutcome::Cancelled { reason } => {
                        if reason != CAPABILITY_RELOADING
                            && turn.interrupted.is_none()
                            && self.driven()
                        {
                            self.binding.release(&request.id);
                            self.next_model(turn, None, event.sequence)?;
                        } else {
                            if reason == CAPABILITY_RELOADING {
                                turn.failed = Some(CAPABILITY_RELOADING.into());
                            }
                            let reason = turn.interrupted.clone().unwrap_or(reason.clone());
                            self.end(turn, TurnOutcome::Cancelled { reason })?
                        }
                    }
                    ModelOutputOutcome::Completed { finish_reason } => {
                        turn.consecutive_transient_retries = 0;
                        turn.consecutive_max_tokens_retries = 0;
                        turn.consecutive_malformed_tool_retries = 0;
                        turn.consecutive_empty_reply_retries = 0;
                        turn.reasoning_step_downs = 0;
                        request.stage = Stage::Tools;
                        if let Some(error) = turn.failed.clone() {
                            self.end(turn, TurnOutcome::Failed { error })?;
                        } else if let Some(reason) = turn.interrupted.clone() {
                            self.end(turn, TurnOutcome::Cancelled { reason })?;
                        } else if !request.calls.is_empty() {
                            let event = self.timeline.append(
                                EventKind::ToolCall(ToolCallData {
                                    turn_id: turn.id.clone(),
                                    request_id: request.id.clone(),
                                    calls: request.calls.clone(),
                                })
                                .into(),
                            )?;
                            request.call_event_id = Some(event.id.clone());
                        } else if self.driven() {
                            self.binding.release(&request.id);
                            self.next_model(turn, None, event.sequence)?;
                        } else {
                            let reason = match finish_reason {
                                FinishReason::EndTurn => "end_turn",
                                FinishReason::ToolUse => "tool_use",
                                FinishReason::StopSequence => "stop_sequence",
                            };
                            self.end(
                                turn,
                                TurnOutcome::Completed {
                                    reason: reason.into(),
                                },
                            )?;
                        }
                    }
                }
            }
            EventKind::ToolStart(data)
                if request.stage == Stage::Tools
                    && request.call_event_id.as_ref() == Some(&data.call_event_id) => {}
            EventKind::ToolCompleted(data)
                if request.stage == Stage::Tools
                    && request.call_event_id.as_ref() == Some(&data.call_event_id) => {}
            EventKind::ToolResult(data)
                if request.stage == Stage::Tools
                    && data.call_event_id.is_some()
                    && request.call_event_id == data.call_event_id =>
            {
                turn.consecutive_transient_retries = 0;
                turn.consecutive_max_tokens_retries = 0;
                turn.consecutive_malformed_tool_retries = 0;
                turn.consecutive_empty_reply_retries = 0;
                turn.reasoning_step_downs = 0;
                if data
                    .results
                    .iter()
                    .any(|item| crate::tool_executor::is_reload_settled(&item.result))
                {
                    turn.failed = Some(CAPABILITY_RELOADING.into());
                }
                self.binding.release(&request.id);
                self.next_model(turn, None, event.sequence)?;
            }
            _ => {
                return Err(AgentError::fault(
                    "Loop",
                    format!("unexpected {} in request stage", event.kind.key()),
                ));
            }
        }
        Ok(())
    }
}
const LOOP_GUARD_WINDOW: usize = 20;
const LOOP_GUARD_HINT_FAILURES: usize = 2;
const LOOP_GUARD_TARGET_HINT_FAILURES: usize = 3;
const LOOP_GUARD_PRECONDITION_HINT_FAILURES: usize = 2;
const LOOP_GUARD_PRECONDITION_STOP_FAILURES: usize = 4;
const LOOP_GUARD_STOP_FAILURES: usize = 4;
const LOOP_GUARD_HARD_STOP_FAILURES: usize = 6;
const LOOP_GUARD_CROSS_TOOL_FAILURES: usize = 3;
const LOOP_GUARD_REPEATS: usize = 3;
const LOOP_GUARD_OSCILLATION_REPEATS: usize = 4;
const LOOP_ERROR_HEAD_CHARS: usize = 160;
const LOOP_TARGET_KEY_CHARS: usize = 120;

/// The recent tool calls of one branch's running loop, used to detect retry
/// spirals, cross-tool edit↔exec stagnation, and pre-execution hard circuit-breaks.
#[derive(Clone, Default)]
pub(crate) struct LoopGuard {
    recent: VecDeque<LoopRecord>,
}

#[derive(Clone)]
struct LoopRecord {
    tool: String,
    args: String,
    target_keys: Vec<String>,
    is_error: bool,
    error_head: String,
    output: String,
    zero_progress: Option<&'static str>,
}

fn is_shell_tool(name: &str) -> bool {
    matches!(name, "exec" | "execute")
}

fn is_file_precondition_error(error_head: &str) -> bool {
    matches!(
        error_head,
        "code:text_binding_required" | "code:file_modified_since_read"
    )
}

fn is_synthetic_loop_skip(body_text: &str) -> bool {
    body_text.starts_with("[LOOP_GUARD] Circuit-breaker blocked ")
        || body_text.starts_with("Skipped: an earlier edit/write to ")
}

fn shares_target(a: &[String], b: &[String]) -> bool {
    a.iter().any(|k| b.contains(k))
}

fn loop_progress_resets(
    tool_name: &str,
    args_hash: &str,
    target_keys: &[String],
    record: &LoopRecord,
) -> bool {
    if record.is_error {
        return false;
    }
    let same_family =
        record.tool == tool_name || (is_shell_tool(tool_name) && is_shell_tool(&record.tool));
    if same_family
        && (record.args == args_hash || shares_target(&record.target_keys, target_keys))
    {
        return true;
    }
    if matches!(tool_name, "edit" | "write")
        && record.tool == "read"
        && shares_target(&record.target_keys, target_keys)
    {
        return true;
    }
    if is_shell_tool(tool_name) && matches!(record.tool.as_str(), "edit" | "write") {
        return true;
    }
    false
}

impl LoopGuard {
    pub(crate) fn clear(&mut self) {
        self.recent.clear();
    }

    /// Pre-execution hard circuit-breaker: blocks both identical failing calls
    /// and repeated same-target/same-error-code failures (e.g. `edit` hitting
    /// `oldtext_not_found` 6+ times on the same file), resetting as soon as an
    /// intervening progress action (same call succeeding, reading the target
    /// before editing, or editing code before re-running `exec`/`execute`) occurred.
    pub(crate) fn precheck(&self, call: &ToolCall) -> Option<String> {
        let args = hash_text(&canonical_args(&call.input));
        let target_keys = extract_target_keys(&call.input);
        let mut last_exact_err: Option<&str> = None;
        let mut exact_failures = 0usize;
        let mut last_target_err: Option<&str> = None;
        let mut target_failures = 0usize;
        for record in self.recent.iter().rev() {
            if loop_progress_resets(&call.name, &args, &target_keys, record) {
                break;
            }
            let same_family = record.tool == call.name
                || (is_shell_tool(&call.name) && is_shell_tool(&record.tool));
            if record.is_error && same_family {
                if record.args == args {
                    match last_exact_err {
                        None => {
                            last_exact_err = Some(record.error_head.as_str());
                            exact_failures = 1;
                        }
                        Some(head) if head == record.error_head => exact_failures += 1,
                        _ => {}
                    }
                }
                if !target_keys.is_empty()
                    && shares_target(&record.target_keys, &target_keys)
                    && !record.error_head.is_empty()
                {
                    match last_target_err {
                        None => {
                            last_target_err = Some(record.error_head.as_str());
                            target_failures = 1;
                        }
                        Some(head) if head == record.error_head => target_failures += 1,
                        _ => {}
                    }
                }
            }
        }
        if exact_failures >= LOOP_GUARD_HARD_STOP_FAILURES {
            return Some(format!(
                "[LOOP_GUARD] Circuit-breaker blocked `{}` before execution: these exact arguments have already failed {exact_failures} times with the same error. Stop retrying this call, inspect the underlying root cause, and try a fundamentally different approach (or report the blocker).",
                call.name
            ));
        }
        if target_failures >= LOOP_GUARD_HARD_STOP_FAILURES
            && let Some(head) = last_target_err
        {
            let target_label = target_keys.first().map(String::as_str).unwrap_or("");
            return Some(format!(
                "[LOOP_GUARD] Circuit-breaker blocked `{}` on `{target_label}`: this target has already failed {target_failures} times with `{head}`. Re-read the full current file/state or pivot strategy before retrying.",
                call.name
            ));
        }
        if matches!(call.name.as_str(), "edit" | "write") {
            let mut precondition_failures = 0usize;
            for record in self.recent.iter().rev() {
                if !record.is_error && matches!(record.tool.as_str(), "read" | "edit" | "write") {
                    break;
                }
                if record.is_error
                    && matches!(record.tool.as_str(), "edit" | "write")
                    && is_file_precondition_error(&record.error_head)
                {
                    precondition_failures += 1;
                }
            }
            if precondition_failures >= LOOP_GUARD_PRECONDITION_STOP_FAILURES {
                return Some(format!(
                    "[LOOP_GUARD] Circuit-breaker blocked `{}` before execution: {precondition_failures} recent `edit`/`write` calls failed because the target files were not read (or changed since last read). Call the `read` tool first (you can pass `paths: [...]` to read multiple files in one call; `grep`/`glob`/`exec` do not establish a file binding) before calling `{}` again.",
                    call.name, call.name
                ));
            }
        }
        None
    }

    /// Records a single completed call into the guard's sliding window without
    /// mutating the result, used inside a batch so earlier waves (e.g. a
    /// successful `read`) can clear circuit-breakers for later waves in the
    /// same batch.
    pub(crate) fn record_outcome(&mut self, call: &ToolCall, item: &ToolCallResult) {
        let is_error = item.result.is_error == Some(true);
        let body_text = result_text(&item.result.content);
        if is_error && is_synthetic_loop_skip(&body_text) {
            return;
        }
        let args = hash_text(&canonical_args(&call.input));
        let target_keys = extract_target_keys(&call.input);
        let error_head = if is_error {
            item.result
                .structured_content
                .as_ref()
                .and_then(|map| map.get("code"))
                .and_then(serde_json::Value::as_str)
                .filter(|code| !code.trim().is_empty())
                .map(|code| format!("code:{code}"))
                .unwrap_or_else(|| normalized_error_head(&body_text))
        } else {
            String::new()
        };
        let zero_progress = if !is_error {
            if matches!(call.name.as_str(), "grep" | "glob")
                && (body_text.starts_with("Matched 0 ")
                    || body_text.starts_with("0 files")
                    || body_text.trim() == "No files matched.")
            {
                Some("empty_search")
            } else if call.name == "read" && body_text.starts_with("[Unchanged since previous read")
            {
                Some("unchanged_read")
            } else {
                None
            }
        } else {
            None
        };
        let output = hash_text(&serde_json::to_string(&item.result.content).unwrap_or_default());
        self.recent.push_back(LoopRecord {
            tool: call.name.clone(),
            args,
            target_keys,
            is_error,
            error_head,
            output,
            zero_progress,
        });
        if self.recent.len() > LOOP_GUARD_WINDOW {
            self.recent.pop_front();
        }
    }

    pub(crate) fn apply_batch(&mut self, calls: &[ToolCall], results: &mut [ToolCallResult]) {
        for (index, item) in results.iter_mut().enumerate() {
            let Some(call) = calls.get(index) else {
                continue;
            };
            let is_error = item.result.is_error == Some(true);
            let body_text = result_text(&item.result.content);
            // Never feed synthetic circuit-breaker blocks or batch-skip stubs
            // back into `self.recent`: doing so overwrites `last_error.error_head`
            // and breaks repeated-failure tracking.
            if is_error && is_synthetic_loop_skip(&body_text) {
                continue;
            }
            let args = hash_text(&canonical_args(&call.input));
            let target_keys = extract_target_keys(&call.input);
            let target_label = target_keys.first().map(String::as_str).unwrap_or("");
            // Prefer stable structured error code (e.g. `oldtext_not_found`) so
            // dynamic `closest_lines` snippets never cause fingerprint drift.
            let error_head = if is_error {
                item.result
                    .structured_content
                    .as_ref()
                    .and_then(|map| map.get("code"))
                    .and_then(serde_json::Value::as_str)
                    .filter(|code| !code.trim().is_empty())
                    .map(|code| format!("code:{code}"))
                    .unwrap_or_else(|| normalized_error_head(&body_text))
            } else {
                String::new()
            };
            let zero_progress = if !is_error {
                if matches!(call.name.as_str(), "grep" | "glob")
                    && (body_text.starts_with("Matched 0 ")
                        || body_text.starts_with("0 files")
                        || body_text.trim() == "No files matched.")
                {
                    Some("empty_search")
                } else if call.name == "read"
                    && body_text.starts_with("[Unchanged since previous read")
                {
                    Some("unchanged_read")
                } else {
                    None
                }
            } else {
                None
            };
            let output =
                hash_text(&serde_json::to_string(&item.result.content).unwrap_or_default());
            let consec_failures = if is_error {
                1 + self
                    .recent
                    .iter()
                    .rev()
                    .take_while(|record| {
                        record.tool == call.name
                            && record.args == args
                            && record.is_error
                            && record.error_head == error_head
                    })
                    .count()
            } else {
                0
            };
            let (window_exact_failures, window_target_failures) = if is_error {
                let mut exact = 1usize;
                let mut target = usize::from(!target_keys.is_empty() && !error_head.is_empty());
                for record in self.recent.iter().rev() {
                    if loop_progress_resets(&call.name, &args, &target_keys, record) {
                        break;
                    }
                    let same_family = record.tool == call.name
                        || (is_shell_tool(&call.name) && is_shell_tool(&record.tool));
                    if same_family && record.is_error && record.error_head == error_head {
                        if record.args == args {
                            exact += 1;
                        }
                        if !target_keys.is_empty()
                            && !error_head.is_empty()
                            && shares_target(&record.target_keys, &target_keys)
                        {
                            target += 1;
                        }
                    }
                }
                (exact, target)
            } else {
                (0, 0)
            };
            // Cross-tool edit/write -> exec/execute failure spiral detection:
            // catches models repeatedly tweaking code while the exact same
            // build/test error keeps firing, resetting on any passing shell run.
            let cross_tool_exec_spiral =
                if is_error && is_shell_tool(&call.name) && !error_head.is_empty() {
                    let mut same_exec_failures = 1usize;
                    let mut had_interleaved_edit = false;
                    for record in self.recent.iter().rev() {
                        if !record.is_error && is_shell_tool(&record.tool) {
                            break;
                        }
                        if matches!(record.tool.as_str(), "edit" | "write") {
                            had_interleaved_edit = true;
                        } else if is_shell_tool(&record.tool)
                            && record.is_error
                            && record.error_head == error_head
                        {
                            same_exec_failures += 1;
                        }
                    }
                    if had_interleaved_edit && same_exec_failures >= LOOP_GUARD_CROSS_TOOL_FAILURES
                    {
                        same_exec_failures
                    } else {
                        0
                    }
                } else {
                    0
                };
            let is_polling_call = call.name == "wait"
                || (call.name == "agent"
                    && call
                        .input
                        .get("action")
                        .and_then(|v| v.as_str())
                        .is_some_and(|a| a == "list"));
            let consec_repeats = if !is_error && !is_polling_call {
                1 + self
                    .recent
                    .iter()
                    .rev()
                    .take_while(|record| {
                        !record.is_error
                            && record.tool == call.name
                            && record.args == args
                            && record.output == output
                    })
                    .count()
            } else {
                0
            };
            let window_repeats = if !is_error && !is_polling_call {
                let mut count = 1usize;
                for record in self.recent.iter().rev() {
                    if record.tool == call.name
                        && record.args == args
                        && !record.is_error
                        && record.output == output
                    {
                        count += 1;
                        continue;
                    }
                    if loop_progress_resets(&call.name, &args, &target_keys, record) {
                        break;
                    }
                }
                count
            } else {
                0
            };
            let exact_failures = consec_failures.max(window_exact_failures);
            let cross_target_precondition_failures = if is_error
                && matches!(call.name.as_str(), "edit" | "write")
                && is_file_precondition_error(&error_head)
            {
                let mut count = 1usize;
                for record in self.recent.iter().rev() {
                    if !record.is_error
                        && matches!(record.tool.as_str(), "read" | "edit" | "write")
                    {
                        break;
                    }
                    if record.is_error
                        && matches!(record.tool.as_str(), "edit" | "write")
                        && is_file_precondition_error(&record.error_head)
                    {
                        count += 1;
                    }
                }
                count
            } else {
                0
            };
            let recent_empty_searches = if zero_progress == Some("empty_search") {
                1 + self
                    .recent
                    .iter()
                    .rev()
                    .take(4)
                    .filter(|record| record.zero_progress == Some("empty_search"))
                    .count()
            } else {
                0
            };
            let recent_unchanged_reads = if zero_progress == Some("unchanged_read") {
                1 + self
                    .recent
                    .iter()
                    .rev()
                    .take(3)
                    .filter(|record| record.zero_progress == Some("unchanged_read"))
                    .count()
            } else {
                0
            };
            let note = if exact_failures >= LOOP_GUARD_HARD_STOP_FAILURES
                || window_target_failures >= LOOP_GUARD_HARD_STOP_FAILURES
            {
                let count = exact_failures.max(window_target_failures);
                Some(format!(
                    "[LOOP_GUARD] Critical: `{}` has failed {count} times in the last {LOOP_GUARD_WINDOW} calls with the same error and no progress. Do NOT call this tool again; stop retrying immediately and explain the blocker to the user.",
                    call.name
                ))
            } else if consec_failures >= LOOP_GUARD_STOP_FAILURES {
                Some(format!(
                    "[LOOP_GUARD] The same tool call has failed {consec_failures} times consecutively with no progress. Stop repeating it immediately; change your approach or explain the blocker to the user."
                ))
            } else if window_exact_failures >= LOOP_GUARD_STOP_FAILURES {
                Some(format!(
                    "[LOOP_GUARD] The same tool call (`{}`) has failed {window_exact_failures} times across an oscillating cycle in the last {LOOP_GUARD_WINDOW} calls with no progress. Break the cycle immediately; change your approach or explain the blocker to the user.",
                    call.name
                ))
            } else if window_target_failures >= LOOP_GUARD_STOP_FAILURES {
                Some(format!(
                    "[LOOP_GUARD] `{}` on `{target_label}` has failed {window_target_failures} times with the same error. Stop retrying minor argument tweaks; re-inspect the target state or explain the blocker to the user.",
                    call.name
                ))
            } else if cross_target_precondition_failures >= LOOP_GUARD_PRECONDITION_STOP_FAILURES {
                Some(format!(
                    "[LOOP_GUARD] {cross_target_precondition_failures} consecutive `edit`/`write` calls failed without a current file read binding. Stop calling `edit`/`write` immediately; call the `read` tool first (batch multiple files with `paths: [...]`; `grep`/`glob`/`exec` do not establish a binding)."
                ))
            } else if cross_tool_exec_spiral >= LOOP_GUARD_CROSS_TOOL_FAILURES {
                Some(format!(
                    "[LOOP_GUARD] Edit-then-exec stagnation detected: `{}` has failed {cross_tool_exec_spiral} times with the same underlying error despite intermediate edits. Pause patching: re-read the full failing symbol, its callers/types, and the complete error trace, form a new root-cause hypothesis, and verify your assumptions before editing again.",
                    call.name
                ))
            } else if !is_error
                && (consec_repeats >= LOOP_GUARD_REPEATS
                    || window_repeats >= LOOP_GUARD_OSCILLATION_REPEATS)
            {
                let count = consec_repeats.max(window_repeats);
                Some(format!(
                    "[LOOP_GUARD] The same tool call returned identical output {count} times. Stop repeating it immediately; change your approach or explain the blocker to the user."
                ))
            } else if cross_target_precondition_failures >= LOOP_GUARD_PRECONDITION_HINT_FAILURES {
                Some(format!(
                    "[Hint] {cross_target_precondition_failures} recent `edit`/`write` calls failed because the target files were not read first (or changed since last read). Call the `read` tool on all target files (you can pass `paths: [...]` in one call) before issuing further edits; `grep`/`glob`/`exec` do not establish a file binding."
                ))
            } else if exact_failures >= LOOP_GUARD_HINT_FAILURES {
                Some(format!(
                    "[Hint] The same tool call has failed {exact_failures} times with the same error. Check the arguments or try a different approach instead of repeating it."
                ))
            } else if window_target_failures >= LOOP_GUARD_TARGET_HINT_FAILURES {
                Some(format!(
                    "[Hint] `{}` on `{target_label}` has failed {window_target_failures} times with the same error. Re-read the current file or precondition instead of repeating similar edits.",
                    call.name
                ))
            } else if recent_empty_searches >= 4 {
                Some(
                    "[Hint] Multiple recent searches returned 0 matches. Try listing the directory structure with `ls`/`glob`, broadening the query, or passing `literal: true`.".into(),
                )
            } else if recent_unchanged_reads >= 3 {
                Some(
                    "[Hint] Multiple `read` calls returned unchanged stubs because those lines are already in context. Proceed with the content already loaded, or pass `force: true` only if you truly need to re-print.".into(),
                )
            } else {
                None
            };
            if let Some(note) = note {
                append_hint(&mut item.result, &note);
            }
            self.recent.push_back(LoopRecord {
                tool: call.name.clone(),
                args,
                target_keys,
                is_error,
                error_head,
                output,
                zero_progress,
            });
            if self.recent.len() > LOOP_GUARD_WINDOW {
                self.recent.pop_front();
            }
        }
    }
}

fn is_recoverable_malformed_tool_error(error: &str) -> bool {
    error.starts_with("InvalidToolInput:")
        || error == "Tool arguments must be a JSON object"
        || error.starts_with("ToolCallRepair:")
        || error == "Provider left incomplete tool arguments"
        || error.contains("Model finished with incomplete blocks or tool calls")
        || error.starts_with("no_such_tool:")
        || error.starts_with("Tool was not offered in this request:")
}

fn is_context_limit_error(error: &str) -> bool {
    let lower = error.to_ascii_lowercase();
    lower.contains("context_length_exceeded")
        || lower.contains("context_too_long")
        || lower.contains("context length")
        || lower.contains("maximum context")
        || lower.contains("prompt is too long")
        || lower.contains("input is too long")
        || lower.contains("too many tokens")
        || lower.contains("http 413")
        || lower.contains("request too large")
}

fn is_recoverable_transient_error(error: &str) -> bool {
    let lower = error.to_ascii_lowercase();
    const PERMANENT: &[&str] = &[
        "http 400",
        "http 401",
        "http 402",
        "http 403",
        "http 404",
        "http 409",
        "http 413",
        "http 422",
        "http 501",
        "http 505",
        "invalid_api_key",
        "invalid api key",
        "authentication_error",
        "authentication failed",
        "unauthorized",
        "insufficient_quota",
        "quota_exceeded",
        "quota exceeded",
        "credit_exhausted",
        "billing_error",
        "invalid_request_error",
        "content_policy_violation",
        "safety_block",
        "moderation_block",
    ];
    if PERMANENT.iter().any(|needle| lower.contains(needle)) {
        return false;
    }
    const TRANSIENT: &[&str] = &[
        "json_parse:",
        "error decoding response body",
        "failed to read response body",
        "the stream delivered nothing for",
        "provider stream ended without message_stop",
        "stream ended without a stop",
        "unexpected eof",
        "incomplete message",
        "connection reset",
        "broken pipe",
        "socket hang up",
        "premature end",
        "body error",
        "fetch failed",
        "network error",
        "econnreset",
        "etimedout",
        "econnrefused",
        "timed out",
        "timeout",
        "http 408",
        "http 429",
        "http 500",
        "http 502",
        "http 503",
        "http 504",
        "http 520",
        "http 521",
        "http 522",
        "http 523",
        "http 524",
        "http 525",
        "http 526",
        "http 527",
        "http 529",
        "rate_limit",
        "rate limit",
        "too many requests",
        "overloaded",
        "service unavailable",
        "temporarily unavailable",
        "server busy",
        "server_error",
        "bad gateway",
        "bad_gateway",
        "gateway timeout",
        "gateway_timeout",
        "internal server error",
        "internal_error",
        "upstream_error",
        "provider_error",
        "provider code: 408",
        "provider code: 429",
        "provider code: 500",
        "provider code: 502",
        "provider code: 503",
        "provider code: 504",
        "provider code: 529",
    ];
    TRANSIENT.iter().any(|needle| lower.contains(needle))
}

fn mid_stream_retry_notice(error: &str, attempt: u8, attempts: u8, delay: Duration) -> ModelRetry {
    let lower = error.to_ascii_lowercase();
    let status = [429u16, 500, 502, 503, 504, 529, 408]
        .into_iter()
        .find(|code| {
            lower.contains(&format!("http {code}"))
                || lower.contains(&format!("provider code: {code}"))
        });
    let cause = if status.is_some() {
        RetryCause::Http
    } else if lower.contains("stream") || lower.contains("eof") || lower.contains("timeout") {
        RetryCause::Network
    } else {
        RetryCause::Other
    };
    let until_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .saturating_add(delay)
        .as_millis()
        .min(u64::MAX as u128) as u64;
    let first_line = error.lines().next().unwrap_or(error).trim();
    let message: String = first_line.chars().take(200).collect();
    ModelRetry {
        attempt,
        attempts,
        until_ms,
        cause,
        status,
        message,
    }
}

fn transient_retry_delay(error: &str, attempt: u8) -> Duration {
    let lower = error.to_ascii_lowercase();
    let rate_limited = lower.contains("429")
        || lower.contains("rate_limit")
        || lower.contains("rate limit")
        || lower.contains("too many requests");
    let secs = if rate_limited {
        match attempt {
            0 => 8,
            1 => 16,
            2 => 30,
            _ => 45,
        }
    } else {
        match attempt {
            0 => 2,
            1 => 5,
            2 => 10,
            _ => 20,
        }
    };
    Duration::from_secs(secs)
}

fn step_down_effort_value(current: &str, allowed: Option<&[String]>) -> Option<String> {
    let candidates: &[&str] = match current.to_ascii_lowercase().as_str() {
        "max" | "ultra" | "xhigh" => &["high", "medium", "low"],
        "high" => &["medium", "low"],
        "medium" => &["low"],
        _ => return None,
    };
    if let Some(allowed) = allowed
        && !allowed.is_empty()
    {
        for candidate in candidates {
            if let Some(matched) = allowed
                .iter()
                .find(|opt| opt.eq_ignore_ascii_case(candidate))
            {
                return Some(matched.clone());
            }
        }
        return None;
    }
    Some(candidates[0].to_owned())
}

fn step_down_request_reasoning(request: &mut ModelRequest) -> bool {
    let is_bedrock = request.provider_id.eq_ignore_ascii_case("bedrock")
        || request
            .metadata
            .as_ref()
            .and_then(|m| m.extensions.get("providerProtocol"))
            .and_then(serde_json::Value::as_str)
            .is_some_and(|p| p.eq_ignore_ascii_case("bedrock"));
    let supports_effort = request
        .capability_snapshot
        .as_ref()
        .and_then(|snapshot| snapshot.reasoning.as_ref())
        .and_then(|spec| spec.mode.as_deref())
        != Some("budget")
        && !is_bedrock;
    let allowed: Option<Vec<String>> = request
        .capability_snapshot
        .as_ref()
        .and_then(|snapshot| snapshot.reasoning.as_ref())
        .and_then(|spec| spec.effort_options.clone());
    let allowed_slice = allowed.as_deref();
    if request.config.is_none() {
        if supports_effort
            && let Some(options) = allowed_slice
            && let Some(lower) = ["medium", "low"].into_iter().find_map(|candidate| {
                options
                    .iter()
                    .find(|opt| opt.eq_ignore_ascii_case(candidate))
                    .cloned()
            })
        {
            request
                .config
                .get_or_insert_default()
                .reasoning
                .get_or_insert_with(Default::default)
                .effort = Some(lower);
            return true;
        }
        return false;
    }
    let Some(config) = request.config.as_mut() else {
        return false;
    };
    let mut changed = false;
    if let Some(reasoning) = config.reasoning.as_mut() {
        if supports_effort
            && let Some(current) = reasoning.effort.as_deref()
            && let Some(next) = step_down_effort_value(current, allowed_slice)
        {
            reasoning.effort = Some(next);
            changed = true;
        }
        if let Some(budget) = reasoning.budget_tokens
            && budget.is_finite()
            && budget > 2_048.0
        {
            let next = (budget / 2.0).floor().max(1_024.0);
            reasoning.budget_tokens = Some(next);
            if let Some(max) = config.max_tokens
                && max.is_finite()
                && max <= next
            {
                config.max_tokens = Some(next + 1_024.0);
            }
            changed = true;
        }
    }
    if let Some(options) = config.provider_options.as_mut() {
        if supports_effort
            && let Some(openai) = options.openai.as_mut()
            && let Some(current) = openai.reasoning_effort.as_deref()
            && let Some(next) = step_down_effort_value(current, allowed_slice)
        {
            openai.reasoning_effort = Some(next);
            changed = true;
        }
        if supports_effort
            && let Some(compat) = options.openai_compatible.as_mut()
            && let Some(current) = compat.reasoning_effort.as_deref()
            && let Some(next) = step_down_effort_value(current, allowed_slice)
        {
            compat.reasoning_effort = Some(next);
            changed = true;
        }
        if let Some(anthropic) = options.anthropic.as_mut() {
            if supports_effort
                && let Some(current) = anthropic.effort.as_deref()
                && let Some(next) = step_down_effort_value(current, allowed_slice)
            {
                anthropic.effort = Some(next);
                changed = true;
            }
            if let Some(thinking) = anthropic.thinking.as_mut()
                && let Some(budget) = thinking.budget_tokens
                && budget.is_finite()
                && budget > 2_048.0
            {
                let next = (budget / 2.0).floor().max(1_024.0);
                thinking.budget_tokens = Some(next);
                if let Some(max) = config.max_tokens
                    && max.is_finite()
                    && max <= next
                {
                    config.max_tokens = Some(next + 1_024.0);
                }
                changed = true;
            }
        }
        if supports_effort
            && let Some(xai) = options.xai.as_mut()
            && let Some(current) = xai.reasoning_effort.as_deref()
            && let Some(next) = step_down_effort_value(current, allowed_slice)
        {
            xai.reasoning_effort = Some(next);
            changed = true;
        }
        if supports_effort
            && let Some(deepseek) = options.deepseek.as_mut()
            && let Some(current) = deepseek.reasoning_effort.as_deref()
            && let Some(next) = step_down_effort_value(current, allowed_slice)
        {
            deepseek.reasoning_effort = Some(next);
            changed = true;
        }
        if supports_effort
            && let Some(moonshotai) = options.moonshotai.as_mut()
            && let Some(current) = moonshotai.reasoning_effort.as_deref()
            && let Some(next) = step_down_effort_value(current, allowed_slice)
        {
            moonshotai.reasoning_effort = Some(next);
            changed = true;
        }
        if supports_effort
            && let Some(zenmux) = options.zenmux.as_mut()
            && let Some(current) = zenmux.reasoning_effort.as_deref()
            && let Some(next) = step_down_effort_value(current, allowed_slice)
        {
            zenmux.reasoning_effort = Some(next);
            changed = true;
        }
        if supports_effort
            && let Some(aihubmix) = options.aihubmix.as_mut()
            && let Some(current) = aihubmix.reasoning_effort.as_deref()
            && let Some(next) = step_down_effort_value(current, allowed_slice)
        {
            aihubmix.reasoning_effort = Some(next);
            changed = true;
        }
        if let Some(thinking) = options
            .gemini
            .as_mut()
            .and_then(|gemini| gemini.thinking_config.as_mut())
            && let Some(budget) = thinking.thinking_budget
            && budget.is_finite()
            && budget > 2_048.0
        {
            thinking.thinking_budget = Some((budget / 2.0).floor().max(1_024.0));
            changed = true;
        }
    }
    if !changed && supports_effort {
        let is_concrete_effort = |v: Option<&str>| {
            v.is_some_and(|e| !e.is_empty() && !e.eq_ignore_ascii_case("provider-default"))
        };
        let has_explicit_reasoning = config.reasoning.as_ref().is_some_and(|r| {
            is_concrete_effort(r.effort.as_deref()) || r.budget_tokens.is_some()
        }) || config.provider_options.as_ref().is_some_and(|opts| {
            is_concrete_effort(opts.openai.as_ref().and_then(|o| o.reasoning_effort.as_deref()))
                || is_concrete_effort(
                    opts.openai_compatible
                        .as_ref()
                        .and_then(|o| o.reasoning_effort.as_deref()),
                )
                || opts.anthropic.as_ref().is_some_and(|a| {
                    is_concrete_effort(a.effort.as_deref())
                        || a.thinking.as_ref().is_some_and(|t| {
                            matches!(
                                t.thinking_type,
                                Some(lacus_agent_types::AnthropicThinkingType::Disabled)
                            ) || t.budget_tokens.is_some()
                        })
                })
                || opts
                    .gemini
                    .as_ref()
                    .and_then(|g| g.thinking_config.as_ref())
                    .is_some()
                || is_concrete_effort(opts.xai.as_ref().and_then(|o| o.reasoning_effort.as_deref()))
                || is_concrete_effort(
                    opts.deepseek
                        .as_ref()
                        .and_then(|o| o.reasoning_effort.as_deref()),
                )
                || is_concrete_effort(
                    opts.moonshotai
                        .as_ref()
                        .and_then(|o| o.reasoning_effort.as_deref()),
                )
                || is_concrete_effort(
                    opts.zenmux
                        .as_ref()
                        .and_then(|o| o.reasoning_effort.as_deref()),
                )
                || is_concrete_effort(
                    opts.aihubmix
                        .as_ref()
                        .and_then(|o| o.reasoning_effort.as_deref()),
                )
        });
        if !has_explicit_reasoning
            && let Some(options) = allowed_slice
            && let Some(lower) = ["medium", "low"]
                .into_iter()
                .find_map(|candidate| {
                    options
                        .iter()
                        .find(|opt| opt.eq_ignore_ascii_case(candidate))
                        .cloned()
                })
        {
            config
                .reasoning
                .get_or_insert_with(Default::default)
                .effort = Some(lower.clone());
            if let Some(opts) = config.provider_options.as_mut() {
                let replace_sentinel = |slot: &mut Option<String>| {
                    if slot
                        .as_deref()
                        .is_some_and(|v| v.eq_ignore_ascii_case("provider-default"))
                    {
                        *slot = Some(lower.clone());
                    }
                };
                if let Some(o) = opts.openai.as_mut() {
                    replace_sentinel(&mut o.reasoning_effort);
                }
                if let Some(o) = opts.openai_compatible.as_mut() {
                    replace_sentinel(&mut o.reasoning_effort);
                }
                if let Some(a) = opts.anthropic.as_mut() {
                    replace_sentinel(&mut a.effort);
                }
                if let Some(o) = opts.xai.as_mut() {
                    replace_sentinel(&mut o.reasoning_effort);
                }
                if let Some(o) = opts.deepseek.as_mut() {
                    replace_sentinel(&mut o.reasoning_effort);
                }
                if let Some(o) = opts.moonshotai.as_mut() {
                    replace_sentinel(&mut o.reasoning_effort);
                }
                if let Some(o) = opts.zenmux.as_mut() {
                    replace_sentinel(&mut o.reasoning_effort);
                }
                if let Some(o) = opts.aihubmix.as_mut() {
                    replace_sentinel(&mut o.reasoning_effort);
                }
            }
            changed = true;
        }
    }
    changed
}

fn normalize_target_value(raw: &str, is_path_key: bool) -> String {
    let trimmed = raw.trim();
    let normalized = if is_path_key {
        trimmed.trim_start_matches("./")
    } else {
        trimmed
    };
    normalized.chars().take(LOOP_TARGET_KEY_CHARS).collect()
}

fn extract_target_keys(input: &JsonObject) -> Vec<String> {
    const KEYS: &[(&str, bool)] = &[
        ("path", true),
        ("file_path", true),
        ("filePath", true),
        ("url", false),
        ("command", false),
        ("cmd", false),
        ("query", false),
    ];
    let mut keys = Vec::new();
    for (key, is_path) in KEYS {
        if let Some(value) = input.get(*key).and_then(|v| v.as_str()) {
            let normalized = normalize_target_value(value, *is_path);
            if !normalized.is_empty() && !keys.contains(&normalized) {
                keys.push(normalized);
            }
        }
    }
    if let Some(paths) = input.get("paths").and_then(|v| v.as_array()) {
        for item in paths {
            if let Some(value) = item.as_str() {
                let normalized = normalize_target_value(value, true);
                if !normalized.is_empty() && !keys.contains(&normalized) {
                    keys.push(normalized);
                }
            }
        }
    }
    keys
}

fn canonical_args(input: &JsonObject) -> String {
    canonical_value(&serde_json::Value::Object(input.clone()))
}

fn canonical_value(value: &serde_json::Value) -> String {
    match value {
        serde_json::Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            let mut output = String::from("{");
            for (index, key) in keys.into_iter().enumerate() {
                if index > 0 {
                    output.push(',');
                }
                output.push_str(&serde_json::to_string(key).unwrap_or_default());
                output.push(':');
                output.push_str(&canonical_value(&map[key]));
            }
            output.push('}');
            output
        }
        serde_json::Value::Array(items) => {
            let items: Vec<String> = items.iter().map(canonical_value).collect();
            format!("[{}]", items.join(","))
        }
        other => serde_json::to_string(other).unwrap_or_default(),
    }
}

fn escalated_max_tokens(request: &ModelRequest, prior_retries: u8) -> Option<f64> {
    let snapshot = request.capability_snapshot.as_ref()?;
    let max_output = snapshot.capabilities.max_output_tokens as f64;
    let context_window = snapshot.capabilities.context_window as f64;
    if max_output <= 0.0 || context_window <= 0.0 {
        return None;
    }
    let ceiling = max_output.min((context_window * 0.5).floor());
    if ceiling <= 0.0 {
        return None;
    }
    let configured = request.config.as_ref().and_then(|config| config.max_tokens);
    let effective = if prior_retries == 0 {
        let normal_allowance = (context_window * 0.169 - 16_000.0)
            .max(8_192.0)
            .min(max_output);
        Some(configured.map_or(normal_allowance, |value| value.min(normal_allowance)))
    } else {
        configured
    };
    match effective {
        Some(current) if current < ceiling => Some((current * 2.0).min(ceiling)),
        Some(_) => None,
        None => Some(ceiling.min(32_768.0)),
    }
}

fn hash_text(text: &str) -> String {
    use sha2::{Digest, Sha256};
    Sha256::digest(text.as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn result_text(content: &ToolContent) -> String {
    match content {
        ToolContent::Text(text) => text.clone(),
        ToolContent::Blocks(blocks) => blocks
            .iter()
            .filter_map(|block| match block {
                ContentBlock::Text { text } => Some(text.as_str()),
                ContentBlock::Image { .. } => None,
            })
            .collect::<Vec<_>>()
            .join("\n"),
    }
}

fn normalized_error_head(text: &str) -> String {
    // When large exec outputs are offloaded (`Output saved to: .../exec-<uuid>.log`),
    // the leading metadata changes on every run. Anchor the fingerprint on high-signal
    // failure lines first so LoopGuard still detects large-output compile/test loops.
    let focused = if let Some(pos) = text.find("Key failure lines:\n") {
        &text[pos + "Key failure lines:\n".len()..]
    } else if let Some(pos) = first_error_anchor_offset(text) {
        &text[pos..]
    } else {
        text
    };
    // Strip volatile numeric/UUID tokens (line/col numbers, timings, hex addresses,
    // offloaded log filenames) so shifting offsets cannot evade loop detection.
    let mut normalized = String::with_capacity(LOOP_ERROR_HEAD_CHARS);
    for line in focused.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty()
            || trimmed.starts_with("Output saved to:")
            || trimmed.starts_with("Output bytes:")
        {
            continue;
        }
        for token in trimmed.split_whitespace() {
            if normalized.len() >= LOOP_ERROR_HEAD_CHARS {
                break;
            }
            if !normalized.is_empty() {
                normalized.push(' ');
            }
            let cleaned = normalize_volatile_token(token);
            normalized.push_str(&cleaned);
        }
        if normalized.len() >= LOOP_ERROR_HEAD_CHARS {
            break;
        }
    }
    normalized.chars().take(LOOP_ERROR_HEAD_CHARS).collect()
}

fn first_error_anchor_offset(text: &str) -> Option<usize> {
    const ANCHORS: &[&str] = &[
        "LSP errors after edit:",
        "Syntax check error after edit",
        "error[",
        "error TS",
        "Error:",
        "SyntaxError",
        "TypeError",
        "FAILED",
        "Traceback (most recent",
        "panicked at",
        "Command exited with code",
    ];
    let mut offset = 0usize;
    for line in text.split_inclusive('\n') {
        let trimmed = line.trim();
        if !trimmed.starts_with("Output saved to:")
            && !trimmed.starts_with("Output bytes:")
            && ANCHORS.iter().any(|anchor| trimmed.contains(anchor))
        {
            return Some(offset);
        }
        offset += line.len();
    }
    None
}

fn normalize_volatile_token(token: &str) -> String {
    if token.contains("exec-") && token.ends_with(".log") {
        return "exec-#.log".into();
    }
    if is_uuid_like(token) {
        return "<uuid>".into();
    }
    if token.starts_with("0x") && token.len() > 4 && token[2..].chars().all(|c| c.is_ascii_hexdigit())
    {
        return "0x#".into();
    }
    if token.ends_with("ms")
        && token.len() > 2
        && token[..token.len() - 2]
            .chars()
            .all(|c| c.is_ascii_digit() || c == '.')
    {
        return "#ms".into();
    }
    // Replace `:123:45` or `:123` line/column suffixes on file paths with `:#`.
    if let Some((head, tail)) = token.split_once(':')
        && !head.is_empty()
        && tail
            .chars()
            .all(|c| c.is_ascii_digit() || c == ':' || c == ',' || c == ')')
    {
        return format!("{head}:#");
    }
    if token.len() >= 2 && token.chars().all(|c| c.is_ascii_digit()) {
        return "#".into();
    }
    token.to_owned()
}

fn is_uuid_like(token: &str) -> bool {
    let trimmed = token.trim_matches(|c: char| !c.is_ascii_alphanumeric() && c != '-');
    let bytes = trimmed.as_bytes();
    bytes.len() == 36
        && bytes[8] == b'-'
        && bytes[13] == b'-'
        && bytes[18] == b'-'
        && bytes[23] == b'-'
        && bytes
            .iter()
            .enumerate()
            .all(|(idx, byte)| matches!(idx, 8 | 13 | 18 | 23) || byte.is_ascii_hexdigit())
}

fn append_hint(result: &mut ToolResult, note: &str) {
    match &mut result.content {
        ToolContent::Text(text) => {
            if !text.is_empty() {
                text.push_str("\n\n");
            }
            text.push_str(note);
        }
        ToolContent::Blocks(blocks) => blocks.push(ContentBlock::Text {
            text: note.to_owned(),
        }),
    }
}

impl LoopState for AgentLoop {
    fn state(&self) -> LoopSnapshot {
        self.observable.get()
    }
    fn watch(&self) -> tokio::sync::watch::Receiver<LoopSnapshot> {
        self.observable.subscribe()
    }
}

pub struct LoopPlugin {
    state: Key<StateCell<LoopSnapshot>>,
    service: Key<AgentLoop>,
    loop_state: Key<dyn LoopState>,
    timeline: Key<Timeline>,
    dispatcher: Key<Dispatcher>,
    prepare: Key<PrepareModelHost>,
    binding: Key<ToolBinding>,
    history: Key<HistoryRenderer>,
    context: Key<ContextModelHost>,
    strategy: Key<CompactionStrategyHost>,
    guide: Key<crate::prompt_guide::GuideEntries>,
    identity: Key<TimelineIdentity>,
    context_preparation: Option<Key<ContextPreparation>>,
    model_progress: Key<StateCell<ModelProgress>>,
}
impl LoopPlugin {
    pub fn new(names: &Names<'_>) -> rutis::Result<Self> {
        Ok(Self {
            state: names.state_cell()?,
            service: names.key()?,
            loop_state: names.key()?,
            timeline: names.key()?,
            dispatcher: names.key()?,
            prepare: names.key()?,
            binding: names.key()?,
            history: names.key()?,
            context: names.key()?,
            strategy: names.key()?,
            guide: names.key()?,
            identity: names.key()?,
            context_preparation: names
                .registered::<ContextPreparation>()
                .then(|| names.key::<ContextPreparation>())
                .transpose()?,
            model_progress: names.state_cell()?,
        })
    }
}
impl DynPlugin for LoopPlugin {
    fn name(&self) -> &str {
        "Loop"
    }
    fn injects(&self) -> Vec<TypeKey> {
        vec![
            self.timeline.erase(),
            self.dispatcher.erase(),
            self.prepare.erase(),
            self.binding.erase(),
            self.history.erase(),
            self.context.erase(),
            self.strategy.erase(),
            self.guide.erase(),
            self.identity.erase(),
        ]
    }
    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        Box::pin(async move {
            let timeline = ctx.require_at(&self.timeline)?;
            let dispatcher = ctx.require_at(&self.dispatcher)?;
            let prepare = ctx.require_at(&self.prepare)?;
            let binding = ctx.require_at(&self.binding)?;
            let history = ctx.require_at(&self.history)?;
            let context = ctx.require_at(&self.context)?;
            let strategy = ctx.require_at(&self.strategy)?;
            let guide = ctx.require_at(&self.guide)?;
            let identity = ctx.require_at(&self.identity)?;
            let policy = ContextPolicy::bind(&timeline, &context, &strategy, &history, None)
                .map_err(|error| rutis::Error::from(ErrorKind::PluginFailed(error.into())))?
                .map(Arc::new);
            let service = Arc::new(AgentLoop {
                turn: Mutex::new(None),
                compaction: Mutex::new(CompactionSlot::default()),
                observable: Arc::new(StateCell::new(LoopSnapshot::default())),
                timeline,
                interrupted_at: AtomicU64::new(0),
                pending: Mutex::new(Vec::new()),
                claimed: Mutex::new(HashSet::new()),
                prepare,
                binding,
                history,
                model_parts: Mutex::new(ModelPartsCache::default()),
                guide,
                session: identity.session_id.clone(),
                branch: identity.branch_id.clone(),
                policy,
                ctx: ctx.clone(),
                context_preparation: self.context_preparation.clone(),
                model_progress: self.model_progress.clone(),
                tasks: TaskTracker::new(),
                lifecycle: ctx.cancellation_token(),
                dispatcher: dispatcher.clone(),
            });
            let owner = service.clone();
            ctx.effect(move || async move {
                owner.lifecycle.cancel();
                owner.tasks.close();
                owner.tasks.wait().await;
                Ok(())
            })?;
            let owner = service.clone();
            let read = service.clone();
            let read_timeline = service.timeline.clone();
            dispatcher
                .consume(
                    ctx,
                    "Loop".into(),
                    [
                        "input/applied",
                        "input/consumed",
                        "stop/interrupt",
                        "turn/start",
                        "turn/end",
                        "step/model-start",
                        "step/thinking",
                        "step/text",
                        "step/tool-use-start",
                        "step/tool-use",
                        "step/model-output-end",
                        "step/tool-start",
                        "step/tool-completed",
                        "step/tool-result",
                        "context/compact",
                        "context/compaction",
                    ]
                    .map(String::from)
                    .to_vec(),
                    Arc::new(move || {
                        let read = read.clone();
                        let timeline = read_timeline.clone();
                        Box::pin(async move {
                            let reply = rebuild_facts_without_request_bodies(
                                &timeline,
                                &[
                                    "input/applied",
                                    "input/consumed",
                                    "context/compact",
                                    "context/compaction-start",
                                    "context/compaction",
                                    "stop/interrupt",
                                    "turn/start",
                                    "turn/end",
                                    "step/model-start",
                                    "context/prepare",
                                    "step/thinking",
                                    "step/text",
                                    "step/tool-use-start",
                                    "step/tool-use",
                                    "step/model-output-end",
                                    "step/tool-call",
                                    "step/tool-result",
                                ],
                            )
                            .await?;
                            let mut slot = read.turn.lock().unwrap();
                            read.rebuild(&mut slot, &reply.events)?;
                            read.binding.retain_only(
                                slot.as_ref()
                                    .and_then(|turn| turn.request.as_ref())
                                    .map(|request| request.id.as_str()),
                            );
                            Ok(reply.through)
                        })
                    }),
                    Arc::new(move |event| {
                        let owner = owner.clone();
                        Box::pin(async move { owner.on_event(Arc::new(event)) })
                    }),
                )
                .await?;
            ctx.provide_at(self.state.clone(), service.observable.clone())?;
            ctx.provide_at(self.service.clone(), service.clone())?;
            ctx.provide_at(self.loop_state.clone(), service as Arc<dyn LoopState>)?;
            Ok(Effect::Done)
        })
    }
}
