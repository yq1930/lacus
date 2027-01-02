//! Planning ([design](../../../docs/design/plugins/Planning.md)): the task list
//! (`todo_write`) and plan mode (`session.plan.*`, `exit_plan_mode`). Both keep
//! their state as keyed blocks of the branch's own inputs, so the model reads
//! the latest of each in context, compaction replays it, and the state is
//! rebuilt by reading the branch's inputs back. The only memory the part
//! holds is the live waits of `exit_plan_mode` calls.
use lacus_agent_capabilities::{
    host::{HostError, HostFuture, ToolExecutionContext},
    methods::{Interruption, MethodDecl, RpcError, SessionMethods, params, reply},
    permission::{Permission, PermissionState, PermissionUpdateError},
    timeline_tree::TreeCommands,
    tool_registry::{ToolContribution, ToolHandler, ToolRegistry, definition},
};
use lacus_agent_runtime::{
    AgentBuilder, AgentError, CAPABILITY_RELOADING, CollaborationRole, Feature, Names,
    SessionConfig, TimelineQuery, TimelineQueryDirection, TimelineQueryOrderBy, TimelineQueryScope,
};
use lacus_agent_types::{
    EventKind, InputBlock, InputMessageData, InputMode, PermissionPolicy, PermissionPreset,
    ToolCall, ToolDefinition, ToolResult, ToolSource,
};
use rutis::Ctx;
use rutis::host::{BoxFuture, CtxHost, DynPlugin, Effect, Key, TypeKey};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    num::NonZeroU64,
    sync::{Arc, Mutex},
};
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;

const TODO_TOOL: &str = "todo_write";
const EXIT_TOOL: &str = "exit_plan_mode";
const NAMESPACE: &str = "session.plan";
const SET: &str = "session.plan.set";
const RESPOND: &str = "session.plan.respond";
/// The keys of the task list's block and of plan mode's block.
const TODO_KEY: &str = "todo:list";
const PLAN_KEY: &str = "plan:mode";
const MAX_TODOS: usize = 50;
const MAX_TODO_CHARS: usize = 300;
const MAX_PLAN_CHARS: usize = 40_000;
/// Inputs read per page while looking for the branch's latest plan block.
const PLAN_PAGE: u64 = 200;

const TODO_DESCRIPTION: &str = "Create, replace, or incrementally patch the task list for the current work. The user sees the list while you work. Use it when the work has three or more steps or the user gives several tasks, not for a single quick step. Keep one task in_progress at a time, mark each completed as soon as it is done, and add tasks you discover. Use mode=\"patch\" with item ids to update individual items safely without rewriting a long list.";
const EXIT_DESCRIPTION: &str = "Submit the plan for the user's review and leave plan mode. Call it only while plan mode is on and the plan is complete: markdown that starts with a # heading and names the changes, the files and how they will be checked. The user either approves it, which turns plan mode off so you carry it out, or asks for changes, which keeps plan mode on.";
const PLAN_ON: &str = "Plan mode is on. Investigate and design without changing anything: read and search, but make no edits and run no commands that change files or state; the session stays read-only until the user approves a plan. Ask the user when a decision is theirs. When the plan is complete, call exit_plan_mode with it.";
const PLAN_OFF: &str =
    "Plan mode is off. Changes are allowed again under the session's permissions.";
const APPROVED: &str = "The user approved the plan. Plan mode is off: carry out the plan cleanly—track multi-step progress with `todo_write`, verify all modified files with targeted builds/tests after your final edit, and confirm every requirement is satisfied.";
const NOT_PLANNING: &str =
    "Plan mode is off, so there is no plan to submit; continue with the work.";
const NO_REVIEWER: &str = "No one can review a plan in this session. Plan mode stays on.";
const CANCELLED: &str = "The plan review was cancelled before the user decided.";

/// Installs Planning in the profile: one Session part with both tools and the
/// `session.plan` namespace.
pub fn install(builder: &mut AgentBuilder) {
    builder.require_feature(Feature::new("Planning").session("Planning", |names| {
        Ok(Box::new(PlanningPlugin::new(names)?))
    }));
}

#[derive(Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum TodoStatus {
    Pending,
    InProgress,
    Completed,
}

