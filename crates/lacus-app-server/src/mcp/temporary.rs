//! Disposable Session bindings; configured MCP sources and their publisher are unchanged.
use super::{
    McpConnection,
    config::{self, McpServerSettings},
    daemon_environment,
    server::{McpOutputTarget, McpServer, McpServerError, McpServerPlugin, McpServerState, McpTool},
    session::contribution,
};
use futures_util::future::{join_all, select_all, try_join_all};
use lacus_agent_capabilities::{
    host::{SessionFilesHost, ToolHost},
    methods::{self, Interruption, MethodDecl, RpcError, SessionMethods},
    tool_registry::{
        ToolProvider, ToolProviderChanged, ToolRegistry, ToolSourceSet, tool_provider_changes,
    },
};
use lacus_agent_runtime::{Names, SESSION_GROUP, SessionConfig, SessionIdentity, SessionLifecycle};
use rutis::Ctx;
use rutis::host::{
    BoxFuture, CtxHost, DynPlugin, Effect, ErrorKind, FiberView, InstanceId, Key, TypeKey,
};
use serde::Deserialize;
use serde_json::json;
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio::{
    sync::{Notify, watch},
    time::Instant,
};
use tokio_util::task::TaskTracker;

pub(super) const LEASE: Duration = Duration::from_secs(30);
const NAMESPACE: &str = "session.mcp_temporary";

