//! The `lacusAccount` root field of `auth.json`: the account's session. Other
//! root fields belong to their owners and are preserved as JSON values. Every
//! write holds the file's lease, so the daemon and a CLI process never rotate
//! the same refresh token twice.
use crate::{
    Result, now,
    service::{Grant, Service},
};
use lacus_agent_capabilities::file_storage::{FileLease, FileStorage, FileStorageError};
use lacus_app_server::managed_provider::{AccountSnapshot, AccountView, ManagedError};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::{io, sync::Arc, time::Duration};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

const AUTH_FILE: &str = "auth.json";
const REFRESH_LOCK_FILE: &str = "auth.lacusAccount.refresh";
const FIELD: &str = "lacusAccount";
/// An access token this close to its expiry is refreshed before use.
const FRESH_MS: u64 = 60_000;

#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Record {
    schema_version: u32,
    credential_epoch: String,
    generation: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    session: Option<Session>,
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Session {
    /// The account service the session belongs to; a build pointing at
    /// another service treats the record as signed out.
    issuer: String,
    subject: String,
    name: String,
    access_token: String,
    refresh_token: String,
    access_expires_at: u64,
}

impl Record {
    fn signed_out() -> Self {
        Self {
            schema_version: 1,
            credential_epoch: Uuid::new_v4().to_string(),
            generation: 1,
            session: None,
        }
    }
    fn session(&self, issuer: &str) -> Option<&Session> {
        self.session
            .as_ref()
            .filter(|session| session.issuer == issuer)
    }
    fn snapshot(&self, issuer: &str) -> AccountSnapshot {
        AccountSnapshot {
            credential_epoch: self.credential_epoch.clone(),
            generation: self.generation,
            account: self.session(issuer).map(|session| AccountView {
                issuer: session.issuer.clone(),
                subject: session.subject.clone(),
                email: None,
                name: Some(session.name.clone()),
                granted_scopes: Vec::new(),
            }),
        }
    }
    fn store(&mut self, issuer: &str, grant: Grant) {
        self.session = Some(Session {
            issuer: issuer.to_owned(),
            subject: grant.account.subject,
            name: grant.account.name,
            access_token: grant.access_token,
            refresh_token: grant.refresh_token,
            access_expires_at: now()
                .saturating_add(grant.expires_in.min(MAX_EXPIRES_IN_SECS).saturating_mul(1000)),
        });
    }
    fn sign_out(&mut self) {
        if self.session.take().is_some() {
            self.generation += 1;
        }
    }
}

/// Upper bound (10 years) on server-supplied `expires_in` seconds to prevent
/// `expires_in * 1000` overflow / wraparound.
pub(crate) const MAX_EXPIRES_IN_SECS: u64 = 10 * 365 * 24 * 60 * 60;

/// Timeout for acquiring `auth.json.lock` during post-refresh persistence so a
/// stuck lock held by another process cannot hang graceful daemon shutdown.
const PERSIST_LOCK_TIMEOUT: Duration = Duration::from_secs(5);

pub(crate) fn file_error(error: FileStorageError) -> ManagedError {
    match error {
        FileStorageError::Closed | FileStorageError::Cancelled => ManagedError::ServiceReloading,
        _ => ManagedError::StorageError,
    }
}

pub(crate) fn private_permissions() -> Option<std::fs::Permissions> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        Some(std::fs::Permissions::from_mode(0o600))
    }
    #[cfg(not(unix))]
    {
        None
    }
}

