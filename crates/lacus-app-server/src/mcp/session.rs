//! Session visibility and versioned MCP contributions. No registry or prompt ownership.
use super::{
    McpConnection, McpError, McpServerEntry, McpService,
    server::{
        APP_MEDIA_TYPE, McpOutputTarget, McpServerError, McpServerState, McpTool, ToolScope,
        ViewFailure,
    },
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use lacus_agent_capabilities::{
    host::{HostError, HostFuture, SessionFilesHost, ToolExecutionContext, ToolHost},
    timeline_tree::TreeCommands,
    tool_registry::{
        ToolContribution, ToolHandler, ToolProvider, ToolProviderChanged, ToolRegistry,
        ToolSourceSet, allowlist_matches, tool_provider_changes,
    },
};
use lacus_agent_runtime::{
    AgentBuilder, CollaborationRole, Names, PublicService, SESSION_GROUP, SessionConfig,
    SessionIdentity, SessionLifecycle, SessionLoader, StateCell, TimelineQuery,
    TimelineQueryDirection, TimelineQueryOrderBy, TimelineQueryScope,
};
use lacus_agent_types::{
    EventKind, JsonSchema, SchemaType, ToolCall, ToolContent, ToolDefinition, ToolMetadata,
    ToolResult, ToolSource,
};
use rutis::host::{BoxFuture, CtxHost, DynPlugin, Effect, InstanceId, Key, TypeKey};
use rutis::{Ctx, Error};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet, HashSet},
    path::Path,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::watch;
use tokio_util::{sync::CancellationToken, task::TaskTracker};

