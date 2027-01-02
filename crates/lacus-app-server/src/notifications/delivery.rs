//! Group-bot webhooks: WeCom, Feishu and DingTalk custom bots, each in its
//! platform's text-message format and, when a secret is saved, its signature.
use base64::Engine as _;
use hmac::{Hmac, Mac};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::Sha256;
use std::net::{IpAddr, SocketAddr};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Channel {
    Wecom,
    Feishu,
    Dingtalk,
}

impl Channel {
    pub(crate) const ALL: [Self; 3] = [Self::Wecom, Self::Feishu, Self::Dingtalk];
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Wecom => "wecom",
            Self::Feishu => "feishu",
            Self::Dingtalk => "dingtalk",
        }
    }
}

/// One channel's saved bot.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Bot {
    #[serde(default)]
    pub(crate) enabled: bool,
    pub(crate) webhook: Option<String>,
    /// Feishu's signature check or DingTalk's 加签 secret.
    pub(crate) secret: Option<String>,
}

#[derive(Debug)]
pub(crate) struct Failure {
    /// Worth another attempt: a network error, HTTP 429 or 5xx, or the
    /// platform's rate limit.
    pub(crate) retry: bool,
    /// Never holds the webhook or the secret.
    pub(crate) reason: String,
}

impl Failure {
    fn new(retry: bool, reason: impl Into<String>) -> Self {
        Self {
            retry,
            reason: reason.into(),
        }
    }
}

/// WeCom 45009, DingTalk 130101, Feishu 9499 and 11232.
const RATE_LIMITED: [i64; 4] = [45009, 130101, 9499, 11232];
/// WeCom's limit for a text message is 2048 bytes.
const WECOM_BYTES: usize = 2000;
/// DingTalk/Feishu safe UTF-8 byte ceiling so long replies are not rejected.
const BOT_TEXT_BYTES: usize = 16_000;
/// The most of a webhook's JSON reply the client reads.
const REPLY_BYTES: usize = 64 * 1024;
const DNS_LOOKUP_TIMEOUT: Duration = Duration::from_secs(5);

fn is_blocked_hostname(host: &str) -> bool {
    let lower = host.trim_end_matches('.').to_ascii_lowercase();
    lower.is_empty()
        || matches!(
            lower.as_str(),
            "localhost" | "metadata" | "metadata.google.internal" | "metadata.goog" | "instance-data"
        )
        || lower.ends_with(".localhost")
        || lower.ends_with(".local")
        || lower.ends_with(".internal")
        || lower.ends_with(".home.arpa")
}

/// Validates that a webhook URL targets a public endpoint (blocking userinfo,
/// fragments, loopback, RFC1918/link-local/metadata/CGNAT/NAT64 IPs) and
/// returns a DNS-pinned client for domain hosts to prevent DNS rebinding.
async fn validated_client(
    base: &reqwest::Client,
    url: &reqwest::Url,
) -> Result<reqwest::Client, Failure> {
    if !url.username().is_empty() || url.password().is_some() || url.fragment().is_some() {
        return Err(Failure::new(
            false,
            "the webhook URL must not contain credentials or a fragment",
        ));
    }
    match url.host() {
        Some(url::Host::Ipv4(v4)) => {
            if !crate::web::network::is_public_ip(IpAddr::V4(v4)) {
                return Err(Failure::new(
                    false,
                    "the webhook URL must target a public address",
                ));
            }
            Ok(base.clone())
        }
        Some(url::Host::Ipv6(v6)) => {
            if !crate::web::network::is_public_ip(IpAddr::V6(v6)) {
                return Err(Failure::new(
                    false,
                    "the webhook URL must target a public address",
                ));
            }
            Ok(base.clone())
        }
        Some(url::Host::Domain(host)) => {
            if is_blocked_hostname(host) {
                return Err(Failure::new(
                    false,
                    "the webhook URL must target a public host",
                ));
            }
            let port = url.port_or_known_default().unwrap_or(443);
            let lookup = tokio::time::timeout(
                DNS_LOOKUP_TIMEOUT,
                tokio::net::lookup_host((host, port)),
            )
            .await
            .map_err(|_| Failure::new(true, "webhook DNS lookup timed out"))?
            .map_err(|error| Failure::new(true, format!("webhook DNS lookup failed: {error}")))?;
            let addrs: Vec<SocketAddr> = lookup.collect();
            if addrs.is_empty() {
                return Err(Failure::new(true, "webhook host resolved to no addresses"));
            }
            if addrs
                .iter()
                .any(|addr| !crate::web::network::is_public_ip(addr.ip()))
            {
                return Err(Failure::new(
                    false,
                    "the webhook host resolved to a non-public address",
                ));
            }
            reqwest::Client::builder()
                .no_proxy()
                .timeout(Duration::from_secs(10))
                .redirect(reqwest::redirect::Policy::none())
                .resolve_to_addrs(host, &addrs)
                .build()
                .map_err(|error| Failure::new(true, error.to_string()))
        }
        None => Err(Failure::new(false, "the webhook URL has no host")),
    }
}

