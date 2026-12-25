//! Repeat's model-facing texts ([Repeat](../../../docs/design/plugins/Repeat.md)
//! §3): the change inputs and their `<lacus-repeat>` blocks, the guide entry,
//! and the `schedule_wakeup` declaration, results and refusals.

use lacus_agent_types::{ContentBlock, InputBlock, InputMessageData, InputMode, UserInput};
use serde_json::{Value, json};

/// The marker every Repeat block opens with.
pub const MARKER: &str = "lacus-repeat";
/// The key of the loop block: a later set supersedes it, a clear retires it.
pub const LOOP_KEY: &str = "repeat:loop";

/// The longest prompt a loop runs, in characters.
pub const PROMPT_LIMIT: usize = 4000;
/// The longest reason `schedule_wakeup` takes, in characters.
pub const REASON_LIMIT: usize = 200;
/// The interval of a loop the user times, in seconds: one minute to one day.
pub const EVERY_MIN: u64 = 60;
pub const EVERY_MAX: u64 = 86_400;
/// The delay the model picks for the next run, in seconds; others are clamped.
pub const DELAY_MIN: u64 = 60;
pub const DELAY_MAX: u64 = 3_600;
/// A loop ends by itself this long after it was set: seven days.
pub const LIFETIME_MS: u64 = 7 * 24 * 3_600 * 1_000;

/// The tool that paces a loop.
pub const TOOL: &str = "schedule_wakeup";

/// Why a loop ended, as its clear block names it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum End {
    /// The user stopped it.
    User,
    /// The model ended it with `stop: true`.
    Model,
    /// A run of a loop the model paces ended without scheduling another.
    Unscheduled,
    /// Seven days passed.
    Expired,
    /// The loop came with the facts of the Session this one was forked from.
    Forked,
}

impl End {
    pub fn name(self) -> &'static str {
        match self {
            End::User => "user",
            End::Model => "model",
            End::Unscheduled => "unscheduled",
            End::Expired => "expired",
            End::Forked => "forked",
        }
    }
}

/// Encodes text placed inside a block body or attribute, so user and model
/// text cannot forge a block. The encoding is reversible.
pub fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// Encodes text placed inside a block attribute, additionally escaping line
/// breaks so the opening `<lacus-repeat ...>` tag stays on a single line.
fn escape_attr(text: &str) -> String {
    escape(text).replace('\r', "&#13;").replace('\n', "&#10;")
}

/// The inverse of [`escape`] and [`escape_attr`].
pub fn unescape(text: &str) -> String {
    text.replace("&#10;", "\n")
        .replace("&#13;", "\r")
        .replace("&quot;", "\"")
        .replace("&gt;", ">")
        .replace("&lt;", "<")
        .replace("&amp;", "&")
}

/// `90 seconds`, `5 minutes`, `1 hour`, `2 days`: the largest whole unit.
pub fn interval(seconds: u64) -> String {
    let (count, unit) = if seconds >= 86_400 && seconds.is_multiple_of(86_400) {
        (seconds / 86_400, "day")
    } else if seconds >= 3_600 && seconds.is_multiple_of(3_600) {
        (seconds / 3_600, "hour")
    } else if seconds >= 60 && seconds.is_multiple_of(60) {
        (seconds / 60, "minute")
    } else {
        (seconds, "second")
    };
    if count == 1 {
        format!("1 {unit}")
    } else {
        format!("{count} {unit}s")
    }
}

