use crate::{
    agent_loop::LoopGuard,
    approval::{AdmitCall, Approval},
    host::*,
    tool_binding::ToolBinding,
};
use futures_util::{FutureExt, StreamExt};
use lacus_agent_runtime::{
    AgentError, CAPABILITY_RELOADING, Dispatcher, Names, Timeline, TimelineIdentity, rebuild_facts,
};
use lacus_agent_types::*;
use rutis::host::{BoxFuture, CtxHost, DynPlugin, Effect, Key, TypeKey};
use rutis::{Ctx, Error};
use std::{
    collections::HashSet,
    panic::AssertUnwindSafe,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};
use tokio_util::{sync::CancellationToken, task::TaskTracker};

#[derive(Default)]
struct ToolState {
    current: Option<CancellationToken>,
    /// Set by `stop/interrupt` until the interrupted turn ends or the next
    /// one starts: requests that still arrive belong to the interrupted turn
    /// and are cancelled. Folded from consumed events, so rebuilt on load.
    interrupted: Option<String>,
    closed: bool,
    guard: LoopGuard,
}
pub struct ToolExecutor {
    state: Mutex<ToolState>,
    tasks: TaskTracker,
    errors: Mutex<Vec<AgentError>>,
}
pub struct ToolExecutorPlugin {
    pub emit_progress: bool,
    executor: Key<ToolExecutor>,
    timeline: Key<Timeline>,
    dispatcher: Key<Dispatcher>,
    binding: Key<ToolBinding>,
    approval: Key<Approval>,
    identity: Key<TimelineIdentity>,
    session_config: Key<lacus_agent_runtime::SessionConfig>,
}
impl ToolExecutorPlugin {
    pub fn new(names: &Names<'_>) -> Result<Self, Error> {
        Ok(Self {
            emit_progress: false,
            executor: names.key()?,
            timeline: names.key()?,
            dispatcher: names.key()?,
            binding: names.key()?,
            approval: names.key()?,
            identity: names.key()?,
            session_config: names.key()?,
        })
    }
}
impl DynPlugin for ToolExecutorPlugin {
    fn name(&self) -> &str {
        "ToolExecutor"
    }
    fn injects(&self) -> Vec<TypeKey> {
        vec![
            self.timeline.erase(),
            self.dispatcher.erase(),
            self.binding.erase(),
            self.approval.erase(),
            self.identity.erase(),
            self.session_config.erase(),
        ]
    }
    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        Box::pin(async move {
            let timeline = ctx.require_at(&self.timeline)?;
            let dispatcher = ctx.require_at(&self.dispatcher)?;
            let binding = ctx.require_at(&self.binding)?;
            let approval = ctx.require_at(&self.approval)?;
            let identity = ctx.require_at(&self.identity)?;
            let emit_progress = self.emit_progress;
            let workspace = ctx
                .get_at(&self.session_config)
                .map(|config| PathBuf::from(&config.cwd));
            let home = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
                .filter(|home| !home.is_empty())
                .map(PathBuf::from);
            let service = Arc::new(ToolExecutor {
                state: Mutex::new(ToolState::default()),
                tasks: TaskTracker::new(),
                errors: Mutex::new(Vec::new()),
            });
            let closing = service.clone();
            ctx.effect(move || async move {
                let cancel = {
                    let mut state = closing.state.lock().unwrap();
                    state.closed = true;
                    state.current.clone()
                };
                if let Some(cancel) = cancel {
                    cancel.cancel();
                }
                closing.tasks.close();
                closing.tasks.wait().await;
                AgentError::aggregate(closing.errors.lock().unwrap().clone()).map_err(Into::into)
            })?;
            let owner = service.clone();
            let faults = dispatcher.clone();
            let lifecycle = ctx.cancellation_token();
            let read = owner.clone();
            let read_timeline = timeline.clone();
            dispatcher
                .consume(
                    ctx,
                    "ToolExecutor".into(),
                    ["step/tool-call", "stop/interrupt", "turn/start", "turn/end"]
                        .map(String::from)
                        .to_vec(),
                    Arc::new(move || {
                        let read = read.clone();
                        let timeline = read_timeline.clone();
                        Box::pin(async move {
                            let reply = rebuild_facts(
                                &timeline,
                                &[
                                    "step/tool-call",
                                    "step/tool-result",
                                    "stop/interrupt",
                                    "turn/start",
                                    "turn/end",
                                ],
                            )
                            .await?;
                            rebuild(&mut read.state.lock().unwrap(), &timeline, &reply.events)?;
                            Ok(reply.through)
                        })
                    }),
                    Arc::new(move |event| {
                        let owner = owner.clone();
                        let timeline = timeline.clone();
                        let faults = faults.clone();
                        let lifecycle = lifecycle.clone();
                        let binding = binding.clone();
                        let approval = approval.clone();
                        let identity = identity.clone();
                        let workspace = workspace.clone();
                        let home = home.clone();
                        Box::pin(async move {
                            (|| {
                                let mut state = owner.state.lock().unwrap();
                                if let EventKind::StopInterrupt(data) = &event.kind {
                                    state.interrupted = Some(data.reason.clone());
                                    state.guard.clear();
                                    let cancel = state.current.clone();
                                    drop(state);
                                    if let Some(cancel) = cancel {
                                        cancel.cancel();
                                    }
                                    return Ok(());
                                }
                                if matches!(
                                    event.kind,
                                    EventKind::TurnStart(_) | EventKind::TurnEnd(_)
                                ) {
                                    state.interrupted = None;
                                    state.guard.clear();
                                    return Ok(());
                                }
                                let EventKind::ToolCall(batch) = &event.kind else {
                                    unreachable!()
                                };
                                if state.closed {
                                    return Err(AgentError::Closed("ToolExecutor".into()));
                                }
                                if state.current.is_some() {
                                    return Err(AgentError::fault(
                                        "ToolExecutor",
                                        "concurrent tool batches",
                                    ));
                                }
                                if let Some(reason) = state.interrupted.clone() {
                                    drop(state);
                                    timeline.append(
                                        EventKind::ToolResult(ToolResultData {
                                            turn_id: batch.turn_id.clone(),
                                            request_id: batch.request_id.clone(),
                                            call_event_id: Some(event.id.clone()),
                                            results: batch
                                                .calls
                                                .iter()
                                                .map(|call| ToolCallResult {
                                                    call_id: call.id.clone(),
                                                    result: ToolResult::error(format!(
                                                        "Tool was not executed: {reason}"
                                                    )),
                                                })
                                                .collect(),
                                        })
                                        .into(),
                                    )?;
                                    return Ok(());
                                }
                                let cancel = lifecycle.child_token();
                                let generation = lifecycle.clone();
                                state.current = Some(cancel.clone());
                                let batch = batch.clone();
                                let call_event_id = event.id.clone();
                                let worker = owner.clone();
                                let timeline = timeline.clone();
                                let faults = faults.clone();
                                let binding = binding.clone();
                                let approval = approval.clone();
                                let identity = identity.clone();
                                let workspace = workspace.clone();
                                let home = home.clone();
                                owner.tasks.spawn(async move {
                                    let outcome = AssertUnwindSafe(async {
                                        if cancel.is_cancelled() {
                                            let results = batch
                                                .calls
                                                .iter()
                                                .map(|call| ToolCallResult {
                                                    call_id: call.id.clone(),
                                                    result: ToolResult::error(
                                                        "Tool cancelled before execution",
                                                    ),
                                                })
                                                .collect::<Vec<_>>();
                                            return Ok((results, Vec::new()));
                                        }
                                        let count = batch.calls.len();
                                        let runtime = Arc::new(CallRuntime {
                                            binding,
                                            approval,
                                            timeline: timeline.clone(),
                                            cancel: cancel.clone(),
                                            call_event_id: call_event_id.clone(),
                                            session_id: identity.session_id.clone(),
                                            branch_id: identity.branch_id.clone(),
                                            turn_id: batch.turn_id.clone(),
                                            request_id: batch.request_id.clone(),
                                            emit_progress,
                                        });
                                        let mut read_only: Vec<bool> = batch
                                            .calls
                                            .iter()
                                            .map(|call| {
                                                is_concurrent_read(
                                                    &runtime.binding,
                                                    &batch.request_id,
                                                    call,
                                                ) || call.name == "wait"
                                            })
                                            .collect();
                                        if count > 1
                                            && let Some(workspace) = workspace.as_ref()
                                            && !read_only.iter().all(|read| *read)
                                        {
                                            let mut candidates = Vec::new();
                                            for (index, call) in
                                                batch.calls.iter().enumerate()
                                            {
                                                if read_only[index]
                                                    || call.name != "exec"
                                                    || call
                                                        .input
                                                        .get("runInBackground")
                                                        .and_then(serde_json::Value::as_bool)
                                                        == Some(true)
                                                {
                                                    continue;
                                                }
                                                let approval_call = ApprovalCallData {
                                                    name: call.name.clone(),
                                                    input: call.input.clone(),
                                                };
                                                let risk = runtime
                                                    .binding
                                                    .handler(&batch.request_id, &call.name)
                                                    .ok()
                                                    .and_then(|tool| {
                                                        tool.handler
                                                            .risk(call)
                                                            .or(tool
                                                                .definition
                                                                .risk
                                                                .as_deref())
                                                            .map(str::to_owned)
                                                    });
                                                candidates.push((index, approval_call, risk));
                                            }
                                            if !candidates.is_empty() {
                                                let workspace = workspace.clone();
                                                let home = home.clone();
                                                let admitted = tokio::task::spawn_blocking(
                                                    move || {
                                                        candidates
                                                            .into_iter()
                                                            .map(|(index, call, risk)| {
                                                                (
                                                                    index,
                                                                    crate::read_only_command::admits(
                                                                        &call,
                                                                        risk.as_deref(),
                                                                        &workspace,
                                                                        home.as_deref(),
                                                                    ),
                                                                )
                                                            })
                                                            .collect::<Vec<_>>()
                                                    },
                                                )
                                                .await;
                                                if let Ok(admitted) = admitted {
                                                    for (index, admitted) in admitted {
                                                        if admitted {
                                                            read_only[index] = true;
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                        let mut concurrent = read_only.clone();
                                        if count > 1 {
                                            if read_only.iter().any(|read| *read) {
                                                let checks = read_only
                                                    .iter()
                                                    .enumerate()
                                                    .filter(|(index, _)| read_only[*index])
                                                    .map(|(index, _)| {
                                                        let call = &batch.calls[index];
                                                        let approval_call = ApprovalCallData {
                                                            name: call.name.clone(),
                                                            input: call.input.clone(),
                                                        };
                                                        let risk = runtime
                                                            .binding
                                                            .handler(
                                                                &batch.request_id,
                                                                &call.name,
                                                            )
                                                            .ok()
                                                            .and_then(|tool| {
                                                                tool.handler
                                                                    .risk(call)
                                                                    .or(tool
                                                                        .definition
                                                                        .risk
                                                                        .as_deref())
                                                                    .map(str::to_owned)
                                                            });
                                                        let approval = &runtime.approval;
                                                        let cancel = &runtime.cancel;
                                                        async move {
                                                            (
                                                                index,
                                                                approval
                                                                    .would_allow(
                                                                        &approval_call,
                                                                        risk.as_deref(),
                                                                        cancel,
                                                                    )
                                                                    .await,
                                                            )
                                                        }
                                                    });
                                                for (index, allowed) in
                                                    futures_util::future::join_all(checks).await
                                                {
                                                    concurrent[index] = allowed;
                                                }
                                            }
                                            let concurrent_checks: Vec<_> = batch
                                                .calls
                                                .iter()
                                                .enumerate()
                                                .filter_map(|(index, call)| {
                                                    if read_only[index] || concurrent[index] {
                                                        return None;
                                                    }
                                                    let tool = runtime
                                                        .binding
                                                        .handler(&batch.request_id, &call.name)
                                                        .ok()?;
                                                    if !tool.handler.is_concurrent_call(call) {
                                                        return None;
                                                    }
                                                    let risk = tool
                                                        .handler
                                                        .risk(call)
                                                        .or(tool.definition.risk.as_deref())
                                                        .map(str::to_owned);
                                                    if risk.as_deref() == Some("write_filesystem") {
                                                        return None;
                                                    }
                                                    let approval_call = ApprovalCallData {
                                                        name: call.name.clone(),
                                                        input: call.input.clone(),
                                                    };
                                                    let approval = &runtime.approval;
                                                    let cancel = &runtime.cancel;
                                                    Some(async move {
                                                        (
                                                            index,
                                                            approval
                                                                .would_allow(
                                                                    &approval_call,
                                                                    risk.as_deref(),
                                                                    cancel,
                                                                )
                                                                .await,
                                                        )
                                                    })
                                                })
                                                .collect();
                                            for (index, allowed) in
                                                futures_util::future::join_all(concurrent_checks)
                                                    .await
                                            {
                                                if allowed {
                                                    concurrent[index] = true;
                                                }
                                            }
                                        }
                                        let mut ordered: Vec<Option<ToolCallResult>> =
                                            vec![None; count];
                                        let mut errors = Vec::new();
                                        let mut index = 0;
                                        while index < count {
                                            if concurrent[index] {
                                                let mut end = index + 1;
                                                while end < count && concurrent[end] {
                                                    end += 1;
                                                }
                                                let limit =
                                                    if (index..end).all(|at| read_only[at]) {
                                                        16
                                                    } else {
                                                        8
                                                    };
                                                let segment: Vec<_> = (index..end)
                                                    .map(|at| {
                                                        (at, batch.calls[at].clone())
                                                    })
                                                    .collect();
                                                let settled = futures_util::stream::iter(
                                                    segment.into_iter().map(|(at, call)| {
                                                        run_call(runtime.clone(), at, call, false)
                                                    }),
                                                )
                                                .buffer_unordered(limit)
                                                .collect::<Vec<_>>()
                                                .await;
                                                for (at, result, failures) in settled {
                                                    ordered[at] = Some(result);
                                                    errors.extend(failures);
                                                }
                                                index = end;
                                            } else if let Some(segment) =
                                                concurrent_edit_write_segment(
                                                    &runtime,
                                                    &batch.calls[index..],
                                                    &read_only[index..],
                                                    workspace.as_deref(),
                                                    home.as_deref(),
                                                )
                                                .await
                                            {
                                                let len = segment.len();
                                                let settled = futures_util::stream::iter(
                                                    segment
                                                        .into_iter()
                                                        .map(|(offset, call, resolved)| {
                                                            run_call(
                                                                runtime.clone(),
                                                                index + offset,
                                                                call,
                                                                resolved,
                                                            )
                                                        }),
                                                )
                                                .buffer_unordered(8)
                                                .collect::<Vec<_>>()
                                                .await;
                                                for (call_index, result, failures) in settled {
                                                    ordered[call_index] = Some(result);
                                                    errors.extend(failures);
                                                }
                                                index += len;
                                            } else {
                                                let (call_index, result, failures) = run_call(
                                                    runtime.clone(),
                                                    index,
                                                    batch.calls[index].clone(),
                                                    false,
                                                )
                                                .await;
                                                ordered[call_index] = Some(result);
                                                errors.extend(failures);
                                                index += 1;
                                            }
                                        }
                                        Ok::<_, AgentError>((
                                            ordered
                                                .into_iter()
                                                .map(|result| result.expect("all calls settled"))
                                                .collect::<Vec<_>>(),
                                            errors,
                                        ))
                                    })
                                    .catch_unwind()
                                    .await
                                    .map_err(|panic| {
                                        AgentError::fault(
                                            "ToolExecutor batch",
                                            panic_message(panic),
                                        )
                                    })
                                    .and_then(|result| result);
                                    let (executed, (mut results, mut errors)) = match outcome {
                                        Ok(settled) => (true, settled),
                                        Err(error) => {
                                            let results = batch
                                                .calls
                                                .iter()
                                                .map(|call| ToolCallResult {
                                                    call_id: call.id.clone(),
                                                    result: ToolResult::error(format!(
                                                        "Tool was not executed: {error}"
                                                    )),
                                                })
                                                .collect();
                                            (false, (results, vec![error]))
                                        }
                                    };
                                    let unloading = {
                                        let mut state = worker.state.lock().unwrap();
                                        state.current = None;
                                        let unloading = state.closed || generation.is_cancelled();
                                        if executed && !unloading && !cancel.is_cancelled() {
                                            state.guard.apply_batch(&batch.calls, &mut results);
                                        }
                                        unloading
                                    };
                                    if unloading {
                                        for item in &mut results {
                                            item.result = reload_cancelled();
                                        }
                                    }
                                    let published =
                                        std::panic::catch_unwind(AssertUnwindSafe(|| {
                                            timeline.append(
                                                EventKind::ToolResult(ToolResultData {
                                                    turn_id: batch.turn_id,
                                                    request_id: batch.request_id,
                                                    call_event_id: Some(call_event_id),
                                                    results,
                                                })
                                                .into(),
                                            )
                                        }))
                                        .map_err(|panic| {
                                            AgentError::fault(
                                                "ToolExecutor settlement",
                                                panic_message(panic),
                                            )
                                        })
                                        .and_then(|result| result);
                                    if let Err(error) = published {
                                        errors.push(error);
                                    }
                                    if let Err(error) = AgentError::aggregate(errors) {
                                        worker.errors.lock().unwrap().push(error.clone());
                                        faults.fail(error);
                                    }
                                    faults.notify();
                                });
                                Ok(())
                            })()
                        })
                    }),
                )
                .await?;
            ctx.provide_at(self.executor.clone(), service)?;
            Ok(Effect::Done)
        })
    }
}
#[derive(Clone)]
struct CallRuntime {
    binding: Arc<ToolBinding>,
    approval: Arc<Approval>,
    timeline: Arc<Timeline>,
    cancel: CancellationToken,
    call_event_id: String,
    session_id: String,
    branch_id: String,
    turn_id: String,
    request_id: String,
    emit_progress: bool,
}

fn resolved_write_target(call: &ToolCall) -> Option<PathBuf> {
    if !matches!(call.name.as_str(), "edit" | "write") {
        return None;
    }
    let raw = call.input.get("path")?.as_str()?;
    let path = Path::new(raw);
    (!raw.is_empty() && path.is_absolute()).then(|| path.to_path_buf())
}

fn fallback_write_target(
    raw: &str,
    workspace: Option<&Path>,
    home: Option<&Path>,
) -> Option<PathBuf> {
    if raw.is_empty() {
        return None;
    }
    let expanded = if raw == "~" {
        home?.to_path_buf()
    } else if let Some(rest) = raw.strip_prefix("~/").or_else(|| raw.strip_prefix("~\\")) {
        home?.join(rest)
    } else {
        PathBuf::from(raw)
    };
    let candidate = if expanded.is_absolute() {
        expanded
    } else {
        workspace?.join(expanded)
    };
    crate::workspace_tools::files::canonical_prefix(candidate).ok()
}

/// Returns a maximal leading prefix (length >= 2) of contiguous `edit`/`write`
/// calls whose resolved targets are distinct and already allowed without user
/// interaction, so they can run concurrently without overlapping writes or
/// simultaneous approval prompts.
async fn concurrent_edit_write_segment(
    runtime: &CallRuntime,
    calls: &[ToolCall],
    read_only: &[bool],
    workspace: Option<&Path>,
    home: Option<&Path>,
) -> Option<Vec<(usize, ToolCall, bool)>> {
    if calls.len() < 2 || read_only[0] || !matches!(calls[0].name.as_str(), "edit" | "write") {
        return None;
    }
    let mut candidates = Vec::new();
    for (offset, call) in calls.iter().enumerate() {
        if read_only[offset] || !matches!(call.name.as_str(), "edit" | "write") {
            break;
        }
        let Ok(tool) = runtime.binding.handler(&runtime.request_id, &call.name) else {
            break;
        };
        let risk = tool
            .handler
            .risk(call)
            .or(tool.definition.risk.as_deref())
            .map(str::to_owned);
        let already_resolved = risk.as_deref() == Some("write_filesystem");
        candidates.push((offset, call.clone(), tool, already_resolved, risk));
    }
    let workspace = workspace.map(Path::to_path_buf);
    let home = home.map(Path::to_path_buf);
    let prepared = futures_util::future::join_all(candidates.into_iter().map(
        |(offset, call, tool, already_resolved, risk)| {
            let workspace = workspace.clone();
            let home = home.clone();
            let cancel = runtime.cancel.clone();
            let approval = runtime.approval.clone();
            async move {
                let resolved = if already_resolved {
                    tool.handler
                        .resolve_write(call, cancel.clone())
                        .await
                        .ok()?
                } else {
                    call
                };
                let raw_path = resolved
                    .input
                    .get("path")
                    .and_then(serde_json::Value::as_str)?
                    .to_owned();
                let target =
                    if already_resolved && let Some(target) = resolved_write_target(&resolved) {
                        target
                    } else {
                        tokio::task::spawn_blocking(move || {
                            fallback_write_target(&raw_path, workspace.as_deref(), home.as_deref())
                        })
                        .await
                        .ok()??
                    };
                let approval_call = ApprovalCallData {
                    name: resolved.name.clone(),
                    input: resolved.input.clone(),
                };
                let allowed = approval
                    .would_allow(&approval_call, risk.as_deref(), &cancel)
                    .await;
                Some((offset, resolved, already_resolved, target, allowed))
            }
        },
    ))
    .await;
    let mut targets = HashSet::new();
    let mut segment = Vec::new();
    for entry in prepared {
        let Some((offset, resolved, already_resolved, target, allowed)) = entry else {
            break;
        };
        if !targets.insert(crate::workspace_tools::files::normalized_write_key(&target)) {
            break;
        }
        if !allowed {
            break;
        }
        segment.push((offset, resolved, already_resolved));
    }
    (segment.len() >= 2).then_some(segment)
}

fn is_concurrent_read(binding: &ToolBinding, request_id: &str, call: &ToolCall) -> bool {
    if call.name == "tool_search" {
        return true;
    }
    if let Ok(tool) = binding.handler(request_id, &call.name) {
        let risk = tool.handler.risk(call).or(tool.definition.risk.as_deref());
        if let Some(risk) = risk {
            return matches!(
                risk,
                "read_filesystem" | "read_workspace" | "read_network" | "read_state" | "read_only"
            );
        }
        if tool.handler.is_read_only_call(call) {
            return true;
        }
    }
    matches!(call.name.as_str(), "read" | "glob" | "grep")
}

async fn run_call(
    runtime: Arc<CallRuntime>,
    index: usize,
    call: ToolCall,
    already_resolved: bool,
) -> (usize, ToolCallResult, Vec<AgentError>) {
    if runtime.cancel.is_cancelled() {
        return (
            index,
            ToolCallResult {
                call_id: call.id,
                result: ToolResult::error("Tool cancelled before execution"),
            },
            vec![],
        );
    }
    let context = ToolExecutionContext {
        turn_id: runtime.turn_id.clone(),
        request_id: runtime.request_id.clone(),
        branch_id: runtime.branch_id.clone(),
    };
    let mut errors = Vec::new();
    if runtime.emit_progress
        && let Err(error) = runtime.timeline.append(
            EventKind::ToolStart(ToolStartData {
                turn_id: context.turn_id.clone(),
                request_id: context.request_id.clone(),
                call_event_id: runtime.call_event_id.clone(),
                call_id: call.id.clone(),
            })
            .into(),
        )
    {
        return (
            index,
            ToolCallResult {
                call_id: call.id,
                result: ToolResult::error("Tool was not executed: progress admission failed"),
            },
            vec![error],
        );
    }
    let span = tracing::info_span!(
        "tool.execute",
        session_id = %runtime.session_id,
        branch_id = %context.branch_id,
        turn_id = %context.turn_id,
        request_id = %context.request_id,
        call_id = %call.id,
        outcome = tracing::field::Empty
    );
    let interrupt = runtime.cancel.clone();
    let (result, outcome) = if runtime.cancel.is_cancelled() {
        (
            ToolResult::error("Tool cancelled before execution"),
            "interrupted",
        )
    } else {
        match AssertUnwindSafe(async {
            execute(
                &runtime.binding,
                &runtime.approval,
                call.clone(),
                context.clone(),
                runtime.cancel.clone(),
                already_resolved,
            )
            .await
        })
        .catch_unwind()
        .await
        {
            Ok(Ok(result)) => {
                let outcome = if interrupt.is_cancelled() {
                    "interrupted"
                } else if result.is_error == Some(true) {
                    "failure"
                } else {
                    "returned"
                };
                (result, outcome)
            }
            Ok(Err(error)) => {
                let outcome = if matches!(error, HostError::Cancelled(_)) {
                    "interrupted"
                } else {
                    "failure"
                };
                let reloading = matches!(&error, HostError::Cancelled(reason) if reason == CAPABILITY_RELOADING);
                let result = if reloading {
                    reload_cancelled()
                } else {
                    ToolResult::error(error.to_string())
                };
                (result, outcome)
            }
            Err(panic) => {
                let message = panic_message(panic);
                errors.push(AgentError::fault("ToolExecutor host", &message));
                (ToolResult::error(message), "defect")
            }
        }
    };
    if runtime.emit_progress
        && let Err(error) = runtime.timeline.append(
            EventKind::ToolCompleted(ToolCompletedData {
                turn_id: context.turn_id,
                request_id: context.request_id,
                call_event_id: runtime.call_event_id.clone(),
                call_id: call.id.clone(),
                result: result.clone(),
            })
            .into(),
        )
    {
        errors.push(error);
    }
    span.record(
        "outcome",
        if errors.is_empty() { outcome } else { "defect" },
    );
    (
        index,
        ToolCallResult {
            call_id: call.id,
            result,
        },
        errors,
    )
}

/// Admits one call through Approval, then runs its handler.
async fn execute(
    binding: &ToolBinding,
    approval: &Approval,
    call: ToolCall,
    context: ToolExecutionContext,
    cancel: CancellationToken,
    already_resolved: bool,
) -> Result<ToolResult, HostError> {
    let tool = match binding.handler(&context.request_id, &call.name) {
        Ok(tool) => tool,
        Err(message) => return Ok(ToolResult::error(message)),
    };
    let risk = tool.handler.risk(&call).or(tool.definition.risk.as_deref());
    let call = if !already_resolved && risk == Some("write_filesystem") {
        tool.handler.resolve_write(call, cancel.clone()).await?
    } else {
        call
    };
    approval
        .admit(
            AdmitCall {
                source: BranchSource::Tool {
                    turn_id: context.turn_id.clone(),
                    request_id: context.request_id.clone(),
                    call_id: call.id.clone(),
                },
                call: ApprovalCallData {
                    name: call.name.clone(),
                    input: call.input.clone(),
                },
            },
            risk,
            cancel.clone(),
        )
        .await?;
    tool.handler.execute(call, context, cancel).await
}

/// A committed batch without results was left by a reload and settles as
/// not executed.
fn rebuild(
    state: &mut ToolState,
    timeline: &Timeline,
    events: &[Arc<AgentEvent>],
) -> lacus_agent_runtime::Result<()> {
    let mut open = Vec::new();
    for event in events {
        match &event.kind {
            EventKind::StopInterrupt(data) => {
                state.interrupted = Some(data.reason.clone());
                state.guard.clear();
            }
            EventKind::TurnStart(_) | EventKind::TurnEnd(_) => {
                state.interrupted = None;
                state.guard.clear();
            }
            EventKind::ToolCall(batch) => open.push((event.id.clone(), batch.clone())),
            EventKind::ToolResult(data) => {
                open.retain(|(id, _)| data.call_event_id.as_ref() != Some(id))
            }
            _ => {}
        }
    }
    for (call_event_id, batch) in open {
        timeline.append(
            EventKind::ToolResult(ToolResultData {
                turn_id: batch.turn_id,
                request_id: batch.request_id,
                call_event_id: Some(call_event_id),
                results: batch
                    .calls
                    .iter()
                    .map(|call| ToolCallResult {
                        call_id: call.id.clone(),
                        result: reload_settled(ToolResult::error(format!(
                            "Tool was not executed: {CAPABILITY_RELOADING}"
                        ))),
                    })
                    .collect(),
            })
            .into(),
        )?;
    }
    Ok(())
}

/// The result of a call cancelled by a capability reload.
fn reload_cancelled() -> ToolResult {
    reload_settled(ToolResult::error(format!(
        "Tool execution cancelled: {CAPABILITY_RELOADING}"
    )))
}
/// Marks a result settled by a capability reload. The mark is internal state
/// (`structuredContent`); the turn that receives it ends Failed.
fn reload_settled(mut result: ToolResult) -> ToolResult {
    result
        .structured_content
        .get_or_insert_with(Default::default)
        .insert("settlement".into(), CAPABILITY_RELOADING.into());
    result
}
pub(crate) fn is_reload_settled(result: &ToolResult) -> bool {
    result
        .structured_content
        .as_ref()
        .and_then(|content| content.get("settlement"))
        .is_some_and(|value| value == CAPABILITY_RELOADING)
}
