//! BackgroundExec: this branch's detached `exec` commands, see
//! `docs/architecture/rust-agent/plugins/WorkspaceTools.md#backgroundexec` and the detached
//! work contract of `event-driven-flows.md` §3. The capability owns the task
//! table, writes `exec/started` / `exec/ended`, and wakes the branch at the
//! dispatch of every `exec/ended` that is not `cancelled`. Each running task
//! holds its Session (`SessionLifecycle::take_hold`) until its `exec/ended` is
//! appended, so an idle unload never ends it (idle unload §5, R2).
use super::exec::{ExecProcess, Output, recovered_result};
use crate::{
    context_block,
    prompt_guide::{GuideEntries, GuideEntry, GuideScope},
};
use lacus_agent_runtime::{
    AgentError, Dispatcher, Names, SessionLifecycle, Timeline, TimelineIdentity, rebuild_facts,
};
use lacus_agent_types::*;
use rutis::Ctx;
use rutis::host::{BoxFuture, CtxHost, DynPlugin, Effect, Key, TypeKey};
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{Arc, Mutex},
};
use tokio::sync::watch;
use tokio_util::{sync::CancellationToken, task::TaskTracker};

pub struct StartRequest {
    pub turn_id: String,
    pub request_id: String,
    pub call_id: String,
    /// Proposed id; a `before` hook may rewrite it, the final one is returned.
    pub task_id: String,
    pub description: String,
    pub output_path: String,
    pub file_reads: Option<(Arc<super::FileReads>, PathBuf)>,
    pub detect_interactive_stall: bool,
}

