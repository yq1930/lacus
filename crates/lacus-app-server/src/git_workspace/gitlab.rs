//! GitLab answers `git.pr` and `git.pr.logs` for a repository whose `origin`
//! the instance in the `gitlab` Settings source hosts: the branch's merge
//! request and its head pipeline's jobs, through REST API v4. The token goes
//! only to that instance, in a header, and never into a reply.
use super::Check;
use crate::settings::{SettingsScope, SettingsService, SourceDeclaration};
use lacus_agent_capabilities::methods::{RpcError, reply};
use reqwest::{Client, RequestBuilder, Response, StatusCode, header::HeaderValue, redirect};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{sync::OnceLock, time::Duration};
use tokio_util::sync::CancellationToken;
use url::Url;

pub(super) const SOURCE: &str = "gitlab";
const REQUEST_TIMEOUT: Duration = Duration::from_secs(20);
const TRACE_TIMEOUT: Duration = Duration::from_secs(60);
const VIEW_TIMEOUT: Duration = Duration::from_secs(40);
const LOGS_TIMEOUT: Duration = Duration::from_secs(80);
/// The branch's merge requests read to find its open one.
const MERGE_REQUESTS: &str = "20";
const MAX_LOGS: usize = 5;
const LOG_LINES: usize = 80;
const LOG_BYTES: usize = 6_000;
/// The end of a job log kept while it downloads.
const LOG_WINDOW: usize = 64 * 1024;
/// The largest JSON or error reply read from GitLab.
const MAX_RESPONSE_BYTES: usize = 4 * 1024 * 1024;

pub(super) fn source_declaration() -> SourceDeclaration {
    SourceDeclaration {
        source: SOURCE.into(),
        user_file: "gitlab.json".into(),
        project_file: None,
        schema: json!({
            "type": "object",
            "additionalProperties": false,
            "properties": {
                "url": {
                    "type": "string",
                    "format": "uri"
                },
                "token": {
                    "type": "string",
                    "minLength": 1,
                    "writeOnly": true
                }
            }
        }),
        user_only: vec!["/url".into()],
    }
}

#[derive(Deserialize)]
struct Document {
    #[serde(default)]
    url: Option<String>,
    #[serde(default)]
    token: Option<String>,
}

/// Why GitLab gave no answer: the token, the project, or anything else.
enum Problem {
    Auth(String),
    Project(String),
    Failed(String),
}

impl Problem {
    fn unavailable(self) -> Value {
        let (reason, message) = match self {
            Problem::Auth(message) => ("gitlab_auth", message),
            Problem::Project(message) => ("gitlab_project", message),
            Problem::Failed(message) => ("failed", message),
        };
        json!({ "available": false, "provider": "gitlab", "reason": reason, "message": message })
    }

    fn error(self) -> RpcError {
        match self {
            Problem::Auth(message) => RpcError::app(-32000, "gitlab_auth", message),
            Problem::Project(message) => RpcError::app(-32000, "gitlab_project", message),
            Problem::Failed(message) => RpcError::app(-32000, "gitlab_failed", message),
        }
    }
}

/// A Git remote's host and path; an SSH remote matches the host alone.
struct Remote {
    host: String,
    port: Option<u16>,
    ssh: bool,
    path: String,
}

/// Decodes RFC 3986 `%XX` sequences in a URL path as strict UTF-8, leaving
/// literal `+` untouched so project paths with CJK or spaces are not
/// double-encoded when later passed through `encode_path`.
fn percent_decode_path(input: &str) -> Option<String> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hi = bytes.get(i + 1).and_then(|b| hex_nibble(*b))?;
            let lo = bytes.get(i + 2).and_then(|b| hex_nibble(*b))?;
            out.push((hi << 4) | lo);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

