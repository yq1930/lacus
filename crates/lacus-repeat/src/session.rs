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
    methods::{Interruption, MethodDecl, RpcError, SessionMethods, reply},
    prompt_guide::{GuideEntries, GuideEntry, GuideScope},
    timeline_tree::TreeCommands,
    tool_registry::{ToolContribution, ToolHandler, ToolRegistry},
};
use lacus_agent_runtime::{
    AgentError, BoxFuture, CAPABILITY_RELOADING, CollaborationRole, Names, SessionConfig,
};
use lacus_agent_types::{ToolCall, ToolDefinition, ToolResult, ToolSource};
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
        let input = match method {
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
                text::set(&branch, prompt, every)
            }
            "session.repeat.clear" => {
                if current(&self.tree, &branch)
                    .map_err(RpcError::from)?
                    .is_none()
                {
                    return Err(RpcError::invalid(format!(
                        "no loop is running on branch {branch}"
                    )));
                }
                text::clear(&branch, End::User, "")
            }
            _ => return Err(RpcError::invalid(format!("unknown method {method}"))),
        };
        let event = self
            .tree
            .input(branch, input)
            .await
            .map_err(RpcError::from)?;
        reply(json!({ "sequence": event.sequence }))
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
        let looped = current(&self.tree, &branch).map_err(|error| match error {
            AgentError::Reloading(_) => HostError::Cancelled(CAPABILITY_RELOADING.into()),
            error => HostError::failed(error.to_string()),
        })?;
        let Some(looped) = looped else {
            return Ok(ToolResult::error(text::NO_LOOP));
        };
        let (input, result) = if stop {
            (
                text::clear(&branch, End::Model, &reason),
                text::ENDED.to_owned(),
            )
        } else {
            if let Some(every) = looped.every {
                return Ok(ToolResult::error(text::fixed(every)));
            }
            let Some(delay) = delay else {
                return Ok(ToolResult::error(text::INVALID));
            };
            let now = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |since| since.as_millis() as u64);
            (
                text::wake(&branch, now + delay * 1_000, delay, &reason),
                text::scheduled(delay),
            )
        };
        match self.tree.input(branch, input).await {
            Ok(_) => Ok(ToolResult::text(result)),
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
