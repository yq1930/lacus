//! OAuth protocol steps. rmcp's `auth` module runs discovery, dynamic
//! registration and the authorization request (PKCE `S256`, `state`,
//! `resource`); Mcp closes its gaps and sends every token request itself.
use super::{
    McpAuthError,
    store::{AuthMethod, Binding, Client, Record, Registration, Tokens},
};
use crate::mcp::config::{self, McpOAuthSettings};
use reqwest_mcp::{Client as Http, StatusCode, Url};
use rmcp::transport::auth::{
    AuthError, AuthorizationManager, AuthorizationMetadata, AuthorizationMetadataSource,
    OAuthClientConfig, OAuthHttpClient, OAuthHttpClientFuture, OAuthHttpRequest, StateStore,
    StoredAuthorizationState,
};
use serde_json::Value;
use std::{
    collections::BTreeMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};

const CLIENT_NAME: &str = "Lacus";
const MAX_RESPONSE_BYTES: usize = 1024 * 1024;
const REVOCATION_TIMEOUT: Duration = Duration::from_secs(10);

/// Base OAuth HTTP client builder: no redirects, no retries, no ambient proxy
/// bypass, and the 30 s budget rmcp also uses.
fn http_builder() -> reqwest_mcp::ClientBuilder {
    Http::builder()
        .no_proxy()
        .redirect(reqwest_mcp::redirect::Policy::none())
        .retry(reqwest_mcp::retry::never())
        .connect_timeout(Duration::from_secs(15))
        .timeout(Duration::from_secs(30))
}

pub(super) fn http() -> Result<Http, McpAuthError> {
    http_builder().build().map_err(|_| McpAuthError::Unavailable)
}

pub(super) fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

pub(super) fn loopback(url: &Url) -> bool {
    url.host().is_some_and(|host| config::loopback(&host))
}

/// OAuth endpoints use HTTPS. A loopback, private, link-local or cloud
/// metadata host is accepted only on loopback, and only for a loopback MCP
/// server (local development), plain HTTP included; so a remote server's
/// metadata cannot point Lacus at a local or internal service. This is
/// rmcp's policy for authorization server metadata URLs, applied to every
/// OAuth URL.
fn trusted(url: &Url, local: bool) -> bool {
    let development = local && loopback(url);
    url.username().is_empty()
        && url.password().is_none()
        && url.fragment().is_none()
        && match url.scheme() {
            "https" => development || !restricted(url),
            "http" => development,
            _ => false,
        }
}

fn restricted(url: &Url) -> bool {
    match url.host() {
        Some(url::Host::Domain(host)) => {
            let host = host.trim_end_matches('.').to_ascii_lowercase();
            host == "localhost"
                || host.ends_with(".localhost")
                || host.ends_with(".local")
                || host.ends_with(".internal")
                || host.ends_with(".home.arpa")
                || matches!(
                    host.as_str(),
                    "metadata"
                        | "metadata.goog"
                        | "metadata.google.internal"
                        | "metadata.azure.internal"
                        | "instance-data"
                )
        }
        Some(url::Host::Ipv4(ip)) => restricted_ip(std::net::IpAddr::V4(ip)),
        Some(url::Host::Ipv6(ip)) => restricted_ip(std::net::IpAddr::V6(ip)),
        None => true,
    }
}

const DNS_LOOKUP_TIMEOUT: Duration = Duration::from_secs(15);

fn restricted_ip(ip: std::net::IpAddr) -> bool {
    match ip {
        std::net::IpAddr::V4(ip) => restricted_v4(ip),
        std::net::IpAddr::V6(ip) => {
            if let Some(v4) = ip.to_ipv4_mapped().or_else(|| ip.to_ipv4()) {
                return restricted_v4(v4);
            }
            let [s0, s1, s2, s3, s4, s5, s6, s7] = ip.segments();
            if s0 == 0x0064 && s1 == 0xff9b && s2 == 0 && s3 == 0 && s4 == 0 && s5 == 0 {
                // RFC 6052 Well-Known NAT64 prefix 64:ff9b::/96 embeds an IPv4 address.
                let embedded = std::net::Ipv4Addr::new(
                    (s6 >> 8) as u8,
                    (s6 & 0xff) as u8,
                    (s7 >> 8) as u8,
                    (s7 & 0xff) as u8,
                );
                return restricted_v4(embedded);
            }
            // Allowlist global unicast 2000::/3 only, excluding special-purpose
            // IANA ranges (2001::/23, 2001:db8::/32, 2002::/16, 3fff::/20) to
            // match `web::network::is_public_ip`.
            let octets = ip.octets();
            if (octets[0] & 0xe0) != 0x20 {
                return true;
            }
            (s0 == 0x2001 && s1 < 0x0200)
                || (s0 == 0x2001 && s1 == 0x0db8)
                || s0 == 0x2002
                || (s0 == 0x3fff && (s1 & 0xf000) == 0)
        }
    }
}

