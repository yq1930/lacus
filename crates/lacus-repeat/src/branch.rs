//! Repeat's branch part ([Repeat](../../../docs/design/plugins/Repeat.md) §4):
//! folds the branch's facts, keeps the Session loaded while a loop runs, and
//! writes each run once it is due and the branch is idle, and the loop's end
//! once it expires or a run it paces schedules no next one. It provides
//! [`RepeatLoop`], which the Session part reads for `schedule_wakeup` and the
//! `session.repeat.*` methods.

use crate::fold::{Decision, Fold};
use crate::text;
use lacus_agent_capabilities::timeline_tree::TreeCommands;
use lacus_agent_runtime::{
    AgentError, BoxFuture, BranchLifecycle, Dispatcher, Names, SessionHold, SessionLifecycle,
    Timeline, TimelineIdentity, TimelineQuery, TimelineQueryDirection, TimelineQueryOrderBy,
    TimelineQueryScope,
};
use lacus_agent_types::{AgentEvent, InputMessageData};
use rutis::Ctx;
use rutis::host::{CtxHost, DynPlugin, Effect, Key, TypeKey};
use std::{
    num::NonZeroU64,
    sync::{Arc, Mutex},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use tokio::sync::{Mutex as AsyncMutex, Notify, OwnedMutexGuard};
use tokio_util::{sync::CancellationToken, task::TaskTracker};

/// The facts the fold reads.
const KEYS: &[&str] = &[
    "branch/start",
    "session/forked",
    "input/message",
    "input/applied",
    "input/consumed",
    "input/deleted",
    "stop/interrupt",
    "turn/start",
    "turn/end",
];

/// Facts one page of the rebuild reads.
const PAGE: u64 = 256;
/// The longest the part sleeps before it looks at the clock again, so a
/// computer that slept does not delay a run by the time it slept.
const LOOK_AGAIN: Duration = Duration::from_secs(30);
/// How long a written input may take to come back before the part decides
/// again without it.
const WRITE_SETTLES: Duration = Duration::from_secs(60);
/// The pause after a write that failed.
const RETRY: Duration = Duration::from_secs(30);

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_millis() as u64)
}

/// The loop of one branch as the Session part needs it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Current {
    /// The interval in seconds; `None` when the model paces the loop.
    pub every: Option<u64>,
    /// The latest run's input while no turn has taken it.
    pub queued: Option<Queued>,
}

/// A run written that no turn has taken yet.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Queued {
    pub input_id: String,
    /// Whether it is the set itself, the loop's first run.
    pub set: bool,
}

/// A branch's loop, for `schedule_wakeup` and the `session.repeat.*`
/// methods.
pub struct RepeatLoop {
    owner: Arc<Owner>,
}

impl lacus_agent_runtime::PublicService for RepeatLoop {}

impl RepeatLoop {
    /// Holds the part's decisions while the user's stop is written: until
    /// the guard drops, the part writes no run and no end of its own, and a
    /// write it has under way finishes first. Without it, a run withdrawn
    /// for the stop would let the part decide from the queue's deletion
    /// before the stop lands.
    pub async fn hold(&self) -> OwnedMutexGuard<()> {
        self.owner.gate.clone().lock_owned().await
    }

    /// Makes the part wait for the fact at `sequence`, written for this loop
    /// by someone else, before it decides again, as it waits for its own.
    pub fn wrote(&self, sequence: u64) {
        let mut state = self.owner.state.lock().unwrap();
        if sequence > state.seen {
            let sequence = state
                .awaiting
                .map_or(sequence, |(awaited, _)| awaited.max(sequence));
            state.awaiting = Some((sequence, Instant::now() + WRITE_SETTLES));
        }
    }

    /// The loop in force on this branch, once its facts are read.
    pub fn current(&self) -> Option<Current> {
        let state = self.owner.state.lock().unwrap();
        state.fold.looped.as_ref().map(|looped| Current {
            every: looped.every,
            queued: (looped.run == crate::fold::RunState::Queued).then(|| Queued {
                input_id: looped.last_run_id.clone(),
                set: looped.runs == 1,
            }),
        })
    }
}

