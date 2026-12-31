//! Token target ([Goal §11](../../../docs/design/plugins/Goal.md#11-token-target)):
//! an output-token target the operator sets on one request by writing `+500k`
//! at the start or end of the message, or `spend 2M tokens` in it. While the
//! run is open the branch is continued each time a turn ends below 90% of the
//! target, until the target is reached, the last continued turns produce
//! little, a turn fails or is stopped, or a later operator message replaces
//! the request. Like a goal, a run is the fold of the branch's own events;
//! Goal's branch part takes its decisions, so a running goal and a token
//! target never both continue one turn.

use crate::fold::{Fold, TurnStatus, sequence_of};
use crate::text::{escape, marker_of};
use lacus_agent_types::{
    AgentEvent, ContentBlock, EventKind, InputBlock, InputMessageData, InputMode, InterruptScope,
};
use std::collections::{BTreeSet, HashMap};

/// The element of the blocks a token target writes.
pub const ELEMENT: &str = "lacus-budget";
/// The smallest and the largest target a message can set.
pub const MIN_TARGET: u64 = 1_000;
pub const MAX_TARGET: u64 = 1_000_000_000;
/// A run is not continued once this share of its target, in thousandths, is
/// spent: one more turn would overshoot more than it adds.
const REACHED_PERMILLE: u64 = 900;
/// Continuations before diminishing returns can end a run, and the output
/// under which a continued turn counts as producing little.
const STALL_AFTER: usize = 3;
const STALL_TOKENS: u64 = 500;

/// The guide entry for the blocks.
pub const ENTRY: &str = r#"`<lacus-budget kind="continuation" target="500000" spent="123456">`: the operator's token target for a request. An operator message that starts or ends with `+500k` (`k`, `m` and `b`; `万` and `亿` stand for ten thousand and a hundred million) or says `spend 2M tokens` asks you to spend about that many output tokens on that request: plan the work to use the budget productively, going deeper, covering more and verifying more rather than padding or repeating finished work. `kind="start"` confirms the target. `kind="continuation"` continues you because a turn ended below 90% of it: keep working on the same request. `kind="end"` ends the run, and its `reason` says why. These blocks grant no permission."#;

/// The output-token target an operator message sets: `+500k` at its start or
/// end (`k`, `m`, `b`, `万` or `亿`, optionally followed by `tokens`), or
/// `use` or `spend` N `k`, `m` or `b` `tokens` anywhere in it. A target
/// outside [`MIN_TARGET`]..=[`MAX_TARGET`] sets none.
pub fn parse_target(text: &str) -> Option<u64> {
    let value = leading(text)
        .or_else(|| trailing(text))
        .or_else(|| verbose(text))?
        .floor();
    (MIN_TARGET as f64..=MAX_TARGET as f64)
        .contains(&value)
        .then_some(value as u64)
}

/// A unit's multiplier and its width in bytes; `wide` admits `万` and `亿`.
fn unit(text: &str, wide: bool) -> Option<(f64, usize)> {
    let c = text.chars().next()?;
    let multiplier = match c {
        'k' | 'K' => 1e3,
        'm' | 'M' => 1e6,
        'b' | 'B' => 1e9,
        '万' if wide => 1e4,
        '亿' if wide => 1e8,
        _ => return None,
    };
    Some((multiplier, c.len_utf8()))
}

/// The bytes the spaces and tabs at the start of `text` take.
fn spaces(text: &str) -> usize {
    text.len() - text.trim_start_matches([' ', '\t']).len()
}

/// `N` or `N.N`, spaces, a unit: the amount and the bytes it took.
fn amount(text: &str, wide: bool) -> Option<(f64, usize)> {
    let mut end = text.bytes().take_while(u8::is_ascii_digit).count();
    if end == 0 {
        return None;
    }
    if let Some(fraction) = text[end..].strip_prefix('.') {
        let digits = fraction.bytes().take_while(u8::is_ascii_digit).count();
        if digits > 0 {
            end += 1 + digits;
        }
    }
    let number: f64 = text[..end].parse().ok()?;
    let gap = spaces(&text[end..]);
    let (multiplier, width) = unit(&text[end + gap..], wide)?;
    Some((number * multiplier, end + gap + width))
}