/// Posts `text` to `bot` once.
pub(crate) async fn post(
    client: &reqwest::Client,
    channel: Channel,
    bot: &Bot,
    text: &str,
) -> Result<(), Failure> {
    let webhook = bot
        .webhook
        .as_deref()
        .ok_or_else(|| Failure::new(false, "no webhook"))?;
    let mut url = reqwest::Url::parse(webhook)
        .ok()
        .filter(|url| matches!(url.scheme(), "http" | "https"))
        .ok_or_else(|| Failure::new(false, "the webhook is not an http(s) URL"))?;
    let pinned_client = validated_client(client, &url).await?;
    let secret = bot.secret.as_deref().filter(|secret| !secret.is_empty());
    let body = match channel {
        Channel::Wecom => json!({"msgtype": "text", "text": {"content": clip(text, WECOM_BYTES)}}),
        Channel::Dingtalk => {
            if let Some(secret) = secret {
                let timestamp = now_millis().to_string();
                url.query_pairs_mut()
                    .append_pair("timestamp", &timestamp)
                    .append_pair("sign", &dingtalk_sign(&timestamp, secret));
            }
            json!({"msgtype": "text", "text": {"content": clip(text, BOT_TEXT_BYTES)}})
        }
        Channel::Feishu => {
            let mut body = json!({"msg_type": "text", "content": {"text": clip(text, BOT_TEXT_BYTES)}});
            if let Some(secret) = secret {
                let timestamp = (now_millis() / 1000).to_string();
                body["sign"] = feishu_sign(&timestamp, secret).into();
                body["timestamp"] = timestamp.into();
            }
            body
        }
    };
    let mut response = pinned_client
        .post(url)
        .json(&body)
        .send()
        .await
        .map_err(|error| Failure::new(true, error.without_url().to_string()))?;
    let status = response.status();
    if status.as_u16() == 429 || status.is_server_error() {
        return Err(Failure::new(true, format!("HTTP {}", status.as_u16())));
    }
    if !status.is_success() {
        return Err(Failure::new(false, format!("HTTP {}", status.as_u16())));
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|error| Failure::new(true, error.without_url().to_string()))?
    {
        if bytes.len() + chunk.len() > REPLY_BYTES {
            return Err(Failure::new(false, "the webhook reply is too large"));
        }
        bytes.extend_from_slice(&chunk);
    }
    let reply: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    accepted(&reply)
}

/// WeCom and DingTalk answer `{errcode, errmsg}`, Feishu `{code, msg}` or,
/// from older bots, `{StatusCode, StatusMessage}`; 0 is success.
fn accepted(reply: &Value) -> Result<(), Failure> {
    let answer = [
        ("errcode", "errmsg"),
        ("code", "msg"),
        ("StatusCode", "StatusMessage"),
    ]
    .into_iter()
    .find_map(|(code, message)| {
        let code = reply.get(code)?.as_i64()?;
        Some((
            code,
            reply.get(message).and_then(Value::as_str).unwrap_or(""),
        ))
    });
    match answer {
        None | Some((0, _)) => Ok(()),
        Some((code, message)) => {
            let clean: String = message
                .chars()
                .map(|c| if c.is_control() { ' ' } else { c })
                .take(240)
                .collect();
            Err(Failure::new(
                RATE_LIMITED.contains(&code),
                format!("{code} {}", clean.trim()).trim_end().to_owned(),
            ))
        }
    }
}

fn hmac_sha256(key: &[u8], message: &[u8]) -> Vec<u8> {
    let mut mac = Hmac::<Sha256>::new_from_slice(key).expect("HMAC takes a key of any length");
    mac.update(message);
    mac.finalize().into_bytes().to_vec()
}

/// Feishu: Base64 of HmacSHA256 keyed with `timestamp + "\n" + secret`
/// over an empty message; the timestamp is in seconds.
fn feishu_sign(timestamp: &str, secret: &str) -> String {
    base64::engine::general_purpose::STANDARD.encode(hmac_sha256(
        format!("{timestamp}\n{secret}").as_bytes(),
        b"",
    ))
}

/// DingTalk: Base64 of HmacSHA256 keyed with the secret over
/// `timestamp + "\n" + secret`; the timestamp is in milliseconds, and the
/// query string URL-encodes the result.
fn dingtalk_sign(timestamp: &str, secret: &str) -> String {
    base64::engine::general_purpose::STANDARD.encode(hmac_sha256(
        secret.as_bytes(),
        format!("{timestamp}\n{secret}").as_bytes(),
    ))
}

fn now_millis() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
}

fn clip(text: &str, bytes: usize) -> &str {
    if text.len() <= bytes {
        return text;
    }
    let mut end = bytes;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}