pub struct RepeatBranch {
    dispatcher: Key<Dispatcher>,
    timeline: Key<Timeline>,
    tree: Key<TreeCommands>,
    identity: Key<TimelineIdentity>,
    phase: Key<BranchLifecycle>,
    session: Key<SessionLifecycle>,
    repeat: Key<RepeatLoop>,
}

impl RepeatBranch {
    pub fn new(names: &Names<'_>) -> rutis::Result<Self> {
        Ok(Self {
            dispatcher: names.key()?,
            timeline: names.key()?,
            tree: names.key()?,
            identity: names.key()?,
            phase: names.key()?,
            session: names.key()?,
            repeat: names.key()?,
        })
    }
}

impl DynPlugin for RepeatBranch {
    fn name(&self) -> &str {
        crate::BRANCH_PART
    }
    fn injects(&self) -> Vec<TypeKey> {
        vec![
            self.dispatcher.erase(),
            self.timeline.erase(),
            self.tree.erase(),
            self.identity.erase(),
            self.phase.erase(),
            self.session.erase(),
        ]
    }
    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        Box::pin(async move {
            let dispatcher = ctx.require_at(&self.dispatcher)?;
            let identity = ctx.require_at(&self.identity)?;
            let phase = ctx.require_at(&self.phase)?;
            let owner = Arc::new(Owner {
                branch_id: identity.branch_id.clone(),
                timeline: ctx.require_at(&self.timeline)?,
                tree: ctx.require_at(&self.tree)?,
                phase: phase.clone(),
                session: ctx.require_at(&self.session)?,
                stop: CancellationToken::new(),
                tasks: TaskTracker::new(),
                changed: Notify::new(),
                gate: Arc::new(AsyncMutex::new(())),
                state: Mutex::new(State::default()),
            });
            let cleanup = owner.clone();
            ctx.effect(move || async move {
                cleanup.stop.cancel();
                cleanup.tasks.close();
                cleanup.tasks.wait().await;
                cleanup.state.lock().unwrap().hold = None;
                Ok(())
            })?;
            let closing = owner.clone();
            owner.tasks.spawn(async move {
                tokio::select! {
                    _ = phase.closing() => closing.stop.cancel(),
                    _ = closing.stop.cancelled() => {},
                }
            });
            let rebuilding = owner.clone();
            let consuming = owner.clone();
            dispatcher
                .consume(
                    ctx,
                    "Repeat".into(),
                    KEYS.iter().map(|key| (*key).to_owned()).collect(),
                    Arc::new(move || {
                        let owner = rebuilding.clone();
                        Box::pin(async move { owner.rebuild().await })
                    }),
                    Arc::new(move |event| {
                        consuming.ingest(&event);
                        Box::pin(async { Ok(()) })
                    }),
                )
                .await?;
            let running = owner.clone();
            owner.tasks.spawn(async move { running.run().await });
            ctx.provide_at(self.repeat.clone(), Arc::new(RepeatLoop { owner }))?;
            Ok(Effect::Done)
        })
    }
}

#[derive(Default)]
struct State {
    fold: Fold,
    /// The rebuild has read the branch's facts.
    live: bool,
    /// The highest sequence folded.
    seen: u64,
    /// An input this part wrote that has not come back yet, and until when
    /// the part waits for it.
    awaiting: Option<(u64, Instant)>,
    /// Keeps the Session loaded while a loop exists.
    hold: Option<SessionHold>,
}

struct Owner {
    branch_id: String,
    timeline: Arc<Timeline>,
    tree: Arc<TreeCommands>,
    phase: Arc<BranchLifecycle>,
    session: Arc<SessionLifecycle>,
    stop: CancellationToken,
    tasks: TaskTracker,
    /// Wakes the run loop when the fold changes.
    changed: Notify,
    /// Held while the part decides and writes, and by [`RepeatLoop::hold`].
    gate: Arc<AsyncMutex<()>>,
    state: Mutex<State>,
}