#[derive(Debug)]
pub enum StartError {
    /// The branch or Session is closing, or this instance is unloading.
    Closing,
    /// `exec/started` was not written.
    Timeline(AgentError),
    /// Rejected handover could not confirm process-tree termination.
    Termination(Box<ToolResult>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TaskError {
    /// No matching task or live output on this branch.
    Unknown,
    /// This instance was unloaded.
    Closed,
    /// The caller cancelled while waiting for the task to end.
    Cancelled,
}

struct Task {
    description: String,
    cancel: CancellationToken,
    output: Option<Arc<Output>>,
    /// The dispatched `exec/ended`, once its wake decision is done.
    ended: watch::Sender<Option<ExecEndedData>>,
}
impl Task {
    fn new(description: String, cancel: CancellationToken, output: Option<Arc<Output>>) -> Self {
        Self {
            description,
            cancel,
            output,
            ended: watch::Sender::new(None),
        }
    }
}

struct State {
    /// Rejects new starts.
    closing: bool,
    closed: bool,
    /// Branch-scoped lifecycle token (child of `BackgroundExec::unload`),
    /// refreshed when a closed branch is resumed via `branch/resume`.
    lifecycle: CancellationToken,
    tasks: HashMap<String, Task>,
    /// The commands calls still wait on, by call id.
    calls: HashMap<String, Waiting>,
}

impl State {
    fn new(unload: &CancellationToken) -> Self {
        Self {
            closing: false,
            closed: false,
            lifecycle: unload.child_token(),
            tasks: HashMap::new(),
            calls: HashMap::new(),
        }
    }
}

/// A command a call still waits on: its capture, and the signal that moves it
/// to the background when the call may hand it over.
struct Waiting {
    output: Arc<Output>,
    moved: Option<CancellationToken>,
}

/// A command's call waits on it: its capture stays readable by call id.
pub(super) struct Foreground {
    exec: Arc<BackgroundExec>,
    call_id: String,
    output: Arc<Output>,
    /// Cancelled when the operator moves the command to the background.
    pub(super) moved: CancellationToken,
}

impl Drop for Foreground {
    fn drop(&mut self) {
        let mut state = self.exec.state.lock().unwrap();
        if state
            .calls
            .get(&self.call_id)
            .is_some_and(|waiting| Arc::ptr_eq(&waiting.output, &self.output))
        {
            state.calls.remove(&self.call_id);
        }
    }
}

pub struct BackgroundExec {
    timeline: Arc<Timeline>,
    dispatcher: Arc<Dispatcher>,
    /// Gives each task its Session hold.
    session: Arc<SessionLifecycle>,
    /// Cancelled on plugin unload; branch-scoped tokens live in `State`.
    unload: CancellationToken,
    /// Supervising tasks, each holding one process until `exec/ended`.
    tasks: TaskTracker,
    state: Mutex<State>,
}

impl BackgroundExec {
    /// Records the task with `exec/started` and supervises `process`; on
    /// failure the process is terminated and reaped before returning.
    pub async fn start(
        self: &Arc<Self>,
        request: StartRequest,
        process: ExecProcess,
    ) -> Result<String, StartError> {
        #[cfg(feature = "testing")]
        testing::pause(&request.output_path).await;
        let _handover = self.tasks.token();
        let closing = self.unload.is_cancelled() || self.state.lock().unwrap().closing;
        let hold = if closing {
            None
        } else {
            self.session.take_hold()
        };
        let Some(hold) = hold else {
            process.abandon().await.map_err(StartError::Termination)?;
            return Err(StartError::Closing);
        };
        let description = request.description.clone();
        let mut registered = None;
        let mut task_cancel = None;
        let committed = self.timeline.append_registered(
            EventKind::ExecStarted(ExecStartedData {
                turn_id: request.turn_id,
                request_id: request.request_id,
                call_id: request.call_id,
                task_id: request.task_id,
                description: request.description,
                output_path: request.output_path,
            })
            .into(),
            |event| {
                let EventKind::ExecStarted(data) = &event.kind else {
                    unreachable!("exec/started kind is preserved")
                };
                let mut state = self.state.lock().unwrap();
                if state.closing || self.unload.is_cancelled() {
                    return Err(AgentError::Closed("BackgroundExec".into()));
                }
                let cancel = state.lifecycle.child_token();
                state.tasks.insert(
                    data.task_id.clone(),
                    Task::new(
                        description.clone(),
                        cancel.clone(),
                        Some(process.output.clone()),
                    ),
                );
                task_cancel = Some(cancel);
                registered = Some(data.task_id.clone());
                Ok(())
            },
        );
        let event = match committed {
            Ok(event) => event,
            Err(error) => {
                if let Some(task_id) = registered {
                    self.state.lock().unwrap().tasks.remove(&task_id);
                }
                process.abandon().await.map_err(StartError::Termination)?;
                return Err(if self.state.lock().unwrap().closing || self.unload.is_cancelled() {
                    StartError::Closing
                } else {
                    StartError::Timeline(error)
                });
            }
        };
        let cancel = task_cancel.expect("registered callback created task cancellation token");
        let EventKind::ExecStarted(data) = &event.kind else {
            unreachable!("exec/started kind is preserved")
        };
        let task_id = data.task_id.clone();
        let owner = self.clone();
        let supervised = task_id.clone();
        let file_reads = request.file_reads;
        let detect_interactive_stall = request.detect_interactive_stall;
        self.tasks.spawn(async move {
            let (status, result) = process
                .finish_background(&supervised, cancel, file_reads, detect_interactive_stall)
                .await;
            let mut ended = owner.timeline.append(
                EventKind::ExecEnded(ExecEndedData {
                    task_id: supervised.clone(),
                    status,
                    result,
                })
                .into(),
            );
            drop(hold);
            if let Ok(event) = &ended {
                let mut publication = owner.timeline.watch();
                let _ = publication
                    .wait_for(|(sequence, closed)| *sequence >= event.sequence || *closed)
                    .await;
                let published = publication.borrow().0;
                if published < event.sequence
                    && let Some(error) = owner.timeline.failure()
                {
                    ended = Err(error);
                }
            }
            let mut state = owner.state.lock().unwrap();
            if let Err(error) = ended {
                tracing::warn!(%error, task_id = supervised, "exec/ended was not written");
                state.tasks.remove(&supervised);
            } else if let Some(task) = state.tasks.get_mut(&supervised) {
                task.output = None;
            }
        });
        Ok(task_id)
    }

    /// Reads the live capture without reconstructing a resource from history.
    pub async fn output(&self, task_id: &str) -> Result<String, TaskError> {
        let output = {
            let state = self.state.lock().unwrap();
            if state.closed {
                return Err(TaskError::Closed);
            }
            state
                .tasks
                .get(task_id)
                .and_then(|task| task.output.clone())
                .ok_or(TaskError::Unknown)?
        };
        Ok(output.preview().await)
    }

    /// Lists the capture of a command its call waits on, for [`Self::call_output`]
    /// and, when `movable`, [`Self::move_call`], until the returned guard drops.
    pub(super) fn foreground(
        self: &Arc<Self>,
        call_id: &str,
        output: Arc<Output>,
        movable: bool,
    ) -> Foreground {
        let moved = CancellationToken::new();
        self.state.lock().unwrap().calls.insert(
            call_id.to_owned(),
            Waiting {
                output: output.clone(),
                moved: movable.then(|| moved.clone()),
            },
        );
        Foreground {
            exec: self.clone(),
            call_id: call_id.to_owned(),
            output,
            moved,
        }
    }

    /// Reads the live capture of a command its call still waits on, and
    /// whether the operator may move it to the background.
    pub async fn call_output(&self, call_id: &str) -> Result<(String, bool), TaskError> {
        let (output, movable) = {
            let state = self.state.lock().unwrap();
            if state.closed {
                return Err(TaskError::Closed);
            }
            let waiting = state.calls.get(call_id).ok_or(TaskError::Unknown)?;
            (waiting.output.clone(), waiting.moved.is_some())
        };
        Ok((output.preview().await, movable))
    }

    /// Moves a command its call still waits on to the background, as one that
    /// outran the wait moves: the call returns with the task it became.
    pub fn move_call(&self, call_id: &str) -> Result<(), TaskError> {
        let state = self.state.lock().unwrap();
        if state.closing || state.closed {
            return Err(TaskError::Closed);
        }
        state
            .calls
            .get(call_id)
            .and_then(|waiting| waiting.moved.as_ref())
            .ok_or(TaskError::Unknown)?
            .cancel();
        Ok(())
    }

    /// Stops a task: cancels it while running, so it ends `cancelled` and
    /// does not wake. Returns once its `exec/ended` is dispatched; a task that
    /// already ended keeps its result and its wake.
    pub async fn stop(&self, task_id: &str) -> Result<ExecEndedData, TaskError> {
        self.stop_cancelled(task_id, &CancellationToken::new())
            .await
    }

    /// [`Self::stop`] with a cancellation token that stops waiting for the
    /// terminal event without undoing the stop already requested.
    pub async fn stop_cancelled(
        &self,
        task_id: &str,
        cancel: &CancellationToken,
    ) -> Result<ExecEndedData, TaskError> {
        if self.dispatcher.failure().is_some() {
            return Err(TaskError::Closed);
        }
        let mut ended = {
            let mut state = self.state.lock().unwrap();
            if state.closed {
                return Err(TaskError::Closed);
            }
            let task = state.tasks.get_mut(task_id).ok_or(TaskError::Unknown)?;
            if let Some(done) = task.ended.borrow().clone() {
                return Ok(done);
            }
            task.cancel.cancel();
            task.ended.subscribe()
        };
        let mut dispatch = self.dispatcher.watch();
        tokio::select! {
            biased;
            () = cancel.cancelled() => Err(TaskError::Cancelled),
            _ = dispatch.wait_for(|state| state.failure.is_some()) => Err(TaskError::Closed),
            done = ended.wait_for(Option::is_some) => done
                .map(|done| done.clone().expect("waited for Some"))
                .map_err(|_| TaskError::Closed),
        }
    }

    fn consume(
        self: &Arc<Self>,
        event: Arc<AgentEvent>,
    ) -> BoxFuture<'static, lacus_agent_runtime::Result<()>> {
        match &event.kind {
            EventKind::StopInterrupt(data) if data.scope == InterruptScope::Branch => {
                let mut state = self.state.lock().unwrap();
                state.closing = true;
                state.lifecycle.cancel();
            }
            EventKind::BranchResume(_) => {
                let mut state = self.state.lock().unwrap();
                if !self.unload.is_cancelled() {
                    state.closing = false;
                    state.lifecycle = self.unload.child_token();
                }
            }
            EventKind::ExecEnded(data) => {
                let this = self.clone();
                let data = data.clone();
                return Box::pin(async move { this.ended(&event.id, data).await });
            }
            _ => {}
        }
        Box::pin(async { Ok(()) })
    }

    /// The wake of one dispatched `exec/ended`, decided by its status and
    /// position: every status but `cancelled` (a stop, branch close or
    /// unload) wakes, including the `failed` terminal a later generation
    /// wrote, unless the end comes after the branch-close interrupt.
    async fn ended(&self, event_id: &str, data: ExecEndedData) -> lacus_agent_runtime::Result<()> {
        let (name, done, closing) = {
            let state = self.state.lock().unwrap();
            let task = state.tasks.get(&data.task_id);
            (
                task.map_or_else(|| data.task_id.clone(), |task| task.description.clone()),
                task.map(|task| task.ended.clone()),
                state.closing,
            )
        };
        if wakes(&data)
            && !closing
            && let Err(error) = self.wake(event_id, &data, name).await
        {
            tracing::warn!(%error, task_id = data.task_id, "exec wake was not posted");
        }
        if let Some(done) = done {
            done.send_replace(Some(data));
        }
        Ok(())
    }

    /// One attempt from the dispatch handler; a failure is reposted by the
    /// next generation. A closing branch takes no more input.
    async fn wake(
        &self,
        event_id: &str,
        data: &ExecEndedData,
        name: String,
    ) -> lacus_agent_runtime::Result<()> {
        match self.timeline.append(wake_input(event_id, data, name)) {
            Err(AgentError::Closed(_)) => Ok(()),
            result => result.map(|_| ()),
        }
    }

    /// Pairs this branch's `exec/started` with `exec/ended`. An open task did
    /// not survive its owner: its `failed` terminal is written now and wakes
    /// when dispatched. Returns the waking `exec/ended` events that no input
    /// references yet: the previous generation stopped before posting them.
    fn rebuild(&self, events: &[Arc<AgentEvent>]) -> Vec<(String, ExecEndedData, String)> {
        let mut state = self.state.lock().unwrap();
        let mut open = vec![];
        let mut unposted: Vec<(String, ExecEndedData)> = vec![];
        let mut closing = false;
        for event in events {
            match &event.kind {
                EventKind::StopInterrupt(data) if data.scope == InterruptScope::Branch => {
                    closing = true;
                }
                EventKind::BranchResume(_) => {
                    closing = false;
                }
                EventKind::ExecStarted(data) => {
                    state.tasks.insert(
                        data.task_id.clone(),
                        Task::new(data.description.clone(), CancellationToken::new(), None),
                    );
                    open.push((data.task_id.clone(), data.output_path.clone()));
                }
                EventKind::ExecEnded(data) => {
                    open.retain(|(task_id, _)| *task_id != data.task_id);
                    if let Some(task) = state.tasks.get_mut(&data.task_id) {
                        task.ended.send_replace(Some(data.clone()));
                    }
                    if wakes(data) && !closing {
                        unposted.push((event.id.clone(), data.clone()));
                    }
                }
                EventKind::InputMessage(_) => {
                    if let Some(result) = tagged(event, WAKE_RESULT_TAG) {
                        unposted.retain(|(id, _)| id != result);
                    }
                }
                _ => {}
            }
        }
        state.closing = closing;
        if closing {
            state.lifecycle.cancel();
        } else {
            state.lifecycle = self.unload.child_token();
        }
        let unposted = unposted
            .into_iter()
            .map(|(id, data)| {
                let name = state
                    .tasks
                    .get(&data.task_id)
                    .map_or_else(|| data.task_id.clone(), |task| task.description.clone());
                (id, data, name)
            })
            .collect();
        for (task_id, output_path) in open {
            let written = self.timeline.append(
                EventKind::ExecEnded(ExecEndedData {
                    result: recovered_result(&task_id, &output_path),
                    task_id: task_id.clone(),
                    status: ExecStatus::Failed,
                })
                .into(),
            );
            if let Err(error) = written {
                tracing::warn!(%error, task_id, "recovery exec/ended was not written");
            }
        }
        unposted
    }

    /// Posts the wakes the previous generation lost, at load: like every
    /// input this capability produces, they are valid by construction.
    fn repost(&self, unposted: Vec<(String, ExecEndedData, String)>) {
        for (event_id, data, name) in unposted {
            if let Err(error) = self.timeline.append(wake_input(&event_id, &data, name)) {
                tracing::warn!(%error, task_id = data.task_id, "lost exec wake was not posted");
            }
        }
    }

    /// Unload (a reload, or the close of its branch or Session; an idle
    /// unload waits for the tasks): running tasks end cancelled after their
    /// trees are released.
    async fn unload(&self) {
        self.state.lock().unwrap().closing = true;
        self.unload.cancel();
        self.tasks.close();
        self.tasks.wait().await;
        let mut state = self.state.lock().unwrap();
        state.closed = true;
        state.tasks.clear();
    }
}

/// Tags of a wake input: the task it reports and the `exec/ended` it carries.
pub const WAKE_TASK_TAG: &str = "exec-wake-task:";
pub const WAKE_RESULT_TAG: &str = "exec-wake-result:";

pub(crate) fn tagged<'a>(event: &'a AgentEvent, prefix: &str) -> Option<&'a str> {
    event
        .tags
        .iter()
        .flatten()
        .find_map(|tag| tag.strip_prefix(prefix))
}

