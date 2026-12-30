//! Repeat's Session part ([Repeat](../../../docs/design/plugins/Repeat.md) §2,
//! §3): the `session.repeat.set` and `clear` methods, the `schedule_wakeup`
//! tool and the guide entry, in every Session but a member's. Each writes one
//! change input on its branch; the branch part does the rest.

use crate::branch::{Current, RepeatLoop};
use crate::text::{
    self, DELAY_MAX, DELAY_MIN, EVERY_MAX, EVERY_MIN, End, PROMPT_LIMIT, REASON_LIMIT,
};
use lacus_agent_capabilities::{
    host::{HostError, HostFuture, ToolExecutionContext},
    input_queue::{InputQueue, Withdrawal},
    methods::{Interruption, MethodDecl, RpcError, SessionMethods, reply},
    prompt_guide::{GuideEntries, GuideEntry, GuideScope},
    timeline_tree::TreeCommands,
    tool_registry::{ToolContribution, ToolHandler, ToolRegistry},
};
use lacus_agent_runtime::{
    AgentError, BoxFuture, CAPABILITY_RELOADING, CollaborationRole, Names, SessionConfig,
};
use lacus_agent_types::{InputWithdrawData, ToolCall, ToolDefinition, ToolResult, ToolSource};
use rutis::Ctx;
use rutis::host::{CtxHost, DynPlugin, Effect, Key, TypeKey};
use serde_json::{Value, json};
use std::{
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};
use tokio_util::sync::CancellationToken;

pub struct RepeatSession {
    tree: Key<TreeCommands>,
    tools: Key<ToolRegistry>,
    methods: Key<SessionMethods>,
    guide: Key<GuideEntries>,
    config: Key<SessionConfig>,
}

impl RepeatSession {
    pub fn new(names: &Names<'_>) -> rutis::Result<Self> {
        Ok(Self {
            tree: names.key()?,
            tools: names.key()?,
            methods: names.key()?,
            guide: names.key()?,
            config: names.key()?,
        })
    }
}

impl DynPlugin for RepeatSession {
    fn name(&self) -> &str {
        crate::SESSION_PART
    }
    fn injects(&self) -> Vec<TypeKey> {
        vec![
            self.tree.erase(),
            self.tools.erase(),
            self.methods.erase(),
            self.guide.erase(),
            self.config.erase(),
        ]
    }
    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        Box::pin(async move {
            // A member's replies go to its leader: no one there starts a loop.
            if ctx.require_at(&self.config)?.collaboration_role == CollaborationRole::Member {
                return Ok(Effect::Done);
            }
            let tree = ctx.require_at(&self.tree)?;
            ctx.require_at(&self.guide)?.register(
                ctx,
                GuideScope::Session,
                GuideEntry {
                    markers: vec![text::MARKER.into()],
                    order: 56,
                    text: text::ENTRY.into(),
                },
            )?;
            ctx.require_at(&self.tools)?.register(
                ctx,
                ToolContribution {
                    definition: ToolDefinition {
                        name: text::TOOL.into(),
                        description: text::TOOL_DESCRIPTION.into(),
                        input_schema: serde_json::from_value(text::tool_schema())
                            .expect("the schedule_wakeup schema is valid"),
                        source: ToolSource::Extension,
                        risk: Some("session".into()),
                        metadata: None,
                        file_changes: None,
                    },
                    handler: Arc::new(ScheduleWakeup { tree: tree.clone() }),
                },
            )?;
            let owner = Arc::new(Methods { tree });
            ctx.require_at(&self.methods)?.register(
                ctx,
                "session.repeat",
                ["set", "clear"]
                    .into_iter()
                    .map(|name| {
                        MethodDecl::new(
                            &format!("session.repeat.{name}"),
                            true,
                            Interruption::Report,
                        )
                    })
                    .collect(),
                Arc::new(move |method, params, _cancel, _progress| {
                    let owner = owner.clone();
                    Box::pin(async move { owner.call(&method, params).await })
                }),
            )?;
            Ok(Effect::Done)
        })
    }
}

/// The loop in force on `branch`, read from its branch part.
fn current(tree: &TreeCommands, branch: &str) -> Result<Option<Current>, AgentError> {
    Ok(tree.get(branch)?.service::<RepeatLoop>()?.current())
}

struct Methods {
    tree: Arc<TreeCommands>,
}

