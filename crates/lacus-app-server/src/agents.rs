use crate::{
    ServerConfig,
    agent_records::AgentRecords,
    protocol::{AgentInfo, SessionOrigin},
    settings::SettingsService,
    storage::{SessionStore, SqliteStorage},
};
use lacus_agent_capabilities::host::ModelSelectionHost;
use lacus_agent_runtime::{
    AGENT_GROUP, Agent, AgentBuilder, AgentError, CollaborationRole, InUse, Modules, Names,
    NoConfig, Session, SessionConfig, TimelineKey, TimelineQuery, TimelineQueryDirection,
    TimelineQueryOrderBy, TimelineQueryScope,
};
pub use lacus_agent_types::AgentProfile;
use lacus_agent_types::{ContentBlock, EventKind};
use rutis::host::{
    BoxFuture, CtxHost, DynPlugin, Effect, ErrorKind, FiberState, FiberView, Key, TypeKey,
};
use rutis::{Ctx, Error, Event, Plugin};
use rutis_bridge::session::{HostDispatch, host_key};
use rutis_loader::Loader;
use rutis_loader::edit::InstanceResult;
use rutis_loader::resolve::Build;
use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    num::NonZeroU64,
    path::{Component, Path},
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio_util::sync::CancellationToken;

mod configuration;
pub(crate) const SESSION_NAMESPACE: &str = "session.agent";

mod sessions;
pub use sessions::{SessionPermissions, SessionRef, SessionsError};

/// The process default profile carries the process Session defaults.
fn process_default(defaults: &SessionConfig) -> AgentProfile {
    AgentProfile {
        name: "default".into(),
        description: String::new(),
        system_prompt: defaults.system_prompt.clone(),
        tools: defaults.tools.clone(),
        model: None,
    }
}
/// Session configuration of an Agent before explicit request values.
pub(crate) fn session_config(profile: &AgentProfile, defaults: &SessionConfig) -> SessionConfig {
    let mut config = defaults.clone();
    config.system_prompt = profile.system_prompt.clone();
    config.tools = profile.tools.clone();
    if let Some(model) = &profile.model {
        config.model = lacus_agent_types::ModelSelection {
            provider_id: model.provider_id.clone(),
            model_id: model.model_id.clone(),
            capability_snapshot: None,
            config: None,
            metadata: None,
        };
    }
    config
}

/// One protocol instance: the Agent and its Sessions.
/// Agents are peers: hosting knows no relationship between them.
pub struct AgentHost {
    pub agent: Agent,
    pub agent_id: String,
    pub default: bool,
    pub profile: AgentProfile,
    /// The leader Session whose Team may address this Agent; `None` makes it
    /// public. Stored with the Agent and restored with it.
    pub owner: Option<String>,
    /// Host of the Agent's Session listeners. It unloads after the Agent scope
    /// has closed every Session.
    pub(crate) ctx: Ctx,
}

/// A Session loaded from stored history, including a newly materialized fork,
/// before its caller receives it.
/// Listeners resolve the Session through [`AgentIndex::session`]; an event
/// carries ids, never a handle.
#[derive(serde::Serialize, serde::Deserialize)]
pub(crate) struct SessionRestored {
    pub agent_id: String,
    pub session_id: String,
}
impl Event for SessionRestored {
    const NAME: &'static str = "agent/session-restored";
    type Value = ();
}
/// The end of a stored Session that `session.delete` removed while it was
/// not loaded, so no close announced it. A loaded Session ends through its
/// close instead. Emitted on the process root: a delete can outlive its
/// index generation.
#[derive(serde::Serialize, serde::Deserialize)]
pub(crate) struct UnloadedSessionDeleted {
    pub agent_id: String,
    pub session_id: String,
}
impl Event for UnloadedSessionDeleted {
    const NAME: &'static str = "agent/unloaded-session-deleted";
    type Value = ();
}

/// Broadcast on the process root whenever a Session is permanently deleted
/// (whether it was loaded or unloaded), so process-scoped resources owned by
/// that Session (such as PTY terminals) can be torn down without interfering
/// with idle unloads or page reloads.
#[derive(serde::Serialize, serde::Deserialize)]
pub(crate) struct SessionDeleted {
    pub session_id: String,
}
impl Event for SessionDeleted {
    const NAME: &'static str = "agent/session-deleted";
    type Value = ();
}

