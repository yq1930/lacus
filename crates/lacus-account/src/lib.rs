//! LacusAccount: the Lacus account provider (`lacus-account`). A user signs in
//! on the Lacus account service's login page, with an emailed code, through
//! the device flow; the provider owns the `lacusAccount` record in
//! `auth.json`, rotates its tokens and reports the account's identity and
//! usage. While an account is signed in, it also sends the token count of
//! each model call to the service (see [`usage`]). It serves no models, so its
//! catalog is empty. `lacus` installs it through [`row`] when built with
//! `LACUS_ACCOUNT_URL`.
mod service;
mod store;
mod usage;

use lacus_agent_capabilities::file_storage::FileStorage;
use lacus_agent_runtime::{Names, PartRegistry, PartScope, register_part};
use lacus_app_server::managed_provider::{
    AccountSnapshot, CredentialLease, ManagedCatalog, ManagedError, ManagedFuture, ManagedProvider,
    ManagedProviderRow, ProviderDescriptor, WebSearchRequest, WebSearchResponse,
    management::{
        BrowserLogin, BrowserLoginBegin, DeviceLogin, LoginBegin, LoginState,
        ManagedBrowserLoginComplete, ManagedLoginAttempt, Usage,
    },
};
use reqwest::Client;
use rutis::Ctx;
use rutis::host::{BoxFuture, CtxHost, DynPlugin, Effect, ErrorKind, Key, TypeKey};
use service::{Poll, Service};
use std::{
    collections::HashMap,
    future::Future,
    sync::{Arc, Mutex},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use store::Store;
use tokio_util::{sync::CancellationToken, task::TaskTracker};
use url::Url;
use usage::{Reporter, UsagePart};
use uuid::Uuid;

pub const PROVIDER_ID: &str = "lacus-account";
const DISPLAY_NAME: &str = "Lacus 账户";
/// Polling backs off by this much each time the service asks to slow down.
const SLOW_DOWN_SECS: u64 = 2;

type Result<T> = std::result::Result<T, ManagedError>;

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_millis() as u64)
}

fn input(provider: &str) -> Result<()> {
    if provider == PROVIDER_ID {
        Ok(())
    } else {
        Err(ManagedError::InvalidInput)
    }
}

/// A device login in progress. A settled one stays queryable until its deadline.
struct Attempt {
    status: LoginState,
    expires_at: u64,
    cancel: CancellationToken,
}

struct Inner {
    service: Service,
    store: Store,
    reporter: Arc<Reporter>,
    closed: Mutex<bool>,
    tasks: TaskTracker,
    attempts: Mutex<HashMap<String, Attempt>>,
}

pub struct LacusAccount(Arc<Inner>);

impl LacusAccount {
    /// Runs an accepted operation as owned work: a caller dropping the
    /// returned future never abandons it, and disposal joins it.
    fn owned<T, F>(&self, operation: impl FnOnce(Arc<Inner>) -> F) -> ManagedFuture<T>
    where
        T: Send + 'static,
        F: Future<Output = Result<T>> + Send + 'static,
    {
        let task = {
            let closed = self.0.closed.lock().unwrap();
            if *closed {
                return Box::pin(std::future::ready(Err(ManagedError::ServiceReloading)));
            }
            self.0.tasks.spawn(operation(self.0.clone()))
        };
        Box::pin(async move { task.await.unwrap_or(Err(ManagedError::StorageError)) })
    }

    async fn close(&self) {
        self.quiesce().await;
        self.0.tasks.close();
        self.0.tasks.wait().await;
        self.0.attempts.lock().unwrap().clear();
    }
}

impl Inner {
    fn settle(&self, id: &str, status: LoginState) {
        if let Some(attempt) = self.attempts.lock().unwrap().get_mut(id)
            && matches!(attempt.status, LoginState::Pending)
        {
            attempt.status = status;
        }
    }

    async fn begin_device(self: Arc<Self>, login: LoginBegin) -> Result<DeviceLogin> {
        input(&login.provider_id)?;
        let authorization = self.service.authorize(&self.store.stopping).await?;
        let expires_at = now().saturating_add(
            authorization
                .expires_in
                .min(store::MAX_EXPIRES_IN_SECS)
                .saturating_mul(1000),
        );
        let id = Uuid::new_v4().to_string();
        let cancel = CancellationToken::new();
        {
            let closed = self.closed.lock().unwrap();
            if *closed {
                return Err(ManagedError::ServiceReloading);
            }
            let mut attempts = self.attempts.lock().unwrap();
            let time = now();
            attempts.retain(|_, a| a.expires_at > time || matches!(a.status, LoginState::Pending));
            attempts.insert(
                id.clone(),
                Attempt {
                    status: LoginState::Pending,
                    expires_at,
                    cancel: cancel.clone(),
                },
            );
            drop(attempts);
            let poll = self.clone().poll(
                id.clone(),
                authorization.device_code,
                authorization.interval,
                expires_at,
                cancel,
            );
            self.tasks.spawn(poll);
        }
        Ok(DeviceLogin {
            attempt_id: id,
            verification_uri: authorization.verification_uri,
            verification_uri_complete: Some(authorization.verification_uri_complete),
            user_code: authorization.user_code,
            expires_at,
        })
    }