/// Requires the Session part in the profile and adds the per-server
/// extension; McpPlugin, which the host places at the process, registers the
/// part.
pub fn install(builder: &mut AgentBuilder) {
    crate::register_names(builder.catalog_mut());
    builder
        .session_extension_part::<super::publication::ConnectionConfig>(
            super::publication::GROUP,
            "McpServer",
            |_, value| Ok(Box::new(super::publication::ConnectionPlugin::new(value))),
        )
        .require_part("McpSession")
        .require_part("TemporaryMcp");
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum McpSourceState {
    Disabled,
    Connecting,
    Ready {
        version: String,
    },
    Failed {
        message: String,
    },
    /// The transport is gone but the last tools stay published and callable.
    /// The reason is kept until a connection succeeds.
    Disconnected {
        message: String,
    },
    /// The server needs the user to sign in; clears by itself once the
    /// server's credential changes.
    AuthRequired {
        expired: bool,
    },
}
impl McpSourceState {
    /// `session.mcp` state name with its version and failure message. MCP owns
    /// this vocabulary; the protocol projection only copies it.
    pub fn into_wire(self) -> (&'static str, Option<String>, Option<String>) {
        match self {
            Self::Disabled => ("disabled", None, None),
            Self::Connecting => ("connecting", None, None),
            Self::Ready { version } => ("ready", Some(version), None),
            Self::Failed { message } => ("failed", None, Some(message)),
            Self::Disconnected { message } => ("disconnected", None, Some(message)),
            Self::AuthRequired { expired } => (
                "auth_required",
                None,
                Some(
                    if expired {
                        "authorization expired"
                    } else {
                        "authorization required"
                    }
                    .into(),
                ),
            ),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct McpSessionState {
    pub servers: BTreeMap<String, McpSourceState>,
    pub catalog_error: Option<String>,
    pub closed: bool,
}

/// The mount read's reply (MCP Apps §4.1). `text` and `blob` are exclusive;
/// `app` is the document's own `_meta.ui`, which the host applies.
#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct McpWidgetResult {
    pub server: String,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub input_schema: lacus_agent_types::JsonSchema,
    pub uri: String,
    pub mime_type: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub blob: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub app: Option<lacus_agent_types::JsonObject>,
}

/// A view's tool result (MCP Apps §4.2), `_meta` included. It is the reply to
/// the client that asked; the Timeline's `ToolResult` is never built from it.
#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct McpAppCallResult {
    pub content: ToolContent,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub structured_content: Option<lacus_agent_types::JsonObject>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub is_error: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub meta: Option<lacus_agent_types::JsonObject>,
}

/// Why `session.mcp.app` did not answer (MCP Apps §4.3). The messages are the
/// daemon's own: nothing a server answered reaches the reply, which can carry
/// an endpoint or a credential.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum McpAppError {
    #[error("the tool declares no widget document")]
    Absent,
    #[error("the widget document is not a text/html;profile=mcp-app resource")]
    Unsupported,
    #[error("the tool is not callable by an app")]
    NotCallable,
    #[error("the MCP server is not an entry of this Session")]
    UnknownServer,
    #[error("the MCP server has no usable connection")]
    Unavailable,
    #[error("the request did not reach the MCP connection")]
    Refused,
    #[error("the request reached the MCP connection and its outcome is unknown")]
    Unknown,
}
impl From<ViewFailure> for McpAppError {
    fn from(failure: ViewFailure) -> Self {
        match failure {
            // A refused credential is the one answer that ends the entry's
            // connection without running anything, on either side of the
            // hand-off.
            ViewFailure::Refused(McpServerError::AuthRequired { .. })
            | ViewFailure::Refused(McpServerError::InsufficientScope(_))
            | ViewFailure::Unanswered(McpServerError::AuthRequired { .. })
            | ViewFailure::Unanswered(McpServerError::InsufficientScope(_)) => Self::Unavailable,
            ViewFailure::Refused(_) => Self::Refused,
            ViewFailure::Unanswered(_) => Self::Unknown,
        }
    }
}

/// The document a host is handed, which it caches and sandboxes (MCP Apps
/// D11); a call's result has the connection's own size behavior.
const MAX_APP_DOCUMENT: usize = 4 * 1024 * 1024;

/// An entry's connection serves a request only while it can open or hold one.
/// Every other state is a refusal nothing was sent on (MCP Apps §5).
fn usable(state: McpServerState) -> bool {
    matches!(
        state,
        McpServerState::Disconnected | McpServerState::Connected
    )
}

/// Management view, without credentials, transport handles or registry access.
pub struct McpSession {
    connections: super::McpOwner,
    entries: Mutex<BTreeMap<String, Published>>,
    names: Mutex<BTreeMap<String, PublishedTool>>,
    state: StateCell<McpSessionState>,
    ctx: Ctx,
    /// The Session instance, which names its tool provider changes.
    session: InstanceId,
    refresh: watch::Sender<()>,
    initial_settled: watch::Sender<bool>,
    stopped: CancellationToken,
    allowed_tools: Option<Vec<String>>,
    defer_threshold: usize,
    deferred: Mutex<DeferredCatalog>,
    session_id: String,
    tool_host: Option<Key<ToolHost>>,
    tree: Option<Key<TreeCommands>>,
}

struct DeferredCatalog {
    inline_servers: BTreeSet<String>,
    deferred_active: bool,
    activated: Vec<String>,
    search_version: uuid::Uuid,
    activated_version: uuid::Uuid,
    activated_fingerprint: Vec<(String, uuid::Uuid)>,
}
impl DeferredCatalog {
    fn new() -> Self {
        Self {
            inline_servers: BTreeSet::new(),
            deferred_active: false,
            activated: Vec::new(),
            search_version: uuid::Uuid::new_v4(),
            activated_version: uuid::Uuid::new_v4(),
            activated_fingerprint: Vec::new(),
        }
    }
}

/// What the Session holds for one entry of its selection: the tools it
/// published to the model and the connection generation they came from. A
/// view's mount read and call use the same generation, so a replaced one
/// cannot serve a view a tool list the entry no longer declares.
struct Published {
    set: Arc<ToolSourceSet>,
    connection: Arc<McpConnection>,
}

/// A published tool name and what a mount read resolves it to. The Session
/// keeps the names of an entry it stopped publishing — disabled, connecting,
/// failed or awaiting sign-in — so a view mounted from an earlier `tool/call`
/// fact learns that its entry is unusable (`mcp_unavailable`) instead of that
/// the name is unknown (`mcp_app_absent`, MCP Apps §4.3).
#[derive(Clone)]
struct PublishedTool {
    server: String,
    name: String,
}
impl PublicService for McpSession {}
impl McpSession {
    fn output_target(&self) -> Option<McpOutputTarget> {
        let tool_host = self.tool_host.as_ref()?;
        let host = self.ctx.get_at(tool_host)?;
        let directory = host.0.output_directory()?;
        let files = self.ctx.get::<SessionFilesHost>()?;
        Some(McpOutputTarget {
            directory,
            files,
            session_id: self.session_id.clone(),
        })
    }
    pub fn state(&self) -> McpSessionState {
        self.state.get()
    }
    pub fn subscribe(&self) -> watch::Receiver<McpSessionState> {
        self.state.subscribe()
    }
    fn mark_initial_settled(&self) {
        self.initial_settled.send_if_modified(|settled| {
            if *settled {
                false
            } else {
                *settled = true;
                true
            }
        });
    }
    /// Requests rediscovery, including external file edits and failed connections.
    /// Completion is reflected in state and B's ToolSourcesView, not this return.
    pub fn refresh(&self) -> Result<(), McpError> {
        if self.stopped.is_cancelled() {
            return Err(McpError::Closed);
        }
        self.refresh.send_replace(());
        Ok(())
    }
    fn publish(
        &self,
        id: &str,
        published: Option<(Arc<ToolSourceSet>, Arc<McpConnection>)>,
        status: McpSourceState,
        cancel: &CancellationToken,
    ) {
        let mut entries = self.entries.lock().unwrap();
        let mut names = self.names.lock().unwrap();
        if cancel.is_cancelled() {
            return;
        }
        match published {
            Some((set, connection)) => {
                names.retain(|_, tool| tool.server != id);
                for tool in &set.tools {
                    if let Some(origin) = published_tool(&tool.definition) {
                        names.insert(tool.definition.name.clone(), origin);
                    }
                }
                entries.insert(id.to_owned(), Published { set, connection });
            }
            None => {
                entries.remove(id);
            }
        }
        self.state.update(|state| {
            state.servers.insert(id.to_owned(), status);
        });
        drop(names);
        drop(entries);
        self.tools_changed();
    }
    fn remove(&self, id: &str) {
        let mut entries = self.entries.lock().unwrap();
        entries.remove(id);
        self.state.update(|state| {
            state.servers.remove(id);
        });
        drop(entries);
        self.tools_changed();
    }
    fn tools_changed(&self) {
        if let Err(error) = self.ctx.emit(ToolProviderChanged {
            name: tool_provider_changes(self.session),
        }) {
            tracing::warn!(%error, "failed to publish tools.provider_changed");
        }
    }

    /// The widget a published tool declares (MCP Apps D4): its entry, the
    /// server's own tool name, the document that entry's connection serves,
    /// and the tool definition a host applies to the view.
    pub async fn widget(
        &self,
        published: &str,
    ) -> std::result::Result<McpWidgetResult, McpAppError> {
        if self.stopped.is_cancelled() {
            return Err(McpAppError::Unavailable);
        }
        let resolved = self
            .names
            .lock()
            .unwrap()
            .get(published)
            .cloned()
            .ok_or(McpAppError::Absent)?;
        let server = resolved.server;
        let name = resolved.name;
        let connection = {
            let entries = self.entries.lock().unwrap();
            entries
                .get(&server)
                .map(|entry| entry.connection.clone())
                .ok_or(McpAppError::Unavailable)?
        };
        if !usable(connection.state()) {
            return Err(McpAppError::Unavailable);
        }
        let discovered = connection.discovered().ok_or(McpAppError::Absent)?;
        let tool = discovered
            .iter()
            .find(|tool| tool.name == name)
            .ok_or(McpAppError::Absent)?;
        let uri = tool
            .ui
            .as_ref()
            .and_then(|ui| ui.resource_uri.clone())
            .ok_or(McpAppError::Absent)?;
        if !uri.starts_with("ui://") {
            return Err(McpAppError::Unsupported);
        }
        let document = connection
            .resource(uri.clone(), &self.stopped.child_token())
            .await
            .map_err(McpAppError::from)?;
        let mime_type = document.mime_type.ok_or(McpAppError::Unsupported)?;
        if mime_type != APP_MEDIA_TYPE {
            return Err(McpAppError::Unsupported);
        }
        let size = match (&document.text, &document.blob) {
            (Some(text), None) => text.len(),
            (None, Some(blob)) => base64::decoded_len_estimate(blob.len()),
            _ => return Err(McpAppError::Unsupported),
        };
        if size > MAX_APP_DOCUMENT {
            return Err(McpAppError::Unsupported);
        }
        Ok(McpWidgetResult {
            server,
            name,
            description: tool.description.clone(),
            input_schema: tool.input_schema.clone(),
            uri,
            mime_type,
            text: document.text,
            blob: document.blob,
            app: document
                .meta
                .and_then(|meta| meta.get("ui").and_then(|ui| ui.as_object()).cloned()),
        })
    }

    /// One tool call on one entry of this Session, on that entry's own
    /// connection (MCP Apps D5). It is the user's action on an enabled entry,
    /// not an agent decision: no branch admits it and it writes no fact.
    pub async fn call(
        &self,
        server: &str,
        tool: &str,
        arguments: lacus_agent_types::JsonObject,
    ) -> std::result::Result<McpAppCallResult, McpAppError> {
        if self.stopped.is_cancelled() {
            return Err(McpAppError::Unavailable);
        }
        if !self.state.get().servers.contains_key(server) {
            return Err(McpAppError::UnknownServer);
        }
        let connection = {
            let entries = self.entries.lock().unwrap();
            entries
                .get(server)
                .map(|entry| entry.connection.clone())
                .ok_or(McpAppError::Unavailable)?
        };
        if !usable(connection.state()) {
            return Err(McpAppError::Unavailable);
        }
        let discovered = connection.discovered().ok_or(McpAppError::Unavailable)?;
        let tool = discovered
            .iter()
            .find(|discovered| discovered.name == tool)
            .ok_or(McpAppError::Absent)?;
        if !tool.ui.as_ref().is_none_or(|ui| ui.allows(ToolScope::App)) {
            return Err(McpAppError::NotCallable);
        }
        let answer = connection
            .call_result(tool.name.clone(), arguments, &self.stopped.child_token())
            .await
            .map_err(McpAppError::from)?;
        Ok(McpAppCallResult {
            content: ToolContent::Blocks(answer.content),
            structured_content: answer.structured_content,
            is_error: answer.is_error,
            meta: answer.meta,
        })
    }
}
impl McpSession {
    fn tool_search(&self, call: ToolCall) -> ToolResult {
        #[derive(serde::Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Arguments {
            query: Option<String>,
            server: Option<String>,
            names: Option<Vec<String>>,
            limit: Option<i64>,
        }
        let arguments: Arguments =
            match serde_json::from_value(serde_json::Value::Object(call.input.clone())) {
                Ok(arguments) => arguments,
                Err(error) => {
                    return ToolResult::error(format!("invalid tool_search arguments: {error}"));
                }
            };
        let limit = arguments.limit.unwrap_or(6).clamp(1, 12) as usize;
        let query = arguments.query.as_deref().map(str::trim).unwrap_or("");
        let server_filter = arguments
            .server
            .as_deref()
            .map(str::trim)
            .filter(|server| !server.is_empty());
        let mut requested: Vec<String> = arguments
            .names
            .unwrap_or_default()
            .into_iter()
            .map(|name| name.trim().to_owned())
            .filter(|name| !name.is_empty())
            .collect();
        let mut search_query = query;
        let select = query
            .get(..7)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case("select:"));
        if select {
            requested.extend(
                query[7..]
                    .split(',')
                    .map(str::trim)
                    .filter(|name| !name.is_empty())
                    .map(str::to_owned),
            );
            search_query = "";
        }
        let entries: Vec<(String, Arc<ToolSourceSet>)> = self
            .entries
            .lock()
            .unwrap()
            .iter()
            .map(|(id, entry)| (id.clone(), entry.set.clone()))
            .collect();
        let inline_servers = self.deferred.lock().unwrap().inline_servers.clone();
        let mut eligible = Vec::new();
        for (server, set) in &entries {
            if inline_servers.contains(server) {
                continue;
            }
            for tool in &set.tools {
                if !allowed_tool(self.allowed_tools.as_deref(), &set.key, &tool.definition) {
                    continue;
                }
                let original = tool
                    .definition
                    .metadata
                    .as_ref()
                    .and_then(|metadata| metadata.mcp_original_tool_name.clone())
                    .unwrap_or_else(|| tool.definition.name.clone());
                eligible.push(DeferredTool {
                    server: server.clone(),
                    set_version: source_version(set),
                    contribution: tool.clone(),
                    original,
                    name: tool.definition.name.clone(),
                });
            }
        }
        let candidates: Vec<&DeferredTool> = eligible
            .iter()
            .filter(|tool| {
                server_filter.is_none_or(|server| tool.server.eq_ignore_ascii_case(server))
            })
            .collect();
        let mut matched: Vec<&DeferredTool> = Vec::new();
        let mut seen: HashSet<&str> = HashSet::new();
        for wanted in &requested {
            let normalized = normalize_tool_name(wanted);
            let wanted_has_alnum = normalized.chars().any(|c| c.is_ascii_alphanumeric());
            for tool in &candidates {
                if (tool.name == *wanted
                    || tool.original == *wanted
                    || tool.name.eq_ignore_ascii_case(wanted)
                    || tool.original.eq_ignore_ascii_case(wanted)
                    || (wanted_has_alnum
                        && (normalize_tool_name(&tool.name) == normalized
                            || normalize_tool_name(&tool.original) == normalized)))
                    && seen.insert(tool.name.as_str())
                {
                    matched.push(tool);
                }
            }
        }
        if !search_query.is_empty() {
            let query_lower = search_query.to_ascii_lowercase();
            let tokens: Vec<&str> = query_lower.split_whitespace().collect();
            let normalized_query = normalize_tool_name(search_query);
            let mut scored: Vec<(i32, &DeferredTool)> = Vec::new();
            for tool in &candidates {
                if seen.contains(tool.name.as_str()) {
                    continue;
                }
                let definition = &tool.contribution.definition;
                let name_lower = tool.name.to_ascii_lowercase();
                let orig_lower = tool.original.to_ascii_lowercase();
                let server_lower = tool.server.to_ascii_lowercase();
                let desc_lower = definition.description.to_ascii_lowercase();
                let prop_keys: Vec<(String, String)> = definition
                    .input_schema
                    .properties
                    .as_ref()
                    .map(|props| {
                        props
                            .keys()
                            .map(|k| (k.to_ascii_lowercase(), normalize_tool_name(k)))
                            .collect()
                    })
                    .unwrap_or_default();
                let normalized_name = normalize_tool_name(&tool.name);
                let normalized_orig = normalize_tool_name(&tool.original);
                let query_has_alnum = normalized_query.chars().any(|c| c.is_ascii_alphanumeric());
                let mut score = 0i32;
                if orig_lower == query_lower
                    || name_lower == query_lower
                    || (query_has_alnum
                        && (normalized_orig == normalized_query
                            || normalized_name == normalized_query))
                {
                    score += 10_000;
                }
                let mut matched_tokens = 0usize;
                for token in &tokens {
                    let normalized_token = normalize_tool_name(token);
                    let token_has_alnum =
                        normalized_token.chars().any(|c| c.is_ascii_alphanumeric());
                    let prop_hit = prop_keys.iter().any(|(raw, norm)| {
                        raw.contains(token)
                            || (token_has_alnum && norm.contains(&normalized_token))
                    });
                    let found = server_lower.contains(token)
                        || orig_lower.contains(token)
                        || name_lower.contains(token)
                        || desc_lower.contains(token)
                        || (token_has_alnum
                            && (normalized_orig.contains(&normalized_token)
                                || normalized_name.contains(&normalized_token)))
                        || prop_hit;
                    if !found {
                        continue;
                    }
                    matched_tokens += 1;
                    if orig_lower == *token
                        || name_lower == *token
                        || (token_has_alnum
                            && (normalized_orig == normalized_token
                                || normalized_name == normalized_token))
                    {
                        score += 1_000;
                    } else if orig_lower.contains(token)
                        || name_lower.contains(token)
                        || (token_has_alnum
                            && (normalized_orig.contains(&normalized_token)
                                || normalized_name.contains(&normalized_token)))
                    {
                        score += 200;
                    }
                    if server_lower == *token {
                        score += 500;
                    } else if server_lower.contains(token) {
                        score += 100;
                    }
                    if desc_lower.contains(token) {
                        score += 50;
                    }
                    if prop_hit {
                        score += 30;
                    }
                }
                if matched_tokens == 0 {
                    continue;
                }
                if matched_tokens == tokens.len() {
                    score += 100;
                }
                score += matched_tokens as i32 * 10;
                scored.push((score, tool));
            }
            scored.sort_by(|left, right| {
                right
                    .0
                    .cmp(&left.0)
                    .then_with(|| left.1.server.cmp(&right.1.server))
                    .then_with(|| left.1.original.cmp(&right.1.original))
                    .then_with(|| left.1.name.cmp(&right.1.name))
            });
            for (_, tool) in scored {
                if seen.insert(tool.name.as_str()) {
                    matched.push(tool);
                }
            }
        }
        matched.truncate(limit);
        if query.is_empty() && requested.is_empty() {
            let Some(server) = server_filter else {
                let mut output = String::from("Connected MCP servers (deferred tools):\n");
                let mut servers: BTreeMap<&str, usize> = BTreeMap::new();
                for tool in &eligible {
                    *servers.entry(tool.server.as_str()).or_insert(0) += 1;
                }
                if servers.is_empty() {
                    output.push_str("No deferred MCP tools are available.\n");
                } else {
                    for (server, count) in &servers {
                        output.push_str(&format!(
                            "- {server}: {count} deferred tool{}\n",
                            if *count == 1 { "" } else { "s" }
                        ));
                    }
                    let mut top: Vec<&DeferredTool> = eligible.iter().collect();
                    top.sort_by(|left, right| {
                        left.server
                            .cmp(&right.server)
                            .then_with(|| left.original.cmp(&right.original))
                            .then_with(|| left.name.cmp(&right.name))
                    });
                    output.push_str("\nTop deferred tools:\n");
                    for tool in top.into_iter().take(limit) {
                        output.push_str(&format!(
                            "- {} (server: {}, original: {})\n",
                            tool.name, tool.server, tool.original
                        ));
                    }
                    output.push_str(
                        "\nCall tool_search with names, a query, or select:name1,name2 to load tools for the next turn.",
                    );
                }
                return ToolResult::text(output.trim_end().to_owned());
            };
            if candidates.is_empty() {
                return ToolResult::text(format!(
                    "No deferred MCP tools found for server \"{server}\"."
                ));
            }
            let mut sorted = candidates;
            sorted.sort_by(|left, right| {
                left.original
                    .cmp(&right.original)
                    .then_with(|| left.name.cmp(&right.name))
            });
            for tool in sorted {
                if seen.insert(tool.name.as_str()) {
                    matched.push(tool);
                }
            }
            matched.truncate(limit);
        }
        if matched.is_empty() {
            let mut inline_hits = Vec::new();
            let query_lower = search_query.to_ascii_lowercase();
            let tokens: Vec<&str> = query_lower.split_whitespace().collect();
            for (server, set) in &entries {
                if !inline_servers.contains(server) {
                    continue;
                }
                if server_filter.is_some_and(|filter| !server.eq_ignore_ascii_case(filter)) {
                    continue;
                }
                for tool in &set.tools {
                    if !allowed_tool(self.allowed_tools.as_deref(), &set.key, &tool.definition) {
                        continue;
                    }
                    let original = tool
                        .definition
                        .metadata
                        .as_ref()
                        .and_then(|m| m.mcp_original_tool_name.as_deref())
                        .unwrap_or(&tool.definition.name);
                    let req_hit = requested.iter().any(|wanted| {
                        tool.definition.name.eq_ignore_ascii_case(wanted)
                            || original.eq_ignore_ascii_case(wanted)
                            || normalize_tool_name(&tool.definition.name)
                                == normalize_tool_name(wanted)
                    });
                    let q_hit = !tokens.is_empty()
                        && tokens.iter().any(|token| {
                            tool.definition
                                .name
                                .to_ascii_lowercase()
                                .contains(token)
                                || original.to_ascii_lowercase().contains(token)
                                || server.to_ascii_lowercase().contains(token)
                        });
                    if req_hit || q_hit {
                        inline_hits.push(tool.definition.name.clone());
                        if inline_hits.len() >= 5 {
                            break;
                        }
                    }
                }
            }
            let mut msg = format!(
                "No deferred MCP tools matched {}.",
                if query.is_empty() {
                    "the requested names"
                } else {
                    query
                }
            );
            if !inline_hits.is_empty() {
                msg.push_str(&format!(
                    "\nMatching tools are already loaded inline and directly callable: {}.",
                    inline_hits.join(", ")
                ));
            } else if !eligible.is_empty() {
                let mut servers: BTreeMap<&str, usize> = BTreeMap::new();
                for tool in &eligible {
                    *servers.entry(tool.server.as_str()).or_insert(0) += 1;
                }
                let server_list: Vec<String> = servers
                    .iter()
                    .map(|(server, count)| format!("{server} ({count})"))
                    .collect();
                let mut sample: Vec<&str> = eligible.iter().map(|t| t.name.as_str()).collect();
                sample.sort_unstable();
                sample.truncate(5);
                msg.push_str(&format!(
                    "\nConnected deferred servers: {}. Sample tools: {}. Call tool_search with no query to list all.",
                    server_list.join(", "),
                    sample.join(", ")
                ));
            }
            return ToolResult::text(msg);
        }
        let mut added = false;
        {
            let mut deferred = self.deferred.lock().unwrap();
            for tool in &matched {
                if !deferred.activated.iter().any(|name| name == &tool.name) {
                    deferred.activated.push(tool.name.clone());
                    added = true;
                }
            }
            if added {
                deferred.activated_version = uuid::Uuid::new_v4();
                deferred.activated_fingerprint = deferred
                    .activated
                    .iter()
                    .filter_map(|name| {
                        eligible
                            .iter()
                            .find(|tool| tool.name == *name)
                            .map(|tool| (name.clone(), tool.set_version))
                    })
                    .collect();
            }
        }
        let mut output = String::new();
        for tool in &matched {
            let definition = &tool.contribution.definition;
            let description = truncated_description(&definition.description);
            let required = definition
                .input_schema
                .required
                .as_deref()
                .unwrap_or(&[])
                .join(", ");
            let params = format_tool_params(&definition.input_schema);
            output.push_str(&format!(
                "- {} (server: {}, original: {})\n  description: {}\n  required: {}\n",
                tool.name,
                tool.server,
                tool.original,
                if description.is_empty() {
                    "(none)"
                } else {
                    &description
                },
                if required.is_empty() {
                    "(none)"
                } else {
                    &required
                }
            ));
            if !params.is_empty() {
                output.push_str(&format!("  params: {params}\n"));
            }
        }
        output.push_str(
            "\nThese tools are loaded into this session and are immediately callable on the next turn.",
        );
        if added {
            self.tools_changed();
        }
        ToolResult::text(output)
    }
}