/// Agent-scoped operations fail before any Session is involved.
#[derive(Debug, thiserror::Error)]
pub enum AgentOpError {
    #[error("unknown agent: {0}")]
    Unknown(String),
    #[error("agent initialization failed: {0}")]
    Build(#[from] AgentError),
    #[error("agent settlement failed: {0}")]
    Settle(AgentError),
    #[error("agent unload failed: {0}")]
    Unload(Arc<ErrorKind>),
}

/// A Session's admission state ([idle unload §6.4](../../../docs/design/appserver/idle-unload.md#64-admission-slots)).
/// Every holder took its reference from the index map, under the index
/// lock, or cloned one it held. With a native store a slot leaves the map
/// only under that lock once nothing else holds it ([`Inner::sweep`]),
/// so the slot a holder has is the one in the map: callers of one Session
/// wait on one gate, and the pass sees every lease. Without one, nothing
/// restores a Session and no pass runs; `remove_version` and
/// `retain_versions` drop slots as Sessions end.
#[derive(Default)]
struct SessionSlot {
    gate: Arc<tokio::sync::Mutex<()>>,
    /// Serializes multi-phase deletes for this Session without blocking live
    /// callers (`acquire`, `session.close`, plugins) while teardown awaits.
    delete_gate: Arc<tokio::sync::Mutex<()>>,
    uses: AtomicUsize,
    /// Incremented by every `acquire`: while it stays unchanged and `uses`
    /// stays 0, no lease has held the Session (idle unload §6.1).
    acquired: AtomicU64,
    /// Set while `session.close` or a delete is shutting down a Session: live
    /// callers (such as `approval.respond`) may still reach a closing loaded
    /// instance, while no concurrent `acquire` may restore from storage once
    /// the Session leaves the Agent map.
    closing: AtomicBool,
    /// Set by `session.close` and by a delete that closed a loaded Session or
    /// removed stored rows: the Session does not load again in this process (S5c D5).
    closed: AtomicBool,
    /// Set with `closed` by a delete that leaves no rows of the Session: no
    /// close of it must outlive the slot.
    deleted: AtomicBool,
    /// Set when a delete starts for an unloaded (or idle-unloading) Session
    /// that was not previously closed, consumed once stored rows are removed
    /// so `UnloadedSessionDeleted` is announced exactly once.
    unloaded_pending: AtomicBool,
}

/// Rolls back `slot.closing` / `slot.unloaded_pending` when a delete of an
/// unloaded Session fails before removing its stored rows (S5c D5).
struct ClosingRollback {
    slot: Arc<SessionSlot>,
    armed: bool,
}
impl ClosingRollback {
    fn new(slot: Arc<SessionSlot>, armed: bool) -> Self {
        Self { slot, armed }
    }
    fn disarm(&mut self) {
        self.armed = false;
    }
}
impl Drop for ClosingRollback {
    fn drop(&mut self) {
        if self.armed && !self.slot.closed.load(Ordering::Acquire) {
            self.slot.closing.store(false, Ordering::Release);
            self.slot.unloaded_pending.store(false, Ordering::Release);
        }
    }
}
/// An accepted request or subscription pins one loaded instance.
pub(crate) struct SessionUse {
    pub host: Arc<AgentHost>,
    pub session: Session,
    slot: Arc<SessionSlot>,
}
impl Clone for SessionUse {
    fn clone(&self) -> Self {
        self.slot.uses.fetch_add(1, Ordering::AcqRel);
        Self {
            host: self.host.clone(),
            session: self.session.clone(),
            slot: self.slot.clone(),
        }
    }
}
impl Drop for SessionUse {
    fn drop(&mut self) {
        self.slot.uses.fetch_sub(1, Ordering::AcqRel);
    }
}

/// What a delete that requires an inactive Session answers
/// ([S5c §3.5](../../../docs/design/appserver/session-deletion-and-fork.md#35-idempotence-and-errors)):
/// it removed the Session, or it refused because something uses it. The App
/// Server owns this answer; the runtime's errors do not carry it.
pub(crate) enum DeleteOutcome {
    /// The call removed the Session's rows, or a loaded Session.
    Removed(bool),
    /// Nothing was removed; this says what uses the Session.
    InUse(String),
}

struct Entry {
    host: Arc<AgentHost>,
    view: FiberView,
}
#[derive(Default)]
struct Inner {
    agents: BTreeMap<String, Entry>,
    sessions: HashMap<String, Arc<SessionSlot>>,
    unavailable_agents: HashMap<String, String>,
    unavailable_sessions: HashMap<String, String>,
    /// Registered by an unloading scope apply; completed by its loader.
    pending: HashMap<String, Arc<AgentHost>>,
    /// Agents removed from the live index whose settlement still runs.
    closing: HashMap<String, Arc<AgentHost>>,
    /// Session id -> owning agent id and negotiated protocol version.
    versions: HashMap<String, (String, u32)>,
    /// Loader instances of the Agents this index created, until they close.
    /// They outlive the index's entries: an unloading scope forgets its
    /// entry, and the index closes the instance when it unloads.
    instances: HashMap<String, FiberView>,
}

impl Inner {
    /// Whether Session `id` was closed or deleted in this process. A lookup:
    /// reading the fact creates no slot.
    fn closed(&self, id: &str) -> bool {
        self.sessions
            .get(id)
            .is_some_and(|slot| slot.closed.load(Ordering::Acquire))
    }
    /// How many uses Session `id` has. A lookup: reading the count creates
    /// no slot.
    fn uses(&self, id: &str) -> usize {
        self.sessions
            .get(id)
            .map_or(0, |slot| slot.uses.load(Ordering::Acquire))
    }
    /// The Agent owning Session `id`: its recorded owner, live or closing,
    /// or the live Agent that has it loaded.
    fn owner(&self, id: &str) -> Option<Arc<AgentHost>> {
        if let Some((agent, _)) = self.versions.get(id) {
            if let Some(entry) = self.agents.get(agent) {
                return Some(entry.host.clone());
            }
            if let Some(host) = self.closing.get(agent) {
                return Some(host.clone());
            }
        }
        self.agents
            .values()
            .find(|entry| entry.host.agent.get_session(id).is_some())
            .map(|entry| entry.host.clone())
    }
    /// Removes every slot nothing needs: nothing but the map holds it,
    /// neither a caller, a lease nor an idle unload mark; its Session is not
    /// loaded; and it records no close the process must keep, so its Session
    /// is open, or deleted with its rows. A closed Session whose rows remain
    /// keeps its slot (S5c D5). The count is read under the index lock,
    /// where every new reference is taken, so it cannot rise meanwhile.
    fn sweep(&mut self) {
        let Inner {
            sessions,
            agents,
            closing,
            ..
        } = self;
        sessions.retain(|id, slot| {
            Arc::strong_count(slot) > 1
                || (slot.closed.load(Ordering::Acquire) && !slot.deleted.load(Ordering::Acquire))
                || agents
                    .values()
                    .map(|entry| &entry.host)
                    .chain(closing.values())
                    .any(|host| host.agent.get_session(id).is_some())
        });
    }
}

/// Process service routing every Agent: creation, addressing and close.
/// Relationships between Agents are not hosting concerns; whoever needs them
/// (a subagent capability, a workflow) tracks its own edges and policies.
/// The process's Agents and the state kept for their Sessions. It has no
/// dependencies and is not restartable: Agents register here, so they and
/// this state outlive a reload of the `Agents` directory logic.
pub(crate) struct AgentDirectory {
    inner: Mutex<Inner>,
    /// The first generation that loads a store removes unfinished delegations;
    /// later generations may run while a creation is in flight.
    finished: AtomicBool,
    default_agent_id: OnceLock<String>,
    /// The protocol instance: it stays while the Agents and their Sessions
    /// do, so clients of an `Agents` reload keep their Sessions.
    server_instance_id: String,
}
impl AgentDirectory {
    /// Registration of a scope that finished apply. A first load completes
    /// the entry with the instance it created; a scope that applies again
    /// in an existing instance enters directly.
    fn register(&self, host: Arc<AgentHost>, abandoned: &AtomicBool) {
        let mut inner = self.inner.lock().expect("agent index");
        if abandoned.load(Ordering::Acquire) {
            return;
        }
        match inner.instances.get(&host.agent_id).cloned() {
            Some(view) if !inner.pending.contains_key(&host.agent_id) => {
                inner
                    .agents
                    .insert(host.agent_id.clone(), Entry { host, view });
            }
            _ => {
                inner.pending.insert(host.agent_id.clone(), host);
            }
        }
    }
    /// Drops an Agent and its Session protocol versions; idempotent, so
    /// explicit close and scope unload agree.
    fn forget(&self, agent_id: &str) {
        let mut inner = self.inner.lock().expect("agent index");
        inner.agents.remove(agent_id);
        inner.pending.remove(agent_id);
        inner.versions.retain(|_, (owner, _)| owner != agent_id);
    }
    /// Drops only the specific `host` instance from the directory so a late or
    /// abandoned scope shutdown cannot evict a healthy replacement with the
    /// same `agent_id`.
    fn forget_host(&self, host: &Arc<AgentHost>) {
        let mut inner = self.inner.lock().expect("agent index");
        if inner
            .pending
            .get(&host.agent_id)
            .is_some_and(|pending| Arc::ptr_eq(pending, host))
        {
            inner.pending.remove(&host.agent_id);
        }
        let owns_live = inner
            .agents
            .get(&host.agent_id)
            .is_some_and(|entry| Arc::ptr_eq(&entry.host, host));
        let owns_closing = inner
            .closing
            .get(&host.agent_id)
            .is_some_and(|closing| Arc::ptr_eq(closing, host));
        if owns_live {
            inner.agents.remove(&host.agent_id);
        }
        if owns_live || owns_closing {
            inner.versions.retain(|_, (owner, _)| owner != &host.agent_id);
        }
    }
}
/// Provides the [`AgentDirectory`] and the `sessions` service. Neither
/// reloads, so consumers of `sessions` never reload with the index.
pub(crate) struct AgentDirectoryPlugin;
impl Plugin for AgentDirectoryPlugin {
    type Deps = ();
    fn name(&self) -> &str {
        "AgentDirectory"
    }
    async fn apply(&self, ctx: &Ctx, (): Self::Deps) -> rutis::Result {
        ctx.provide_as::<AgentDirectory>(Arc::new(AgentDirectory {
            inner: Mutex::new(Inner::default()),
            finished: AtomicBool::new(false),
            default_agent_id: OnceLock::new(),
            server_instance_id: uuid::Uuid::new_v4().to_string(),
        }))?;
        ctx.provide_at::<dyn HostDispatch>(
            host_key("sessions"),
            Arc::new(sessions::SessionsService(ctx.clone())),
        )?;
        ctx.provide_as::<SessionPermissions>(Arc::new(SessionPermissions(ctx.clone())))?;
        Ok(())
    }
}

/// Directory logic and Agent management over the [`AgentDirectory`]:
/// lookups, Session admission and creating and closing Agents through the
/// loader. A reload of it is a reload of the directory logic only.
pub struct AgentIndex {
    directory: Arc<AgentDirectory>,
    builder: AgentBuilder,
    session_defaults: SessionConfig,
    /// Protected profiles resolve Session models through a `ModelSelectionHost`.
    selects_models: bool,
    /// Loading context of `AgentsPlugin`.
    ctx: OnceLock<Ctx>,
    /// The process loader Agents are instances of, and the root they are
    /// created from.
    loader: OnceLock<(Loader, Ctx)>,
    startup_timeout: Duration,
    records: Option<Arc<AgentRecords>>,
    session_store: Option<Arc<SessionStore>>,
    settings: Option<Arc<SettingsService>>,
    stopping: CancellationToken,
    /// Notified once an `idle` call on this generation is admitted and
    /// waiting on its branch. Feature `testing` only.
    #[cfg(feature = "testing")]
    idle_admitted: Arc<tokio::sync::Notify>,
}
/// One page of `branch`'s own facts after `after` through its Session's query:
/// at most `limit`, never past `through`, ending on an atomic batch.
async fn session_history_page(
    session: &Session,
    branch: &str,
    after: u64,
    limit: usize,
    through: u64,
    omit_request_bodies: bool,
) -> lacus_agent_runtime::Result<Vec<Arc<lacus_agent_types::AgentEvent>>> {
    if after > 0 {
        session.batch_end(branch, after).await?;
    }
    session.batch_end(branch, through).await?;
    let mut events = session
        .query(branch, history_page_query(after, limit, omit_request_bodies))
        .await?
        .events;
    events.retain(|event| event.sequence <= through);
    while let Some(sequence) = events.last().map(|event| event.sequence) {
        if sequence >= through {
            break;
        }
        match session.batch_end(branch, sequence).await {
            Ok(()) => break,
            Err(AgentError::InvalidInput(_)) => {}
            Err(error) => return Err(error),
        }
        let next = session
            .query(branch, history_page_query(sequence, 1, omit_request_bodies))
            .await?
            .events;
        let Some(event) = next.into_iter().find(|event| event.sequence <= through) else {
            break;
        };
        events.push(event);
    }
    Ok(events)
}

/// One page of an ended `branch` at its fixed head, from the tree that owns
/// the end. `through` must end an atomic batch, so the page is never cut
/// inside one.
async fn ended_page(
    session: &Session,
    branch: &str,
    after: u64,
    limit: usize,
    through: u64,
) -> lacus_agent_runtime::Result<Vec<Arc<lacus_agent_types::AgentEvent>>> {
    session
        .session_service::<lacus_agent_capabilities::timeline_tree::TreeCommands>()?
        .page(branch.to_owned(), after, limit, through)
        .await
}

/// The facts after `after` a page asks for, up to `limit`.
fn history_page_query(
    after: u64,
    limit: usize,
    omit_request_bodies: bool,
) -> lacus_agent_runtime::TimelineQuery {
    lacus_agent_runtime::TimelineQuery {
        omit_request_bodies,
        scope: lacus_agent_runtime::TimelineQueryScope::Branch,
        include_publishing: false,
        from_event: None,
        from_sequence: Some(after.saturating_add(1)),
        order_by: lacus_agent_runtime::TimelineQueryOrderBy::Sequence,
        direction: lacus_agent_runtime::TimelineQueryDirection::Ascending,
        kinds: Vec::new(),
        flags: Vec::new(),
        event_id: None,
        predicate: None,
        limit: NonZeroU64::new(u64::try_from(limit).unwrap_or(u64::MAX).max(1))
            .expect("a page keeps one fact"),
        offset: 0,
    }
}

fn newest_history_query(
    top: u64,
    limit: usize,
    omit_request_bodies: bool,
) -> lacus_agent_runtime::TimelineQuery {
    lacus_agent_runtime::TimelineQuery {
        omit_request_bodies,
        scope: lacus_agent_runtime::TimelineQueryScope::Branch,
        include_publishing: false,
        from_event: None,
        from_sequence: Some(top),
        order_by: lacus_agent_runtime::TimelineQueryOrderBy::Sequence,
        direction: lacus_agent_runtime::TimelineQueryDirection::Descending,
        kinds: Vec::new(),
        flags: Vec::new(),
        event_id: None,
        predicate: None,
        limit: NonZeroU64::new(u64::try_from(limit).unwrap_or(u64::MAX).max(1))
            .expect("a page keeps one fact"),
        offset: 0,
    }
}

/// How many facts one page of a prefix read holds.
const PREFIX_PAGE: u64 = 4096;

/// Folds the facts of the session's `main` chain through `at`, in chain order,
/// into `rest` one page at a time: the fork's rest-point check reads them as
/// one history without the prefix being held.
async fn chain_through(
    session: &Session,
    at: u64,
    rest: &mut RestPoint,
) -> lacus_agent_runtime::Result<()> {
    let mut query = history_page_query(0, PREFIX_PAGE as usize, false);
    query.scope = lacus_agent_runtime::TimelineQueryScope::Chain;
    loop {
        let reply = session.query("main", query.clone()).await?;
        let short = (reply.events.len() as u64) < PREFIX_PAGE;
        let last = reply.positions.last().map(|position| position.sequence);
        let cut = reply.events.partition_point(|event| event.sequence <= at);
        rest.page(&reply.events[..cut]);
        if reply
            .events
            .last()
            .is_some_and(|event| event.sequence >= at)
        {
            break;
        }
        match (short, last) {
            (false, Some(last)) => query.from_sequence = Some(last + 1),
            _ => break,
        }
    }
    Ok(())
}

impl AgentIndex {
    /// Whether this profile resolves Session models through a host.
    pub(crate) fn selects_models(&self) -> bool {
        self.selects_models
    }
    /// The model selection host, read per call rather than depended on: in
    /// the product profile Provider supplies it, and an inactive or reloading
    /// management owner must not keep Agents, and so Rpc, from loading
    /// (methods contract §3.2). `None` while its provider is not active.
    pub(crate) fn model_selection(&self) -> Option<Arc<ModelSelectionHost>> {
        self.selects_models
            .then(|| self.ctx.get()?.get::<ModelSelectionHost>())
            .flatten()
    }
    /// How many `input/message` facts a session summary's preview scan keeps.
    const SUMMARY_SCAN_LIMIT: u64 = 256;
    const SUMMARY_PREVIEW_CHARS: usize = 120;
    /// Process Session defaults that Agent profiles apply on top of.
    pub fn session_defaults(&self) -> &SessionConfig {
        &self.session_defaults
    }
    pub fn server_instance_id(&self) -> &str {
        &self.directory.server_instance_id
    }
    pub fn default_agent_id(&self) -> &str {
        self.directory
            .default_agent_id
            .get()
            .expect("AgentsPlugin apply fixed the default id")
    }
    /// The signal an `idle` admission notifies, so a test knows the wait is
    /// in flight before it reloads or closes. Feature `testing` only.
    #[cfg(feature = "testing")]
    pub(crate) fn idle_admitted(&self) -> Arc<tokio::sync::Notify> {
        self.idle_admitted.clone()
    }
    pub fn default_host(&self) -> Option<Arc<AgentHost>> {
        self.host(Some(self.default_agent_id()))
    }
    pub fn hosts(&self) -> Vec<Arc<AgentHost>> {
        self.directory
            .inner
            .lock()
            .expect("agent index")
            .agents
            .values()
            .map(|entry| entry.host.clone())
            .collect()
    }
    pub fn host(&self, agent_id: Option<&str>) -> Option<Arc<AgentHost>> {
        let id =
            agent_id.or_else(|| self.directory.default_agent_id.get().map(|id| id.as_str()))?;
        self.directory
            .inner
            .lock()
            .expect("agent index")
            .agents
            .get(id)
            .map(|entry| entry.host.clone())
    }
    /// The owner of a loaded Agent: `None` for an unknown Agent,
    /// `Some(None)` for a public one, `Some(Some(leader))` for an owned one.
    pub(crate) fn owner(&self, agent_id: &str) -> Option<Option<String>> {
        self.directory
            .inner
            .lock()
            .expect("agent index")
            .agents
            .get(agent_id)
            .map(|entry| entry.host.owner.clone())
    }
    /// The leader of every stored member Session; `None` when the process has
    /// no store, so the relations it holds are all there is.
    pub(crate) async fn members(
        &self,
    ) -> lacus_agent_runtime::Result<Option<Vec<(String, String)>>> {
        match &self.records {
            Some(records) => records.members().await.map(Some),
            None => Ok(None),
        }
    }
    pub(crate) fn unavailable_agent(&self, id: &str) -> Option<String> {
        self.directory
            .inner
            .lock()
            .expect("agent index")
            .unavailable_agents
            .get(id)
            .cloned()
    }
    pub(crate) fn unavailable_session(&self, id: &str) -> Option<String> {
        self.directory
            .inner
            .lock()
            .expect("agent index")
            .unavailable_sessions
            .get(id)
            .cloned()
    }
    /// Session ids are UUIDs, unique across every Agent of the process.
    pub fn session(&self, session_id: &str) -> Option<(Arc<AgentHost>, Session)> {
        let inner = self.directory.inner.lock().expect("agent index");
        for entry in inner.agents.values() {
            if let Some(session) = entry.host.agent.get_session(session_id) {
                return Some((entry.host.clone(), session));
            }
        }
        None
    }
    /// The Agent owning a Session, also after the Session itself closed and
    /// while its Agent is closing; its archives may still be finishing.
    pub fn host_by_session(&self, session_id: &str) -> Option<Arc<AgentHost>> {
        self.directory
            .inner
            .lock()
            .expect("agent index")
            .owner(session_id)
    }
    pub fn version_of(&self, session_id: &str) -> Option<u32> {
        self.directory
            .inner
            .lock()
            .expect("agent index")
            .versions
            .get(session_id)
            .map(|(_, version)| *version)
    }
    pub fn insert_version(&self, session_id: &str, agent_id: &str, version: u32) {
        self.directory
            .inner
            .lock()
            .expect("agent index")
            .versions
            .insert(session_id.to_owned(), (agent_id.to_owned(), version));
    }
    /// `session.close`: coordinates against `acquire`/`delete`/`unload_idle`
    /// under a short admission-gate lock without holding the gate across
    /// `session.close().await` (preventing deadlocks with Session-scoped
    /// plugins like `SessionTitle` and letting in-flight `approval.respond`
    /// reach a closing Session), while preventing any concurrent `acquire`
    /// from restoring a closed Session from storage.
    pub(crate) async fn close_session(&self, id: &str) -> lacus_agent_runtime::Result<()> {
        let Some((host, slot)) = self.owned_slot(id) else {
            if self.session_store.is_none() {
                let mut inner = self.directory.inner.lock().expect("agent index");
                inner.versions.remove(id);
                inner.sessions.remove(id);
            }
            return Ok(());
        };
        let close_wait = {
            let _gate = slot.gate.lock().await;
            slot.closing.store(true, Ordering::Release);
            match host.agent.get_session(id) {
                Some(session) => Some(if session.is_closing() {
                    session.closed()
                } else {
                    session.close()
                }),
                None => {
                    slot.closed.store(true, Ordering::Release);
                    None
                }
            }
        };
        let result = match close_wait {
            Some(fut) => fut.await,
            None => Ok(()),
        };
        {
            let _gate = slot.gate.lock().await;
            slot.closed.store(true, Ordering::Release);
            if self.session_store.is_none() {
                let mut inner = self.directory.inner.lock().expect("agent index");
                inner.versions.remove(id);
                inner.sessions.remove(id);
            }
        }
        result
    }
    /// Sessions can also close through the runtime fault supervisor.
    /// Versions of a closing Agent stay until its settlement forgets them.
    pub fn retain_versions(&self) {
        if self.session_store.is_some() {
            return;
        }
        let hosts = self.hosts();
        let mut inner = self.directory.inner.lock().expect("agent index");
        let closing = inner.closing.clone();
        let Inner {
            versions,
            unavailable_sessions,
            sessions,
            ..
        } = &mut *inner;
        versions.retain(|session, (agent, _)| {
            unavailable_sessions.contains_key(session)
                || closing.contains_key(agent)
                || hosts.iter().any(|host| {
                    host.agent_id == *agent && host.agent.get_session(session).is_some()
                })
        });
        sessions.retain(|session, _| versions.contains_key(session));
    }
    pub fn session_count(&self) -> usize {
        self.hosts()
            .iter()
            .map(|host| host.agent.sessions().len())
            .sum()
    }
    /// The public directory: the default Agent and the Agents
    /// `agent.create` made. An owned Agent belongs to one Team and is reached
    /// through Collaboration's tool.
    pub fn list(&self) -> Vec<AgentInfo> {
        self.hosts()
            .into_iter()
            .filter(|host| host.owner.is_none())
            .map(|host| AgentInfo {
                agent_id: host.agent_id.clone(),
                default: host.default,
                name: host.profile.name.clone(),
                description: host.profile.description.clone(),
                sessions: host.agent.sessions().len(),
            })
            .collect()
    }