#[derive(Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
enum TodoWriteMode {
    #[default]
    Replace,
    Patch,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct TodoItem {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    id: Option<String>,
    content: String,
    status: TodoStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    verify: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    owner_session_id: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct TodoInputItem {
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    content: Option<String>,
    status: TodoStatus,
    #[serde(default)]
    verify: Option<String>,
    #[serde(default)]
    owner_session_id: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TodoInput {
    todos: Vec<TodoInputItem>,
    #[serde(default)]
    mode: TodoWriteMode,
}

/// `&`, `<`, `>`, `"`, `[`, `]`, `{`, `}` as entities, so a block's text
/// cannot close its element or collide with inline todo metadata delimiters.
fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('[', "&#91;")
        .replace(']', "&#93;")
        .replace('{', "&#123;")
        .replace('}', "&#125;")
}

fn block_input(text: String, key: &str, retire: bool) -> InputMessageData {
    InputMessageData {
        submission_id: Some(format!("planning:{}", uuid::Uuid::new_v4())),
        user: None,
        blocks: vec![InputBlock::Raw {
            text,
            key: Some(key.to_owned()),
            retire,
        }],
        mode: Some(InputMode::Append),
    }
}

fn unescape(text: &str) -> String {
    text.replace("&#125;", "}")
        .replace("&#123;", "{")
        .replace("&#93;", "]")
        .replace("&#91;", "[")
        .replace("&quot;", "\"")
        .replace("&gt;", ">")
        .replace("&lt;", "<")
        .replace("&amp;", "&")
}

fn clean_optional_field(raw: Option<String>, max_chars: usize, name: &str) -> Result<Option<String>, String> {
    let Some(value) = raw else {
        return Ok(None);
    };
    let cleaned = value.split_whitespace().collect::<Vec<_>>().join(" ");
    if cleaned.is_empty() {
        return Ok(None);
    }
    if cleaned.chars().count() > max_chars {
        return Err(format!("task {name} must be at most {max_chars} characters"));
    }
    Ok(Some(cleaned))
}

/// The checked list and write mode, or the reason the model reads.
fn parse_todos(call: &ToolCall) -> Result<(Vec<TodoInputItem>, TodoWriteMode), String> {
    let input: TodoInput = serde_json::from_value(Value::Object(call.input.clone()))
        .map_err(|error| format!("Invalid todo_write input: {error}"))?;
    if input.todos.len() > MAX_TODOS {
        return Err(format!("todos holds at most {MAX_TODOS} tasks"));
    }
    let items: Result<Vec<TodoInputItem>, String> = input
        .todos
        .into_iter()
        .map(|item| {
            let content = match item.content {
                Some(raw) => {
                    let cleaned = raw.split_whitespace().collect::<Vec<_>>().join(" ");
                    if cleaned.is_empty() || cleaned.chars().count() > MAX_TODO_CHARS {
                        return Err(format!(
                            "each task's content must be 1 to {MAX_TODO_CHARS} characters"
                        ));
                    }
                    Some(cleaned)
                }
                None => None,
            };
            let id = clean_optional_field(item.id, 64, "id")?;
            if input.mode == TodoWriteMode::Replace && content.is_none() {
                return Err(format!(
                    "each task's content must be 1 to {MAX_TODO_CHARS} characters"
                ));
            }
            if input.mode == TodoWriteMode::Patch && content.is_none() && id.is_none() {
                return Err(
                    "each patch item must include either `id` (to update an existing task) or `content`"
                        .to_owned(),
                );
            }
            let verify = clean_optional_field(item.verify, 160, "verify")?;
            let owner_session_id =
                clean_optional_field(item.owner_session_id, 128, "ownerSessionId")?;
            Ok(TodoInputItem {
                id,
                content,
                status: item.status,
                verify,
                owner_session_id,
            })
        })
        .collect();
    Ok((items?, input.mode))
}

/// The task list's block: one line per task, `[x]` done, `[>]` in progress,
/// `[ ]` pending, with optional inline metadata tags when provided.
fn todo_block(todos: &[TodoItem]) -> String {
    let completed = todos
        .iter()
        .filter(|item| item.status == TodoStatus::Completed)
        .count();
    let lines: Vec<String> = todos
        .iter()
        .map(|item| {
            let mark = match item.status {
                TodoStatus::Completed => "[x]",
                TodoStatus::InProgress => "[>]",
                TodoStatus::Pending => "[ ]",
            };
            let mut line = format!("{mark} ");
            if let Some(id) = &item.id {
                line.push_str(&format!("[id:{}] ", escape(id)));
            }
            line.push_str(&escape(&item.content));
            if let Some(verify) = &item.verify {
                line.push_str(&format!(" {{verify: {}}}", escape(verify)));
            }
            if let Some(owner) = &item.owner_session_id {
                line.push_str(&format!(" {{owner: {}}}", escape(owner)));
            }
            line
        })
        .collect();
    format!(
        "<lacus-todo completed=\"{completed}\" total=\"{}\">\n{}\n</lacus-todo>",
        todos.len(),
        lines.join("\n")
    )
}

fn parse_todo_block(block: &str) -> Vec<TodoItem> {
    let lines: Vec<&str> = block.lines().collect();
    if lines.len() < 2 {
        return Vec::new();
    }
    let mut items = Vec::new();
    for raw in &lines[1..lines.len().saturating_sub(1)] {
        let status = match raw.get(..3) {
            Some("[x]") => TodoStatus::Completed,
            Some("[>]") => TodoStatus::InProgress,
            Some("[ ]") => TodoStatus::Pending,
            _ => continue,
        };
        let mut rest = raw.get(4..).unwrap_or("").trim();
        let mut id = None;
        if let Some(after) = rest.strip_prefix("[id:")
            && let Some(end) = after.find(']')
        {
            let parsed = unescape(&after[..end]);
            if !parsed.is_empty() {
                id = Some(parsed);
            }
            rest = after[end + 1..].trim_start();
        }
        let mut owner_session_id = None;
        if let Some((before, after)) = rest.rsplit_once(" {owner: ")
            && let Some(val) = after.strip_suffix('}')
        {
            let parsed = unescape(val);
            if !parsed.is_empty() {
                owner_session_id = Some(parsed);
            }
            rest = before.trim_end();
        }
        let mut verify = None;
        if let Some((before, after)) = rest.rsplit_once(" {verify: ")
            && let Some(val) = after.strip_suffix('}')
        {
            let parsed = unescape(val);
            if !parsed.is_empty() {
                verify = Some(parsed);
            }
            rest = before.trim_end();
        }
        let content = unescape(rest.trim());
        if !content.is_empty() {
            items.push(TodoItem {
                id,
                content,
                status,
                verify,
                owner_session_id,
            });
        }
    }
    items
}

fn todo_summary(todos: &[TodoItem]) -> String {
    if todos.is_empty() {
        return "Task list cleared.".to_owned();
    }
    let completed = todos
        .iter()
        .filter(|item| item.status == TodoStatus::Completed)
        .count();
    let active: Vec<&str> = todos
        .iter()
        .filter(|item| item.status == TodoStatus::InProgress)
        .map(|item| item.content.as_str())
        .collect();
    let mut summary = format!(
        "Task list updated: {completed} of {} completed.",
        todos.len()
    );
    if !active.is_empty() {
        summary.push_str(&format!(" In progress: {}.", active.join("; ")));
    }
    let pending = todos
        .iter()
        .filter(|item| item.status == TodoStatus::Pending)
        .count();
    if active.len() > 1 {
        summary.push_str(" (Tip: keep at most one item in_progress at a time to stay focused.)");
    } else if active.is_empty() && pending > 0 {
        summary.push_str(" (Mark the next item in_progress when starting it.)");
    }
    summary
}

/// What the branch's latest plan block says.
#[derive(Default)]
struct PlanState {
    active: bool,
    /// The preset plan mode replaced, restored when it ends.
    restore: Option<PermissionPreset>,
}

fn attribute<'a>(text: &'a str, name: &str) -> Option<&'a str> {
    let head = text.split('>').next()?;
    let start = head.find(&format!(" {name}=\""))? + name.len() + 3;
    let length = head[start..].find('"')?;
    Some(&head[start..start + length])
}