struct Sources(Arc<McpSession>);
impl ToolProvider for Sources {
    fn sets(&self) -> Vec<Arc<ToolSourceSet>> {
        let entries: Vec<(String, Arc<ToolSourceSet>)> = self
            .0
            .entries
            .lock()
            .unwrap()
            .iter()
            .map(|(id, entry)| (id.clone(), entry.set.clone()))
            .collect();
        if self.0.defer_threshold == 0 {
            return entries.into_iter().map(|(_, set)| set).collect();
        }
        let mut deferred = self.0.deferred.lock().unwrap();
        let settled = self.settled();
        if !deferred.deferred_active {
            let total_eligible: usize = entries
                .iter()
                .map(|(_, set)| eligible_tool_count(self.0.allowed_tools.as_deref(), set))
                .sum();
            if total_eligible <= self.0.defer_threshold {
                // Only lock servers into `inline_servers` once initial warmup has
                // settled, preventing async connection-race prefix churn across restarts.
                if settled {
                    for (id, set) in &entries {
                        if !set.tools.is_empty() {
                            deferred.inline_servers.insert(id.clone());
                        }
                    }
                }
                return entries.into_iter().map(|(_, set)| set).collect();
            }
            deferred.deferred_active = true;
        }
        let mut sets = Vec::new();
        for (id, set) in &entries {
            if deferred.inline_servers.contains(id) {
                sets.push(set.clone());
            }
        }
        sets.push(Arc::new(ToolSourceSet {
            key: "mcp:search".into(),
            version: deferred.search_version.to_string(),
            tools: vec![tool_search_contribution(self.0.clone())],
        }));
        let activated = resolve_activated(
            &entries,
            &deferred.inline_servers,
            &deferred.activated,
            self.0.allowed_tools.as_deref(),
        );
        let fingerprint: Vec<(String, uuid::Uuid)> = activated
            .iter()
            .map(|(tool, version)| (tool.definition.name.clone(), *version))
            .collect();
        if fingerprint != deferred.activated_fingerprint {
            deferred.activated_fingerprint = fingerprint;
            deferred.activated_version = uuid::Uuid::new_v4();
        }
        if !activated.is_empty() {
            sets.push(Arc::new(ToolSourceSet {
                key: "mcp:~activated".into(),
                version: deferred.activated_version.to_string(),
                tools: activated.into_iter().map(|(tool, _)| tool).collect(),
            }));
        }
        sets
    }
    fn settled(&self) -> bool {
        *self.0.initial_settled.borrow() || self.0.stopped.is_cancelled()
    }
    fn wait_settled(&self, cancel: CancellationToken) -> HostFuture<'_, ()> {
        Box::pin(async move {
            let timeout = mcp_warmup_timeout();
            if timeout.is_zero() || self.settled() {
                return Ok(());
            }
            let mut settled = self.0.initial_settled.subscribe();
            let wait = async {
                loop {
                    if *settled.borrow_and_update() {
                        break;
                    }
                    if settled.changed().await.is_err() {
                        break;
                    }
                }
            };
            let _ = tokio::time::timeout(timeout, async {
                tokio::select! {
                    biased;
                    _ = cancel.cancelled() => {}
                    _ = self.0.stopped.cancelled() => {}
                    _ = wait => {}
                }
            })
            .await;
            Ok(())
        })
    }
}