/// One locked `auth.json` and its parsed root.
struct AuthFile {
    lease: FileLease,
    doc: Map<String, Value>,
    record: Record,
}
impl AuthFile {
    /// A missing or unreadable record of this provider is signed out: its
    /// credentials cannot be used, and only a new sign-in replaces them.
    async fn open(mut lease: FileLease) -> Result<Self> {
        let doc = match lease.read(&CancellationToken::new()).await {
            Ok(bytes) => match serde_json::from_slice::<Value>(&bytes) {
                Ok(Value::Object(doc)) => doc,
                _ => return Err(ManagedError::InvalidStore),
            },
            Err(FileStorageError::Io(error)) if error.kind() == io::ErrorKind::NotFound => {
                Map::new()
            }
            Err(error) => return Err(file_error(error)),
        };
        let record = doc
            .get(FIELD)
            .and_then(|value| serde_json::from_value::<Record>(value.clone()).ok())
            .filter(|record| record.schema_version == 1)
            .unwrap_or_else(Record::signed_out);
        Ok(Self { lease, doc, record })
    }
    /// Writes the record back when it differs from what the file holds.
    async fn commit(mut self) -> Result<()> {
        let value = serde_json::to_value(&self.record).map_err(|_| ManagedError::InvalidStore)?;
        if self.doc.get(FIELD) == Some(&value) {
            return Ok(());
        }
        self.doc.insert(FIELD.into(), value);
        let mut bytes =
            serde_json::to_vec_pretty(&self.doc).map_err(|_| ManagedError::InvalidStore)?;
        bytes.push(b'\n');
        self.lease
            .replace(bytes, private_permissions(), &CancellationToken::new())
            .await
            .map_err(file_error)
    }
}

/// A usable access token and the account it belongs to.
pub(crate) struct Access {
    pub subject: String,
    pub token: String,
}

pub(crate) struct Store {
    files: Arc<FileStorage>,
    root: usize,
    issuer: String,
    pub(crate) stopping: CancellationToken,
    /// Serializes local refreshes without holding the shared auth.json lease
    /// across the network request.
    refresh_lock: tokio::sync::Mutex<()>,
}

impl Store {
    pub fn new(files: Arc<FileStorage>, root: usize, issuer: String) -> Self {
        Self {
            files,
            root,
            issuer,
            stopping: CancellationToken::new(),
            refresh_lock: tokio::sync::Mutex::new(()),
        }
    }

    /// Stops lock acquisition; a transaction that holds the lock still persists.
    pub fn quiesce(&self) {
        self.stopping.cancel();
    }

    /// The lease of a file under the product root, waiting while another
    /// process holds it.
    pub async fn lock(&self, name: &str) -> Result<FileLease> {
        self.lock_with(name, &self.stopping).await
    }

    async fn lock_with(&self, name: &str, cancel: &CancellationToken) -> Result<FileLease> {
        let path = self.files.path(self.root, name).map_err(file_error)?;
        loop {
            if cancel.is_cancelled() {
                return Err(ManagedError::ServiceReloading);
            }
            match self.files.lock(&path, cancel).await {
                Ok(lease) => return Ok(lease),
                Err(FileStorageError::Locked) => tokio::select! {
                    _ = cancel.cancelled() => {}
                    _ = tokio::time::sleep(Duration::from_millis(25)) => {}
                },
                Err(error) => return Err(file_error(error)),
            }
        }
    }

    async fn open(&self) -> Result<AuthFile> {
        AuthFile::open(self.lock(AUTH_FILE).await?).await
    }

    /// Opens `auth.json` with a bounded grace token so a shutdown arriving after
    /// token rotation still persists them without hanging forever if another
    /// process holds `auth.json.lock`.
    async fn open_to_persist(&self) -> Result<AuthFile> {
        let cancel = CancellationToken::new();
        let lease = match tokio::time::timeout(
            PERSIST_LOCK_TIMEOUT,
            self.lock_with(AUTH_FILE, &cancel),
        )
        .await
        {
            Ok(result) => result?,
            Err(_) => {
                cancel.cancel();
                return Err(ManagedError::ServiceReloading);
            }
        };
        AuthFile::open(lease).await
    }

    /// The signed-in account, if any.
    pub async fn subject(&self) -> Result<Option<String>> {
        let file = self.open().await?;
        Ok(file
            .record
            .session(&self.issuer)
            .map(|session| session.subject.clone()))
    }

    pub async fn status(&self) -> Result<AccountSnapshot> {
        let file = self.open().await?;
        Ok(file.record.snapshot(&self.issuer))
    }