    /// Loads the default Agent, or the stored Agents, and the stored Session
    /// owners. Each `AgentsPlugin` generation calls it before publishing the
    /// index. Agents an earlier generation loaded are still running and stay
    /// as they are.
    async fn install_default(self: &Arc<Self>) -> Result<(), AgentOpError> {
        let agent_id = self.default_agent_id().to_owned();
        if let Some(records) = &self.records
            && !self.directory.finished.swap(true, Ordering::SeqCst)
        {
            self.remove_unfinished(records).await;
        }
        let stored = match &self.records {
            Some(records) => records.agents().await?,
            None => vec![],
        };
        let owners = match &self.records {
            Some(records) => records.owners().await?,
            None => vec![],
        };
        if stored.is_empty() {
            if !self.running(&agent_id) {
                self.load(
                    agent_id,
                    true,
                    process_default(&self.session_defaults),
                    None,
                )
                .await?;
            }
        } else {
            for record in stored
                .into_iter()
                .filter(|record| !self.running(&record.id))
            {
                let profile = record
                    .profile
                    .and_then(|profile| self.check_profile(&profile).map(|_| profile))
                    .map(|profile| match record.default {
                        true => process_default(&self.session_defaults),
                        false => profile,
                    });
                let loaded = match profile {
                    Ok(profile) => self
                        .load(
                            record.id.clone(),
                            record.default,
                            profile,
                            record.owner.clone(),
                        )
                        .await
                        .map(|_| ())
                        .map_err(|error| error.to_string()),
                    Err(error) => Err(error),
                };
                if let Err(error) = loaded {
                    tracing::error!(agent_id=%record.id, %error, "Stored Agent is unavailable");
                    self.directory
                        .inner
                        .lock()
                        .expect("agent index")
                        .unavailable_agents
                        .insert(record.id, error);
                }
            }
        }
        for owner in owners {
            if let Some((agent_id, version)) = &owner.owner {
                self.insert_version(&owner.session_id, agent_id, *version);
            }
            if let Some(error) = owner.error {
                tracing::error!(session_id=%owner.session_id, %error, "Invalid Session ownership");
                self.directory
                    .inner
                    .lock()
                    .unwrap()
                    .unavailable_sessions
                    .insert(owner.session_id, error);
            } else {
                self.directory
                    .inner
                    .lock()
                    .unwrap()
                    .unavailable_sessions
                    .remove(&owner.session_id);
            }
        }
        Ok(())
    }

    /// An instance of the Agent exists, created by this or an earlier
    /// generation.
    fn running(&self, agent_id: &str) -> bool {
        self.directory
            .inner
            .lock()
            .expect("agent index")
            .instances
            .contains_key(agent_id)
    }
    /// See [`Inner::closed`].
    pub(crate) fn closed(&self, id: &str) -> bool {
        self.directory.inner.lock().expect("agent index").closed(id)
    }
    pub(crate) fn session_available(&self, id: &str) -> bool {
        self.host_by_session(id).is_some() && !self.closed(id)
    }
    /// One page of `branch`'s own facts after `after`, at most `limit`, never
    /// past `through`, ending on an atomic batch.
    ///
    /// The Session must already be loaded. An ended line is served by the tree
    /// at its fixed head; otherwise the Session query serves the page. The
    /// `ended_head` check is a snapshot: a line that ends while the query reads
    /// it answers `BranchEnded`, and the page is re-read through the tree at
    /// the fixed head.
    pub(crate) async fn history_page(
        &self,
        id: &str,
        branch: &str,
        after: u64,
        limit: usize,
        through: u64,
    ) -> lacus_agent_runtime::Result<Vec<Arc<lacus_agent_types::AgentEvent>>> {
        self.history_page_with_options(id, branch, after, limit, through, false)
            .await
    }

