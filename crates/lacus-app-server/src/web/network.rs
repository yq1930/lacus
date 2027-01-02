use bytes::Bytes;
use flate2::{Decompress, FlushDecompress, Status, write::GzDecoder};
use http_body_util::{BodyExt, Full};
use hyper_util::rt::TokioIo;
use rustls::pki_types::ServerName;
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, HashSet},
    io::Write,
    net::{IpAddr, Ipv4Addr, SocketAddr},
    pin::Pin,
    sync::{Arc, OnceLock},
    task::{Context, Poll},
    time::Duration,
};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf},
    net::TcpStream,
};
use tokio_util::sync::CancellationToken;
use url::Url;

pub const DOWNLOAD_LIMIT: usize = 5 * 1024 * 1024;
const MAX_WIRE_BYTES: usize = DOWNLOAD_LIMIT * 2;
const ERROR_BODY_LIMIT: usize = 4 * 1024;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const RETRY_BACKOFF_DEFAULT_MS: u64 = 500;
const RETRY_BACKOFF_MAX_MS: u64 = 3_000;

struct AbortOnDrop(tokio::task::JoinHandle<()>);
impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WebError {
    pub code: &'static str,
    pub message: String,
}

impl WebError {
    pub fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

impl std::fmt::Display for WebError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}

impl std::error::Error for WebError {}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Diagnostic {
    pub code: &'static str,
    pub message: String,
}

#[derive(Clone)]
pub struct NetworkConfig {
    pub allow_private_hosts: Vec<String>,
    pub proxy: Option<Url>,
    pub proxy_resolve_remote: bool,
}

pub fn hostname(url: &Url) -> String {
    url.host_str()
        .unwrap_or_default()
        .trim_start_matches('[')
        .trim_end_matches(']')
        .to_ascii_lowercase()
        .trim_end_matches('.')
        .to_owned()
}

pub fn parse_url(value: &str) -> Result<Url, WebError> {
    if has_authority_at(value) {
        return Err(WebError::new(
            "invalid_input",
            "User information is not allowed in URLs.",
        ));
    }
    let url = Url::parse(value)
        .map_err(|_| WebError::new("invalid_input", "Expected an absolute HTTP or HTTPS URL."))?;
    if !matches!(url.scheme(), "http" | "https")
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return Err(WebError::new(
            "invalid_input",
            "Expected an HTTP or HTTPS URL without user information.",
        ));
    }
    Ok(url)
}

fn has_authority_at(value: &str) -> bool {
    let lower = value.as_bytes();
    let prefix = if lower.len() >= 7 && lower[..7].eq_ignore_ascii_case(b"http://") {
        7
    } else if lower.len() >= 8 && lower[..8].eq_ignore_ascii_case(b"https://") {
        8
    } else {
        return false;
    };
    let rest = &value[prefix..];
    let authority = match rest.find(['/', '?', '#']) {
        Some(idx) => &rest[..idx],
        None => rest,
    };
    authority.contains('@')
}

pub fn domain(value: &str) -> Option<String> {
    if value.is_empty()
        || value.len() > 253
        || value.chars().any(|c| {
            c.is_whitespace() || matches!(c, '/' | '@' | ':' | '#' | '?' | '%' | '[' | ']' | '\\')
        })
    {
        return None;
    }
    let url = Url::parse(&format!("http://{value}")).ok()?;
    let host = hostname(&url);
    if host.is_empty() || host.len() > 253 {
        return None;
    }
    let valid = host.split('.').all(|label| {
        let bytes = label.as_bytes();
        !bytes.is_empty()
            && bytes.len() <= 63
            && (bytes[0].is_ascii_lowercase() || bytes[0].is_ascii_digit())
            && (bytes[bytes.len() - 1].is_ascii_lowercase()
                || bytes[bytes.len() - 1].is_ascii_digit())
            && bytes
                .iter()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-')
    });
    valid.then_some(host)
}

pub fn proxy_url(value: Option<&str>) -> Result<Option<Url>, WebError> {
    let Some(value) = value else {
        return Ok(None);
    };
    let proxy = parse_url(value)
        .map_err(|_| WebError::new("connect_failed", "The configured proxy is unusable."))?;
    if proxy.path() != "/" || proxy.query().is_some() || proxy.fragment().is_some() {
        return Err(WebError::new(
            "connect_failed",
            "The configured proxy is unusable.",
        ));
    }
    Ok(Some(proxy))
}

/// The proxy for `target_url`: an explicit setting is validated strictly,
/// while an unset setting inherits HTTP(S)_PROXY / ALL_PROXY from the process
/// environment for public hosts outside NO_PROXY and the local/private test
/// namespaces. Unusable environment values are ignored.
pub fn effective_proxy(
    document_proxy: Option<&str>,
    target_url: &Url,
) -> Result<Option<Url>, WebError> {
    if let Some(value) = document_proxy {
        return proxy_url(Some(value));
    }
    Ok(env_proxy(target_url, &hostname(target_url)))
}

fn env_proxy(target_url: &Url, host: &str) -> Option<Url> {
    if std::env::var("LACUS_WEB_IGNORE_ENV_PROXY")
        .is_ok_and(|value| matches!(value.trim().to_ascii_lowercase().as_str(), "1" | "true"))
    {
        return None;
    }
    if !ambient_proxy_eligible(host) || no_proxy_matches(host) {
        return None;
    }
    let scheme_keys: &[&str] = match target_url.scheme() {
        "https" => &["HTTPS_PROXY", "https_proxy"],
        "http" => &["HTTP_PROXY", "http_proxy"],
        _ => return None,
    };
    let mut candidates = Vec::new();
    for key in scheme_keys.iter().chain(["ALL_PROXY", "all_proxy"].iter()) {
        if let Ok(value) = std::env::var(key) {
            let value = value.trim();
            if !value.is_empty() {
                candidates.push(value.to_owned());
            }
        }
    }
    candidates
        .into_iter()
        .find_map(|value| proxy_url(Some(&value)).ok().flatten())
}

fn is_restricted_hostname(host: &str) -> bool {
    matches!(
        host,
        "localhost"
            | "metadata"
            | "metadata.google.internal"
            | "metadata.goog"
            | "instance-data"
    ) || [".localhost", ".local", ".internal", ".home.arpa"]
        .iter()
        .any(|suffix| host.ends_with(suffix))
}

fn ambient_proxy_eligible(host: &str) -> bool {
    if host.is_empty() {
        return false;
    }
    if let Ok(ip) = host.parse::<IpAddr>() {
        return is_public_ip(ip);
    }
    if !host.contains('.') || is_restricted_hostname(host) || matches!(host, "test" | "local" | "invalid") {
        return false;
    }
    ![".test", ".invalid"]
        .iter()
        .any(|suffix| host.ends_with(suffix))
}