impl Owner {
    /// Folds this branch's facts through the cutoff of one read, unpublished
    /// tail included.
    async fn rebuild(self: &Arc<Self>) -> Result<u64, AgentError> {
        {
            let mut state = self.state.lock().unwrap();
            state.fold = Fold::default();
            state.live = false;
            state.seen = 0;
        }
        let mut from = None;
        let through = loop {
            let reply = self.timeline.query(page(from)).await?;
            {
                let mut state = self.state.lock().unwrap();
                for event in &reply.events {
                    state.fold.apply(event);
                    state.seen = state.seen.max(event.sequence);
                }
            }
            match reply.events.last().map(|event| event.sequence) {
                Some(last) if (reply.events.len() as u64) >= PAGE => from = Some(last + 1),
                _ => break reply.through,
            }
        };
        {
            let mut state = self.state.lock().unwrap();
            state.seen = state.seen.max(through);
            if state
                .awaiting
                .is_some_and(|(sequence, _)| state.seen >= sequence)
            {
                state.awaiting = None;
            }
            state.live = true;
        }
        self.changed.notify_one();
        Ok(through)
    }

    fn ingest(&self, event: &AgentEvent) {
        {
            let mut state = self.state.lock().unwrap();
            state.fold.apply(event);
            state.seen = state.seen.max(event.sequence);
            if state
                .awaiting
                .is_some_and(|(sequence, _)| event.sequence >= sequence)
            {
                state.awaiting = None;
            }
        }
        self.changed.notify_one();
    }

    /// Decides at each change and at each due time, while the branch lasts.
    async fn run(self: Arc<Self>) {
        let active = tokio::select! {
            biased;
            _ = self.stop.cancelled() => return,
            active = self.phase.activated() => active,
        };
        if !active {
            return;
        }
        loop {
            let notified = self.changed.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if self.stop.is_cancelled() {
                return;
            }
            let gate = tokio::select! {
                _ = self.stop.cancelled() => return,
                gate = self.gate.lock() => gate,
            };
            let decision = {
                let mut state = self.state.lock().unwrap();
                match (state.fold.looped.is_some(), state.hold.is_some()) {
                    (true, false) => state.hold = self.session.take_hold(),
                    (false, true) => state.hold = None,
                    _ => {}
                }
                if state
                    .awaiting
                    .is_some_and(|(_, until)| Instant::now() >= until)
                {
                    state.awaiting = None;
                }
                if !state.live || state.awaiting.is_some() {
                    Decision::Wait(None)
                } else {
                    state.fold.decide(now_ms())
                }
            };
            let input = match decision {
                Decision::Run { prompt, run, every } => {
                    text::run(&self.branch_id, &prompt, run, every)
                }
                Decision::End(end) => text::clear(&self.branch_id, end, ""),
                Decision::Wait(until) => {
                    drop(gate);
                    let pause = until.map_or(LOOK_AGAIN, |until| {
                        Duration::from_millis(until.saturating_sub(now_ms()).max(1)).min(LOOK_AGAIN)
                    });
                    tokio::select! {
                        _ = self.stop.cancelled() => return,
                        _ = &mut notified => {}
                        _ = tokio::time::sleep(pause) => {}
                    }
                    continue;
                }
            };
            let written = self.write(input).await;
            drop(gate);
            if !written {
                tokio::select! {
                    _ = self.stop.cancelled() => return,
                    _ = tokio::time::sleep(RETRY) => {}
                }
            }
        }
    }

    /// Writes one input and waits to decide again until it comes back;
    /// `false` when the write failed.
    async fn write(&self, input: InputMessageData) -> bool {
        match self.tree.input(self.branch_id.clone(), input).await {
            Ok(event) => {
                let mut state = self.state.lock().unwrap();
                if event.sequence > state.seen {
                    state.awaiting = Some((event.sequence, Instant::now() + WRITE_SETTLES));
                }
                true
            }
            Err(error) => {
                tracing::warn!(branch = %self.branch_id, %error, "Repeat write failed");
                false
            }
        }
    }
}

/// One page of this branch's facts Repeat reads, oldest first from `from`.
fn page(from: Option<u64>) -> TimelineQuery {
    TimelineQuery {
        omit_request_bodies: false,
        scope: TimelineQueryScope::Branch,
        from_event: None,
        from_sequence: from,
        order_by: TimelineQueryOrderBy::Sequence,
        direction: TimelineQueryDirection::Ascending,
        include_publishing: true,
        kinds: KEYS.iter().map(|key| (*key).to_owned()).collect(),
        flags: Vec::new(),
        event_id: None,
        predicate: None,
        limit: NonZeroU64::new(PAGE).expect("a page keeps at least one fact"),
        offset: 0,
    }
}