fn restricted_v4(ip: std::net::Ipv4Addr) -> bool {
    let [a, b, ..] = ip.octets();
    ip.is_private()
        || ip.is_loopback()
        || ip.is_link_local()
        || ip.is_broadcast()
        || ip.is_unspecified()
        || ip.is_multicast()
        || a == 0
        || (a == 100 && (64..=127).contains(&b))
        || (a == 198 && matches!(b, 18 | 19))
        || a >= 240
}

fn is_benchmark_ip(ip: std::net::IpAddr) -> bool {
    match ip {
        std::net::IpAddr::V4(v4) => {
            let [a, b, ..] = v4.octets();
            a == 198 && matches!(b, 18 | 19)
        }
        std::net::IpAddr::V6(v6) => v6
            .to_ipv4_mapped()
            .is_some_and(|v4| is_benchmark_ip(std::net::IpAddr::V4(v4))),
    }
}

fn strip_no_proxy_port(raw: &str) -> &str {
    if let Some(rest) = raw.strip_prefix('[')
        && let Some(end) = rest.find(']')
    {
        return &rest[..end];
    }
    if let Some((host, port)) = raw.rsplit_once(':')
        && !host.contains(':')
        && !port.is_empty()
        && port.bytes().all(|b| b.is_ascii_digit())
    {
        return host;
    }
    raw
}

fn no_proxy_entry_matches(host: &str, raw: &str) -> bool {
    let raw = raw.trim();
    if raw.is_empty() {
        return false;
    }
    if raw == "*" {
        return true;
    }
    let raw = raw.strip_prefix("*.").unwrap_or(raw);
    let pattern = strip_no_proxy_port(raw)
        .trim_start_matches('.')
        .trim_end_matches('.')
        .to_ascii_lowercase();
    if pattern.is_empty() {
        return false;
    }
    if let (Ok(host_ip), Ok(pattern_ip)) = (
        host.parse::<std::net::IpAddr>(),
        pattern.parse::<std::net::IpAddr>(),
    ) {
        return host_ip == pattern_ip;
    }
    host == pattern || host.ends_with(&format!(".{pattern}"))
}

fn no_proxy_matches(host: &str) -> bool {
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    ["NO_PROXY", "no_proxy"].iter().any(|key| {
        std::env::var(key).is_ok_and(|value| {
            value
                .split(',')
                .any(|entry| no_proxy_entry_matches(&host, entry))
        })
    })
}

fn parse_proxy_url(raw: &str) -> Option<Url> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if !trimmed.contains("://") {
        return Url::parse(&format!("http://{trimmed}")).ok();
    }
    Url::parse(trimmed).ok()
}

fn ambient_loopback_proxy(url: &Url, host: &str) -> Option<Url> {
    if no_proxy_matches(host) {
        return None;
    }
    let vars: &[&str] = match url.scheme() {
        "https" => &["HTTPS_PROXY", "https_proxy", "ALL_PROXY", "all_proxy"],
        "http" => &["HTTP_PROXY", "http_proxy", "ALL_PROXY", "all_proxy"],
        _ => &[],
    };
    let candidate = vars.iter().find_map(|name| {
        std::env::var(name)
            .ok()
            .filter(|value| !value.trim().is_empty())
    })?;
    let parsed = parse_proxy_url(&candidate)?;
    loopback(&parsed).then_some(parsed)
}

enum TargetError {
    Untrusted,
    Unavailable,
}