impl PlanState {
    fn of(text: &str) -> Self {
        Self {
            active: attribute(text, "status") == Some("active"),
            restore: attribute(text, "restore")
                .and_then(|preset| serde_json::from_value(Value::from(preset)).ok()),
        }
    }
}

const APPROVED_PLAN_KEY: &str = "plan:approved";
const MAX_APPROVED_PLAN_PERSIST_CHARS: usize = 8_000;

fn plan_approved_block(plan: &str) -> InputMessageData {
    let body = if plan.chars().count() <= MAX_APPROVED_PLAN_PERSIST_CHARS {
        plan.to_owned()
    } else {
        let mut clipped: String = plan.chars().take(MAX_APPROVED_PLAN_PERSIST_CHARS).collect();
        clipped.push_str("\n...(plan truncated for baseline retention)");
        clipped
    };
    block_input(
        format!("<lacus-approved-plan>\n{body}\n</lacus-approved-plan>"),
        APPROVED_PLAN_KEY,
        false,
    )
}

fn retire_approved_plan() -> InputMessageData {
    block_input(String::new(), APPROVED_PLAN_KEY, true)
}

fn plan_on(restore: PermissionPreset) -> InputMessageData {
    let restore = serde_json::to_value(restore)
        .ok()
        .and_then(|value| value.as_str().map(str::to_owned))
        .unwrap_or_default();
    block_input(
        format!("<lacus-plan status=\"active\" restore=\"{restore}\">\n{PLAN_ON}\n</lacus-plan>"),
        PLAN_KEY,
        false,
    )
}

fn plan_off() -> InputMessageData {
    block_input(
        format!("<lacus-plan status=\"off\">\n{PLAN_OFF}\n</lacus-plan>"),
        PLAN_KEY,
        true,
    )
}

fn permission_error(error: PermissionUpdateError) -> RpcError {
    match error {
        PermissionUpdateError::Conflict { .. } => {
            RpcError::app(-32000, "permission_conflict", error.to_string())
        }
        PermissionUpdateError::Closed => RpcError::reloading(),
        PermissionUpdateError::Failed(_) => {
            RpcError::app(-32000, "permission_failed", error.to_string())
        }
    }
}

/// How the user decided an `exit_plan_mode` call.
enum Decision {
    Approve,
    Revise(Option<String>),
    /// Plan mode was left while the review was pending; the call ends without
    /// a review decision.
    Dismissed,
}

