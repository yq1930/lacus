use crate::{
    host::HostFuture,
    methods::{Interruption, MethodDecl, RpcError, SessionMethods, params, reply},
    timeline_tree::TreeCommands,
};
use lacus_agent_runtime::{
    AgentError, Dispatcher, InputSnapshot, Names, Registrations, Result, StateCell, Timeline,
    rebuild_facts,
};
use lacus_agent_types::*;
use rutis::host::{BoxFuture, CtxHost, DynPlugin, Effect, Key, TypeKey};
use rutis::{Ctx, Error};
use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, Mutex},
};
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;

const EDIT_DOMAIN: &str = "input-queue";
const EDIT_NAME: &str = "edit";
const EDIT_KEY: &str = "input-queue/edit";
const WITHDRAW_STEER_NAME: &str = "withdraw-steer";
const WITHDRAW_STEER_KEY: &str = "input-queue/withdraw-steer";
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Edit {
    input_id: String,
    replacement_id: String,
    replacement: InputMessageData,
}
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct WithdrawSteer {
    input_id: String,
    replacement_id: String,
    steer: InputMessageData,
}

/// What InputQueue writes for an input it decided on.
enum Decision {
    Apply(String, InputMode),
    Delete(String),
    Replace(Edit, u64),
    EmitSteer {
        replacement_id: String,
        steer: InputMessageData,
    },
}
impl Decision {
    fn input_id(&self) -> &str {
        match self {
            Self::Apply(id, _) | Self::Delete(id) => id,
            Self::Replace(edit, _) => &edit.input_id,
            Self::EmitSteer { replacement_id, .. } => replacement_id,
        }
    }
}

/// InputQueue's answer to one `input/withdraw`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Withdrawal {
    /// The input was held: `input/deleted` at this sequence, never applied.
    Deleted { sequence: u64 },
    /// Unknown, already applied or already deleted: nothing was written.
    NotHeld,
}