/// The bytes ` tokens` or ` token` takes at the start of `text`, any case.
fn tokens_word(text: &str) -> Option<usize> {
    let gap = spaces(text);
    let rest = &text[gap..];
    ["tokens", "token"].into_iter().find_map(|word| {
        (rest.is_char_boundary(word.len()) && rest[..word.len()].eq_ignore_ascii_case(word))
            .then_some(gap + word.len())
    })
}

/// Whether `c` continues a word: an ASCII letter, digit or `_`.
fn word_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

/// The amount a `+`, the amount and an optional `tokens` at the start of
/// `text` state, and the rest of `text`.
fn signed(text: &str) -> Option<(f64, &str)> {
    let rest = text.strip_prefix(['+', '＋'])?;
    let (value, used) = amount(rest, true)?;
    let rest = &rest[used..];
    Some((value, &rest[tokens_word(rest).unwrap_or(0)..]))
}

fn leading(text: &str) -> Option<f64> {
    let (value, rest) = signed(text.trim_start())?;
    rest.chars()
        .next()
        .is_none_or(|c| !word_char(c))
        .then_some(value)
}

fn trailing(text: &str) -> Option<f64> {
    let text = text.trim_end();
    let text = text
        .strip_suffix(['.', '!', '?', '。', '！', '？'])
        .unwrap_or(text)
        .trim_end();
    let sign = text.rfind(['+', '＋'])?;
    if text[..sign].chars().next_back().is_some_and(word_char) {
        return None;
    }
    let (value, rest) = signed(&text[sign..])?;
    rest.trim().is_empty().then_some(value)
}