#[derive(Default)]
struct Waiters {
    /// Set by the unload; no call registers afterwards.
    closed: bool,
    /// By `(branch_id, request_id, call_id)`.
    table: HashMap<(String, String, String), oneshot::Sender<Decision>>,
}

struct Planning {
    config: Arc<SessionConfig>,
    tree: Arc<TreeCommands>,
    waiters: Mutex<Waiters>,
    /// Serializes entering and leaving plan mode, which read before they write.
    transitions: tokio::sync::Mutex<()>,
    /// Serializes `todo_write` read-modify-write patches so parallel calls cannot lose updates.
    todo_lock: tokio::sync::Mutex<()>,
}

/// Removes this call's waiter when `exit()` is dropped before a decision.
struct WaiterGuard<'a> {
    waiters: &'a Mutex<Waiters>,
    key: (String, String, String),
    armed: bool,
}

impl WaiterGuard<'_> {
    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for WaiterGuard<'_> {
    fn drop(&mut self) {
        if self.armed {
            let mut waiters = self
                .waiters
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            waiters.table.remove(&self.key);
        }
    }
}

impl Planning {
    async fn plan_state(&self, branch: &str) -> Result<PlanState, AgentError> {
        let mut cursor: Option<String> = None;
        loop {
            let page_size = if cursor.is_some() {
                PLAN_PAGE + 1
            } else {
                PLAN_PAGE
            };
            let reply = self
                .tree
                .query(
                    branch.to_owned(),
                    TimelineQuery {
                        omit_request_bodies: false,
                        scope: TimelineQueryScope::Chain,
                        from_event: cursor.clone(),
                        from_sequence: None,
                        order_by: TimelineQueryOrderBy::Sequence,
                        direction: TimelineQueryDirection::Descending,
                        include_publishing: true,
                        kinds: vec!["input/message".to_owned()],
                        flags: Vec::new(),
                        event_id: None,
                        predicate: None,
                        limit: NonZeroU64::new(page_size).expect("nonzero page"),
                        offset: 0,
                    },
                )
                .await?;
            let boundary = cursor.as_deref().is_some_and(|boundary| {
                reply
                    .events
                    .first()
                    .is_some_and(|event| event.id == boundary)
            });
            let events = reply.events.as_slice();
            let events = if boundary { &events[1..] } else { events };
            for event in events {
                let EventKind::InputMessage(data) = &event.kind else {
                    continue;
                };
                for block in &data.blocks {
                    let InputBlock::Raw { text, key, .. } = block;
                    if key.as_deref() == Some(PLAN_KEY) {
                        return Ok(PlanState::of(text));
                    }
                }
            }
            if (events.len() as u64) < PLAN_PAGE {
                return Ok(PlanState::default());
            }
            let Some(last) = events.last() else {
                return Ok(PlanState::default());
            };
            cursor = Some(last.id.clone());
        }
    }

    /// Switches `branch` to `preset` from its dispatched policy, keeping the
    /// tool lists, retrying transient CAS conflicts. When `expected` is set,
    /// aborts without modifying the policy if the branch is no longer in that
    /// preset. Returns whether an update was written.
    async fn set_preset_if(
        &self,
        branch: &str,
        expected: Option<PermissionPreset>,
        preset: PermissionPreset,
    ) -> Result<bool, RpcError> {
        const MAX_CAS_RETRIES: usize = 4;
        for attempt in 0..MAX_CAS_RETRIES {
            let line = self.tree.get(branch)?;
            let state = line
                .get::<PermissionState>()
                .ok_or_else(RpcError::reloading)?;
            if let Some(expected) = expected
                && state.policy.preset != expected
            {
                return Ok(false);
            }
            if state.policy.preset == preset {
                return Ok(false);
            }
            match line
                .service::<Permission>()?
                .update(
                    state.version,
                    PermissionPolicy {
                        preset,
                        ..state.policy
                    },
                )
                .await
            {
                Ok(_) => return Ok(true),
                Err(PermissionUpdateError::Conflict { current })
                    if attempt + 1 < MAX_CAS_RETRIES =>
                {
                    let mut dispatched = line.dispatch_watch();
                    let _ = tokio::time::timeout(
                        std::time::Duration::from_secs(2),
                        dispatched.wait_for(|d| d.sequence >= current || d.failure.is_some()),
                    )
                    .await;
                    continue;
                }
                Err(error) => return Err(permission_error(error)),
            }
        }
        unreachable!("CAS retry loop always returns on final attempt")
    }

    /// Switches `branch` to `preset` from its dispatched policy, keeping the
    /// tool lists.
    async fn set_preset(&self, branch: &str, preset: PermissionPreset) -> Result<(), RpcError> {
        let _ = self.set_preset_if(branch, None, preset).await?;
        Ok(())
    }

