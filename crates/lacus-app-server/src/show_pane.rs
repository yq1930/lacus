//! The `show_pane` tool: the model opens a pane of the Lacus workspace beside
//! the conversation, so the user sees what it points at instead of reading a
//! description of it, as Claude Code's `show_pane` does
//! ([web workspace §4.21](../../../docs/design/web-workspace.md#421-showing-a-pane)).
//! The daemon checks what a call names, a file of the Session's folder, a
//! terminal of the Session or a page on this computer, and that a Lacus window
//! has the Session open; the window opens the pane when the call's result
//! comes. A member works for its leader rather than the user, so a member has
//! no such tool.

use crate::terminals::TerminalNames;
use lacus_agent_capabilities::{
    environment_clients::{ClientChannel, SessionClientsHost},
    host::{HostFuture, ToolExecutionContext},
    host_platform::HostPlatform,
    tool_registry::{ToolContribution, ToolHandler, ToolRegistry},
};
use lacus_agent_runtime::{
    CollaborationRole, Names, PartRegistry, PartScope, SessionConfig, SessionIdentity,
};
use lacus_agent_types::{JsonObject, ToolCall, ToolDefinition, ToolResult, ToolSource};
use rutis::Ctx;
use rutis::host::{BoxFuture, CtxHost, DynPlugin, Effect, Key, TypeKey};
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
};
use tokio_util::sync::CancellationToken;

const PLUGIN: &str = "ShowPane";
/// The Session part's name.
const PART: &str = "ShowPaneTool";
const NAME: &str = "show_pane";
/// The panes a call names, as the schema lists them.
const PANES: [&str; 9] = [
    "changes", "file", "terminal", "preview", "plan", "tasks", "members", "git", "details",
];
/// The hosts of a page on this computer, as the workspace's preview takes them.
const LOCAL_HOSTS: [&str; 5] = ["localhost", "127.0.0.1", "0.0.0.0", "[::1]", "[::]"];

const DESCRIPTION: &str = "Open a pane of the Lacus workspace beside the conversation, so the user sees what you point at instead of a description of it. changes shows the files this session changed with their diffs, at one file's changes when path names it; file opens a file of the working directory in the file view, at a line or a range of lines; terminal shows the Terminal tab, at one terminal when terminal names it; preview shows the browser preview, at a page of a dev server on this computer when url names it; plan, tasks, members, git and details show the plan, the task list, the members' work, the Git view and this session's details (context use, model and settings). Use it when showing the thing is the point of what you say, such as the diff of work you finished, the line an error comes from or the page you just changed; not for every file you read or edit. It only opens the pane, in the Lacus window that has this session open.";

const NO_WINDOW: &str = "No Lacus window has this session open, so no pane opened. Say in words where the user finds what you meant to show.";

fn schema() -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["pane"],
        "properties": {
            "pane": {
                "type": "string",
                "enum": PANES,
                "description": "The pane to open."
            },
            "path": {
                "type": "string",
                "description": "For file: the file to open, relative to the working directory or absolute. For changes: the changed file to show first."
            },
            "line": {
                "type": "integer",
                "minimum": 1,
                "description": "For file: the line to show."
            },
            "endLine": {
                "type": "integer",
                "minimum": 1,
                "description": "For file: the last line of a range that starts at line."
            },
            "terminal": {
                "type": "string",
                "description": "For terminal: the terminal's id or title, as the terminal tool lists them."
            },
            "url": {
                "type": "string",
                "description": "For preview: a page on this computer to show, such as http://localhost:5173/settings."
            }
        }
    })
}

/// The process row: registers the Session part with the presence view and the
/// terminals it checks calls against.
pub(crate) struct ShowPanePlugin {
    clients: Key<SessionClientsHost>,
    terminals: Key<TerminalNames>,
    platform: Key<HostPlatform>,
    parts: Key<PartRegistry>,
    output_root: PathBuf,
}

impl ShowPanePlugin {
    pub(crate) fn new(names: &Names<'_>, output_root: PathBuf) -> rutis::Result<Self> {
        Ok(Self {
            clients: names.key()?,
            terminals: names.key()?,
            platform: names.key()?,
            parts: names.key()?,
            output_root,
        })
    }
}

impl DynPlugin for ShowPanePlugin {
    fn name(&self) -> &str {
        PLUGIN
    }

    fn injects(&self) -> Vec<TypeKey> {
        vec![
            self.clients.erase(),
            self.terminals.erase(),
            self.platform.erase(),
            self.parts.erase(),
        ]
    }

    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        Box::pin(async move {
            let clients = ctx.require_at(&self.clients)?;
            let terminals = ctx.require_at(&self.terminals)?;
            let home = ctx.require_at(&self.platform)?.home.clone();
            let output_root = self.output_root.clone();
            let parts = ctx.require_at(&self.parts)?;
            PartRegistry::register(&parts, ctx, PartScope::Session, PART, move |mount| {
                Ok(Some(Box::new(ShowPaneSessionPlugin {
                    identity: mount.names.key()?,
                    config: mount.names.key()?,
                    tools: mount.names.key()?,
                    clients: clients.clone(),
                    terminals: terminals.clone(),
                    home: home.clone(),
                    output_root: output_root.clone(),
                })))
            })?;
            Ok(Effect::Done)
        })
    }
}