    pub(crate) async fn history_page_with_options(
        &self,
        id: &str,
        branch: &str,
        after: u64,
        limit: usize,
        through: u64,
        omit_request_bodies: bool,
    ) -> lacus_agent_runtime::Result<Vec<Arc<lacus_agent_types::AgentEvent>>> {
        let (_, session) = self
            .session(id)
            .ok_or_else(|| AgentError::Closed(id.into()))?;
        if session.is_unloading() {
            return Err(AgentError::Storage("Session is unloading".into()));
        }
        if session.ended_head(branch).is_some() {
            return ended_page(&session, branch, after, limit, through).await;
        }
        match session_history_page(&session, branch, after, limit, through, omit_request_bodies)
            .await
        {
            Err(AgentError::BranchEnded(_)) => {
                ended_page(&session, branch, after, limit, through).await
            }
            page => page,
        }
    }
    /// Whether this index has the native Session store the history window
    /// reads (session-history-window §5.3).
    pub(crate) fn has_session_store(&self) -> bool {
        self.session_store.is_some()
    }
    fn slot(&self, id: &str) -> Arc<SessionSlot> {
        self.directory
            .inner
            .lock()
            .unwrap()
            .sessions
            .entry(id.to_owned())
            .or_default()
            .clone()
    }
    /// Session `id`'s owner and its slot, created if needed, in one step
    /// under the index lock. A delete forgets the owner and drops the slot
    /// under that lock too, so a deleted Session never gets a new, open
    /// slot: it stays `session_closed` rather than being restored.
    fn owned_slot(&self, id: &str) -> Option<(Arc<AgentHost>, Arc<SessionSlot>)> {
        let mut inner = self.directory.inner.lock().expect("agent index");
        let host = inner.owner(id)?;
        let slot = inner.sessions.entry(id.to_owned()).or_default().clone();
        Some((host, slot))
    }
    pub(crate) async fn acquire(&self, id: &str) -> lacus_agent_runtime::Result<SessionUse> {
        if let Some(reason) = self.unavailable_session(id) {
            return Err(AgentError::Storage(reason));
        }
        let Some((host, slot)) = self.owned_slot(id) else {
            if let Some(store) = &self.session_store
                && store.has_records(id).await?
            {
                return Err(AgentError::Storage(format!(
                    "Session {id} has no available owner"
                )));
            }
            return Err(AgentError::Closed(id.into()));
        };
        let (session, _gate) = loop {
            if slot.closed.load(Ordering::Acquire) || self.stopping.is_cancelled() {
                return Err(AgentError::Closed(id.into()));
            }
            let gate = Arc::clone(&slot.gate).lock_owned().await;
            if slot.closed.load(Ordering::Acquire) || self.stopping.is_cancelled() {
                return Err(AgentError::Closed(id.into()));
            }
            match host.agent.get_session(id) {
                Some(session) if session.is_unloading() => {
                    if slot.closing.load(Ordering::Acquire) || slot.closed.load(Ordering::Acquire) {
                        return Err(AgentError::Closed(id.into()));
                    }
                    // An idle unload released the admission gate before awaiting
                    // teardown; wait for it to finish without holding the gate,
                    // then restore from storage.
                    let wait = session.closed();
                    drop(gate);
                    let _ = wait.await;
                    continue;
                }
                Some(session) => break (session, gate),
                None if slot.closing.load(Ordering::Acquire) => {
                    return Err(AgentError::Closed(id.into()));
                }
                None if self.session_store.is_some() => {
                    if let Some(settings) = &self.settings {
                        let config = self
                            .session_store
                            .as_ref()
                            .unwrap()
                            .timeline_store()
                            .session_config(id)
                            .await?
                            .ok_or_else(|| AgentError::Storage(format!("unknown session {id}")))?;
                        settings
                            .authorize_project(config.cwd.into(), &self.stopping)
                            .await
                            .map_err(|error| {
                                AgentError::fault("project authorization", error.to_string())
                            })?;
                    }
                    let restore_host = host.clone();
                    let ctx = self
                        .ctx
                        .get()
                        .expect("AgentsPlugin apply sets its context")
                        .clone();
                    let restore_id = id.to_owned();
                    let restore_task = tokio::spawn(async move {
                        let _gate = gate;
                        let session = restore_host.agent.restore_session(restore_id.clone()).await?;
                        ctx.parallel(SessionRestored {
                            agent_id: restore_host.agent_id.clone(),
                            session_id: restore_id,
                        })
                        .await?;
                        Ok::<(Session, tokio::sync::OwnedMutexGuard<()>), AgentError>((session, _gate))
                    });
                    break restore_task
                        .await
                        .map_err(|error| AgentError::fault("session restore", error.to_string()))??;
                }
                None => return Err(AgentError::Closed(id.into())),
            }
        };
        slot.uses.fetch_add(1, Ordering::AcqRel);
        slot.acquired.fetch_add(1, Ordering::AcqRel);
        Ok(SessionUse {
            host,
            session,
            slot: slot.clone(),
        })
    }
    /// One pass of idle unload ([§6.1](../../../docs/design/appserver/idle-unload.md#61-the-pass)).
    /// `marks` holds the slot and acquire count of each Session the previous
    /// pass found lease-free. One still lease-free with that count has been
    /// for at least the grace period, and is released under its admission
    /// gate, which the pass never waits for. The pass then drops the slots
    /// that nothing holds any more.
    async fn unload_idle(&self, marks: &mut HashMap<String, (Arc<SessionSlot>, u64)>) {
        let mut next = HashMap::new();
        for host in self.hosts() {
            for session in host.agent.sessions() {
                if self.stopping.is_cancelled() {
                    return;
                }
                let id = session.id();
                let Some(slot) = self
                    .directory
                    .inner
                    .lock()
                    .expect("agent index")
                    .sessions
                    .get(id)
                    .cloned()
                else {
                    continue;
                };
                let acquired = slot.acquired.load(Ordering::Acquire);
                if slot.closed.load(Ordering::Acquire) || slot.uses.load(Ordering::Acquire) > 0 {
                    continue;
                }
                let unload = if marks.get(id).is_some_and(|(_, marked)| *marked == acquired) {
                    if let Ok(_gate) = slot.gate.try_lock()
                        && !slot.closed.load(Ordering::Acquire)
                        && !slot.closing.load(Ordering::Acquire)
                        && slot.uses.load(Ordering::Acquire) == 0
                        && slot.acquired.load(Ordering::Acquire) == acquired
                    {
                        session.begin_unload_if_idle()
                    } else {
                        None
                    }
                } else {
                    None
                };
                if let Some(finish) = unload {
                    match finish.await {
                        Ok(()) => {
                            tracing::debug!(session_id = id, "Idle Session unloaded");
                            continue;
                        }
                        Err(error) => {
                            tracing::warn!(session_id = id, %error, "Idle Session unload failed");
                            continue;
                        }
                    }
                }
                next.insert(id.to_owned(), (slot, acquired));
            }
        }
        *marks = next;
        self.directory.inner.lock().expect("agent index").sweep();
    }

    pub(crate) async fn archive(
        &self,
        session_id: String,
        archived: bool,
    ) -> lacus_agent_runtime::Result<()> {
        self.session_store
            .as_ref()
            .ok_or_else(|| AgentError::InvalidInput("Archiving needs native storage".into()))?
            .set_archived(session_id, archived)
            .await
    }

    /// Whether the index keeps its Sessions in the native store, which
    /// catalogs, searches and stored transcripts read.
    pub(crate) fn stores_sessions(&self) -> bool {
        self.session_store.is_some()
    }

    pub(crate) async fn search_sessions(
        &self,
        query: &str,
        version: u32,
        cancel: CancellationToken,
    ) -> lacus_agent_runtime::Result<Vec<crate::protocol::SessionSearchHit>> {
        let (store, visible) = self.search_scope(version, cancel.clone()).await?;
        store.search_transcripts(visible, query, 30, cancel).await
    }

    /// The Sessions a transcript search covers, as the store lists them:
    /// top-level and not archived. The search index keeps only these.
    async fn search_scope(
        &self,
        version: u32,
        cancel: CancellationToken,
    ) -> lacus_agent_runtime::Result<(&Arc<SessionStore>, Vec<crate::protocol::SessionSummary>)>
    {
        let store = self.session_store.as_ref().ok_or_else(|| {
            AgentError::InvalidInput("Session search needs native storage".into())
        })?;
        let (hosts, closed) = self.catalog_scope();
        let page = store
            .catalog(
                crate::protocol::Catalog {
                    archived: Some(false),
                    with_acp_sessions: true,
                    ..Default::default()
                },
                None,
                version,
                hosts,
                closed.into_iter().collect(),
                cancel,
            )
            .await?;
        let visible = page
            .sessions
            .into_iter()
            .filter(|summary| summary.session.parent_session_id.is_none())
            .collect();
        Ok((store, visible))
    }

    /// Up to `limit` messages matching `query` over the Sessions
    /// [`Self::search_sessions`] covers that satisfy `include`, best first,
    /// with those Sessions' records: the `sessions` tool's search.
    pub(crate) async fn search_history(
        &self,
        query: &str,
        limit: usize,
        include: impl Fn(&crate::protocol::SessionSummary) -> bool,
        cancel: CancellationToken,
    ) -> lacus_agent_runtime::Result<(
        Vec<crate::protocol::SessionSummary>,
        Vec<crate::storage::TranscriptHit>,
    )> {
        let (store, visible) = self
            .search_scope(crate::protocol::PROTOCOL_VERSION, cancel.clone())
            .await?;
        let allowed: std::collections::HashSet<String> = visible
            .iter()
            .filter(|summary| include(summary))
            .map(|summary| summary.session.session_id.clone())
            .collect();
        let hits = store
            .search_transcript_hits(&visible, query, limit, Some(allowed), cancel)
            .await?;
        Ok((visible, hits))
    }

    /// Session `id`'s record and stored conversation, the `sessions` tool's
    /// read: `None` when the store lists no such Session this index hosts,
    /// as for one deleted, closed or internal.
    pub(crate) async fn stored_transcript(
        &self,
        id: &str,
        cancel: CancellationToken,
    ) -> lacus_agent_runtime::Result<
        Option<(
            crate::protocol::SessionSummary,
            Vec<crate::storage::TranscriptMessage>,
        )>,
    > {
        let store = self.session_store.as_ref().ok_or_else(|| {
            AgentError::InvalidInput("Reading a Session needs native storage".into())
        })?;
        let (hosts, closed) = self.catalog_scope();
        let page = store
            .catalog(
                crate::protocol::Catalog {
                    query: Some(id.to_owned()),
                    with_acp_sessions: true,
                    ..Default::default()
                },
                None,
                crate::protocol::PROTOCOL_VERSION,
                hosts,
                closed.into_iter().collect(),
                cancel.clone(),
            )
            .await?;
        let Some(summary) = page
            .sessions
            .into_iter()
            .find(|summary| summary.session.session_id.eq_ignore_ascii_case(id))
        else {
            return Ok(None);
        };
        let messages = store
            .transcript(
                &summary.session.session_id,
                summary.session.sequence,
                cancel,
            )
            .await?;
        Ok(Some((summary, messages)))
    }

    pub(crate) async fn session_stats(
        &self,
        cancel: CancellationToken,
    ) -> lacus_agent_runtime::Result<crate::protocol::SessionStats> {
        self.session_store
            .as_ref()
            .ok_or_else(|| AgentError::InvalidInput("Session stats need native storage".into()))?
            .stats(cancel)
            .await
    }

    fn catalog_scope(&self) -> (Vec<String>, HashSet<String>) {
        let hosts = self
            .hosts()
            .into_iter()
            .map(|host| host.agent_id.clone())
            .collect();
        let closed = self
            .directory
            .inner
            .lock()
            .expect("agent index")
            .sessions
            .iter()
            .filter(|(_, slot)| slot.closed.load(Ordering::Acquire))
            .map(|(id, _)| id.clone())
            .collect();
        (hosts, closed)
    }

    pub(crate) async fn session_catalog(
        &self,
        request: crate::protocol::Catalog,
        agent: Option<String>,
        version: u32,
        include_closed: bool,
        cancel: CancellationToken,
    ) -> lacus_agent_runtime::Result<crate::protocol::CatalogResult> {
        let store = self
            .session_store
            .as_ref()
            .ok_or_else(|| AgentError::InvalidInput("a catalog needs the native store".into()))?;
        let (hosts, closed) = self.catalog_scope();
        let excluded: Vec<String> = if include_closed {
            Vec::new()
        } else {
            closed.iter().cloned().collect()
        };
        let mut page = store
            .catalog(request, agent, version, hosts, excluded, cancel)
            .await?;
        for summary in &mut page.sessions {
            summary.closed = closed.contains(&summary.session.session_id);
            if let Some((_, session)) = self.session(&summary.session.session_id) {
                match session
                    .state("main")
                    .and_then(|state| Ok((state.running, session.sequence("main")?)))
                {
                    Ok((running, sequence)) => {
                        summary.session.running = running;
                        summary.session.sequence = sequence;
                        summary.session.pending_approvals = crate::approval::pending(&session);
                    }
                    Err(_) if session.is_unloading() => {}
                    Err(error) => {
                        tracing::warn!(session_id=%summary.session.session_id, %error, "Session state was not read for the catalog");
                    }
                }
            }
        }
        Ok(page)
    }

    /// The directory record of one Session whose lease the caller holds, with
    /// the fields a session summary carries. It reads this Session's title
    /// row and no other Session or history; the caller fills
    /// `attached_clients`.
    ///
    /// Opening a Session must survive the reloads a catalog read fails on. A
    /// title that cannot be read now leaves the title fields absent, and a
    /// branch whose Loop is being replaced reports not running; both reach an
    /// attached client as notices.
    pub(crate) async fn session_record(
        &self,
        host: &AgentHost,
        session: &Session,
        version: u32,
    ) -> lacus_agent_runtime::Result<crate::protocol::SessionInfo> {
        let title = match (&self.session_store, version >= 3) {
            (_, false) => None,
            (Some(store), true) => Some(match store.metadata(session.id()).await {
                Ok(metadata) => metadata.into(),
                Err(_) => crate::storage::TitleFields::default(),
            }),
            (None, true) => Some(crate::storage::TitleFields::default()),
        };
        let (origin, parent_session_id) = match (&self.session_store, version >= 3) {
            (Some(store), true) => match store.creation_record(session.id()).await {
                Ok((origin, parent)) => (Some(origin), parent),
                Err(_) => (None, None),
            },
            _ => (None, None),
        };
        Ok(crate::protocol::SessionInfo {
            session_id: session.id().to_owned(),
            cwd: session.config().cwd.clone(),
            model: lacus_agent_types::ModelId {
                provider_id: session.config().model.provider_id.clone(),
                model_id: session.config().model.model_id.clone(),
            },
            created_at: session.created_at(),
            running: session.state("main").is_ok_and(|state| state.running),
            sequence: session.sequence("main")?,
            attached_clients: 0,
            pending_approvals: crate::approval::pending(session),
            agent_id: (version >= 3).then(|| host.agent_id.clone()),
            origin,
            parent_session_id,
            title,
        })
    }