    /// Turns plan mode on: the branch becomes read-only and its plan block
    /// records the preset to restore. False when it was already on.
    async fn enter(&self, branch: &str) -> Result<bool, RpcError> {
        let _transition = self.transitions.lock().await;
        if self.plan_state(branch).await?.active {
            return Ok(false);
        }
        let restore = self
            .tree
            .get(branch)?
            .get::<PermissionState>()
            .ok_or_else(RpcError::reloading)?
            .policy
            .preset;
        self.set_preset(branch, PermissionPreset::ReadOnly).await?;
        if let Err(error) = self.tree.input(branch.to_owned(), plan_on(restore)).await {
            let _ = self.set_preset(branch, restore).await;
            return Err(error.into());
        }
        let _ = self
            .tree
            .input(branch.to_owned(), retire_approved_plan())
            .await;
        Ok(true)
    }

    /// Turns plan mode off. The preset it replaced comes back only while the
    /// branch is still read-only: a preset the user chose meanwhile stays.
    /// False when it was already off.
    async fn leave(&self, branch: &str) -> Result<bool, RpcError> {
        let _transition = self.transitions.lock().await;
        let state = self.plan_state(branch).await?;
        if !state.active {
            return Ok(false);
        }
        let restored = if let Some(restore) = state.restore {
            self.set_preset_if(branch, Some(PermissionPreset::ReadOnly), restore)
                .await?
        } else {
            false
        };
        if let Err(error) = self.tree.input(branch.to_owned(), plan_off()).await {
            if restored {
                let _ = self.set_preset(branch, PermissionPreset::ReadOnly).await;
            }
            return Err(error.into());
        }
        let dismissed: Vec<oneshot::Sender<Decision>> = {
            let mut waiters = self.waiters.lock().unwrap();
            let keys: Vec<_> = waiters
                .table
                .keys()
                .filter(|key| key.0.as_str() == branch)
                .cloned()
                .collect();
            keys.into_iter()
                .filter_map(|key| waiters.table.remove(&key))
                .collect()
        };
        for waiter in dismissed {
            let _ = waiter.send(Decision::Dismissed);
        }
        Ok(true)
    }

    async fn current_todos(&self, branch: &str) -> Result<Vec<TodoItem>, AgentError> {
        let mut cursor: Option<String> = None;
        loop {
            let page_size = if cursor.is_some() {
                PLAN_PAGE + 1
            } else {
                PLAN_PAGE
            };
            let reply = self
                .tree
                .query(
                    branch.to_owned(),
                    TimelineQuery {
                        omit_request_bodies: false,
                        scope: TimelineQueryScope::Chain,
                        from_event: cursor.clone(),
                        from_sequence: None,
                        order_by: TimelineQueryOrderBy::Sequence,
                        direction: TimelineQueryDirection::Descending,
                        include_publishing: true,
                        kinds: vec!["input/message".to_owned()],
                        flags: Vec::new(),
                        event_id: None,
                        predicate: None,
                        limit: NonZeroU64::new(page_size).expect("nonzero page"),
                        offset: 0,
                    },
                )
                .await?;
            let boundary = cursor.as_deref().is_some_and(|boundary| {
                reply
                    .events
                    .first()
                    .is_some_and(|event| event.id == boundary)
            });
            let events = reply.events.as_slice();
            let events = if boundary { &events[1..] } else { events };
            for event in events {
                let EventKind::InputMessage(data) = &event.kind else {
                    continue;
                };
                for block in &data.blocks {
                    let InputBlock::Raw { text, key, retire } = block;
                    if key.as_deref() == Some(TODO_KEY) {
                        return Ok(if *retire {
                            Vec::new()
                        } else {
                            parse_todo_block(text)
                        });
                    }
                }
            }
            if (events.len() as u64) < PLAN_PAGE {
                return Ok(Vec::new());
            }
            let Some(last) = events.last() else {
                return Ok(Vec::new());
            };
            cursor = Some(last.id.clone());
        }
    }