fn format_tool_params(schema: &JsonSchema) -> String {
    const MAX_PARAMS: usize = 12;
    let Some(properties) = schema.properties.as_ref() else {
        return String::new();
    };
    if properties.is_empty() {
        return String::new();
    }
    let required: HashSet<&str> = schema
        .required
        .as_deref()
        .unwrap_or(&[])
        .iter()
        .map(String::as_str)
        .collect();
    let mut ordered: Vec<(&String, &JsonSchema, bool)> = properties
        .iter()
        .map(|(name, prop)| (name, prop, required.contains(name.as_str())))
        .collect();
    ordered.sort_by(|left, right| right.2.cmp(&left.2).then_with(|| left.0.cmp(right.0)));
    let total = ordered.len();
    let mut parts: Vec<String> = ordered
        .into_iter()
        .take(MAX_PARAMS)
        .map(|(name, prop, is_req)| {
            format!(
                "{name}{}: {}",
                if is_req { "*" } else { "?" },
                compact_schema_type(prop)
            )
        })
        .collect();
    if total > MAX_PARAMS {
        parts.push(format!("(+{} more)", total - MAX_PARAMS));
    }
    parts.join(", ")
}

fn compact_schema_type(schema: &JsonSchema) -> String {
    let base = match schema.schema_type {
        Some(SchemaType::String) => "string".to_owned(),
        Some(SchemaType::Integer) => "integer".to_owned(),
        Some(SchemaType::Number) => "number".to_owned(),
        Some(SchemaType::Boolean) => "boolean".to_owned(),
        Some(SchemaType::Object) => "object".to_owned(),
        Some(SchemaType::Null) => "null".to_owned(),
        Some(SchemaType::Array) => {
            if let Some(items) = schema.items.as_deref() {
                format!("{}[]", compact_schema_type(items))
            } else {
                "array".to_owned()
            }
        }
        None => "any".to_owned(),
    };
    let Some(enums) = schema.enum_values.as_ref().filter(|vals| !vals.is_empty()) else {
        return base;
    };
    let shown: Vec<String> = enums
        .iter()
        .take(5)
        .map(|val| match val {
            serde_json::Value::String(s) => s.chars().take(20).collect(),
            other => other.to_string().chars().take(20).collect(),
        })
        .collect();
    let suffix = if enums.len() > 5 { "|…" } else { "" };
    format!("{base}({}{suffix})", shown.join("|"))
}