/// A Steer input whose notification carries the result preview.
pub(crate) fn wake_input(event_id: &str, data: &ExecEndedData, name: String) -> EventDraft {
    let preview: Vec<&str> = match &data.result.content {
        ToolContent::Text(text) => vec![text.as_str()],
        ToolContent::Blocks(blocks) => blocks
            .iter()
            .filter_map(|block| match block {
                ContentBlock::Text { text } => Some(text.as_str()),
                ContentBlock::Image { .. } => None,
            })
            .collect(),
    };
    let status = match data.status {
        ExecStatus::Completed => "completed",
        ExecStatus::Failed => "failed",
        ExecStatus::Cancelled => "cancelled",
    };
    let text = context_block::element(
        "lacus-notification",
        &[("source", "exec"), ("task", &data.task_id)],
        &format!(
            "Background command \"{}\" {status}.\nOutput preview:\n{}\nFull result: read tool, using the output path in the command result.",
            context_block::text(&name),
            context_block::preview(&preview),
        ),
    );
    let mut draft = EventDraft::from(EventKind::InputMessage(InputMessageData {
        blocks: vec![context_block::raw(text, None)],
        mode: Some(InputMode::Steer),
        ..Default::default()
    }));
    draft.tags = Some(vec![
        format!("{WAKE_TASK_TAG}{}", data.task_id),
        format!("{WAKE_RESULT_TAG}{event_id}"),
    ]);
    draft
}