/// Masks fenced code blocks, inline backtick spans, and quoted string literals
/// with spaces (preserving byte length) so verbose `use/spend N tokens` checks
/// ignore code snippets and quoted examples.
fn mask_code_and_quotes(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'`' {
            let mut ticks = 0;
            while i + ticks < bytes.len() && bytes[i + ticks] == b'`' {
                ticks += 1;
            }
            out.extend(std::iter::repeat_n(b' ', ticks));
            i += ticks;
            while i < bytes.len() {
                if bytes[i] == b'`'
                    && bytes[i..].len() >= ticks
                    && bytes[i..i + ticks].iter().all(|&b| b == b'`')
                {
                    out.extend(std::iter::repeat_n(b' ', ticks));
                    i += ticks;
                    break;
                }
                out.push(if bytes[i] == b'\n' { b'\n' } else { b' ' });
                i += 1;
            }
            continue;
        }
        if bytes[i] == b'"' || (bytes[i] == b'\'' && (i == 0 || !bytes[i - 1].is_ascii_alphanumeric())) {
            let quote = bytes[i];
            let mut j = i + 1;
            let mut closed = None;
            while j < bytes.len() {
                let b = bytes[j];
                if b == b'\n' {
                    break;
                }
                if b == b'\\' && j + 1 < bytes.len() && bytes[j + 1] != b'\n' {
                    j += 2;
                    continue;
                }
                if b == quote {
                    closed = Some(j);
                    break;
                }
                j += 1;
            }
            if let Some(end) = closed {
                let span = end - i + 1;
                out.extend(std::iter::repeat_n(b' ', span));
                i = end + 1;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(out).unwrap_or_else(|_| text.to_owned())
}

fn verbose(text: &str) -> Option<f64> {
    let masked = mask_code_and_quotes(text);
    // ASCII lowercasing keeps every byte offset.
    let lower = masked.to_ascii_lowercase();
    for verb in ["use", "spend"] {
        let mut from = 0;
        while let Some(found) = lower[from..].find(verb) {
            let at = from + found;
            from = at + verb.len();
            if lower[..at].chars().next_back().is_some_and(word_char) {
                continue;
            }
            let rest = &masked[from..];
            let gap = spaces(rest);
            if gap == 0 {
                continue;
            }
            let Some((value, used)) = amount(&rest[gap..], false) else {
                continue;
            };
            let rest = &rest[gap + used..];
            if let Some(word) = tokens_word(rest)
                && rest[word..].chars().next().is_none_or(|c| !word_char(c))
            {
                return Some(value);
            }
        }
    }
    None
}

/// The operator's words, when `data` is an operator message: user content
/// whose first block, if any, is not a runtime block.
fn operator_text(data: &InputMessageData) -> Option<String> {
    let user = data.user.as_ref()?;
    if data.blocks.first().is_some_and(|block| {
        let InputBlock::Raw { text, .. } = block;
        text.starts_with("<lacus-")
    }) {
        return None;
    }
    let words: Vec<&str> = user
        .content
        .iter()
        .filter_map(|block| match block {
            ContentBlock::Text { text } if !text.trim_start().starts_with("<lacus-skill ") => {
                Some(text.as_str())
            }
            _ => None,
        })
        .collect();
    Some(words.join("\n"))
}

/// A token count as a model reported it.
fn tokens(value: f64) -> u64 {
    if value.is_finite() && value > 0.0 {
        value.round() as u64
    } else {
        0
    }
}

/// One request's token target.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Run {
    /// The operator message that set it, and the sequence of its
    /// `input/applied`.
    pub input: String,
    pub from: u64,
    pub target: u64,
    /// Output tokens of the branch's requests after `from`.
    pub spent: u64,
    /// Non-reasoning visible output tokens after `from` (used for stall detection).
    pub visible_spent: u64,
    /// Its `kind="start"` block is on the branch. A run without one, such as
    /// one a message written before token targets existed sets, is inert.
    pub started: bool,
    pub continuations: usize,
    /// The output of each turn that ended in the run, oldest first.
    pub outputs: Vec<u64>,
    /// The `reason` of its `kind="end"` block.
    pub ended: Option<String>,
}

impl Run {
    pub fn open(&self) -> bool {
        self.ended.is_none()
    }
    fn reached(&self) -> bool {
        self.spent.saturating_mul(1000) >= self.target.saturating_mul(REACHED_PERMILLE)
    }
    /// Diminishing returns: continued at least [`STALL_AFTER`] times, and the
    /// last two turns each produced under [`STALL_TOKENS`].
    fn stalled(&self) -> bool {
        self.continuations >= STALL_AFTER
            && self.outputs.len() >= 2
            && self.outputs[self.outputs.len() - 2..]
                .iter()
                .all(|output| *output < STALL_TOKENS)
    }
}

/// One branch's token target: the fold of its consumed local events.
#[derive(Default)]
pub struct Budget {
    /// Operator messages not applied yet, and the target each sets.
    written: HashMap<String, Option<u64>>,
    pub run: Option<Run>,
    /// The run's visible spend when the open turn started.
    turn_base: Option<u64>,
    pub turn_end: Option<(u64, TurnStatus)>,
    interrupts: Vec<u64>,
    /// The turn ends a token-target block decided (its `after`), with the
    /// ones this process claimed and is writing.
    decided: BTreeSet<u64>,
    /// Runs whose `kind="start"` block this process claimed and is writing.
    starting: BTreeSet<String>,
}

impl Budget {
    pub fn apply(&mut self, event: &AgentEvent) {
        let sequence = event.sequence;
        match &event.kind {
            EventKind::BranchStart(_) | EventKind::SessionForked(_) => *self = Self::default(),
            EventKind::InputMessage(data) => self.input(&event.id, data),
            EventKind::InputApplied(data) => self.applied(&data.input_id, data.mode, sequence),
            EventKind::InputDeleted(data) => {
                self.written.remove(&data.input_id);
            }
            EventKind::ModelUsage(data) => {
                if let Some(run) = self.open_after(sequence) {
                    let completion = tokens(data.usage.completion_tokens);
                    let reasoning = data.usage.reasoning_tokens.map(tokens).unwrap_or(0);
                    run.spent += completion;
                    run.visible_spent += completion.saturating_sub(reasoning);
                }
            }
            EventKind::TurnStart(_) => {
                self.turn_base = self.run.as_ref().map(|run| run.visible_spent);
            }
            EventKind::TurnEnd(data) => {
                self.turn_end = Some((sequence, TurnStatus::of(&data.outcome)));
                let base = self.turn_base.take().unwrap_or(0);
                if let Some(run) = self.open_after(sequence) {
                    run.outputs.push(run.visible_spent.saturating_sub(base));
                }
            }
            EventKind::StopInterrupt(data) if data.scope == InterruptScope::Turn => {
                self.interrupts.push(sequence);
            }
            _ => {}
        }
    }

    /// The open run, when `sequence` follows its start.
    fn open_after(&mut self, sequence: u64) -> Option<&mut Run> {
        self.run
            .as_mut()
            .filter(|run| run.open() && sequence > run.from)
    }

    fn input(&mut self, id: &str, data: &InputMessageData) {
        if let Some(text) = operator_text(data) {
            self.written.insert(id.to_owned(), parse_target(&text));
            return;
        }
        for block in &data.blocks {
            let InputBlock::Raw { text, .. } = block;
            let Some(attrs) = marker_of(text, ELEMENT) else {
                continue;
            };
            if let Some(after) = attrs.get("after").and_then(|value| sequence_of(value)) {
                self.decided.insert(after);
            }
            let Some(run) = self
                .run
                .as_mut()
                .filter(|run| attrs.get("input") == Some(&run.input))
            else {
                continue;
            };
            match attrs.get("kind").map(String::as_str) {
                Some("start") => {
                    run.started = true;
                    self.starting.remove(&run.input);
                }
                Some("continuation") if run.open() => run.continuations += 1,
                Some("end") if run.open() => {
                    run.ended = Some(attrs.get("reason").cloned().unwrap_or_default());
                }
                _ => {}
            }
        }
    }

    /// An operator message taken: one that sets a target starts a run; one
    /// that does not ends the run, unless it steers the running turn.
    fn applied(&mut self, id: &str, mode: Option<InputMode>, sequence: u64) {
        let Some(target) = self.written.remove(id) else {
            return;
        };
        match target {
            Some(target) => {
                self.run = Some(Run {
                    input: id.to_owned(),
                    from: sequence,
                    target,
                    spent: 0,
                    visible_spent: 0,
                    started: false,
                    continuations: 0,
                    outputs: Vec::new(),
                    ended: None,
                });
                self.turn_base = Some(0);
            }
            None if mode != Some(InputMode::Steer) => self.run = None,
            None => {}
        }
    }

    /// The open run that still needs its `kind="start"` block, unless this
    /// process is writing it.
    pub fn unstarted(&self) -> Option<&Run> {
        self.run
            .as_ref()
            .filter(|run| run.open() && !run.started && !self.starting.contains(&run.input))
    }

    /// Claims the start block of the run `input` set: the block to write, at
    /// most once, though other events arrive before it is consumed.
    pub fn take_start(&mut self, input: &str) -> Option<InputMessageData> {
        let start = self
            .unstarted()
            .filter(|run| run.input == input)
            .map(start_input)?;
        self.starting.insert(input.to_owned());
        Some(start)
    }

    /// Releases the `kind="start"` claim of `input` after its write failed, so
    /// a later event can try it again.
    pub fn release_start(&mut self, id: &str) {
        self.starting.remove(id);
    }

    /// Claims the decision owed for the turn that ended at `end`: the block
    /// to write, at most once, though other events arrive before it is
    /// consumed.
    pub fn take_decision(&mut self, goal: &Fold, end: u64) -> Option<InputMessageData> {
        let (at, decision) = decide(self, goal).filter(|(at, _)| *at == end)?;
        let run = self.run.as_ref()?;
        let input = match decision {
            Decision::Continue { count } => continuation_input(run, count, at),
            Decision::End { reason } => end_input(run, reason, at),
        };
        self.decided.insert(at);
        Some(input)
    }

    /// Releases the decision claim for the turn end `end` after its write
    /// failed, so a later event can try it again.
    pub fn release_decision(&mut self, end: u64) {
        self.decided.remove(&end);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Decision {
    Continue { count: usize },
    End { reason: &'static str },
}

/// What the token target does after the latest `turn/end`, over the folds as
/// consumed: the turn end it decides, and the decision. A running goal
/// continues the branch itself, so the run then only records reaching its
/// target.
pub fn decide(budget: &Budget, goal: &Fold) -> Option<(u64, Decision)> {
    let run = budget
        .run
        .as_ref()
        .filter(|run| run.open() && run.started)?;
    let (end, status) = budget.turn_end?;
    if end <= run.from || budget.decided.contains(&end) {
        return None;
    }
    let decision =
        if status == TurnStatus::Cancelled || budget.interrupts.iter().any(|at| *at > run.from) {
            Decision::End {
                reason: "interrupted",
            }
        } else if status == TurnStatus::Failed {
            Decision::End { reason: "failed" }
        } else if run.reached() {
            Decision::End { reason: "reached" }
        } else if goal.turn_open() || goal.pending_driving() || goal.running() {
            return None;
        } else if run.stalled() {
            Decision::End { reason: "stalled" }
        } else {
            Decision::Continue {
                count: run.continuations + 1,
            }
        };
    Some((end, decision))
}

/// `n` with a comma between each group of three digits.
fn grouped(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            out.push(',');
        }
        out.push(digit);
    }
    out
}

fn block(attrs: &[(&str, String)], body: &str) -> InputBlock {
    let attrs: Vec<String> = attrs
        .iter()
        .map(|(name, value)| format!("{name}=\"{}\"", escape(value)))
        .collect();
    InputBlock::Raw {
        text: format!("<{ELEMENT} {}>\n{body}\n</{ELEMENT}>", attrs.join(" ")),
        key: None,
        retire: false,
    }
}

fn input(block: InputBlock, mode: InputMode) -> InputMessageData {
    InputMessageData {
        submission_id: Some(format!("budget:{}", uuid::Uuid::new_v4())),
        user: None,
        blocks: vec![block],
        mode: Some(mode),
    }
}

/// The share of the target spent, in whole percent.
fn percent(run: &Run) -> u64 {
    run.spent.saturating_mul(100) / run.target.max(1)
}

/// The block confirming `run`'s target, beside the turn its message drives.
fn start_input(run: &Run) -> InputMessageData {
    input(
        block(
            &[
                ("kind", "start".into()),
                ("input", run.input.clone()),
                ("target", run.target.to_string()),
            ],
            &format!(
                "The operator set a token target for this request: about {} output tokens. Plan the work to use that budget productively. When a turn ends below 90% of it, you are continued automatically.",
                grouped(run.target)
            ),
        ),
        InputMode::Append,
    )
}

/// The input that continues `run` after the turn that ended at `after`.
fn continuation_input(run: &Run, count: usize, after: u64) -> InputMessageData {
    input(
        block(
            &[
                ("kind", "continuation".into()),
                ("input", run.input.clone()),
                ("target", run.target.to_string()),
                ("spent", run.spent.to_string()),
                ("count", count.to_string()),
                ("after", after.to_string()),
            ],
            &format!(
                "Token target: {} of {} output tokens spent ({}%). Keep working on the operator's request toward the target: go deeper, cover more, verify and refine, and do not restate finished work. You are continued until about 90% of the target is spent or your turns stop producing new work.",
                grouped(run.spent),
                grouped(run.target),
                percent(run)
            ),
        ),
        InputMode::Queue,
    )
}

/// The block that ends `run` for `reason` after the turn that ended at
/// `after`.
fn end_input(run: &Run, reason: &str, after: u64) -> InputMessageData {
    let spent = format!(
        "{} of {} output tokens spent",
        grouped(run.spent),
        grouped(run.target)
    );
    let body = match reason {
        "reached" => format!(
            "The token target is reached: {spent}. There are no more automatic continuations."
        ),
        "stalled" => format!(
            "The token target run ended early because the last continued turns produced little new work: {spent}."
        ),
        "interrupted" => {
            format!("The token target run ended because the operator stopped the turn: {spent}.")
        }
        _ => format!("The token target run ended because a turn failed: {spent}."),
    };
    input(
        block(
            &[
                ("kind", "end".into()),
                ("input", run.input.clone()),
                ("reason", reason.to_owned()),
                ("target", run.target.to_string()),
                ("spent", run.spent.to_string()),
                ("after", after.to_string()),
            ],
            &body,
        ),
        InputMode::Append,
    )
}