    /// A completed login: a new credential epoch for the new session.
    pub async fn sign_in(&self, grant: Grant) -> Result<AccountSnapshot> {
        let mut file = self.open().await?;
        file.record.credential_epoch = Uuid::new_v4().to_string();
        file.record.generation += 1;
        file.record.store(&self.issuer, grant);
        let snapshot = file.record.snapshot(&self.issuer);
        file.commit().await?;
        Ok(snapshot)
    }

    /// Forgets the session and returns its access token, so the caller can end
    /// it at the service.
    pub async fn sign_out(&self) -> Result<(AccountSnapshot, Option<String>)> {
        let mut file = self.open().await?;
        let token = file
            .record
            .session(&self.issuer)
            .map(|session| session.access_token.clone());
        file.record.sign_out();
        let snapshot = file.record.snapshot(&self.issuer);
        file.commit().await?;
        Ok((snapshot, token))
    }

    /// A usable access token. One about to expire, or any when `force` is set,
    /// is refreshed without holding the shared file lease across the network
    /// call; a rejected refresh signs the account out.
    pub async fn access_token(&self, service: &Service, force: bool) -> Result<Access> {
        if !force {
            let file = self.open().await?;
            let session = file
                .record
                .session(&self.issuer)
                .cloned()
                .ok_or(ManagedError::TokenMissing)?;
            if session.access_expires_at > now() + FRESH_MS {
                return Ok(Access {
                    subject: session.subject,
                    token: session.access_token,
                });
            }
        }
        // Serialize refreshes both within this process and across processes
        // via a dedicated lock file, keeping `auth.json` free for other
        // providers while the HTTP request runs and preventing double-spend of
        // rotating refresh tokens.
        let _refresh = self.refresh_lock.lock().await;
        let _cross_process_refresh = self.lock(REFRESH_LOCK_FILE).await?;
        let (credential_epoch, generation, session) = {
            let file = self.open().await?;
            let session = file
                .record
                .session(&self.issuer)
                .cloned()
                .ok_or(ManagedError::TokenMissing)?;
            if !force && session.access_expires_at > now() + FRESH_MS {
                return Ok(Access {
                    subject: session.subject,
                    token: session.access_token,
                });
            }
            (
                file.record.credential_epoch.clone(),
                file.record.generation,
                session,
            )
        };
        if self.stopping.is_cancelled() {
            return Err(ManagedError::ServiceReloading);
        }
        let unchanged = |file: &AuthFile| {
            file.record.credential_epoch == credential_epoch
                && file.record.generation == generation
                && file
                    .record
                    .session(&self.issuer)
                    .is_some_and(|stored| stored.refresh_token == session.refresh_token)
        };
        // Once the network refresh starts, do not abort it on daemon shutdown
        // (it has its own 15s HTTP timeout) so a rotated refresh token is never
        // discarded mid-flight before `open_to_persist` commits it.
        let refresh_cancel = CancellationToken::new();
        match service
            .refresh(&session.refresh_token, &refresh_cancel)
            .await?
        {
            Some(grant) => {
                let access = Access {
                    subject: grant.account.subject.clone(),
                    token: grant.access_token.clone(),
                };
                let mut file = self.open_to_persist().await?;
                if unchanged(&file) {
                    file.record.store(&self.issuer, grant);
                    file.commit().await?;
                    Ok(access)
                } else {
                    stored_access(&file, &self.issuer).ok_or(ManagedError::TokenMissing)
                }
            }
            None => {
                let mut file = self.open_to_persist().await?;
                if unchanged(&file) {
                    file.record.sign_out();
                    file.commit().await?;
                    Err(ManagedError::RefreshRejected)
                } else if let Some(access) = stored_access(&file, &self.issuer) {
                    Ok(access)
                } else {
                    Err(ManagedError::RefreshRejected)
                }
            }
        }
    }
}

fn stored_access(file: &AuthFile, issuer: &str) -> Option<Access> {
    file.record.session(issuer).map(|session| Access {
        subject: session.subject.clone(),
        token: session.access_token.clone(),
    })
}