/// A temporary binding is the client's own document, so every reference
/// expands with `Origin::User`: no field is guarded and no credential names
/// are needed.
fn temporary_expansion(configuration: &McpServerSettings) -> McpServerSettings {
    config::expand(
        configuration,
        config::Origin::User,
        &daemon_environment,
        &BTreeSet::new(),
    )
    .configuration
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Attach {
    #[serde(rename = "sessionId")]
    _session_id: String,
    binding_id: uuid::Uuid,
    servers: BTreeMap<String, McpServerSettings>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Address {
    #[serde(rename = "sessionId")]
    _session_id: String,
    binding_id: uuid::Uuid,
}
struct Binding {
    servers: BTreeMap<String, McpServerSettings>,
    view: FiberView,
    deadline: Mutex<Instant>,
    ready: watch::Receiver<Option<Result<(), RpcError>>>,
    waiters: AtomicUsize,
}
struct WaiterGuard(Arc<Binding>);
impl Drop for WaiterGuard {
    fn drop(&mut self) {
        self.0.waiters.fetch_sub(1, Ordering::AcqRel);
    }
}
type Bindings = Arc<Mutex<BTreeMap<uuid::Uuid, Arc<Binding>>>>;
fn failed() -> RpcError {
    RpcError::service(
        "mcp_binding_failed",
        "Temporary MCP server initialization or connection failed",
    )
}
/// The same refusal with the server's cause appended, so a refused tool list
/// names the tool and the schema path.
fn failed_because(error: &McpServerError) -> RpcError {
    RpcError::service(
        "mcp_binding_failed",
        format!("Temporary MCP server initialization or connection failed: {error}"),
    )
}
fn missing() -> RpcError {
    RpcError::service(
        "mcp_binding_missing",
        "Temporary MCP binding is absent; attach it again",
    )
}

pub(super) struct TemporaryMcp {
    session: InstanceId,
    identity: Key<SessionIdentity>,
    methods: Key<SessionMethods>,
    config: Key<SessionConfig>,
    tools: Key<ToolRegistry>,
    tool_host: Option<Key<ToolHost>>,
    lifecycle: Key<SessionLifecycle>,
}
impl TemporaryMcp {
    pub(super) fn new(names: &Names<'_>) -> rutis::Result<Self> {
        let tool_host = names
            .registered::<ToolHost>()
            .then(|| names.key::<ToolHost>())
            .transpose()?;
        Ok(Self {
            session: names.instance(SESSION_GROUP)?,
            identity: names.key()?,
            methods: names.key()?,
            config: names.key()?,
            tools: names.key()?,
            tool_host,
            lifecycle: names.key()?,
        })
    }
}
impl DynPlugin for TemporaryMcp {
    fn name(&self) -> &str {
        "TemporaryMcp"
    }
    fn injects(&self) -> Vec<TypeKey> {
        let mut keys = vec![
            self.identity.erase(),
            self.methods.erase(),
            self.lifecycle.erase(),
            self.config.erase(),
        ];
        if let Some(tool_host) = &self.tool_host {
            keys.push(tool_host.erase());
        }
        keys
    }
    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        Box::pin(async move {
            let identity = ctx.require_at(&self.identity)?;
            let methods = ctx.require_at(&self.methods)?;
            let lifecycle = ctx.require_at(&self.lifecycle)?;
            let config = ctx.require_at(&self.config)?;
            let bindings: Bindings = Arc::default();
            let changed = Arc::new(Notify::new());
            let mutation = Arc::new(tokio::sync::Mutex::new(()));
            let tasks = TaskTracker::new();
            let stop = ctx.cancellation_token();
            let (cleanup, draining) = (bindings.clone(), tasks.clone());
            ctx.effect(move || async move {
                draining.close();
                draining.wait().await;
                let pending = std::mem::take(&mut *cleanup.lock().unwrap());
                let mut failed = false;
                for binding in pending.into_values() {
                    failed |= binding.view.shutdown().await.is_err();
                }
                if failed {
                    Err(ErrorKind::PluginFailed("Temporary MCP cleanup failed".into()).into())
                } else {
                    Ok(())
                }
            })?;
            let (expires, wake, expiry_mutation) =
                (bindings.clone(), changed.clone(), mutation.clone());
            tasks.spawn(async move {
                let active = tokio::select! {
                    biased;
                    () = stop.cancelled() => return,
                    active = lifecycle.activated() => active,
                };
                if !active { return; }
                loop {
                    let notified = wake.notified();
                    let deadline = expires.lock().unwrap().values().map(|b| *b.deadline.lock().unwrap()).min();
                    tokio::select! {
                        () = stop.cancelled()=>break,
                        () = lifecycle.closing()=>break,
                        () = notified=>{},
                        () = async { match deadline { Some(at)=>tokio::time::sleep_until(at).await, None=>std::future::pending().await } }=>{},
                    }
                    let _mutation = expiry_mutation.lock().await;
                    let retired = {
                        let mut bindings = expires.lock().unwrap();
                        let ids: Vec<_> = bindings.iter().filter(|(_,b)| *b.deadline.lock().unwrap() <= Instant::now() || b.ready.borrow().as_ref().is_some_and(Result::is_err)).map(|(id,_)| *id).collect();
                        ids.into_iter().filter_map(|id| bindings.remove(&id)).collect::<Vec<_>>()
                    };
                    for binding in retired { if let Err(error) = binding.view.shutdown().await { tracing::warn!(%error, "temporary MCP cleanup failed"); } }
                }
            });
            let context = ctx.clone();
            let (session, session_id, tools, tool_host, lifecycle) = (
                self.session,
                identity.session_id.clone(),
                self.tools.clone(),
                self.tool_host.clone(),
                self.lifecycle.clone(),
            );
            methods.register(ctx, NAMESPACE, ["attach","renew","detach"].into_iter().map(|name| MethodDecl::new(&format!("{NAMESPACE}.{name}"), true, Interruption::Drain)).collect(), Arc::new(move |method, params, cancelled, _| {
                let (bindings, changed, mutation, ctx, cwd, session_id, tools, tool_host, lifecycle) = (bindings.clone(), changed.clone(), mutation.clone(), context.clone(), config.cwd.clone(), session_id.clone(), tools.clone(), tool_host.clone(), lifecycle.clone());
                Box::pin(async move {
                    if method.ends_with(".attach") {
                        let mut input: Attach = methods::params(params)?;
                        if input.servers.is_empty() { return Ok(json!({})); }
                        for (name, configuration) in &mut input.servers {
                            if name.trim().is_empty() { return Err(RpcError::invalid("Empty MCP server name")); }
                            if let McpServerSettings::Stdio { cwd: directory, .. } = configuration { *directory = Some(cwd.clone()); }
                            let expanded = temporary_expansion(configuration);
                            McpServerPlugin::new(name, expanded, Key::of()).map_err(|_| RpcError::invalid("Invalid temporary MCP configuration"))?;
                        }
                        let guard = mutation.lock().await;
                        let stale = {
                            let mut entries = bindings.lock().unwrap();
                            let expired = entries.get(&input.binding_id).is_some_and(|b| *b.deadline.lock().unwrap() <= Instant::now() || b.ready.borrow().as_ref().is_some_and(Result::is_err) || b.view.state().error.is_some());
                            if expired { entries.remove(&input.binding_id) } else { None }
                        };
                        if let Some(stale) = stale { stale.view.shutdown().await.map_err(|_| failed())?; }
                        let binding = {
                            let mut bindings = bindings.lock().unwrap();
                            if let Some(binding) = bindings.get(&input.binding_id) {
                                if binding.servers != input.servers { return Err(RpcError::service("mcp_binding_conflict", "Binding id already has different MCP configuration")); }
                                *binding.deadline.lock().unwrap() = Instant::now() + LEASE;
                                binding.clone()
                            } else {
                                let (ready, received) = watch::channel(None);
                                let output_target = tool_host
                                    .as_ref()
                                    .and_then(|key| ctx.get_at(key))
                                    .and_then(|host| host.0.output_directory())
                                    .zip(ctx.get::<SessionFilesHost>())
                                    .map(|(directory, files)| McpOutputTarget {
                                        directory,
                                        files,
                                        session_id: session_id.clone(),
                                    });
                                let plugin = BindingPlugin { id: input.binding_id, session, servers: input.servers.clone(), tools, lifecycle, output_target, ready, changed: changed.clone() };
                                let view = ctx.plugin(Box::new(plugin) as Box<dyn DynPlugin>);
                                let binding = Arc::new(Binding { servers: input.servers, view, ready: received, deadline: Mutex::new(Instant::now()+LEASE), waiters: AtomicUsize::new(0) });
                                bindings.insert(input.binding_id, binding.clone());
                                binding
                            }
                        };
                        binding.waiters.fetch_add(1, Ordering::AcqRel);
                        let waiter_guard = WaiterGuard(binding.clone());
                        changed.notify_one();
                        let loaded = (&binding.view).await.map_err(|_| failed());
                        drop(guard);
                        let mut ready = binding.ready.clone();
                        let load_failed = loaded.is_err();
                        let result = async {
                          loaded?;
                          loop {
                            if let Some(result) = ready.borrow().clone() { return result; }
                            tokio::select! {
                                () = cancelled.cancelled()=>return Err(RpcError::interrupted()),
                                result = ready.changed()=>if result.is_err() { return Err(failed()); },
                            }
                          }
                        }.await;
                        if result.is_err() {
                            let _guard = mutation.lock().await;
                            drop(waiter_guard);
                            let init_failed = load_failed || binding.ready.borrow().as_ref().is_some_and(Result::is_err);
                            let already_ready = binding.ready.borrow().as_ref().is_some_and(Result::is_ok);
                            let should_destroy = init_failed || (!already_ready && binding.waiters.load(Ordering::Acquire) == 0);
                            if should_destroy {
                                { let mut entries = bindings.lock().unwrap();
                                if entries.get(&input.binding_id).is_some_and(|current| Arc::ptr_eq(current,&binding)) { entries.remove(&input.binding_id); } }
                                let _ = binding.view.shutdown().await;
                            }
                        }
                        return result.map(|()| json!({}));
                    }
                    let address: Address = methods::params(params)?;
                    if method.ends_with(".renew") {
                        let bindings = bindings.lock().unwrap();
                        let binding = bindings.get(&address.binding_id).ok_or_else(missing)?;
                        if *binding.deadline.lock().unwrap() <= Instant::now() { return Err(missing()); }
                        *binding.deadline.lock().unwrap() = Instant::now()+LEASE;
                        changed.notify_one();
                        return Ok(json!({}));
                    }
                    let _guard = mutation.lock().await;
                    let binding = bindings.lock().unwrap().remove(&address.binding_id);
                    changed.notify_one();
                    if let Some(binding) = binding { binding.view.shutdown().await.map_err(|_| failed())?; }
                    Ok(json!({}))
                })
            }))?;
            Ok(Effect::Done)
        })
    }
}

struct Tools(Arc<Mutex<Vec<Arc<ToolSourceSet>>>>);
impl ToolProvider for Tools {
    fn sets(&self) -> Vec<Arc<ToolSourceSet>> {
        self.0.lock().unwrap().clone()
    }
}
struct BindingPlugin {
    id: uuid::Uuid,
    session: InstanceId,
    servers: BTreeMap<String, McpServerSettings>,
    tools: Key<ToolRegistry>,
    lifecycle: Key<SessionLifecycle>,
    output_target: Option<McpOutputTarget>,
    ready: watch::Sender<Option<Result<(), RpcError>>>,
    changed: Arc<Notify>,
}
impl DynPlugin for BindingPlugin {
    fn name(&self) -> &str {
        "TemporaryMcpBinding"
    }
    fn injects(&self) -> Vec<TypeKey> {
        vec![self.tools.erase(), self.lifecycle.erase()]
    }
    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        Box::pin(async move {
            let registry = ctx.require_at(&self.tools)?;
            let lifecycle = ctx.require_at(&self.lifecycle)?;
            let stop = ctx.cancellation_token();
            let tasks = TaskTracker::new();
            let (closing, draining) = (stop.clone(), tasks.clone());
            ctx.effect(move || async move {
                closing.cancel();
                draining.close();
                draining.wait().await;
                Ok(())
            })?;
            let prefix = format!("temporary_mcp_{}", self.id.simple());
            let sets = Arc::new(Mutex::new(Vec::new()));
            registry.register_source(ctx, &prefix, Arc::new(Tools(sets.clone())))?;
            let mut connections = Vec::new();
            for (name, configuration) in &self.servers {
                let id = format!("temporary:{}:{name}", self.id);
                let key = Key::<McpServer>::dynamic(id.clone()).instance(self.session);
                let expanded = temporary_expansion(configuration);
                let plugin = McpServerPlugin::new(&id, expanded, key.clone())
                    .map_err(|_| ErrorKind::PluginFailed("Invalid temporary MCP server".into()))?;
                let view = ctx.plugin(plugin);
                (&view).await.map_err(|_| {
                    ErrorKind::PluginFailed("Temporary MCP server failed to load".into())
                })?;
                let service = ctx.get_at(&key).ok_or_else(|| {
                    ErrorKind::PluginFailed("Temporary MCP server did not publish".into())
                })?;
                connections.push((id, Arc::new(McpConnection::temporary(service))));
            }
            let (ready, changed, ctx, session, output_target) = (
                self.ready.clone(),
                self.changed.clone(),
                ctx.clone(),
                self.session,
                self.output_target.clone(),
            );
            tasks.spawn(async move {
                let operation = async {
                    let active = tokio::select! {
                        biased;
                        () = stop.cancelled() => return Ok(()),
                        active = lifecycle.activated() => active,
                    };
                    if !active { return Err(failed()); }
                    let mut watches: Vec<_> = connections.iter().map(|(_,connection)| (connection.subscribe(), connection.tool_changes())).collect();
                    let mut previous: Option<Vec<Vec<McpTool>>> = None;
                    let mut initialized = false;
                    loop {
                        for (state, tools) in &mut watches { state.borrow_and_update(); tools.borrow_and_update(); }
                        let lists = if !initialized {
                            let initial = try_join_all(
                                connections.iter().map(|(_, connection)| connection.tools(&stop)),
                            )
                            .await
                            .map_err(|error| failed_because(&error))?;
                            initialized = true;
                            initial
                        } else {
                            // After initial ready, refresh servers independently and skip servers
                            // currently in Failed / AuthRequired / Closed state so a broken sibling
                            // never triggers a zero-delay reconnect spin or tears down healthy tools.
                            let refresh_mask: Vec<bool> = watches
                                .iter()
                                .map(|(state, _)| {
                                    !matches!(
                                        *state.borrow(),
                                        McpServerState::Failed
                                            | McpServerState::AuthRequired { .. }
                                            | McpServerState::Closed
                                    )
                                })
                                .collect();
                            let results = join_all(connections.iter().enumerate().map(
                                |(idx, (_, connection))| {
                                    let should_refresh = refresh_mask[idx];
                                    let stop = &stop;
                                    async move {
                                        if should_refresh {
                                            Some(connection.tools(stop).await)
                                        } else {
                                            None
                                        }
                                    }
                                },
                            ))
                            .await;
                            // Consume any state/tool watch updates emitted by our own refresh calls
                            // so `select_all` waits for genuinely new external changes.
                            for (state, tools) in &mut watches {
                                state.borrow_and_update();
                                tools.borrow_and_update();
                            }
                            let mut merged = previous
                                .clone()
                                .unwrap_or_else(|| vec![Vec::new(); connections.len()]);
                            for (idx, maybe_result) in results.into_iter().enumerate() {
                                let Some(result) = maybe_result else {
                                    continue;
                                };
                                match result {
                                    Ok(tools) => merged[idx] = tools,
                                    Err(error) => {
                                        if stop.is_cancelled() {
                                            return Ok(());
                                        }
                                        let id = &connections[idx].0;
                                        tracing::warn!(%error, server = %id, "temporary MCP server refresh failed; retaining previous tools");
                                    }
                                }
                            }
                            merged
                        };
                        if previous.as_ref() != Some(&lists) {
                        let next = connections.iter().zip(&lists).map(|((id,connection),tools)| {
                            let mut contributions: Vec<_> = tools.iter().map(|tool| contribution(id,tool,connection.clone(),stop.clone(),output_target.clone())).collect();
                            contributions.sort_by(|left, right| left.definition.name.cmp(&right.definition.name));
                            Arc::new(ToolSourceSet {
                                key: format!("{prefix}:{id}"), version: uuid::Uuid::new_v4().to_string(),
                                tools: contributions,
                            })
                        }).collect();
                        *sets.lock().unwrap() = next;
                        ctx.emit(ToolProviderChanged { name: tool_provider_changes(session) }).map_err(|_| failed())?;
                        previous = Some(lists);
                        }
                        ready.send_replace(Some(Ok(())));
                        tokio::select! {
                            () = stop.cancelled()=>return Ok(()),
                            () = lifecycle.closing()=>return Ok(()),
                            (watch_result, _, _) = select_all(watches.iter_mut().map(|(state,tools)| Box::pin(async move { tokio::select! { r=state.changed()=>r,r=tools.changed()=>r } })))=>{
                                if watch_result.is_err() {
                                    return Ok(());
                                }
                            },
                        }
                    }
                };
                tokio::pin!(operation);
                let result = tokio::select! { ()=stop.cancelled()=>Ok(()), ()=lifecycle.closing()=>Ok(()), result=&mut operation=>result };
                stop.cancel();
                if let Err(error) = result { ready.send_replace(Some(Err(error))); changed.notify_one(); }
            });
            Ok(Effect::Done)
        })
    }
}
