mod content;
pub(crate) mod network;

use crate::{
    managed_provider::{ManagedProviders, ManagedSearchError, WebSearchRequest},
    methods::ManagementMethods,
    settings::{SettingsScope, SettingsService, SourceDeclaration},
};
use content::{convert, plain_text, redact};
use lacus_agent_capabilities::{
    host::{HostFuture, ToolExecutionContext},
    methods::{Interruption, MethodDecl, RpcError, params, reply},
    tool_registry::{ToolContribution, ToolHandler, ToolRegistry},
};
use lacus_agent_runtime::{Names, PartRegistry, PartScope};
use lacus_agent_types::{ToolCall, ToolContent, ToolDefinition, ToolResult, ToolSource};
use network::{
    DOWNLOAD_LIMIT, Diagnostic, NetworkConfig, WebError, domain, effective_proxy, get, hostname,
    listed_private_host, parse_url, post_form, post_json,
};
use regex::Regex;
use rutis::Ctx;
use rutis::host::{BoxFuture, CtxHost, DynPlugin, Effect, Key, TypeKey};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, VecDeque},
    sync::{Arc, Mutex, OnceLock},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio_util::{sync::CancellationToken, task::TaskTracker};
use url::Url;

const CACHE_LIMIT: usize = 64 * 1024 * 1024;
const CACHE_TTL_MS: u64 = 15 * 60_000;
const SEARCH_CACHE_TTL_MS: u64 = 5 * 60_000;
const SEARCH_CACHE_LIMIT: usize = 128;
const MAX_SAFE_INTEGER: u64 = 9_007_199_254_740_991;
/// An adapter with no domain filter of its own is asked for this many times
/// the results, since Web drops the filtered ones afterwards.
const FILTERED_OVERFETCH: usize = 3;
const BROWSER_USER_AGENT: &str = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct WebDocument {
    #[serde(default)]
    pub allow_private_hosts: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proxy: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub search_service: Option<SearchServiceConfig>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SearchServiceConfig {
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_key: Option<String>,
}

/// The built-in adapters `searchService.kind` names; all but DuckDuckGo need
/// their `apiKey`.
#[derive(Clone, Copy, PartialEq, Eq)]
enum SearchAdapter {
    Brave,
    DeepSeek,
    Tavily,
    DuckDuckGo,
    Exa,
    Serper,
    Bocha,
}

impl SearchAdapter {
    fn named(kind: &str) -> Option<Self> {
        match kind {
            "brave" => Some(Self::Brave),
            "deepseek" => Some(Self::DeepSeek),
            "tavily" => Some(Self::Tavily),
            "duckduckgo" | "builtin" => Some(Self::DuckDuckGo),
            "exa" => Some(Self::Exa),
            "serper" => Some(Self::Serper),
            "bocha" => Some(Self::Bocha),
            _ => None,
        }
    }

    fn default_endpoint(self) -> &'static str {
        match self {
            Self::Brave => "https://api.search.brave.com/res/v1/web/search",
            Self::DeepSeek => "https://api.deepseek.com/v1/tools/search",
            Self::Tavily => "https://api.tavily.com/search",
            Self::DuckDuckGo => "https://html.duckduckgo.com/html/",
            Self::Exa => "https://api.exa.ai/search",
            Self::Serper => "https://google.serper.dev/search",
            Self::Bocha => "https://api.bochaai.com/v1/web-search",
        }
    }

    fn requires_key(self) -> bool {
        !matches!(self, Self::DuckDuckGo)
    }
}

pub fn source_declaration() -> SourceDeclaration {
    SourceDeclaration {
        source: "web".into(),
        user_file: "web.json".into(),
        project_file: None,
        schema: json!({
            "type": "object",
            "additionalProperties": false,
            "properties": {
                "searchService": {
                    "type": "object",
                    "required": ["kind"],
                    "additionalProperties": false,
                    "properties": {
                        "kind": {
                            "type": "string",
                            "minLength": 1
                        },
                        "endpoint": {
                            "type": "string",
                            "format": "uri"
                        },
                        "apiKey": {
                            "type": "string",
                            "minLength": 1,
                            "writeOnly": true
                        }
                    }
                },
                "allowPrivateHosts": {
                    "type": "array",
                    "items": {
                        "type": "string"
                    },
                    "default": []
                },
                "proxy": {
                    "type": "string",
                    "format": "uri",
                    "writeOnly": true
                }
            }
        }),
        user_only: vec![
            "/searchService".into(),
            "/allowPrivateHosts".into(),
            "/proxy".into(),
        ],
    }
}

fn web_proxy(document: &WebDocument, url: &Url) -> Result<Option<Url>, WebError> {
    if document.proxy.is_none()
        && listed_private_host(&hostname(url), &document.allow_private_hosts)
    {
        return Ok(None);
    }
    effective_proxy(document.proxy.as_deref(), url)
}

pub struct WebPlugin {
    settings: Key<SettingsService>,
    parts: Key<PartRegistry>,
    methods: Key<ManagementMethods>,
    managed: Key<ManagedProviders>,
}

impl WebPlugin {
    pub fn new(names: &Names<'_>) -> rutis::Result<Self> {
        Ok(Self {
            settings: names.key()?,
            parts: names.key()?,
            methods: names.key()?,
            managed: names.key()?,
        })
    }
}

impl DynPlugin for WebPlugin {
    fn name(&self) -> &str {
        "web"
    }

    fn injects(&self) -> Vec<TypeKey> {
        vec![
            self.settings.erase(),
            self.parts.erase(),
            self.methods.erase(),
            self.managed.erase(),
        ]
    }

    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        Box::pin(async move {
            let settings = ctx.require_at(&self.settings)?;
            let parts = ctx.require_at(&self.parts)?;
            let methods = ctx.require_at(&self.methods)?;
            let managed = ctx.require_at(&self.managed)?;
            settings.register_declared(ctx, source_declaration())?;
            let shared_cache = Arc::new(Mutex::new(PageCache::default()));
            let shared_search_cache = Arc::new(Mutex::new(SearchCache::default()));
            let cache_for_cleanup = shared_cache.clone();
            let search_cache_for_cleanup = shared_search_cache.clone();
            ctx.effect(move || async move {
                cache_for_cleanup.lock().unwrap().clear();
                search_cache_for_cleanup.lock().unwrap().clear();
                Ok(())
            })?;
            PartRegistry::register(&parts, ctx, PartScope::Session, "Web", move |mount| {
                Ok(Some(Box::new(WebSessionPlugin::new(
                    mount.names,
                    shared_cache.clone(),
                    shared_search_cache.clone(),
                )?)))
            })?;
            let tester = Arc::new(WebTester {
                settings: settings.clone(),
                managed: managed.clone(),
            });
            methods.register(
                ctx,
                "web",
                vec![MethodDecl::new("web.test", false, Interruption::Report)],
                Arc::new(move |method, value, stopping, _| {
                    let tester = tester.clone();
                    Box::pin(async move {
                        if method != "web.test" {
                            return Err(RpcError::invalid("Invalid web method"));
                        }
                        let request: TestSearchParams = params(value)?;
                        let query = match request.query.as_deref() {
                            None => "Lacus",
                            Some(query) => {
                                let query = query.trim();
                                if query.is_empty() || query.chars().count() > 500 {
                                    return Err(RpcError::service(
                                        "invalid_input",
                                        "query must contain 1 to 500 characters.",
                                    ));
                                }
                                query
                            }
                        };
                        match tester.test(query, &stopping).await {
                            Ok(results) => reply(json!({"results": results})),
                            Err(err) => Err(RpcError::service(err.code, err.message)),
                        }
                    })
                }),
            )?;
            Ok(Effect::Done)
        })
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct TestSearchParams {
    #[serde(default)]
    query: Option<String>,
}

struct WebTester {
    settings: Arc<SettingsService>,
    managed: Arc<ManagedProviders>,
}

impl WebTester {
    async fn test(&self, query: &str, cancel: &CancellationToken) -> Result<Vec<Hit>, WebError> {
        let snapshot = self
            .settings
            .read_declared("web", SettingsScope::User, cancel)
            .await
            .map_err(|_| {
                WebError::new("settings_unavailable", "Web settings could not be read.")
            })?;
        let document: WebDocument = serde_json::from_value(snapshot.document)
            .map_err(|_| WebError::new("settings_unavailable", "Web settings are invalid."))?;
        let secret = document
            .search_service
            .as_ref()
            .and_then(|service| service.api_key.as_deref());
        let mut diagnostics = Vec::new();
        let outcome = tokio::time::timeout(
            Duration::from_secs(20),
            search_hits(
                &self.managed,
                &document,
                query,
                query,
                3,
                None,
                None,
                cancel,
                &mut diagnostics,
            ),
        )
        .await;
        let result = match outcome {
            Ok(result) => result,
            Err(_) => Err(WebError::new("timeout", "Call timed out.")),
        };
        result.map_err(|err| WebError::new(err.code, redact(&err.message, secret)))
    }
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

pub struct WebSessionPlugin {
    settings: Key<SettingsService>,
    tools: Key<ToolRegistry>,
    managed: Key<ManagedProviders>,
    cache: Arc<Mutex<PageCache>>,
    search_cache: Arc<Mutex<SearchCache>>,
}

impl WebSessionPlugin {
    fn new(
        names: &Names<'_>,
        cache: Arc<Mutex<PageCache>>,
        search_cache: Arc<Mutex<SearchCache>>,
    ) -> rutis::Result<Self> {
        Ok(Self {
            settings: names.key()?,
            tools: names.key()?,
            managed: names.key()?,
            cache,
            search_cache,
        })
    }
}

impl DynPlugin for WebSessionPlugin {
    fn name(&self) -> &str {
        "Web"
    }

    fn injects(&self) -> Vec<TypeKey> {
        vec![
            self.settings.erase(),
            self.tools.erase(),
            self.managed.erase(),
        ]
    }

    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        Box::pin(async move {
            let settings = ctx.require_at(&self.settings)?;
            let tools = ctx.require_at(&self.tools)?;
            let managed = ctx.require_at(&self.managed)?;
            let state = Arc::new(SessionState {
                settings,
                managed,
                cache: self.cache.clone(),
                search_cache: self.search_cache.clone(),
                closing: CancellationToken::new(),
                inflight: TaskTracker::new(),
            });
            let cleanup_state = state.clone();
            ctx.effect(move || async move {
                cleanup_state.closing.cancel();
                cleanup_state.inflight.close();
                cleanup_state.inflight.wait().await;
                Ok(())
            })?;
            for (name, description, schema) in [
                (
                    "web_search",
                    "Search the web. Returns numbered titles, URLs and snippets.",
                    search_schema(),
                ),
                (
                    "web_fetch",
                    "Read a public web page as text. Use start_char to continue at the returned final URL.",
                    fetch_schema(),
                ),
            ] {
                let runner = state.clone();
                tools.register(
                    ctx,
                    ToolContribution {
                        definition: ToolDefinition {
                            name: name.into(),
                            description: description.into(),
                            input_schema: serde_json::from_value(schema)
                                .expect("valid tool schema"),
                            source: ToolSource::Extension,
                            risk: Some("network".into()),
                            file_changes: None,
                            metadata: None,
                        },
                        handler: Arc::new(WebToolHandler {
                            name,
                            state: runner,
                        }),
                    },
                )?;
            }
            Ok(Effect::Done)
        })
    }
}

struct WebToolHandler {
    name: &'static str,
    state: Arc<SessionState>,
}

impl ToolHandler for WebToolHandler {
    fn is_read_only_hint(&self) -> bool {
        true
    }