fn no_proxy_matches(host: &str) -> bool {
    ["NO_PROXY", "no_proxy"].iter().any(|key| {
        std::env::var(key).is_ok_and(|value| {
            value
                .split(',')
                .any(|entry| no_proxy_entry_matches(host, entry))
        })
    })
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
    if pattern.contains('/') {
        return host.parse::<IpAddr>().ok().is_some_and(|host_ip| {
            let eff = effective_ip(host_ip);
            Cidr::parse(&pattern)
                .is_some_and(|cidr| cidr.matches(host_ip) || cidr.matches(eff))
        });
    }
    if let (Ok(host_ip), Ok(pattern_ip)) = (host.parse::<IpAddr>(), pattern.parse::<IpAddr>()) {
        return effective_ip(host_ip) == effective_ip(pattern_ip);
    }
    host == pattern || host.ends_with(&format!(".{pattern}"))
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

/// Parses a bare IP literal (`127.0.0.1`, `::1`, `[::1]`) for `allowPrivateHosts`.
fn parse_private_ip_literal(entry: &str) -> Option<IpAddr> {
    let trimmed = entry.trim();
    if trimmed.is_empty() || trimmed.contains('/') {
        return None;
    }
    let bare = trimmed
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(trimmed);
    bare.parse::<IpAddr>().ok()
}

/// Whether `host` is covered by an `allowPrivateHosts` entry (exact hostname,
/// bare IP literal, or CIDR for a literal address).
pub fn listed_private_host(host: &str, entries: &[String]) -> bool {
    let host_ip = host.parse::<IpAddr>().ok();
    entries.iter().any(|entry| {
        if entry.contains('/') {
            host_ip.is_some_and(|ip| Cidr::parse(entry).is_some_and(|cidr| cidr.matches(ip)))
        } else if let Some(entry_ip) = parse_private_ip_literal(entry) {
            host_ip.is_some_and(|ip| effective_ip(ip) == effective_ip(entry_ip))
        } else {
            domain(entry).as_deref() == Some(host)
        }
    })
}

#[derive(Clone, Copy)]
enum Cidr {
    V4(u32, u32),
    V6(u128, u32),
}

impl Cidr {
    fn parse(raw: &str) -> Option<Self> {
        let (addr_part, prefix_part) = raw.split_once('/')?;
        if prefix_part.is_empty() || !prefix_part.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let prefix: u32 = prefix_part.parse().ok()?;
        match addr_part.parse::<IpAddr>().ok()? {
            IpAddr::V4(v4) if prefix <= 32 => Some(Self::V4(u32::from(v4), prefix)),
            IpAddr::V6(v6) if prefix <= 128 => Some(Self::V6(u128::from(v6), prefix)),
            _ => None,
        }
    }

    fn matches(self, ip: IpAddr) -> bool {
        match (self, ip) {
            (Self::V4(net, bits), IpAddr::V4(v4)) => {
                let mask = if bits == 0 { 0 } else { !0u32 << (32 - bits) };
                (u32::from(v4) & mask) == (net & mask)
            }
            (Self::V6(net, bits), IpAddr::V6(v6)) => {
                let mask = if bits == 0 { 0 } else { !0u128 << (128 - bits) };
                (u128::from(v6) & mask) == (net & mask)
            }
            _ => false,
        }
    }
}

fn effective_ip(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V4(v4) => IpAddr::V4(v4),
        IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                return IpAddr::V4(v4);
            }
            if v6.is_loopback() || v6.is_unspecified() {
                return IpAddr::V6(v6);
            }
            let octets = v6.octets();
            if octets[..12].iter().all(|&b| b == 0) {
                return IpAddr::V4(Ipv4Addr::new(
                    octets[12], octets[13], octets[14], octets[15],
                ));
            }
            IpAddr::V6(v6)
        }
    }
}

const BENCHMARK_V4: Cidr = Cidr::V4(0xc612_0000, 15);

pub(crate) fn is_public_ip(ip: IpAddr) -> bool {
    match effective_ip(ip) {
        IpAddr::V4(v4) => {
            let bits = u32::from(v4);
            const NON_PUBLIC_V4: &[Cidr] = &[
                Cidr::V4(0x0000_0000, 8),
                Cidr::V4(0x0a00_0000, 8),
                Cidr::V4(0x6440_0000, 10),
                Cidr::V4(0x7f00_0000, 8),
                Cidr::V4(0xa9fe_0000, 16),
                Cidr::V4(0xac10_0000, 12),
                Cidr::V4(0xc000_0000, 24),
                Cidr::V4(0xc000_0200, 24),
                Cidr::V4(0xc058_6300, 24),
                Cidr::V4(0xc0a8_0000, 16),
                BENCHMARK_V4,
                Cidr::V4(0xc633_6400, 24),
                Cidr::V4(0xcb00_7100, 24),
                Cidr::V4(0xe000_0000, 4),
                Cidr::V4(0xf000_0000, 4),
            ];
            !NON_PUBLIC_V4
                .iter()
                .any(|cidr| cidr.matches(IpAddr::V4(Ipv4Addr::from(bits))))
        }
        IpAddr::V6(v6) => {
            let octets = v6.octets();
            if (octets[0] & 0xe0) != 0x20 {
                return false;
            }
            const NON_PUBLIC_V6: &[Cidr] = &[
                Cidr::V6(0x2001_0000_0000_0000_0000_0000_0000_0000, 23),
                Cidr::V6(0x2001_0db8_0000_0000_0000_0000_0000_0000, 32),
                Cidr::V6(0x2002_0000_0000_0000_0000_0000_0000_0000, 16),
                Cidr::V6(0x3fff_0000_0000_0000_0000_0000_0000_0000, 20),
            ];
            !NON_PUBLIC_V6
                .iter()
                .any(|cidr| cidr.matches(IpAddr::V6(v6)))
        }
    }
}

struct Policy {
    allowed_host: bool,
    ranges: Vec<Cidr>,
}

