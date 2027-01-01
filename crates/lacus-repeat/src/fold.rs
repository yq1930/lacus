//! The branch's loop, folded from its own facts ([Repeat](../../../docs/design/plugins/Repeat.md)
//! §4), and the decision the branch part takes from it at a given time.
//! Only Repeat's own blocks in `input/message` blocks count: the user's words
//! and the model's never do.

use crate::text::{self, End, LIFETIME_MS, MARKER};
use lacus_agent_types::{AgentEvent, EventKind, InputBlock, TurnOutcome};
use std::collections::BTreeMap;

/// Where the latest run is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RunState {
    /// Written, not yet taken by a turn.
    Queued,
    /// Taken by a turn that has not ended.
    Running,
    /// Its turn ended, or it was deleted from the queue.
    Done,
}

/// The next run the model scheduled.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Wake {
    pub at: u64,
}

/// The loop in force on the branch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Loop {
    pub prompt: String,
    /// The interval in seconds; `None` when the model paces the loop.
    pub every: Option<u64>,
    /// When the loop was set, in milliseconds.
    pub set_at: u64,
    /// Runs written so far; the set input is the first.
    pub runs: u64,
    pub last_run_id: String,
    pub last_run_at: u64,
    pub run: RunState,
    /// The next run the model scheduled since the latest run.
    pub wake: Option<Wake>,
    /// When the latest run's turn ended, in milliseconds.
    pub ended_at: u64,
    /// Runs in a row whose turn failed or was interrupted.
    pub failed: u32,
}

impl Loop {
    pub fn expires_at(&self) -> u64 {
        self.set_at.saturating_add(LIFETIME_MS)
    }

    /// When the next run is due, if it is known.
    pub fn due(&self) -> Option<u64> {
        match self.every {
            Some(every) => Some(self.last_run_at.saturating_add(every.saturating_mul(1_000))),
            None => self
                .wake
                .as_ref()
                .map(|wake| wake.at)
                .or_else(|| self.retry_at()),
        }
    }

    /// When a paced loop runs again after a run whose turn failed or was
    /// interrupted before it could schedule the next one: one minute after
    /// the first such run, doubling for each one after it, up to
    /// [`RETRIES`] in a row.
    pub fn retry_at(&self) -> Option<u64> {
        (self.every.is_none()
            && self.run == RunState::Done
            && self.wake.is_none()
            && (1..=RETRIES).contains(&self.failed))
        .then(|| {
            self.ended_at
                .saturating_add(RETRY_MS.saturating_mul(1 << (self.failed - 1)))
        })
    }
}

/// Failed runs in a row a paced loop retries before it ends.
pub const RETRIES: u32 = 3;
/// The first retry's delay, in milliseconds.
const RETRY_MS: u64 = 60_000;

#[derive(Debug, Default)]
pub struct Fold {
    pub looped: Option<Loop>,
    /// Between a `turn/start` and its `turn/end`.
    pub open: bool,
    /// The facts a forked Session copied left a loop block in force, and no
    /// set or clear of this branch has replaced it since.
    pub inherited: bool,
    /// Queued inputs not yet consumed or deleted (e.g. Gate/Critic/StopHook
    /// follow-ups or operator messages) mapped to whether `input/applied` has
    /// already fired, so a model-paced loop does not terminate as `Unscheduled`
    /// while a follow-up turn is pending and cleanly clears starting inputs on
    /// `stop/interrupt`.
    pub pending_queues: BTreeMap<String, bool>,
    /// Tracks whether `stop/interrupt` already settled an interrupted starting
    /// run so a subsequent `turn/end(Cancelled)` does not double-count `failed`.
    pub interrupted_start: bool,
}

/// What the branch part does now.
#[derive(Debug, PartialEq, Eq)]
pub enum Decision {
    /// Write run `n` of the prompt.
    Run {
        prompt: String,
        run: u64,
        every: Option<u64>,
    },
    /// Write the loop's end.
    End(End),
    /// Nothing until this time, in milliseconds, or until the facts change.
    Wait(Option<u64>),
}

/// The attributes of a Repeat block and its body lines, when `text` is one.
fn block(text: &str) -> Option<(BTreeMap<String, String>, Vec<&str>)> {
    let rest = text.strip_prefix('<')?.strip_prefix(MARKER)?;
    let (head, body) = rest.split_once('\n').unwrap_or((rest, ""));
    let head = head.strip_suffix('>')?;
    let mut attrs = BTreeMap::new();
    let mut rest = head.trim_start();
    while let Some((name, after)) = rest.split_once("=\"") {
        let (value, after) = after.split_once('"')?;
        attrs.insert(name.trim().to_owned(), text::unescape(value));
        rest = after.trim_start();
    }
    let body = body.strip_suffix(&format!("</{MARKER}>")).unwrap_or(body);
    Some((attrs, body.lines().collect()))
}