    pub(crate) async fn session_summary(
        &self,
        id: &str,
        through: u64,
        created_at: u64,
    ) -> lacus_agent_runtime::Result<(Option<String>, u64)> {
        let inputs = TimelineQuery {
            omit_request_bodies: false,
            scope: TimelineQueryScope::Branch,
            include_publishing: false,
            from_event: None,
            from_sequence: None,
            order_by: TimelineQueryOrderBy::Sequence,
            direction: TimelineQueryDirection::Ascending,
            kinds: vec!["input/message".into()],
            flags: Vec::new(),
            event_id: None,
            predicate: None,
            limit: NonZeroU64::new(Self::SUMMARY_SCAN_LIMIT)
                .expect("a summary scan keeps at least one input"),
            offset: 0,
        };
        let loaded = match self.session(id) {
            Some((_, session)) => match async {
                let events = session.query("main", inputs.clone()).await?.events;
                Ok::<_, AgentError>(events)
            }
            .await
            {
                Ok(events) => Some(events),
                // Released under the read: the store holds every event it
                // published (idle unload D8).
                Err(_) if session.is_unloading() => None,
                Err(error) => return Err(error),
            },
            None => None,
        };
        let events = if let Some(events) = loaded {
            events
        } else {
            let store = self
                .session_store
                .as_ref()
                .ok_or_else(|| AgentError::Closed(id.into()))?;
            let key = TimelineKey {
                session_id: id.into(),
                branch_id: "main".into(),
            };
            store
                .timeline_store()
                .query(&key, &inputs, 1, through)
                .await?
                .events
        };
        let preview = events
            .iter()
            .find_map(|event| {
                let EventKind::InputMessage(data) = &event.kind else {
                    return None;
                };
                data.user.as_ref().map(|user| (data, user))
            })
            .and_then(|(data, user)| {
                let text = crate::storage::scheduled_run_name(&data.blocks).unwrap_or_else(|| {
                    user.content
                        .iter()
                        .filter_map(|block| {
                            if let ContentBlock::Text { text } = block {
                                Some(text.as_str())
                            } else {
                                None
                            }
                        })
                        .collect::<Vec<_>>()
                        .join("\n")
                });
                (!text.is_empty())
                    .then(|| crate::storage::truncate_preview(&text, Self::SUMMARY_PREVIEW_CHARS))
            });
        let updated_at = self
            .latest_activity(id, through)
            .await?
            .map_or(created_at, |event| event.create_at);
        Ok((preview, updated_at))
    }

    /// The newest Session-activity event on `main` at or before `through`,
    /// or `None` when the branch holds none (issue #1099): the value the
    /// summary's `updatedAt` derives from, selected by the same predicate
    /// and kinds as the storage catalog, so the two listings cannot
    /// disagree. A Session in memory answers from its published facts; an
    /// unloading or absent one is read from the store.
    ///
    /// The query asks for the activity kinds descending, and rows whose kind
    /// is activity but whose message is host-injected are skipped, so the
    /// read walks only as far as the candidate run that trails the answer.
    async fn latest_activity(
        &self,
        id: &str,
        through: u64,
    ) -> lacus_agent_runtime::Result<Option<Arc<lacus_agent_types::AgentEvent>>> {
        let mut to = through;
        loop {
            if to == 0 {
                return Ok(None);
            }
            let query = |from_sequence: Option<u64>| TimelineQuery {
                omit_request_bodies: false,
                scope: TimelineQueryScope::Branch,
                include_publishing: false,
                from_event: None,
                from_sequence,
                order_by: TimelineQueryOrderBy::Sequence,
                direction: TimelineQueryDirection::Descending,
                kinds: crate::storage::ACTIVITY_KINDS
                    .iter()
                    .map(|kind| (*kind).into())
                    .collect(),
                flags: Vec::new(),
                event_id: None,
                predicate: None,
                limit: NonZeroU64::new(Self::SUMMARY_SCAN_LIMIT)
                    .expect("an activity page keeps at least one event"),
                offset: 0,
            };
            let events = match self.session(id) {
                Some((_, session)) => match session.query("main", query(Some(to))).await {
                    Ok(page) => Some(page.events),
                    // Released under the read: the store holds every event
                    // it published (idle unload D8).
                    Err(_) if session.is_unloading() => None,
                    Err(error) => return Err(error),
                },
                None => None,
            };
            let events = if let Some(events) = events {
                events
            } else {
                let store = self
                    .session_store
                    .as_ref()
                    .ok_or_else(|| AgentError::Closed(id.into()))?;
                let key = TimelineKey {
                    session_id: id.into(),
                    branch_id: "main".into(),
                };
                store
                    .timeline_store()
                    .query(&key, &query(None), 1, to)
                    .await?
                    .events
            };
            if let Some(event) = events
                .iter()
                .find(|event| crate::storage::activity(&event.kind))
            {
                return Ok(Some(event.clone()));
            }
            let Some(last) = events.last() else {
                return Ok(None);
            };
            to = last.sequence.saturating_sub(1);
        }
    }

    pub(crate) async fn prepare_session(
        &self,
        host: &AgentHost,
        config: &SessionConfig,
        version: u32,
        leader: Option<&str>,
        origin: SessionOrigin,
    ) -> Option<(String, BoxFuture<'static, lacus_agent_runtime::Result<()>>)> {
        let store = self.session_store.clone()?;
        let stored = config.clone();
        let agent_id = host.agent_id.clone();
        let leader = leader.map(str::to_owned);
        Some(self.prepared(config.cwd.clone(), move |id| {
            Box::pin(async move {
                store
                    .create_owned_session(
                        &id,
                        &stored,
                        &agent_id,
                        version,
                        leader.as_deref(),
                        origin,
                    )
                    .await
            })
        }))
    }
    /// A new Session id and the prepare step of its prepared creation: the
    /// project of `cwd` is authorized, then `step` writes the Session's rows.
    /// Creation, `launch` and a fork share it (S5c §9).
    fn prepared(
        &self,
        cwd: String,
        step: impl FnOnce(String) -> BoxFuture<'static, lacus_agent_runtime::Result<()>>,
    ) -> (String, BoxFuture<'static, lacus_agent_runtime::Result<()>>) {
        let id = uuid::Uuid::new_v4().to_string();
        let step = step(id.clone());
        let settings = self.settings.clone();
        let stopping = self.stopping.clone();
        (
            id,
            Box::pin(async move {
                if let Some(settings) = settings {
                    settings
                        .authorize_project(cwd.into(), &stopping)
                        .await
                        .map_err(|error| {
                            AgentError::fault("project authorization", error.to_string())
                        })?;
                }
                step.await
            }),
        )
    }

    /// A new Session of `host` under protocol `version`, recorded for it.
    pub(crate) async fn create_session(
        &self,
        host: &AgentHost,
        config: SessionConfig,
        version: u32,
        leader: Option<&str>,
        origin: SessionOrigin,
    ) -> lacus_agent_runtime::Result<Session> {
        match self
            .prepare_session(host, &config, version, leader, origin)
            .await
        {
            Some((id, prepare)) => {
                let creation = host
                    .agent
                    .create_prepared_session(id.clone(), config, prepare);
                self.admit(&id, &host.agent_id, version, creation).await
            }
            None => {
                let session = host.agent.create_session(config).await?;
                self.insert_version(session.id(), &host.agent_id, version);
                Ok(session)
            }
        }
    }
    /// A prepared creation loads its new id ([S5c §7](../../../docs/design/appserver/session-deletion-and-fork.md#7-serialization-and-races)):
    /// it holds the id's admission gate from before its prepare step commits
    /// the rows, which `session.summaries` then shows, until the Session is
    /// published and its protocol version recorded. A delete of the id waits
    /// for the build and closes what it published. A failed creation keeps
    /// no slot once nothing else holds it.
    pub(crate) async fn admit(
        &self,
        id: &str,
        agent_id: &str,
        version: u32,
        creation: impl Future<Output = lacus_agent_runtime::Result<Session>>,
    ) -> lacus_agent_runtime::Result<Session> {
        let slot = self.slot(id);
        let gate = slot.gate.lock().await;
        if slot.closing.load(Ordering::Acquire) || slot.closed.load(Ordering::Acquire) {
            drop(gate);
            drop(slot);
            self.directory.inner.lock().expect("agent index").sweep();
            return Err(AgentError::Closed(id.into()));
        }
        let created = creation.await;
        match &created {
            Ok(_) => self.insert_version(id, agent_id, version),
            Err(_) => {
                drop(gate);
                drop(slot);
                self.directory.inner.lock().expect("agent index").sweep();
            }
        }
        created
    }
    /// `session.delete` ([S5c §3.2](../../../docs/design/appserver/session-deletion-and-fork.md#32-sequence)):
    /// holds S's admission gate, so nothing loads or builds S meanwhile,
    /// closes S if it is loaded, has SessionStore remove what it stores of
    /// S, then forgets S and drops its slot, which stays closed until
    /// nothing else holds it. A stored S that was neither loaded nor closed
    /// ends without a close, so the delete announces it with
    /// [`UnloadedSessionDeleted`]. An unknown id has nothing to remove and
    /// keeps no slot. A delete that fails before the rows go leaves a
    /// Session it closed as `session.close` does, closed in this process with
    /// its rows kept (D5); one it did not close loads again on its next use.
    ///
    /// The reply reports whether this call removed the Session: its stored
    /// rows, or, in a daemon without a native store, a loaded Session. A
    /// Session in use is closed and removed as before;
    /// [`Self::delete_if_inactive`] is the delete that refuses it.
    pub(crate) async fn delete(&self, id: &str) -> lacus_agent_runtime::Result<bool> {
        let mut active = HashSet::new();
        self.delete_inner(id, &mut active).await
    }

    fn delete_inner<'a>(
        &'a self,
        id: &'a str,
        active: &'a mut HashSet<String>,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = lacus_agent_runtime::Result<bool>> + Send + 'a>,
    > {
        Box::pin(async move {
            Self::check_session_id(id)?;
            if !active.insert(id.to_owned()) {
                return Ok(false);
            }
            let slot = self.slot(id);
            let _delete_gate = Arc::clone(&slot.delete_gate).lock_owned().await;
            // Phase 1: seal closing (and `closed` if a live loaded Session is
            // being closed) under the admission gate, then release the gate
            // before awaiting shutdown so Session-scoped plugins (e.g.
            // SessionTitle) cannot deadlock on `slot.gate`.
            let (had_loaded, close_wait, mut rollback) = {
                let _gate = slot.gate.lock().await;
                self.begin_close_for_delete(id, &slot)
            };
            if let Some(fut) = close_wait
                && let Err(error) = fut.await
            {
                tracing::error!(%error, session_id = id, "Session cleanup failed before its delete");
            }
            if let Some(records) = &self.records {
                let mut members = records.led_members(id).await?;
                members.sort();
                for member in members {
                    self.delete_inner(&member, active).await?;
                }
            }
            let deleted = {
                let _gate = slot.gate.lock().await;
                let deleted = self.finish_remove_self_locked(id, &slot, had_loaded).await?;
                if slot.closed.load(Ordering::Acquire) {
                    rollback.disarm();
                }
                deleted
            };
            drop(rollback);
            drop(_delete_gate);
            drop(slot);
            self.directory.inner.lock().expect("agent index").sweep();
            Ok(deleted)
        })
    }