fn allowed_tool(
    allowed_tools: Option<&[String]>,
    set_key: &str,
    definition: &ToolDefinition,
) -> bool {
    allowed_tools.is_none_or(|patterns| {
        patterns
            .iter()
            .any(|pattern| allowlist_matches(pattern, set_key, definition))
    })
}

fn eligible_tool_count(allowed_tools: Option<&[String]>, set: &ToolSourceSet) -> usize {
    set.tools
        .iter()
        .filter(|tool| allowed_tool(allowed_tools, &set.key, &tool.definition))
        .count()
}

fn source_version(set: &ToolSourceSet) -> uuid::Uuid {
    uuid::Uuid::parse_str(&set.version).unwrap_or_else(|_| uuid::Uuid::nil())
}

fn resolve_activated(
    entries: &[(String, Arc<ToolSourceSet>)],
    inline_servers: &BTreeSet<String>,
    activated: &[String],
    allowed_tools: Option<&[String]>,
) -> Vec<(Arc<ToolContribution>, uuid::Uuid)> {
    activated
        .iter()
        .filter_map(|name| {
            entries.iter().find_map(|(id, set)| {
                if inline_servers.contains(id) {
                    return None;
                }
                set.tools
                    .iter()
                    .find(|tool| tool.definition.name == *name)
                    .filter(|tool| allowed_tool(allowed_tools, &set.key, &tool.definition))
                    .map(|tool| (tool.clone(), source_version(set)))
            })
        })
        .collect()
}

fn mcp_defer_threshold() -> usize {
    const DEFAULT: usize = 6;
    std::env::var("LACUS_MCP_DEFER_THRESHOLD")
        .ok()
        .and_then(|value| value.trim().parse::<usize>().ok())
        .unwrap_or(DEFAULT)
}

/// Restores deferred MCP tools activated before an idle unload or restart
/// across all session branches from each branch's latest adopted configuration,
/// so both main and forked branches keep the same tool list and KV-cache prefix.
async fn hydrate_activated(owner: &McpSession) {
    let Some(tree) = owner.tree.as_ref().and_then(|key| owner.ctx.get_at(key)) else {
        return;
    };
    let mut branches: Vec<String> = tree.list().into_iter().map(|info| info.id).collect();
    if branches.is_empty() {
        branches.push("main".into());
    }
    let mut configured_events = Vec::new();
    for branch_id in branches {
        let query = TimelineQuery {
            omit_request_bodies: true,
            scope: TimelineQueryScope::Branch,
            from_event: None,
            from_sequence: None,
            order_by: TimelineQueryOrderBy::Sequence,
            direction: TimelineQueryDirection::Descending,
            include_publishing: true,
            kinds: vec!["context/configured".into()],
            flags: Vec::new(),
            event_id: None,
            predicate: None,
            limit: std::num::NonZeroU64::MIN,
            offset: 0,
        };
        if let Ok(reply) = tree.query(branch_id, query).await
            && let Some(event) = reply.events.into_iter().next()
        {
            configured_events.push(event);
        }
    }
    if configured_events.is_empty() {
        return;
    }
    let mut deferred = owner.deferred.lock().unwrap_or_else(|e| e.into_inner());
    for event in &configured_events {
        let EventKind::ContextConfigured(data) = &event.kind else {
            continue;
        };
        let Some(tools) = &data.settings.tools else {
            continue;
        };
        let tool_sources = &data.settings.tool_sources;
        let mut has_search = false;
        let mut inline_ids = BTreeSet::new();
        for source in tool_sources {
            if source.key == "mcp:search" {
                has_search = true;
            } else if let Some(server) = source.key.strip_prefix("mcp:") {
                if !server.is_empty() && server != "~activated" {
                    inline_ids.insert(server.to_owned());
                }
            }
        }
        deferred.inline_servers.extend(inline_ids);
        if has_search {
            deferred.deferred_active = true;
        }
        if !tool_sources.is_empty() && !has_search {
            // This branch's adopted configuration had no deferred search source,
            // so every MCP tool was inline; hydrating `activated` would duplicate them.
            continue;
        }
        for tool in tools {
            // Only MCP contributions (dynamic tools carrying MCP metadata) belong
            // in the deferred activation set; built-ins such as read/write/exec
            // must never pollute it.
            let Some(server) = tool
                .metadata
                .as_ref()
                .and_then(|metadata| metadata.mcp_server_id.as_deref())
            else {
                continue;
            };
            if tool.source != ToolSource::Dynamic || deferred.inline_servers.contains(server) {
                continue;
            }
            if !deferred.activated.iter().any(|name| name == &tool.name) {
                deferred.activated.push(tool.name.clone());
            }
        }
    }
    deferred.activated_fingerprint.clear();
}

fn tool_search_contribution(owner: Arc<McpSession>) -> Arc<ToolContribution> {
    let definition = ToolDefinition {
        name: "tool_search".into(),
        description: "Search and load tools from connected MCP servers. Pass query keywords, a server name, a tool name, or \"select:name1,name2\" to load specific tools; pass server to restrict to one server or names for exact tool names. Loaded tools are appended to the available tools and are callable on the next turn. With no query, lists connected MCP servers and their top deferred tools.".into(),
        input_schema: serde_json::from_value(serde_json::json!({
            "type": "object",
            "properties": {
                "query": {
                    "type": "string",
                    "description": "Keywords, server name, tool name, or \"select:name1,name2\" to load specific tools; empty or omitted lists connected MCP servers and top deferred tools."
                },
                "server": {
                    "type": "string",
                    "description": "Restrict the search to a specific MCP server ID."
                },
                "names": {
                    "type": "array",
                    "items": {"type": "string"},
                    "description": "Exact tool names (normalized or original) to activate immediately."
                },
                "limit": {
                    "type": "integer",
                    "minimum": 1,
                    "maximum": 12,
                    "default": 6,
                    "description": "Maximum number of tools to activate or return (default 6, clamped to 1..12)."
                }
            },
            "additionalProperties": false
        }))
        .expect("valid tool_search schema"),
        source: ToolSource::Dynamic,
        risk: Some("read_workspace".into()),
        metadata: None,
        file_changes: None,
    };
    Arc::new(ToolContribution {
        definition,
        handler: Arc::new(ToolSearchHandler { owner }),
    })
}

