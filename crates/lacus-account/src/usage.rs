//! Usage reports: the token count of each model call made while an account is
//! signed in, sent to the account service, which totals them for the account
//! page. Only counts leave the machine: a hash of the call's fact id, when the
//! call was made and its tokens; nothing of the conversation.
//!
//! [`UsagePart`] is mounted on every branch and hands each new `model/usage`
//! fact to the process's [`Reporter`]. The reporter stamps the call with the
//! signed-in account, keeps it in `lacus-usage.json` until the service has it
//! and sends the calls in batches.
use crate::{
    Result, now,
    service::Service,
    store::{Store, file_error, private_permissions},
};
use lacus_agent_capabilities::file_storage::{FileLease, FileStorageError};
use lacus_agent_runtime::{Dispatcher, Names};
use lacus_agent_types::{AgentEvent, EventKind, Usage};
use lacus_app_server::managed_provider::ManagedError;
use rutis::Ctx;
use rutis::host::{BoxFuture, CtxHost, DynPlugin, Effect, Key, TypeKey};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::HashSet,
    io,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{sync::Notify, time::Instant};
use tokio_util::sync::CancellationToken;

pub(crate) const PART: &str = "LacusUsage";
const OUTBOX_FILE: &str = "lacus-usage.json";
/// The service takes at most this many calls a request.
const BATCH: usize = 200;
/// The account page's longest window is 7 days; older calls no longer count.
const KEEP_MS: u64 = 7 * 24 * 60 * 60 * 1000;
/// Unsent calls kept at most; the oldest go first.
const KEEP_CALLS: usize = 5000;
/// The service refuses a call above this many tokens.
const TOKENS_MAX: f64 = 100_000_000.0;
/// A failed round is tried again after this long, doubling up to the maximum.
const RETRY_MIN: Duration = Duration::from_secs(30);
const RETRY_MAX: Duration = Duration::from_secs(15 * 60);

/// One model call as the service counts it.
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Call {
    /// A hash of the call's fact id, so the same call counts once.
    id: String,
    /// When the call was made, in Unix milliseconds.
    at: u64,
    tokens: u64,
}