    /// Polls the service until the attempt is authorized, expires or is
    /// cancelled, then settles the attempt.
    async fn poll(
        self: Arc<Self>,
        id: String,
        device_code: String,
        mut interval: u64,
        expires_at: u64,
        cancel: CancellationToken,
    ) {
        let status = loop {
            let wait = (interval * 1000).min(expires_at.saturating_sub(now()).max(1));
            let cancelled = tokio::select! {
                _ = cancel.cancelled() => true,
                _ = tokio::time::sleep(Duration::from_millis(wait)) => false,
            };
            if cancelled || now() >= expires_at {
                break if now() >= expires_at {
                    LoginState::Expired
                } else {
                    LoginState::Cancelled
                };
            }
            match self.service.poll(&device_code, &cancel).await {
                Ok(Poll::Pending) | Err(ManagedError::Transient) => {}
                Ok(Poll::SlowDown) => interval += SLOW_DOWN_SECS,
                Ok(Poll::Expired) => break LoginState::Expired,
                Ok(Poll::Granted(grant)) => {
                    if cancel.is_cancelled() {
                        break LoginState::Cancelled;
                    }
                    break match self.store.sign_in(grant).await {
                        Ok(account) => LoginState::Completed { account },
                        Err(_) => LoginState::Failed {
                            error: "lacus_store_error".into(),
                        },
                    };
                }
                Err(ManagedError::ServiceReloading) => break LoginState::Cancelled,
                Ok(Poll::Rejected) | Err(_) => {
                    break LoginState::Failed {
                        error: "lacus_device_error".into(),
                    };
                }
            }
        };
        self.settle(&id, status);
    }

    fn cancel_all(&self) {
        let mut attempts = self.attempts.lock().unwrap();
        for attempt in attempts.values_mut() {
            attempt.cancel.cancel();
            if matches!(attempt.status, LoginState::Pending) {
                attempt.status = LoginState::Cancelled;
            }
        }
    }

    async fn logout(self: Arc<Self>, provider: String) -> Result<AccountSnapshot> {
        input(&provider)?;
        self.cancel_all();
        let (account, token) = self.store.sign_out().await?;
        if let Some(token) = token {
            let _ = self.service.logout(&token, &self.store.stopping).await;
        }
        Ok(account)
    }

    /// The service ending a session early (a sign-out elsewhere, an expired
    /// refresh token) shows as a rejected access token: one forced refresh
    /// either recovers it or signs the account out.
    async fn usage(self: Arc<Self>, provider: String) -> Result<Usage> {
        input(&provider)?;
        let access = self.store.access_token(&self.service, false).await?;
        if let Some(usage) = self
            .service
            .usage(&access.token, &self.store.stopping)
            .await?
        {
            return Ok(usage);
        }
        let access = self.store.access_token(&self.service, true).await?;
        self.service
            .usage(&access.token, &self.store.stopping)
            .await?
            .ok_or(ManagedError::RefreshRejected)
    }
}

impl ManagedProvider for LacusAccount {
    fn providers(&self) -> Vec<ProviderDescriptor> {
        vec![ProviderDescriptor {
            provider_id: PROVIDER_ID.into(),
            display_name: DISPLAY_NAME.into(),
            login_methods: vec!["device".into()],
            default_directory: None,
        }]
    }
    fn status(&self, provider: &str) -> ManagedFuture<AccountSnapshot> {
        let provider = provider.to_owned();
        self.owned(|inner| async move {
            input(&provider)?;
            inner.store.status().await
        })
    }
    fn recover(&self, provider: &str) -> ManagedFuture<AccountSnapshot> {
        self.status(provider)
    }
    fn begin_browser(&self, _login: BrowserLoginBegin) -> ManagedFuture<BrowserLogin> {
        Box::pin(async { Err(ManagedError::InvalidInput) })
    }
    fn complete_browser(
        &self,
        _login: ManagedBrowserLoginComplete,
    ) -> ManagedFuture<AccountSnapshot> {
        Box::pin(async { Err(ManagedError::InvalidInput) })
    }
    fn begin_device(&self, login: LoginBegin) -> ManagedFuture<DeviceLogin> {
        self.owned(|inner| inner.begin_device(login))
    }
    fn attempt_status(&self, attempt: &ManagedLoginAttempt) -> Result<LoginState> {
        input(&attempt.provider_id)?;
        self.0
            .attempts
            .lock()
            .unwrap()
            .get(&attempt.attempt_id)
            .map(|attempt| attempt.status.clone())
            .ok_or(ManagedError::AttemptNotFound)
    }
    fn cancel_attempt(&self, attempt: ManagedLoginAttempt) -> ManagedFuture<()> {
        self.owned(|inner| async move {
            input(&attempt.provider_id)?;
            let mut attempts = inner.attempts.lock().unwrap();
            let found = attempts
                .get_mut(&attempt.attempt_id)
                .ok_or(ManagedError::AttemptNotFound)?;
            found.cancel.cancel();
            if matches!(found.status, LoginState::Pending) {
                found.status = LoginState::Cancelled;
            }
            Ok(())
        })
    }
    fn logout(&self, provider: &str) -> ManagedFuture<AccountSnapshot> {
        let provider = provider.to_owned();
        self.owned(|inner| inner.logout(provider))
    }
    fn usage(&self, provider: &str) -> ManagedFuture<Usage> {
        let provider = provider.to_owned();
        self.owned(|inner| inner.usage(provider))
    }
    fn web_search(
        &self,
        _request: WebSearchRequest,
        _cancel: CancellationToken,
    ) -> ManagedFuture<WebSearchResponse> {
        Box::pin(async { Err(ManagedError::ConfigError) })
    }
    fn catalog(&self, provider: &str) -> ManagedFuture<ManagedCatalog> {
        let provider = provider.to_owned();
        self.owned(|inner| async move {
            input(&provider)?;
            Ok(ManagedCatalog {
                account: inner.store.status().await?,
                models: Vec::new(),
            })
        })
    }
    fn credential(&self, _provider: &str, _model: &str) -> ManagedFuture<CredentialLease> {
        Box::pin(async { Err(ManagedError::UnknownModel) })
    }
    fn recover_rejected(&self, _lease: &CredentialLease) -> ManagedFuture<CredentialLease> {
        Box::pin(async { Err(ManagedError::LeaseNotFound) })
    }
    fn finish_rejected(&self, _lease: &CredentialLease) -> ManagedFuture<()> {
        Box::pin(async { Ok(()) })
    }
    fn quiesce(&self) -> BoxFuture<'static, ()> {
        *self.0.closed.lock().unwrap() = true;
        self.0.cancel_all();
        self.0.reporter.stop();
        self.0.store.quiesce();
        Box::pin(std::future::ready(()))
    }
}