    fn execute(
        &self,
        call: ToolCall,
        _context: ToolExecutionContext,
        cancel: CancellationToken,
    ) -> HostFuture<'_, ToolResult> {
        let name = self.name;
        let state = self.state.clone();
        Box::pin(async move { Ok(state.execute(name, call, cancel).await) })
    }
}

#[derive(Clone)]
struct Page {
    url: String,
    status: u16,
    media: String,
    title: Option<String>,
    text: String,
    total: usize,
    limited: bool,
    expires: u64,
    bytes: usize,
}

const MAX_CACHE_ALIASES: usize = 1_024;

#[derive(Default)]
struct PageCache {
    entries: HashMap<String, Page>,
    order: VecDeque<String>,
    aliases: HashMap<String, String>,
    alias_order: VecDeque<String>,
    bytes: usize,
}

impl PageCache {
    fn clear(&mut self) {
        self.entries.clear();
        self.order.clear();
        self.aliases.clear();
        self.alias_order.clear();
        self.bytes = 0;
    }

    fn remove_entry(&mut self, url: &str) {
        if let Some(removed) = self.entries.remove(url) {
            self.bytes = self.bytes.saturating_sub(removed.bytes);
        }
        self.order.retain(|key| key != url);
        self.aliases.retain(|_, final_url| final_url != url);
        self.alias_order.retain(|alias| self.aliases.contains_key(alias));
    }

    fn get(&mut self, url: &str, now: u64) -> Option<Page> {
        let lookup = if self.entries.contains_key(url) {
            url.to_owned()
        } else {
            self.aliases.get(url)?.clone()
        };
        if let Some(page) = self.entries.get(&lookup) {
            if page.expires <= now {
                self.remove_entry(&lookup);
                return None;
            }
            return Some(page.clone());
        }
        if lookup != url {
            self.aliases.remove(url);
            self.alias_order.retain(|alias| alias != url);
        }
        None
    }

    fn add_alias(&mut self, initial_url: &str, final_url: &str) {
        if initial_url != final_url && self.entries.contains_key(final_url) {
            if self.aliases.contains_key(initial_url) {
                self.aliases
                    .insert(initial_url.to_owned(), final_url.to_owned());
                return;
            }
            while self.aliases.len() >= MAX_CACHE_ALIASES {
                let Some(oldest) = self.alias_order.pop_front() else {
                    break;
                };
                self.aliases.remove(&oldest);
            }
            self.alias_order.push_back(initial_url.to_owned());
            self.aliases
                .insert(initial_url.to_owned(), final_url.to_owned());
        }
    }

    fn insert_if_absent(&mut self, cache_key: String, page: Page, now: u64) -> Page {
        if let Some(existing) = self.get(&cache_key, now) {
            return existing;
        }
        if page.bytes <= CACHE_LIMIT {
            while self.bytes + page.bytes > CACHE_LIMIT {
                let Some(oldest) = self.order.pop_front() else {
                    break;
                };
                if self.entries.contains_key(&oldest) {
                    self.remove_entry(&oldest);
                }
            }
            self.bytes += page.bytes;
            self.order.push_back(cache_key.clone());
            self.entries.insert(cache_key, page.clone());
        }
        page
    }
}

#[derive(Clone)]
struct SearchCacheEntry {
    results: Vec<Hit>,
    expires: u64,
}

#[derive(Default)]
struct SearchCache {
    entries: HashMap<String, SearchCacheEntry>,
    order: VecDeque<String>,
}

impl SearchCache {
    fn clear(&mut self) {
        self.entries.clear();
        self.order.clear();
    }

    fn get(&mut self, key: &str, now: u64) -> Option<Vec<Hit>> {
        let entry = self.entries.get(key)?;
        if entry.expires <= now {
            self.entries.remove(key);
            self.order.retain(|value| value != key);
            return None;
        }
        Some(entry.results.clone())
    }

    fn insert(&mut self, key: String, results: Vec<Hit>, now: u64) {
        if !self.entries.contains_key(&key) {
            while self.entries.len() >= SEARCH_CACHE_LIMIT {
                let Some(oldest) = self.order.pop_front() else {
                    break;
                };
                self.entries.remove(&oldest);
            }
            self.order.push_back(key.clone());
        }
        self.entries.insert(
            key,
            SearchCacheEntry {
                results,
                expires: now + SEARCH_CACHE_TTL_MS,
            },
        );
    }
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
struct Hit {
    title: String,
    url: String,
    snippet: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    published_at: Option<String>,
}

struct SessionState {
    settings: Arc<SettingsService>,
    managed: Arc<ManagedProviders>,
    cache: Arc<Mutex<PageCache>>,
    search_cache: Arc<Mutex<SearchCache>>,
    closing: CancellationToken,
    inflight: TaskTracker,
}

impl SessionState {
    async fn execute(
        self: &Arc<Self>,
        name: &'static str,
        call: ToolCall,
        cancel: CancellationToken,
    ) -> ToolResult {
        if self.closing.is_cancelled() || cancel.is_cancelled() {
            return error_result(
                name,
                &WebError::new("cancelled", "Call cancelled."),
                None,
                &[],
            );
        }
        let owner = self.clone();
        let handle = self
            .inflight
            .spawn(async move { owner.run_call(name, call, cancel).await });
        match handle.await {
            Ok(result) => result,
            Err(_) => error_result(
                name,
                &WebError::new("cancelled", "Call cancelled."),
                None,
                &[],
            ),
        }
    }

    async fn run_call(
        &self,
        name: &'static str,
        call: ToolCall,
        cancel: CancellationToken,
    ) -> ToolResult {
        let call_cancel = CancellationToken::new();
        let _drop_guard = call_cancel.clone().drop_guard();
        let timeout_duration = if name == "web_search" {
            Duration::from_secs(20)
        } else {
            Duration::from_secs(30)
        };
        let mut diagnostics = Vec::new();
        let mut secret: Option<String> = None;
        let outcome = tokio::select! {
            _ = self.closing.cancelled() => {
                call_cancel.cancel();
                Err(WebError::new("cancelled", "Call cancelled."))
            }
            _ = cancel.cancelled() => {
                call_cancel.cancel();
                Err(WebError::new("cancelled", "Call cancelled."))
            }
            res = tokio::time::timeout(timeout_duration, async {
                let snapshot = self
                    .settings
                    .read_declared("web", SettingsScope::User, &call_cancel)
                    .await
                    .map_err(|_| {
                        WebError::new("settings_unavailable", "Web settings could not be read.")
                    })?;
                let document: WebDocument =
                    serde_json::from_value(snapshot.document).map_err(|_| {
                        WebError::new("settings_unavailable", "Web settings are invalid.")
                    })?;
                secret = document
                    .search_service
                    .as_ref()
                    .and_then(|s| s.api_key.clone());
                if name == "web_fetch" {
                    self.fetch_page(&call.input, &document, &call_cancel, &mut diagnostics).await
                } else {
                    self.search(&call.input, &document, &call_cancel, &mut diagnostics).await
                }
            }) => {
                match res {
                    Ok(inner) => inner,
                    Err(_) => {
                        call_cancel.cancel();
                        Err(WebError::new("timeout", "Call timed out."))
                    }
                }
            }
        };
        match outcome {
            Ok(result) => result,
            Err(err) => error_result(name, &err, secret.as_deref(), &diagnostics),
        }
    }