/// Validates an OAuth endpoint URL syntactically AND via DNS resolution,
/// returning a client pinned to the validated public addresses (against DNS
/// rebinding). Only dotted public domains resolved to synthetic Fake-IP
/// (`198.18.0.0/15`) may pass through an explicit loopback proxy.
async fn pinned_http(base: &Http, url: &Url, local: bool) -> Result<Http, TargetError> {
    if !trusted(url, local) {
        return Err(TargetError::Untrusted);
    }
    if local && loopback(url) {
        return Ok(base.clone());
    }
    let Some(url::Host::Domain(host)) = url.host() else {
        return Ok(base.clone());
    };
    let port = url.port_or_known_default().unwrap_or(443);
    let lookup =
        tokio::time::timeout(DNS_LOOKUP_TIMEOUT, tokio::net::lookup_host((host, port))).await;
    match lookup {
        Ok(Ok(iter)) => {
            let addrs: Vec<std::net::SocketAddr> = iter.collect();
            if addrs.is_empty() {
                return Err(TargetError::Unavailable);
            }
            if addrs.iter().all(|addr| is_benchmark_ip(addr.ip())) {
                // Fake-IP DNS proxies (e.g. Clash/Surge/Mihomo on loopback)
                // synthesize 198.18.0.0/15 locally for public domains. Only
                // dotted hostnames with an explicit loopback proxy may route
                // through that proxy; direct access to 198.18.0.0/15 is
                // refused below by `restricted_ip`.
                if host.contains('.')
                    && let Some(proxy_url) = ambient_loopback_proxy(url, host)
                {
                    let proxy = reqwest_mcp::Proxy::all(proxy_url.as_str())
                        .map_err(|_| TargetError::Unavailable)?;
                    return http_builder()
                        .proxy(proxy)
                        .build()
                        .map_err(|_| TargetError::Unavailable);
                }
            }
            if addrs.iter().any(|addr| restricted_ip(addr.ip())) {
                return Err(TargetError::Untrusted);
            }
            // Pin resolved public addresses with `.no_proxy()` so ambient
            // proxies cannot bypass DNS pinning via rebinding/split-horizon.
            http_builder()
                .resolve_to_addrs(host, &addrs)
                .build()
                .map_err(|_| TargetError::Unavailable)
        }
        Ok(Err(_)) | Err(_) => Err(TargetError::Unavailable),
    }
}

pub(super) fn is_loopback_resource(resource: &str) -> bool {
    Url::parse(resource).is_ok_and(|url| loopback(&url))
}

/// rmcp's HTTP port for one discovery, through Mcp's client and URL policy.
/// Records whether a failure was transient (network, 5xx, 429, 408), which
/// tells "retry" apart from "fix the server".
struct Port {
    http: Http,
    local: bool,
    transient: AtomicBool,
}
impl Port {
    fn failure(&self, error: AuthError) -> McpAuthError {
        if self.transient.load(Ordering::SeqCst) {
            McpAuthError::Unavailable
        } else {
            match error {
                AuthError::RegistrationFailed(_) => McpAuthError::Failed("registration_rejected"),
                _ => McpAuthError::DiscoveryFailed,
            }
        }
    }
}
impl OAuthHttpClient for Port {
    fn execute(&self, request: OAuthHttpRequest) -> OAuthHttpClientFuture<'_> {
        Box::pin(async move {
            let request = request.request;
            let url = Url::parse(&request.uri().to_string())?;
            let client = match pinned_http(&self.http, &url, self.local).await {
                Ok(client) => client,
                Err(TargetError::Untrusted) => return Err("untrusted OAuth URL".into()),
                Err(TargetError::Unavailable) => {
                    self.transient.store(true, Ordering::SeqCst);
                    return Err("OAuth host resolution failed".into());
                }
            };
            let response = match client
                .execute(reqwest_mcp::Request::try_from(request)?)
                .await
            {
                Ok(response) => response,
                Err(error) => {
                    self.transient.store(true, Ordering::SeqCst);
                    return Err(error.into());
                }
            };
            let status = response.status();
            if status.is_server_error()
                || matches!(
                    status,
                    StatusCode::TOO_MANY_REQUESTS | StatusCode::REQUEST_TIMEOUT
                )
            {
                self.transient.store(true, Ordering::SeqCst);
            }
            let mut builder = http::Response::builder().status(status);
            for (name, value) in response.headers() {
                builder = builder.header(name, value);
            }
            let body = body(response).await.inspect_err(|_| {
                self.transient.store(true, Ordering::SeqCst);
            })?;
            Ok(builder.body(body)?)
        })
    }
}