impl Methods {
    async fn call(&self, method: &str, params: Value) -> Result<Value, RpcError> {
        let branch = branch_of(&params)?;
        match method {
            "session.repeat.set" => {
                let prompt = params
                    .get("prompt")
                    .and_then(Value::as_str)
                    .filter(|prompt| {
                        !prompt.trim().is_empty() && prompt.chars().count() <= PROMPT_LIMIT
                    })
                    .ok_or_else(|| {
                        RpcError::invalid(format!("prompt must be 1 to {PROMPT_LIMIT} characters"))
                    })?;
                let every = match params.get("everySeconds") {
                    None | Some(Value::Null) => None,
                    Some(value) => Some(
                        value
                            .as_u64()
                            .filter(|every| (EVERY_MIN..=EVERY_MAX).contains(every))
                            .ok_or_else(|| {
                                RpcError::invalid(format!(
                                    "everySeconds must be a whole number from {EVERY_MIN} to {EVERY_MAX}"
                                ))
                            })?,
                    ),
                };
                let repeat = self
                    .tree
                    .get(&branch)
                    .and_then(|branch| branch.service::<RepeatLoop>())
                    .map_err(RpcError::from)?;
                let _held = repeat.hold().await;
                if let Some(queued) = repeat.current().and_then(|current| current.queued) {
                    let queue = self
                        .tree
                        .get(&branch)
                        .and_then(|branch| branch.service::<InputQueue>())
                        .map_err(RpcError::from)?;
                    let (answer, _) = queue
                        .withdraw(
                            InputWithdrawData {
                                input_id: queued.input_id,
                                reason: Some("Replaced by a new loop".into()),
                            },
                            None,
                        )
                        .await
                        .map_err(RpcError::from)?;
                    if let Withdrawal::Deleted { sequence } = answer {
                        repeat.wrote(sequence);
                    }
                }
                let event = self
                    .tree
                    .input(branch.clone(), text::set(&branch, prompt, every))
                    .await
                    .map_err(RpcError::from)?;
                repeat.wrote(event.sequence);
                reply(json!({ "sequence": event.sequence }))
            }
            "session.repeat.clear" => {
                let repeat = self
                    .tree
                    .get(&branch)
                    .and_then(|branch| branch.service::<RepeatLoop>())
                    .map_err(RpcError::from)?;
                // The branch part decides nothing until the stop is written,
                // so the queue's deletion below neither ends the loop on its
                // own nor lets a next run in before the stop.
                let _held = repeat.hold().await;
                let Some(current) = repeat.current() else {
                    return Err(RpcError::invalid(format!(
                        "no loop is running on branch {branch}"
                    )));
                };
                // A run no turn has taken yet would still run after the
                // clear, and a set taken after it would bring the loop's
                // rule back into the context: it leaves the queue first. A
                // set that leaves it ends the loop before it began.
                if let Some(queued) = current.queued {
                    let queue = self
                        .tree
                        .get(&branch)
                        .and_then(|branch| branch.service::<InputQueue>())
                        .map_err(RpcError::from)?;
                    let (answer, _) = queue
                        .withdraw(
                            InputWithdrawData {
                                input_id: queued.input_id,
                                reason: Some("The loop was stopped".into()),
                            },
                            None,
                        )
                        .await
                        .map_err(RpcError::from)?;
                    if let Withdrawal::Deleted { sequence } = answer {
                        repeat.wrote(sequence);
                        if queued.set {
                            return reply(json!({ "sequence": sequence }));
                        }
                    }
                }
                let event = self
                    .tree
                    .input(branch.clone(), text::clear(&branch, End::User, ""))
                    .await
                    .map_err(RpcError::from)?;
                repeat.wrote(event.sequence);
                reply(json!({ "sequence": event.sequence }))
            }
            _ => Err(RpcError::invalid(format!("unknown method {method}"))),
        }
    }
}

/// The branch a call names: `main` when it omits `branchId`.
fn branch_of(params: &Value) -> Result<String, RpcError> {
    match params.get("branchId") {
        None => Ok("main".to_owned()),
        Some(Value::String(branch)) if !branch.is_empty() => Ok(branch.clone()),
        Some(_) => Err(RpcError::invalid("branchId must be a non-empty string")),
    }
}

