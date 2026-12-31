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
    platform: Key<crate::host_platform::HostPlatform>,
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
            platform: names.key()?,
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
            let home = ctx
                .get_at(&self.platform)
                .map(|platform| platform.home.clone())
                .or_else(|| {
                    std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
                        .filter(|home| !home.is_empty())
                        .map(PathBuf::from)
                });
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
                    [
                        "step/tool-call",
                        "stop/interrupt",
                        "input/message",
                        "turn/start",
                        "turn/end",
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
                                    "step/tool-call",
                                    "step/tool-result",
                                    "stop/interrupt",
                                    "input/message",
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
                                if let EventKind::InputMessage(data) = &event.kind {
                                    if data.user.is_some() {
                                        state.guard.clear();
                                    }
                                    return Ok(());
                                }
                                if matches!(
                                    event.kind,
                                    EventKind::TurnStart(_) | EventKind::TurnEnd(_)
                                ) {
                                    // Keep LoopGuard's sliding window across autonomous
                                    // follow-up turns (Gate/Critic/Goal) so cross-turn
                                    // failure loops are caught; only a new operator input
                                    // or StopInterrupt clears the guard.
                                    state.interrupted = None;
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
                                        let mut batch_guard = {
                                            let state = worker.state.lock().unwrap();
                                            state.guard.clone()
                                        };
                                        let mut ordered: Vec<Option<ToolCallResult>> =
                                            vec![None; count];
                                        let mut errors = Vec::new();
                                        let mut failed_write_paths: std::collections::HashSet<String> =
                                            std::collections::HashSet::new();
                                        let mut index = 0;
                                        while index < count {
                                            if ordered[index].is_some() {
                                                index += 1;
                                                continue;
                                            }
                                            if let Some((key, display)) = batch_write_target(
                                                &batch.calls[index],
                                                workspace.as_deref(),
                                                home.as_deref(),
                                            ) && failed_write_paths.contains(&key)
                                            {
                                                ordered[index] = Some(ToolCallResult {
                                                    call_id: batch.calls[index].id.clone(),
                                                    result: ToolResult::error(format!(
                                                        "Skipped: an earlier edit/write to `{display}` in this batch failed; fix the earlier failure before applying dependent edits."
                                                    )),
                                                });
                                                index += 1;
                                                continue;
                                            }
                                            if let Some(reason) =
                                                batch_guard.precheck(&batch.calls[index])
                                            {
                                                if let Some((key, _)) = batch_write_target(
                                                    &batch.calls[index],
                                                    workspace.as_deref(),
                                                    home.as_deref(),
                                                ) {
                                                    failed_write_paths.insert(key);
                                                }
                                                ordered[index] = Some(ToolCallResult {
                                                    call_id: batch.calls[index].id.clone(),
                                                    result: ToolResult::error(reason),
                                                });
                                                index += 1;
                                                continue;
                                            }
                                            let next_stop = (index..count)
                                                .find(|&i| {
                                                    ordered[i].is_some()
                                                        || batch_write_target(
                                                            &batch.calls[i],
                                                            workspace.as_deref(),
                                                            home.as_deref(),
                                                        )
                                                        .is_some_and(|(key, _)| {
                                                            failed_write_paths.contains(&key)
                                                        })
                                                        || (i > index
                                                            && batch_guard
                                                                .precheck(&batch.calls[i])
                                                                .is_some())
                                                })
                                                .unwrap_or(count);
                                            if let Some((segment, limit)) =
                                                concurrent_execution_wave(
                                                    &runtime,
                                                    &batch.calls[index..next_stop],
                                                    &read_only[index..next_stop],
                                                    &concurrent[index..next_stop],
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
                                                .buffer_unordered(limit)
                                                .collect::<Vec<_>>()
                                                .await;
                                                for (call_index, result, failures) in settled {
                                                    if result.result.is_error == Some(true)
                                                        && let Some((key, _)) = batch_write_target(
                                                            &batch.calls[call_index],
                                                            workspace.as_deref(),
                                                            home.as_deref(),
                                                        )
                                                    {
                                                        failed_write_paths.insert(key);
                                                    }
                                                    ordered[call_index] = Some(result);
                                                    errors.extend(failures);
                                                }
                                                for call_index in index..(index + len) {
                                                    if let Some(res) = ordered[call_index].as_ref() {
                                                        batch_guard.record_outcome(
                                                            &batch.calls[call_index],
                                                            res,
                                                        );
                                                    }
                                                }
                                                index += len;
                                            } else {
                                                let call = batch.calls[index].clone();
                                                let write_target = batch_write_target(
                                                    &call,
                                                    workspace.as_deref(),
                                                    home.as_deref(),
                                                );
                                                let (call_index, result, failures) = run_call(
                                                    runtime.clone(),
                                                    index,
                                                    call,
                                                    false,
                                                )
                                                .await;
                                                if result.result.is_error == Some(true)
                                                    && let Some((key, _)) = write_target
                                                {
                                                    failed_write_paths.insert(key);
                                                }
                                                batch_guard.record_outcome(
                                                    &batch.calls[call_index],
                                                    &result,
                                                );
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

fn batch_write_target(
    call: &ToolCall,
    workspace: Option<&Path>,
    home: Option<&Path>,
) -> Option<(String, String)> {
    if !matches!(call.name.as_str(), "edit" | "write") {
        return None;
    }
    let raw = call.input.get("path")?.as_str()?.trim();
    if raw.is_empty() {
        return None;
    }
    let key = resolved_write_target(call)
        .and_then(|path| {
            crate::workspace_tools::files::canonical_prefix(
                crate::workspace_tools::files::lexical(&path),
            )
            .ok()
        })
        .or_else(|| fallback_write_target(raw, workspace, home))
        .map(|path| {
            crate::workspace_tools::files::normalized_write_key(&path)
                .to_string_lossy()
                .into_owned()
        })
        .unwrap_or_else(|| raw.trim_start_matches("./").to_owned());
    Some((key, raw.to_owned()))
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
    crate::workspace_tools::files::canonical_prefix(
        crate::workspace_tools::files::lexical(&candidate),
    )
    .ok()
}

/// Collects a maximal leading dependency-safe concurrent wave (length >= 2)
/// combining approved read-only calls and disjoint, pre-approved `edit`/`write`
/// calls. Workspace-wide scans (`glob`, `grep`, `lsp`) never overlap with
/// filesystem writes, and `read` never overlaps with a write to the same path.
async fn concurrent_execution_wave(
    runtime: &CallRuntime,
    calls: &[ToolCall],
    read_only: &[bool],
    concurrent: &[bool],
    workspace: Option<&Path>,
    home: Option<&Path>,
) -> Option<(Vec<(usize, ToolCall, bool)>, usize)> {
    if calls.len() < 2 {
        return None;
    }
    enum Candidate {
        Read {
            offset: usize,
            call: ToolCall,
            read_only: bool,
        },
        Write {
            offset: usize,
            call: ToolCall,
            tool: Arc<crate::tool_registry::ToolContribution>,
            already_resolved: bool,
            risk: Option<String>,
        },
    }
    let mut candidates = Vec::new();
    for (offset, call) in calls.iter().enumerate() {
        if concurrent[offset] {
            candidates.push(Candidate::Read {
                offset,
                call: call.clone(),
                read_only: read_only[offset],
            });
        } else if !read_only[offset] && matches!(call.name.as_str(), "edit" | "write") {
            let Ok(tool) = runtime.binding.handler(&runtime.request_id, &call.name) else {
                break;
            };
            let risk = tool
                .handler
                .risk(call)
                .or(tool.definition.risk.as_deref())
                .map(str::to_owned);
            let already_resolved = risk.as_deref() == Some("write_filesystem");
            candidates.push(Candidate::Write {
                offset,
                call: call.clone(),
                tool,
                already_resolved,
                risk,
            });
        } else {
            break;
        }
    }
    if candidates.len() < 2 {
        return None;
    }
    let workspace = workspace.map(Path::to_path_buf);
    let home = home.map(Path::to_path_buf);
    enum Prepared {
        Read {
            offset: usize,
            call: ToolCall,
            read_only: bool,
            path_keys: Vec<(PathBuf, (u64, u64))>,
            workspace_scan: bool,
        },
        Write {
            offset: usize,
            call: ToolCall,
            already_resolved: bool,
            path_key: PathBuf,
            allowed: bool,
        },
    }
    let prepared = futures_util::future::join_all(candidates.into_iter().map(|candidate| {
        let workspace = workspace.clone();
        let home = home.clone();
        let cancel = runtime.cancel.clone();
        let approval = runtime.approval.clone();
        async move {
            match candidate {
                Candidate::Read {
                    offset,
                    call,
                    read_only,
                } => {
                    if call.name == "read" {
                        let raw_paths = read_raw_paths(&call);
                        let range = read_line_range(&call);
                        let resolved = if let Some(raw_paths) = raw_paths {
                            tokio::task::spawn_blocking(move || {
                                raw_paths
                                    .into_iter()
                                    .map(|raw_path| {
                                        fallback_write_target(
                                            &raw_path,
                                            workspace.as_deref(),
                                            home.as_deref(),
                                        )
                                    })
                                    .collect::<Option<Vec<_>>>()
                            })
                            .await
                            .ok()
                            .flatten()
                        } else {
                            None
                        };
                        let path_keys: Vec<(PathBuf, (u64, u64))> = resolved
                            .unwrap_or_default()
                            .iter()
                            .map(|path| {
                                (
                                    crate::workspace_tools::files::normalized_write_key(path),
                                    range,
                                )
                            })
                            .collect();
                        Some(Prepared::Read {
                            offset,
                            call,
                            read_only,
                            workspace_scan: path_keys.is_empty(),
                            path_keys,
                        })
                    } else {
                        let workspace_scan = !matches!(
                            call.name.as_str(),
                            "web_fetch"
                                | "web_search"
                                | "recall"
                                | "sessions"
                                | "terminal"
                                | "settings"
                                | "tool_search"
                                | "wait"
                        );
                        Some(Prepared::Read {
                            offset,
                            call,
                            read_only,
                            path_keys: Vec::new(),
                            workspace_scan,
                        })
                    }
                }
                Candidate::Write {
                    offset,
                    call,
                    tool,
                    already_resolved,
                    risk,
                } => {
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
                    let target = if already_resolved
                        && let Some(target) = resolved_write_target(&resolved)
                    {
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
                    Some(Prepared::Write {
                        offset,
                        call: resolved,
                        already_resolved,
                        path_key: crate::workspace_tools::files::normalized_write_key(&target),
                        allowed,
                    })
                }
            }
        }
    }))
    .await;

    let mut read_paths = HashSet::new();
    let mut read_ranges: std::collections::HashMap<PathBuf, Vec<(u64, u64)>> =
        std::collections::HashMap::new();
    let mut written_paths = HashSet::new();
    let mut has_workspace_scan = false;
    let mut all_read_only = true;
    let mut segment = Vec::new();
    for entry in prepared {
        let Some(item) = entry else {
            break;
        };
        match item {
            Prepared::Read {
                offset,
                call,
                read_only,
                path_keys,
                workspace_scan,
            } => {
                if workspace_scan && !written_paths.is_empty() {
                    break;
                }
                if path_keys.iter().any(|(key, _)| written_paths.contains(key)) {
                    break;
                }
                if call.name == "read"
                    && path_keys.iter().any(|(key, (start, end))| {
                        read_ranges.get(key).is_some_and(|ranges| {
                            ranges
                                .iter()
                                .any(|&(existing_start, existing_end)| {
                                    *start <= existing_end && existing_start <= *end
                                })
                        })
                    })
                {
                    break;
                }
                if workspace_scan {
                    has_workspace_scan = true;
                }
                for (key, range) in path_keys {
                    read_ranges.entry(key.clone()).or_default().push(range);
                    read_paths.insert(key);
                }
                all_read_only &= read_only;
                segment.push((offset, call, false));
            }
            Prepared::Write {
                offset,
                call,
                already_resolved,
                path_key,
                allowed,
            } => {
                if !allowed
                    || has_workspace_scan
                    || read_paths.contains(&path_key)
                    || !written_paths.insert(path_key)
                {
                    break;
                }
                all_read_only = false;
                segment.push((offset, call, already_resolved));
            }
        }
    }
    if segment.len() < 2 {
        return None;
    }
    let limit = if all_read_only { 16 } else { 8 };
    Some((segment, limit))
}

fn read_raw_paths(call: &ToolCall) -> Option<Vec<String>> {
    if let Some(path) = call.input.get("path").and_then(serde_json::Value::as_str) {
        return Some(vec![path.to_owned()]);
    }
    let paths = call.input.get("paths")?.as_array()?;
    if paths.is_empty() {
        return None;
    }
    paths
        .iter()
        .map(|item| item.as_str().map(str::to_owned))
        .collect()
}

fn read_line_range(call: &ToolCall) -> (u64, u64) {
    let parse_pos = |key: &str| -> Option<u64> {
        let value = call.input.get(key)?;
        let n = match value {
            serde_json::Value::Number(n) => n.as_f64()?,
            serde_json::Value::String(s) => s.trim().parse::<f64>().ok()?,
            _ => return None,
        };
        (n.fract() == 0.0 && n >= 1.0 && n <= u64::MAX as f64).then_some(n as u64)
    };
    let start = parse_pos("offset").unwrap_or(1);
    let end = match parse_pos("limit") {
        Some(limit) => start.saturating_add(limit).saturating_sub(1),
        None => u64::MAX,
    };
    (start, end)
}

fn is_concurrent_read(binding: &ToolBinding, request_id: &str, call: &ToolCall) -> bool {
    if call.name == "tool_search" {
        return true;
    }
    if let Ok(tool) = binding.handler(request_id, &call.name) {
        let risk = tool.handler.risk(call).or(tool.definition.risk.as_deref());
        if matches!(risk, Some("write_filesystem" | "execute_process")) {
            return false;
        }
        if matches!(
            risk,
            Some(
                "read_filesystem"
                    | "read_workspace"
                    | "read_network"
                    | "read_state"
                    | "read_only"
            )
        ) || tool.handler.is_read_only_call(call)
        {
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
    let timeout = tool
        .handler
        .timeout(&call)
        .or_else(|| default_tool_timeout(&tool, &call));
    if let Some(limit) = timeout {
        let tool_name = call.name.clone();
        let call_cancel = cancel.child_token();
        match tokio::time::timeout(
            limit,
            tool.handler.execute(call, context, call_cancel.clone()),
        )
        .await
        {
            Ok(result) => result,
            Err(_) => {
                call_cancel.cancel();
                Ok(ToolResult::error(format!(
                    "Tool `{tool_name}` timed out after {}s and was cancelled. Scope the operation or retry.",
                    limit.as_secs()
                )))
            }
        }
    } else {
        tool.handler.execute(call, context, cancel).await
    }
}

/// Default execution watchdog bound for tools that do not manage their own
/// long-running or interactive deadlines.
fn default_tool_timeout(
    tool: &crate::tool_registry::ToolContribution,
    call: &ToolCall,
) -> Option<std::time::Duration> {
    if tool.definition.source == ToolSource::Dynamic || call.name.starts_with("mcp__") {
        return None;
    }
    if matches!(
        call.name.as_str(),
        "exec"
            | "execute"
            | "wait"
            | "ask_user"
            | "exit_plan_mode"
            | "shell"
            | "terminal_run"
            | "evaluate_candidates"
    ) {
        return None;
    }
    Some(std::time::Duration::from_secs(180))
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