    async fn todo(&self, call: ToolCall, context: ToolExecutionContext) -> ToolResult {
        let (incoming, mode) = match parse_todos(&call) {
            Ok(parsed) => parsed,
            Err(reason) => return ToolResult::error(reason),
        };
        let _todo_guard = self.todo_lock.lock().await;
        let todos = match mode {
            TodoWriteMode::Replace => incoming
                .into_iter()
                .map(|item| TodoItem {
                    id: item.id,
                    content: item.content.expect("replace mode validated content"),
                    status: item.status,
                    verify: item.verify,
                    owner_session_id: item.owner_session_id,
                })
                .collect(),
            TodoWriteMode::Patch => {
                let mut existing = match self.current_todos(&context.branch_id).await {
                    Ok(list) => list,
                    Err(error) => {
                        return ToolResult::error(format!(
                            "Could not read existing task list for patch: {error}"
                        ));
                    }
                };
                for patch in incoming {
                    let matched_idx = if let Some(ref patch_id) = patch.id {
                        existing
                            .iter()
                            .position(|item| item.id.as_deref() == Some(patch_id.as_str()))
                            .or_else(|| {
                                patch.content.as_deref().and_then(|patch_content| {
                                    existing.iter().position(|item| {
                                        item.id.is_none() && item.content == patch_content
                                    })
                                })
                            })
                    } else if let Some(ref patch_content) = patch.content {
                        existing
                            .iter()
                            .position(|item| item.content == *patch_content)
                    } else {
                        None
                    };
                    if let Some(idx) = matched_idx {
                        let target = &mut existing[idx];
                        if target.id.is_none() && patch.id.is_some() {
                            target.id = patch.id;
                        }
                        if let Some(content) = patch.content {
                            target.content = content;
                        }
                        target.status = patch.status;
                        if patch.verify.is_some() {
                            target.verify = patch.verify;
                        }
                        if patch.owner_session_id.is_some() {
                            target.owner_session_id = patch.owner_session_id;
                        }
                    } else {
                        let Some(content) = patch.content else {
                            let id_label = patch.id.as_deref().unwrap_or("unknown");
                            return ToolResult::error(format!(
                                "Task id `{id_label}` does not exist; include `content` to add a new task."
                            ));
                        };
                        existing.push(TodoItem {
                            id: patch.id,
                            content,
                            status: patch.status,
                            verify: patch.verify,
                            owner_session_id: patch.owner_session_id,
                        });
                    }
                }
                if existing.len() > MAX_TODOS {
                    return ToolResult::error(format!("todos holds at most {MAX_TODOS} tasks"));
                }
                existing
            }
        };
        let input = block_input(todo_block(&todos), TODO_KEY, todos.is_empty());
        if let Err(error) = self.tree.input(context.branch_id, input).await {
            return ToolResult::error(format!("The task list was not recorded: {error}"));
        }
        ToolResult {
            structured_content: json!({ "todos": todos }).as_object().cloned(),
            ..ToolResult::text(todo_summary(&todos))
        }
    }

    async fn exit(
        &self,
        call: ToolCall,
        context: ToolExecutionContext,
        cancel: CancellationToken,
    ) -> Result<ToolResult, HostError> {
        let plan = match call.input.get("plan") {
            Some(Value::String(plan)) if !plan.trim().is_empty() => plan,
            _ => {
                return Ok(ToolResult::error(
                    "exit_plan_mode requires plan: the complete plan as markdown.",
                ));
            }
        };
        if plan.chars().count() > MAX_PLAN_CHARS {
            return Ok(ToolResult::error(format!(
                "The plan exceeds {MAX_PLAN_CHARS} characters; shorten it."
            )));
        }
        let branch = context.branch_id.clone();
        let key = (branch.clone(), context.request_id, call.id);
        let (mut decided, mut guard) = {
            let _transition = self.transitions.lock().await;
            let state = self
                .plan_state(&branch)
                .await
                .map_err(|error| HostError::failed(error.to_string()))?;
            if !state.active {
                return Ok(ToolResult::error(NOT_PLANNING));
            }
            if !self.config.interactive {
                return Ok(ToolResult::error(NO_REVIEWER));
            }
            if cancel.is_cancelled() {
                return Err(HostError::Cancelled(CANCELLED.into()));
            }
            let (sender, decided) = oneshot::channel();
            {
                let mut waiters = self.waiters.lock().unwrap();
                if waiters.closed {
                    return Err(HostError::Cancelled(CAPABILITY_RELOADING.into()));
                }
                if waiters.table.contains_key(&key) {
                    return Ok(ToolResult::error(format!(
                        "Invalid exit_plan_mode input: duplicate call id {}",
                        key.2
                    )));
                }
                waiters.table.insert(key.clone(), sender);
            }
            let guard = WaiterGuard {
                waiters: &self.waiters,
                key: key.clone(),
                armed: true,
            };
            (decided, guard)
        };
        let decision = tokio::select! {
            biased;
            decision = &mut decided => decision,
            _ = cancel.cancelled() => {
                if self.waiters.lock().unwrap().table.remove(&key).is_some() {
                    return Err(HostError::Cancelled(CANCELLED.into()));
                }
                decided.await
            }
        };
        guard.disarm();
        match decision.map_err(|_| HostError::Cancelled(CAPABILITY_RELOADING.into()))? {
            Decision::Approve => {
                self.leave(&branch)
                    .await
                    .map_err(|error| HostError::failed(error.message))?;
                // Persist approved plan in keyed context baseline so it survives
                // auto-compaction during multi-step implementation.
                let _ = self
                    .tree
                    .input(branch.clone(), plan_approved_block(&plan))
                    .await;
                Ok(ToolResult {
                    structured_content: json!({ "approved": true }).as_object().cloned(),
                    ..ToolResult::text(APPROVED)
                })
            }
            Decision::Revise(feedback) => {
                let text = match &feedback {
                    Some(feedback) => format!(
                        "The user did not approve the plan yet and wants it revised: {feedback}\nPlan mode stays on. Revise the plan and call exit_plan_mode again."
                    ),
                    None => "The user did not approve the plan yet and wants to keep planning. Plan mode stays on: ask what to change, or revise the plan and call exit_plan_mode again.".to_owned(),
                };
                Ok(ToolResult {
                    structured_content: json!({ "approved": false, "feedback": feedback })
                        .as_object()
                        .cloned(),
                    ..ToolResult::text(text)
                })
            }
            Decision::Dismissed => Ok(ToolResult::error(NOT_PLANNING)),
        }
    }