/// A stop, branch close or unload ends a task `cancelled`; every other end
/// is a result the model should see.
pub(crate) fn wakes(data: &ExecEndedData) -> bool {
    data.status != ExecStatus::Cancelled
}

/// `<lacus-notification>`: work the model started has finished, failed or
/// been cancelled.
const EXEC_ENTRY: &str = r#"<lacus-notification source="exec" task="exec-7f2">: something you started has finished, failed or been cancelled, such as a background command. It is information, not a new request. The output preview belongs to that command. Use the read tool with its output path to read the full result. If the work it belongs to is no longer wanted, note the result and do not restart that work."#;

pub struct BackgroundExecPlugin {
    exec: Key<BackgroundExec>,
    timeline: Key<Timeline>,
    dispatcher: Key<Dispatcher>,
    session: Key<SessionLifecycle>,
    guide: Key<GuideEntries>,
    identity: Key<TimelineIdentity>,
}
impl BackgroundExecPlugin {
    pub fn new(names: &Names<'_>) -> rutis::Result<Self> {
        Ok(Self {
            exec: names.key()?,
            timeline: names.key()?,
            dispatcher: names.key()?,
            session: names.key()?,
            guide: names.key()?,
            identity: names.key()?,
        })
    }
}
impl DynPlugin for BackgroundExecPlugin {
    fn name(&self) -> &str {
        "BackgroundExec"
    }
    fn injects(&self) -> Vec<TypeKey> {
        vec![
            self.timeline.erase(),
            self.dispatcher.erase(),
            self.session.erase(),
            self.guide.erase(),
            self.identity.erase(),
        ]
    }
    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        Box::pin(async move {
            let timeline = ctx.require_at(&self.timeline)?;
            let dispatcher = ctx.require_at(&self.dispatcher)?;
            let session = ctx.require_at(&self.session)?;
            let guide = ctx.require_at(&self.guide)?;
            let identity = ctx.require_at(&self.identity)?;
            guide.register(
                ctx,
                GuideScope::Branch(identity.branch_id.clone()),
                GuideEntry {
                    markers: vec!["lacus-notification".into()],
                    order: 10,
                    text: EXEC_ENTRY.into(),
                },
            )?;
            let unload = CancellationToken::new();
            let service = Arc::new(BackgroundExec {
                timeline,
                dispatcher: dispatcher.clone(),
                session,
                state: Mutex::new(State::new(&unload)),
                unload,
                tasks: TaskTracker::new(),
            });
            let owner = service.clone();
            ctx.effect(move || async move {
                owner.unload().await;
                Ok(())
            })?;
            let consumer = service.clone();
            let read = service.clone();
            let read_timeline = service.timeline.clone();
            dispatcher
                .consume(
                    ctx,
                    "BackgroundExec".into(),
                    ["exec/ended", "stop/interrupt", "branch/resume"]
                        .map(String::from)
                        .to_vec(),
                    Arc::new(move || {
                        let read = read.clone();
                        let timeline = read_timeline.clone();
                        Box::pin(async move {
                            let reply = rebuild_facts(
                                &timeline,
                                &[
                                    "exec/started",
                                    "exec/ended",
                                    "stop/interrupt",
                                    "branch/resume",
                                    "input/message",
                                ],
                            )
                            .await?;
                            let unposted = read.rebuild(&reply.events);
                            read.repost(unposted);
                            Ok(reply.through)
                        })
                    }),
                    Arc::new(move |event| consumer.consume(Arc::new(event))),
                )
                .await?;
            ctx.provide_at(self.exec.clone(), service)?;
            Ok(Effect::Done)
        })
    }
}