struct ToolSearchHandler {
    owner: Arc<McpSession>,
}
impl ToolHandler for ToolSearchHandler {
    fn execute(
        &self,
        call: ToolCall,
        _: ToolExecutionContext,
        _: CancellationToken,
    ) -> HostFuture<'_, ToolResult> {
        Box::pin(async move { Ok(self.owner.tool_search(call)) })
    }
}

struct DeferredTool {
    server: String,
    set_version: uuid::Uuid,
    contribution: Arc<ToolContribution>,
    original: String,
    name: String,
}

fn normalize_tool_name(name: &str) -> String {
    name.chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() {
                character.to_ascii_lowercase()
            } else {
                '_'
            }
        })
        .collect()
}

fn truncated_description(description: &str) -> String {
    let mut chars: Vec<char> = description.chars().collect();
    if chars.len() > 160 {
        chars.truncate(159);
        chars.push('…');
    }
    chars.into_iter().collect()
}

fn member_allows_mcp(tools: Option<&[String]>) -> bool {
    tools.is_some_and(|tools| {
        tools.iter().any(|tool| {
            let tool = tool.trim();
            tool == "*"
                || tool.starts_with("mcp*")
                || tool == "mcp"
                || tool.starts_with("mcp:")
                || tool.starts_with("mcp_")
        })
    })
}

fn mcp_warmup_timeout() -> Duration {
    const DEFAULT: Duration = Duration::from_millis(3_000);
    const MAX: Duration = Duration::from_millis(15_000);
    std::env::var("LACUS_MCP_WARMUP_MS")
        .ok()
        .and_then(|value| value.trim().parse::<u64>().ok())
        .map_or(DEFAULT, |ms| Duration::from_millis(ms).min(MAX))
}

pub struct McpSessionPlugin {
    session: InstanceId,
    mcp: Key<McpSession>,
    directory: Key<McpService>,
    config: Key<SessionConfig>,
    identity: Key<SessionIdentity>,
    loader: Key<SessionLoader>,
    lifecycle: Key<SessionLifecycle>,
    tools: Key<ToolRegistry>,
    tool_host: Option<Key<ToolHost>>,
    tree: Option<Key<TreeCommands>>,
}
impl McpSessionPlugin {
    pub fn new(names: &Names<'_>) -> Result<Self, Error> {
        let tool_host = names
            .registered::<ToolHost>()
            .then(|| names.key::<ToolHost>())
            .transpose()?;
        let tree = names
            .registered::<TreeCommands>()
            .then(|| names.key::<TreeCommands>())
            .transpose()?;
        Ok(Self {
            session: names.instance(SESSION_GROUP)?,
            mcp: names.key()?,
            directory: names.key()?,
            config: names.key()?,
            identity: names.key()?,
            loader: names.key()?,
            lifecycle: names.key()?,
            tools: names.key()?,
            tool_host,
            tree,
        })
    }
}
impl DynPlugin for McpSessionPlugin {
    fn name(&self) -> &str {
        "McpSession"
    }
    fn injects(&self) -> Vec<TypeKey> {
        vec![
            self.directory.erase(),
            self.config.erase(),
            self.identity.erase(),
            self.loader.erase(),
            self.lifecycle.erase(),
            self.tools.erase(),
        ]
    }
    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        Box::pin(async move {
            let config = ctx.require_at(&self.config)?;
            let session_id = ctx.require_at(&self.identity)?.session_id.clone();
            if config.collaboration_role == CollaborationRole::Member
                && !member_allows_mcp(config.tools.as_deref())
            {
                let loader = ctx.require_at(&self.loader)?;
                let session = ctx.require_at(&self.lifecycle)?;
                let owner = Arc::new(McpSession {
                    connections: super::McpOwner::in_session(
                        ctx.clone(),
                        loader,
                        self.session,
                        (*session).clone(),
                    ),
                    entries: Mutex::default(),
                    names: Mutex::default(),
                    state: StateCell::new(McpSessionState::default()),
                    ctx: ctx.clone(),
                    session: self.session,
                    refresh: watch::Sender::new(()),
                    initial_settled: watch::Sender::new(true),
                    stopped: ctx.cancellation_token(),
                    allowed_tools: config.tools.clone(),
                    defer_threshold: mcp_defer_threshold(),
                    deferred: Mutex::new(DeferredCatalog::new()),
                    session_id,
                    tool_host: self.tool_host.clone(),
                    tree: self.tree.clone(),
                });
                let cleanup = owner.clone();
                ctx.effect(move || async move {
                    cleanup.state.set(McpSessionState {
                        closed: true,
                        ..Default::default()
                    });
                    Ok(())
                })?;
                ctx.provide_at(self.mcp.clone(), owner)?;
                return Ok(Effect::Done);
            }
            let directory = ctx.require_at(&self.directory)?;
            let loader = ctx.require_at(&self.loader)?;
            let session = ctx.require_at(&self.lifecycle)?;
            let tools = ctx.require_at(&self.tools)?;
            let project = directory.settings.project_root(Path::new(&config.cwd));
            let settings = super::config::settings_changes(ctx)?;
            let applied = directory.publication.applied();
            let stopped = ctx.cancellation_token();
            let owner = Arc::new(McpSession {
                connections: super::McpOwner::in_session(
                    ctx.clone(),
                    loader,
                    self.session,
                    (*session).clone(),
                ),
                entries: Mutex::default(),
                names: Mutex::default(),
                state: StateCell::new(McpSessionState::default()),
                ctx: ctx.clone(),
                session: self.session,
                refresh: watch::Sender::new(()),
                initial_settled: watch::Sender::new(false),
                stopped: stopped.clone(),
                allowed_tools: config.tools.clone(),
                defer_threshold: mcp_defer_threshold(),
                deferred: Mutex::new(DeferredCatalog::new()),
                session_id,
                tool_host: self.tool_host.clone(),
                tree: self.tree.clone(),
            });
            let refresh = owner.refresh.subscribe();
            let tasks = TaskTracker::new();
            let cleanup = owner.clone();
            let drain = tasks.clone();
            let publication = directory.publication.clone();
            ctx.effect(move || async move {
                cleanup.mark_initial_settled();
                drain.close();
                drain.wait().await;
                cleanup.entries.lock().unwrap().clear();
                cleanup.names.lock().unwrap().clear();
                cleanup.state.set(McpSessionState {
                    closed: true,
                    ..Default::default()
                });
                publication.refresh();
                Ok(())
            })?;
            ctx.provide_at(self.mcp.clone(), owner.clone())?;
            tools.register_source(ctx, "mcp", Arc::new(Sources(owner.clone())))?;
            let workers = tasks.clone();
            tasks.spawn(async move {
                tokio::select! {
                    _ = owner.stopped.cancelled() => return,
                    published = session.activated() => if !published { return },
                }
                hydrate_activated(&owner).await;
                let changes = Changes {
                    settings,
                    applied,
                    refresh,
                };
                reconcile(directory, owner, project, &session, changes, workers).await
            });
            Ok(Effect::Done)
        })
    }
}

/// What makes a Session re-read its selection: a settings write, a change
/// the publisher applied (including external file edits), or a refresh.
struct Changes {
    settings: watch::Receiver<()>,
    applied: watch::Receiver<BTreeMap<super::McpSource, super::McpApplication>>,
    refresh: watch::Receiver<()>,
}