    async fn fetch_page(
        &self,
        args: &serde_json::Map<String, Value>,
        document: &WebDocument,
        cancel: &CancellationToken,
        diagnostics: &mut Vec<Diagnostic>,
    ) -> Result<ToolResult, WebError> {
        check_fields(args, &["url", "start_char", "max_chars", "query"])?;
        let query = match args.get("query") {
            None => None,
            Some(Value::String(text)) => {
                let trimmed = text.trim();
                if trimmed.is_empty() || trimmed.chars().count() > 300 {
                    return Err(WebError::new(
                        "invalid_input",
                        "query must contain 1 to 300 characters.",
                    ));
                }
                Some(trimmed.to_owned())
            }
            Some(_) => {
                return Err(WebError::new("invalid_input", "query must be a string."));
            }
        };
        let raw_url = args
            .get("url")
            .and_then(Value::as_str)
            .filter(|u| u.chars().count() <= 2048)
            .ok_or_else(|| {
                WebError::new(
                    "invalid_input",
                    "url is required and must contain at most 2048 characters.",
                )
            })?;
        let mut url = parse_url(raw_url)?;
        url.set_fragment(None);
        let initial_url = url.as_str().to_owned();
        let start = parse_integer(args.get("start_char"), 0, 0, MAX_SAFE_INTEGER)? as usize;
        let count = parse_integer(args.get("max_chars"), 12_000, 1_000, 50_000)? as usize;
        let mut config = NetworkConfig {
            allow_private_hosts: document.allow_private_hosts.clone(),
            proxy: web_proxy(document, &url)?,
            proxy_resolve_remote: false,
        };
        let key = document
            .search_service
            .as_ref()
            .and_then(|s| s.api_key.as_deref());
        let policy_fp = format!(
            "{}\0{}",
            document.proxy.as_deref().unwrap_or(""),
            document.allow_private_hosts.join(",")
        );
        let initial_cache_key = format!("{policy_fp}\0{initial_url}");
        let now = now_ms();
        let mut page = self.cache.lock().unwrap().get(&initial_cache_key, now);
        if page.is_none() {
            let empty_headers = HashMap::new();
            for hop in 0.. {
                let mut response = get(&url, &config, cancel, diagnostics, &empty_headers).await?;
                if (300..400).contains(&response.status) {
                    let Some(location) = response.location.as_deref() else {
                        return Err(WebError::new(
                            "http_status",
                            format!(
                                "HTTP {} {}",
                                response.status,
                                status_reason(response.status)
                            ),
                        ));
                    };
                    let joined = url.join(location).map_err(|_| {
                        WebError::new("invalid_input", "The redirect URL is invalid.")
                    })?;
                    let mut target = parse_url(joined.as_str()).map_err(|_| {
                        WebError::new("invalid_input", "The redirect URL is invalid.")
                    })?;
                    target.set_fragment(None);
                    if target.as_str().chars().count() > 2048 {
                        return Err(WebError::new(
                            "invalid_input",
                            "The redirect URL is invalid.",
                        ));
                    }
                    if host_group(&target) != host_group(&url) {
                        return Ok(ok_result(
                            format!(
                                "Redirected to {}; call web_fetch with that URL to follow it.",
                                redact(target.as_str(), key)
                            ),
                            None,
                        ));
                    }
                    if hop == 5 {
                        return Err(WebError::new(
                            "too_many_redirects",
                            "More than five redirects.",
                        ));
                    }
                    url = target;
                    config.proxy = web_proxy(document, &url)?;
                    continue;
                }
                if !(200..300).contains(&response.status) {
                    let mut detail = format!(
                        "HTTP {} {}",
                        response.status,
                        status_reason(response.status)
                    );
                    if let Some(retry_ms) = response.retry_after_ms {
                        let secs = retry_ms.div_ceil(1000);
                        detail.push_str(&format!(" (retry after ~{secs}s)"));
                    }
                    let raw_body = String::from_utf8_lossy(&response.body);
                    let snippet = redact(&summarize_error_body(&raw_body), key);
                    if !snippet.is_empty() {
                        detail.push_str(": ");
                        detail.push_str(&snippet);
                    }
                    return Err(WebError::new("http_status", detail));
                }
                if cancel.is_cancelled() {
                    return Err(WebError::new("cancelled", "Call cancelled."));
                }
                let body = std::mem::take(&mut response.body);
                let content_type = response.content_type.clone();
                let convert_url = url.clone();
                let mut conversion_diagnostics = std::mem::take(diagnostics);
                let (converted, conversion_diagnostics) = tokio::task::spawn_blocking(move || {
                    let converted = convert(
                        &body,
                        &content_type,
                        &convert_url,
                        &mut conversion_diagnostics,
                    );
                    (converted, conversion_diagnostics)
                })
                .await
                .map_err(|error| WebError::new("fetch_failed", error.to_string()))?;
                *diagnostics = conversion_diagnostics;
                let converted = converted?;
                let text = redact(&converted.text, key);
                let title = converted
                    .title
                    .map(|t| truncate_chars(&redact(&t, key), 500));
                let total = text.chars().count();
                let media = response
                    .content_type
                    .split(';')
                    .next()
                    .unwrap_or_default()
                    .trim()
                    .to_ascii_lowercase();
                let bytes = text.len() + title.as_deref().map_or(0, str::len) + url.as_str().len();
                let now = now_ms();
                let candidate = Page {
                    url: url.as_str().to_owned(),
                    status: response.status,
                    media,
                    title,
                    text,
                    total,
                    limited: response.download_limited,
                    expires: now + CACHE_TTL_MS,
                    bytes,
                };
                let final_cache_key = format!("{policy_fp}\0{}", candidate.url);
                let mut cache = self.cache.lock().unwrap();
                let inserted = cache.insert_if_absent(final_cache_key.clone(), candidate, now);
                if initial_cache_key != final_cache_key {
                    cache.add_alias(&initial_cache_key, &final_cache_key);
                }
                page = Some(inserted);
                break;
            }
        }
        let page = page.expect("page resolved");
        let title = page
            .title
            .as_deref()
            .map(|t| truncate_chars(&redact(t, key), 500));
        if let Some(query) = query {
            let focused = query_focus(&page.text, &query, count);
            let returned = focused.text.chars().count();
            let truncated = returned < page.total;
            let mut header = vec![format!("URL: {}", redact(&page.url, key))];
            if let Some(t) = &title {
                header.push(format!("Title: {t}"));
            }
            header.push(format!("Content-Type: {}", redact(&page.media, key)));
            header.push(format!("Characters: 0-{returned} of {}", page.total));
            header.push(format!(
                "Query-Focus: {} matched sections (full page: {} chars)",
                focused.matched_chunks, page.total
            ));
            if focused.fallback {
                header.push("[No sections matched query; showing page start.]".to_owned());
            }
            if truncated {
                if focused.fallback {
                    header.push(format!(
                        "[Truncated: call web_fetch again with start_char={returned} to continue.]"
                    ));
                } else {
                    header.push(
                        "[Query-focused excerpt; omit query to read full page sequentially with start_char.]"
                            .to_owned(),
                    );
                }
            }
            if page.limited {
                header.push(format!(
                    "[Download limit reached: the page exceeds {DOWNLOAD_LIMIT} bytes and later content is missing.]"
                ));
            }
            let body_text = if page.total == 0 {
                "(no text content)".to_owned()
            } else {
                redact(&focused.text, key)
            };
            let mut structured = serde_json::Map::new();
            structured.insert("url".into(), Value::String(redact(raw_url, key)));
            structured.insert("final_url".into(), Value::String(redact(&page.url, key)));
            structured.insert("status".into(), Value::from(page.status));
            structured.insert(
                "content_type".into(),
                Value::String(redact(&page.media, key)),
            );
            if let Some(t) = title {
                structured.insert("title".into(), Value::String(t));
            }
            structured.insert("start".into(), Value::from(0));
            structured.insert("end".into(), Value::from(returned));
            structured.insert("total".into(), Value::from(page.total));
            structured.insert("truncated".into(), Value::Bool(truncated));
            structured.insert("query_focused".into(), Value::Bool(!focused.fallback));
            structured.insert("download_limited".into(), Value::Bool(page.limited));
            if !diagnostics.is_empty() {
                structured.insert(
                    "diagnostics".into(),
                    serde_json::to_value(&*diagnostics).unwrap(),
                );
            }
            return Ok(ok_result(
                format!("{}\n\n{body_text}", header.join("\n")),
                Some(structured),
            ));
        }
        let end = (start + count).min(page.total);
        let slice: String = if start < end {
            page.text.chars().skip(start).take(end - start).collect()
        } else {
            String::new()
        };
        let truncated = end < page.total;
        let display_end = start.max(end);
        let mut header = vec![format!("URL: {}", redact(&page.url, key))];
        if let Some(t) = &title {
            header.push(format!("Title: {t}"));
        }
        header.push(format!("Content-Type: {}", redact(&page.media, key)));
        header.push(format!(
            "Characters: {start}-{display_end} of {}",
            page.total
        ));
        if truncated {
            header.push(format!(
                "[Truncated: call web_fetch again with start_char={end} to continue.]"
            ));
            if start == 0
                && let Some(toc) = markdown_heading_toc(&page.text)
            {
                header.push(format!("Sections (jump via start_char):\n{toc}"));
            }
        }
        if page.total < 200
            && page.media.to_ascii_lowercase().contains("html")
            && start == 0
        {
            header.push(
                "[Very little static text extracted from this HTML page; if it is client-rendered (SPA), use the `browser` tool to inspect it.]"
                    .to_owned(),
            );
        }
        if page.limited {
            header.push(format!(
                "[Download limit reached: the page exceeds {DOWNLOAD_LIMIT} bytes and later content is missing.]"
            ));
        }
        let body_text = if page.total == 0 {
            "(no text content)".to_owned()
        } else {
            redact(&slice, key)
        };
        let mut structured = serde_json::Map::new();
        structured.insert("url".into(), Value::String(redact(raw_url, key)));
        structured.insert("final_url".into(), Value::String(redact(&page.url, key)));
        structured.insert("status".into(), Value::from(page.status));
        structured.insert(
            "content_type".into(),
            Value::String(redact(&page.media, key)),
        );
        if let Some(t) = title {
            structured.insert("title".into(), Value::String(t));
        }
        structured.insert("start".into(), Value::from(start));
        structured.insert("end".into(), Value::from(display_end));
        structured.insert("total".into(), Value::from(page.total));
        structured.insert("truncated".into(), Value::Bool(truncated));
        structured.insert("download_limited".into(), Value::Bool(page.limited));
        if !diagnostics.is_empty() {
            structured.insert(
                "diagnostics".into(),
                serde_json::to_value(&*diagnostics).unwrap(),
            );
        }
        Ok(ok_result(
            format!("{}\n\n{body_text}", header.join("\n")),
            Some(structured),
        ))
    }

    async fn search(
        &self,
        args: &serde_json::Map<String, Value>,
        document: &WebDocument,
        cancel: &CancellationToken,
        diagnostics: &mut Vec<Diagnostic>,
    ) -> Result<ToolResult, WebError> {
        check_fields(
            args,
            &["query", "max_results", "allowed_domains", "blocked_domains"],
        )?;
        let query = args
            .get("query")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or_default();
        if query.is_empty() || query.chars().count() > 500 {
            return Err(WebError::new(
                "invalid_input",
                "query must contain 1 to 500 characters.",
            ));
        }
        let count = parse_integer(args.get("max_results"), 5, 1, 10)? as usize;
        let allowed = parse_filters(args.get("allowed_domains"))?;
        let blocked = parse_filters(args.get("blocked_domains"))?;
        if allowed.is_some() && blocked.is_some() {
            return Err(WebError::new(
                "invalid_input",
                "Domain filters are mutually exclusive.",
            ));
        }
        let effective_query = if let Some(allowed) = &allowed {
            let ops = allowed
                .iter()
                .map(|h| format!("site:{h}"))
                .collect::<Vec<_>>()
                .join(" OR ");
            if ops.is_empty() {
                query.to_owned()
            } else {
                format!("{query} ({ops})")
            }
        } else if let Some(blocked) = &blocked {
            let ops = blocked
                .iter()
                .map(|h| format!("-site:{h}"))
                .collect::<Vec<_>>()
                .join(" ");
            if ops.is_empty() {
                query.to_owned()
            } else {
                format!("{query} {ops}")
            }
        } else {
            query.to_owned()
        };
        let service = document.search_service.as_ref();
        let fingerprint = self.search_config_fingerprint(document, cancel).await;
        let cache_key = search_cache_key(
            &effective_query,
            count,
            allowed.as_deref(),
            blocked.as_deref(),
            &fingerprint,
        );
        let now = now_ms();
        let results = if let Some(cached) = self.search_cache.lock().unwrap().get(&cache_key, now) {
            cached
        } else {
            let raw = search_hits(
                &self.managed,
                document,
                query,
                &effective_query,
                count,
                allowed.as_deref(),
                blocked.as_deref(),
                cancel,
                diagnostics,
            )
            .await?;
            let results: Vec<Hit> = raw
                .into_iter()
                .filter(|hit| {
                    let Ok(parsed) = Url::parse(&hit.url) else {
                        return false;
                    };
                    let host = hostname(&parsed);
                    allowed.as_ref().is_none_or(|a| within_domains(&host, a))
                        && blocked.as_ref().is_none_or(|b| !within_domains(&host, b))
                })
                .take(count)
                .collect();
            self.search_cache
                .lock()
                .unwrap()
                .insert(cache_key, results.clone(), now_ms());
            results
        };
        let safe_query = redact(query, service.and_then(|s| s.api_key.as_deref()));
        let content = if results.is_empty() {
            format!("No results for \"{safe_query}\".")
        } else {
            let formatted = results
                .iter()
                .enumerate()
                .map(|(i, hit)| {
                    let dated = match hit.published_at.as_deref().map(str::trim) {
                        Some(date) if !date.is_empty() => format!(" ({date})"),
                        _ => String::new(),
                    };
                    format!("[{}] {}{}\n{}\n{}", i + 1, hit.title, dated, hit.url, hit.snippet)
                })
                .collect::<Vec<_>>()
                .join("\n\n");
            format!(
                "Search results for \"{safe_query}\" ({} results)\n\n{formatted}",
                results.len()
            )
        };
        let mut structured = serde_json::Map::new();
        structured.insert("results".into(), serde_json::to_value(&results).unwrap());
        if !diagnostics.is_empty() {
            structured.insert(
                "diagnostics".into(),
                serde_json::to_value(&*diagnostics).unwrap(),
            );
        }
        Ok(ok_result(content, Some(structured)))
    }