    fn respond(&self, value: Value) -> Result<Value, RpcError> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase", deny_unknown_fields)]
        struct Params {
            /// Read by Rpc to route the call; the provider serves this Session.
            #[serde(rename = "sessionId")]
            _session_id: String,
            branch_id: String,
            /// The `request_id` of the call's `step/tool-call`.
            request_id: String,
            call_id: String,
            approved: bool,
            feedback: Option<String>,
        }
        let p: Params = params(value)?;
        let feedback = p
            .feedback
            .map(|feedback| feedback.trim().to_owned())
            .filter(|feedback| !feedback.is_empty());
        if p.approved && feedback.is_some() {
            return Err(RpcError::invalid(
                "feedback is sent only with approved false",
            ));
        }
        let sender = self
            .waiters
            .lock()
            .unwrap()
            .table
            .remove(&(p.branch_id, p.request_id, p.call_id))
            .ok_or_else(|| {
                RpcError::app(
                    -32000,
                    "plan_not_pending",
                    "No exit_plan_mode call is waiting for this decision",
                )
            })?;
        if sender
            .send(if p.approved {
                Decision::Approve
            } else {
                Decision::Revise(feedback)
            })
            .is_err()
        {
            return Err(RpcError::app(
                -32000,
                "plan_not_pending",
                "No exit_plan_mode call is waiting for this decision",
            ));
        }
        reply(json!({}))
    }

    async fn set(&self, value: Value) -> Result<Value, RpcError> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase", deny_unknown_fields)]
        struct Params {
            #[serde(rename = "sessionId")]
            _session_id: String,
            #[serde(default = "main")]
            branch_id: String,
            active: bool,
        }
        fn main() -> String {
            "main".to_owned()
        }
        let p: Params = params(value)?;
        let changed = if p.active {
            self.enter(&p.branch_id).await?
        } else {
            self.leave(&p.branch_id).await?
        };
        reply(json!({ "active": p.active, "changed": changed }))
    }
}

struct TodoWrite(Arc<Planning>);
impl ToolHandler for TodoWrite {
    fn execute(
        &self,
        call: ToolCall,
        context: ToolExecutionContext,
        _cancel: CancellationToken,
    ) -> HostFuture<'_, ToolResult> {
        Box::pin(async move { Ok(self.0.todo(call, context).await) })
    }
}

fn enter_definition() -> ToolDefinition {
    ToolDefinition {
        name: "enter_plan_mode".into(),
        description: "Switch the current branch into read-only plan mode before designing a complex, ambiguous, or multi-file change. While plan mode is active you can inspect code freely and then submit a structured plan via `exit_plan_mode` for user approval.".into(),
        input_schema: serde_json::from_value(json!({
            "type": "object",
            "properties": {
                "reason": {
                    "type": "string",
                    "description": "Brief reason for entering plan mode."
                }
            },
            "additionalProperties": false
        }))
        .expect("valid enter_plan_mode schema"),
        source: ToolSource::Extension,
        risk: Some("session".into()),
        file_changes: None,
        metadata: None,
    }
}

struct EnterPlanMode(Arc<Planning>);
impl ToolHandler for EnterPlanMode {
    fn execute(
        &self,
        call: ToolCall,
        context: ToolExecutionContext,
        _: CancellationToken,
    ) -> HostFuture<'_, ToolResult> {
        let planning = self.0.clone();
        Box::pin(async move {
            if !planning.config.interactive {
                return Ok(ToolResult::error(NO_REVIEWER));
            }
            let reason = call
                .input
                .get("reason")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            match planning.enter(&context.branch_id).await {
                Ok(true) => Ok(ToolResult::text(match reason {
                    Some(reason) => format!(
                        "Plan mode is now active (read-only): {reason}. Explore the codebase and call `exit_plan_mode` with your concrete plan when ready."
                    ),
                    None => "Plan mode is now active (read-only). Explore the codebase and call `exit_plan_mode` with your concrete plan when ready.".to_owned(),
                })),
                Ok(false) => Ok(ToolResult::text("Plan mode is already active.")),
                Err(error) => Ok(ToolResult::error(format!(
                    "Could not enter plan mode: {}",
                    error.message
                ))),
            }
        })
    }
}

struct ExitPlanMode(Arc<Planning>);
impl ToolHandler for ExitPlanMode {
    fn execute(
        &self,
        call: ToolCall,
        context: ToolExecutionContext,
        cancel: CancellationToken,
    ) -> HostFuture<'_, ToolResult> {
        Box::pin(self.0.exit(call, context, cancel))
    }
}