async fn reconcile(
    directory: Arc<McpService>,
    owner: Arc<McpSession>,
    project: Option<usize>,
    session: &SessionLifecycle,
    mut changes: Changes,
    tasks: TaskTracker,
) {
    let mut active: BTreeMap<String, (McpServerEntry, CancellationToken)> = BTreeMap::new();
    let mut force = false;
    let mut initial_checked = false;
    let pending_initial: Arc<Mutex<HashSet<String>>> = Arc::default();
    let closing = session.closing();
    tokio::pin!(closing);
    loop {
        if owner.stopped.is_cancelled() {
            break;
        }
        let catalog = tokio::select! {
            biased;
            _ = &mut closing => break,
            catalog = directory.catalog(project, &owner.stopped) => catalog,
        };
        match catalog {
            Ok(catalog) => {
                owner.state.update(|state| state.catalog_error = None);
                let entries = catalog.servers;
                if !initial_checked {
                    initial_checked = true;
                    for (id, entry) in &entries {
                        if entry.enabled() {
                            pending_initial.lock().unwrap().insert(id.clone());
                        }
                    }
                    let none_pending = pending_initial.lock().unwrap().is_empty();
                    if none_pending {
                        owner.mark_initial_settled();
                    }
                }
                active.retain(|id, (entry, cancel)| {
                    let keep = !force
                        && !cancel.is_cancelled()
                        && entries.get(id).is_some_and(|next| {
                            next.source == entry.source && next.configuration == entry.configuration
                        });
                    if !keep {
                        cancel.cancel();
                        if !entries.get(id).is_some_and(McpServerEntry::enabled) {
                            owner.remove(id);
                        }
                    }
                    keep
                });
                for (id, entry) in entries {
                    if active.contains_key(&id) {
                        continue;
                    }
                    let cancel = owner.stopped.child_token();
                    if entry.enabled() {
                        owner.state.update(|state| {
                            state.servers.insert(id.clone(), McpSourceState::Connecting);
                        });
                        let initial = {
                            let pending = pending_initial.lock().unwrap();
                            pending.contains(&id)
                        }
                        .then(|| InitialProbe {
                            owner: owner.clone(),
                            pending: pending_initial.clone(),
                            id: id.clone(),
                            finished: false,
                        });
                        tasks.spawn(discover(
                            directory.clone(),
                            owner.clone(),
                            project,
                            id.clone(),
                            cancel.clone(),
                            initial,
                        ));
                    } else {
                        owner.publish(&id, None, McpSourceState::Disabled, &cancel);
                    }
                    active.insert(id, (entry, cancel));
                }
            }
            Err(error) => {
                if !initial_checked {
                    initial_checked = true;
                    owner.mark_initial_settled();
                }
                owner
                    .state
                    .update(|state| state.catalog_error = Some(error.to_string()));
            }
        }
        force = tokio::select! {
            biased;
            _ = &mut closing => break,
            _ = owner.stopped.cancelled() => break,
            result = changes.refresh.changed() => { if result.is_err() { break; } true },
            result = changes.settings.changed() => { if result.is_err() { break; } false },
            result = changes.applied.changed() => { if result.is_err() { break; } false },
        };
    }
    for (_, (_, cancel)) in active {
        cancel.cancel();
    }
    if !initial_checked {
        owner.mark_initial_settled();
    }
}

struct InitialProbe {
    owner: Arc<McpSession>,
    pending: Arc<Mutex<HashSet<String>>>,
    id: String,
    finished: bool,
}
impl InitialProbe {
    fn finish(&mut self) {
        if self.finished {
            return;
        }
        self.finished = true;
        let last = {
            let mut pending = self.pending.lock().unwrap();
            pending.remove(&self.id);
            pending.is_empty()
        };
        if last {
            self.owner.mark_initial_settled();
        }
    }
}
impl Drop for InitialProbe {
    fn drop(&mut self) {
        self.finish();
    }
}

fn finish_initial(initial: &mut Option<InitialProbe>) {
    if let Some(probe) = initial.as_mut() {
        probe.finish();
    }
}