impl Policy {
    fn new(
        host: &str,
        entries: &[String],
        diagnostics: &mut Vec<Diagnostic>,
    ) -> Result<Self, WebError> {
        let mut hosts = HashSet::new();
        let mut ranges = Vec::new();
        let mut invalid = false;
        for entry in entries {
            if entry.contains('/') {
                if let Some(cidr) = Cidr::parse(entry) {
                    ranges.push(cidr);
                } else {
                    invalid = true;
                }
            } else if let Some(ip) = parse_private_ip_literal(entry) {
                match effective_ip(ip) {
                    IpAddr::V4(v4) => ranges.push(Cidr::V4(u32::from(v4), 32)),
                    IpAddr::V6(v6) => ranges.push(Cidr::V6(u128::from(v6), 128)),
                }
            } else if let Some(valid) = domain(entry) {
                hosts.insert(valid);
            } else {
                invalid = true;
            }
        }
        if invalid {
            diagnostics.push(Diagnostic {
                code: "invalid_private_host",
                message: "Ignored an invalid private-host exception.".into(),
            });
        }
        let allowed_host = hosts.contains(host);
        if !allowed_host && is_restricted_hostname(host) {
            return Err(WebError::new(
                "blocked_address",
                "Local, internal, or metadata hostnames are blocked.",
            ));
        }
        Ok(Self {
            allowed_host,
            ranges,
        })
    }

    fn check(&self, addresses: &[IpAddr]) -> Result<(), WebError> {
        for &address in addresses {
            let eff = effective_ip(address);
            let permitted = self.allowed_host
                || self
                    .ranges
                    .iter()
                    .any(|cidr| cidr.matches(address) || cidr.matches(eff));
            if !permitted && !is_public_ip(address) {
                if BENCHMARK_V4.matches(eff) {
                    return Err(WebError::new(
                        "blocked_address",
                        "Reserved benchmark addresses are blocked. If using Fake-IP DNS, configure real-address DNS answers or an explicit trusted-host exception; see docs/design/plugins/Web.md (Address policy).",
                    ));
                }
                return Err(WebError::new(
                    "blocked_address",
                    "Non-public addresses are blocked.",
                ));
            }
        }
        Ok(())
    }
}

/// Names the library tests resolve without the system resolver. A hostname
/// absent from the map uses the system resolver.
#[cfg(test)]
mod test_dns {
    use std::net::IpAddr;
    use std::sync::Mutex;

    #[derive(Clone)]
    pub enum Answer {
        Ips(Vec<IpAddr>),
        Hang,
    }

    struct Slot {
        answer: Answer,
        hits: usize,
    }

    static MAP: Mutex<Option<std::collections::HashMap<String, Slot>>> = Mutex::new(None);

    pub fn insert(host: &str, answer: Answer) {
        let mut guard = MAP.lock().unwrap();
        guard
            .get_or_insert_with(std::collections::HashMap::new)
            .insert(host.to_owned(), Slot { answer, hits: 0 });
    }

    pub fn remove(host: &str) {
        if let Some(map) = MAP.lock().unwrap().as_mut() {
            map.remove(host);
        }
    }

    pub fn hits(host: &str) -> usize {
        MAP.lock()
            .unwrap()
            .as_ref()
            .and_then(|map| map.get(host))
            .map(|slot| slot.hits)
            .unwrap_or(0)
    }

    pub fn lookup(host: &str) -> Option<Answer> {
        let mut guard = MAP.lock().unwrap();
        let slot = guard.as_mut()?.get_mut(host)?;
        slot.hits += 1;
        Some(slot.answer.clone())
    }
}

async fn resolve_addresses(
    host: &str,
    cancel: &CancellationToken,
) -> Result<Vec<IpAddr>, WebError> {
    if cancel.is_cancelled() {
        return Err(WebError::new("cancelled", "Call cancelled."));
    }
    if let Ok(ip) = host.parse::<IpAddr>() {
        return Ok(vec![ip]);
    }
    #[cfg(test)]
    if let Some(answer) = test_dns::lookup(host) {
        return match answer {
            test_dns::Answer::Hang => std::future::pending().await,
            test_dns::Answer::Ips(ips) if ips.is_empty() => {
                Err(WebError::new("dns_failed", "The host has no addresses."))
            }
            test_dns::Answer::Ips(ips) => Ok(ips),
        };
    }
    let resolved: Vec<IpAddr> = tokio::select! {
        _ = cancel.cancelled() => return Err(WebError::new("cancelled", "Call cancelled.")),
        res = tokio::net::lookup_host((host, 0)) => {
            res.map_err(|_| WebError::new("dns_failed", "The host could not be resolved."))?
                .map(|addr| addr.ip())
                .collect()
        }
    };
    if resolved.is_empty() {
        return Err(WebError::new("dns_failed", "The host has no addresses."));
    }
    Ok(resolved)
}

pub trait AsyncStream: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> AsyncStream for T {}

struct PrebufferedStream<S> {
    prefix: Bytes,
    inner: S,
}

impl<S: AsyncRead + Unpin> AsyncRead for PrebufferedStream<S> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        if !self.prefix.is_empty() {
            let n = self.prefix.len().min(buf.remaining());
            buf.put_slice(&self.prefix.split_to(n));
            return Poll::Ready(Ok(()));
        }
        Pin::new(&mut self.inner).poll_read(cx, buf)
    }
}

impl<S: AsyncWrite + Unpin> AsyncWrite for PrebufferedStream<S> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        Pin::new(&mut self.inner).poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

fn tls_config() -> Result<Arc<rustls::ClientConfig>, WebError> {
    static CONFIG: OnceLock<Result<Arc<rustls::ClientConfig>, WebError>> = OnceLock::new();
    CONFIG
        .get_or_init(|| {
            let mut store = rustls::RootCertStore::empty();
            store.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
            for cert in rustls_native_certs::load_native_certs().certs {
                let _ = store.add(cert);
            }
            let provider = Arc::new(rustls::crypto::ring::default_provider());
            let config = rustls::ClientConfig::builder_with_provider(provider)
                .with_safe_default_protocol_versions()
                .map_err(|_| {
                    WebError::new("tls_failed", "TLS verification or negotiation failed.")
                })?
                .with_root_certificates(store)
                .with_no_client_auth();
            Ok(Arc::new(config))
        })
        .clone()
}

async fn connect_tls(
    stream: Box<dyn AsyncStream>,
    host: &str,
) -> Result<Box<dyn AsyncStream>, WebError> {
    let config = tls_config()?;
    let connector = tokio_rustls::TlsConnector::from(config);
    let server_name = ServerName::try_from(host.to_owned())
        .map_err(|_| WebError::new("tls_failed", "TLS verification or negotiation failed."))?;
    let tls_stream = connector
        .connect(server_name, stream)
        .await
        .map_err(|_| WebError::new("tls_failed", "TLS verification or negotiation failed."))?;
    Ok(Box::new(tls_stream))
}