/// Provides the Lacus account service under the product home's file root,
/// and mounts the usage part on every branch.
pub struct LacusAccountPlugin {
    root: usize,
    base: Url,
    files: Key<FileStorage>,
    parts: Key<PartRegistry>,
}

impl LacusAccountPlugin {
    pub fn new(names: &Names<'_>, root: usize, base: Url) -> rutis::Result<Self> {
        Ok(Self {
            root,
            base,
            files: names.key()?,
            parts: names.key()?,
        })
    }
}

/// The account service's base URL, normalized so endpoint paths join beneath it.
///
/// # Errors
/// Returns the reason when `url` is not an http(s) URL with a host.
pub fn service_url(url: &str) -> std::result::Result<Url, String> {
    let mut base = Url::parse(url).map_err(|error| format!("invalid URL {url}: {error}"))?;
    if !matches!(base.scheme(), "http" | "https") || !base.has_host() {
        return Err(format!("{url} is not an http(s) URL"));
    }
    base.set_query(None);
    base.set_fragment(None);
    if !base.path().ends_with('/') {
        let path = format!("{}/", base.path());
        base.set_path(&path);
    }
    Ok(base)
}

/// The App Server row that installs LacusAccount under the product root.
pub fn row(base: Url) -> ManagedProviderRow {
    ManagedProviderRow(Arc::new(move |builtins, root| {
        let base = base.clone();
        register_part(builtins, &lacus_app_server::catalog(), move |names| {
            Ok(Box::new(LacusAccountPlugin::new(
                names,
                root,
                base.clone(),
            )?))
        })
        .expect("LacusAccount dependencies")
    }))
}

impl DynPlugin for LacusAccountPlugin {
    fn name(&self) -> &str {
        "LacusAccount"
    }
    fn injects(&self) -> Vec<TypeKey> {
        vec![self.files.erase(), self.parts.erase()]
    }
    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        Box::pin(async move {
            let files = ctx.require_at(&self.files)?;
            let parts = ctx.require_at(&self.parts)?;
            let client = Client::builder()
                .timeout(Duration::from_secs(15))
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .map_err(|e| rutis::Error::from(ErrorKind::PluginFailed(e.to_string().into())))?;
            let issuer = self.base.as_str().trim_end_matches('/').to_owned();
            let reporter = Arc::new(Reporter::new());
            let service = Arc::new(LacusAccount(Arc::new(Inner {
                service: Service::new(client, self.base.clone()),
                store: Store::new(files, self.root, issuer),
                reporter: reporter.clone(),
                closed: Mutex::new(false),
                tasks: TaskTracker::new(),
                attempts: Mutex::new(HashMap::new()),
            })));
            let closing = service.clone();
            ctx.effect(move || async move {
                closing.close().await;
                Ok(())
            })?;
            let reporting = service.0.clone();
            service.0.tasks.spawn(async move {
                reporting
                    .reporter
                    .run(&reporting.service, &reporting.store)
                    .await;
            });
            ctx.provide_as::<dyn ManagedProvider>(service)?;
            parts.register(ctx, PartScope::Branch, usage::PART, move |mount| {
                Ok(Some(
                    Box::new(UsagePart::new(mount.names, reporter.clone())?) as Box<dyn DynPlugin>,
                ))
            })?;
            Ok(Effect::Done)
        })
    }
}