async fn discover(
    directory: Arc<McpService>,
    owner: Arc<McpSession>,
    project: Option<usize>,
    id: String,
    cancel: CancellationToken,
    mut initial: Option<InitialProbe>,
) {
    let mut lease = None;
    let result = async {
        let connection = directory.server(owner.connections.clone(), project, id.clone(), &cancel).await?;
        lease = Some(connection.clone());
        let mut changed = connection.tool_changes();
        let mut state = connection.subscribe();
        let mut credential = connection.credential_changes();
        let mut previous: Option<Vec<McpTool>> = None;
        let mut published: Option<Arc<ToolSourceSet>> = None;
        let mut generation = connection.generation();
        'discover: loop {
            if cancel.is_cancelled() {
                return Ok(());
            }
            if let Some(credential) = credential.as_mut() {
                credential.borrow_and_update();
            }
            // Mark the current state seen: a wake below then means something
            // changed while the attempt ran or after it.
            let _ = state.borrow_and_update();
            let refused = match connection.tools(&cancel).await {
                Err(McpServerError::AuthRequired { expired }) => Some(expired),
                // Refused for scope while discovering: sign in again (§5.7).
                Err(McpServerError::InsufficientScope(_)) => Some(false),
                result => {
                    let tools = match result {
                        Ok(tools) => tools,
                        Err(error) => {
                            if matches!(error, McpServerError::Closed) {
                                return Err(McpError::Unavailable);
                            }
                            if matches!(error, McpServerError::Cancelled) {
                                return Ok(());
                            }
                            let message = connection.failure().unwrap_or_else(|| error.to_string());
                            let set = published.clone().map(|set| (set, connection.clone()));
                            match connection.state() {
                                McpServerState::Failed => {
                                    // A start failure: keep the last tools,
                                    // and try again when the cooldown ends.
                                    owner.publish(
                                        &id,
                                        set,
                                        McpSourceState::Failed { message },
                                        &cancel,
                                    );
                                    finish_initial(&mut initial);
                                    wait_for_attempt(
                                        &cancel,
                                        &mut state,
                                        &mut changed,
                                        &mut credential,
                                        true,
                                    )
                                    .await?;
                                    continue 'discover;
                                }
                                McpServerState::Disconnected => {
                                    // The transport is gone. The last tools
                                    // stay callable; the next use reconnects.
                                    owner.publish(
                                        &id,
                                        set,
                                        McpSourceState::Disconnected { message },
                                        &cancel,
                                    );
                                    finish_initial(&mut initial);
                                    wait_for_attempt(
                                        &cancel,
                                        &mut state,
                                        &mut changed,
                                        &mut credential,
                                        false,
                                    )
                                    .await?;
                                    continue 'discover;
                                }
                                _ => return Err(error.into()),
                            }
                        }
                    };
                    if matches!(connection.state(), McpServerState::Closed) {
                        return Err(McpError::Unavailable);
                    }
                    // A new connection is a new discovery even when it declares
                    // the same tools: a client caches a view's document under
                    // this version (MCP Apps D3).
                    let current = connection.generation();
                    if previous.as_ref() != Some(&tools) || current != generation {
                        let version = uuid::Uuid::new_v4().to_string();
                        let output = owner.output_target();
                        let mut contributions: Vec<_> = tools
                            .iter()
                            .filter(|tool| model_visible(tool))
                            .map(|tool| {
                                contribution(
                                    &id,
                                    tool,
                                    connection.clone(),
                                    owner.stopped.clone(),
                                    output.clone(),
                                )
                            })
                            .collect();
                        contributions.sort_by(|left, right| {
                            left.definition.name.cmp(&right.definition.name)
                        });
                        let set = Arc::new(ToolSourceSet {
                            key: format!("mcp:{id}"),
                            version: version.clone(),
                            tools: contributions,
                        });
                        owner.publish(&id, Some((set.clone(), connection.clone())), McpSourceState::Ready { version }, &cancel);
                        finish_initial(&mut initial);
                        published = Some(set);
                        previous = Some(tools);
                        generation = current;
                    }
                    loop {
                        let current = *state.borrow_and_update();
                        match current {
                            McpServerState::Closed => return Err(McpError::Unavailable),
                            McpServerState::AuthRequired { expired } => break Some(expired),
                            McpServerState::Failed => {
                                let message = connection.failure().unwrap_or_else(|| "MCP connection failed".into());
                                owner.publish(
                                    &id,
                                    published.clone().map(|set| (set, connection.clone())),
                                    McpSourceState::Failed { message },
                                    &cancel,
                                );
                                finish_initial(&mut initial);
                                wait_for_attempt(
                                    &cancel,
                                    &mut state,
                                    &mut changed,
                                    &mut credential,
                                    true,
                                )
                                .await?;
                                continue 'discover;
                            }
                            McpServerState::Disconnected => {
                                let message = connection.failure().unwrap_or_else(|| "MCP connection closed".into());
                                owner.publish(
                                    &id,
                                    published.clone().map(|set| (set, connection.clone())),
                                    McpSourceState::Disconnected { message },
                                    &cancel,
                                );
                                finish_initial(&mut initial);
                                wait_for_attempt(
                                    &cancel,
                                    &mut state,
                                    &mut changed,
                                    &mut credential,
                                    false,
                                )
                                .await?;
                                continue 'discover;
                            }
                            _ => {}
                        }
                        tokio::select! {
                            biased;
                            _ = cancel.cancelled() => return Ok(()),
                            result = state.changed() => { if result.is_err() { return Err(McpError::Unavailable); } },
                            result = changed.changed() => { if result.is_err() { return Err(McpError::Unavailable); } continue 'discover; },
                            usable = credential_change(credential.as_mut()) => { if !usable? { continue 'discover; } },
                        }
                    }
                }
            };
            if let Some(expired) = refused {
                owner.publish(&id, None, McpSourceState::AuthRequired { expired }, &cancel);
                finish_initial(&mut initial);
                previous = None;
                published = None;
                tokio::select! {
                    biased;
                    _ = cancel.cancelled() => return Ok(()),
                    result = credential_change(credential.as_mut()) => { result?; }
                }
            }
        }
    }.await;
    let withdrawn = lease.take().is_some_and(|lease| lease.withdrawn());
    match result {
        Ok(()) => {}
        Err(error) if withdrawn || matches!(error, McpError::Disabled) => {
            owner.publish(&id, None, McpSourceState::Disabled, &cancel);
            finish_initial(&mut initial);
            cancel.cancel();
        }
        Err(error) => {
            owner.publish(
                &id,
                None,
                McpSourceState::Failed {
                    message: error.to_string(),
                },
                &cancel,
            );
            finish_initial(&mut initial);
        }
    }
}

/// Wait until another attempt can succeed: a start-failure cooldown ends, a
/// caller reconnects the server, or the credential changes. With
/// `after_cooldown`, only a state that is still a cooling failure waits; a
/// state that already left it retries at once.
async fn wait_for_attempt(
    cancel: &CancellationToken,
    state: &mut watch::Receiver<McpServerState>,
    changed: &mut watch::Receiver<u64>,
    credential: &mut Option<watch::Receiver<bool>>,
    after_cooldown: bool,
) -> std::result::Result<(), McpError> {
    if after_cooldown && !matches!(*state.borrow_and_update(), McpServerState::Failed) {
        return Ok(());
    }
    loop {
        tokio::select! {
            biased;
            _ = cancel.cancelled() => return Ok(()),
            result = state.changed() => {
                if result.is_err() {
                    return Err(McpError::Unavailable);
                }
                return Ok(());
            }
            result = changed.changed() => {
                if result.is_err() {
                    return Err(McpError::Unavailable);
                }
                return Ok(());
            }
            usable = credential_change(credential.as_mut()) => {
                if usable? {
                    return Ok(());
                }
            }
        }
    }
}

/// The next change of the server's OAuth credential, and whether it now
/// holds tokens; never resolves for a server without OAuth.
async fn credential_change(
    credential: Option<&mut watch::Receiver<bool>>,
) -> Result<bool, McpError> {
    let Some(credential) = credential else {
        return std::future::pending().await;
    };
    credential
        .changed()
        .await
        .map_err(|_| McpError::Unavailable)?;
    Ok(*credential.borrow_and_update())
}

/// What a mount read resolves a published contribution to: its entry and the
/// server's own tool name, as the producer recorded them.
fn published_tool(definition: &ToolDefinition) -> Option<PublishedTool> {
    let metadata = definition.metadata.as_ref()?;
    Some(PublishedTool {
        server: metadata.mcp_server_id.clone()?,
        name: metadata.mcp_original_tool_name.clone()?,
    })
}

/// A tool whose visibility excludes the model is published to no model: only
/// a view of its server may call it (MCP Apps D7).
fn model_visible(tool: &McpTool) -> bool {
    tool.ui
        .as_ref()
        .is_none_or(|ui| ui.allows(ToolScope::Model))
}

pub(super) fn contribution(
    id: &str,
    tool: &McpTool,
    connection: Arc<McpConnection>,
    stopped: CancellationToken,
    output: Option<McpOutputTarget>,
) -> Arc<ToolContribution> {
    let mut hash = Sha256::new();
    hash.update((id.len() as u64).to_be_bytes());
    hash.update(id.as_bytes());
    hash.update(tool.name.as_bytes());
    let label: String = format!("{id}_{}", tool.name)
        .chars()
        .map(|ch| if ch.is_ascii_alphanumeric() { ch } else { '_' })
        .take(15)
        .collect();
    let name = format!("mcp_{label}_{}", URL_SAFE_NO_PAD.encode(hash.finalize()));
    Arc::new(ToolContribution {
        definition: ToolDefinition {
            name,
            description: tool.description.clone().unwrap_or_default(),
            input_schema: tool.input_schema.clone(),
            source: ToolSource::Dynamic,
            risk: None,
            file_changes: None,
            metadata: Some(ToolMetadata {
                mcp_server_id: Some(id.into()),
                mcp_original_tool_name: Some(tool.name.clone()),
                ..Default::default()
            }),
        },
        handler: Arc::new(McpToolHandler {
            server: id.to_owned(),
            connection,
            original: tool.name.clone(),
            stopped,
            read_only_hint: tool.read_only_hint,
            output,
        }),
    })
}

struct McpToolHandler {
    server: String,
    connection: Arc<McpConnection>,
    original: String,
    stopped: CancellationToken,
    read_only_hint: bool,
    output: Option<McpOutputTarget>,
}
impl ToolHandler for McpToolHandler {
    fn is_read_only_hint(&self) -> bool {
        self.read_only_hint
    }
    fn execute(
        &self,
        call: ToolCall,
        _: ToolExecutionContext,
        cancel: CancellationToken,
    ) -> HostFuture<'_, ToolResult> {
        Box::pin(async move {
            if self.stopped.is_cancelled() {
                return Err(HostError::Cancelled("MCP Session closed".into()));
            }
            let cancel = cancel.child_token();
            let operation = self.connection.call_with_offload(
                self.original.clone(),
                call.input,
                &cancel,
                self.output.as_ref(),
            );
            tokio::pin!(operation);
            let result = tokio::select! {
                biased;
                _ = self.stopped.cancelled() => { cancel.cancel(); operation.await },
                result = &mut operation => result,
            };
            let server = &self.server;
            let refused = |text: String| {
                Ok(ToolResult {
                    content: ToolContent::Text(text),
                    is_error: Some(true),
                    ..ToolResult::default()
                })
            };
            match result {
                Err(McpServerError::AuthRequired { .. }) => refused(format!(
                    "The MCP server \"{server}\" requires the user to sign in. Ask the user to sign in to it with /mcp."
                )),
                Err(McpServerError::InsufficientScope(scopes)) => refused(format!(
                    "The MCP server \"{server}\" needs additional permissions for this tool{}. Ask the user to sign in to it again with /mcp.",
                    if scopes.is_empty() {
                        String::new()
                    } else {
                        format!(" ({scopes})")
                    }
                )),
                Err(error @ (McpServerError::Cancelled | McpServerError::Closed)) => {
                    Err(HostError::Cancelled(error.to_string()))
                }
                Err(other) => Err(HostError::failed(other.to_string())),
                Ok(result) => Ok(result),
            }
        })
    }
}