async fn open_tunnel(proxy: &Url, ip: IpAddr, port: u16) -> Result<Box<dyn AsyncStream>, WebError> {
    let authority = match ip {
        IpAddr::V4(v4) => format!("{v4}:{port}"),
        IpAddr::V6(v6) => format!("[{v6}]:{port}"),
    };
    open_tunnel_authority(proxy, &authority).await
}

async fn open_tunnel_host(
    proxy: &Url,
    host: &str,
    port: u16,
) -> Result<Box<dyn AsyncStream>, WebError> {
    open_tunnel_authority(proxy, &format!("{host}:{port}")).await
}

async fn open_tunnel_authority(
    proxy: &Url,
    authority: &str,
) -> Result<Box<dyn AsyncStream>, WebError> {
    let proxy_host = hostname(proxy);
    let proxy_port = proxy
        .port_or_known_default()
        .ok_or_else(|| WebError::new("connect_failed", "The configured proxy is unusable."))?;
    let proxy_addrs: Vec<SocketAddr> = if let Ok(pip) = proxy_host.parse::<IpAddr>() {
        vec![SocketAddr::new(pip, proxy_port)]
    } else {
        let addrs: Vec<SocketAddr> = tokio::net::lookup_host((proxy_host.as_str(), proxy_port))
            .await
            .map_err(|_| WebError::new("connect_failed", "The connection failed."))?
            .collect();
        if addrs.is_empty() {
            return Err(WebError::new("connect_failed", "The connection failed."));
        }
        addrs
    };
    const PER_ADDR_CONNECT_TIMEOUT: Duration = Duration::from_secs(3);
    let multi = proxy_addrs.len() > 1;
    let mut tcp = None;
    for addr in proxy_addrs {
        let connected = if multi {
            tokio::time::timeout(PER_ADDR_CONNECT_TIMEOUT, TcpStream::connect(addr))
                .await
                .ok()
                .and_then(Result::ok)
        } else {
            TcpStream::connect(addr).await.ok()
        };
        if let Some(stream) = connected {
            tcp = Some(stream);
            break;
        }
    }
    let tcp = tcp.ok_or_else(|| WebError::new("connect_failed", "The connection failed."))?;
    let mut stream: Box<dyn AsyncStream> = if proxy.scheme() == "https" {
        connect_tls(Box::new(tcp), &proxy_host).await?
    } else {
        Box::new(tcp)
    };
    let req = format!("CONNECT {authority} HTTP/1.1\r\nHost: {authority}\r\n\r\n");
    stream
        .write_all(req.as_bytes())
        .await
        .map_err(|_| WebError::new("connect_failed", "The connection failed."))?;
    stream
        .flush()
        .await
        .map_err(|_| WebError::new("connect_failed", "The connection failed."))?;
    let mut buf = Vec::with_capacity(256);
    let mut scratch = [0u8; 1024];
    let header_end = loop {
        if buf.len() > 16 * 1024 {
            return Err(WebError::new(
                "connect_failed",
                "The proxy refused the tunnel.",
            ));
        }
        let n = stream
            .read(&mut scratch)
            .await
            .map_err(|_| WebError::new("connect_failed", "The proxy refused the tunnel."))?;
        if n == 0 {
            return Err(WebError::new(
                "connect_failed",
                "The proxy refused the tunnel.",
            ));
        }
        buf.extend_from_slice(&scratch[..n]);
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos + 4;
        }
    };
    let head_str = std::str::from_utf8(&buf[..header_end])
        .map_err(|_| WebError::new("connect_failed", "The proxy refused the tunnel."))?;
    let status_line = head_str.lines().next().unwrap_or_default();
    let status: u16 = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    if status != 200 {
        return Err(WebError::new(
            "connect_failed",
            "The proxy refused the tunnel.",
        ));
    }
    let remainder = Bytes::copy_from_slice(&buf[header_end..]);
    Ok(Box::new(PrebufferedStream {
        prefix: remainder,
        inner: stream,
    }))
}

pub struct Response {
    pub status: u16,
    pub content_type: String,
    pub location: Option<String>,
    pub body: Vec<u8>,
    pub download_limited: bool,
    pub retry_after_ms: Option<u64>,
}

struct CappedBuffer {
    buf: Vec<u8>,
    limit: usize,
    limited: bool,
}

impl CappedBuffer {
    fn new(limit: usize) -> Self {
        Self {
            buf: Vec::new(),
            limit,
            limited: false,
        }
    }
}