/// The prompt of a set block: the lines after `Prompt:`.
fn prompt_of(body: &[&str]) -> Option<String> {
    let at = body.iter().position(|line| *line == "Prompt:")?;
    let prompt = body[at + 1..].join("\n");
    let prompt = prompt.trim_end_matches('\n');
    (!prompt.is_empty()).then(|| text::unescape(prompt))
}

impl Fold {
    pub fn apply(&mut self, event: &AgentEvent) {
        match &event.kind {
            EventKind::BranchStart(_) => {
                self.looped = None;
                self.open = false;
                self.inherited = false;
                self.pending_queues.clear();
                self.interrupted_start = false;
            }
            EventKind::SessionForked(_) => {
                // The copied loop does not run here, but its block is still
                // in the context until this branch ends it.
                self.inherited |= self.looped.is_some();
                self.looped = None;
                self.open = false;
                self.pending_queues.clear();
                self.interrupted_start = false;
            }
            EventKind::TurnStart(_) => self.open = true,
            EventKind::TurnEnd(data) => {
                self.open = false;
                let skip_duplicate = std::mem::take(&mut self.interrupted_start);
                let aborted = matches!(
                    data.outcome,
                    TurnOutcome::Failed { .. } | TurnOutcome::Cancelled { .. }
                );
                let mut aborted_queued_run = false;
                if aborted
                    && let Some(looped) = &self.looped
                    && looped.run == RunState::Queued
                    && self.pending_queues.get(&looped.last_run_id) == Some(&true)
                {
                    aborted_queued_run = true;
                }
                if aborted {
                    self.pending_queues.retain(|_, applied| !*applied);
                }
                if let Some(looped) = &mut self.looped {
                    if looped.run == RunState::Running {
                        looped.run = RunState::Done;
                        looped.ended_at = event.create_at;
                        looped.failed = if aborted {
                            looped.failed.saturating_add(1)
                        } else {
                            0
                        };
                    } else if aborted_queued_run {
                        if looped.runs == 1 {
                            self.looped = None;
                        } else {
                            looped.run = RunState::Done;
                            looped.last_run_at = event.create_at;
                            if looped.every.is_none() {
                                looped.ended_at = event.create_at;
                                if !skip_duplicate {
                                    looped.failed = looped.failed.saturating_add(1);
                                }
                            } else {
                                looped.failed = 0;
                            }
                        }
                    } else if !skip_duplicate
                        && looped.run == RunState::Done
                        && looped.every.is_none()
                        && looped.wake.is_none()
                        && aborted
                    {
                        looped.ended_at = event.create_at;
                        looped.failed = looped.failed.saturating_add(1);
                    }
                }
            }
            EventKind::InputApplied(data) => {
                if let Some(applied) = self.pending_queues.get_mut(&data.input_id) {
                    *applied = true;
                }
            }
            EventKind::StopInterrupt(_) if !self.open => {
                let mut interrupted_run = false;
                if let Some(looped) = &self.looped
                    && looped.run == RunState::Queued
                    && self.pending_queues.get(&looped.last_run_id) == Some(&true)
                {
                    interrupted_run = true;
                }
                self.pending_queues.retain(|_, applied| !*applied);
                if interrupted_run
                    && let Some(looped) = &mut self.looped
                {
                    if looped.runs == 1 {
                        self.looped = None;
                    } else {
                        looped.run = RunState::Done;
                        looped.last_run_at = event.create_at;
                        self.interrupted_start = true;
                        if looped.every.is_none() {
                            looped.ended_at = event.create_at;
                            looped.failed = looped.failed.saturating_add(1);
                        } else {
                            looped.failed = 0;
                        }
                    }
                }
            }
            EventKind::InputConsumed(data) => {
                self.interrupted_start = false;
                self.pending_queues.remove(&data.input_id);
                if let Some(looped) = &mut self.looped
                    && looped.last_run_id == data.input_id
                    && looped.run == RunState::Queued
                {
                    looped.run = RunState::Running;
                }
            }
            EventKind::InputDeleted(data) => {
                self.pending_queues.remove(&data.input_id);
                if let Some(looped) = &mut self.looped
                    && looped.last_run_id == data.input_id
                    && looped.run == RunState::Queued
                {
                    // A set removed from the queue never started its loop.
                    if looped.runs == 1 {
                        self.looped = None;
                    } else {
                        // A run removed from the queue is skipped: a timed
                        // loop's next one comes an interval after it, while a
                        // model-paced loop schedules a backoff retry rather
                        // than ending immediately with `Unscheduled`.
                        looped.run = RunState::Done;
                        looped.last_run_at = event.create_at;
                        if looped.every.is_none() {
                            looped.ended_at = event.create_at;
                            looped.failed = looped.failed.saturating_add(1);
                        } else {
                            looped.failed = 0;
                        }
                    }
                }
            }
            EventKind::InputMessage(data) => {
                self.interrupted_start = false;
                if data.effective_mode() == lacus_agent_types::InputMode::Queue {
                    self.pending_queues.insert(event.id.clone(), false);
                }
                for input in &data.blocks {
                    let InputBlock::Raw { text, .. } = input;
                    if let Some((attrs, body)) = block(text) {
                        self.block(event, &attrs, &body);
                    }
                }
            }
            _ => {}
        }
    }