/// One committed input until Loop consumes it.
struct Entry {
    id: String,
    mode: InputMode,
    user: bool,
    position: u64,
    /// This queue decided to write its `input/applied`.
    released: bool,
    /// The input's blocks, which an edit or a steer of its words keeps: a
    /// plugin's block, such as a loop's, is not the user's to drop.
    blocks: Vec<InputBlock>,
}
/// What InputQueue derives from the events it consumes.
#[derive(Default)]
struct QueueState {
    entries: Vec<Entry>,
    /// Between a dispatched `turn/start` and its `turn/end`.
    turn_open: bool,
    /// An input released while no turn ran is about to start one: until
    /// its `turn/start`, queue inputs wait as if the turn ran. A
    /// `stop/interrupt` ends the wait, since inputs applied before it no
    /// longer start a turn.
    starting: bool,
    /// Blocks removed by the immediately preceding `input/withdraw`, carried
    /// only into an adjacent `input-queue/withdraw-steer` in the same batch.
    last_withdrawn: Option<(String, Vec<InputBlock>)>,
}
impl QueueState {
    /// Folds one event; returns the decisions to write now, in order.
    fn step(&mut self, event: &AgentEvent) -> Result<Vec<Decision>> {
        let prev_withdrawn = self.last_withdrawn.take();
        Ok(match &event.kind {
            EventKind::InputMessage(data) => {
                if self.entries.iter().any(|entry| entry.id == event.id) {
                    return Ok(Vec::new());
                }
                let mode = data.effective_mode();
                self.entries.push(Entry {
                    id: event.id.clone(),
                    mode,
                    user: data.user.is_some(),
                    position: event.sequence,
                    released: false,
                    blocks: data.blocks.clone(),
                });
                match mode {
                    InputMode::Queue if self.turn_open || self.starting => Vec::new(),
                    InputMode::Queue => {
                        let next = self
                            .entries
                            .iter()
                            .find(|entry| !entry.released && entry.mode == InputMode::Queue)
                            .map(|entry| entry.id.clone())
                            .unwrap_or_else(|| event.id.clone());
                        self.release(&next)
                    }
                    _ => self.release(&event.id),
                }
            }
            EventKind::TurnStart(_) => {
                self.turn_open = true;
                self.starting = false;
                Vec::new()
            }
            EventKind::StopInterrupt(_) => {
                self.starting = false;
                Vec::new()
            }
            EventKind::TurnEnd(_) => {
                self.turn_open = false;
                match self
                    .entries
                    .iter()
                    .find(|entry| !entry.released && entry.mode == InputMode::Queue)
                {
                    Some(next) => {
                        let next = next.id.clone();
                        self.release(&next)
                    }
                    None => Vec::new(),
                }
            }
            EventKind::InputConsumed(data) => {
                self.entries.retain(|entry| entry.id != data.input_id);
                Vec::new()
            }
            EventKind::InputWithdraw(data) => {
                match self
                    .entries
                    .iter()
                    .position(|entry| entry.id == data.input_id && !entry.released)
                {
                    Some(index) => {
                        let entry = self.entries.remove(index);
                        self.last_withdrawn = Some((entry.id, entry.blocks));
                        vec![Decision::Delete(data.input_id.clone())]
                    }
                    None => Vec::new(),
                }
            }
            EventKind::Extension(data) if data.key() == EDIT_KEY => {
                let mut edit: Edit = serde_json::from_value(data.data().clone())
                    .map_err(|error| AgentError::fault("InputQueue", error.to_string()))?;
                match self.entries.iter_mut().find(|entry| {
                    entry.id == edit.input_id
                        && entry.mode == InputMode::Queue
                        && entry.user
                        && !entry.released
                }) {
                    Some(entry) => {
                        entry.id.clone_from(&edit.replacement_id);
                        if edit.replacement.blocks.is_empty() {
                            edit.replacement.blocks.clone_from(&entry.blocks);
                        }
                        vec![Decision::Replace(edit, entry.position)]
                    }
                    None => Vec::new(),
                }
            }
            EventKind::Extension(data) if data.key() == WITHDRAW_STEER_KEY => {
                let mut req: WithdrawSteer = serde_json::from_value(data.data().clone())
                    .map_err(|error| AgentError::fault("InputQueue", error.to_string()))?;
                if req.steer.blocks.is_empty()
                    && let Some((withdrawn_id, blocks)) = prev_withdrawn
                    && withdrawn_id == req.input_id
                {
                    req.steer.blocks = blocks;
                }
                vec![Decision::EmitSteer {
                    replacement_id: req.replacement_id,
                    steer: req.steer,
                }]
            }
            _ => Vec::new(),
        })
    }
    /// Releases one input. One that drives a turn while none runs makes a
    /// turn about to start.
    fn release(&mut self, id: &str) -> Vec<Decision> {
        let Some(entry) = self.entries.iter_mut().find(|entry| entry.id == id) else {
            return Vec::new();
        };
        entry.released = true;
        if !self.turn_open && entry.mode != InputMode::Append {
            self.starting = true;
        }
        vec![Decision::Apply(entry.id.clone(), entry.mode)]
    }
}
/// Consumes `input/message` and decides by its mode when Loop may consume
/// it, writing `input/applied` with the mode then: steer and append inputs
/// at once; a queue input when no turn runs or is about to start,
/// otherwise after the turn ends, one per turn. Knows of turns only through `turn/start`,
/// `turn/end` and `stop/interrupt`; Loop decides how to consume what is
/// applied. Consumes `input/withdraw` in order and writes `input/deleted`
/// for an input it still holds unapplied.
pub struct InputQueue {
    state: Mutex<QueueState>,
    observable: Arc<StateCell<InputSnapshot>>,
    timeline: Arc<Timeline>,
    /// Answers to input commands, by the command event's sequence, until the
    /// caller collects them.
    waiters: Mutex<HashMap<u64, oneshot::Sender<(Withdrawal, Option<Arc<AgentEvent>>)>>>,
    /// Ends waits when this generation unloads.
    lifecycle: CancellationToken,
}
impl InputQueue {
    fn publish(&self, state: &QueueState) {
        self.observable.set(InputSnapshot {
            queued: state.entries.len(),
        });
    }
    /// Writes the decisions; returns the sequence of the last `input/deleted`
    /// and any replacement `input/message` written by a serialized withdraw-steer.
    fn write(&self, decisions: Vec<Decision>) -> Result<(Option<u64>, Option<Arc<AgentEvent>>)> {
        let mut deleted = None;
        let mut replacement_event = None;
        for decision in decisions {
            match decision {
                Decision::Apply(input_id, mode) => {
                    self.timeline.append(
                        EventKind::InputApplied(InputAppliedData {
                            input_id,
                            mode: Some(mode),
                        })
                        .into(),
                    )?;
                }
                Decision::Delete(input_id) => {
                    let event = self
                        .timeline
                        .append(EventKind::InputDeleted(InputDeletedData { input_id }).into())?;
                    deleted = Some(event.sequence);
                }
                Decision::Replace(edit, position) => {
                    let mut replacement =
                        EventDraft::new(EventKind::InputMessage(edit.replacement))
                            .with_id(edit.replacement_id);
                    replacement.tags = Some(vec![format!("{QUEUE_POSITION_TAG}{position}")]);
                    let result = EventKind::InputDeleted(InputDeletedData {
                        input_id: edit.input_id,
                    });
                    let events = self
                        .timeline
                        .append_batch_registered(vec![replacement, result.into()], |_| Ok(()))?;
                    deleted = Some(events[1].sequence);
                }
                Decision::EmitSteer {
                    replacement_id,
                    steer,
                } => {
                    let steer_draft =
                        EventDraft::new(EventKind::InputMessage(steer)).with_id(replacement_id);
                    let event = self.timeline.append(steer_draft)?;
                    replacement_event = Some(event);
                }
            }
        }
        Ok((deleted, replacement_event))
    }
    /// Replays the same decisions; those the previous generation made but
    /// did not write before it stopped are written now.
    fn rebuild(&self, events: &[Arc<AgentEvent>]) -> Result<()> {
        let owed = {
            let mut state = self.state.lock().unwrap();
            let mut decided = Vec::new();
            let mut written = HashSet::new();
            let mut written_messages = HashSet::new();
            for event in events {
                match &event.kind {
                    EventKind::InputApplied(data) => {
                        written.insert(data.input_id.clone());
                    }
                    EventKind::InputDeleted(data) => {
                        written.insert(data.input_id.clone());
                    }
                    EventKind::InputMessage(_) => {
                        written_messages.insert(event.id.clone());
                    }
                    _ => {}
                }
                decided.extend(state.step(event)?);
            }
            self.publish(&state);
            decided
                .into_iter()
                .filter(|decision| match decision {
                    Decision::EmitSteer { replacement_id, .. } => {
                        !written_messages.contains(replacement_id)
                    }
                    _ => !written.contains(decision.input_id()),
                })
                .filter(|decision| match decision {
                    Decision::Apply(id, _) => state.entries.iter().any(|entry| entry.id == *id),
                    Decision::Delete(_)
                    | Decision::Replace(..)
                    | Decision::EmitSteer { .. } => true,
                })
                .collect::<Vec<_>>()
        };
        self.write(owed)?;
        Ok(())
    }
    fn on_event(&self, event: Arc<AgentEvent>) -> Result<()> {
        let decisions = {
            let mut state = self.state.lock().unwrap();
            let decisions = state.step(&event)?;
            self.publish(&state);
            decisions
        };
        let edit_rollback = decisions.iter().find_map(|decision| match decision {
            Decision::Replace(edit, _) => {
                Some((edit.replacement_id.clone(), edit.input_id.clone()))
            }
            _ => None,
        });
        let (deleted, replacement_event) = match self.write(decisions) {
            Ok(outcome) => outcome,
            Err(error) => {
                if let Some((replacement_id, original_id)) = edit_rollback {
                    let mut state = self.state.lock().unwrap();
                    if let Some(entry) = state
                        .entries
                        .iter_mut()
                        .find(|entry| entry.id == replacement_id)
                    {
                        entry.id = original_id;
                    }
                    self.publish(&state);
                }
                return Err(error);
            }
        };
        if matches!(event.kind, EventKind::InputWithdraw(_))
            || event.kind.key() == EDIT_KEY
            || event.kind.key() == WITHDRAW_STEER_KEY
        {
            let answer = match deleted {
                Some(sequence) => Withdrawal::Deleted { sequence },
                None => Withdrawal::NotHeld,
            };
            if let Some(waiter) = self.waiters.lock().unwrap().remove(&event.sequence) {
                let _ = waiter.send((answer, replacement_event));
            }
        }
        Ok(())
    }
    /// Withdraws an input by its `input_id` and replies with this queue's
    /// decision for the command. With `steer`, the `input/withdraw` and the
    /// serialized `withdraw-steer` extension are one atomic batch so held-block
    /// inheritance happens in `QueueState::step` only when the withdrawal
    /// actually succeeded.
    pub async fn withdraw(
        &self,
        command: InputWithdrawData,
        steer: Option<InputMessageData>,
    ) -> Result<(Withdrawal, Option<Arc<AgentEvent>>)> {
        command
            .validate_external()
            .map_err(|reason| AgentError::InvalidInput(reason.into()))?;
        let input_id = command.input_id.clone();
        let mut drafts = vec![EventKind::InputWithdraw(command).into()];
        if let Some(input) = steer {
            if input.mode != Some(InputMode::Steer) {
                return Err(AgentError::InvalidInput(
                    "a replacement input must be Steer".into(),
                ));
            }
            input
                .validate()
                .map_err(|reason| AgentError::InvalidInput(reason.into()))?;
            let replacement_id = uuid::Uuid::new_v4().to_string();
            let data = serde_json::to_value(WithdrawSteer {
                input_id,
                replacement_id,
                steer: input,
            })
            .map_err(|error| AgentError::fault("InputQueue", error.to_string()))?;
            let ext = ExtensionEvent::new(EDIT_DOMAIN, WITHDRAW_STEER_NAME, data)
                .map_err(|error| AgentError::fault("InputQueue", error))?;
            drafts.push(EventKind::Extension(ext).into());
        }
        let has_steer = drafts.len() > 1;
        let (w_tx, w_rx) = oneshot::channel();
        let (s_tx, s_rx) = if has_steer {
            let (tx, rx) = oneshot::channel();
            (Some(tx), Some(rx))
        } else {
            (None, None)
        };
        let mut registered: Vec<u64> = Vec::new();
        let events = match self.timeline.append_batch_registered(drafts, |events| {
            let mut waiters = self.waiters.lock().unwrap();
            waiters.insert(events[0].sequence, w_tx);
            registered.push(events[0].sequence);
            if let Some(tx) = s_tx {
                waiters.insert(events[1].sequence, tx);
                registered.push(events[1].sequence);
            }
            Ok(())
        }) {
            Ok(events) => events,
            Err(error) => {
                let mut waiters = self.waiters.lock().unwrap();
                for seq in registered {
                    waiters.remove(&seq);
                }
                return Err(error);
            }
        };
        let (answer, _) = self.wait_for_answer(events[0].sequence, w_rx).await?;
        let replacement = if let Some(rx) = s_rx {
            self.wait_for_answer(events[1].sequence, rx).await?.1
        } else {
            None
        };
        Ok((answer, replacement))
    }