impl Write for CappedBuffer {
    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
        let remaining = self.limit.saturating_sub(self.buf.len());
        if data.len() > remaining {
            self.buf.extend_from_slice(&data[..remaining]);
            self.limited = true;
            return Err(std::io::Error::other("download limit reached"));
        }
        if remaining > 0 {
            self.buf.extend_from_slice(data);
        }
        Ok(data.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

struct Inflate {
    decompress: Decompress,
    out: CappedBuffer,
    ended: bool,
}

impl Inflate {
    fn new(zlib_header: bool, limit: usize) -> Self {
        Self {
            decompress: Decompress::new(zlib_header),
            out: CappedBuffer::new(limit),
            ended: false,
        }
    }

    fn push(&mut self, mut input: &[u8]) -> Result<bool, flate2::DecompressError> {
        let mut scratch = [0u8; 16 * 1024];
        while !self.ended && !self.out.limited {
            let (read, written) = (self.decompress.total_in(), self.decompress.total_out());
            let status = self
                .decompress
                .decompress(input, &mut scratch, FlushDecompress::None)?;
            let read = (self.decompress.total_in() - read) as usize;
            let written = (self.decompress.total_out() - written) as usize;
            let _ = self.out.write(&scratch[..written]);
            input = &input[read..];
            self.ended = status == Status::StreamEnd;
            if read == 0 && written == 0 {
                break;
            }
        }
        Ok(self.out.limited)
    }

    fn finish(self) -> Result<(Vec<u8>, bool), WebError> {
        if !self.ended && !self.out.limited {
            return Err(WebError::new("connect_failed", "The connection failed."));
        }
        Ok((self.out.buf, self.out.limited))
    }
}

enum Decoder {
    Identity(CappedBuffer),
    Gzip(GzDecoder<CappedBuffer>),
    Deflate {
        inflate: Inflate,
        raw: bool,
        compressed: Vec<u8>,
    },
}

impl Decoder {
    fn new(encoding: Option<&str>, limit: usize) -> Result<Self, WebError> {
        match encoding.map(|s| s.trim().to_ascii_lowercase()).as_deref() {
            None | Some("") | Some("identity") => Ok(Self::Identity(CappedBuffer::new(limit))),
            Some("gzip" | "x-gzip") => Ok(Self::Gzip(GzDecoder::new(CappedBuffer::new(limit)))),
            Some("deflate") => Ok(Self::Deflate {
                inflate: Inflate::new(true, limit),
                raw: false,
                compressed: Vec::new(),
            }),
            _ => Err(WebError::new(
                "connect_failed",
                "The response encoding is unsupported.",
            )),
        }
    }

    fn push(&mut self, chunk: &[u8]) -> Result<bool, WebError> {
        match self {
            Self::Identity(cap) => {
                let _ = cap.write(chunk);
                Ok(cap.limited)
            }
            Self::Gzip(gz) => {
                if gz.get_ref().limited {
                    return Ok(true);
                }
                if gz.write_all(chunk).is_err() && !gz.get_ref().limited {
                    return Err(WebError::new("connect_failed", "The connection failed."));
                }
                if !gz.get_ref().limited {
                    let _ = gz.flush();
                }
                Ok(gz.get_ref().limited)
            }
            Self::Deflate {
                inflate,
                raw,
                compressed,
            } => {
                let failed = || WebError::new("connect_failed", "The connection failed.");
                if *raw {
                    return inflate.push(chunk).map_err(|_| failed());
                }
                if compressed.len() < 64 * 1024 {
                    compressed.extend_from_slice(chunk);
                }
                match inflate.push(chunk) {
                    Ok(limited) => Ok(limited),
                    Err(_) => {
                        *raw = true;
                        *inflate = Inflate::new(false, inflate.out.limit);
                        let replay = std::mem::take(compressed);
                        inflate.push(&replay).map_err(|_| failed())
                    }
                }
            }
        }
    }

    fn finish(self) -> Result<(Vec<u8>, bool), WebError> {
        match self {
            Self::Identity(cap) => Ok((cap.buf, cap.limited)),
            Self::Gzip(mut gz) => {
                let mut limited = gz.get_ref().limited;
                if !limited {
                    let finished = gz.try_finish();
                    limited = gz.get_ref().limited;
                    if finished.is_err() && !limited {
                        return Err(WebError::new("connect_failed", "The connection failed."));
                    }
                }
                let buf = std::mem::take(&mut gz.get_mut().buf);
                Ok((buf, limited))
            }
            Self::Deflate { inflate, .. } => inflate.finish(),
        }
    }
}

pub async fn get(
    url: &Url,
    config: &NetworkConfig,
    cancel: &CancellationToken,
    diagnostics: &mut Vec<Diagnostic>,
    headers: &HashMap<String, String>,
) -> Result<Response, WebError> {
    send(
        http::Method::GET,
        url,
        Bytes::new(),
        config,
        cancel,
        diagnostics,
        headers,
    )
    .await
}

/// Sends `body` as JSON under the same address policy and limits as [`get`].
pub async fn post_json(
    url: &Url,
    body: &serde_json::Value,
    config: &NetworkConfig,
    cancel: &CancellationToken,
    diagnostics: &mut Vec<Diagnostic>,
    headers: &HashMap<String, String>,
) -> Result<Response, WebError> {
    let mut headers = headers.clone();
    headers.insert("Content-Type".to_owned(), "application/json".to_owned());
    send(
        http::Method::POST,
        url,
        Bytes::from(body.to_string()),
        config,
        cancel,
        diagnostics,
        &headers,
    )
    .await
}

/// Sends `body` as a URL-encoded form under the same address policy and limits
/// as [`get`].
pub async fn post_form(
    url: &Url,
    body: &str,
    config: &NetworkConfig,
    cancel: &CancellationToken,
    diagnostics: &mut Vec<Diagnostic>,
    headers: &HashMap<String, String>,
) -> Result<Response, WebError> {
    let mut headers = headers.clone();
    headers.insert(
        "Content-Type".to_owned(),
        "application/x-www-form-urlencoded".to_owned(),
    );
    send(
        http::Method::POST,
        url,
        Bytes::from(body.to_owned()),
        config,
        cancel,
        diagnostics,
        &headers,
    )
    .await
}

async fn send(
    method: http::Method,
    url: &Url,
    body: Bytes,
    config: &NetworkConfig,
    cancel: &CancellationToken,
    diagnostics: &mut Vec<Diagnostic>,
    headers: &HashMap<String, String>,
) -> Result<Response, WebError> {
    let first = send_once(
        method.clone(),
        url,
        body.clone(),
        config,
        cancel,
        diagnostics,
        headers,
    )
    .await;
    let retry_ms = match &first {
        Ok(response) if transient_status(response.status) => Some(
            response
                .retry_after_ms
                .unwrap_or(RETRY_BACKOFF_DEFAULT_MS)
                .min(RETRY_BACKOFF_MAX_MS),
        ),
        Err(error) if transport_reset(error) => Some(RETRY_BACKOFF_DEFAULT_MS),
        _ => None,
    };
    let Some(retry_ms) = retry_ms else {
        return first;
    };
    if cancel.is_cancelled() {
        return Err(WebError::new("cancelled", "Call cancelled."));
    }
    tokio::select! {
        _ = cancel.cancelled() => return Err(WebError::new("cancelled", "Call cancelled.")),
        () = tokio::time::sleep(Duration::from_millis(retry_ms)) => {}
    }
    send_once(method, url, body, config, cancel, diagnostics, headers).await
}

fn transient_status(status: u16) -> bool {
    matches!(status, 429 | 502 | 503 | 504)
}

fn transport_reset(error: &WebError) -> bool {
    error.code == "connect_failed" && error.message == "The connection failed."
}

fn parse_retry_after_ms(value: &str) -> Option<u64> {
    let value = value.trim();
    if value.is_empty() {
        return None;
    }
    if let Ok(seconds) = value.parse::<u64>() {
        return Some(seconds.saturating_mul(1000));
    }
    value.parse::<f64>().ok().and_then(|seconds| {
        (seconds.is_finite() && seconds >= 0.0)
            .then(|| (seconds * 1000.0).round().min(u64::MAX as f64) as u64)
    })
}

async fn send_once(
    method: http::Method,
    url: &Url,
    body: Bytes,
    config: &NetworkConfig,
    cancel: &CancellationToken,
    diagnostics: &mut Vec<Diagnostic>,
    headers: &HashMap<String, String>,
) -> Result<Response, WebError> {
    let host = hostname(url);
    let policy = Policy::new(&host, &config.allow_private_hosts, diagnostics)?;
    let port = url
        .port_or_known_default()
        .ok_or_else(|| WebError::new("invalid_input", "Expected an absolute HTTP or HTTPS URL."))?;
    let connect_phase = async {
        let proxy = config.proxy.as_ref();
        if let Some(proxy) = proxy
            && is_tunnel_hostname(&host)
            && config.proxy_resolve_remote
        {
            let base_stream = open_tunnel_host(proxy, &host, port).await?;
            return if url.scheme() == "https" {
                connect_tls(base_stream, &host).await
            } else {
                Ok(base_stream)
            };
        }
        let resolved = resolve_addresses(&host, cancel).await;
        // Only Fake-IP synthetic DNS (`198.18.0.0/15`, e.g. Clash/Mihomo/Surge)
        // must tunnel by hostname because a proxy cannot connect to a local
        // Fake-IP literal. Normal public domains pin the locally validated IP
        // via `open_tunnel(proxy, ip, port)` (while keeping HTTP `Host` and TLS
        // SNI as `&host`) so DNS rebinding / split-horizon cannot bypass SSRF
        // validation through a proxy.
        let proxy_is_loopback = proxy.is_some_and(|p| {
            let proxy_host = hostname(p);
            proxy_host == "localhost"
                || proxy_host
                    .parse::<IpAddr>()
                    .is_ok_and(|ip| effective_ip(ip).is_loopback())
        });
        let use_host_tunnel = if proxy.is_some() && is_tunnel_hostname(&host) {
            match &resolved {
                Ok(ips) => {
                    let all_benchmark = proxy_is_loopback
                        && !ips.is_empty()
                        && ips.iter().all(|ip| BENCHMARK_V4.matches(effective_ip(*ip)));
                    if all_benchmark {
                        true
                    } else {
                        policy.check(ips)?;
                        false
                    }
                }
                Err(err) => return Err(err.clone()),
            }
        } else {
            false
        };
        if use_host_tunnel {
            let proxy = proxy.expect("proxy is active");
            let base_stream = open_tunnel_host(proxy, &host, port).await?;
            return if url.scheme() == "https" {
                connect_tls(base_stream, &host).await
            } else {
                Ok(base_stream)
            };
        }
        let ips = resolved?;
        policy.check(&ips)?;
        const PER_ADDR_CONNECT_TIMEOUT: Duration = Duration::from_secs(3);
        let multi = ips.len() > 1;
        let mut last_err = WebError::new("connect_failed", "The connection failed.");
        for ip in ips {
            let attempt = async {
                let base_stream: Box<dyn AsyncStream> = if let Some(proxy) = &config.proxy {
                    open_tunnel(proxy, ip, port).await?
                } else {
                    let tcp = TcpStream::connect(SocketAddr::new(ip, port))
                        .await
                        .map_err(|_| WebError::new("connect_failed", "The connection failed."))?;
                    Box::new(tcp)
                };
                if url.scheme() == "https" {
                    connect_tls(base_stream, &host).await
                } else {
                    Ok(base_stream)
                }
            };
            let outcome = if multi {
                match tokio::time::timeout(PER_ADDR_CONNECT_TIMEOUT, attempt).await {
                    Ok(result) => result,
                    Err(_) => Err(WebError::new("timeout", "Connection timed out.")),
                }
            } else {
                attempt.await
            };
            match outcome {
                Ok(stream) => return Ok(stream),
                Err(err) => {
                    if cancel.is_cancelled() {
                        return Err(WebError::new("cancelled", "Call cancelled."));
                    }
                    last_err = err;
                }
            }
        }
        Err(last_err)
    };
    let stream = tokio::select! {
        _ = cancel.cancelled() => return Err(WebError::new("cancelled", "Call cancelled.")),
        res = tokio::time::timeout(CONNECT_TIMEOUT, connect_phase) => {
            res.map_err(|_| WebError::new("timeout", "Connection timed out."))??
        }
    };
    if cancel.is_cancelled() {
        return Err(WebError::new("cancelled", "Call cancelled."));
    }
    let handshake = tokio::time::timeout(
        CONNECT_TIMEOUT,
        hyper::client::conn::http1::handshake(TokioIo::new(stream)),
    );
    let (mut sender, conn) = tokio::select! {
        biased;
        _ = cancel.cancelled() => return Err(WebError::new("cancelled", "Call cancelled.")),
        result = handshake => result
            .map_err(|_| WebError::new("timeout", "Connection timed out."))?
            .map_err(|_| WebError::new("connect_failed", "The connection failed."))?,
    };
    let _conn_task = AbortOnDrop(tokio::spawn(async move {
        let _ = conn.await;
    }));
    async {
        let path_and_query = match url.query() {
            Some(q) => format!("{}?{q}", url.path()),
            None => url.path().to_owned(),
        };
        let host_header = match url.port() {
            Some(p) => format!("{}:{p}", url.host_str().unwrap_or_default()),
            None => url.host_str().unwrap_or_default().to_owned(),
        };
        let header = |name: &str| {
            headers
                .iter()
                .find(|(key, _)| key.eq_ignore_ascii_case(name))
                .map(|(_, value)| value.as_str())
        };
        let accept = header("accept").unwrap_or(
            "text/markdown, text/html;q=0.9, text/plain;q=0.8, application/json;q=0.8, application/xml;q=0.7, */*;q=0.1",
        );
        let user_agent = header("user-agent")
            .map(str::to_owned)
            .unwrap_or_else(|| format!("lacus-web/{}", env!("CARGO_PKG_VERSION")));
        let accept_encoding = header("accept-encoding").unwrap_or("gzip, deflate, identity");
        let mut builder = http::Request::builder()
            .method(method)
            .uri(path_and_query)
            .header("Host", host_header)
            .header("User-Agent", user_agent)
            .header("Accept", accept)
            .header("Accept-Encoding", accept_encoding)
            .header("Connection", "close");
        for (k, v) in headers {
            if ["accept", "accept-encoding", "user-agent"]
                .iter()
                .any(|name| k.eq_ignore_ascii_case(name))
            {
                continue;
            }
            builder = builder.header(k.as_str(), v.as_str());
        }
        let req = builder
            .body(Full::new(body))
            .map_err(|_| WebError::new("connect_failed", "The connection failed."))?;
        let response = tokio::select! {
            _ = cancel.cancelled() => return Err(WebError::new("cancelled", "Call cancelled.")),
            res = sender.send_request(req) => res.map_err(|_| WebError::new("connect_failed", "The connection failed."))?,
        };
        let status = response.status().as_u16();
        let content_type = response
            .headers()
            .get(http::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("application/octet-stream")
            .to_owned();
        let location = response
            .headers()
            .get(http::header::LOCATION)
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned);
        let success = (200..300).contains(&status);
        let retry_after_ms = response
            .headers()
            .get(http::header::RETRY_AFTER)
            .and_then(|value| value.to_str().ok())
            .and_then(parse_retry_after_ms);
        let limit = if success {
            DOWNLOAD_LIMIT
        } else {
            ERROR_BODY_LIMIT
        };
        let encoding = response
            .headers()
            .get(http::header::CONTENT_ENCODING)
            .and_then(|v| v.to_str().ok());
        let mut decoder = match Decoder::new(encoding, limit) {
            Ok(decoder) => decoder,
            Err(err) if success => return Err(err),
            Err(_) => Decoder::Identity(CappedBuffer::new(limit)),
        };
        let mut body_stream = response.into_body();
        let mut raw = Vec::new();
        let mut decode_failed = false;
        let mut wire_bytes = 0usize;
        loop {
            let next_frame = tokio::select! {
                _ = cancel.cancelled() => return Err(WebError::new("cancelled", "Call cancelled.")),
                frame = body_stream.frame() => frame,
            };
            let Some(frame) = next_frame else {
                break;
            };
            let frame = match frame {
                Ok(frame) => frame,
                Err(_) if success => {
                    return Err(WebError::new("connect_failed", "The connection failed."));
                }
                Err(_) => break,
            };
            if let Ok(data) = frame.into_data() {
                wire_bytes = wire_bytes.saturating_add(data.len());
                if wire_bytes > MAX_WIRE_BYTES {
                    return Err(WebError::new(
                        "connect_failed",
                        "The response exceeded the size limit.",
                    ));
                }
                if !success {
                    let remaining = ERROR_BODY_LIMIT.saturating_sub(raw.len());
                    if remaining > 0 {
                        raw.extend_from_slice(&data[..data.len().min(remaining)]);
                    }
                }
                match decoder.push(&data) {
                    Ok(limited) => {
                        if limited {
                            break;
                        }
                    }
                    Err(err) if success => return Err(err),
                    Err(_) => {
                        decode_failed = true;
                        break;
                    }
                }
            }
        }
        let (body, download_limited) = if decode_failed {
            (raw, false)
        } else {
            match decoder.finish() {
                Ok((body, limited)) => (body, success && limited),
                Err(err) if success => return Err(err),
                Err(_) => (raw, false),
            }
        };
        Ok(Response {
            status,
            content_type,
            location,
            body,
            download_limited,
            retry_after_ms,
        })
    }
    .await
}

fn is_tunnel_hostname(host: &str) -> bool {
    !host.is_empty()
        && host.contains('.')
        && !is_restricted_hostname(host)
        && host.parse::<IpAddr>().is_err()
        && domain(host).as_deref() == Some(host)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::sync::Arc;
    use std::time::Duration;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::{TcpListener, TcpStream};
    use tokio_util::sync::CancellationToken;
    use url::Url;

    struct Dns(&'static str);

    impl Drop for Dns {
        fn drop(&mut self) {
            test_dns::remove(self.0);
        }
    }

    fn dns(host: &'static str, ips: &[&str]) -> Dns {
        test_dns::insert(
            host,
            test_dns::Answer::Ips(ips.iter().map(|ip| ip.parse().unwrap()).collect()),
        );
        Dns(host)
    }

    async fn read_head(socket: &mut TcpStream) -> (String, Vec<u8>) {
        let mut buf = Vec::new();
        let mut tmp = [0u8; 1024];
        let end = loop {
            let n = socket.read(&mut tmp).await.unwrap();
            assert!(n > 0, "peer closed before headers");
            buf.extend_from_slice(&tmp[..n]);
            if let Some(pos) = buf.windows(4).position(|part| part == b"\r\n\r\n") {
                break pos + 4;
            }
            assert!(buf.len() < 16 * 1024);
        };
        let head = String::from_utf8(buf[..end].to_vec()).unwrap();
        let rest = buf[end..].to_vec();
        (head, rest)
    }

    fn config(host: &str, proxy: Option<&str>) -> NetworkConfig {
        NetworkConfig {
            allow_private_hosts: vec![host.to_owned()],
            proxy: proxy_url(proxy).unwrap(),
            proxy_resolve_remote: false,
        }
    }

    async fn origin() -> (
        TcpListener,
        std::net::SocketAddr,
        Arc<std::sync::Mutex<String>>,
    ) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let seen = Arc::new(std::sync::Mutex::new(String::new()));
        (listener, address, seen)
    }

    fn serve_origin(
        listener: TcpListener,
        seen: Arc<std::sync::Mutex<String>>,
        stop: CancellationToken,
    ) -> tokio::task::JoinHandle<()> {
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = stop.cancelled() => break,
                    accepted = listener.accept() => {
                        let (mut socket, _) = accepted.unwrap();
                        let (head, _) = read_head(&mut socket).await;
                        *seen.lock().unwrap() = head;
                        let body = "pinned";
                        let response = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                            body.len()
                        );
                        let _ = socket.write_all(response.as_bytes()).await;
                    }
                }
            }
        })
    }

    fn serve_proxy(
        listener: TcpListener,
        origin: std::net::SocketAddr,
        targets: Arc<std::sync::Mutex<Vec<String>>>,
        stop: CancellationToken,
    ) -> tokio::task::JoinHandle<()> {
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = stop.cancelled() => break,
                    accepted = listener.accept() => {
                        let (mut client, _) = accepted.unwrap();
                        let targets = targets.clone();
                        let stop = stop.clone();
                        tokio::spawn(async move {
                            let (head, rest) = read_head(&mut client).await;
                            let target = head
                                .lines()
                                .next()
                                .unwrap()
                                .split_whitespace()
                                .nth(1)
                                .unwrap()
                                .to_owned();
                            targets.lock().unwrap().push(target.clone());
                            if target.starts_with("[::1]:") {
                                let _ = client
                                    .write_all(b"HTTP/1.1 502 Bad Gateway\r\nConnection: close\r\n\r\n")
                                    .await;
                                return;
                            }
                            let mut upstream = TcpStream::connect(origin).await.unwrap();
                            client
                                .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
                                .await
                                .unwrap();
                            if !rest.is_empty() {
                                upstream.write_all(&rest).await.unwrap();
                            }
                            tokio::select! {
                                _ = stop.cancelled() => {}
                                _ = tokio::io::copy_bidirectional(&mut client, &mut upstream) => {}
                            }
                        });
                    }
                }
            }
        })
    }

    #[tokio::test]
    async fn a_private_dns_answer_is_rejected_before_a_tunnel_opens() {
        let proxy = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let proxy_base = format!("http://{}", proxy.local_addr().unwrap());
        let targets = Arc::new(std::sync::Mutex::new(Vec::new()));
        let stop = CancellationToken::new();
        let task = serve_proxy(
            proxy,
            "127.0.0.1:9".parse().unwrap(),
            targets.clone(),
            stop.clone(),
        );
        let blocked = NetworkConfig {
            allow_private_hosts: Vec::new(),
            proxy: proxy_url(Some(&proxy_base)).unwrap(),
            proxy_resolve_remote: false,
        };
        let _name = dns("private.test", &["8.8.8.8", "10.0.0.1"]);
        let url = Url::parse("http://private.test/secret").unwrap();
        let mut diagnostics = Vec::new();
        let err = match tokio::time::timeout(
            Duration::from_secs(2),
            get(
                &url,
                &blocked,
                &CancellationToken::new(),
                &mut diagnostics,
                &HashMap::new(),
            ),
        )
        .await
        {
            Ok(Err(err)) => err,
            Ok(Ok(_)) => panic!("expected a blocked address"),
            Err(_) => panic!("a private answer is rejected before connect"),
        };
        assert_eq!(err.code, "blocked_address", "{err}");
        assert!(targets.lock().unwrap().is_empty(), "{targets:?}");
        assert_eq!(test_dns::hits("private.test"), 1);

        stop.cancel();
        task.await.unwrap();
    }

    #[tokio::test]
    async fn direct_and_proxy_fetches_pin_the_resolved_address() {
        let (origin_listener, origin_addr, seen) = origin().await;
        let origin_stop = CancellationToken::new();
        let origin_task = serve_origin(origin_listener, seen.clone(), origin_stop.clone());
        let proxy = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let proxy_base = format!("http://{}", proxy.local_addr().unwrap());
        let targets = Arc::new(std::sync::Mutex::new(Vec::new()));
        let proxy_stop = CancellationToken::new();
        let proxy_task = serve_proxy(proxy, origin_addr, targets.clone(), proxy_stop.clone());
        let _name = dns("pinned.test", &["127.0.0.1"]);
        let url = Url::parse(&format!("http://pinned.test:{}/direct", origin_addr.port())).unwrap();
        let cancel = CancellationToken::new();
        let mut diagnostics = Vec::new();
        let direct = get(
            &url,
            &config("pinned.test", None),
            &cancel,
            &mut diagnostics,
            &HashMap::new(),
        )
        .await
        .unwrap();
        assert_eq!(direct.status, 200);
        assert_eq!(direct.body, b"pinned");
        assert_eq!(test_dns::hits("pinned.test"), 1);
        let host = seen.lock().unwrap().clone();
        assert!(
            host.to_ascii_lowercase()
                .contains(&format!("host: pinned.test:{}", origin_addr.port())),
            "{host}"
        );
        assert!(targets.lock().unwrap().is_empty());

        let through = get(
            &Url::parse(&format!("http://pinned.test:{}/proxy", origin_addr.port())).unwrap(),
            &config("pinned.test", Some(&proxy_base)),
            &cancel,
            &mut diagnostics,
            &HashMap::new(),
        )
        .await
        .unwrap();
        assert_eq!(through.body, b"pinned");
        assert_eq!(test_dns::hits("pinned.test"), 2);
        assert_eq!(
            targets.lock().unwrap().as_slice(),
            [format!("127.0.0.1:{}", origin_addr.port())]
        );

        let _fallback = dns("pinned.test", &["::1", "127.0.0.1"]);
        let again = get(
            &Url::parse(&format!(
                "http://pinned.test:{}/fallback",
                origin_addr.port()
            ))
            .unwrap(),
            &config("pinned.test", Some(&proxy_base)),
            &cancel,
            &mut diagnostics,
            &HashMap::new(),
        )
        .await
        .unwrap();
        assert_eq!(again.body, b"pinned");
        assert_eq!(
            test_dns::hits("pinned.test"),
            1,
            "fallback reuses one lookup"
        );
        assert_eq!(
            targets.lock().unwrap().as_slice(),
            [
                format!("127.0.0.1:{}", origin_addr.port()),
                format!("[::1]:{}", origin_addr.port()),
                format!("127.0.0.1:{}", origin_addr.port()),
            ]
        );
        origin_stop.cancel();
        proxy_stop.cancel();
        origin_task.await.unwrap();
        proxy_task.await.unwrap();
    }

    #[tokio::test]
    async fn a_custom_accept_header_replaces_the_default() {
        let (origin_listener, origin_addr, seen) = origin().await;
        let origin_stop = CancellationToken::new();
        let origin_task = serve_origin(origin_listener, seen.clone(), origin_stop.clone());
        let _name = dns("accept.test", &["127.0.0.1"]);
        let url = Url::parse(&format!("http://accept.test:{}/", origin_addr.port())).unwrap();
        let cancel = CancellationToken::new();

        let default = get(
            &url,
            &config("accept.test", None),
            &cancel,
            &mut Vec::new(),
            &HashMap::new(),
        )
        .await
        .unwrap();
        assert_eq!(default.status, 200);
        let head = seen.lock().unwrap().to_ascii_lowercase();
        assert_eq!(head.matches("accept:").count(), 1, "{head}");
        assert!(
            head.contains("text/markdown, text/html;q=0.9, text/plain;q=0.8"),
            "{head}"
        );

        let custom = get(
            &url,
            &config("accept.test", None),
            &cancel,
            &mut Vec::new(),
            &HashMap::from([("Accept".to_owned(), "application/json".to_owned())]),
        )
        .await
        .unwrap();
        assert_eq!(custom.status, 200);
        let head = seen.lock().unwrap().to_ascii_lowercase();
        assert_eq!(head.matches("accept:").count(), 1, "{head}");
        assert!(head.contains("accept: application/json"), "{head}");
        assert!(!head.contains("text/plain"), "{head}");

        origin_stop.cancel();
        origin_task.await.unwrap();
    }

    #[tokio::test]
    async fn a_resolution_that_does_not_finish_hits_the_connect_deadline() {
        test_dns::insert("never.test", test_dns::Answer::Hang);
        let _name = Dns("never.test");
        let started = std::time::Instant::now();
        let url = Url::parse("http://never.test/").unwrap();
        let err = match get(
            &url,
            &NetworkConfig {
                allow_private_hosts: Vec::new(),
                proxy: None,
                proxy_resolve_remote: false,
            },
            &CancellationToken::new(),
            &mut Vec::new(),
            &HashMap::new(),
        )
        .await
        {
            Err(err) => err,
            Ok(_) => panic!("expected a connect timeout"),
        };
        assert_eq!(err.code, "timeout", "{err}");
        assert_eq!(err.message, "Connection timed out.");
        let elapsed = started.elapsed();
        assert!(elapsed >= Duration::from_secs(9), "{elapsed:?}");
    }
}