    fn block(&mut self, event: &AgentEvent, attrs: &BTreeMap<String, String>, body: &[&str]) {
        let kind = attrs.get("kind").map(String::as_str);
        let op = attrs.get("op").map(String::as_str);
        match (kind, op) {
            (Some("loop"), Some("set")) => {
                let Some(prompt) = prompt_of(body) else {
                    return;
                };
                let every = match attrs.get("every").map(String::as_str) {
                    Some("model") | None => None,
                    Some(every) => match every.parse() {
                        Ok(every) => Some(every),
                        Err(_) => return,
                    },
                };
                self.inherited = false;
                self.looped = Some(Loop {
                    prompt,
                    every,
                    set_at: event.create_at,
                    runs: 1,
                    last_run_id: event.id.clone(),
                    last_run_at: event.create_at,
                    run: RunState::Queued,
                    wake: None,
                    ended_at: event.create_at,
                    failed: 0,
                });
            }
            (Some("loop"), Some("clear")) => {
                self.looped = None;
                self.inherited = false;
            }
            (Some("run"), _) => {
                // The set's own run block belongs to the set.
                if let Some(looped) = &mut self.looped
                    && looped.last_run_id != event.id
                {
                    looped.runs = attrs
                        .get("run")
                        .and_then(|run| run.parse().ok())
                        .unwrap_or(looped.runs + 1);
                    looped.last_run_id = event.id.clone();
                    looped.last_run_at = event.create_at;
                    looped.run = RunState::Queued;
                    looped.wake = None;
                }
            }
            (Some("wake"), _) => {
                if let Some(looped) = &mut self.looped
                    && looped.every.is_none()
                    && let Some(at) = attrs.get("at").and_then(|at| at.parse().ok())
                {
                    looped.wake = Some(Wake { at });
                }
            }
            _ => {}
        }
    }

    /// The decision at `now`: the end of a loop a fork copied; the loop's end
    /// once it expired or once a run it paces ended without a next one; a run
    /// once it is due, the branch is idle and the latest run is done; else the
    /// time to look again.
    pub fn decide(&self, now: u64) -> Decision {
        let Some(looped) = &self.looped else {
            return if self.inherited {
                Decision::End(End::Forked)
            } else {
                Decision::Wait(None)
            };
        };
        let expires = looped.expires_at();
        if now >= expires {
            return Decision::End(End::Expired);
        }
        if looped.every.is_none()
            && looped.run == RunState::Done
            && looped.wake.is_none()
            && looped.retry_at().is_none()
        {
            if self.open || !self.pending_queues.is_empty() {
                return Decision::Wait(Some(expires));
            }
            return Decision::End(End::Unscheduled);
        }
        match looped.due() {
            Some(due) if now >= due => {
                if self.open || looped.run != RunState::Done || !self.pending_queues.is_empty() {
                    // At the turn's end, once any queued inputs have drained.
                    Decision::Wait(Some(expires))
                } else {
                    Decision::Run {
                        prompt: looped.prompt.clone(),
                        run: looped.runs + 1,
                        every: looped.every,
                    }
                }
            }
            Some(due) => Decision::Wait(Some(due.min(expires))),
            None => Decision::Wait(Some(expires)),
        }
    }
}