    async fn edit(
        &self,
        input_id: String,
        replacement: InputMessageData,
    ) -> Result<(Withdrawal, String)> {
        replacement
            .validate()
            .map_err(|reason| AgentError::InvalidInput(reason.into()))?;
        let replacement_id = uuid::Uuid::new_v4().to_string();
        let data = serde_json::to_value(Edit {
            input_id,
            replacement_id: replacement_id.clone(),
            replacement,
        })
        .map_err(|error| AgentError::fault("InputQueue", error.to_string()))?;
        let command = ExtensionEvent::new(EDIT_DOMAIN, EDIT_NAME, data)
            .map_err(|error| AgentError::fault("InputQueue", error))?;
        let (sender, receiver) = oneshot::channel();
        let mut registered = None;
        let event =
            match self
                .timeline
                .append_registered(EventKind::Extension(command).into(), |event| {
                    self.waiters.lock().unwrap().insert(event.sequence, sender);
                    registered = Some(event.sequence);
                    Ok(())
                }) {
                Ok(event) => event,
                Err(error) => {
                    if let Some(sequence) = registered {
                        self.waiters.lock().unwrap().remove(&sequence);
                    }
                    return Err(error);
                }
            };
        let (outcome, _) = self.wait_for_answer(event.sequence, receiver).await?;
        Ok((outcome, replacement_id))
    }

