//! Goal's language-neutral fold and decisions (design §2, appendix A.4, B).
//!
//! The fold is the latest live block of each key over the branch's own consumed
//! events, from its opening on; a goal exists only while `goal:objective` is
//! live. The decisions read only that state.

use crate::text::{self, Judge, Marker, OBJECTIVE_KEY, STATUS_KEY};
use lacus_agent_types::{
    AgentEvent, BranchSource, EventKind, InputBlock, InputMode, InterruptScope, TurnOutcome,
};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Active,
    Paused,
    Completed,
    Blocked,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StatusState {
    /// `None` when the block names an operation no status change defines: the
    /// state then holds no status, as the shipped package folded it.
    pub status: Option<Status>,
    pub summary: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Request {
    pub sequence: u64,
    pub summary: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TurnEnd {
    pub sequence: u64,
    pub status: TurnStatus,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TurnStatus {
    Completed,
    Failed,
    Cancelled,
}

impl TurnStatus {
    pub(crate) fn of(outcome: &TurnOutcome) -> Self {
        match outcome {
            TurnOutcome::Completed { .. } => Self::Completed,
            TurnOutcome::Failed { .. } => Self::Failed,
            TurnOutcome::Cancelled { .. } => Self::Cancelled,
        }
    }
}

/// The result a conclusion states, and the evaluator's report of a failed turn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConclusionKind {
    Done,
    Continue,
    Blocked,
    Failed,
}

impl ConclusionKind {
    fn of(value: &str) -> Option<Self> {
        match value {
            "done" => Some(Self::Done),
            "continue" => Some(Self::Continue),
            "blocked" => Some(Self::Blocked),
            "failed" => Some(Self::Failed),
            _ => None,
        }
    }
    pub fn prefix(self) -> &'static str {
        match self {
            Self::Done => "DONE:",
            Self::Continue => "CONTINUE:",
            Self::Blocked => "BLOCKED:",
            Self::Failed => "",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Conclusion {
    pub evaluation: u64,
    pub evaluator: String,
    pub result: ConclusionKind,
    pub text: String,
}

impl Conclusion {
    /// The result a `done` or `blocked` conclusion states, without its prefix.
    pub fn result_text(&self) -> String {
        let prefix = self.result.prefix().encode_utf16().count();
        let units: Vec<u16> = self.text.encode_utf16().skip(prefix).collect();
        String::from_utf16_lossy(&units).trim().to_owned()
    }
}

/// A sequence as Goal writes one: decimal, without a leading zero.
pub fn sequence_of(value: &str) -> Option<u64> {
    if value.is_empty() || value.starts_with('0') || !value.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    value.parse().ok()
}

/// The operation id a `branch/create` records for evaluation `N` (§4.1).
pub fn evaluation_operation(evaluation: u64) -> String {
    format!("goal:evaluate:{evaluation}")
}

/// The evaluation a `branch/create` operation id names, if it is one.
pub fn evaluation_of_operation(operation: &str) -> Option<u64> {
    sequence_of(operation.strip_prefix("goal:evaluate:")?)
}

const CONCLUSION_LIMIT: usize = 4000;

/// Text cut to the 4000 characters a conclusion or a whole reply keeps.
pub fn truncate(text: &str) -> String {
    text.chars().take(CONCLUSION_LIMIT).collect()
}

/// The conclusion an evaluator reply ends with: the reply's last line that
/// begins `DONE:`, `CONTINUE:` or `BLOCKED:`, to the end.
/// Returns `(kind, canonical_line, is_bullet)`. Blockquotes (`>`) are skipped by
/// the caller so quoted worker claims cannot flip the evaluator's verdict.
fn strip_markdown_conclusion_line(line: &str) -> Option<(ConclusionKind, String, bool)> {
    let mut rest = line.trim();
    let mut is_bullet = false;
    loop {
        if let Some(stripped) = rest.strip_prefix('#') {
            rest = stripped.trim_start_matches('#').trim_start();
            continue;
        }
        if let Some(stripped) = rest
            .strip_prefix("- ")
            .or_else(|| rest.strip_prefix("* "))
            .or_else(|| rest.strip_prefix("+ "))
        {
            is_bullet = true;
            rest = stripped.trim_start();
            continue;
        }
        break;
    }
    let prefix_wrap = ["***", "___", "**", "__", "*", "_", "`"]
        .into_iter()
        .find(|wrap| rest.starts_with(wrap));
    if let Some(wrap) = prefix_wrap {
        rest = &rest[wrap.len()..];
    }
    for kind in [
        ConclusionKind::Done,
        ConclusionKind::Continue,
        ConclusionKind::Blocked,
    ] {
        let bare = kind.prefix().trim_end_matches(':');
        let after_bare = rest.strip_prefix(bare);
        if let Some(after_bare) = after_bare {
            let after_bare_ws = after_bare.trim_start_matches([' ', '\t']);
            let after_colon = after_bare_ws
                .strip_prefix(':')
                .or_else(|| after_bare_ws.strip_prefix('：'));
            if let Some(after) = after_colon {
                let canonical = match prefix_wrap {
                    Some(wrap) => {
                        let cleaned = if let Some(closed_early) = after.strip_prefix(wrap) {
                            closed_early.trim_start()
                        } else {
                            after
                                .trim_start()
                                .strip_suffix(wrap)
                                .unwrap_or(after.trim_start())
                                .trim_end()
                        };
                        if cleaned.is_empty() {
                            kind.prefix().to_owned()
                        } else {
                            format!("{} {cleaned}", kind.prefix())
                        }
                    }
                    None => format!("{}{after}", kind.prefix()),
                };
                return Some((kind, canonical, is_bullet));
            }
            if let Some(wrap) = prefix_wrap
                && let Some(after_wrap) = after_bare.strip_prefix(wrap)
                && let Some(after_colon) = after_wrap
                    .trim_start_matches([' ', '\t'])
                    .strip_prefix(':')
                    .or_else(|| {
                        after_wrap
                            .trim_start_matches([' ', '\t'])
                            .strip_prefix('：')
                    })
            {
                let cleaned = after_colon.trim_start();
                let canonical = if cleaned.is_empty() {
                    kind.prefix().to_owned()
                } else {
                    format!("{} {cleaned}", kind.prefix())
                };
                return Some((kind, canonical, is_bullet));
            }
        }
    }
    None
}

fn unwrap_whole_response_fence(reply: &str) -> Option<&str> {
    let trimmed = reply.trim();
    let first_line_end = trimmed.find('\n')?;
    let first_line = trimmed[..first_line_end].trim();
    let marker = if first_line.starts_with("```") {
        '`'
    } else if first_line.starts_with("~~~") {
        '~'
    } else {
        return None;
    };
    let open_len = first_line.chars().take_while(|&c| c == marker).count();
    let info = &first_line[open_len..];
    if marker == '`' && info.contains('`') {
        return None;
    }
    let after_first = &trimmed[first_line_end + 1..];
    let last_nl = after_first.rfind('\n')?;
    let last_line = after_first[last_nl + 1..].trim();
    let close_len = last_line.chars().take_while(|&c| c == marker).count();
    if close_len < open_len || !last_line[close_len..].trim().is_empty() {
        return None;
    }
    let inner = &after_first[..last_nl];
    let mut nested: Option<(char, usize)> = None;
    for line in inner.lines() {
        let t = line.trim();
        if let Some((n_marker, n_len)) = nested {
            let len = t.chars().take_while(|&c| c == n_marker).count();
            if len >= n_len && t[len..].trim().is_empty() {
                nested = None;
            }
            continue;
        }
        let len = t.chars().take_while(|&c| c == marker).count();
        if len >= 3 {
            let after = t[len..].trim();
            if after.is_empty() && len >= open_len {
                return None;
            }
            if !(marker == '`' && after.contains('`')) {
                nested = Some((marker, len));
            }
            continue;
        }
        for other in ['`', '~'] {
            if other == marker {
                continue;
            }
            let other_len = t.chars().take_while(|&c| c == other).count();
            if other_len >= 3 {
                let after = t[other_len..].trim();
                if !(other == '`' && after.contains('`')) {
                    nested = Some((other, other_len));
                }
                break;
            }
        }
    }
    if nested.is_some() {
        return None;
    }
    Some(inner)
}

fn scan_reply_conclusion(reply: &str) -> Option<(ConclusionKind, String)> {
    let lines: Vec<&str> = reply.split('\n').collect();
    let mut fence: Option<(char, usize)> = None;
    let mut last_top_level: Option<(usize, ConclusionKind, String)> = None;
    let mut last_bullet: Option<(usize, ConclusionKind, String)> = None;
    for (index, line) in lines.iter().enumerate() {
        let trimmed = line.trim_start();
        if let Some((marker, open_len)) = fence {
            let count = trimmed.chars().take_while(|&c| c == marker).count();
            if count >= open_len && trimmed[count..].trim().is_empty() {
                fence = None;
            }
            continue;
        }
        if let Some(first) = trimmed.chars().next()
            && (first == '`' || first == '~')
        {
            let count = trimmed.chars().take_while(|&c| c == first).count();
            if count >= 3 && (first == '~' || !trimmed[count..].contains('`')) {
                fence = Some((first, count));
                continue;
            }
        }
        // Ignore Markdown blockquotes so quoted worker claims cannot override the verdict.
        if trimmed.starts_with('>') {
            continue;
        }
        if let Some((kind, canonical_first, is_bullet)) = strip_markdown_conclusion_line(line) {
            if is_bullet {
                last_bullet = Some((index, kind, canonical_first));
            } else {
                last_top_level = Some((index, kind, canonical_first));
            }
        }
    }
    let (index, kind, canonical_first) = last_top_level.or(last_bullet)?;
    let mut combined = canonical_first;
    if index + 1 < lines.len() {
        combined.push('\n');
        combined.push_str(&lines[index + 1..].join("\n"));
    }
    Some((kind, truncate(&combined)))
}

pub fn reply_conclusion(reply: &str) -> Option<(ConclusionKind, String)> {
    scan_reply_conclusion(reply)
        .or_else(|| unwrap_whole_response_fence(reply).and_then(scan_reply_conclusion))
}

/// The conclusion a report block carries (§5). A report is a persisted
/// cross-plugin input, so every attribute it needs is checked here.
pub fn conclusion_of(text: &str) -> Option<Conclusion> {
    let attrs = text::marker(text).unwrap_or_default();
    let result = ConclusionKind::of(attrs.get("result").map(String::as_str)?)?;
    let evaluation = sequence_of(attrs.get("evaluation")?)?;
    let evaluator = attrs.get("evaluator").filter(|value| !value.is_empty())?;
    if attrs.get("kind").map(String::as_str) != Some("report") {
        return None;
    }
    Some(Conclusion {
        evaluation,
        evaluator: evaluator.clone(),
        result,
        text: text::body(text, "Evaluator report:"),
    })
}

/// Whether `event` opens a branch's own history: its `branch/start`, or the
/// `session/forked` a fork writes after the facts it copied.
pub fn is_opening(kind: &EventKind) -> bool {
    matches!(
        kind,
        EventKind::BranchStart(_) | EventKind::SessionForked(_)
    )
}

/// The status a live `goal:status` block sets. An operation no status change
/// defines sets a state without one, which no longer counts as active.
fn status_of(attrs: &Marker, text: &str) -> StatusState {
    if attrs.get("kind").map(String::as_str) == Some("status") {
        return StatusState {
            status: Some(Status::Active),
            summary: None,
        };
    }
    let (status, summary) = match attrs.get("op").map(String::as_str) {
        Some("pause") => (Some(Status::Paused), None),
        Some("resume") => (Some(Status::Active), None),
        Some("completed") => (Some(Status::Completed), text::value(text, "Result:")),
        Some("blocked") => (Some(Status::Blocked), text::value(text, "Blocker:")),
        _ => (None, None),
    };
    StatusState { status, summary }
}

/// One branch's goal state: the fold of its consumed local events (§2).
#[derive(Default)]
pub struct Fold {
    pub objective: Option<String>,
    pub status: Option<StatusState>,
    /// Sequence of the latest change that set `active` (`set` or `resume`);
    /// zero when none did, which every sequence exceeds.
    pub active: u64,
    pub last_operator: u64,
    pub turn_start: u64,
    pub turn_end: Option<TurnEnd>,
    /// How many local goal blocks the branch has: any means it has its own
    /// goal history.
    pub local_blocks: usize,
    /// At a `session/forked` opening: whether a goal key the copied facts left
    /// was live.
    pub copied_live: Option<bool>,
    /// The judge of the latest `set`, kept by `edit` (Pursuit §3).
    pub judge: Judge,
    /// Under the evaluator judge, the worker's `completed` blocks: a request,
    /// not a status change (A16).
    pub requests: Vec<Request>,
    /// Evaluations created on this branch: `N` → the evaluator branch.
    pub evaluations: BTreeMap<u64, String>,
    /// The first conclusion input from each evaluation's own evaluator.
    pub conclusions: BTreeMap<u64, u64>,
    /// The parsed first conclusion for each evaluation, retained for rebuild recovery.
    pub conclusion_details: BTreeMap<u64, (u64, Conclusion)>,
    /// Evaluations for which an `evaluated_continuation` has already been written.
    pub evaluated_continuations: BTreeSet<u64>,
    /// Sequence of the latest live keyed goal block.
    pub last_block: u64,
    /// The lines this branch opened that ended.
    pub ended: HashSet<String>,
    /// The lines this branch could not create.
    pub failed: HashSet<String>,
    /// Turn ends in this branch's local events.
    pub turn_ends: usize,
    /// Completed turns in this branch's local events (excludes failed/cancelled turns).
    pub completed_turns: usize,
    /// Error text of the latest failed turn, if any.
    last_turn_error: Option<String>,
    /// Number of automatic transient-failure recovery continuations issued
    /// since the last completed turn or operator input.
    transient_retries: u8,
    interrupts: Vec<u64>,
    continuations: Vec<u64>,
    decided: BTreeSet<String>,
    driving: HashMap<String, u64>,
    events: Vec<FoldEntry>,
    deleted: HashSet<String>,
}

/// Compact projection of the goal-relevant fields of an `AgentEvent`, avoiding
/// retaining multi-MB user payloads, base64 images, or unrelated model calls
/// across `input/deleted` refolds.
#[derive(Clone, Debug)]
enum FoldEntry {
    InputDeleted {
        input_id: String,
    },
    InputMessage {
        id: String,
        sequence: u64,
        driving: bool,
        is_operator: bool,
        after: Option<String>,
        is_continuation: bool,
        evaluated_continuation: Option<u64>,
        conclusion: Option<Conclusion>,
        goal_blocks: Vec<GoalBlock>,
    },
    EvaluationCreated {
        evaluation: u64,
        branch: String,
    },
    BranchEnded {
        branch: String,
    },
    BranchCreateFailed {
        branch: String,
    },
    InputConsumed {
        input_id: String,
    },
    TurnStart {
        sequence: u64,
    },
    TurnEnd {
        sequence: u64,
        status: TurnStatus,
        error: Option<String>,
    },
    TurnInterrupt {
        sequence: u64,
    },
}

#[derive(Clone, Debug)]
enum GoalBlock {
    Objective {
        retire: bool,
        objective: Option<String>,
        set_judge: Option<Judge>,
    },
    Status {
        retire: bool,
        status: StatusState,
        by_evaluator: bool,
        active_now: bool,
    },
}

impl FoldEntry {
    fn from_event(event: &AgentEvent) -> Option<Self> {
        let sequence = event.sequence;
        match &event.kind {
            EventKind::InputDeleted(data) => Some(Self::InputDeleted {
                input_id: data.input_id.clone(),
            }),
            EventKind::InputMessage(data) => {
                let first_text = data.blocks.first().map(block_text);
                let first = first_text.and_then(text::marker);
                let is_operator =
                    data.user.is_some() && !first_text.is_some_and(|text| text.starts_with("<lacus-"));
                let after = first.as_ref().and_then(|attrs| attrs.get("after").cloned());
                let is_continuation = first
                    .as_ref()
                    .and_then(|attrs| attrs.get("kind"))
                    .map(String::as_str)
                    == Some("continuation");
                let evaluated_continuation = is_continuation
                    .then(|| {
                        first
                            .as_ref()
                            .and_then(|attrs| attrs.get("evaluation"))
                            .and_then(|value| sequence_of(value))
                    })
                    .flatten();
                let conclusion = first_text.and_then(conclusion_of);
                let mut goal_blocks = Vec::new();
                for raw in &data.blocks {
                    let InputBlock::Raw {
                        text: raw_text,
                        key,
                        retire,
                    } = raw;
                    let Some(attrs) = text::marker(raw_text) else {
                        continue;
                    };
                    let key = key.as_deref().unwrap_or_default();
                    if key == OBJECTIVE_KEY {
                        goal_blocks.push(GoalBlock::Objective {
                            retire: *retire,
                            objective: (!*retire).then(|| text::value(raw_text, "Objective:")).flatten(),
                            set_judge: (!*retire
                                && attrs.get("op").map(String::as_str) == Some("set"))
                            .then(|| Judge::of(&attrs)),
                        });
                    } else if key == STATUS_KEY {
                        let status = status_of(&attrs, raw_text);
                        let by_evaluator =
                            attrs.get("by").map(String::as_str) == Some("evaluator");
                        let active_now = !*retire
                            && status.status == Some(Status::Active)
                            && (attrs.get("op").map(String::as_str) == Some("resume")
                                || attrs.get("kind").map(String::as_str) == Some("status"));
                        goal_blocks.push(GoalBlock::Status {
                            retire: *retire,
                            status,
                            by_evaluator,
                            active_now,
                        });
                    }
                }
                Some(Self::InputMessage {
                    id: event.id.clone(),
                    sequence,
                    driving: data.effective_mode() != InputMode::Append,
                    is_operator,
                    after,
                    is_continuation,
                    evaluated_continuation,
                    conclusion,
                    goal_blocks,
                })
            }
            EventKind::BranchCreate(data) => {
                let BranchSource::Host { operation_id } = &data.source else {
                    return None;
                };
                let evaluation = evaluation_of_operation(operation_id)?;
                Some(Self::EvaluationCreated {
                    evaluation,
                    branch: data.branch.clone(),
                })
            }
            EventKind::BranchEnded(data) => Some(Self::BranchEnded {
                branch: data.branch.clone(),
            }),
            EventKind::BranchCreateFailed(data) => {
                let branch = match data {
                    lacus_agent_types::BranchCreateFailedData::Failed { branch, .. } => branch,
                    lacus_agent_types::BranchCreateFailedData::Cancelled { branch, .. } => branch,
                };
                Some(Self::BranchCreateFailed {
                    branch: branch.clone(),
                })
            }
            EventKind::InputConsumed(data) => Some(Self::InputConsumed {
                input_id: data.input_id.clone(),
            }),
            EventKind::TurnStart(_) => Some(Self::TurnStart { sequence }),
            EventKind::TurnEnd(data) => Some(Self::TurnEnd {
                sequence,
                status: TurnStatus::of(&data.outcome),
                error: match &data.outcome {
                    TurnOutcome::Failed { error } => Some(error.clone()),
                    _ => None,
                },
            }),
            EventKind::StopInterrupt(data) if data.scope == InterruptScope::Turn => {
                Some(Self::TurnInterrupt { sequence })
            }
            _ => None,
        }
    }
}

impl Fold {
    /// Applies one consumed local event; `input/deleted` refolds without it.
    pub fn apply(&mut self, event: &AgentEvent) {
        if is_opening(&event.kind) {
            let copied_live = if matches!(event.kind, EventKind::SessionForked(_)) {
                Some(self.objective.is_some() || self.status.is_some())
            } else {
                None
            };
            let events = std::mem::take(&mut self.events);
            *self = Self::default();
            self.copied_live = copied_live;
            drop(events);
        }
        let Some(entry) = FoldEntry::from_event(event) else {
            return;
        };
        if let FoldEntry::InputDeleted { input_id } = &entry {
            self.deleted.insert(input_id.clone());
            self.events.push(entry);
            self.refold();
            return;
        }
        self.step(&entry);
        self.events.push(entry);
    }

    fn refold(&mut self) {
        let events = std::mem::take(&mut self.events);
        let copied_live = self.copied_live;
        *self = Self::default();
        self.copied_live = copied_live;
        self.deleted = events
            .iter()
            .filter_map(|entry| match entry {
                FoldEntry::InputDeleted { input_id } => Some(input_id.clone()),
                _ => None,
            })
            .collect();
        for entry in &events {
            self.step(entry);
        }
        self.events = events;
    }

    fn step(&mut self, entry: &FoldEntry) {
        match entry {
            FoldEntry::InputMessage {
                id,
                sequence,
                driving,
                is_operator,
                after,
                is_continuation,
                evaluated_continuation,
                conclusion,
                goal_blocks,
            } => {
                if self.deleted.contains(id) {
                    return;
                }
                if *driving {
                    self.driving.insert(id.clone(), *sequence);
                }
                if *is_operator {
                    self.last_operator = *sequence;
                    self.transient_retries = 0;
                }
                if let Some(after) = after {
                    self.decided.insert(after.clone());
                }
                if *is_continuation {
                    self.continuations.push(*sequence);
                    if self
                        .turn_end
                        .is_some_and(|end| end.status == TurnStatus::Failed)
                    {
                        self.transient_retries = self.transient_retries.saturating_add(1);
                    }
                }
                if let Some(evaluation) = evaluated_continuation {
                    self.evaluated_continuations.insert(*evaluation);
                }
                if let Some(conclusion) = conclusion {
                    let evaluation = conclusion.evaluation;
                    if self.evaluations.get(&evaluation) == Some(&conclusion.evaluator)
                        && !self.conclusions.contains_key(&evaluation)
                    {
                        self.conclusions.insert(evaluation, *sequence);
                        self.conclusion_details
                            .insert(evaluation, (*sequence, conclusion.clone()));
                    }
                }
                for block in goal_blocks {
                    self.local_blocks += 1;
                    self.last_block = *sequence;
                    match block {
                        GoalBlock::Objective {
                            retire,
                            objective,
                            set_judge,
                        } => {
                            if *retire {
                                self.objective = None;
                                self.judge = Judge::Model;
                            } else {
                                self.objective = objective.clone();
                                if let Some(judge) = set_judge {
                                    self.judge = *judge;
                                }
                            }
                        }
                        GoalBlock::Status {
                            retire,
                            status,
                            by_evaluator,
                            active_now,
                        } => {
                            if *retire {
                                self.status = None;
                                continue;
                            }
                            if status.status == Some(Status::Completed)
                                && !*by_evaluator
                                && self.judge == Judge::Evaluator
                            {
                                // A16: under the evaluator judge the worker's `completed` is a
                                // request; only the evaluator completes the goal (§4.1).
                                self.requests.push(Request {
                                    sequence: *sequence,
                                    summary: status.summary.clone().unwrap_or_default(),
                                });
                                continue;
                            }
                            self.status = Some(status.clone());
                            if *active_now {
                                self.active = *sequence;
                                self.transient_retries = 0;
                                self.last_turn_error = None;
                            }
                        }
                    }
                }
            }
            FoldEntry::EvaluationCreated { evaluation, branch } => {
                self.evaluations.insert(*evaluation, branch.clone());
                self.decided.insert(evaluation.to_string());
            }
            FoldEntry::BranchEnded { branch } => {
                self.ended.insert(branch.clone());
            }
            FoldEntry::BranchCreateFailed { branch } => {
                self.failed.insert(branch.clone());
            }
            FoldEntry::InputConsumed { input_id } => {
                self.driving.remove(input_id);
            }
            FoldEntry::TurnStart { sequence } => self.turn_start = *sequence,
            FoldEntry::TurnEnd {
                sequence,
                status,
                error,
            } => {
                self.turn_end = Some(TurnEnd {
                    sequence: *sequence,
                    status: *status,
                });
                self.last_turn_error = error.clone();
                if *status == TurnStatus::Completed {
                    self.transient_retries = 0;
                    self.completed_turns += 1;
                }
                self.turn_ends += 1;
            }
            FoldEntry::TurnInterrupt { sequence } => {
                self.interrupts.push(*sequence);
            }
            FoldEntry::InputDeleted { .. } => {}
        }
    }

    /// A goal exists and is active (C1).
    pub fn running(&self) -> bool {
        self.objective.is_some()
            && self.status.as_ref().and_then(|status| status.status) == Some(Status::Active)
    }
    pub fn interrupted(&self) -> bool {
        self.interrupts
            .iter()
            .any(|sequence| *sequence > self.active)
    }
    pub fn count(&self) -> usize {
        let since = self.active.max(self.last_operator);
        self.continuations
            .iter()
            .filter(|sequence| **sequence > since)
            .count()
    }
    pub fn pending_driving(&self) -> bool {
        self.driving.keys().any(|id| !self.deleted.contains(id))
    }
    pub fn turn_open(&self) -> bool {
        self.turn_start > self.turn_end.map_or(0, |end| end.sequence)
    }
    /// The worker's completion request inside the turn that ends at `sequence`.
    pub fn request_in_turn(&self, sequence: u64) -> Option<&Request> {
        self.requests
            .iter()
            .rev()
            .find(|request| request.sequence > self.turn_start && request.sequence < sequence)
    }
    /// The evaluation the branch `evaluator` was created for, if it is one.
    pub fn evaluation_of(&self, evaluator: &str) -> Option<u64> {
        self.evaluations
            .iter()
            .find(|(_, branch)| *branch == evaluator)
            .map(|(evaluation, _)| *evaluation)
    }
    /// Whether evaluation `N` is still current: no goal block follows it.
    pub fn is_current(&self, evaluation: u64) -> bool {
        self.last_block <= evaluation
    }
    pub fn is_decided(&self, sequence: u64) -> bool {
        self.decided.contains(&sequence.to_string())
    }
}

fn block_text(block: &InputBlock) -> &str {
    let InputBlock::Raw { text, .. } = block;
    text
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Decision {
    Continuation { count: usize },
    Pause { reason: &'static str },
}

/// The decision for the latest `turn/end` (A.4), over the fold as consumed.
pub fn decide_turn_end(fold: &Fold, limit: u64) -> Option<Decision> {
    let end = fold.turn_end?;
    if fold.is_decided(end.sequence) || !fold.running() {
        return None;
    }
    if fold.interrupted() {
        return Some(Decision::Pause {
            reason: "interrupted",
        });
    }
    if end.status == TurnStatus::Failed {
        // Allow 1 automatic recovery continuation when a Goal turn failed due
        // to an explicit transient network/HTTP/decoding error (never for
        // non-transient model or tool failures).
        if fold.transient_retries == 0
            && !fold.turn_open()
            && !fold.pending_driving()
            && (fold.count() as u64) < limit
            && fold
                .last_turn_error
                .as_deref()
                .is_some_and(is_transient_goal_error)
        {
            return Some(Decision::Continuation {
                count: fold.count() + 1,
            });
        }
        return Some(Decision::Pause {
            reason: "turn_failed",
        });
    }
    if end.status != TurnStatus::Completed || fold.turn_open() || fold.pending_driving() {
        return None;
    }
    if fold.count() as u64 >= limit {
        return Some(Decision::Pause { reason: "limit" });
    }
    Some(Decision::Continuation {
        count: fold.count() + 1,
    })
}

pub(crate) fn is_transient_goal_error(error: &str) -> bool {
    let lower = error.to_ascii_lowercase();
    let permanent = [
        "unauthorized",
        "forbidden",
        "invalid_api_key",
        "invalid api key",
        "authentication",
        "invalid_request",
        "invalid request",
        "bad request",
        "context_length",
        "context length",
        "maximum context",
        "insufficient_quota",
        "billing",
        "payment required",
        "model_not_found",
        "model not found",
        "not_found",
        "unsupported",
        "permission denied",
    ];
    if permanent.iter().any(|needle| lower.contains(needle))
        || has_http_status_code(&lower, "400")
        || has_http_status_code(&lower, "401")
        || has_http_status_code(&lower, "403")
        || has_http_status_code(&lower, "404")
    {
        return false;
    }
    has_http_status_code(&lower, "429")
        || has_http_status_code(&lower, "500")
        || has_http_status_code(&lower, "502")
        || has_http_status_code(&lower, "503")
        || has_http_status_code(&lower, "504")
        || has_http_status_code(&lower, "529")
        || [
            "overloaded",
            "rate limit",
            "rate_limit",
            "too many requests",
            "internal server error",
            "service unavailable",
            "temporarily unavailable",
            "error decoding response body",
            "failed to read response body",
            "connection reset",
            "connection closed",
            "broken pipe",
            "unexpected eof",
            "socket hang up",
            "without message_stop",
            "delivered nothing for",
            "timed out",
            "timeout",
            "stream closed",
            "upstream_error",
            "bad_gateway",
            "gateway_timeout",
        ]
        .iter()
        .any(|needle| lower.contains(needle))
}

fn has_http_status_code(lower: &str, code: &str) -> bool {
    let bytes = lower.as_bytes();
    let mut start = 0;
    while let Some(rel) = lower[start..].find(code) {
        let idx = start + rel;
        let end = idx + code.len();
        let before_ok = idx == 0 || !bytes[idx - 1].is_ascii_alphanumeric();
        let after_ok = end == bytes.len() || !bytes[end].is_ascii_alphanumeric();
        if before_ok && after_ok {
            let prefix = lower[..idx].trim_end_matches(|c: char| matches!(c, ' ' | ':' | '=' | '(' | '['));
            if prefix.ends_with("http")
                || prefix.ends_with("status")
                || prefix.ends_with("code")
                || prefix.ends_with("error")
            {
                return true;
            }
            let suffix = lower[end..].trim_start();
            if suffix.starts_with("bad request")
                || suffix.starts_with("unauthorized")
                || suffix.starts_with("forbidden")
                || suffix.starts_with("not found")
                || suffix.starts_with("too many requests")
                || suffix.starts_with("internal server error")
                || suffix.starts_with("bad gateway")
                || suffix.starts_with("service unavailable")
                || suffix.starts_with("gateway timeout")
                || suffix.starts_with("overloaded")
            {
                return true;
            }
        }
        start = end;
    }
    false
}

/// The decision for a `stop/interrupt {scope: turn}` at `sequence`.
pub fn decide_interrupt(fold: &Fold, sequence: u64) -> Option<Decision> {
    if fold.is_decided(sequence) || !fold.running() || fold.active >= sequence {
        return None;
    }
    Some(Decision::Pause {
        reason: "interrupted",
    })
}

/// Whether the turn ending at `sequence` creates an evaluator instead of
/// continuing (Pursuit §4.1).
pub fn decide_evaluation(fold: &Fold, sequence: u64) -> bool {
    let Some(end) = fold.turn_end else {
        return false;
    };
    if end.sequence != sequence || fold.is_decided(sequence) || !fold.running() {
        return false;
    }
    if fold.interrupted() || end.status != TurnStatus::Completed || fold.turn_open() {
        return false;
    }
    fold.judge == Judge::Evaluator && fold.request_in_turn(sequence).is_some()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ConclusionAction {
    Completed(String),
    Blocked(String),
    Continue,
    Failed,
}

/// The action a conclusion input at `sequence` takes (Pursuit §4.1).
pub fn decide_conclusion(
    fold: &Fold,
    sequence: u64,
    conclusion: &Conclusion,
) -> Option<ConclusionAction> {
    let evaluation = conclusion.evaluation;
    if fold.conclusions.get(&evaluation).copied() != Some(sequence) {
        return None;
    }
    if !fold.is_current(evaluation)
        || !fold.running()
        || fold.evaluated_continuations.contains(&evaluation)
    {
        return None;
    }
    Some(match conclusion.result {
        ConclusionKind::Done => ConclusionAction::Completed(conclusion.result_text()),
        ConclusionKind::Blocked => ConclusionAction::Blocked(conclusion.result_text()),
        ConclusionKind::Continue => ConclusionAction::Continue,
        ConclusionKind::Failed => ConclusionAction::Failed,
    })
}

/// Goal's continuation for a `continue` conclusion: C1, C5 and C6.
/// Mirrors `recover_evaluations` so a live `CONTINUE` never enqueues a stale
/// continuation after an active turn, an interrupt, or a newer turn past
/// `evaluation`.
pub fn decide_evaluated_continuation(
    fold: &Fold,
    evaluation: u64,
    limit: u64,
) -> Option<Decision> {
    if !fold.running()
        || fold.pending_driving()
        || fold.turn_open()
        || fold.interrupted()
        || fold.turn_start > evaluation
        || fold.turn_end.is_some_and(|end| end.sequence > evaluation)
    {
        return None;
    }
    if fold.count() as u64 >= limit {
        return Some(Decision::Pause { reason: "limit" });
    }
    Some(Decision::Continuation {
        count: fold.count() + 1,
    })
}

#[cfg(test)]
mod tests {
    use super::{Conclusion, conclusion_of};
    use crate::text;
    use lacus_agent_types::InputBlock;

    fn report(result: &str, body: &str) -> Conclusion {
        let input = text::conclusion("main", "evaluator", "1", result, body);
        let [InputBlock::Raw { text, .. }] = &input.blocks[..] else {
            panic!("a report is one raw block");
        };
        conclusion_of(text).expect("a report parses")
    }

    #[test]
    fn an_empty_report_body_states_no_result() {
        assert_eq!(report("done", "").result_text(), "");
    }

    #[test]
    fn a_report_without_a_body_line_states_no_result() {
        let text = "<lacus-goal kind=\"report\" result=\"done\" evaluation=\"1\" \
                    evaluator=\"evaluator\" branch=\"main\">\nEvaluator report:\n</lacus-goal>";
        let conclusion = conclusion_of(text).expect("a report parses");
        assert_eq!(conclusion.result_text(), "");
    }

    #[test]
    fn a_report_body_shorter_than_the_prefix_states_no_result() {
        assert_eq!(report("done", "ok").result_text(), "");
        assert_eq!(report("blocked", "short").result_text(), "");
    }

    #[test]
    fn a_report_body_naming_another_kind_keeps_the_attribute_prefix() {
        assert_eq!(
            report("done", "BLOCKED: gated by policy").result_text(),
            "ED: gated by policy"
        );
    }

    #[test]
    fn a_non_ascii_report_body_slices_utf16_code_units() {
        assert_eq!(report("done", "已完成并验证").result_text(), "证");
        assert_eq!(report("done", "😀abcd").result_text(), "d");
        assert_eq!(report("blocked", "完成").result_text(), "");
    }
}