fn session_tool(name: &str, description: &str, schema: Value) -> ToolDefinition {
    let mut tool = definition(name, description, schema);
    tool.source = ToolSource::Extension;
    tool.risk = Some("session".into());
    tool
}

fn todo_definition() -> ToolDefinition {
    session_tool(
        TODO_TOOL,
        TODO_DESCRIPTION,
        json!({
            "type": "object",
            "additionalProperties": false,
            "required": ["todos"],
            "properties": {
                "mode": {
                    "type": "string",
                    "enum": ["replace", "patch"],
                    "default": "replace",
                    "description": "\"replace\" (default) replaces the entire list; \"patch\" updates matching items by id (or content) and appends new ones without dropping untouched items."
                },
                "todos": {
                    "type": "array",
                    "maxItems": MAX_TODOS,
                    "description": "The task list (or patch subset when mode=\"patch\"); an empty list with mode=\"replace\" clears it.",
                    "items": {
                        "type": "object",
                        "additionalProperties": false,
                        "required": ["status"],
                        "properties": {
                            "id": {"type": "string", "maxLength": 64, "description": "Optional stable task id for incremental patch updates."},
                            "content": {"type": "string", "maxLength": MAX_TODO_CHARS, "description": "The task as a short imperative line (required for mode=\"replace\" and new items; optional in mode=\"patch\" when updating an existing item by id)."},
                            "status": {"type": "string", "enum": ["pending", "in_progress", "completed"]},
                            "verify": {"type": "string", "maxLength": 160, "description": "Optional concrete verification command or acceptance check for this step."},
                            "ownerSessionId": {"type": "string", "maxLength": 128, "description": "Optional Collaboration member sessionId assigned to this step."}
                        }
                    }
                }
            }
        }),
    )
}

fn exit_definition() -> ToolDefinition {
    session_tool(
        EXIT_TOOL,
        EXIT_DESCRIPTION,
        json!({
            "type": "object",
            "additionalProperties": false,
            "required": ["plan"],
            "properties": {
                "plan": {"type": "string", "maxLength": MAX_PLAN_CHARS, "description": "The complete plan as markdown, starting with a # heading."}
            }
        }),
    )
}

/// The Planning Session part: `todo_write` and `exit_plan_mode` registered
/// with `toolRegistry` and `session.plan` with `sessionMethods`.
pub struct PlanningPlugin {
    config: Key<SessionConfig>,
    tree: Key<TreeCommands>,
    tools: Key<ToolRegistry>,
    methods: Key<SessionMethods>,
}
impl PlanningPlugin {
    pub fn new(names: &Names<'_>) -> rutis::Result<Self> {
        Ok(Self {
            config: names.key()?,
            tree: names.key()?,
            tools: names.key()?,
            methods: names.key()?,
        })
    }
}
impl DynPlugin for PlanningPlugin {
    fn name(&self) -> &str {
        "Planning"
    }
    fn injects(&self) -> Vec<TypeKey> {
        vec![
            self.config.erase(),
            self.tree.erase(),
            self.tools.erase(),
            self.methods.erase(),
        ]
    }
    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        Box::pin(async move {
            let planning = Arc::new(Planning {
                config: ctx.require_at(&self.config)?,
                tree: ctx.require_at(&self.tree)?,
                waiters: Mutex::default(),
                transitions: tokio::sync::Mutex::new(()),
                todo_lock: tokio::sync::Mutex::new(()),
            });
            let tools = ctx.require_at(&self.tools)?;
            let methods = ctx.require_at(&self.methods)?;
            let member = planning.config.collaboration_role == CollaborationRole::Member;
            let owner = planning.clone();
            ctx.effect(move || async move {
                let mut waiters = owner.waiters.lock().unwrap();
                waiters.closed = true;
                waiters.table.clear();
                Ok(())
            })?;
            tools.register(
                ctx,
                ToolContribution {
                    definition: todo_definition(),
                    handler: Arc::new(TodoWrite(planning.clone())),
                },
            )?;
            if !member {
                tools.register(
                    ctx,
                    ToolContribution {
                        definition: enter_definition(),
                        handler: Arc::new(EnterPlanMode(planning.clone())),
                    },
                )?;
                tools.register(
                    ctx,
                    ToolContribution {
                        definition: exit_definition(),
                        handler: Arc::new(ExitPlanMode(planning.clone())),
                    },
                )?;
            }
            methods.register(
                ctx,
                NAMESPACE,
                vec![
                    MethodDecl::new(SET, true, Interruption::Report),
                    MethodDecl::new(RESPOND, true, Interruption::Report),
                ],
                Arc::new(move |method, value, _, _| {
                    let planning = planning.clone();
                    Box::pin(async move {
                        if method == RESPOND {
                            planning.respond(value)
                        } else {
                            planning.set(value).await
                        }
                    })
                }),
            )?;
            Ok(Effect::Done)
        })
    }
}