    async fn wait_for_answer(
        &self,
        sequence: u64,
        receiver: oneshot::Receiver<(Withdrawal, Option<Arc<AgentEvent>>)>,
    ) -> Result<(Withdrawal, Option<Arc<AgentEvent>>)> {
        struct Cleanup<'a> {
            queue: &'a InputQueue,
            sequence: u64,
        }
        impl Drop for Cleanup<'_> {
            fn drop(&mut self) {
                self.queue.waiters.lock().unwrap().remove(&self.sequence);
            }
        }
        let _cleanup = Cleanup {
            queue: self,
            sequence,
        };
        tokio::select! {
            biased;
            answer = receiver => answer.map_err(|_| AgentError::Reloading("InputQueue".into())),
            _ = self.lifecycle.cancelled() => {
                Err(AgentError::Reloading("InputQueue".into()))
            }
        }
    }
}
pub struct InputQueuePlugin {
    state: Key<StateCell<InputSnapshot>>,
    queue: Key<InputQueue>,
    timeline: Key<Timeline>,
    dispatcher: Key<Dispatcher>,
}
impl InputQueuePlugin {
    pub fn new(names: &Names<'_>) -> std::result::Result<Self, Error> {
        Ok(Self {
            state: names.state_cell()?,
            queue: names.key()?,
            timeline: names.key()?,
            dispatcher: names.key()?,
        })
    }
}
impl DynPlugin for InputQueuePlugin {
    fn name(&self) -> &str {
        "InputQueue"
    }
    fn injects(&self) -> Vec<TypeKey> {
        vec![self.timeline.erase(), self.dispatcher.erase()]
    }
    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        Box::pin(async move {
            let timeline = ctx.require_at(&self.timeline)?;
            let dispatcher = ctx.require_at(&self.dispatcher)?;
            let queue = Arc::new(InputQueue {
                state: Mutex::new(QueueState::default()),
                observable: Arc::new(StateCell::new(InputSnapshot::default())),
                timeline,
                waiters: Mutex::new(HashMap::new()),
                lifecycle: ctx.cancellation_token(),
            });
            let owner = queue.clone();
            let read = queue.clone();
            let read_timeline = queue.timeline.clone();
            dispatcher
                .consume(
                    ctx,
                    "InputQueue".into(),
                    [
                        "input/message",
                        "input/consumed",
                        "input/withdraw",
                        EDIT_KEY,
                        WITHDRAW_STEER_KEY,
                        "turn/start",
                        "turn/end",
                        "stop/interrupt",
                    ]
                    .map(String::from)
                    .to_vec(),
                    Arc::new(move || {
                        let read = read.clone();
                        let timeline = read_timeline.clone();
                        Box::pin(async move {
                            let reply = rebuild_facts(
                                &timeline,
                                &[
                                    "input/message",
                                    "input/consumed",
                                    "input/withdraw",
                                    EDIT_KEY,
                                    WITHDRAW_STEER_KEY,
                                    "input/applied",
                                    "input/deleted",
                                    "turn/start",
                                    "turn/end",
                                    "stop/interrupt",
                                ],
                            )
                            .await?;
                            read.rebuild(&reply.events)?;
                            Ok(reply.through)
                        })
                    }),
                    Arc::new(move |event| {
                        let owner = owner.clone();
                        Box::pin(async move { owner.on_event(Arc::new(event)) })
                    }),
                )
                .await?;
            ctx.provide_at(self.state.clone(), queue.observable.clone())?;
            ctx.provide_at(self.queue.clone(), queue)?;
            Ok(Effect::Done)
        })
    }
}