    /// `session.delete` with `requireInactive`: a Session that is in use is
    /// answered with [`DeleteOutcome::InUse`] and nothing is removed. The
    /// check runs for S under its admission gate, before its led members,
    /// owned Agents, close and store delete, and covers every Session this
    /// delete would remove with it, its led members recursively; their own
    /// deletes need no second check because this one already covered them.
    pub(crate) async fn delete_if_inactive(
        &self,
        id: &str,
    ) -> lacus_agent_runtime::Result<DeleteOutcome> {
        Self::check_session_id(id)?;
        // Acquire delete gates top-down before taking any admission `gate`, so
        // lock ordering is strictly `ancestor.delete_gate -> descendant.delete_gate
        // -> ancestor.gate -> descendant.gate` and no gate is held while waiting
        // on another Session's delete or teardown.
        let root_slot = self.slot(id);
        let _root_delete_gate = Arc::clone(&root_slot.delete_gate).lock_owned().await;
        let mut member_delete_gates: Vec<(String, Arc<SessionSlot>, tokio::sync::OwnedMutexGuard<()>)> =
            Vec::new();
        let mut seen = HashSet::from([id.to_owned()]);
        let (root_gate, locked_members) = loop {
            let mut frontier: Vec<String> = std::iter::once(id.to_owned())
                .chain(member_delete_gates.iter().map(|(member, _, _)| member.clone()))
                .collect();
            while let Some(current) = frontier.pop() {
                if let Some(records) = &self.records {
                    let mut children = records.led_members(&current).await?;
                    children.sort();
                    for member in children {
                        if seen.insert(member.clone()) {
                            Self::check_session_id(&member)?;
                            let member_slot = self.slot(&member);
                            let member_delete_gate =
                                Arc::clone(&member_slot.delete_gate).lock_owned().await;
                            member_delete_gates.push((
                                member.clone(),
                                member_slot,
                                member_delete_gate,
                            ));
                            frontier.push(member);
                        }
                    }
                }
            }
            let root_gate = Arc::clone(&root_slot.gate).lock_owned().await;
            let mut member_gates = Vec::with_capacity(member_delete_gates.len());
            for (member, member_slot, _) in &member_delete_gates {
                let gate = Arc::clone(&member_slot.gate).lock_owned().await;
                member_gates.push((member.clone(), Arc::clone(member_slot), gate));
            }
            let mut discovered_new = false;
            if let Some(records) = &self.records {
                for parent in std::iter::once(id)
                    .chain(member_delete_gates.iter().map(|(member, _, _)| member.as_str()))
                {
                    for child in records.led_members(parent).await? {
                        if !seen.contains(&child) {
                            discovered_new = true;
                            break;
                        }
                    }
                    if discovered_new {
                        break;
                    }
                }
            }
            if !discovered_new {
                break (root_gate, member_gates);
            }
            drop(member_gates);
            drop(root_gate);
        };
        let reason = if let Some(reason) = self.in_use_reason_self(id) {
            Some(reason)
        } else {
            locked_members.iter().find_map(|(member, _, _)| {
                self.in_use_reason_self(member)
                    .map(|reason| format!("its member {member} is in use: {reason}"))
            })
        };
        if let Some(reason) = reason {
            drop(locked_members);
            drop(root_gate);
            drop(member_delete_gates);
            drop(_root_delete_gate);
            drop(root_slot);
            self.directory.inner.lock().expect("agent index").sweep();
            return Ok(DeleteOutcome::InUse(reason));
        }
        // Phase 1: under all held gates, seal every slot and start their
        // session shutdowns, then release all admission gates (keeping all
        // delete gates) before awaiting so member collaboration delivery or
        // SessionTitle cannot deadlock on the leader or member gate.
        let mut members_to_delete = Vec::with_capacity(locked_members.len());
        let mut close_waits = Vec::with_capacity(locked_members.len() + 1);
        for (member, member_slot, member_gate) in locked_members {
            let (had_loaded, close_wait, rollback) =
                self.begin_close_for_delete(&member, &member_slot);
            if let Some(fut) = close_wait {
                close_waits.push((member.clone(), fut));
            }
            members_to_delete.push((member, member_slot, had_loaded, rollback));
            drop(member_gate);
        }
        let (root_had_loaded, root_close_wait, mut root_rollback) =
            self.begin_close_for_delete(id, &root_slot);
        if let Some(fut) = root_close_wait {
            close_waits.push((id.to_owned(), fut));
        }
        drop(root_gate);
        // Phase 2: await all session teardowns without holding any admission gates.
        for (closing_id, fut) in close_waits.into_iter().rev() {
            if let Err(error) = fut.await {
                tracing::error!(%error, session_id = closing_id, "Session cleanup failed before its delete");
            }
        }
        // Phase 3: remove deepest members first, then root.
        for (member, member_slot, had_loaded, mut rollback) in members_to_delete.into_iter().rev() {
            let _gate = member_slot.gate.lock().await;
            self.finish_remove_self_locked(&member, &member_slot, had_loaded)
                .await?;
            if member_slot.closed.load(Ordering::Acquire) {
                rollback.disarm();
            }
        }
        let deleted = {
            let _gate = root_slot.gate.lock().await;
            let deleted = self
                .finish_remove_self_locked(id, &root_slot, root_had_loaded)
                .await?;
            if root_slot.closed.load(Ordering::Acquire) {
                root_rollback.disarm();
            }
            deleted
        };
        drop(root_rollback);
        drop(member_delete_gates);
        drop(_root_delete_gate);
        drop(root_slot);
        self.directory.inner.lock().expect("agent index").sweep();
        Ok(DeleteOutcome::Removed(deleted))
    }

    /// The id names `command-output/<id>`, so only a single path component
    /// can be a Session's (D3); refused before any admission state exists.
    fn check_session_id(id: &str) -> lacus_agent_runtime::Result<()> {
        if !matches!(Path::new(id).components().collect::<Vec<_>>()[..],
            [Component::Normal(name)] if name == id)
        {
            return Err(AgentError::InvalidInput(format!("invalid Session id {id}")));
        }
        Ok(())
    }

    /// Seals a slot under its admission gate and returns any loaded Session's
    /// shutdown future to be awaited after dropping the gate, along with a
    /// rollback guard for unloaded Sessions (S5c D5).
    fn begin_close_for_delete(
        &self,
        id: &str,
        slot: &Arc<SessionSlot>,
    ) -> (
        bool,
        Option<
            std::pin::Pin<
                Box<dyn std::future::Future<Output = lacus_agent_runtime::Result<()>> + Send>,
            >,
        >,
        ClosingRollback,
    ) {
        let was_closed = slot.closed.load(Ordering::Acquire);
        let loaded = self
            .host_by_session(id)
            .and_then(|host| host.agent.get_session(id));
        let is_active_loaded = loaded.as_ref().is_some_and(|session| !session.is_unloading());
        slot.closing.store(true, Ordering::Release);
        let arm_rollback = if is_active_loaded {
            slot.closed.store(true, Ordering::Release);
            false
        } else {
            if !was_closed {
                slot.unloaded_pending.store(true, Ordering::Release);
            }
            !was_closed
        };
        let close_wait = loaded.map(|session| {
            if session.is_closing() {
                session.closed()
            } else {
                session.close()
            }
        });
        (
            is_active_loaded,
            close_wait,
            ClosingRollback::new(Arc::clone(slot), arm_rollback),
        )
    }

