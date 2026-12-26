//! Group-bot webhooks: WeCom, Feishu and DingTalk custom bots, each in its
//! platform's text-message format and, when a secret is saved, its signature.
use base64::Engine as _;
use hmac::{Hmac, Mac};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::Sha256;
use std::time::{SystemTime, UNIX_EPOCH};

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
/// The most of a webhook's JSON reply the client reads.
const REPLY_BYTES: usize = 64 * 1024;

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
            json!({"msgtype": "text", "text": {"content": text}})
        }
        Channel::Feishu => {
            let mut body = json!({"msg_type": "text", "content": {"text": text}});
            if let Some(secret) = secret {
                let timestamp = (now_millis() / 1000).to_string();
                body["sign"] = feishu_sign(&timestamp, secret).into();
                body["timestamp"] = timestamp.into();
            }
            body
        }
    };
    let mut response = client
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
/// from older bots, `{StatusCode, StatusMessage}`. Every provided status must
/// be integer 0 or a decimal integer string parsing to 0.
fn accepted(reply: &Value) -> Result<(), Failure> {
    let mut failure_code = None;
    for field in ["errcode", "code", "StatusCode"] {
        let Some(value) = reply.get(field) else {
            continue;
        };
        let code = value
            .as_i64()
            .or_else(|| value.as_str()?.trim().parse::<i64>().ok());
        match code {
            Some(0) => {}
            Some(code) => {
                if failure_code.is_none() {
                    failure_code = Some(code);
                }
            }
            None => return Err(Failure::new(false, "Invalid webhook response code")),
        }
    }
    if let Some(code) = failure_code {
        return Err(Failure::new(
            RATE_LIMITED.contains(&code),
            format!("Webhook error {code}"),
        ));
    }
    Ok(())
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