/// The Session method namespace InputQueue provides through `sessionMethods`.
pub const INPUT_METHODS: &str = "session.input";

/// The operator-input entry that asks the submit checks (Hooks A.6.2).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SubmitEntry {
    /// Rpc `session.submit`.
    Submit,
    /// Rpc `session.branch_create`, whose prompt becomes the branch's first
    /// input.
    Branch,
    /// `session.input.withdraw` with `steer`.
    Steer,
}
impl SubmitEntry {
    pub fn name(self) -> &'static str {
        match self {
            Self::Submit => "submit",
            Self::Branch => "branch",
            Self::Steer => "steer",
        }
    }
}

/// The input an entry is about to write, as its checks see it (Hooks A.6.2).
#[derive(Clone, Debug)]
pub struct SubmitCheckRequest {
    pub entry: SubmitEntry,
    pub branch_id: String,
    /// The operator's own content; `session.branch_create` passes the prompt.
    pub user: Option<UserInput>,
    pub mode: InputMode,
}

/// What one check decided for the input (Hooks A.6.2).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SubmitCheckReply {
    /// The input may be written; these contexts go after the operator's own
    /// content, in name order.
    Proceed { blocks: Vec<String> },
    /// The input must not be written; the message is the caller's error.
    Block { message: String },
}

/// A check of operator input, registered with [`SubmitChecks`] by the part
/// that answers it. An error is no opinion and counts as proceed.
pub trait CheckSubmission: Send + Sync + 'static {
    fn check(
        &self,
        request: SubmitCheckRequest,
        cancel: CancellationToken,
    ) -> HostFuture<'_, SubmitCheckReply>;
}

/// The entry's own call was interrupted; the input must not be written.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CheckInterrupted;

/// The Session table of submit checks (Hooks A.6.2), provided by InputQueue's
/// Session part. Session parts register checks with it while they run, and
/// the operator-input entries call them before writing anything. No check is
/// registered unless a part registers one, and then the entries write
/// unchecked.
#[derive(Default)]
pub struct SubmitChecks {
    checks: Arc<Registrations<Arc<dyn CheckSubmission>>>,
}
impl SubmitChecks {
    /// Registers `check` under `name` on behalf of the part that owns `ctx`,
    /// until that part unloads. A second check of the same name fails.
    pub fn register(
        &self,
        ctx: &Ctx,
        name: &str,
        check: Arc<dyn CheckSubmission>,
    ) -> std::result::Result<(), Error> {
        self.checks.register(ctx, name, check).map(|_| ())
    }

    /// Calls each registered check in name order. The first block in name
    /// order is the answer; otherwise every check's blocks are returned in
    /// name order. `Err` means the entry's own call was interrupted while a
    /// check ran, and nothing may be written.
    pub async fn check(
        &self,
        request: &SubmitCheckRequest,
        cancel: &CancellationToken,
    ) -> std::result::Result<SubmitCheckReply, CheckInterrupted> {
        let mut blocks = Vec::new();
        for registration in self.checks.all() {
            if cancel.is_cancelled() {
                return Err(CheckInterrupted);
            }
            match registration
                .value
                .check(request.clone(), cancel.clone())
                .await
            {
                Ok(SubmitCheckReply::Proceed { blocks: added }) => blocks.extend(added),
                Ok(SubmitCheckReply::Block { message }) => {
                    return Ok(SubmitCheckReply::Block { message });
                }
                Err(_) if cancel.is_cancelled() => return Err(CheckInterrupted),
                Err(_) => {}
            }
        }
        if cancel.is_cancelled() {
            return Err(CheckInterrupted);
        }
        Ok(SubmitCheckReply::Proceed { blocks })
    }
}