/// The Session part: the `show_pane` tool of every Session but a member's.
struct ShowPaneSessionPlugin {
    identity: Key<SessionIdentity>,
    config: Key<SessionConfig>,
    tools: Key<ToolRegistry>,
    clients: Arc<SessionClientsHost>,
    terminals: Arc<TerminalNames>,
    home: PathBuf,
    output_root: PathBuf,
}

impl DynPlugin for ShowPaneSessionPlugin {
    fn name(&self) -> &str {
        PART
    }

    fn injects(&self) -> Vec<TypeKey> {
        vec![
            self.identity.erase(),
            self.config.erase(),
            self.tools.erase(),
        ]
    }

    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        Box::pin(async move {
            let config = ctx.require_at(&self.config)?;
            if config.collaboration_role == CollaborationRole::Member || !config.workspace_ui {
                return Ok(Effect::Done);
            }
            let identity = ctx.require_at(&self.identity)?;
            ctx.require_at(&self.tools)?.register(
                ctx,
                ToolContribution {
                    definition: ToolDefinition {
                        name: NAME.into(),
                        description: DESCRIPTION.into(),
                        input_schema: serde_json::from_value(schema()).expect("valid tool schema"),
                        source: ToolSource::Extension,
                        risk: Some("session".into()),
                        file_changes: None,
                        metadata: None,
                    },
                    handler: Arc::new(ShowPane {
                        session_id: identity.session_id.clone(),
                        cwd: PathBuf::from(&config.cwd),
                        home: self.home.clone(),
                        output_root: self.output_root.clone(),
                        clients: self.clients.clone(),
                        terminals: self.terminals.clone(),
                    }),
                },
            )?;
            Ok(Effect::Done)
        })
    }
}

struct ShowPane {
    session_id: String,
    cwd: PathBuf,
    home: PathBuf,
    output_root: PathBuf,
    clients: Arc<SessionClientsHost>,
    terminals: Arc<TerminalNames>,
}

impl ToolHandler for ShowPane {
    fn execute(
        &self,
        call: ToolCall,
        _context: ToolExecutionContext,
        _cancel: CancellationToken,
    ) -> HostFuture<'_, ToolResult> {
        Box::pin(async move {
            Ok(match self.run(&call.input).await {
                Ok(text) => ToolResult::text(text),
                Err(reason) => ToolResult::error(reason),
            })
        })
    }
}

