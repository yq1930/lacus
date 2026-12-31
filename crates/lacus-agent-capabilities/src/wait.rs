//! The `wait` tool, see `docs/architecture/rust-agent/plugins/Wait.md`; definition, rules
//! and content copy TS `packages/agent/src/tool/wait-plugin.ts`.
//!
//! `WaitPlugin` (Session) contributes the tool; `WaitBranchPlugin` provides
//! `B:Wait`, which records the background completion notifications and
//! steers dispatched on its branch between `turn/start` and `turn/end` (the
//! input that opened the turn comes before `turn/start`, so it never ends a
//! wait, as TS only commits inputs of a running turn).
use crate::{
    host::{HostError, HostFuture, ToolExecutionContext},
    timeline_tree::TreeCommands,
    tool_registry::{ToolContribution, ToolHandler, ToolRegistry, definition},
    workspace_tools::background::{WAKE_TASK_TAG, tagged},
};
use lacus_agent_runtime::{
    AgentBuilder, AgentError, CAPABILITY_RELOADING, Dispatcher, Names, Timeline, TimelineQuery,
    TimelineQueryDirection, TimelineQueryOrderBy, TimelineQueryScope,
};
use lacus_agent_types::*;
use rutis::Ctx;
use rutis::host::{BoxFuture, CtxHost, DynPlugin, Effect, Key, TypeKey};
use serde_json::{Value, json};
use std::{
    collections::VecDeque,
    num::NonZeroU64,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;

const WAIT_TOOL: &str = "wait";
const DEFAULT_TIMEOUT_MS: u64 = 300_000;

/// The Wait plugin: the Session tool and the branch part.
pub fn feature() -> lacus_agent_runtime::Feature {
    lacus_agent_runtime::Feature::new("Wait")
        .session("Wait", |names| Ok(Box::new(WaitPlugin::new(names)?)))
        .branch("WaitBranch", |names| {
            Ok(Box::new(WaitBranchPlugin::new(names)?))
        })
}

/// Installs Wait in the profile.
pub fn install(builder: &mut AgentBuilder) {
    builder.require_feature(feature());
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Arrival {
    BackgroundTask(String),
    Steer,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct PendingArrival {
    input_id: String,
    arrival: Arrival,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WaitResult {
    Notification {
        task_ids: Vec<String>,
        waited_ms: u64,
    },
    UserSteer {
        waited_ms: u64,
    },
    Timeout {
        waited_ms: u64,
    },
    Interrupted {
        waited_ms: u64,
    },
}

/// Another `wait` is running on this branch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AlreadyWaiting;

#[derive(Default)]
struct State {
    pending: VecDeque<PendingArrival>,
    waiting: bool,
    /// Between a dispatched `turn/start` and its `turn/end`.
    open: bool,
}

pub struct Wait {
    state: Mutex<State>,
    arrived: Notify,
}

impl Wait {
    /// The last `turn/start` or `turn/end` of this branch decides whether a
    /// turn is open.
    async fn rebuild(&self, timeline: &Timeline) -> lacus_agent_runtime::Result<u64> {
        let reply = timeline
            .query(TimelineQuery {
                omit_request_bodies: false,
                scope: TimelineQueryScope::Branch,
                include_publishing: true,
                from_event: None,
                from_sequence: None,
                order_by: TimelineQueryOrderBy::Sequence,
                direction: TimelineQueryDirection::Descending,
                kinds: vec!["turn/start".into(), "turn/end".into()],
                flags: Vec::new(),
                event_id: None,
                predicate: None,
                limit: NonZeroU64::MIN,
                offset: 0,
            })
            .await?;
        let open = matches!(
            reply.events.first().map(|event| &event.kind),
            Some(EventKind::TurnStart(_))
        );
        self.state.lock().unwrap().open = open;
        Ok(reply.through)
    }
    fn consume(&self, event: &AgentEvent) {
        let mut state = self.state.lock().unwrap();
        match &event.kind {
            EventKind::TurnStart(_) => state.open = true,
            EventKind::TurnEnd(_) => {
                state.open = false;
                state.pending.clear();
            }
            EventKind::InputMessage(_) if !state.open => {}
            EventKind::InputMessage(data) => {
                let arrival = if let Some(task_id) = tagged(event, WAKE_TASK_TAG) {
                    Arrival::BackgroundTask(task_id.to_owned())
                } else if let Some(session_id) = agent_report_session(data) {
                    Arrival::BackgroundTask(session_id)
                } else if data.effective_mode() == InputMode::Steer {
                    Arrival::Steer
                } else {
                    return;
                };
                state.pending.push_back(PendingArrival {
                    input_id: event.id.clone(),
                    arrival,
                });
                drop(state);
                self.arrived.notify_waiters();
            }
            EventKind::InputConsumed(data) => {
                state
                    .pending
                    .retain(|entry| entry.input_id != data.input_id);
            }
            EventKind::InputDeleted(data) => {
                state
                    .pending
                    .retain(|entry| entry.input_id != data.input_id);
            }
            _ => {}
        }
    }

    /// TS `takeMatchingInput`: any steer first, then a matching task.
    fn take_matching(&self, wanted: &[String]) -> Option<PendingArrival> {
        let mut state = self.state.lock().unwrap();
        let index = state
            .pending
            .iter()
            .position(|entry| entry.arrival == Arrival::Steer)
            .or_else(|| {
                state.pending.iter().position(|entry| match &entry.arrival {
                    Arrival::BackgroundTask(id) => {
                        wanted.is_empty() || wanted.iter().any(|target| target == id)
                    }
                    Arrival::Steer => false,
                })
            })?;
        state.pending.remove(index)
    }

    fn restore_pending(&self, entries: Vec<PendingArrival>) {
        if entries.is_empty() {
            return;
        }
        let mut state = self.state.lock().unwrap();
        for entry in entries.into_iter().rev() {
            state.pending.push_front(entry);
        }
    }

    /// Waits for the next matching arrival, the timeout or `cancel`.
    pub async fn wait(
        &self,
        task_id: Option<&str>,
        timeout: Duration,
        cancel: CancellationToken,
    ) -> Result<WaitResult, AlreadyWaiting> {
        let wanted: Vec<String> = task_id.map(str::to_owned).into_iter().collect();
        self.wait_many(&wanted, false, timeout, cancel).await
    }

    /// Waits for one (`wait_all == false`) or all (`wait_all == true`) matching
    /// background task / subagent completions, a user steer, timeout, or cancel.
    pub async fn wait_many(
        &self,
        task_ids: &[String],
        wait_all: bool,
        timeout: Duration,
        cancel: CancellationToken,
    ) -> Result<WaitResult, AlreadyWaiting> {
        {
            let mut state = self.state.lock().unwrap();
            if state.waiting {
                return Err(AlreadyWaiting);
            }
            state.waiting = true;
        }
        struct Release<'a>(&'a Mutex<State>);
        impl Drop for Release<'_> {
            fn drop(&mut self) {
                self.0.lock().unwrap().waiting = false;
            }
        }
        let _release = Release(&self.state);
        let started = Instant::now();
        let waited = || started.elapsed().as_millis() as u64;
        if cancel.is_cancelled() {
            return Ok(WaitResult::Interrupted {
                waited_ms: waited(),
            });
        }
        let mut remaining: Vec<String> = Vec::new();
        for id in task_ids {
            if !remaining.iter().any(|existing| existing == id) {
                remaining.push(id.clone());
            }
        }
        let mut arrived_entries: Vec<PendingArrival> = Vec::new();
        let mut arrived_ids: Vec<String> = Vec::new();
        let deadline = tokio::time::sleep(timeout);
        tokio::pin!(deadline);
        loop {
            let arrived = self.arrived.notified();
            tokio::pin!(arrived);
            arrived.as_mut().enable();
            let filter = if wait_all && !remaining.is_empty() {
                remaining.as_slice()
            } else {
                task_ids
            };
            if let Some(entry) = self.take_matching(filter) {
                match &entry.arrival {
                    Arrival::Steer => {
                        // Put back any already-arrived task completions collected
                        // in `mode: "all"` so a subsequent `wait` never loses them.
                        self.restore_pending(arrived_entries);
                        return Ok(WaitResult::UserSteer {
                            waited_ms: waited(),
                        });
                    }
                    Arrival::BackgroundTask(id) => {
                        let id = id.clone();
                        arrived_entries.push(entry);
                        if !arrived_ids.iter().any(|existing| existing == &id) {
                            arrived_ids.push(id.clone());
                        }
                        if !wait_all || remaining.is_empty() {
                            return Ok(WaitResult::Notification {
                                task_ids: arrived_ids,
                                waited_ms: waited(),
                            });
                        }
                        remaining.retain(|target| target != &id);
                        if remaining.is_empty() {
                            return Ok(WaitResult::Notification {
                                task_ids: arrived_ids,
                                waited_ms: waited(),
                            });
                        }
                        continue;
                    }
                }
            }
            tokio::select! {
                _ = &mut arrived => {}
                _ = &mut deadline => {
                    if !arrived_ids.is_empty() {
                        return Ok(WaitResult::Notification {
                            task_ids: arrived_ids,
                            waited_ms: waited(),
                        });
                    }
                    return Ok(WaitResult::Timeout { waited_ms: waited() });
                }
                _ = cancel.cancelled() => {
                    self.restore_pending(arrived_entries);
                    return Ok(WaitResult::Interrupted { waited_ms: waited() });
                }
            }
        }
    }
}

/// Extracts the member `session` attribute from a `<lacus-agent-report ...>`
/// block so `wait` recognizes subagent completions as task notifications rather
/// than generic user steers.
fn agent_report_session(data: &InputMessageData) -> Option<String> {
    if data.user.is_some() {
        return None;
    }
    for block in &data.blocks {
        let InputBlock::Raw { text, .. } = block;
        let Some(rest) = text.strip_prefix("<lacus-agent-report ") else {
            continue;
        };
        let Some(tag_end) = rest.find('>') else {
            continue;
        };
        let attrs = &rest[..tag_end];
        let marker = "session=\"";
        if let Some(start) = attrs.find(marker) {
            let value_rest = &attrs[start + marker.len()..];
            if let Some(end) = value_rest.find('"') {
                let id = &value_rest[..end];
                if !id.is_empty() {
                    return Some(id.to_owned());
                }
            }
        }
    }
    None
}

fn wait_definition() -> ToolDefinition {
    let mut definition = definition(
        WAIT_TOOL,
        "Wait until one or more background tasks (exec taskIds or Collaboration member sessionIds) finish, the user or a line of this session sends you a steer, or the timeout elapses. Pass taskId for one task, taskIds + mode (\"any\" or \"all\") for multiple tasks, or omit both to wake on any.",
        json!({
            "type": "object",
            "properties": {
                "taskId": {
                    "type": "string",
                    "minLength": 1,
                    "description": "Optional single background task id or member sessionId to wait for. Omit to wait for any background task."
                },
                "taskIds": {
                    "type": "array",
                    "items": { "type": "string", "minLength": 1 },
                    "description": "Optional list of background task ids or member sessionIds to wait for."
                },
                "mode": {
                    "type": "string",
                    "enum": ["any", "all"],
                    "default": "any",
                    "description": "When taskIds is provided: \"any\" wakes on the first completion (default); \"all\" waits until every listed task completes or timeout/steer occurs."
                },
                "timeoutMs": {
                    "type": "integer",
                    "minimum": 1,
                    "maximum": DEFAULT_TIMEOUT_MS,
                    "default": DEFAULT_TIMEOUT_MS,
                    "description": "Wait timeout in milliseconds, from 1 through 300000 inclusive. Default: 300000. This limits the wait call, not the background task."
                }
            }
        }),
    );
    definition.source = ToolSource::Extension;
    definition.risk = Some("session".into());
    definition
}

struct WaitTool(Arc<TreeCommands>);
impl WaitTool {
    async fn run(
        &self,
        call: ToolCall,
        context: ToolExecutionContext,
        cancel: CancellationToken,
    ) -> Result<ToolResult, HostError> {
        let task_id = match call.input.get("taskId") {
            None => None,
            Some(Value::String(id)) if !id.is_empty() => Some(id.clone()),
            Some(Value::String(_)) => {
                return Ok(ToolResult::error("wait taskId must be a non-empty string."));
            }
            Some(_) => return Ok(ToolResult::error("wait taskId must be a string.")),
        };
        let mut task_ids: Vec<String> = match call.input.get("taskIds") {
            None => Vec::new(),
            Some(Value::Array(items)) => {
                let mut ids = Vec::with_capacity(items.len());
                for item in items {
                    let Some(id) = item.as_str().filter(|s| !s.is_empty()) else {
                        return Ok(ToolResult::error(
                            "wait taskIds must be an array of non-empty strings.",
                        ));
                    };
                    if !ids.iter().any(|existing| existing == id) {
                        ids.push(id.to_owned());
                    }
                }
                ids
            }
            Some(_) => return Ok(ToolResult::error("wait taskIds must be an array of strings.")),
        };
        if let Some(single) = task_id
            && !task_ids.iter().any(|existing| existing == &single)
        {
            task_ids.push(single);
        }
        let wait_all = match call.input.get("mode") {
            None => false,
            Some(Value::String(mode)) if mode == "any" => false,
            Some(Value::String(mode)) if mode == "all" => true,
            Some(_) => return Ok(ToolResult::error("wait mode must be \"any\" or \"all\".")),
        };
        let timeout_ms = match call.input.get("timeoutMs") {
            None => DEFAULT_TIMEOUT_MS,
            Some(value) => match value.as_f64() {
                Some(ms) if ms.fract() == 0.0 && ms > 0.0 && ms <= DEFAULT_TIMEOUT_MS as f64 => {
                    ms as u64
                }
                Some(ms) if ms.fract() == 0.0 && ms > DEFAULT_TIMEOUT_MS as f64 => {
                    return Ok(ToolResult::error(format!(
                        "wait timeoutMs must be less than or equal to {DEFAULT_TIMEOUT_MS}."
                    )));
                }
                _ => {
                    return Ok(ToolResult::error(
                        "wait timeoutMs must be a positive integer.",
                    ));
                }
            },
        };
        let wait = self
            .0
            .get(&context.branch_id)
            .and_then(|branch| branch.service::<Wait>())
            .map_err(|error| match error {
                AgentError::Reloading(_) => HostError::Cancelled(CAPABILITY_RELOADING.into()),
                error => HostError::failed(error.to_string()),
            })?;
        let Ok(result) = wait
            .wait_many(
                &task_ids,
                wait_all,
                Duration::from_millis(timeout_ms),
                cancel,
            )
            .await
        else {
            return Ok(ToolResult::error(
                "wait is already running in this session.",
            ));
        };
        let (content, structured) = match &result {
            WaitResult::Notification {
                task_ids: arrived,
                waited_ms,
            } => {
                let remaining: Vec<String> = if wait_all {
                    task_ids
                        .iter()
                        .filter(|id| !arrived.iter().any(|done| done == *id))
                        .cloned()
                        .collect()
                } else {
                    Vec::new()
                };
                if remaining.is_empty() {
                    (
                        format!("wait ended: notification ({})", arrived.join(", ")),
                        json!({"reason": "notification", "taskIds": arrived, "waitedMs": waited_ms}),
                    )
                } else {
                    (
                        format!(
                            "wait ended: partial notification (arrived: {}; still running: {})",
                            arrived.join(", "),
                            remaining.join(", ")
                        ),
                        json!({"reason": "timeout", "taskIds": arrived, "remainingTaskIds": remaining, "waitedMs": waited_ms}),
                    )
                }
            }
            WaitResult::UserSteer { waited_ms } => (
                "wait ended: steer".into(),
                json!({"reason": "user_steer", "waitedMs": waited_ms}),
            ),
            WaitResult::Interrupted { waited_ms } => (
                "wait ended: interrupted".into(),
                json!({"reason": "interrupted", "waitedMs": waited_ms}),
            ),
            WaitResult::Timeout { waited_ms } => (
                "wait ended: timeout".into(),
                json!({"reason": "timeout", "waitedMs": waited_ms}),
            ),
        };
        let Value::Object(structured) = structured else {
            unreachable!("literal object")
        };
        Ok(ToolResult {
            structured_content: Some(structured),
            ..ToolResult::text(content)
        })
    }
}
impl ToolHandler for WaitTool {
    fn execute(
        &self,
        call: ToolCall,
        context: ToolExecutionContext,
        cancel: CancellationToken,
    ) -> HostFuture<'_, ToolResult> {
        Box::pin(self.run(call, context, cancel))
    }
}

pub struct WaitPlugin {
    tree: Key<TreeCommands>,
    tools: Key<ToolRegistry>,
}
impl WaitPlugin {
    pub fn new(names: &Names<'_>) -> rutis::Result<Self> {
        Ok(Self {
            tree: names.key()?,
            tools: names.key()?,
        })
    }
}
impl DynPlugin for WaitPlugin {
    fn name(&self) -> &str {
        "Wait"
    }
    fn injects(&self) -> Vec<TypeKey> {
        vec![self.tree.erase(), self.tools.erase()]
    }
    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        Box::pin(async move {
            let tree = ctx.require_at(&self.tree)?;
            let tools = ctx.require_at(&self.tools)?;
            tools.register(
                ctx,
                ToolContribution {
                    definition: wait_definition(),
                    handler: Arc::new(WaitTool(tree)),
                },
            )?;
            Ok(Effect::Done)
        })
    }
}
pub struct WaitBranchPlugin {
    timeline: Key<Timeline>,
    dispatcher: Key<Dispatcher>,
    wait: Key<Wait>,
}
impl WaitBranchPlugin {
    pub fn new(names: &Names<'_>) -> rutis::Result<Self> {
        Ok(Self {
            timeline: names.key()?,
            dispatcher: names.key()?,
            wait: names.key()?,
        })
    }
}
impl DynPlugin for WaitBranchPlugin {
    fn name(&self) -> &str {
        "WaitBranch"
    }
    fn injects(&self) -> Vec<TypeKey> {
        vec![self.timeline.erase(), self.dispatcher.erase()]
    }
    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        Box::pin(async move {
            let timeline = ctx.require_at(&self.timeline)?;
            let dispatcher = ctx.require_at(&self.dispatcher)?;
            let wait = Arc::new(Wait {
                state: Mutex::new(State::default()),
                arrived: Notify::new(),
            });
            let rebuild = wait.clone();
            let consumer = wait.clone();
            dispatcher
                .consume(
                    ctx,
                    "Wait".into(),
                    [
                        "input/message",
                        "input/consumed",
                        "input/deleted",
                        "turn/start",
                        "turn/end",
                    ]
                    .map(String::from)
                    .to_vec(),
                    Arc::new(move || {
                        let rebuild = rebuild.clone();
                        let timeline = timeline.clone();
                        Box::pin(async move { rebuild.rebuild(&timeline).await })
                    }),
                    Arc::new(move |event| {
                        consumer.consume(&event);
                        Box::pin(async { Ok(()) })
                    }),
                )
                .await?;
            ctx.provide_at(self.wait.clone(), wait)?;
            Ok(Effect::Done)
        })
    }
}