/// Appends the checks' contexts after the operator's own content (Hooks
/// A.6.2); an input with no user content takes none.
pub fn append_blocks(user: &mut Option<UserInput>, blocks: Vec<String>) {
    let Some(user) = user else {
        if !blocks.is_empty() {
            tracing::warn!("submit check contexts dropped: the input has no user content");
        }
        return;
    };
    user.content
        .extend(blocks.into_iter().map(|text| ContentBlock::Text { text }));
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct WithdrawParams {
    /// Read by Rpc to route the call; the provider already serves this Session.
    #[serde(rename = "sessionId")]
    _session_id: String,
    branch_id: String,
    input_id: String,
    #[serde(default)]
    reason: Option<String>,
    /// Re-submits the content as Steer in the same batch as the withdrawal.
    #[serde(default)]
    steer: Option<UserInput>,
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct EditParams {
    #[serde(rename = "sessionId")]
    _session_id: String,
    branch_id: String,
    input_id: String,
    user: UserInput,
}

async fn checked_replacement(
    checks: &SubmitChecks,
    mut request: SubmitCheckRequest,
    cancel: &CancellationToken,
) -> std::result::Result<InputMessageData, RpcError> {
    match checks.check(&request, cancel).await {
        Err(CheckInterrupted) => return Err(RpcError::interrupted()),
        Ok(SubmitCheckReply::Block { message }) => {
            return Err(RpcError::app(-32000, "input_blocked", message));
        }
        Ok(SubmitCheckReply::Proceed { blocks }) => append_blocks(&mut request.user, blocks),
    }
    Ok(InputMessageData {
        user: request.user,
        mode: Some(request.mode),
        ..Default::default()
    })
}

/// Serves `session.input` for every branch of its Session through
/// the branch's InputQueue, so Rpc names no owning service.
pub struct InputMethodsPlugin {
    tree: Key<TreeCommands>,
    methods: Key<SessionMethods>,
    checks: Key<SubmitChecks>,
}
impl InputMethodsPlugin {
    pub fn new(names: &Names<'_>) -> std::result::Result<Self, Error> {
        Ok(Self {
            tree: names.key()?,
            methods: names.key()?,
            checks: names.key()?,
        })
    }
}
impl DynPlugin for InputMethodsPlugin {
    fn name(&self) -> &str {
        "InputMethods"
    }
    fn injects(&self) -> Vec<TypeKey> {
        vec![self.tree.erase(), self.methods.erase()]
    }
    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        Box::pin(async move {
            let tree = ctx.require_at(&self.tree)?;
            let methods = ctx.require_at(&self.methods)?;
            let checks = Arc::new(SubmitChecks::default());
            ctx.provide_at(self.checks.clone(), checks.clone())?;
            methods.register(
                ctx,
                INPUT_METHODS,
                vec![
                    MethodDecl::new("session.input.withdraw", true, Interruption::Report),
                    MethodDecl::new("session.input.edit", true, Interruption::Report),
                ],
                Arc::new(move |method, value, cancel, _| {
                    let tree = tree.clone();
                    let checks = checks.clone();
                    Box::pin(async move {
                        if method == "session.input.edit" {
                            let p: EditParams = params(value)?;
                            if p.input_id.is_empty() {
                                return Err(RpcError::invalid("inputId must not be empty"));
                            }
                            let queue = tree.get(&p.branch_id)?.service::<InputQueue>()?;
                            let replacement = checked_replacement(
                                &checks,
                                SubmitCheckRequest {
                                    entry: SubmitEntry::Submit,
                                    branch_id: p.branch_id,
                                    user: Some(p.user),
                                    mode: InputMode::Queue,
                                },
                                &cancel,
                            ).await?;
                            let (outcome, replacement_id) =
                                queue.edit(p.input_id, replacement).await?;
                            return reply(match outcome {
                                Withdrawal::Deleted { sequence } => serde_json::json!({
                                    "status": "edited",
                                    "sequence": sequence,
                                    "inputId": replacement_id,
                                }),
                                Withdrawal::NotHeld => serde_json::json!({"status": "notHeld"}),
                            });
                        }
                        let p: WithdrawParams = params(value)?;
                        let queue = tree.get(&p.branch_id)?.service::<InputQueue>()?;
                        let steer = match p.steer {
                            Some(user) => Some(checked_replacement(
                                &checks,
                                SubmitCheckRequest {
                                    entry: SubmitEntry::Steer,
                                    branch_id: p.branch_id,
                                    user: Some(user),
                                    mode: InputMode::Steer,
                                },
                                &cancel,
                            ).await?),
                            None => None,
                        };
                        let (answer, replacement) = queue
                            .withdraw(
                                InputWithdrawData {
                                    input_id: p.input_id,
                                    reason: p.reason,
                                },
                                steer,
                            )
                            .await?;
                        let mut result = match answer {
                            Withdrawal::Deleted { sequence } => {
                                serde_json::json!({"status": "deleted", "sequence": sequence})
                            }
                            Withdrawal::NotHeld => serde_json::json!({"status": "notHeld"}),
                        };
                        if let Some(event) = replacement {
                            result["steer"] = serde_json::json!({"inputId": event.id, "sequence": event.sequence});
                        }
                        reply(result)
                    })
                }),
            )?;
            Ok(Effect::Done)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::HostError;
    use rutis::Plugin;
    use rutis::host::{CtxHost, FiberState, FiberView};
    use std::sync::Mutex;
    use tokio::sync::Notify;

    /// How a [`TestCheck`] answers; `Gate` records that it is running, then
    /// waits for the token it was handed and reports that the token fired.
    enum Answer {
        Proceed(Vec<String>),
        Block(String),
        Fail,
        Gate {
            entered: Arc<Notify>,
            /// Set once the check saw its own token cancelled.
            cancelled: Arc<Mutex<bool>>,
        },
    }

    /// One check: it records every call in its label, in call order, then
    /// answers as told.
    struct TestCheck {
        label: &'static str,
        log: Arc<Mutex<Vec<&'static str>>>,
        answer: Answer,
    }
    impl CheckSubmission for TestCheck {
        fn check(
            &self,
            _: SubmitCheckRequest,
            cancel: CancellationToken,
        ) -> HostFuture<'_, SubmitCheckReply> {
            self.log.lock().unwrap().push(self.label);
            match &self.answer {
                Answer::Proceed(blocks) => {
                    let blocks = blocks.clone();
                    Box::pin(async move { Ok(SubmitCheckReply::Proceed { blocks }) })
                }
                Answer::Block(message) => {
                    let message = message.clone();
                    Box::pin(async move { Ok(SubmitCheckReply::Block { message }) })
                }
                Answer::Fail => Box::pin(async move { Err(HostError::failed("the check failed")) }),
                Answer::Gate { entered, cancelled } => {
                    let (entered, cancelled) = (entered.clone(), cancelled.clone());
                    Box::pin(async move {
                        entered.notify_one();
                        cancel.cancelled().await;
                        *cancelled.lock().unwrap() = true;
                        Err(HostError::failed("cancelled while running"))
                    })
                }
            }
        }
    }

    fn request() -> SubmitCheckRequest {
        SubmitCheckRequest {
            entry: SubmitEntry::Submit,
            branch_id: "main".into(),
            user: None,
            mode: InputMode::Queue,
        }
    }

    fn check(
        log: &Arc<Mutex<Vec<&'static str>>>,
        label: &'static str,
        answer: Answer,
    ) -> Arc<dyn CheckSubmission> {
        Arc::new(TestCheck {
            label,
            log: log.clone(),
            answer,
        })
    }
    fn proceed(blocks: &[&str]) -> Answer {
        Answer::Proceed(blocks.iter().map(|block| (*block).to_owned()).collect())
    }

    /// A part that registers its checks on apply, as an owner does.
    struct ChecksPart {
        checks: Arc<SubmitChecks>,
        entries: Vec<(&'static str, Arc<dyn CheckSubmission>)>,
    }
    impl Plugin for ChecksPart {
        type Deps = ();
        fn name(&self) -> &str {
            "TestSubmitChecks"
        }
        async fn apply(&self, ctx: &Ctx, (): Self::Deps) -> rutis::Result {
            for (name, check) in &self.entries {
                self.checks.register(ctx, name, check.clone())?;
            }
            Ok(())
        }
    }

    async fn mount(
        root: &Ctx,
        checks: &Arc<SubmitChecks>,
        entries: Vec<(&'static str, Arc<dyn CheckSubmission>)>,
    ) -> FiberView {
        let part = root.plugin(ChecksPart {
            checks: checks.clone(),
            entries,
        });
        (&part).await.unwrap();
        assert_eq!(part.state().state, FiberState::Active);
        part
    }

    /// A.6.2: the checks run in name order; the first block answers and the
    /// checks after it are not called.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn checks_run_in_name_order_and_the_first_block_answers() {
        let root = Ctx::root().unwrap();
        let checks = Arc::new(SubmitChecks::default());
        let log = Arc::new(Mutex::new(Vec::new()));
        let part = mount(
            &root,
            &checks,
            vec![
                ("zeta", check(&log, "zeta", proceed(&["z"]))),
                (
                    "alpha",
                    check(&log, "alpha", Answer::Block("no prompts".into())),
                ),
                ("mid", check(&log, "mid", proceed(&["m"]))),
            ],
        )
        .await;
        assert_eq!(
            checks.check(&request(), &CancellationToken::new()).await,
            Ok(SubmitCheckReply::Block {
                message: "no prompts".into()
            })
        );
        assert_eq!(*log.lock().unwrap(), ["alpha"]);
        part.shutdown().await.unwrap();
        root.shutdown().await.unwrap();
    }

    /// A.6.2: without a block every check's contexts come back, in name
    /// order, and every check is called.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn proceeding_checks_add_their_blocks_in_name_order() {
        let root = Ctx::root().unwrap();
        let checks = Arc::new(SubmitChecks::default());
        let log = Arc::new(Mutex::new(Vec::new()));
        let part = mount(
            &root,
            &checks,
            vec![
                ("zeta", check(&log, "zeta", proceed(&["3"]))),
                ("alpha", check(&log, "alpha", proceed(&["1"]))),
                ("mid", check(&log, "mid", proceed(&["2"]))),
            ],
        )
        .await;
        assert_eq!(
            checks.check(&request(), &CancellationToken::new()).await,
            Ok(SubmitCheckReply::Proceed {
                blocks: vec!["1".into(), "2".into(), "3".into()]
            })
        );
        assert_eq!(*log.lock().unwrap(), ["alpha", "mid", "zeta"]);
        part.shutdown().await.unwrap();
        root.shutdown().await.unwrap();
    }

    /// A.6.2: a check that fails is no opinion; the other checks still run
    /// and the entry proceeds.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_check_that_fails_counts_as_proceed() {
        let root = Ctx::root().unwrap();
        let checks = Arc::new(SubmitChecks::default());
        let log = Arc::new(Mutex::new(Vec::new()));
        let part = mount(
            &root,
            &checks,
            vec![
                ("alpha", check(&log, "alpha", Answer::Fail)),
                ("beta", check(&log, "beta", proceed(&["b"]))),
            ],
        )
        .await;
        assert_eq!(
            checks.check(&request(), &CancellationToken::new()).await,
            Ok(SubmitCheckReply::Proceed {
                blocks: vec!["b".into()]
            })
        );
        assert_eq!(*log.lock().unwrap(), ["alpha", "beta"]);
        part.shutdown().await.unwrap();
        root.shutdown().await.unwrap();
    }

    /// A.6.2: a call already interrupted runs no check and reports it.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_interrupted_call_runs_no_check() {
        let root = Ctx::root().unwrap();
        let checks = Arc::new(SubmitChecks::default());
        let log = Arc::new(Mutex::new(Vec::new()));
        let part = mount(
            &root,
            &checks,
            vec![("alpha", check(&log, "alpha", proceed(&[])))],
        )
        .await;
        let cancel = CancellationToken::new();
        cancel.cancel();
        assert_eq!(
            checks.check(&request(), &cancel).await,
            Err(CheckInterrupted)
        );
        assert!(log.lock().unwrap().is_empty());
        part.shutdown().await.unwrap();
        root.shutdown().await.unwrap();
    }

    /// A.6.2: interrupting the call while a check runs reaches the check
    /// through its token, stops it and reports the interruption instead of a
    /// proceed.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_interrupted_call_stops_a_running_check() {
        let root = Ctx::root().unwrap();
        let checks = Arc::new(SubmitChecks::default());
        let log = Arc::new(Mutex::new(Vec::new()));
        let entered = Arc::new(Notify::new());
        let cancelled = Arc::new(Mutex::new(false));
        let part = mount(
            &root,
            &checks,
            vec![(
                "alpha",
                check(
                    &log,
                    "alpha",
                    Answer::Gate {
                        entered: entered.clone(),
                        cancelled: cancelled.clone(),
                    },
                ),
            )],
        )
        .await;
        let cancel = CancellationToken::new();
        let running = tokio::spawn({
            let checks = checks.clone();
            let cancel = cancel.clone();
            async move { checks.check(&request(), &cancel).await }
        });
        entered.notified().await;
        cancel.cancel();
        let outcome = tokio::time::timeout(std::time::Duration::from_secs(5), running)
            .await
            .expect("the interrupted call did not return");
        assert_eq!(outcome.unwrap(), Err(CheckInterrupted));
        assert!(
            *cancelled.lock().unwrap(),
            "the check did not see its token cancelled"
        );
        part.shutdown().await.unwrap();
        root.shutdown().await.unwrap();
    }

    /// A.6.2: a name belongs to one check; a second registration of the same
    /// name fails, and the name is free once that part unloads.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_second_check_under_a_name_fails_until_its_part_unloads() {
        struct DuplicatePart {
            checks: Arc<SubmitChecks>,
            second: Arc<Mutex<Option<bool>>>,
        }
        impl Plugin for DuplicatePart {
            type Deps = ();
            fn name(&self) -> &str {
                "DuplicateChecks"
            }
            async fn apply(&self, ctx: &Ctx, (): Self::Deps) -> rutis::Result {
                let check: Arc<dyn CheckSubmission> = Arc::new(TestCheck {
                    label: "dup",
                    log: Arc::new(Mutex::new(Vec::new())),
                    answer: proceed(&[]),
                });
                self.checks.register(ctx, "dup", check.clone())?;
                *self.second.lock().unwrap() =
                    Some(self.checks.register(ctx, "dup", check).is_err());
                Ok(())
            }
        }
        let root = Ctx::root().unwrap();
        let checks = Arc::new(SubmitChecks::default());
        let second = Arc::new(Mutex::new(None));
        let part = root.plugin(DuplicatePart {
            checks: checks.clone(),
            second: second.clone(),
        });
        (&part).await.unwrap();
        assert_eq!(
            *second.lock().unwrap(),
            Some(true),
            "a second duplicate name registered"
        );
        part.shutdown().await.unwrap();

        // The unloaded part's registration is withdrawn, so the name is free.
        let log = Arc::new(Mutex::new(Vec::new()));
        let again = mount(
            &root,
            &checks,
            vec![("dup", check(&log, "dup", proceed(&[])))],
        )
        .await;
        assert_eq!(
            checks.check(&request(), &CancellationToken::new()).await,
            Ok(SubmitCheckReply::Proceed { blocks: Vec::new() })
        );
        assert_eq!(*log.lock().unwrap(), ["dup"]);
        again.shutdown().await.unwrap();
        root.shutdown().await.unwrap();
    }

    /// A.6.2: unloading the registering part withdraws its checks; the entry
    /// then writes unchecked.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_unloaded_part_withdraws_its_checks() {
        let root = Ctx::root().unwrap();
        let checks = Arc::new(SubmitChecks::default());
        let log = Arc::new(Mutex::new(Vec::new()));
        let part = mount(
            &root,
            &checks,
            vec![(
                "alpha",
                check(&log, "alpha", Answer::Block("no prompts".into())),
            )],
        )
        .await;
        assert_eq!(
            checks.check(&request(), &CancellationToken::new()).await,
            Ok(SubmitCheckReply::Block {
                message: "no prompts".into()
            })
        );
        part.shutdown().await.unwrap();
        assert_eq!(
            checks.check(&request(), &CancellationToken::new()).await,
            Ok(SubmitCheckReply::Proceed { blocks: Vec::new() })
        );
        assert_eq!(
            *log.lock().unwrap(),
            ["alpha"],
            "the withdrawn check still ran"
        );
        root.shutdown().await.unwrap();
    }
}