async fn body(mut response: reqwest_mcp::Response) -> Result<Vec<u8>, McpAuthError> {
    let mut bytes = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| McpAuthError::Unavailable)?
    {
        if chunk.len() > MAX_RESPONSE_BYTES - bytes.len() {
            return Err(McpAuthError::Unavailable);
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

/// Captures the PKCE verifier and `state` rmcp generates for one request.
#[derive(Clone, Default)]
struct Capture(Arc<Mutex<Option<StoredAuthorizationState>>>);
#[async_trait::async_trait]
impl StateStore for Capture {
    async fn save(&self, _: &str, state: StoredAuthorizationState) -> Result<(), AuthError> {
        *self.0.lock().unwrap() = Some(state);
        Ok(())
    }
    async fn load(&self, _: &str) -> Result<Option<StoredAuthorizationState>, AuthError> {
        Ok(None)
    }
    async fn delete(&self, _: &str) -> Result<(), AuthError> {
        Ok(())
    }
}

/// A prepared authorization: everything `complete` needs, in memory only.
pub(super) struct Authorization {
    pub url: String,
    pub state: String,
    pub verifier: String,
    pub iss_required: bool,
    pub client: Client,
    pub binding: Binding,
}

pub(super) struct Request<'a> {
    pub server: &'a Url,
    /// The last `WWW-Authenticate` of a `401` from this server.
    pub challenge: Option<&'a str>,
    pub settings: Option<&'a McpOAuthSettings>,
    pub redirect_uri: &'a str,
    pub client_secret: Option<String>,
    /// The key's record, for re-authorization and client reuse.
    pub previous: Option<&'a Record>,
    /// Scopes `403 insufficient_scope` challenges asked for.
    pub missing_scopes: &'a [String],
}

pub(super) async fn authorize(
    http: &Http,
    request: Request<'_>,
) -> Result<Authorization, McpAuthError> {
    let local = loopback(request.server);
    let port = Arc::new(Port {
        http: http.clone(),
        local,
        transient: AtomicBool::new(false),
    });
    let mut manager =
        AuthorizationManager::new_with_oauth_http_client(request.server.as_str(), port.clone())
            .await
            .map_err(|_| McpAuthError::DiscoveryFailed)?;
    let resolution = manager
        .resolve_metadata_from_challenge(request.challenge)
        .await
        .map_err(|error| port.failure(error))?;
    let metadata = match resolution.source {
        AuthorizationMetadataSource::ProtectedResourceMetadata => resolution.metadata,
        _ => match request
            .settings
            .and_then(|settings| settings.auth_server_metadata_url.as_deref())
        {
            Some(url) => configured_metadata(http, url, local).await?,
            None => return Err(McpAuthError::DiscoveryFailed),
        },
    };
    let checked = check(&metadata, local)?;
    // Nothing recorded for another authorization server is used (§5.2).
    let previous = request
        .previous
        .filter(|previous| previous.issuer == checked.issuer);
    let challenged = union(
        &request
            .challenge
            .and_then(|header| {
                rmcp::transport::auth::WWWAuthenticateParams::parse(header, request.server).scope
            })
            .map(|scope| split(&scope))
            .unwrap_or_default(),
        request.missing_scopes,
    );
    let mut scopes = match request.settings.and_then(|s| s.scopes.as_deref()) {
        Some(pinned) => split(pinned),
        None => match previous {
            Some(previous) => union(&previous.requested_scopes, &challenged),
            None if !challenged.is_empty() => challenged,
            None => manager.select_scopes(None, &[]),
        },
    };
    if !scopes.is_empty()
        && !scopes.iter().any(|scope| scope == "offline_access")
        && metadata
            .scopes_supported
            .as_ref()
            .is_some_and(|supported| supported.iter().any(|s| s == "offline_access"))
    {
        scopes.push("offline_access".into());
    }
    let registration_endpoint = metadata.registration_endpoint.is_some();
    manager.set_metadata(metadata);
    let configured = request.settings.and_then(|s| s.client_id.clone());
    let (registration, client_id, secret) = match configured {
        Some(client_id) => {
            if request
                .previous
                .is_some_and(|previous| previous.issuer != checked.issuer)
            {
                return Err(McpAuthError::ClientRequired);
            }
            let secret = request.client_secret.or_else(|| {
                previous
                    .and_then(|p| p.client.as_ref())
                    .filter(|c| {
                        c.registration == Registration::Preregistered && c.client_id == client_id
                    })
                    .and_then(|c| c.client_secret.clone())
            });
            (Registration::Preregistered, client_id, secret)
        }
        None => match previous.and_then(|p| p.client.as_ref()).filter(|c| {
            c.registration == Registration::Dynamic && c.redirect_uri == request.redirect_uri
        }) {
            Some(client) => (
                Registration::Dynamic,
                client.client_id.clone(),
                client.client_secret.clone(),
            ),
            None if registration_endpoint => {
                let config = manager
                    .register_client(CLIENT_NAME, request.redirect_uri, &[])
                    .await
                    .map_err(|error| port.failure(error))?;
                (
                    Registration::Dynamic,
                    config.client_id,
                    config.client_secret,
                )
            }
            None => return Err(McpAuthError::ClientRequired),
        },
    };
    let mut config = OAuthClientConfig::new(client_id.clone(), request.redirect_uri);
    if let Some(secret) = &secret {
        config = config.with_client_secret(secret.clone());
    }
    manager
        .configure_client(config)
        .map_err(|_| McpAuthError::DiscoveryFailed)?;
    let capture = Capture::default();
    manager.set_state_store(capture.clone());
    let refs: Vec<&str> = scopes.iter().map(String::as_str).collect();
    let url = manager
        .get_authorization_url(&refs)
        .await
        .map_err(|_| McpAuthError::DiscoveryFailed)?;
    let state = capture
        .0
        .lock()
        .unwrap()
        .take()
        .ok_or(McpAuthError::DiscoveryFailed)?;
    let resource = Url::parse(&url)
        .ok()
        .and_then(|url| {
            url.query_pairs()
                .find(|(name, _)| name == "resource")
                .map(|(_, value)| value.into_owned())
        })
        .ok_or(McpAuthError::DiscoveryFailed)?;
    Ok(Authorization {
        url,
        state: state.csrf_token.clone(),
        verifier: state.pkce_verifier.clone(),
        iss_required: checked.iss_required,
        client: Client {
            client_id,
            auth_method: match secret {
                None => AuthMethod::None,
                Some(_) if checked.post_only => AuthMethod::ClientSecretPost,
                Some(_) => AuthMethod::ClientSecretBasic,
            },
            client_secret: secret,
            registration,
            redirect_uri: request.redirect_uri.to_owned(),
        },
        binding: Binding {
            resource,
            issuer: checked.issuer,
            token_endpoint: checked.token_endpoint,
            revocation_endpoint: checked.revocation_endpoint,
            requested_scopes: scopes,
        },
    })
}

struct Checked {
    issuer: String,
    token_endpoint: String,
    revocation_endpoint: Option<String>,
    iss_required: bool,
    post_only: bool,
}

/// The specification's MUSTs that rmcp leaves open: PKCE `S256` advertised,
/// and HTTPS endpoints.
fn check(metadata: &AuthorizationMetadata, local: bool) -> Result<Checked, McpAuthError> {
    let endpoint = |value: &str| {
        Url::parse(value)
            .ok()
            .filter(|url| trusted(url, local))
            .map(|_| value.to_owned())
            .ok_or(McpAuthError::DiscoveryFailed)
    };
    let field = |name: &str| metadata.additional_fields.get(name);
    if !metadata
        .code_challenge_methods_supported
        .as_ref()
        .is_some_and(|methods| methods.iter().any(|m| m == "S256"))
    {
        return Err(McpAuthError::DiscoveryFailed);
    }
    let issuer = metadata
        .issuer
        .clone()
        .ok_or(McpAuthError::DiscoveryFailed)?;
    endpoint(&issuer)?;
    endpoint(&metadata.authorization_endpoint)?;
    let token_endpoint = endpoint(&metadata.token_endpoint)?;
    if let Some(registration) = &metadata.registration_endpoint {
        endpoint(registration)?;
    }
    let revocation_endpoint = match field("revocation_endpoint") {
        None | Some(Value::Null) => None,
        Some(Value::String(value)) => Some(endpoint(value)?),
        Some(_) => return Err(McpAuthError::DiscoveryFailed),
    };
    let methods = field("token_endpoint_auth_methods_supported").and_then(Value::as_array);
    let supports = |name: &str| methods.is_some_and(|m| m.iter().any(|v| v.as_str() == Some(name)));
    Ok(Checked {
        issuer,
        token_endpoint,
        revocation_endpoint,
        iss_required: field("authorization_response_iss_parameter_supported")
            == Some(&Value::Bool(true)),
        post_only: supports("client_secret_post") && !supports("client_secret_basic"),
    })
}

/// `oauth.authServerMetadataUrl`, used only when the server publishes no
/// PRM. A well-known URL must name the issuer it was built from; any other
/// URL is the configured trust anchor and its `issuer` is recorded.
async fn configured_metadata(
    http: &Http,
    url: &str,
    local: bool,
) -> Result<AuthorizationMetadata, McpAuthError> {
    let url = Url::parse(url).map_err(|_| McpAuthError::DiscoveryFailed)?;
    let client = pinned_http(http, &url, local)
        .await
        .map_err(|error| match error {
            TargetError::Untrusted => McpAuthError::DiscoveryFailed,
            TargetError::Unavailable => McpAuthError::Unavailable,
        })?;
    let response = client
        .get(url.clone())
        .header("Accept", "application/json")
        .send()
        .await
        .map_err(|_| McpAuthError::Unavailable)?;
    let status = response.status();
    if status.is_server_error() || status == StatusCode::TOO_MANY_REQUESTS {
        return Err(McpAuthError::Unavailable);
    }
    if status != StatusCode::OK {
        return Err(McpAuthError::DiscoveryFailed);
    }
    let metadata: AuthorizationMetadata = serde_json::from_slice(&body(response).await?)
        .map_err(|_| McpAuthError::DiscoveryFailed)?;
    if let Some(expected) = well_known_issuer(&url)
        && metadata
            .issuer
            .as_deref()
            .map(|issuer| issuer.trim_end_matches('/'))
            != Some(expected.trim_end_matches('/'))
    {
        return Err(McpAuthError::DiscoveryFailed);
    }
    Ok(metadata)
}

/// The issuer a well-known metadata URL was derived from (RFC 8414 §3.1,
/// OpenID Connect Discovery §4).
fn well_known_issuer(url: &Url) -> Option<String> {
    let path = url.path();
    let suffix = path
        .strip_prefix("/.well-known/oauth-authorization-server")
        .or_else(|| path.strip_prefix("/.well-known/openid-configuration"))
        .or_else(|| path.strip_suffix("/.well-known/openid-configuration"))?;
    if !suffix.is_empty() && !suffix.starts_with('/') {
        return None;
    }
    let origin = url.origin().ascii_serialization();
    Some(format!("{origin}{suffix}"))
}

fn split(scopes: &str) -> Vec<String> {
    scopes.split_whitespace().map(str::to_owned).collect()
}
fn union(first: &[String], second: &[String]) -> Vec<String> {
    let mut scopes = first.to_vec();
    for scope in second {
        if !scopes.contains(scope) {
            scopes.push(scope.clone());
        }
    }
    scopes
}

pub(super) enum Callback {
    Code(String),
    /// The authorization server's RFC 6749 error code.
    Refused(&'static str),
}

/// The callback validation of design §5.4, in order. Any failure here is
/// `CallbackInvalid` and leaves the attempt pending.
pub(super) fn callback(
    callback: &str,
    redirect_uri: &str,
    state: &str,
    issuer: &str,
    iss_required: bool,
) -> Result<Callback, McpAuthError> {
    let invalid = McpAuthError::CallbackInvalid;
    let query = callback
        .strip_prefix(redirect_uri)
        .and_then(|rest| rest.strip_prefix('?'))
        .filter(|query| !query.contains('#'))
        .ok_or(McpAuthError::CallbackInvalid)?;
    let mut parameters = BTreeMap::new();
    for (name, value) in url::form_urlencoded::parse(query.as_bytes()) {
        if parameters.insert(name, value).is_some() {
            return Err(invalid);
        }
    }
    if !parameters
        .get("state")
        .is_some_and(|value| constant_time_eq(value.as_bytes(), state.as_bytes()))
    {
        return Err(invalid);
    }
    match parameters.get("iss") {
        Some(iss) if iss != issuer => return Err(invalid),
        None if iss_required => return Err(invalid),
        _ => {}
    }
    if let Some(error) = parameters.get("error") {
        return Ok(Callback::Refused(error_code(error)));
    }
    parameters
        .get("code")
        .filter(|code| !code.is_empty())
        .map(|code| Callback::Code(code.to_string()))
        .ok_or(invalid)
}

fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
    left.len() == right.len() && left.iter().zip(right).fold(0, |acc, (l, r)| acc | (l ^ r)) == 0
}

/// Registered RFC 6749 and OpenID Connect codes are passed on; anything else
/// is reported generically, so no server text reaches the client.
fn error_code(code: &str) -> &'static str {
    [
        "access_denied",
        "invalid_request",
        "unauthorized_client",
        "unsupported_response_type",
        "invalid_scope",
        "server_error",
        "temporarily_unavailable",
        "invalid_grant",
        "invalid_client",
        "unsupported_grant_type",
        "interaction_required",
        "login_required",
        "consent_required",
        "account_selection_required",
        "invalid_target",
    ]
    .into_iter()
    .find(|known| *known == code)
    .unwrap_or("authorization_error")
}