/// A block: its attributes in order, its body lines, and its key.
struct Block {
    attrs: Vec<(&'static str, String)>,
    body: Vec<String>,
    key: Option<&'static str>,
    retire: bool,
}

impl Block {
    fn new(attrs: Vec<(&'static str, String)>, body: Vec<String>) -> Self {
        Self {
            attrs,
            body,
            key: None,
            retire: false,
        }
    }

    fn text(&self) -> String {
        let attrs: Vec<String> = self
            .attrs
            .iter()
            .map(|(name, value)| format!("{name}=\"{}\"", escape_attr(value)))
            .collect();
        format!(
            "<{MARKER} {}>\n{}\n</{MARKER}>",
            attrs.join(" "),
            self.body.join("\n")
        )
    }

    fn raw(&self) -> InputBlock {
        InputBlock::Raw {
            text: self.text(),
            key: self.key.map(str::to_owned),
            retire: self.retire,
        }
    }
}

/// One `input/message` Repeat writes, with its submission id
/// (`repeat:<uuid>`) and, for a run, the prompt as the user's words.
fn input(blocks: Vec<Block>, prompt: Option<&str>, mode: InputMode) -> InputMessageData {
    InputMessageData {
        submission_id: Some(format!("repeat:{}", uuid::Uuid::new_v4())),
        user: prompt.map(|prompt| UserInput {
            content: vec![ContentBlock::Text {
                text: prompt.to_owned(),
            }],
        }),
        blocks: blocks.into_iter().map(|block| block.raw()).collect(),
        mode: Some(mode),
    }
}

fn every_attr(every: Option<u64>) -> String {
    every.map_or_else(|| "model".to_owned(), |every| every.to_string())
}

fn run_block(branch: &str, run: u64, every: Option<u64>) -> Block {
    let body = match every {
        Some(every) => format!(
            "Run {run} of the loop on branch {branch}, every {}. If the task is done for good, call {TOOL} with stop: true to end the loop.",
            interval(every)
        ),
        None => format!(
            "Run {run} of the loop on branch {branch}. Before you end this run, call {TOOL} with the delay until the next run, or with stop: true."
        ),
    };
    Block::new(
        vec![
            ("kind", "run".to_owned()),
            ("run", run.to_string()),
            ("branch", branch.to_owned()),
        ],
        vec![body],
    )
}

/// The input that starts a loop: its block, which stays in effect, and the
/// first run, so the prompt runs at once.
pub fn set(branch: &str, prompt: &str, every: Option<u64>) -> InputMessageData {
    let rule = match every {
        Some(every) => format!(
            "The user started a loop on branch {branch}: the prompt below runs now and again every {} while Lacus is open, until the user stops it or seven days pass.",
            interval(every)
        ),
        None => format!(
            "The user started a loop on branch {branch} without an interval: the prompt below runs now, and again when you choose, while Lacus is open, until it ends or seven days pass. End each run with {TOOL}: the seconds until the next run ({DELAY_MIN} to {DELAY_MAX}) and a short reason the user sees, or stop: true when the task is done or no longer needs checking. A run that calls neither ends the loop."
        ),
    };
    let mut state = Block::new(
        vec![
            ("kind", "loop".to_owned()),
            ("op", "set".to_owned()),
            ("every", every_attr(every)),
            ("branch", branch.to_owned()),
        ],
        vec![rule, "Prompt:".to_owned(), escape(prompt)],
    );
    state.key = Some(LOOP_KEY);
    input(
        vec![state, run_block(branch, 1, every)],
        Some(prompt),
        InputMode::Queue,
    )
}

/// One scheduled run of the loop's prompt.
pub fn run(branch: &str, prompt: &str, run: u64, every: Option<u64>) -> InputMessageData {
    input(
        vec![run_block(branch, run, every)],
        Some(prompt),
        InputMode::Queue,
    )
}

/// The next run the model scheduled; it starts no turn.
pub fn wake(branch: &str, at: u64, delay: u64, reason: &str) -> InputMessageData {
    let mut body = format!(
        "The next run of the loop on branch {branch} is in {}.",
        interval(delay)
    );
    if !reason.is_empty() {
        body.push_str(" Reason: ");
        body.push_str(&escape(reason));
    }
    input(
        vec![Block::new(
            vec![
                ("kind", "wake".to_owned()),
                ("at", at.to_string()),
                ("delay", delay.to_string()),
                ("branch", branch.to_owned()),
            ],
            vec![body],
        )],
        None,
        InputMode::Append,
    )
}

/// The end of the loop: its block retires, so the loop is gone from the
/// context after this. It starts no turn.
pub fn clear(branch: &str, end: End, reason: &str) -> InputMessageData {
    let body = match end {
        End::User => format!(
            "The user stopped the loop on branch {branch}. Do not run its prompt again unless asked."
        ),
        End::Model if reason.is_empty() => format!("You ended the loop on branch {branch}."),
        End::Model => format!("You ended the loop on branch {branch}: {}", escape(reason)),
        End::Unscheduled => {
            format!("The loop on branch {branch} ended: its last run did not call {TOOL}.")
        }
        End::Expired => format!("The loop on branch {branch} ended after seven days."),
        End::Forked => format!(
            "The loop above belongs to the session this one was forked from and does not run on branch {branch} here. Do not run its prompt unless asked."
        ),
    };
    let mut attrs = vec![
        ("kind", "loop".to_owned()),
        ("op", "clear".to_owned()),
        ("reason", end.name().to_owned()),
    ];
    if end == End::Model && !reason.is_empty() {
        attrs.push(("note", reason.to_owned()));
    }
    attrs.push(("branch", branch.to_owned()));
    let mut block = Block::new(attrs, vec![body]);
    block.key = Some(LOOP_KEY);
    block.retire = true;
    input(vec![block], None, InputMode::Append)
}

/// The guide entry for `<lacus-repeat>` blocks.
pub const ENTRY: &str = r#"<lacus-repeat kind="loop" op="set" every="300" branch="main">: the user's /loop on that branch, a prompt that runs again on a schedule while Lacus is open: every so many seconds, or, with every="model", when you choose. A message with a <lacus-repeat kind="run"> block is one scheduled run of that prompt: do the task against the current state, and keep the reply short when nothing changed. In a loop you pace, end each run with schedule_wakeup. kind="wake" records the next run you scheduled; op="clear" means the loop ended and its prompt does not run again."#;

pub const TOOL_DESCRIPTION: &str = "Pace the user's /loop on your branch. In a loop the user started without an interval, call it before you end each run: delaySeconds is the wait until the next run (60 to 3600; pick it from how fast what you watch changes) and reason one short sentence the user sees. Call it with stop: true, in either kind of loop, when the task is done or no longer needs checking. It does not start a loop.";

pub fn tool_schema() -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "properties": {
            "delaySeconds": {
                "type": "integer",
                "minimum": DELAY_MIN,
                "maximum": DELAY_MAX,
                "description": "Seconds until the next run."
            },
            "reason": {
                "type": "string",
                "maxLength": REASON_LIMIT,
                "description": "One short sentence on why this delay, or why the loop ends. The user sees it."
            },
            "stop": {
                "type": "boolean",
                "description": "End the loop instead of scheduling a run."
            }
        }
    })
}

pub const NO_LOOP: &str = "No loop is running on this branch: schedule_wakeup paces a /loop the user started and does not start one.";
pub const INVALID: &str = "schedule_wakeup takes delaySeconds, a whole number of seconds from 60 to 3600, with a reason of at most 200 characters, or stop: true.";
pub const ENDED: &str = "The loop has ended.";

pub fn fixed(every: u64) -> String {
    format!(
        "This loop runs every {} by itself: schedule_wakeup only ends it, with stop: true.",
        interval(every)
    )
}

pub fn scheduled(delay: u64) -> String {
    format!("The next run is in {}.", interval(delay))
}