/// An unsent call and the account that was signed in when it was made.
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Unsent {
    subject: String,
    call: Call,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Outbox {
    schema_version: u32,
    unsent: Vec<Unsent>,
}

/// One locked `lacus-usage.json`, oldest call first.
struct OutboxFile {
    lease: FileLease,
    unsent: Vec<Unsent>,
}

impl OutboxFile {
    /// A missing or unreadable file holds no calls.
    async fn open(store: &Store) -> Result<Self> {
        let mut lease = store.lock(OUTBOX_FILE).await?;
        let unsent = match lease.read(&store.stopping).await {
            Ok(bytes) => serde_json::from_slice::<Outbox>(&bytes)
                .ok()
                .filter(|outbox| outbox.schema_version == 1)
                .map(|outbox| outbox.unsent)
                .unwrap_or_default(),
            Err(FileStorageError::Io(error)) if error.kind() == io::ErrorKind::NotFound => {
                Vec::new()
            }
            Err(error) => return Err(file_error(error)),
        };
        Ok(Self { lease, unsent })
    }

    /// The account's oldest unsent calls, a batch at most.
    fn batch(&self, subject: &str) -> Vec<Call> {
        self.unsent
            .iter()
            .filter(|unsent| unsent.subject == subject)
            .take(BATCH)
            .map(|unsent| unsent.call.clone())
            .collect()
    }

    /// Writes the calls back, without those too old to count or over the cap.
    async fn commit(mut self, cancel: &CancellationToken) -> Result<()> {
        let since = now().saturating_sub(KEEP_MS);
        self.unsent.retain(|unsent| unsent.call.at > since);
        let excess = self.unsent.len().saturating_sub(KEEP_CALLS);
        self.unsent.drain(..excess);
        let outbox = Outbox {
            schema_version: 1,
            unsent: self.unsent,
        };
        let mut bytes = serde_json::to_vec(&outbox).map_err(|_| ManagedError::InvalidStore)?;
        bytes.push(b'\n');
        self.lease
            .replace(bytes, private_permissions(), cancel)
            .await
            .map_err(file_error)
    }
}

/// Owned by the process and fed by every branch's [`UsagePart`]: moves new
/// calls into the outbox and sends the outbox to the account service.
pub(crate) struct Reporter {
    /// Calls not yet in the outbox.
    fresh: Mutex<Vec<Call>>,
    wake: Notify,
    stopping: CancellationToken,
}

impl Reporter {
    pub fn new() -> Self {
        Self {
            fresh: Mutex::new(Vec::new()),
            wake: Notify::new(),
            stopping: CancellationToken::new(),
        }
    }

    /// Takes a new `model/usage` fact; [`Self::run`] does the rest.
    fn record(&self, event: &AgentEvent) {
        let EventKind::ModelUsage(data) = &event.kind else {
            return;
        };
        let tokens = tokens(&data.usage);
        if tokens == 0 {
            return;
        }
        self.fresh.lock().unwrap().push(Call {
            id: call_id(&event.id),
            at: event.create_at,
            tokens,
        });
        self.wake.notify_one();
    }

    pub fn stop(&self) {
        self.stopping.cancel();
    }

    /// Runs until stopped. It sends what earlier runs left at once, then
    /// works each time a call comes in; after a failure it tries again later,
    /// waiting longer each time.
    pub async fn run(&self, service: &Service, store: &Store) {
        let mut delay = RETRY_MIN;
        let mut retry_at = None;
        loop {
            let due = retry_at.is_none_or(|at| at <= Instant::now());
            match self.round(service, store, due).await {
                Ok(()) if due => {
                    retry_at = None;
                    delay = RETRY_MIN;
                }
                Ok(()) => {}
                Err(ManagedError::ServiceReloading) => return,
                Err(_) => {
                    retry_at = Some(Instant::now() + delay);
                    delay = (delay * 2).min(RETRY_MAX);
                }
            }
            tokio::select! {
                _ = self.stopping.cancelled() => return,
                _ = self.wake.notified() => {}
                _ = until(retry_at) => {}
            }
        }
    }

    /// Stores the new calls, and sends the outbox when `send` is set: while
    /// waiting to try again after a failure, calls are only stored.
    async fn round(&self, service: &Service, store: &Store, send: bool) -> Result<()> {
        self.flush(store).await?;
        if send {
            self.send(service, store).await
        } else {
            Ok(())
        }
    }

    /// Moves the new calls into the outbox, stamped with the signed-in
    /// account. Calls made while nobody is signed in belong to no account and
    /// are dropped; calls that could not be stored wait for the next round.
    async fn flush(&self, store: &Store) -> Result<()> {
        let fresh = std::mem::take(&mut *self.fresh.lock().unwrap());
        if fresh.is_empty() {
            return Ok(());
        }
        let stored = async {
            let Some(subject) = store.subject().await? else {
                return Ok(());
            };
            let mut file = OutboxFile::open(store).await?;
            file.unsent.extend(fresh.iter().map(|call| Unsent {
                subject: subject.clone(),
                call: call.clone(),
            }));
            file.commit(&store.stopping).await
        }
        .await;
        if stored.is_err() {
            let mut kept = self.fresh.lock().unwrap();
            kept.splice(0..0, fresh);
            let excess = kept.len().saturating_sub(KEEP_CALLS);
            kept.drain(..excess);
        }
        stored
    }

    /// Sends the signed-in account's unsent calls, a batch at a time. A
    /// rejected access token is refreshed once; a refresh the service rejects
    /// signs the account out, and its calls wait for its next sign-in.
    async fn send(&self, service: &Service, store: &Store) -> Result<()> {
        let mut force = false;
        loop {
            let Some(subject) = store.subject().await? else {
                return Ok(());
            };
            let batch = OutboxFile::open(store).await?.batch(&subject);
            if batch.is_empty() {
                return Ok(());
            }
            let access = match store.access_token(service, force).await {
                Err(ManagedError::TokenMissing | ManagedError::RefreshRejected) => return Ok(()),
                access => access?,
            };
            // Another account signed in meanwhile: start over with its calls.
            if access.subject != subject {
                continue;
            }
            if !service
                .report(&access.token, &batch, &self.stopping)
                .await?
            {
                if force {
                    return Err(ManagedError::RefreshRejected);
                }
                force = true;
                continue;
            }
            force = false;
            let sent: HashSet<&str> = batch.iter().map(|call| call.id.as_str()).collect();
            let mut file = OutboxFile::open(store).await?;
            file.unsent.retain(|unsent| {
                unsent.subject != subject || !sent.contains(unsent.call.id.as_str())
            });
            file.commit(&store.stopping).await?;
        }
    }
}

/// Resolves at `at`, or never without one.
async fn until(at: Option<Instant>) {
    match at {
        Some(at) => tokio::time::sleep_until(at).await,
        None => std::future::pending().await,
    }
}

/// The call's total; a provider that reports no total gets the sum of its
/// parts. A count over the service's limit is capped, so one odd value cannot
/// get a whole batch refused.
fn tokens(usage: &Usage) -> u64 {
    let total = if usage.total_tokens > 0.0 {
        usage.total_tokens
    } else {
        usage.prompt_tokens + usage.completion_tokens
    };
    total.round().clamp(0.0, TOKENS_MAX) as u64
}

/// 64 hex digits, as the service takes. A fact's id names one model call, and
/// a forked Session's copy of the fact keeps it.
fn call_id(fact_id: &str) -> String {
    Sha256::digest(fact_id.as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// Mounted on every branch: hands each new `model/usage` fact to the
/// reporter. Facts the branch already holds when it mounts are left alone:
/// they were made before, maybe with nobody signed in, and a forked Session's
/// copies were counted where they were made.
pub(crate) struct UsagePart {
    reporter: Arc<Reporter>,
    dispatcher: Key<Dispatcher>,
}

impl UsagePart {
    pub fn new(names: &Names<'_>, reporter: Arc<Reporter>) -> rutis::Result<Self> {
        Ok(Self {
            reporter,
            dispatcher: names.key()?,
        })
    }
}

impl DynPlugin for UsagePart {
    fn name(&self) -> &str {
        PART
    }
    fn injects(&self) -> Vec<TypeKey> {
        vec![self.dispatcher.erase()]
    }
    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        Box::pin(async move {
            let dispatcher = ctx.require_at(&self.dispatcher)?;
            let head = dispatcher.clone();
            let reporter = self.reporter.clone();
            dispatcher
                .consume(
                    ctx,
                    PART.into(),
                    vec!["model/usage".into()],
                    // Nothing to rebuild: live delivery starts after the head.
                    Arc::new(move || {
                        let through = head.committed();
                        Box::pin(async move { Ok(through) })
                    }),
                    Arc::new(move |event| {
                        reporter.record(&event);
                        Box::pin(async { Ok(()) })
                    }),
                )
                .await?;
            Ok(Effect::Done)
        })
    }
}