fn hex_nibble(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

/// `https://host[:port]/path`, `ssh://[user@]host[:port]/path` or the
/// scp-like `[user@]host:path`.
fn remote(origin: &str) -> Option<Remote> {
    if let Some((scheme, _)) = origin.split_once("://") {
        let ssh = match scheme.to_ascii_lowercase().as_str() {
            "http" | "https" => false,
            "ssh" | "git+ssh" | "ssh+git" | "git" => true,
            _ => return None,
        };
        let url = Url::parse(origin).ok()?;
        let path = percent_decode_path(url.path())?;
        return Some(Remote {
            host: url.host_str()?.to_ascii_lowercase(),
            port: url.port_or_known_default(),
            ssh,
            path,
        });
    }
    let (authority, path) = origin.split_once(':')?;
    let host = authority
        .rsplit_once('@')
        .map_or(authority, |(_, host)| host);
    if host.is_empty() || host.contains('/') {
        return None;
    }
    Some(Remote {
        host: host.to_ascii_lowercase(),
        port: None,
        ssh: true,
        path: path.to_owned(),
    })
}

#[derive(Serialize)]
struct JobLog {
    name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    url: Option<String>,
    log: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

/// The merge request found for a branch, with its head pipeline's jobs.
struct Found {
    detail: Value,
    jobs: Vec<Value>,
    /// The project the pipeline ran in.
    pipeline_project: u64,
}

/// The configured instance: its address and the personal access token.
pub(super) struct Instance {
    base: Url,
    token: Option<String>,
}

impl Instance {
    pub(super) async fn read(
        settings: &SettingsService,
        cancel: &CancellationToken,
    ) -> Option<Self> {
        let snapshot = settings
            .read_declared(SOURCE, SettingsScope::User, cancel)
            .await
            .ok()?;
        let document: Document = serde_json::from_value(snapshot.document).ok()?;
        let base = Url::parse(document.url?.trim()).ok()?;
        if !matches!(base.scheme(), "http" | "https") || base.host_str().is_none() {
            return None;
        }
        Some(Self {
            base,
            token: document.token.filter(|token| !token.is_empty()),
        })
    }

    /// The path of the project `origin` names, when this instance hosts it.
    pub(super) fn project(&self, origin: &str) -> Option<String> {
        let remote = remote(origin.trim())?;
        if remote.host != self.base.host_str()?.to_ascii_lowercase() {
            return None;
        }
        let mut path = remote.path.trim_start_matches('/');
        if !remote.ssh {
            if remote.port != self.base.port_or_known_default() {
                return None;
            }
            let decoded_base = percent_decode_path(self.base.path())?;
            let prefix = decoded_base.trim_matches('/');
            if !prefix.is_empty() {
                path = path.strip_prefix(prefix)?.strip_prefix('/')?;
            }
        }
        let path = path.trim_end_matches('/');
        let path = path.strip_suffix(".git").unwrap_or(path);
        path.contains('/').then(|| path.to_owned())
    }

    /// `git.pr`'s reply for `branch` of `project`.
    pub(super) async fn pull_request(
        &self,
        project: &str,
        branch: Option<&str>,
        cancel: &CancellationToken,
    ) -> Value {
        let found = match branch {
            None => Ok(None),
            Some(branch) => {
                timed(VIEW_TIMEOUT, cancel, async {
                    let client = client()?;
                    self.merge_request(&client, project, branch, cancel).await
                })
                .await
            }
        };
        match found {
            Ok(found) => json!({
                "available": true,
                "provider": "gitlab",
                "pullRequest": found.map(|found| view(&found.detail, &found.jobs)),
            }),
            Err(problem) => problem.unavailable(),
        }
    }

    /// `git.pr.logs`' reply: the end of the log of each failed job in the
    /// head pipeline of `branch`'s merge request.
    pub(super) async fn logs(
        &self,
        project: &str,
        branch: Option<&str>,
        cancel: &CancellationToken,
    ) -> Result<Value, RpcError> {
        let Some(branch) = branch else {
            return reply(json!({ "logs": [] }));
        };
        let logs = timed(LOGS_TIMEOUT, cancel, async {
            let client = client()?;
            let Some(found) = self.merge_request(&client, project, branch, cancel).await? else {
                return Ok(Vec::new());
            };
            let mut logs = Vec::new();
            for (job, check) in found
                .jobs
                .iter()
                .map(|job| (job, check(job)))
                .filter(|(_, check)| check.state == "failure")
                .take(MAX_LOGS)
            {
                let trace = match job.get("id").and_then(Value::as_u64) {
                    Some(id) => {
                        self.trace(&client, found.pipeline_project, id, cancel)
                            .await
                    }
                    None => Err(Problem::Failed("The job has no id".into())),
                };
                let (log, error) = match trace {
                    Ok(log) => (log, None),
                    Err(
                        Problem::Auth(message)
                        | Problem::Project(message)
                        | Problem::Failed(message),
                    ) => (String::new(), Some(message)),
                };
                logs.push(JobLog {
                    name: check.name,
                    url: check.url,
                    log,
                    error,
                });
            }
            Ok::<_, Problem>(logs)
        })
        .await
        .map_err(Problem::error)?;
        reply(json!({ "logs": logs }))
    }

    async fn merge_request(
        &self,
        client: &Client,
        project: &str,
        branch: &str,
        cancel: &CancellationToken,
    ) -> Result<Option<Found>, Problem> {
        let list = self
            .json(
                client,
                &["projects", project, "merge_requests"],
                &[
                    ("source_branch", branch),
                    ("state", "all"),
                    ("order_by", "updated_at"),
                    ("sort", "desc"),
                    ("per_page", MERGE_REQUESTS),
                ],
                cancel,
            )
            .await?;
        // Merge requests from forks into this project may share the branch name.
        let own: Vec<&Value> = list
            .as_array()
            .into_iter()
            .flatten()
            .filter(|item| item.get("source_project_id") == item.get("project_id"))
            .collect();
        let Some(chosen) = own
            .iter()
            .find(|item| matches!(text(item, "state"), "opened" | "locked"))
            .or_else(|| own.first())
        else {
            return Ok(None);
        };
        let (Some(project_id), Some(iid)) = (
            chosen.get("project_id").and_then(Value::as_u64),
            chosen.get("iid").and_then(Value::as_u64),
        ) else {
            return Err(Problem::Failed(
                "GitLab listed a merge request without its ids".into(),
            ));
        };
        let detail = self
            .json(
                client,
                &[
                    "projects",
                    &project_id.to_string(),
                    "merge_requests",
                    &iid.to_string(),
                ],
                &[],
                cancel,
            )
            .await?;
        let pipeline = detail
            .get("head_pipeline")
            .filter(|pipeline| pipeline.is_object());
        let pipeline_project = pipeline
            .and_then(|pipeline| pipeline.get("project_id"))
            .and_then(Value::as_u64)
            .unwrap_or(project_id);
        let mut jobs = match pipeline
            .and_then(|pipeline| pipeline.get("id"))
            .and_then(Value::as_u64)
        {
            Some(id) => self
                .json(
                    client,
                    &[
                        "projects",
                        &pipeline_project.to_string(),
                        "pipelines",
                        &id.to_string(),
                        "jobs",
                    ],
                    &[("per_page", "100")],
                    cancel,
                )
                .await?
                .as_array()
                .cloned()
                .unwrap_or_default(),
            None => Vec::new(),
        };
        jobs.sort_by_key(|job| job.get("id").and_then(Value::as_u64));
        Ok(Some(Found {
            detail,
            jobs,
            pipeline_project,
        }))
    }

    async fn trace(
        &self,
        client: &Client,
        project: u64,
        job: u64,
        cancel: &CancellationToken,
    ) -> Result<String, Problem> {
        let request = self
            .request(
                client,
                &[
                    "projects",
                    &project.to_string(),
                    "jobs",
                    &job.to_string(),
                    "trace",
                ],
                &[],
            )?
            .timeout(TRACE_TIMEOUT);
        let mut response = self.send(request, cancel).await?;
        let mut window = Vec::new();
        loop {
            let chunk = tokio::select! {
                biased;
                _ = cancel.cancelled() => {
                    return Err(Problem::Failed("GitLab request was cancelled".into()));
                }
                chunk = response.chunk() => chunk,
            }
            .map_err(|error| Problem::Failed(describe(&error)))?;
            let Some(chunk) = chunk else { break };
            window.extend_from_slice(&chunk);
            if window.len() > 2 * LOG_WINDOW {
                window.drain(..window.len() - LOG_WINDOW);
            }
        }
        let start = window.len().saturating_sub(LOG_WINDOW);
        Ok(tail(&String::from_utf8_lossy(&window[start..])))
    }

    async fn json(
        &self,
        client: &Client,
        segments: &[&str],
        query: &[(&str, &str)],
        cancel: &CancellationToken,
    ) -> Result<Value, Problem> {
        let response = self
            .send(self.request(client, segments, query)?, cancel)
            .await?;
        let body = read_body(response, cancel).await?;
        serde_json::from_slice(&body)
            .map_err(|error| Problem::Failed(format!("GitLab's reply is not JSON: {error}")))
    }

    fn request(
        &self,
        client: &Client,
        segments: &[&str],
        query: &[(&str, &str)],
    ) -> Result<RequestBuilder, Problem> {
        let mut url = self.base.clone();
        url.set_query(None);
        url.set_fragment(None);
        url.path_segments_mut()
            .map_err(|()| Problem::Failed("The GitLab address cannot hold an API path".into()))?
            .pop_if_empty()
            .extend(["api", "v4"])
            .extend(segments);
        if !query.is_empty() {
            url.query_pairs_mut().extend_pairs(query);
        }
        let mut request = client.get(url);
        if let Some(token) = &self.token {
            let mut value = HeaderValue::from_str(token).map_err(|_| {
                Problem::Auth("The GitLab token holds characters a header cannot carry".into())
            })?;
            value.set_sensitive(true);
            request = request.header("PRIVATE-TOKEN", value);
        }
        Ok(request)
    }

    async fn send(
        &self,
        request: RequestBuilder,
        cancel: &CancellationToken,
    ) -> Result<Response, Problem> {
        let response = tokio::select! {
            biased;
            _ = cancel.cancelled() => {
                return Err(Problem::Failed("GitLab request was cancelled".into()));
            }
            response = request.send() => response.map_err(|error| {
                Problem::Failed(format!("Cannot reach GitLab: {}", describe(&error)))
            })?,
        };
        let status = response.status();
        if status.is_success() {
            return Ok(response);
        }
        let message = match read_body(response, cancel).await {
            Ok(body) => serde_json::from_slice::<Value>(&body)
                .ok()
                .and_then(|body| message(&body))
                .unwrap_or_else(|| status.to_string()),
            Err(problem) => {
                if cancel.is_cancelled() {
                    return Err(problem);
                }
                status.to_string()
            }
        };
        Err(match status {
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => Problem::Auth(message),
            // GitLab hides a private project from a request without a token.
            StatusCode::NOT_FOUND if self.token.is_none() => Problem::Auth(message),
            StatusCode::NOT_FOUND => Problem::Project(message),
            _ => Problem::Failed(format!("GitLab answered {status}: {message}")),
        })
    }
}

/// A client that follows redirects only within the same origin, so the
/// token header never reaches another host. Built once and cloned per call.
fn client() -> Result<Client, Problem> {
    static CLIENT: OnceLock<std::result::Result<Client, String>> = OnceLock::new();
    let built = CLIENT.get_or_init(|| {
        Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .timeout(REQUEST_TIMEOUT)
            .redirect(redirect::Policy::custom(|attempt| {
                let origin = attempt.previous().first().map(Url::origin);
                if attempt.previous().len() < 5 && origin == Some(attempt.url().origin()) {
                    attempt.follow()
                } else {
                    attempt.stop()
                }
            }))
            .build()
            .map_err(|error| describe(&error))
    });
    built.clone().map_err(Problem::Failed)
}

/// Streams a bounded response body before deserializing it.
async fn read_body(mut response: Response, cancel: &CancellationToken) -> Result<Vec<u8>, Problem> {
    let mut body = Vec::new();
    loop {
        let chunk = tokio::select! {
            biased;
            _ = cancel.cancelled() => {
                return Err(Problem::Failed("GitLab request was cancelled".into()));
            }
            chunk = response.chunk() => chunk,
        }
        .map_err(|error| Problem::Failed(describe(&error)))?;
        let Some(chunk) = chunk else { break };
        if chunk.len() > MAX_RESPONSE_BYTES.saturating_sub(body.len()) {
            return Err(Problem::Failed("GitLab's reply was too large".into()));
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

async fn timed<T>(
    limit: Duration,
    cancel: &CancellationToken,
    work: impl Future<Output = Result<T, Problem>>,
) -> Result<T, Problem> {
    tokio::select! {
        biased;
        _ = cancel.cancelled() => Err(Problem::Failed("GitLab request was cancelled".into())),
        result = tokio::time::timeout(limit, work) => {
            result.unwrap_or_else(|_| Err(Problem::Failed("GitLab did not answer in time".into())))
        }
    }
}

/// The error and its causes, without the request's URL.
fn describe(error: &reqwest::Error) -> String {
    let mut text = error.to_string();
    if let Some(url) = error.url() {
        text = text.replace(&format!(" for url ({url})"), "");
    }
    let mut source = std::error::Error::source(error);
    while let Some(cause) = source {
        text.push_str(": ");
        text.push_str(&cause.to_string());
        source = cause.source();
    }
    text
}

fn message(body: &Value) -> Option<String> {
    let text = |key: &str| {
        body.get(key).map(|value| {
            value
                .as_str()
                .map_or_else(|| value.to_string(), str::to_owned)
        })
    };
    let message = text("error_description")
        .or_else(|| text("message"))
        .or_else(|| text("error"))?;
    Some(message.chars().take(300).collect())
}

fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    value.get(key).and_then(Value::as_str).unwrap_or_default()
}

/// A merge request in the shape of `git.pr`'s pull request.
fn view(detail: &Value, jobs: &[Value]) -> Value {
    let state = match text(detail, "state") {
        "opened" | "locked" => "open",
        "merged" => "merged",
        _ => "closed",
    };
    let flag = |key: &str| detail.get(key).and_then(Value::as_bool).unwrap_or_default();
    let checks: Vec<Check> = jobs.iter().map(check).collect();
    json!({
        "number": detail.get("iid").and_then(Value::as_u64).unwrap_or_default(),
        "title": text(detail, "title"),
        "state": state,
        "draft": flag("draft") || flag("work_in_progress"),
        "url": text(detail, "web_url"),
        "base": text(detail, "target_branch"),
        "head": text(detail, "source_branch"),
        "checks": checks,
    })
}

/// A pipeline job as a check: a failure allowed to fail, a canceled job and
/// a manual one waiting to be started are neutral.
fn check(job: &Value) -> Check {
    let allowed = job
        .get("allow_failure")
        .and_then(Value::as_bool)
        .unwrap_or_default();
    let state = match text(job, "status") {
        "success" => "success",
        "failed" if allowed => "neutral",
        "failed" => "failure",
        "skipped" => "skipped",
        "canceled" | "manual" => "neutral",
        _ => "pending",
    };
    Check {
        name: text(job, "name").to_owned(),
        state,
        url: Some(text(job, "web_url").to_owned()).filter(|url| !url.is_empty()),
    }
}

/// The last lines of a job log as plain text: terminal escapes, GitLab's
/// section markers, blank lines and text a carriage return overwrote go.
fn tail(log: &str) -> String {
    let lines: Vec<String> = log.lines().filter_map(line).collect();
    let mut text = lines[lines.len().saturating_sub(LOG_LINES)..].join("\n");
    if text.len() > LOG_BYTES {
        let mut cut = text.len() - LOG_BYTES;
        while !text.is_char_boundary(cut) {
            cut += 1;
        }
        text.replace_range(..cut, "");
    }
    text
}

fn line(raw: &str) -> Option<String> {
    raw.split('\r').map(plain).rfind(|part| {
        !part.trim().is_empty()
            && !part.starts_with("section_start:")
            && !part.starts_with("section_end:")
    })
}

fn plain(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' {
            if chars.next_if_eq(&'[').is_some() {
                for next in chars.by_ref() {
                    if ('@'..='~').contains(&next) {
                        break;
                    }
                }
            } else {
                chars.next();
            }
        } else if c == '\t' || !c.is_control() {
            out.push(c);
        }
    }
    out
}