pub(super) enum Grant<'a> {
    Code { code: &'a str, verifier: &'a str },
    Refresh(&'a str),
}

pub(super) enum TokenError {
    /// `invalid_grant`: the code or refresh token is no longer valid.
    Rejected,
    /// `invalid_client`: the registration is gone.
    InvalidClient,
    /// Another refusal, with its error code.
    Failed(&'static str),
    /// Network failure, timeout, a redirect, 5xx, 429 or a response that is
    /// not an OAuth error: nothing is known to have changed.
    Unavailable,
}

/// One token request (RFC 6749 §4.1.3, §6) with the record's `resource`
/// (RFC 8707) and client authentication. Never logged.
pub(super) async fn token(
    http: &Http,
    endpoint: &str,
    client: &Client,
    resource: &str,
    grant: Grant<'_>,
    requested: &[String],
) -> Result<Tokens, TokenError> {
    let endpoint_url = Url::parse(endpoint).map_err(|_| TokenError::Failed("invalid_target"))?;
    let local = is_loopback_resource(resource);
    let pinned = pinned_http(http, &endpoint_url, local)
        .await
        .map_err(|error| match error {
            TargetError::Untrusted => TokenError::Failed("invalid_target"),
            TargetError::Unavailable => TokenError::Unavailable,
        })?;
    let mut form: Vec<(&str, &str)> = match &grant {
        Grant::Code { code, verifier } => vec![
            ("grant_type", "authorization_code"),
            ("code", code),
            ("code_verifier", verifier),
            ("redirect_uri", &client.redirect_uri),
        ],
        Grant::Refresh(refresh) => {
            vec![("grant_type", "refresh_token"), ("refresh_token", refresh)]
        }
    };
    form.push(("resource", resource));
    let request = authenticate(pinned.post(endpoint_url), &mut form, client);
    let response = form_body(request, &form)
        .header("Accept", "application/json")
        .send()
        .await
        .map_err(|_| TokenError::Unavailable)?;
    let status = response.status();
    if status.is_server_error()
        || status.is_redirection()
        || matches!(
            status,
            StatusCode::TOO_MANY_REQUESTS | StatusCode::REQUEST_TIMEOUT
        )
    {
        return Err(TokenError::Unavailable);
    }
    let bytes = body(response).await.map_err(|_| TokenError::Unavailable)?;
    if !status.is_success() {
        // Only an OAuth error response (RFC 6749 §5.2) is a refusal; anything
        // else says nothing about the grant.
        let error = serde_json::from_slice::<Value>(&bytes)
            .ok()
            .and_then(|value| value.get("error")?.as_str().map(str::to_owned));
        return Err(match error.as_deref() {
            Some("invalid_grant") => TokenError::Rejected,
            Some("invalid_client") => TokenError::InvalidClient,
            Some(code) => TokenError::Failed(error_code(code)),
            None => TokenError::Unavailable,
        });
    }
    let value: Value =
        serde_json::from_slice(&bytes).map_err(|_| TokenError::Failed("invalid_response"))?;
    let string = |name: &str| match value.get(name) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(value)) if value.is_empty() => Ok(None),
        Some(Value::String(value)) if !value.chars().any(char::is_control) => {
            Ok(Some(value.clone()))
        }
        _ => Err(TokenError::Failed("invalid_response")),
    };
    let access_token = string("access_token")?.ok_or(TokenError::Failed("invalid_response"))?;
    if string("token_type")?.is_some_and(|kind| !kind.eq_ignore_ascii_case("bearer")) {
        return Err(TokenError::Failed("invalid_response"));
    }
    let expires_at = match value.get("expires_in") {
        None | Some(Value::Null) => None,
        Some(seconds) => Some(
            seconds
                .as_u64()
                .filter(|seconds| *seconds > 0)
                .and_then(|seconds| seconds.checked_mul(1000))
                .and_then(|ms| now().checked_add(ms))
                .ok_or(TokenError::Failed("invalid_response"))?,
        ),
    };
    Ok(Tokens {
        access_token,
        refresh_token: string("refresh_token")?,
        expires_at,
        // RFC 6749 §5.1: an omitted scope means the request was granted.
        scopes: string("scope")?.map_or_else(|| requested.to_vec(), |scope| split(&scope)),
    })
}