    async fn search_config_fingerprint(
        &self,
        document: &WebDocument,
        cancel: &CancellationToken,
    ) -> String {
        let uses_managed = document
            .search_service
            .as_ref()
            .is_none_or(|service| service.kind == "account");
        let managed = match self.managed.providers(cancel).await {
            Ok(providers) => {
                let mut value = String::from("providers");
                for provider in &providers {
                    value.push('|');
                    value.push_str(&provider.provider_id);
                    value.push('\u{1f}');
                    value.push_str(&provider.display_name);
                }
                if uses_managed {
                    let statuses = futures_util::future::join_all(
                        providers
                            .iter()
                            .map(|provider| self.managed.status(&provider.provider_id, cancel)),
                    )
                    .await;
                    for status in statuses {
                        match status {
                            Ok(snapshot) => {
                                value.push_str("|status:ok:");
                                value.push_str(&snapshot.credential_epoch);
                                value.push(':');
                                value.push_str(&snapshot.generation.to_string());
                                if let Some(account) = snapshot.account {
                                    value.push(':');
                                    value.push_str(&account.issuer);
                                    value.push(':');
                                    value.push_str(&account.subject);
                                }
                            }
                            Err(error) => {
                                value.push_str("|status:err:");
                                value.push_str(error.code);
                            }
                        }
                    }
                }
                value
            }
            Err(error) => format!("unavailable:{}", error.code),
        };
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        {
            use std::hash::{Hash, Hasher};
            match &document.search_service {
                Some(service) => {
                    true.hash(&mut hasher);
                    service.kind.hash(&mut hasher);
                    service.endpoint.hash(&mut hasher);
                    service.api_key.hash(&mut hasher);
                }
                None => false.hash(&mut hasher),
            }
            document.proxy.hash(&mut hasher);
            document.allow_private_hosts.hash(&mut hasher);
            managed.hash(&mut hasher);
            format!("{:016x}", hasher.finish())
        }
    }
}

fn normalized_search_query(effective_query: &str) -> String {
    effective_query
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

fn search_cache_key(
    effective_query: &str,
    count: usize,
    allowed: Option<&[String]>,
    blocked: Option<&[String]>,
    fingerprint: &str,
) -> String {
    let allowed = allowed.map(|values| values.join(",")).unwrap_or_default();
    let blocked = blocked.map(|values| values.join(",")).unwrap_or_default();
    format!(
        "{fingerprint}\n{}\n{count}\n{allowed}\n{blocked}",
        normalized_search_query(effective_query)
    )
}

struct FocusedPage {
    text: String,
    matched_chunks: usize,
    fallback: bool,
}

struct PageChunk {
    heading: Option<String>,
    body: String,
}

fn query_focus(text: &str, query: &str, max_chars: usize) -> FocusedPage {
    let terms = query_terms(query);
    let chunks = page_chunks(text);
    let doc_freqs = term_document_frequencies(&chunks, &terms);
    let chunk_count = chunks.len().max(1);
    let mut scored: Vec<(usize, usize)> = chunks
        .iter()
        .enumerate()
        .filter_map(|(index, chunk)| {
            let score = chunk_score(chunk, &terms, &doc_freqs, chunk_count);
            (score > 0).then_some((index, score))
        })
        .collect();
    if scored.is_empty() {
        return FocusedPage {
            text: text.chars().take(max_chars).collect(),
            matched_chunks: 0,
            fallback: true,
        };
    }
    scored.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    let mut selected = Vec::new();
    let mut selected_set = std::collections::HashSet::new();
    let mut remaining = max_chars;
    for (index, _) in &scored {
        if !selected_set.insert(*index) {
            continue;
        }
        let standalone = render_chunk(&chunks[*index], None);
        let len = standalone.chars().count();
        if len == 0 {
            continue;
        }
        if len <= remaining {
            selected.push(*index);
            remaining = remaining.saturating_sub(len + 2);
            // Pair a matching prose chunk with its immediately following code example
            // under the same heading so API explanations keep their runnable snippet.
            let next_idx = *index + 1;
            if !is_code_chunk(&chunks[*index])
                && next_idx < chunks.len()
                && chunks[next_idx].heading == chunks[*index].heading
                && is_code_chunk(&chunks[next_idx])
                && !selected_set.contains(&next_idx)
            {
                let next_len = chunks[next_idx].body.chars().count();
                if next_len > 0 && next_len <= remaining {
                    selected_set.insert(next_idx);
                    selected.push(next_idx);
                    remaining = remaining.saturating_sub(next_len + 2);
                }
            }
        } else if (selected.is_empty() && remaining > 0) || remaining > 80 {
            selected.push(*index);
            break;
        }
    }
    if selected.is_empty() {
        return FocusedPage {
            text: text.chars().take(max_chars).collect(),
            matched_chunks: 0,
            fallback: true,
        };
    }
    selected.sort_unstable();
    let mut body = String::new();
    let mut body_chars = 0usize;
    let mut last_heading: Option<&str> = None;
    let mut matched_chunks = 0usize;
    for index in selected {
        let chunk = &chunks[index];
        let rendered = render_chunk(chunk, last_heading);
        if rendered.is_empty() {
            continue;
        }
        let separator = if body.is_empty() { 0 } else { 2 };
        let available = max_chars.saturating_sub(body_chars + separator);
        if available == 0 {
            break;
        }
        if !body.is_empty() {
            body.push_str("\n\n");
            body_chars += 2;
        }
        let rendered_chars = rendered.chars().count();
        if rendered_chars <= available {
            body.push_str(&rendered);
            body_chars += rendered_chars;
        } else {
            body.extend(rendered.chars().take(available));
            matched_chunks += 1;
            break;
        }
        matched_chunks += 1;
        if let Some(heading) = &chunk.heading {
            last_heading = Some(heading.as_str());
        }
    }
    if body.is_empty() {
        return FocusedPage {
            text: text.chars().take(max_chars).collect(),
            matched_chunks: 0,
            fallback: true,
        };
    }
    FocusedPage {
        text: body,
        matched_chunks,
        fallback: false,
    }
}

fn render_chunk(chunk: &PageChunk, last_heading: Option<&str>) -> String {
    let duplicate = chunk.heading.as_deref() == last_heading && chunk.heading.is_some();
    let mut rendered = String::new();
    if let Some(heading) = &chunk.heading
        && !duplicate
    {
        rendered.push_str(heading);
        rendered.push_str("\n\n");
    }
    rendered.push_str(&chunk.body);
    rendered
}

fn is_code_chunk(chunk: &PageChunk) -> bool {
    let trimmed = chunk.body.trim_start();
    trimmed.starts_with("```") || trimmed.starts_with("~~~")
}

fn update_markdown_fence(line: &str, in_fence: &mut Option<(char, usize)>) {
    let trimmed = line.trim_start();
    let Some(first) = trimmed.chars().next() else {
        return;
    };
    if first != '`' && first != '~' {
        return;
    }
    let count = trimmed.chars().take_while(|&ch| ch == first).count();
    if count < 3 {
        return;
    }
    let rest = &trimmed[count..];
    match *in_fence {
        None => {
            // Backtick info strings cannot contain backticks (CommonMark).
            if first == '~' || !rest.contains('`') {
                *in_fence = Some((first, count));
            }
        }
        Some((open_char, open_len)) => {
            if first == open_char && count >= open_len && rest.trim().is_empty() {
                *in_fence = None;
            }
        }
    }
}

fn page_chunks(text: &str) -> Vec<PageChunk> {
    fn flush(heading: &Option<String>, paragraph: &mut Vec<&str>, chunks: &mut Vec<PageChunk>) {
        if paragraph.is_empty() {
            return;
        }
        let body = paragraph.join("\n").trim().to_owned();
        paragraph.clear();
        if !body.is_empty() {
            chunks.push(PageChunk {
                heading: heading.clone(),
                body,
            });
        }
    }
    let mut chunks = Vec::new();
    let mut heading: Option<String> = None;
    let mut paragraph: Vec<&str> = Vec::new();
    let mut in_fence: Option<(char, usize)> = None;
    for line in text.lines() {
        let was_in_fence = in_fence.is_some();
        update_markdown_fence(line, &mut in_fence);
        let now_in_fence = in_fence.is_some();
        if !was_in_fence && now_in_fence {
            // Start a dedicated chunk for a fenced code block so prose and code
            // stay cleanly separated and code blocks are never split mid-block.
            flush(&heading, &mut paragraph, &mut chunks);
            paragraph.push(line);
            continue;
        }
        if was_in_fence {
            paragraph.push(line);
            if !now_in_fence {
                flush(&heading, &mut paragraph, &mut chunks);
            }
            continue;
        }
        if is_markdown_heading(line) {
            flush(&heading, &mut paragraph, &mut chunks);
            heading = Some(line.trim_end().to_owned());
        } else if line.trim().is_empty() {
            flush(&heading, &mut paragraph, &mut chunks);
        } else {
            paragraph.push(line);
        }
    }
    flush(&heading, &mut paragraph, &mut chunks);
    chunks
}

fn is_markdown_heading(line: &str) -> bool {
    let bytes = line.as_bytes();
    let hashes = bytes.iter().take_while(|byte| **byte == b'#').count();
    (1..=6).contains(&hashes) && matches!(bytes.get(hashes), Some(b' ' | b'\t'))
}

fn is_stopword(term: &str) -> bool {
    matches!(
        term,
        "a" | "an"
            | "the"
            | "in"
            | "on"
            | "at"
            | "to"
            | "of"
            | "for"
            | "by"
            | "with"
            | "from"
            | "is"
            | "are"
            | "was"
            | "were"
            | "be"
            | "as"
            | "or"
            | "and"
            | "not"
            | "it"
            | "this"
            | "that"
            | "how"
            | "what"
            | "why"
            | "when"
            | "where"
            | "can"
            | "do"
            | "does"
    )
}

fn push_camel_parts(raw: &str, push: &mut impl FnMut(String)) {
    let chars: Vec<char> = raw.chars().collect();
    if chars.len() < 3 {
        return;
    }
    let mut start = 0usize;
    for i in 1..chars.len() {
        let prev = chars[i - 1];
        let curr = chars[i];
        let next = chars.get(i + 1).copied();
        let boundary = (prev.is_ascii_lowercase() && curr.is_ascii_uppercase())
            || (prev.is_ascii_uppercase()
                && curr.is_ascii_uppercase()
                && next.is_some_and(|c| c.is_ascii_lowercase()))
            || (prev.is_ascii_alphabetic() && curr.is_ascii_digit())
            || (prev.is_ascii_digit() && curr.is_ascii_alphabetic());
        if boundary {
            let part: String = chars[start..i].iter().collect::<String>().to_lowercase();
            if part.len() >= 2 {
                push(part);
            }
            start = i;
        }
    }
    if start > 0 && start < chars.len() {
        let part: String = chars[start..].iter().collect::<String>().to_lowercase();
        if part.len() >= 2 {
            push(part);
        }
    }
}

fn query_terms(query: &str) -> Vec<String> {
    let chars: Vec<char> = query.chars().collect();
    let mut raw_terms = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let mut push = |term: String| {
        if !term.is_empty() && seen.insert(term.clone()) {
            raw_terms.push(term);
        }
    };
    let mut index = 0;
    while index < chars.len() {
        let character = chars[index];
        if character.is_ascii_alphanumeric() {
            let start = index;
            while index < chars.len() && chars[index].is_ascii_alphanumeric() {
                index += 1;
            }
            let raw: String = chars[start..index].iter().collect();
            push(raw.to_lowercase());
            push_camel_parts(&raw, &mut push);
        } else if is_cjk(character) {
            let start = index;
            while index < chars.len() && is_cjk(chars[index]) {
                index += 1;
            }
            let segment: Vec<char> = chars[start..index].to_vec();
            push(segment.iter().collect());
            if segment.len() >= 2 {
                for pair in segment.windows(2) {
                    push(pair.iter().collect());
                }
            }
        } else if character.is_alphanumeric() {
            let start = index;
            while index < chars.len()
                && chars[index].is_alphanumeric()
                && !chars[index].is_ascii_alphanumeric()
                && !is_cjk(chars[index])
            {
                index += 1;
            }
            push(chars[start..index].iter().collect::<String>().to_lowercase());
        } else {
            index += 1;
        }
    }
    let filtered: Vec<String> = raw_terms
        .iter()
        .filter(|term| !is_stopword(term))
        .cloned()
        .collect();
    if filtered.is_empty() {
        raw_terms
    } else {
        filtered
    }
}

fn summarize_error_body(raw: &str) -> String {
    let mut cleaned = String::with_capacity(raw.len().min(1024));
    let mut in_tag = false;
    let mut skip_block: Option<&[u8]> = None;
    let bytes = raw.as_bytes();
    let mut i = 0;
    while i < bytes.len() && cleaned.len() < 1024 {
        if let Some(end_tag) = skip_block {
            if bytes[i..].len() >= end_tag.len()
                && bytes[i..i + end_tag.len()].eq_ignore_ascii_case(end_tag)
            {
                i += end_tag.len();
                skip_block = None;
                continue;
            }
            i += 1;
            continue;
        }
        if in_tag {
            if bytes[i] == b'>' {
                in_tag = false;
            }
            i += 1;
            continue;
        }
        if bytes[i] == b'<' {
            let rest = &bytes[i..];
            if rest.len() >= 7 && rest[..7].eq_ignore_ascii_case(b"<script") {
                skip_block = Some(b"</script>");
                i += 7;
                continue;
            }
            if rest.len() >= 6 && rest[..6].eq_ignore_ascii_case(b"<style") {
                skip_block = Some(b"</style>");
                i += 6;
                continue;
            }
            in_tag = true;
            if !cleaned.ends_with(' ') && !cleaned.is_empty() {
                cleaned.push(' ');
            }
            i += 1;
            continue;
        }
        let ch = raw[i..].chars().next().unwrap_or('\0');
        let ch_len = ch.len_utf8();
        if ch.is_whitespace() {
            if !cleaned.ends_with(' ') && !cleaned.is_empty() {
                cleaned.push(' ');
            }
        } else if !ch.is_control() {
            cleaned.push(ch);
        }
        i += ch_len;
    }
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    truncate_chars(trimmed, 512)
}

fn is_cjk(character: char) -> bool {
    let code = character as u32;
    matches!(
        code,
        0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xF900..=0xFAFF | 0x20000..=0x2EBEF
    )
}

fn count_term_hits(haystack: &str, term: &str) -> usize {
    if term.is_empty() {
        return 0;
    }
    if !term.is_ascii() {
        return haystack.matches(term).count();
    }
    let bytes = haystack.as_bytes();
    let needle = term.as_bytes();
    let mut count = 0usize;
    let mut offset = 0usize;
    while let Some(pos) = haystack[offset..].find(term) {
        let start = offset + pos;
        let end = start + needle.len();
        let left_ok = start == 0 || !bytes[start - 1].is_ascii_alphanumeric();
        let right_ok = end == bytes.len() || !bytes[end].is_ascii_alphanumeric();
        if left_ok && right_ok {
            count += 1;
        }
        offset = start + needle.len();
    }
    count
}

fn term_document_frequencies(chunks: &[PageChunk], terms: &[String]) -> Vec<usize> {
    let mut freqs = vec![0usize; terms.len()];
    for chunk in chunks {
        let heading = chunk.heading.as_deref().unwrap_or_default().to_lowercase();
        let body = chunk.body.to_lowercase();
        for (i, term) in terms.iter().enumerate() {
            if count_term_hits(&heading, term) > 0 || count_term_hits(&body, term) > 0 {
                freqs[i] += 1;
            }
        }
    }
    freqs
}

fn chunk_score(
    chunk: &PageChunk,
    terms: &[String],
    doc_freqs: &[usize],
    chunk_count: usize,
) -> usize {
    if terms.is_empty() {
        return 0;
    }
    let heading = chunk.heading.as_deref().unwrap_or_default().to_lowercase();
    let body = chunk.body.to_lowercase();
    let mut unique_weight = 0usize;
    let mut tf_weight = 0usize;
    let mut heading_weight = 0usize;
    for (i, term) in terms.iter().enumerate() {
        let heading_count = count_term_hits(&heading, term);
        let body_count = count_term_hits(&body, term);
        let hits = heading_count + body_count;
        if hits == 0 {
            continue;
        }
        let df = doc_freqs.get(i).copied().unwrap_or(1).max(1);
        let idf = 100 + (chunk_count * 100) / (df + 1);
        unique_weight += idf;
        tf_weight += hits.min(8) * (idf / 10).max(1);
        heading_weight += heading_count.min(4) * (idf / 4).max(1);
    }
    unique_weight + tf_weight + heading_weight
}

#[allow(clippy::too_many_arguments)]
async fn search_hits(
    managed: &ManagedProviders,
    document: &WebDocument,
    query: &str,
    effective_query: &str,
    count: usize,
    allowed: Option<&[String]>,
    blocked: Option<&[String]>,
    cancel: &CancellationToken,
    diagnostics: &mut Vec<Diagnostic>,
) -> Result<Vec<Hit>, WebError> {
    let service = document.search_service.as_ref();
    if service.is_none_or(|s| s.kind == "account") {
        if service.is_some_and(|s| s.endpoint.is_some() || s.api_key.is_some()) {
            return Err(WebError::new(
                "search_unavailable",
                "The configured search service is unusable.",
            ));
        }
        let relay_query = if effective_query.chars().count() > 500 {
            query
        } else {
            effective_query
        };
        match managed
            .search(
                WebSearchRequest {
                    query: relay_query.to_owned(),
                    count: count as u32,
                },
                cancel,
            )
            .await
        {
            Ok(reply) => {
                let mut hits = Vec::with_capacity(reply.results.len());
                for item in reply.results {
                    let url = parse_url(&item.url).map_err(|_| {
                        WebError::new("search_failed", "The search service returned invalid data.")
                    })?;
                    let published_at = item
                        .published_at
                        .map(|p| plain_text(&p))
                        .filter(|p| !p.is_empty())
                        .map(|p| truncate_chars(&p, 500));
                    hits.push(Hit {
                        title: truncate_chars(&plain_text(&item.title), 500),
                        url: url.to_string(),
                        snippet: truncate_chars(&plain_text(&item.snippet), 500),
                        published_at,
                    });
                }
                return Ok(hits);
            }
            Err(ManagedSearchError::NoBackend) => {
                return query_adapter(
                    SearchAdapter::DuckDuckGo,
                    None,
                    document,
                    query,
                    effective_query,
                    count,
                    allowed,
                    blocked,
                    cancel,
                    diagnostics,
                )
                .await;
            }
            Err(err) => {
                if cancel.is_cancelled() {
                    return Err(WebError::new("cancelled", "Call cancelled."));
                }
                return match err {
                    ManagedSearchError::Unavailable => Err(WebError::new(
                        "search_unavailable",
                        "No usable search service is configured. The user can choose one in Settings, under Web search.",
                    )),
                    ManagedSearchError::SearchFailed => {
                        Err(WebError::new("search_failed", "The search service failed."))
                    }
                    ManagedSearchError::NoBackend => unreachable!("handled above"),
                };
            }
        }
    }
    let unavailable = || {
        WebError::new(
            "search_unavailable",
            "No usable search service is configured. The user can choose one in Settings, under Web search.",
        )
    };
    let Some(s) = service else {
        return Err(unavailable());
    };
    let Some(adapter) = SearchAdapter::named(&s.kind) else {
        return Err(unavailable());
    };
    if adapter.requires_key() && s.api_key.is_none() {
        return Err(unavailable());
    }
    if let Some(api_key) = s.api_key.as_deref()
        && (http::HeaderValue::from_str(api_key).is_err()
            || api_key.bytes().any(|b| b < 0x20 || b == 0x7f))
    {
        return Err(WebError::new(
            "search_unavailable",
            "The configured search service is unusable.",
        ));
    }
    query_adapter(
        adapter,
        Some(s),
        document,
        query,
        effective_query,
        count,
        allowed,
        blocked,
        cancel,
        diagnostics,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn query_adapter(
    adapter: SearchAdapter,
    service: Option<&SearchServiceConfig>,
    document: &WebDocument,
    query: &str,
    effective_query: &str,
    count: usize,
    allowed: Option<&[String]>,
    blocked: Option<&[String]>,
    cancel: &CancellationToken,
    diagnostics: &mut Vec<Diagnostic>,
) -> Result<Vec<Hit>, WebError> {
    let api_key = service.and_then(|s| s.api_key.as_deref());
    let key = api_key.unwrap_or_default();
    let endpoint = service
        .and_then(|s| s.endpoint.as_deref())
        .unwrap_or(adapter.default_endpoint());
    let unusable = || {
        WebError::new(
            "search_unavailable",
            "The configured search service is unusable.",
        )
    };
    let mut url = parse_url(endpoint).map_err(|_| unusable())?;
    if adapter == SearchAdapter::DuckDuckGo {
        let custom_endpoint = service.and_then(|s| s.endpoint.as_deref()).is_some();
        let fallback = bing_rss_url(effective_query);
        return query_duckduckgo(
            &url,
            &fallback,
            custom_endpoint,
            api_key,
            document,
            effective_query,
            cancel,
            diagnostics,
        )
        .await;
    }
    let proxy = web_proxy(document, &url).map_err(|_| unusable())?;
    let config = NetworkConfig {
        allow_private_hosts: document.allow_private_hosts.clone(),
        proxy,
        proxy_resolve_remote: true,
    };
    let bearer = || HashMap::from([("Authorization".to_owned(), format!("Bearer {key}"))]);
    let response = match adapter {
        SearchAdapter::Brave => {
            url.query_pairs_mut()
                .append_pair("q", effective_query)
                .append_pair("count", &count.to_string());
            let headers = HashMap::from([
                ("Accept".to_owned(), "application/json".to_owned()),
                ("Accept-Encoding".to_owned(), "gzip".to_owned()),
                ("X-Subscription-Token".to_owned(), key.to_owned()),
            ]);
            get(&url, &config, cancel, diagnostics, &headers).await?
        }
        SearchAdapter::DeepSeek => {
            let wanted = if allowed.is_some() || blocked.is_some() {
                count * FILTERED_OVERFETCH
            } else {
                count
            };
            let body = json!({"query": query, "count": wanted, "need_content": false});
            post_json(&url, &body, &config, cancel, diagnostics, &bearer()).await?
        }
        SearchAdapter::Tavily => {
            let mut body = json!({
                "query": query,
                "max_results": count,
                "include_answer": false,
            });
            if let Some(allowed) = allowed {
                body["include_domains"] = json!(allowed);
            }
            if let Some(blocked) = blocked {
                body["exclude_domains"] = json!(blocked);
            }
            post_json(&url, &body, &config, cancel, diagnostics, &bearer()).await?
        }
        SearchAdapter::DuckDuckGo => unreachable!("DuckDuckGo is handled above"),
        SearchAdapter::Exa => {
            let body = json!({
                "query": effective_query,
                "numResults": count,
                "contents": {"highlights": true},
            });
            let headers = HashMap::from([
                ("Accept".to_owned(), "application/json".to_owned()),
                ("x-api-key".to_owned(), key.to_owned()),
            ]);
            post_json(&url, &body, &config, cancel, diagnostics, &headers).await?
        }
        SearchAdapter::Serper => {
            let body = json!({"q": effective_query, "num": count});
            let headers = HashMap::from([
                ("Accept".to_owned(), "application/json".to_owned()),
                ("X-API-KEY".to_owned(), key.to_owned()),
            ]);
            post_json(&url, &body, &config, cancel, diagnostics, &headers).await?
        }
        SearchAdapter::Bocha => {
            let body = json!({"query": effective_query, "count": count, "summary": true});
            let headers = HashMap::from([
                ("Accept".to_owned(), "application/json".to_owned()),
                ("Authorization".to_owned(), format!("Bearer {key}")),
            ]);
            post_json(&url, &body, &config, cancel, diagnostics, &headers).await?
        }
    };
    if !(200..300).contains(&response.status) {
        return Err(search_error(response.status, &response.body, api_key));
    }
    if response.download_limited {
        return Err(WebError::new("search_failed", "The search service failed."));
    }
    let value: Value = serde_json::from_slice(&response.body)
        .map_err(|_| WebError::new("search_failed", "The search service returned invalid data."))?;
    match adapter {
        SearchAdapter::Brave => parse_brave(&value, key),
        SearchAdapter::DeepSeek => parse_results(&value, key, &["summary", "snippet"], "date"),
        SearchAdapter::Tavily => parse_results(&value, key, &["content"], "published_date"),
        SearchAdapter::Exa => parse_exa(&value, key),
        SearchAdapter::Serper => parse_serper(&value, key),
        SearchAdapter::Bocha => parse_bocha(&value, key),
        SearchAdapter::DuckDuckGo => unreachable!("DuckDuckGo responses are HTML"),
    }
}

fn search_error(status: u16, body: &[u8], key: Option<&str>) -> WebError {
    let message = match search_error_detail(body, key) {
        Some(detail) => format!("The search service failed (HTTP {status}): {detail}"),
        None => format!("The search service failed (HTTP {status})."),
    };
    WebError::new("search_failed", message)
}

fn search_error_detail(body: &[u8], key: Option<&str>) -> Option<String> {
    let text = String::from_utf8_lossy(body);
    let detail = error_detail_from_json(&text).or_else(|| {
        let plain = plain_text(&text);
        (!plain.is_empty()).then_some(plain)
    })?;
    let cleaned = plain_text(&detail);
    if cleaned.is_empty() {
        return None;
    }
    Some(truncate_chars(&redact(&cleaned, key), 200))
}

fn error_detail_from_json(text: &str) -> Option<String> {
    let value: Value = serde_json::from_str(text).ok()?;
    let obj = value.as_object()?;
    let pick = |text: Option<&str>| {
        text.map(str::to_owned)
            .filter(|text| !text.trim().is_empty())
    };
    if let Some(error) = obj.get("error") {
        if let Some(text) = pick(error.as_str()) {
            return Some(text);
        }
        if let Some(error) = error.as_object() {
            if let Some(text) = pick(error.get("detail").and_then(Value::as_str)) {
                return Some(text);
            }
            if let Some(text) = pick(error.get("message").and_then(Value::as_str)) {
                return Some(text);
            }
        }
    }
    if let Some(detail) = obj.get("detail") {
        if let Some(detail) = detail.as_object() {
            if let Some(text) = pick(detail.get("error").and_then(Value::as_str)) {
                return Some(text);
            }
            if let Some(text) = pick(detail.get("message").and_then(Value::as_str)) {
                return Some(text);
            }
        }
        if let Some(text) = pick(detail.as_str()) {
            return Some(text);
        }
    }
    for name in ["message", "msg"] {
        if let Some(text) = pick(obj.get(name).and_then(Value::as_str)) {
            return Some(text);
        }
    }
    None
}

fn bing_rss_url(query: &str) -> Url {
    let mut url = Url::parse("https://www.bing.com/search").expect("valid Bing URL");
    url.query_pairs_mut()
        .append_pair("format", "rss")
        .append_pair("q", query);
    url
}

#[allow(clippy::too_many_arguments)]
async fn query_duckduckgo(
    url: &Url,
    fallback: &Url,
    custom_endpoint: bool,
    api_key: Option<&str>,
    document: &WebDocument,
    effective_query: &str,
    cancel: &CancellationToken,
    diagnostics: &mut Vec<Diagnostic>,
) -> Result<Vec<Hit>, WebError> {
    let unusable = || {
        WebError::new(
            "search_unavailable",
            "The configured search service is unusable.",
        )
    };
    let proxy = web_proxy(document, url).map_err(|_| unusable())?;
    let config = NetworkConfig {
        allow_private_hosts: document.allow_private_hosts.clone(),
        proxy,
        proxy_resolve_remote: true,
    };
    let result =
        fetch_duckduckgo(url, &config, api_key, effective_query, cancel, diagnostics).await;
    if custom_endpoint {
        return result;
    }
    if let Ok(hits) = result
        && !hits.is_empty()
    {
        return Ok(hits);
    }
    let proxy = web_proxy(document, fallback).map_err(|_| unusable())?;
    let config = NetworkConfig {
        allow_private_hosts: document.allow_private_hosts.clone(),
        proxy,
        proxy_resolve_remote: true,
    };
    fetch_bing_rss(fallback, &config, api_key, cancel, diagnostics).await
}

async fn fetch_duckduckgo(
    url: &Url,
    config: &NetworkConfig,
    api_key: Option<&str>,
    effective_query: &str,
    cancel: &CancellationToken,
    diagnostics: &mut Vec<Diagnostic>,
) -> Result<Vec<Hit>, WebError> {
    let headers = HashMap::from([
        ("Accept".to_owned(), "text/html".to_owned()),
        (
            "Referer".to_owned(),
            "https://html.duckduckgo.com/".to_owned(),
        ),
        ("User-Agent".to_owned(), BROWSER_USER_AGENT.to_owned()),
    ]);
    let form = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("q", effective_query)
        .append_pair("b", "")
        .finish();
    let response = post_form(url, &form, config, cancel, diagnostics, &headers).await?;
    if !(200..300).contains(&response.status) {
        return Err(search_error(response.status, &response.body, api_key));
    }
    if response.download_limited {
        return Err(WebError::new("search_failed", "The search service failed."));
    }
    parse_duckduckgo(&String::from_utf8_lossy(&response.body))
}

async fn fetch_bing_rss(
    url: &Url,
    config: &NetworkConfig,
    api_key: Option<&str>,
    cancel: &CancellationToken,
    diagnostics: &mut Vec<Diagnostic>,
) -> Result<Vec<Hit>, WebError> {
    let headers = HashMap::from([
        (
            "Accept".to_owned(),
            "application/rss+xml, application/xml;q=0.9, */*;q=0.1".to_owned(),
        ),
        ("User-Agent".to_owned(), BROWSER_USER_AGENT.to_owned()),
    ]);
    let response = get(url, config, cancel, diagnostics, &headers).await?;
    if !(200..300).contains(&response.status) {
        return Err(search_error(response.status, &response.body, api_key));
    }
    if response.download_limited {
        return Err(WebError::new("search_failed", "The search service failed."));
    }
    Ok(parse_bing_rss(&String::from_utf8_lossy(&response.body)))
}

fn parse_bing_rss(xml: &str) -> Vec<Hit> {
    static ITEM: OnceLock<Regex> = OnceLock::new();
    static TITLE: OnceLock<Regex> = OnceLock::new();
    static LINK: OnceLock<Regex> = OnceLock::new();
    static DESCRIPTION: OnceLock<Regex> = OnceLock::new();
    static PUB_DATE: OnceLock<Regex> = OnceLock::new();
    let item_re = ITEM.get_or_init(|| {
        Regex::new(r"(?is)<item\b[^>]*>(.*?)</item\s*>").expect("valid RSS item regex")
    });
    let title_re = TITLE.get_or_init(|| {
        Regex::new(r"(?is)<title\b[^>]*>(.*?)</title\s*>").expect("valid RSS title regex")
    });
    let link_re = LINK.get_or_init(|| {
        Regex::new(r"(?is)<link\b[^>]*>(.*?)</link\s*>").expect("valid RSS link regex")
    });
    let description_re = DESCRIPTION.get_or_init(|| {
        Regex::new(r"(?is)<description\b[^>]*>(.*?)</description\s*>")
            .expect("valid RSS description regex")
    });
    let pub_date_re = PUB_DATE.get_or_init(|| {
        Regex::new(r"(?is)<pubDate\b[^>]*>(.*?)</pubDate\s*>").expect("valid RSS pubDate regex")
    });
    let mut hits = Vec::new();
    for caps in item_re.captures_iter(xml) {
        let block = caps.get(1).map_or("", |m| m.as_str());
        let title = clean_rss_text(rss_field(title_re, block));
        let link = clean_rss_text(rss_field(link_re, block));
        if title.is_empty() || link.is_empty() {
            continue;
        }
        let Ok(url) = parse_url(&link) else {
            continue;
        };
        let snippet = clean_rss_text(rss_field(description_re, block));
        let published_at = Some(clean_rss_text(rss_field(pub_date_re, block)))
            .filter(|published| !published.is_empty())
            .map(|published| truncate_chars(&published, 500));
        hits.push(Hit {
            title: truncate_chars(&title, 500),
            url: url.to_string(),
            snippet: truncate_chars(&snippet, 500),
            published_at,
        });
    }
    hits
}

fn rss_field<'a>(re: &Regex, item: &'a str) -> &'a str {
    re.captures(item)
        .and_then(|caps| caps.get(1))
        .map_or("", |m| m.as_str())
}

fn clean_rss_text(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw.trim();
    while let Some(start) = rest.find("<![CDATA[") {
        let before = html_escape::decode_html_entities(&rest[..start]);
        append_rss_text(&mut out, &before);
        let after = &rest[start + "<![CDATA[".len()..];
        match after.find("]]>") {
            Some(end) => {
                append_rss_text(&mut out, &after[..end]);
                rest = &after[end + "]]>".len()..];
            }
            None => {
                append_rss_text(&mut out, after);
                rest = "";
                break;
            }
        }
    }
    if !rest.is_empty() {
        let rest = html_escape::decode_html_entities(rest);
        append_rss_text(&mut out, &rest);
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn append_rss_text(out: &mut String, html: &str) {
    static TAGS: OnceLock<Regex> = OnceLock::new();
    let tags = TAGS.get_or_init(|| {
        Regex::new(r"(?is)<!--.*?-->|</?[a-z][a-z0-9:-]*(?:\s[^>]*)?/?>")
            .expect("valid HTML tag regex")
    });
    let stripped = tags.replace_all(html, "");
    out.push_str(&html_escape::decode_html_entities(&stripped));
}

fn parse_duckduckgo(html: &str) -> Result<Vec<Hit>, WebError> {
    static ANCHOR: OnceLock<Regex> = OnceLock::new();
    let anchor = ANCHOR
        .get_or_init(|| Regex::new(r"(?is)<a\b([^>]*)>(.*?)</a\s*>").expect("valid anchor regex"));
    let mut titles = Vec::new();
    for caps in anchor.captures_iter(html) {
        let whole = caps.get(0).unwrap();
        let attrs = caps.get(1).map(|m| m.as_str()).unwrap_or_default();
        if !has_class(attrs, "result__a") {
            continue;
        }
        let Some(href) = href_attr(attrs) else {
            continue;
        };
        let title = plain_text(caps.get(2).map(|m| m.as_str()).unwrap_or_default());
        if title.is_empty() {
            continue;
        }
        titles.push((whole.start(), whole.end(), href, title));
    }
    if titles.is_empty() {
        return Ok(Vec::new());
    }
    let base = Url::parse("https://duckduckgo.com/").expect("valid base URL");
    let mut hits = Vec::with_capacity(titles.len());
    for (index, (_, end, href, title)) in titles.iter().enumerate() {
        let next = titles
            .get(index + 1)
            .map(|(start, ..)| *start)
            .unwrap_or(html.len());
        let Some(target) = duckduckgo_target(&base, href) else {
            continue;
        };
        let snippet = html
            .get(*end..next)
            .and_then(extract_snippet_text)
            .map(|text| plain_text(&text))
            .unwrap_or_default();
        hits.push(Hit {
            title: truncate_chars(title, 500),
            url: target.to_string(),
            snippet: truncate_chars(&snippet, 500),
            published_at: None,
        });
    }
    Ok(hits)
}

fn has_class(attrs: &str, class: &str) -> bool {
    class_attr(attrs).is_some_and(|value| value.split_whitespace().any(|token| token == class))
}

fn class_attr(attrs: &str) -> Option<String> {
    static CLASS: OnceLock<Regex> = OnceLock::new();
    let regex = CLASS.get_or_init(|| {
        Regex::new(r#"(?is)(?:^|\s)class\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s>"']+))"#)
            .expect("valid class attribute regex")
    });
    attr_capture(regex, attrs)
}

fn href_attr(attrs: &str) -> Option<String> {
    static HREF: OnceLock<Regex> = OnceLock::new();
    let regex = HREF.get_or_init(|| {
        Regex::new(r#"(?is)(?:^|\s)href\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s>"']+))"#)
            .expect("valid href attribute regex")
    });
    attr_capture(regex, attrs)
}

fn attr_capture(regex: &Regex, attrs: &str) -> Option<String> {
    let caps = regex.captures(attrs)?;
    let value = caps.get(1).or(caps.get(2)).or(caps.get(3))?.as_str();
    Some(html_escape::decode_html_entities(value).into_owned())
}

fn extract_snippet_text(html: &str) -> Option<String> {
    static OPEN: OnceLock<Regex> = OnceLock::new();
    static CLOSE: OnceLock<Regex> = OnceLock::new();
    let open = OPEN.get_or_init(|| {
        Regex::new(
            r#"(?is)<([a-z][a-z0-9]*)\b[^>]*\bclass\s*=\s*(?:"[^"]*\bresult__snippet\b[^"]*"|'[^']*\bresult__snippet\b[^']*'|[^\s>]*\bresult__snippet\b[^\s>]*)[^>]*>"#,
        )
        .expect("valid snippet open regex")
    });
    let close = CLOSE
        .get_or_init(|| Regex::new(r"(?is)</([a-z][a-z0-9]*)\s*>").expect("valid close tag regex"));
    let caps = open.captures(html)?;
    let tag = caps.get(1)?.as_str();
    let start = caps.get(0)?.end();
    let rest = &html[start..];
    let end = close
        .captures_iter(rest)
        .find(|caps| {
            caps.get(1)
                .is_some_and(|name| name.as_str().eq_ignore_ascii_case(tag))
        })?
        .get(0)?
        .start();
    Some(rest[..end].to_owned())
}

fn duckduckgo_target(base: &Url, href: &str) -> Option<Url> {
    let joined = base.join(href.trim()).ok()?;
    let target = if joined
        .host_str()
        .is_some_and(|host| host == "duckduckgo.com" || host.ends_with(".duckduckgo.com"))
        && (joined.path() == "/l" || joined.path().ends_with("/l/"))
    {
        let encoded = joined
            .query_pairs()
            .find(|(key, _)| key == "uddg")
            .map(|(_, value)| value.into_owned())?;
        parse_url(&encoded).ok()?
    } else {
        joined
    };
    parse_url(target.as_str()).ok()
}

fn optional_text(item: &serde_json::Map<String, Value>, name: &str) -> Result<String, WebError> {
    match item.get(name) {
        None | Some(Value::Null) => Ok(String::new()),
        Some(Value::String(text)) => Ok(text.clone()),
        Some(_) => Err(WebError::new(
            "search_failed",
            "The search service returned invalid data.",
        )),
    }
}

fn joined_text(value: Option<&Value>) -> Result<String, WebError> {
    match value {
        None | Some(Value::Null) => Ok(String::new()),
        Some(Value::String(text)) => Ok(text.clone()),
        Some(Value::Array(items)) => {
            let mut parts = Vec::with_capacity(items.len());
            for item in items {
                parts.push(
                    item.as_str()
                        .ok_or_else(|| {
                            WebError::new(
                                "search_failed",
                                "The search service returned invalid data.",
                            )
                        })?
                        .to_owned(),
                );
            }
            Ok(parts.join(" "))
        }
        Some(_) => Err(WebError::new(
            "search_failed",
            "The search service returned invalid data.",
        )),
    }
}

fn hit_from_parts(
    title: &str,
    raw_url: &str,
    snippet: &str,
    published_at: &str,
    key: &str,
) -> Result<Hit, WebError> {
    let bad = || WebError::new("search_failed", "The search service returned invalid data.");
    let url = parse_url(raw_url).map_err(|_| bad())?;
    if redact(url.as_str(), Some(key)) != url.as_str() {
        return Err(bad());
    }
    let published_at = Some(plain_text(published_at))
        .filter(|published| !published.is_empty())
        .map(|published| truncate_chars(&redact(&published, Some(key)), 500));
    Ok(Hit {
        title: truncate_chars(&redact(&plain_text(title), Some(key)), 500),
        url: url.to_string(),
        snippet: truncate_chars(&redact(&plain_text(snippet), Some(key)), 500),
        published_at,
    })
}

fn parse_exa(value: &Value, key: &str) -> Result<Vec<Hit>, WebError> {
    let bad = || WebError::new("search_failed", "The search service returned invalid data.");
    let results = value
        .get("results")
        .and_then(Value::as_array)
        .ok_or_else(bad)?;
    let mut hits = Vec::with_capacity(results.len());
    for item in results {
        let item = item.as_object().ok_or_else(bad)?;
        let raw_url = item.get("url").and_then(Value::as_str).ok_or_else(bad)?;
        let title = optional_text(item, "title")?;
        let mut snippet = joined_text(item.get("highlights"))?;
        if snippet.trim().is_empty() {
            for name in ["summary", "snippet", "text"] {
                snippet = optional_text(item, name)?;
                if !snippet.trim().is_empty() {
                    break;
                }
            }
        }
        let published_at = optional_text(item, "publishedDate")?;
        hits.push(hit_from_parts(
            &title,
            raw_url,
            &snippet,
            &published_at,
            key,
        )?);
    }
    Ok(hits)
}

fn parse_serper(value: &Value, key: &str) -> Result<Vec<Hit>, WebError> {
    let bad = || WebError::new("search_failed", "The search service returned invalid data.");
    let results = value
        .get("organic")
        .and_then(Value::as_array)
        .ok_or_else(bad)?;
    let mut hits = Vec::with_capacity(results.len());
    for item in results {
        let item = item.as_object().ok_or_else(bad)?;
        let raw_url = item
            .get("link")
            .or_else(|| item.get("url"))
            .and_then(Value::as_str)
            .ok_or_else(bad)?;
        let title = optional_text(item, "title")?;
        let snippet = optional_text(item, "snippet")?;
        let published_at = optional_text(item, "date")?;
        hits.push(hit_from_parts(
            &title,
            raw_url,
            &snippet,
            &published_at,
            key,
        )?);
    }
    Ok(hits)
}

fn parse_bocha(value: &Value, key: &str) -> Result<Vec<Hit>, WebError> {
    let bad = || WebError::new("search_failed", "The search service returned invalid data.");
    let results = value
        .get("data")
        .and_then(|data| data.get("webPages"))
        .and_then(|pages| pages.get("value"))
        .and_then(Value::as_array)
        .ok_or_else(bad)?;
    let mut hits = Vec::with_capacity(results.len());
    for item in results {
        let item = item.as_object().ok_or_else(bad)?;
        let raw_url = item.get("url").and_then(Value::as_str).ok_or_else(bad)?;
        let mut title = optional_text(item, "name")?;
        if title.trim().is_empty() {
            title = optional_text(item, "title")?;
        }
        let mut snippet = optional_text(item, "snippet")?;
        if snippet.trim().is_empty() {
            snippet = optional_text(item, "summary")?;
        }
        let published_at = optional_text(item, "datePublished")?;
        hits.push(hit_from_parts(
            &title,
            raw_url,
            &snippet,
            &published_at,
            key,
        )?);
    }
    Ok(hits)
}

fn parse_brave(value: &Value, key: &str) -> Result<Vec<Hit>, WebError> {
    let bad = || WebError::new("search_failed", "The search service returned invalid data.");
    let obj = value.as_object().ok_or_else(bad)?;
    if obj.get("type").and_then(Value::as_str) != Some("search") {
        return Err(bad());
    }
    let web = match obj.get("web") {
        None | Some(Value::Null) => return Ok(Vec::new()),
        Some(web) => web,
    };
    let results = web
        .as_object()
        .and_then(|w| w.get("results"))
        .and_then(Value::as_array)
        .ok_or_else(bad)?;
    let mut hits = Vec::with_capacity(results.len());
    for item in results {
        let item_obj = item.as_object().ok_or_else(bad)?;
        let title = item_obj
            .get("title")
            .and_then(Value::as_str)
            .ok_or_else(bad)?;
        let raw_url = item_obj
            .get("url")
            .and_then(Value::as_str)
            .ok_or_else(bad)?;
        let description = match item_obj.get("description") {
            None | Some(Value::Null) => "",
            Some(v) => v.as_str().ok_or_else(bad)?,
        };
        let url = parse_url(raw_url).map_err(|_| bad())?;
        if redact(url.as_str(), Some(key)) != url.as_str() {
            return Err(bad());
        }
        hits.push(Hit {
            title: truncate_chars(&redact(&plain_text(title), Some(key)), 500),
            url: url.to_string(),
            snippet: truncate_chars(&redact(&plain_text(description), Some(key)), 500),
            published_at: None,
        });
    }
    Ok(hits)
}

/// A `{results: [{url, title, ..}]}` reply, the form the DeepSeek and Tavily
/// search APIs share. `snippets` names the fields to take the text from, the
/// first non-empty one winning; `date` the publication date's.
fn parse_results(
    value: &Value,
    key: &str,
    snippets: &[&str],
    date: &str,
) -> Result<Vec<Hit>, WebError> {
    let bad = || WebError::new("search_failed", "The search service returned invalid data.");
    let results = value
        .get("results")
        .and_then(Value::as_array)
        .ok_or_else(bad)?;
    let mut hits = Vec::with_capacity(results.len());
    for item in results {
        let item = item.as_object().ok_or_else(bad)?;
        let text = |name: &str| match item.get(name) {
            None | Some(Value::Null) => Ok(""),
            Some(value) => value.as_str().ok_or_else(bad),
        };
        let url = parse_url(item.get("url").and_then(Value::as_str).ok_or_else(bad)?)
            .map_err(|_| bad())?;
        if redact(url.as_str(), Some(key)) != url.as_str() {
            return Err(bad());
        }
        let mut snippet = "";
        for name in snippets {
            snippet = text(name)?;
            if !snippet.is_empty() {
                break;
            }
        }
        let published_at = Some(plain_text(text(date)?))
            .filter(|published| !published.is_empty())
            .map(|published| truncate_chars(&redact(&published, Some(key)), 500));
        hits.push(Hit {
            title: truncate_chars(&redact(&plain_text(text("title")?), Some(key)), 500),
            url: url.to_string(),
            snippet: truncate_chars(&redact(&plain_text(snippet), Some(key)), 500),
            published_at,
        });
    }
    Ok(hits)
}

fn truncate_chars(s: &str, max: usize) -> String {
    s.chars().take(max).collect()
}

fn check_fields(obj: &serde_json::Map<String, Value>, allowed: &[&str]) -> Result<(), WebError> {
    if obj.keys().any(|k| !allowed.contains(&k.as_str())) {
        return Err(WebError::new("invalid_input", "Unknown parameter."));
    }
    Ok(())
}

fn parse_integer(
    value: Option<&Value>,
    fallback: u64,
    min: u64,
    max: u64,
) -> Result<u64, WebError> {
    let Some(value) = value else {
        return Ok(fallback);
    };
    let n = value
        .as_u64()
        .or_else(|| {
            value.as_f64().and_then(|f| {
                if f.fract() == 0.0 && f >= 0.0 && f <= (MAX_SAFE_INTEGER as f64) {
                    Some(f as u64)
                } else {
                    None
                }
            })
        })
        .ok_or_else(|| WebError::new("invalid_input", "Invalid numeric parameter."))?;
    if n < min || n > max || n > MAX_SAFE_INTEGER {
        return Err(WebError::new("invalid_input", "Invalid numeric parameter."));
    }
    Ok(n)
}

fn parse_filters(value: Option<&Value>) -> Result<Option<Vec<String>>, WebError> {
    let Some(value) = value else {
        return Ok(None);
    };
    let arr = value.as_array().ok_or_else(|| {
        WebError::new(
            "invalid_input",
            "Domain filters need at most ten hostnames.",
        )
    })?;
    if arr.len() > 10 {
        return Err(WebError::new(
            "invalid_input",
            "Domain filters need at most ten hostnames.",
        ));
    }
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let host = item
            .as_str()
            .and_then(domain)
            .ok_or_else(|| WebError::new("invalid_input", "Domain filters must be hostnames."))?;
        out.push(host);
    }
    Ok(Some(out))
}

fn within_domains(host: &str, domains: &[String]) -> bool {
    domains
        .iter()
        .any(|d| host == d || host.ends_with(&format!(".{d}")))
}

fn host_group(url: &Url) -> String {
    let h = hostname(url);
    h.strip_prefix("www.").unwrap_or(&h).to_owned()
}

fn status_reason(status: u16) -> &'static str {
    http::StatusCode::from_u16(status)
        .ok()
        .and_then(|s| s.canonical_reason())
        .unwrap_or("")
}

fn markdown_heading_toc(text: &str) -> Option<String> {
    const MAX_HEADINGS: usize = 16;
    const MAX_TITLE_CHARS: usize = 80;
    let mut items = Vec::new();
    let mut char_offset = 0usize;
    let mut in_fence: Option<(char, usize)> = None;
    for line in text.split('\n') {
        let was_in_fence = in_fence.is_some();
        update_markdown_fence(line, &mut in_fence);
        if !was_in_fence && in_fence.is_none() {
            let trimmed = line.trim_start();
            if let Some(rest) = trimmed
                .strip_prefix("### ")
                .or_else(|| trimmed.strip_prefix("## "))
                .or_else(|| trimmed.strip_prefix("# "))
            {
                let title: String = rest.trim().chars().take(MAX_TITLE_CHARS).collect();
                if !title.is_empty() {
                    items.push(format!("- {title} (start_char={char_offset})"));
                    if items.len() >= MAX_HEADINGS {
                        break;
                    }
                }
            }
        }
        char_offset += line.chars().count() + 1;
    }
    if items.len() < 2 {
        return None;
    }
    Some(items.join("\n"))
}

fn ok_result(
    content: String,
    structured_content: Option<serde_json::Map<String, Value>>,
) -> ToolResult {
    ToolResult {
        content: ToolContent::Text(content),
        structured_content,
        is_error: None,
        blob_refs: None,
        context_messages: None,
        background_task: None,
        effects: None,
    }
}

fn error_result(
    name: &str,
    err: &WebError,
    secret: Option<&str>,
    diagnostics: &[Diagnostic],
) -> ToolResult {
    let structured_content = (!diagnostics.is_empty()).then(|| {
        let mut map = serde_json::Map::new();
        map.insert(
            "diagnostics".into(),
            serde_json::to_value(diagnostics).unwrap(),
        );
        map
    });
    ToolResult {
        content: ToolContent::Text(format!(
            "{name} failed: {}: {}",
            err.code,
            redact(&err.message, secret)
        )),
        structured_content,
        is_error: Some(true),
        blob_refs: None,
        context_messages: None,
        background_task: None,
        effects: None,
    }
}

fn fetch_schema() -> Value {
    json!({
        "type": "object",
        "required": ["url"],
        "additionalProperties": false,
        "properties": {
            "url": { "type": "string", "maxLength": 2048 },
            "start_char": { "type": "integer", "minimum": 0 },
            "max_chars": { "type": "integer", "minimum": 1000, "maximum": 50000 },
            "query": { "type": "string", "minLength": 1, "maxLength": 300, "description": "Optional keywords or question to extract only the most relevant sections locally without consuming full page tokens." }
        }
    })
}

fn search_schema() -> Value {
    json!({
        "type": "object",
        "required": ["query"],
        "additionalProperties": false,
        "properties": {
            "query": { "type": "string", "minLength": 1, "maxLength": 500 },
            "max_results": { "type": "integer", "minimum": 1, "maximum": 10 },
            "allowed_domains": { "type": "array", "maxItems": 10, "items": { "type": "string" } },
            "blocked_domains": { "type": "array", "maxItems": 10, "items": { "type": "string" } }
        }
    })
}
