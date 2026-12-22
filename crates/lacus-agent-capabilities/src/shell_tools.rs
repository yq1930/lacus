//! Session-level tool host for the persistent shell: the `execute` tool.
//!
//! Defines the tool, resolves the calling branch's ShellSession, and
//! dispatches execution.

use crate::{
    host::{HostError, ToolDriver, ToolExecutionContext, ToolHost},
    host_platform::{HostPlatform, ISOLATION_SUMMARY},
    shell_session::{CallContext, ShellSession},
    timeline_tree::TreeCommands,
};
use lacus_agent_runtime::{AgentBuilder, AgentError, CAPABILITY_RELOADING, Names};
use lacus_agent_types::{ToolCall, ToolResult};
use rutis::Ctx;
use rutis::host::{BoxFuture, CtxHost, DynPlugin, Effect, Key, TypeKey};
use serde_json::json;
use std::sync::Arc;

/// The `execute` tool definition.
fn execute_definition(platform: &HostPlatform) -> lacus_agent_types::ToolDefinition {
    let mut env_line = format!(
        "Environment: {}/{}",
        platform.os.node_platform(),
        platform.arch
    );
    if let Some(isolation) = ISOLATION_SUMMARY {
        env_line = format!("{env_line}\n{isolation}");
    }
    crate::tool_registry::definition(
        "execute",
        &format!(
            "{env_line}\n\nRun commands in a persistent shell. Working directory, environment variables, shell variables and background jobs persist across calls.\n\n- runInBackground returns a taskId and an output file path at once; the session wakes when the command completes.\n- If a command is still running at the timeout, the call returns its output so far with a taskId and an output file path. The command keeps running and occupies the shell; the session wakes when it completes.\n- While the shell is occupied, a call does not run its command: it waits up to timeoutMs for the running command and returns its new output.\n- In PowerShell, background commands run in a separate process: environment variables and the working directory are inherited, PowerShell variables and functions are not."
        ),
        json!({
            "type": "object",
            "properties": {
                "command": { "type": "string", "description": "Shell command to execute." },
                "runInBackground": { "type": "boolean", "description": "Run in background without waiting. Returns a taskId and an output file path; the session wakes when the command completes." },
                "timeoutMs": { "type": "number", "description": "Optional milliseconds to wait before returning; a command still running keeps running. Default 300000." }
            },
            "required": ["command"]
        }),
    )
}

/// The tool driver.
struct ShellToolsDriver {
    platform: Arc<HostPlatform>,
    tree: Arc<TreeCommands>,
}

impl ToolDriver for ShellToolsDriver {
    fn definitions(&self) -> Vec<lacus_agent_types::ToolDefinition> {
        let mut definition = execute_definition(&self.platform);
        definition.risk = Some("execute_process".into());
        vec![definition]
    }

    fn execute(
        &self,
        call: ToolCall,
        context: ToolExecutionContext,
        cancel: tokio_util::sync::CancellationToken,
    ) -> crate::host::HostFuture<'_, ToolResult> {
        let tree = self.tree.clone();
        Box::pin(async move {
            let branch = tree.get(&context.branch_id).map_err(host_error)?;
            let session = branch.service::<ShellSession>().map_err(host_error)?;
            let input = call.input;
            let Some(command) = input
                .get("command")
                .and_then(serde_json::Value::as_str)
                .filter(|command| !command.trim().is_empty())
                .map(str::to_owned)
            else {
                return Err(HostError::failed("command is required"));
            };
            let run_in_background = input
                .get("runInBackground")
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(false);
            let timeout_ms = parse_timeout_ms(input.get("timeoutMs"));
            let call_context = CallContext {
                turn_id: context.turn_id,
                request_id: context.request_id,
                call_id: call.id,
            };
            let cancelled = cancel.clone();
            session
                .run(command, call_context, timeout_ms, run_in_background, cancel)
                .await
                .map_err(|error| {
                    if cancelled.is_cancelled()
                        || error == "cancelled"
                        || error == "shell session closed"
                    {
                        HostError::Cancelled(error)
                    } else {
                        HostError::failed(error)
                    }
                })
        })
    }
}

fn host_error(error: AgentError) -> HostError {
    match error {
        AgentError::Reloading(_) => HostError::Cancelled(CAPABILITY_RELOADING.into()),
        error => HostError::failed(error.to_string()),
    }
}

fn parse_timeout_ms(value: Option<&serde_json::Value>) -> u64 {
    const DEFAULT: u64 = 300_000;
    let Some(value) = value else {
        return DEFAULT;
    };
    if let Some(ms) = value.as_u64() {
        return ms;
    }
    match value.as_f64() {
        Some(number)
            if number.is_finite()
                && number >= 0.0
                && number.fract() == 0.0
                && number <= 9_007_199_254_740_991.0 =>
        {
            number as u64
        }
        _ => DEFAULT,
    }
}

/// Installs the shell tools into a Session.
pub fn install(builder: &mut AgentBuilder) {
    builder.require_feature(
        lacus_agent_runtime::Feature::new("ShellTools").session("ShellTools", |names| {
            Ok(Box::new(ShellToolsPlugin::new(names)?))
        }),
    );
}

/// The plugin.
pub struct ShellToolsPlugin {
    host: Key<ToolHost>,
    platform: Key<HostPlatform>,
    tree: Key<TreeCommands>,
}

impl ShellToolsPlugin {
    pub fn new(names: &Names<'_>) -> rutis::Result<Self> {
        Ok(Self {
            host: names.key()?,
            platform: names.key()?,
            tree: names.key()?,
        })
    }
}

impl DynPlugin for ShellToolsPlugin {
    fn name(&self) -> &str {
        "ShellTools"
    }
    fn injects(&self) -> Vec<TypeKey> {
        vec![self.platform.erase(), self.tree.erase()]
    }
    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        Box::pin(async move {
            let platform = ctx.require_at(&self.platform)?;
            let tree = ctx.require_at(&self.tree)?;
            let driver = Arc::new(ShellToolsDriver { platform, tree });
            ctx.provide_at(self.host.clone(), Arc::new(ToolHost(driver)))?;
            Ok(Effect::Done)
        })
    }
}