/// RFC 7009 revocation of one token, best effort. Returns whether the
/// authorization server confirmed it.
pub(super) async fn revoke(
    http: &Http,
    endpoint: &str,
    local: bool,
    client: &Client,
    token: &str,
    hint: &str,
) -> bool {
    let Ok(endpoint_url) = Url::parse(endpoint) else {
        return false;
    };
    let Ok(pinned) = pinned_http(http, &endpoint_url, local).await else {
        return false;
    };
    let mut form = vec![("token", token), ("token_type_hint", hint)];
    let request = authenticate(pinned.post(endpoint_url), &mut form, client);
    form_body(request, &form)
        .timeout(REVOCATION_TIMEOUT)
        .send()
        .await
        .is_ok_and(|response| response.status().is_success())
}

fn form_body(
    request: reqwest_mcp::RequestBuilder,
    form: &[(&str, &str)],
) -> reqwest_mcp::RequestBuilder {
    request
        .header(
            reqwest_mcp::header::CONTENT_TYPE,
            "application/x-www-form-urlencoded",
        )
        .body(
            url::form_urlencoded::Serializer::new(String::new())
                .extend_pairs(form)
                .finish(),
        )
}

/// RFC 6749 §2.3.1: Basic credentials are form-encoded before Base64.
fn authenticate<'a>(
    request: reqwest_mcp::RequestBuilder,
    form: &mut Vec<(&'a str, &'a str)>,
    client: &'a Client,
) -> reqwest_mcp::RequestBuilder {
    match (client.auth_method, client.client_secret.as_deref()) {
        (AuthMethod::ClientSecretBasic, Some(secret)) => {
            let encode = |value: &str| {
                url::form_urlencoded::byte_serialize(value.as_bytes()).collect::<String>()
            };
            request.basic_auth(encode(&client.client_id), Some(encode(secret)))
        }
        (AuthMethod::ClientSecretPost, Some(secret)) => {
            form.push(("client_id", &client.client_id));
            form.push(("client_secret", secret));
            request
        }
        _ => {
            form.push(("client_id", &client.client_id));
            request
        }
    }
}