    async fn finish_remove_self_locked(
        &self,
        id: &str,
        slot: &Arc<SessionSlot>,
        had_loaded: bool,
    ) -> lacus_agent_runtime::Result<bool> {
        if let Some(records) = &self.records {
            for agent_id in records.owned_agents(id).await? {
                let _ = self.close(&agent_id).await;
                records.delete(&agent_id).await?;
            }
        }
        let stored = match &self.session_store {
            Some(store) => store.delete_session(id).await?,
            None => false,
        };
        let deleted = stored || (self.session_store.is_none() && had_loaded);
        let announce_unloaded = stored && slot.unloaded_pending.swap(false, Ordering::AcqRel);
        let owner = {
            let mut inner = self.directory.inner.lock().expect("agent index");
            let owner = inner.versions.remove(id);
            inner.unavailable_sessions.remove(id);
            if stored || slot.closed.load(Ordering::Acquire) {
                slot.closed.store(true, Ordering::Release);
                slot.deleted.store(true, Ordering::Release);
            }
            owner
        };
        if let Some((agent_id, _)) = &owner {
            let agent_id = agent_id.clone();
            self.release_owned(&agent_id).await;
        }
        if let Some((agent_id, _)) = owner.filter(|_| announce_unloaded) {
            let (_, root) = self
                .loader
                .get()
                .expect("AgentsPlugin apply sets the loader");
            let announcement = Arc::new(UnloadedSessionDeleted {
                agent_id,
                session_id: id.to_owned(),
            });
            if let Err(error) = root.parallel(announcement).await {
                tracing::warn!(%error, session_id = id, "Deletion of an unloaded Session was not announced");
            }
        }
        if deleted && let Some((_, root)) = self.loader.get() {
            let announcement = Arc::new(SessionDeleted {
                session_id: id.to_owned(),
            });
            if let Err(error) = root.parallel(announcement).await {
                tracing::warn!(%error, session_id = id, "Session deletion was not announced");
            }
        }
        Ok(deleted)
    }
    /// Why `id` itself (excluding led members) is in use.
    fn in_use_reason_self(&self, id: &str) -> Option<String> {
        let mut reasons = Vec::new();
        let uses = self.directory.inner.lock().expect("agent index").uses(id);
        if uses > 0 {
            reasons.push(match uses {
                1 => "1 request or subscription is using it".to_owned(),
                uses => format!("{uses} requests or subscriptions are using it"),
            });
        }
        if let Some((_, session)) = self.session(id) {
            match session.in_use() {
                Some(InUse::Held) => reasons.push("a background task holds it".to_owned()),
                Some(InUse::Running) => reasons.push("a turn is running".to_owned()),
                None => {}
            }
        }
        if reasons.is_empty() {
            None
        } else {
            Some(reasons.join(", "))
        }
    }
    /// Whether an Agent has any member Session, loaded or stored. An owned
    /// Agent with none is an incomplete delegation, which no request may
    /// address.
    pub(crate) async fn has_members(&self, agent_id: &str) -> bool {
        if self
            .host(Some(agent_id))
            .is_some_and(|host| !host.agent.sessions().is_empty())
        {
            return true;
        }
        match &self.records {
            Some(records) => records
                .member_sessions(agent_id)
                .await
                .map(|members| !members.is_empty())
                .unwrap_or(false),
            None => false,
        }
    }
    /// An owned Agent with no open member Session closes; its record goes
    /// when no stored member Session keeps it. A public Agent stays loaded.
    pub(crate) async fn release_owned(&self, agent_id: &str) {
        let owned = self.owner(agent_id).is_some_and(|owner| owner.is_some())
            || match &self.records {
                Some(records) => matches!(records.agent_owner(agent_id).await, Ok(Some(_))),
                None => false,
            };
        if !owned {
            return;
        }
        match &self.records {
            Some(records) => {
                if records
                    .member_sessions(agent_id)
                    .await
                    .map(|members| !members.is_empty())
                    .unwrap_or(true)
                {
                    return;
                }
                let _ = self.close(agent_id).await;
                if let Err(error) = records.delete(agent_id).await {
                    tracing::warn!(%error, agent_id, "Owned Agent record was not deleted");
                }
            }
            None if !self.has_open_sessions(agent_id) => {
                let _ = self.close(agent_id).await;
            }
            None => {}
        }
    }
    fn has_open_sessions(&self, agent_id: &str) -> bool {
        self.host(Some(agent_id)).is_some_and(|host| {
            host.agent
                .sessions()
                .iter()
                .any(|session| !session.is_closing())
        })
    }
    /// Removes what a delegation cannot leave behind: an owned Agent with no
    /// member Session, and one whose owner Session is gone with its members.
    async fn remove_unfinished(&self, records: &AgentRecords) {
        let (incomplete, orphaned) = match records.unfinished_owned().await {
            Ok(unfinished) => unfinished,
            Err(error) => {
                tracing::error!(%error, "Unfinished delegations could not be read");
                return;
            }
        };
        for agent_id in incomplete {
            if let Err(error) = records.delete(&agent_id).await {
                tracing::error!(%error, %agent_id, "Incomplete delegation was not removed");
            }
        }
        for agent_id in orphaned {
            let members = records.member_sessions(&agent_id).await.unwrap_or_default();
            if let Some(store) = &self.session_store {
                for member in members {
                    if let Err(error) = store.delete_session(&member).await {
                        tracing::error!(%error, session_id = %member, "Orphaned member Session was not removed");
                    }
                }
            }
            if let Err(error) = records.delete(&agent_id).await {
                tracing::error!(%error, %agent_id, "Orphaned owned Agent was not removed");
            }
        }
    }
    /// `session.fork` ([S5c §6](../../../docs/design/appserver/session-deletion-and-fork.md#6-fork)):
    /// acquires the source, restoring it if needed, and checks the cut as
    /// `session.branch_create` does (at most the published `main` head, the
    /// end of an atomic batch, a context boundary) and as a rest point. The
    /// fork is a prepared creation whose prepare step is SessionStore's fork
    /// transaction; it belongs to the source's Agent and protocol version,
    /// and its `main` opens with `branch/resume`.
    pub(crate) async fn fork(&self, source: &str, at: u64) -> lacus_agent_runtime::Result<Session> {
        let store = self
            .session_store
            .clone()
            .ok_or_else(|| AgentError::InvalidInput("a fork needs the native store".into()))?;
        let usage = self.acquire(source).await?;
        let session = &usage.session;
        if session.config().collaboration_role == CollaborationRole::Member {
            return Err(AgentError::InvalidInput(
                "a member conversation cannot be forked".into(),
            ));
        }
        let checked = async {
            let boundary = lacus_agent_capabilities::history::validate_context_boundary_in(
                session, "main", at,
            )
            .await?;
            let mut rest = RestPoint::default();
            chain_through(session, at, &mut rest).await?;
            Ok::<_, AgentError>((boundary, rest))
        }
        .await;
        if session.is_closing() {
            return Err(AgentError::Closed(source.into()));
        }
        let (boundary, rest) = checked?;
        boundary
            .and_then(|()| rest.check())
            .map_err(AgentError::InvalidInput)?;
        let version = self
            .version_of(source)
            .ok_or_else(|| AgentError::Closed(source.into()))?;
        let config = session.config().clone();
        let source = source.to_owned();
        let (id, prepare) = self.prepared(config.cwd.clone(), move |fork| {
            Box::pin(async move { store.fork_session(&source, &fork, at).await })
        });
        let creation = usage
            .host
            .agent
            .create_prepared_session(id.clone(), config, prepare);
        let fork = self
            .admit(&id, &usage.host.agent_id, version, creation)
            .await?;
        self.ctx
            .get()
            .expect("AgentsPlugin apply sets its context")
            .parallel(SessionRestored {
                agent_id: usage.host.agent_id.clone(),
                session_id: id,
            })
            .await?;
        Ok(fork)
    }
    /// `agent.create`: one more Agent, a peer of every other. A requested
    /// profile comes from outside the process and may only select provided
    /// tools, each once; without one the process default profile applies.
    /// Callers allocate a fresh id before loading so their own
    /// access policy can precede publication in the shared directory.
    pub(crate) async fn create(
        &self,
        id: uuid::Uuid,
        profile: Option<AgentProfile>,
        owner: Option<&str>,
    ) -> Result<Arc<AgentHost>, AgentOpError> {
        let profile = match profile {
            Some(profile) => {
                self.check_profile(&profile)
                    .map_err(|error| AgentOpError::Build(AgentError::Build(error)))?;
                profile
            }
            None => process_default(&self.session_defaults),
        };
        self.load(id.to_string(), false, profile, owner.map(str::to_owned))
            .await
    }
    /// A profile from outside the process lists each tool of its mount list
    /// once. A tool that no part registers is reported when the Session
    /// reads its tools.
    pub fn check_profile(&self, profile: &AgentProfile) -> Result<(), String> {
        let mut seen = BTreeSet::new();
        for tool in profile.tools.iter().flatten() {
            if !seen.insert(tool) {
                return Err(format!("tool {tool} is listed twice"));
            }
        }
        Ok(())
    }
    /// Closes exactly one Agent; other Agents are unaffected. New business
    /// requests fail with agent_unknown from the removal on; closing requests
    /// still locate the Agent until its settlement finishes.
    pub async fn close(&self, agent_id: &str) -> Result<(), AgentOpError> {
        let entry = {
            let mut inner = self.directory.inner.lock().expect("agent index");
            let Some(entry) = inner.agents.remove(agent_id) else {
                return Err(AgentOpError::Unknown(agent_id.to_owned()));
            };
            inner
                .closing
                .insert(agent_id.to_owned(), entry.host.clone());
            entry
        };
        let closed = entry.host.agent.close().await;
        let unloaded = entry.view.shutdown().await;
        self.directory
            .inner
            .lock()
            .expect("agent index")
            .instances
            .remove(agent_id);
        self.directory
            .inner
            .lock()
            .expect("agent index")
            .closing
            .remove(agent_id);
        unloaded.map_err(AgentOpError::Unload)?;
        closed.map_err(AgentOpError::Settle)
    }
    /// Process shutdown phase one: business settlement of every Agent.
    pub async fn settle_all(&self) -> Vec<AgentError> {
        self.stopping.cancel();
        let mut errors = vec![];
        let mut tasks = tokio::task::JoinSet::new();
        for host in self.hosts() {
            let agent = host.agent.clone();
            tasks.spawn(async move { agent.close().await });
        }
        while let Some(joined) = tasks.join_next().await {
            match joined {
                Ok(Err(error)) => errors.push(error),
                Err(error) => errors.push(AgentError::fault(
                    "close",
                    format!("agent close task failed: {error}"),
                )),
                Ok(Ok(())) => {}
            }
        }
        errors
    }