#[derive(Debug, PartialEq)]
enum Request {
    Changes {
        path: Option<String>,
    },
    File {
        path: String,
        line: Option<u64>,
        end_line: Option<u64>,
    },
    Terminal {
        terminal: Option<String>,
    },
    Preview {
        url: Option<String>,
    },
    /// A pane that takes nothing more: its name as the result says it.
    Plain(&'static str),
}

impl Request {
    fn parse(input: &JsonObject) -> Result<Self, String> {
        let pane = input
            .get("pane")
            .and_then(Value::as_str)
            .and_then(|pane| PANES.into_iter().find(|known| *known == pane))
            .ok_or_else(|| format!("pane must be one of {}.", PANES.join(", ")))?;
        let takes: &[&str] = match pane {
            "changes" => &["path"],
            "file" => &["path", "line", "endLine"],
            "terminal" => &["terminal"],
            "preview" => &["url"],
            _ => &[],
        };
        if let Some(field) = input
            .iter()
            .find(|(key, value)| {
                key.as_str() != "pane" && !value.is_null() && !takes.contains(&key.as_str())
            })
            .map(|(key, _)| key)
        {
            return Err(match takes {
                [] => format!("The {pane} pane takes nothing but pane, not {field}."),
                [one] => format!("The {pane} pane takes {one}, not {field}."),
                [rest @ .., last] => format!(
                    "The {pane} pane takes {} and {last}, not {field}.",
                    rest.join(", ")
                ),
            });
        }
        let text = |key: &str| -> Result<Option<String>, String> {
            match input.get(key) {
                None | Some(Value::Null) => Ok(None),
                Some(Value::String(value)) if value.contains('\0') => {
                    Err(format!("{key} must be text."))
                }
                Some(Value::String(value)) => {
                    let value = value.trim();
                    Ok((!value.is_empty()).then(|| value.to_owned()))
                }
                Some(_) => Err(format!("{key} must be text.")),
            }
        };
        let number = |key: &str| -> Result<Option<u64>, String> {
            match input.get(key) {
                None | Some(Value::Null) => Ok(None),
                Some(value) => value
                    .as_u64()
                    .filter(|number| *number >= 1)
                    .map(Some)
                    .ok_or_else(|| format!("{key} must be a line number from 1.")),
            }
        };
        Ok(match pane {
            "changes" => Self::Changes {
                path: text("path")?,
            },
            "file" => {
                let path = text("path")?.ok_or("The file pane needs path: the file to open.")?;
                let (line, end_line) = (number("line")?, number("endLine")?);
                match (line, end_line) {
                    (None, Some(_)) => {
                        return Err("endLine needs line, where the range starts.".into());
                    }
                    (Some(line), Some(end)) if end < line => {
                        return Err("endLine must not come before line.".into());
                    }
                    _ => {}
                }
                Self::File {
                    path,
                    line,
                    end_line,
                }
            }
            "terminal" => Self::Terminal {
                terminal: text("terminal")?,
            },
            "preview" => Self::Preview {
                url: text("url")?.map(|url| local_page(&url)).transpose()?,
            },
            "plan" => Self::Plain("The Plan pane"),
            "tasks" => Self::Plain("The Tasks pane"),
            "members" => Self::Plain("The Members pane"),
            "git" => Self::Plain("The Git pane"),
            _ => Self::Plain("This session's Details pane"),
        })
    }
}

impl ShowPane {
    async fn run(&self, input: &JsonObject) -> Result<String, String> {
        let request = Request::parse(input)?;
        if !self
            .clients
            .0
            .presences(&self.session_id)
            .iter()
            .any(|presence| {
                matches!(
                    presence.channel,
                    ClientChannel::Web | ClientChannel::Desktop
                )
            })
        {
            return Err(NO_WINDOW.into());
        }
        Ok(match request {
            Request::Changes { path: None } => {
                "The Changes pane is open beside the conversation.".into()
            }
            Request::Changes { path: Some(path) } => format!(
                "The Changes pane is open beside the conversation, at the changes to {path} when this session changed it."
            ),
            Request::File {
                path,
                line,
                end_line,
            } => {
                let (cwd, home, output_root, session) = (
                    self.cwd.clone(),
                    self.home.clone(),
                    self.output_root.clone(),
                    self.session_id.clone(),
                );
                let shown = tokio::task::spawn_blocking(move || {
                    workspace_file(&cwd, &home, &output_root, &session, &path)
                })
                .await
                .map_err(|error| format!("The file could not be checked: {error}"))??;
                let at = match (line, end_line) {
                    (Some(line), Some(end)) if end > line => format!(", at lines {line} to {end}"),
                    (Some(line), _) => format!(", at line {line}"),
                    _ => String::new(),
                };
                format!("{shown} is open in the file view beside the conversation{at}.")
            }
            Request::Terminal { terminal: None } => {
                "The Terminal tab is open beside the conversation.".into()
            }
            Request::Terminal {
                terminal: Some(name),
            } => {
                let (_, title) = self.terminals.find(&self.session_id, &name)?;
                format!(
                    "The terminal \"{title}\" is shown in the Terminal tab beside the conversation."
                )
            }
            Request::Preview { url: None } => "The preview is open beside the conversation.".into(),
            Request::Preview { url: Some(url) } => {
                format!("{url} is shown in the preview beside the conversation.")
            }
            Request::Plain(pane) => format!("{pane} is open beside the conversation."),
        })
    }
}

/// `input` as the file view names it, relative to the working directory when
/// it is under it, when it is an existing file the view serves: one of the
/// working directory or of the Session's command output.
fn workspace_file(
    cwd: &Path,
    home: &Path,
    output_root: &Path,
    session: &str,
    input: &str,
) -> Result<String, String> {
    let named = if input == "~" {
        home.to_owned()
    } else if let Some(rest) = input.strip_prefix("~/") {
        home.join(rest)
    } else {
        cwd.join(input)
    };
    let path = std::fs::canonicalize(&named).map_err(|_| format!("No file is at {input}."))?;
    if path.is_dir() {
        return Err(format!(
            "{input} is a folder; the file view opens files, so name one of its files."
        ));
    }
    let root = std::fs::canonicalize(cwd).unwrap_or_else(|_| cwd.to_owned());
    if let Ok(relative) = path.strip_prefix(&root) {
        return Ok(relative.to_string_lossy().into_owned());
    }
    let output = std::fs::canonicalize(output_root.join(session))
        .is_ok_and(|directory| path.starts_with(directory));
    if output {
        return Ok(path.to_string_lossy().into_owned());
    }
    Err(format!(
        "{} is outside this session's folder, {}; the file view opens the files under it and the session's command output.",
        path.display(),
        cwd.display()
    ))
}

/// `input` as the address of a page on this computer, which the preview
/// shows; any other address is refused.
fn local_page(input: &str) -> Result<String, String> {
    let named = if input.contains("://") {
        input.to_owned()
    } else {
        format!("http://{input}")
    };
    let refused = || {
        format!("url must be a page on this computer, such as http://localhost:5173/, not {input}.")
    };
    let url = url::Url::parse(&named).map_err(|_| refused())?;
    let host = url.host_str().unwrap_or_default();
    if !matches!(url.scheme(), "http" | "https") || !LOCAL_HOSTS.contains(&host) {
        return Err(refused());
    }
    Ok(url.to_string())
}