/// The `schedule_wakeup` tool: the next run of a loop the model paces, or
/// the end of either kind of loop.
struct ScheduleWakeup {
    tree: Arc<TreeCommands>,
}

impl ScheduleWakeup {
    async fn run(
        &self,
        call: ToolCall,
        context: ToolExecutionContext,
    ) -> Result<ToolResult, HostError> {
        let stop = match call.input.get("stop") {
            None | Some(Value::Null) => false,
            Some(Value::Bool(stop)) => *stop,
            Some(_) => return Ok(ToolResult::error(text::INVALID)),
        };
        let reason = match call.input.get("reason") {
            None | Some(Value::Null) => String::new(),
            Some(Value::String(reason)) if reason.chars().count() <= REASON_LIMIT => {
                reason.trim().to_owned()
            }
            Some(_) => return Ok(ToolResult::error(text::INVALID)),
        };
        let delay = match call.input.get("delaySeconds") {
            None | Some(Value::Null) => None,
            Some(value) => match value.as_f64() {
                Some(delay) if delay.is_finite() && delay.fract() == 0.0 => {
                    Some((delay.max(0.0) as u64).clamp(DELAY_MIN, DELAY_MAX))
                }
                _ => return Ok(ToolResult::error(text::INVALID)),
            },
        };
        let branch = context.branch_id;
        if stop {
            let repeat = self
                .tree
                .get(&branch)
                .and_then(|handle| handle.service::<RepeatLoop>())
                .map_err(|error| match error {
                    AgentError::Reloading(_) => HostError::Cancelled(CAPABILITY_RELOADING.into()),
                    error => HostError::failed(error.to_string()),
                })?;
            let _held = repeat.hold().await;
            let Some(looped) = repeat.current() else {
                return Ok(ToolResult::error(text::NO_LOOP));
            };
            if let Some(queued) = looped.queued {
                let queue = self
                    .tree
                    .get(&branch)
                    .and_then(|handle| handle.service::<InputQueue>())
                    .map_err(|error| match error {
                        AgentError::Reloading(_) => {
                            HostError::Cancelled(CAPABILITY_RELOADING.into())
                        }
                        error => HostError::failed(error.to_string()),
                    })?;
                if let Ok((Withdrawal::Deleted { sequence }, _)) = queue
                    .withdraw(
                        InputWithdrawData {
                            input_id: queued.input_id,
                            reason: Some("The loop was stopped".into()),
                        },
                        None,
                    )
                    .await
                {
                    repeat.wrote(sequence);
                    if queued.set {
                        return Ok(ToolResult::text(text::ENDED.to_owned()));
                    }
                }
            }
            return match self
                .tree
                .input(branch.clone(), text::clear(&branch, End::Model, &reason))
                .await
            {
                Ok(event) => {
                    repeat.wrote(event.sequence);
                    Ok(ToolResult::text(text::ENDED.to_owned()))
                }
                Err(error) => Ok(ToolResult::error(error.to_string())),
            };
        }
        let looped = current(&self.tree, &branch).map_err(|error| match error {
            AgentError::Reloading(_) => HostError::Cancelled(CAPABILITY_RELOADING.into()),
            error => HostError::failed(error.to_string()),
        })?;
        let Some(looped) = looped else {
            return Ok(ToolResult::error(text::NO_LOOP));
        };
        if let Some(every) = looped.every {
            return Ok(ToolResult::error(text::fixed(every)));
        }
        let Some(delay) = delay else {
            return Ok(ToolResult::error(text::INVALID));
        };
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |since| since.as_millis() as u64);
        let input = text::wake(&branch, now + delay * 1_000, delay, &reason);
        let result = text::scheduled(delay);
        match self.tree.input(branch.clone(), input).await {
            Ok(event) => {
                if let Ok(handle) = self.tree.get(&branch)
                    && let Ok(repeat) = handle.service::<RepeatLoop>()
                {
                    repeat.wrote(event.sequence);
                }
                Ok(ToolResult::text(result))
            }
            Err(error) => Ok(ToolResult::error(error.to_string())),
        }
    }
}

impl ToolHandler for ScheduleWakeup {
    fn execute(
        &self,
        call: ToolCall,
        context: ToolExecutionContext,
        _cancel: CancellationToken,
    ) -> HostFuture<'_, ToolResult> {
        Box::pin(self.run(call, context))
    }
}