/// Holds a task's start open for race flow tests. Feature `testing` only;
/// production builds have no hook.
#[cfg(feature = "testing")]
pub mod testing {
    use std::{
        path::{Path, PathBuf},
        sync::Mutex,
    };
    use tokio::sync::oneshot;

    type Hold = (PathBuf, oneshot::Sender<()>, oneshot::Receiver<()>);
    static HOLDS: Mutex<Vec<Hold>> = Mutex::new(Vec::new());

    /// Holds the next start whose output file is in `dir` until this is
    /// dropped: before the unload counts it, checks the branch or takes its
    /// Session hold.
    pub struct HeldStart {
        arrived: oneshot::Receiver<()>,
        _release: oneshot::Sender<()>,
    }
    impl HeldStart {
        /// Resolves once the held start has arrived.
        pub async fn arrived(&mut self) {
            let _ = (&mut self.arrived).await;
        }
    }

    pub fn hold_start(dir: &Path) -> HeldStart {
        let (arrive, arrived) = oneshot::channel();
        let (release, released) = oneshot::channel();
        HOLDS
            .lock()
            .unwrap()
            .push((dir.to_owned(), arrive, released));
        HeldStart {
            arrived,
            _release: release,
        }
    }

    pub(super) async fn pause(output_path: &str) {
        let hold = {
            let mut holds = HOLDS.lock().unwrap();
            let index = holds
                .iter()
                .position(|(dir, ..)| Path::new(output_path).starts_with(dir));
            index.map(|index| holds.swap_remove(index))
        };
        if let Some((_, arrive, released)) = hold {
            let _ = arrive.send(());
            let _ = released.await;
        }
    }
}
