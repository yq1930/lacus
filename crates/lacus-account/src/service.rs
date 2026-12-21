//! The Lacus account service's HTTP contract (`lacus-account-server`,
//! `docs/api.md`), validated where its replies enter the provider.
use crate::{Result, usage::Call};
use lacus_app_server::managed_provider::{ManagedError, management::Usage};
use reqwest::{Client, RequestBuilder, StatusCode};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;
use url::Url;

/// The largest response body accepted from the account service.
const MAX_RESPONSE_BYTES: usize = 256 * 1024;

/// A started device login: the login page's address and the user code shown
/// beside it.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Authorization {
    pub device_code: String,
    pub user_code: String,
    pub verification_uri: String,
    pub verification_uri_complete: String,
    pub expires_in: u64,
    pub interval: u64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Account {
    pub subject: String,
    pub name: String,
}

/// Tokens and the account they belong to, from a device or refresh grant.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Grant {
    pub access_token: String,
    pub refresh_token: String,
    pub expires_in: u64,
    pub account: Account,
}

pub(crate) enum Poll {
    Pending,
    SlowDown,
    Expired,
    Rejected,
    Granted(Grant),
}

pub(crate) struct Service {
    client: Client,
    base: Url,
}

fn http_url(value: &str) -> bool {
    Url::parse(value).is_ok_and(|url| matches!(url.scheme(), "http" | "https") && url.has_host())
}

impl Service {
    /// `base` ends with `/`, so endpoint paths join beneath it.
    pub fn new(client: Client, base: Url) -> Self {
        Self { client, base }
    }

    fn post(&self, path: &str) -> RequestBuilder {
        self.client
            .post(self.base.join(path).expect("endpoint path"))
    }

    /// Network failures, rate limits and server errors are transient; a reply
    /// that is not JSON is invalid.
    async fn send(
        &self,
        request: RequestBuilder,
        cancel: &CancellationToken,
    ) -> Result<(StatusCode, Value)> {
        let mut response = tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err(ManagedError::ServiceReloading),
            response = request.send() => response,
        }
        .map_err(|_| ManagedError::Transient)?;
        let status = response.status();
        if status.is_server_error() || status == StatusCode::TOO_MANY_REQUESTS {
            return Err(ManagedError::Transient);
        }
        let mut body = Vec::new();
        loop {
            let chunk = tokio::select! {
                biased;
                _ = cancel.cancelled() => return Err(ManagedError::ServiceReloading),
                chunk = response.chunk() => chunk,
            }
            .map_err(|_| ManagedError::Transient)?;
            let Some(chunk) = chunk else { break };
            if chunk.len() > MAX_RESPONSE_BYTES.saturating_sub(body.len()) {
                return Err(ManagedError::InvalidResponse);
            }
            body.extend_from_slice(&chunk);
        }
        if body.is_empty() {
            return Ok((status, Value::Null));
        }
        let value = serde_json::from_slice(&body).map_err(|_| ManagedError::InvalidResponse)?;
        Ok((status, value))
    }

    fn parse<T: for<'de> Deserialize<'de>>(body: Value) -> Result<T> {
        serde_json::from_value(body).map_err(|_| ManagedError::InvalidResponse)
    }

    pub async fn authorize(&self, cancel: &CancellationToken) -> Result<Authorization> {
        let (status, body) = self
            .send(self.post("v1/device/authorize").json(&json!({})), cancel)
            .await?;
        if !status.is_success() {
            return Err(ManagedError::InvalidResponse);
        }
        let mut authorization: Authorization = Self::parse(body)?;
        if authorization.device_code.is_empty()
            || authorization.user_code.is_empty()
            || !http_url(&authorization.verification_uri)
            || !http_url(&authorization.verification_uri_complete)
            || authorization.expires_in == 0
        {
            return Err(ManagedError::InvalidResponse);
        }
        authorization.expires_in = authorization.expires_in.min(3600);
        authorization.interval = authorization.interval.clamp(1, 30);
        Ok(authorization)
    }

    pub async fn poll(&self, device_code: &str, cancel: &CancellationToken) -> Result<Poll> {
        let request = self
            .post("v1/device/token")
            .json(&json!({ "deviceCode": device_code }));
        let (status, body) = self.send(request, cancel).await?;
        if status.is_success() {
            return Self::grant(body).map(Poll::Granted);
        }
        Ok(match body.get("error").and_then(Value::as_str) {
            Some("authorization_pending") => Poll::Pending,
            Some("slow_down") => Poll::SlowDown,
            Some("expired_token") => Poll::Expired,
            _ => Poll::Rejected,
        })
    }

    fn grant(body: Value) -> Result<Grant> {
        let grant: Grant = Self::parse(body)?;
        if grant.access_token.is_empty()
            || grant.refresh_token.is_empty()
            || grant.expires_in == 0
            || grant.account.subject.is_empty()
        {
            return Err(ManagedError::InvalidResponse);
        }
        Ok(grant)
    }

    /// `None`: the service rejected the refresh token, so the account is signed out.
    pub async fn refresh(
        &self,
        refresh_token: &str,
        cancel: &CancellationToken,
    ) -> Result<Option<Grant>> {
        let request = self
            .post("v1/token/refresh")
            .json(&json!({ "refreshToken": refresh_token }));
        match self.send(request, cancel).await? {
            (status, body) if status.is_success() => Self::grant(body).map(Some),
            (StatusCode::UNAUTHORIZED, _) => Ok(None),
            _ => Err(ManagedError::InvalidResponse),
        }
    }

    /// `None`: the service no longer accepts the access token.
    pub async fn usage(
        &self,
        access_token: &str,
        cancel: &CancellationToken,
    ) -> Result<Option<Usage>> {
        let request = self
            .client
            .get(self.base.join("v1/usage").expect("endpoint path"))
            .bearer_auth(access_token);
        match self.send(request, cancel).await? {
            (status, body) if status.is_success() => Self::parse(body).map(Some),
            (StatusCode::UNAUTHORIZED, _) => Ok(None),
            _ => Err(ManagedError::InvalidResponse),
        }
    }

    /// Sends model calls' token counts; `false`: the service no longer
    /// accepts the access token. A 400 refuses the batch for good, which
    /// settles it as much as counting it does.
    pub async fn report(
        &self,
        access_token: &str,
        calls: &[Call],
        cancel: &CancellationToken,
    ) -> Result<bool> {
        let request = self
            .post("v1/usage/report")
            .bearer_auth(access_token)
            .json(&json!({ "events": calls }));
        match self.send(request, cancel).await? {
            (status, _) if status.is_success() || status == StatusCode::BAD_REQUEST => Ok(true),
            (StatusCode::UNAUTHORIZED, _) => Ok(false),
            _ => Err(ManagedError::InvalidResponse),
        }
    }

    /// Ends the service session; an already ended one is not an error.
    pub async fn logout(&self, access_token: &str, cancel: &CancellationToken) -> Result<()> {
        let (status, _) = self
            .send(self.post("v1/logout").bearer_auth(access_token), cancel)
            .await?;
        if status.is_success() || status == StatusCode::UNAUTHORIZED {
            Ok(())
        } else {
            Err(ManagedError::InvalidResponse)
        }
    }
}