    async fn load(
        &self,
        agent_id: String,
        default: bool,
        profile: AgentProfile,
        owner: Option<String>,
    ) -> Result<Arc<AgentHost>, AgentOpError> {
        let (loader, root) = self
            .loader
            .get()
            .expect("AgentsPlugin apply sets the loader")
            .clone();
        let abandoned = Arc::new(AtomicBool::new(false));
        let spec = AgentSpec {
            builder: self.builder.clone(),
            agent_id: agent_id.clone(),
            default,
            profile,
            owner,
            abandoned: abandoned.clone(),
        };
        let mut creation = tokio::spawn(async move {
            #[cfg(test)]
            tests::creation_held(&spec.agent_id, &root).await;
            loader.create_instance(&root, AGENT_GROUP).with(spec).await
        });
        let instance = match tokio::time::timeout(self.startup_timeout, &mut creation).await {
            Ok(Ok(Ok(instance))) => instance,
            Ok(Ok(Err(error))) => {
                {
                    let mut inner = self.directory.inner.lock().expect("agent index");
                    abandoned.store(true, Ordering::Release);
                    inner.pending.remove(&agent_id);
                }
                return Err(AgentOpError::Build(AgentError::Build(error.to_string())));
            }
            Ok(Err(error)) => {
                {
                    let mut inner = self.directory.inner.lock().expect("agent index");
                    abandoned.store(true, Ordering::Release);
                    inner.pending.remove(&agent_id);
                }
                return Err(AgentOpError::Build(AgentError::fault(
                    "agent creation",
                    error.to_string(),
                )));
            }
            Err(_) => {
                {
                    let mut inner = self.directory.inner.lock().expect("agent index");
                    abandoned.store(true, Ordering::Release);
                    inner.pending.remove(&agent_id);
                }
                tokio::spawn(async move {
                    if let Ok(Ok(instance)) = creation.await {
                        let _ = instance.view.shutdown().await;
                    }
                });
                return Err(AgentOpError::Build(AgentError::Build(format!(
                    "agent {agent_id} initialization timed out"
                ))));
            }
        };
        let view = instance.view;
        self.directory
            .inner
            .lock()
            .expect("agent index")
            .instances
            .insert(agent_id.clone(), view.clone());
        let failed = instance
            .report
            .into_iter()
            .find_map(|(row, result)| match result {
                InstanceResult::Active => None,
                InstanceResult::Failed(error) => Some(match error {
                    rutis_loader::LoaderError::Rejected { error, .. } => AgentError::from(error),
                    error => AgentError::Build(error.to_string()),
                }),
                result => Some(AgentError::Build(format!("{row}: {result:?}"))),
            });
        if let Some(error) = failed {
            self.forget(&agent_id);
            let _ = view.shutdown().await;
            self.directory
                .inner
                .lock()
                .expect("agent index")
                .instances
                .remove(&agent_id);
            return Err(error.into());
        }
        let host = {
            let mut inner = self.directory.inner.lock().expect("agent index");
            inner.pending.remove(&agent_id)
        }
        .ok_or_else(|| {
            AgentOpError::Build(AgentError::Build(format!(
                "agent {agent_id} did not register"
            )))
        })?;
        if let Some(records) = &self.records
            && let Err(error) = records
                .save(&agent_id, &host.profile, default, host.owner.as_deref())
                .await
        {
            self.forget(&agent_id);
            let settled = host.agent.close().await;
            let unloaded = view.shutdown().await;
            self.directory
                .inner
                .lock()
                .expect("agent index")
                .instances
                .remove(&agent_id);
            return Err(AgentOpError::Build(
                AgentError::aggregate(
                    std::iter::once(error)
                        .chain(settled.err())
                        .chain(unloaded.err().map(AgentError::from))
                        .collect(),
                )
                .expect_err("Agent record write failed"),
            ));
        }
        {
            let mut inner = self.directory.inner.lock().expect("agent index");
            inner.unavailable_agents.remove(&agent_id);
            inner.agents.insert(
                agent_id,
                Entry {
                    host: host.clone(),
                    view,
                },
            );
        }
        Ok(host)
    }
    /// Drops an Agent from the directory; see [`AgentDirectory::forget`].
    pub(crate) fn forget(&self, agent_id: &str) {
        self.directory.forget(agent_id);
    }
}

/// Whether a fork whose `main` holds the prefix folded here starts no work
/// when it loads
/// ([S5c §6.2](../../../docs/design/appserver/session-deletion-and-fork.md#62-the-cut)).
/// The reload rules that start work read these facts: Loop and InputQueue
/// start a turn for an open turn's work or for a Queue or Steer input not
/// yet consumed, unless it was applied before the last interrupt or
/// InputQueue deleted it on a withdrawal;
/// BackgroundExec fails a task it finds open, and a task that ended while
/// its generation was not closing posts a wake input that belongs before
/// the cut. This reads only their public facts;
/// a capability whose reload rule comes to start work from other facts
/// adds them here, so a fork keeps starting nothing.
#[derive(Default)]
struct RestPoint {
    turn: bool,
    interrupted_at: u64,
    closing: bool,
    /// Inputs not yet consumed, and the sequence each was applied at.
    inputs: BTreeMap<String, Option<u64>>,
    tasks: BTreeSet<String>,
    wakes: BTreeSet<String>,
}

impl RestPoint {
    /// Folds one page of the prefix.
    fn page(&mut self, events: &[Arc<lacus_agent_types::AgentEvent>]) {
        for event in events {
            self.event(event);
        }
    }
    fn event(&mut self, event: &lacus_agent_types::AgentEvent) {
        use lacus_agent_capabilities::workspace_tools::background::WAKE_RESULT_TAG;
        use lacus_agent_types::{ExecStatus, InputMode, InterruptScope};
        match &event.kind {
            EventKind::TurnStart(_) => self.turn = true,
            EventKind::TurnEnd(_) => self.turn = false,
            EventKind::BranchStart(_) | EventKind::BranchResume(_) => self.closing = false,
            EventKind::StopInterrupt(data) => {
                self.interrupted_at = event.sequence;
                self.closing |= data.scope == InterruptScope::Branch;
            }
            EventKind::InputMessage(data) => {
                if data.effective_mode() != InputMode::Append {
                    self.inputs.insert(event.id.clone(), None);
                }
                if let Some(ended) = event
                    .tags
                    .iter()
                    .flatten()
                    .find_map(|tag| tag.strip_prefix(WAKE_RESULT_TAG))
                {
                    self.wakes.remove(ended);
                }
            }
            EventKind::InputApplied(data) => {
                if let Some(applied) = self.inputs.get_mut(data.input_id.as_str()) {
                    *applied = Some(event.sequence);
                }
            }
            EventKind::InputConsumed(data) => {
                self.inputs.remove(data.input_id.as_str());
            }
            EventKind::InputDeleted(data) => {
                self.inputs.remove(data.input_id.as_str());
            }
            EventKind::ExecStarted(data) => {
                self.tasks.insert(data.task_id.clone());
            }
            EventKind::ExecEnded(data) => {
                self.tasks.remove(data.task_id.as_str());
                if data.status != ExecStatus::Cancelled && !self.closing {
                    self.wakes.insert(event.id.clone());
                }
            }
            _ => {}
        }
    }
    fn check(&self) -> Result<(), String> {
        let cause = if self.turn {
            "a turn is open"
        } else if self
            .inputs
            .values()
            .any(|applied| applied.is_none_or(|sequence| sequence > self.interrupted_at))
        {
            "an input is waiting to be consumed"
        } else if !self.tasks.is_empty() {
            "a background task is running"
        } else if !self.wakes.is_empty() {
            "a background task has not woken the branch"
        } else {
            return Ok(());
        };
        Err(format!("the fork position is not a rest point: {cause}"))
    }
}

/// Owns every Agent subtree: the process assembly entry.
pub(crate) struct AgentsPlugin {
    builder: AgentBuilder,
    config: Arc<ServerConfig>,
    /// The process root: top-level loader instances are created from it.
    root: Ctx,
    /// Native storage only with a database.
    stored: Option<(Key<SessionStore>, Key<SqliteStorage>)>,
    /// Settings only with local execution.
    settings: Option<Key<SettingsService>>,
    loader: Key<Loader>,
    directory: Key<AgentDirectory>,
    parts: Key<lacus_agent_runtime::PartRegistry>,
}
impl AgentsPlugin {
    pub fn new(
        names: &Names<'_>,
        builder: AgentBuilder,
        config: Arc<ServerConfig>,
        root: Ctx,
    ) -> rutis::Result<Self> {
        Ok(Self {
            stored: config
                .database_path
                .is_some()
                .then(|| Ok::<_, Error>((names.key()?, names.key()?)))
                .transpose()?,
            settings: config
                .local_execution()
                .then(|| names.key::<SettingsService>())
                .transpose()?,
            loader: names.key()?,
            directory: names.key()?,
            parts: names.key()?,
            builder,
            config,
            root,
        })
    }
}
impl DynPlugin for AgentsPlugin {
    fn name(&self) -> &str {
        "Agents"
    }
    fn injects(&self) -> Vec<TypeKey> {
        let mut injects = Vec::new();
        if let Some((store, storage)) = &self.stored {
            injects.push(store.erase());
            injects.push(storage.erase());
        }
        if let Some(settings) = &self.settings {
            injects.push(settings.erase());
        }
        injects.push(self.loader.erase());
        injects.push(self.directory.erase());
        injects.push(self.parts.erase());
        injects
    }
    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        Box::pin(async move {
            let stored = match &self.stored {
                Some((store, storage)) => Some((ctx.require_at(store)?, ctx.require_at(storage)?)),
                None => None,
            };
            let settings = match &self.settings {
                Some(settings) => Some(ctx.require_at(settings)?),
                None => None,
            };
            let loader = ctx.require_at(&self.loader)?;
            let directory = ctx.require_at(&self.directory)?;
            let parts = ctx.require_at(&self.parts)?;
            let session_settings = settings.clone();
            parts.register(
                ctx,
                lacus_agent_runtime::PartScope::Session,
                "AgentsSession",
                move |mount| {
                    Ok(Some(Box::new(configuration::AgentsSessionPlugin::new(
                        mount.names,
                        session_settings.clone(),
                    )?) as Box<dyn DynPlugin>))
                },
            )?;
            let mut builder = self.builder.clone();
            let (records, session_store) = match stored {
                Some((store, storage)) => {
                    builder.timeline_store(store.timeline_store());
                    (Some(Arc::new(AgentRecords(storage))), Some(store))
                }
                None => (None, None),
            };
            let default_id = match &records {
                Some(records) => records
                    .agents()
                    .await?
                    .into_iter()
                    .find(|record| record.default)
                    .map(|record| record.id),
                None => None,
            }
            .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
            let _ = directory.default_agent_id.set(default_id);
            let index = AgentIndex {
                directory,
                builder,
                session_defaults: self.config.session_defaults.clone(),
                ctx: OnceLock::from(ctx.clone()),
                loader: OnceLock::from(((*loader).clone(), self.root.clone())),
                startup_timeout: self.config.startup_timeout,
                records,
                session_store,
                settings,
                selects_models: self.config.protected_profile(),
                stopping: CancellationToken::new(),
                #[cfg(feature = "testing")]
                idle_admitted: Arc::new(tokio::sync::Notify::new()),
            };
            let index = Arc::new(index);
            let cleanup = index.clone();
            ctx.effect(move || async move {
                cleanup.stopping.cancel();
                Ok(())
            })?;
            if self.config.session_execution {
                index.install_default().await.map_err(|error| {
                    rutis::Error::from(ErrorKind::PluginFailed(
                        format!("default Agent failed: {error}").into(),
                    ))
                })?;
            }
            ctx.provide_as::<AgentIndex>(index.clone())?;
            if index.session_store.is_some() {
                let grace = self.config.idle_unload_after;
                ctx.effect(move || {
                    let stopping = index.stopping.clone();
                    let pass = tokio::spawn(async move {
                        let mut marks = HashMap::new();
                        loop {
                            tokio::select! {
                                _ = index.stopping.cancelled() => return,
                                _ = tokio::time::sleep(grace) => {}
                            }
                            index.unload_idle(&mut marks).await;
                        }
                    });
                    async move {
                        stopping.cancel();
                        pass.await.map_err(|error| {
                            rutis::Error::from(ErrorKind::PluginFailed(
                                format!("idle unload pass failed: {error}").into(),
                            ))
                        })
                    }
                })?;
            }
            Ok(Effect::Done)
        })
    }
}

/// The loader row of the Agent group: each Agent is its plugin and its
/// Sessions (`session_row`), with the builder's process values.
pub(crate) fn group_row(
    builder: &AgentBuilder,
    session_row: serde_json::Value,
) -> serde_json::Value {
    builder.agent_row([
        serde_json::json!({ "id": "AgentScope", "name": "AgentScope" }),
        session_row,
    ])
}

/// What an Agent instance is created with.
struct AgentSpec {
    builder: AgentBuilder,
    agent_id: String,
    default: bool,
    profile: AgentProfile,
    owner: Option<String>,
    abandoned: Arc<AtomicBool>,
}

/// Registers the module of the Agent instance's plugin.
pub(crate) fn register(builtins: &mut Modules) {
    builtins
        .builtins
        .register_with("AgentScope", |build: &Build, _: &NoConfig| {
            let spec = build.value::<AgentSpec>().ok_or_else(|| {
                rutis::Error::from(ErrorKind::PluginFailed(
                    "Agent created without its specification".into(),
                ))
            })?;
            Ok(AgentScopePlugin(spec))
        });
}

/// One Agent: the plugin of its loader instance. Its Sessions are instances
/// created beside it; it owns their protocol identity. It depends only on the
/// directory and the loader, which do not reload, so it unloads only when its
/// Agent is closed or the process stops; both settle the Sessions first. Its
/// own cleanup repeats that settlement idempotently; effects unload in
/// reverse order.
struct AgentScopePlugin(Arc<AgentSpec>);
impl Plugin for AgentScopePlugin {
    type Deps = (Arc<AgentDirectory>, Arc<Loader>);
    fn name(&self) -> &str {
        "AgentScope"
    }
    async fn apply(&self, ctx: &Ctx, (directory, loader): Self::Deps) -> rutis::Result {
        let spec = &self.0;
        let slot = Arc::new(Mutex::new(None));
        let sessions = ctx.plugin(Sessions(slot.clone()));
        (&sessions).await.map_err(|error| {
            rutis::Error::from(ErrorKind::PluginFailed(
                format!("Session host failed: {error}").into(),
            ))
        })?;
        let sessions = match (sessions.state().state, slot.lock().unwrap().take()) {
            (FiberState::Active, Some(sessions)) => sessions,
            (state, _) => {
                return Err(rutis::Error::from(ErrorKind::PluginFailed(
                    format!("Session host is {state:?}").into(),
                )));
            }
        };
        let host = Arc::new(AgentHost {
            agent: spec.builder.build((*loader).clone(), ctx),
            agent_id: spec.agent_id.clone(),
            default: spec.default,
            profile: spec.profile.clone(),
            owner: spec.owner.clone(),
            ctx: sessions,
        });
        let owner = host.clone();
        let unloading = directory.clone();
        ctx.effect(move || async move {
            unloading.forget_host(&owner);
            owner.agent.close().await.map_err(Into::into)
        })?;
        directory.register(host, &spec.abandoned);
        Ok(())
    }
}

/// Host of the listeners on one Agent's Sessions. A child of the Agent
/// plugin registered before its settlement, it unloads after the Sessions
/// closed.
struct Sessions(Arc<Mutex<Option<Ctx>>>);
impl Plugin for Sessions {
    type Deps = ();
    fn name(&self) -> &str {
        "Sessions"
    }
    async fn apply(&self, ctx: &Ctx, (): Self::Deps) -> rutis::Result {
        *self.0.lock().unwrap() = Some(ctx.clone());
        Ok(())
    }
}

#[cfg(test)]
mod tests;
