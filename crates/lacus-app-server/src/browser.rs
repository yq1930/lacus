//! The `browser` tool: a headless Chromium-family browser the agent drives over
//! the DevTools protocol, so it can open a page such as a local dev server, read
//! it, act on it, see its console and take a screenshot. The `browser.*` methods
//! show the browser live in the web workspace and pass the user's input to it.
//! Design: `docs/design/plugins/Browser.md`.

use crate::methods::ManagementMethods;
use futures_util::{SinkExt, StreamExt};
use lacus_agent_capabilities::{
    host::{HostFuture, ToolExecutionContext},
    images::TOOL_IMAGE_BASE64_BYTES,
    methods::{Interruption, MethodDecl, RpcError, params, reply},
    tool_registry::{ToolContribution, ToolHandler, ToolRegistry},
};
use lacus_agent_runtime::{Names, PartRegistry, PartScope, SessionIdentity};
use lacus_agent_types::{
    ContentBlock, ImageSource, ImageSourceType, JsonObject, ToolCall, ToolContent, ToolDefinition,
    ToolResult, ToolSource,
};
use rutis::Ctx;
use rutis::host::{BoxFuture, CtxHost, DynPlugin, Effect, Key, TypeKey};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::{HashMap, VecDeque},
    path::PathBuf,
    process::Stdio,
    sync::{
        Arc, Mutex, Weak,
        atomic::{AtomicU64, AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, BufReader},
    process::{Child, ChildStderr, Command},
    sync::{Mutex as AsyncMutex, mpsc, oneshot, watch},
};
use tokio_tungstenite::tungstenite::Message;
use tokio_util::{sync::CancellationToken, task::TaskTracker};
use url::Url;

const START_TIMEOUT: Duration = Duration::from_secs(20);
const COMMAND_TIMEOUT: Duration = Duration::from_secs(30);
const LOAD_TIMEOUT: Duration = Duration::from_secs(15);
const IDLE_CLOSE: Duration = Duration::from_secs(10 * 60);
const TEXT_LIMIT: usize = 12_000;
const CONSOLE_LIMIT: usize = 200;
const REPORTED_ERRORS: usize = 10;
const VIEWPORT: (u32, u32) = (1280, 800);
const NAMESPACE: &str = "browser";
const VIEW: &str = "browser.view";
const INPUT: &str = "browser.input";
const VIEW_MAX_WAIT: Duration = Duration::from_secs(25);
/// The screencast stops once no viewer has asked for frames this long.
const VIEW_IDLE: Duration = Duration::from_secs(5);
/// The user's input keeps the browser open as a call does, noted at most this often.
const INPUT_KEEPALIVE: Duration = Duration::from_secs(30);
const INPUT_TEXT_LIMIT: usize = 10_000;
const STDERR_LINE_LIMIT: usize = 8 * 1024;
const STDERR_TOTAL_LIMIT: usize = 64 * 1024;
/// The keys besides text that the user can press in the page, with their
/// Windows virtual key codes. Tab stays with the window, so the keyboard can
/// leave the live view.
const KEYS: [(&str, u32); 12] = [
    ("Enter", 13),
    ("Backspace", 8),
    ("Escape", 27),
    ("Delete", 46),
    ("ArrowLeft", 37),
    ("ArrowUp", 38),
    ("ArrowRight", 39),
    ("ArrowDown", 40),
    ("Home", 36),
    ("End", 35),
    ("PageUp", 33),
    ("PageDown", 34),
];

const DESCRIPTION: &str = "Drive a headless browser to check a web page, such as the app the user is building on a local dev server. open loads a URL and returns the page's text, its controls and new console errors; read returns the current page again; click and type act on an element named by its visible text or a CSS selector; screenshot returns an image of the visible page; console returns the console messages and page errors so far. The browser starts with no cookies or sign-ins and keeps its page between calls. In the Lacus window the user watches it live in the preview pane and can act in it: when a page needs their own sign-in, ask them to sign in there, then read the page again.";

fn schema() -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["action"],
        "properties": {
            "action": {
                "type": "string",
                "enum": ["open", "read", "click", "type", "screenshot", "console"],
                "description": "What to do."
            },
            "url": { "type": "string", "description": "For open: an http or https URL." },
            "target": {
                "type": "string",
                "description": "For click and type: the element's visible text, label or placeholder."
            },
            "selector": {
                "type": "string",
                "description": "For click and type: a CSS selector, instead of target."
            },
            "text": {
                "type": "string",
                "description": "For type: the text to enter; it replaces the field's content. Without target or selector it goes to the focused element."
            },
            "submit": { "type": "boolean", "description": "For type: press Enter afterwards." }
        }
    })
}

pub struct BrowserPlugin {
    parts: Key<PartRegistry>,
    methods: Key<ManagementMethods>,
}

impl BrowserPlugin {
    pub fn new(names: &Names<'_>) -> rutis::Result<Self> {
        Ok(Self {
            parts: names.key()?,
            methods: names.key()?,
        })
    }
}

impl DynPlugin for BrowserPlugin {
    fn name(&self) -> &str {
        "browser"
    }

    fn injects(&self) -> Vec<TypeKey> {
        vec![self.parts.erase(), self.methods.erase()]
    }

    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        Box::pin(async move {
            let parts = ctx.require_at(&self.parts)?;
            let methods = ctx.require_at(&self.methods)?;
            let browsers = Arc::new(Browsers::default());
            let mounted = browsers.clone();
            PartRegistry::register(&parts, ctx, PartScope::Session, "Browser", move |mount| {
                Ok(Some(Box::new(BrowserSessionPlugin::new(
                    mount.names,
                    mounted.clone(),
                )?)))
            })?;
            methods.register(
                ctx,
                NAMESPACE,
                vec![
                    MethodDecl::new(VIEW, false, Interruption::Report),
                    MethodDecl::new(INPUT, true, Interruption::Report),
                ],
                Arc::new(move |method, value, stopping, _| {
                    let browsers = browsers.clone();
                    Box::pin(async move {
                        match method.as_str() {
                            VIEW => browsers.view(params(value)?, stopping).await,
                            INPUT => browsers.input(params(value)?).await,
                            _ => unreachable!("registered browser method"),
                        }
                    })
                }),
            )?;
            Ok(Effect::Done)
        })
    }
}

pub struct BrowserSessionPlugin {
    identity: Key<SessionIdentity>,
    tools: Key<ToolRegistry>,
    browsers: Arc<Browsers>,
}

impl BrowserSessionPlugin {
    fn new(names: &Names<'_>, browsers: Arc<Browsers>) -> rutis::Result<Self> {
        Ok(Self {
            identity: names.key()?,
            tools: names.key()?,
            browsers,
        })
    }
}

impl DynPlugin for BrowserSessionPlugin {
    fn name(&self) -> &str {
        "Browser"
    }

    fn injects(&self) -> Vec<TypeKey> {
        vec![self.identity.erase(), self.tools.erase()]
    }

    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        Box::pin(async move {
            let identity = ctx.require_at(&self.identity)?;
            let tools = ctx.require_at(&self.tools)?;
            let browser = Arc::new(Browser {
                page: AsyncMutex::new(None),
                calls: AtomicU64::new(0),
                closing: CancellationToken::new(),
                idle: TaskTracker::new(),
                idle_cancel: Mutex::new(None),
                screen: Arc::new(Screen::new()),
                kept: AtomicU64::new(0),
            });
            let session = identity.session_id.clone();
            self.browsers.enter(&session, &browser);
            let (cleanup, browsers) = (browser.clone(), self.browsers.clone());
            ctx.effect(move || async move {
                browsers.forget(&session, &cleanup);
                cleanup.closing.cancel();
                if let Some(cancel) = cleanup.idle_cancel.lock().unwrap().take() {
                    cancel.cancel();
                }
                if let Some(page) = cleanup.page.lock().await.take() {
                    page.close().await;
                }
                cleanup.idle.close();
                cleanup.idle.wait().await;
                Ok(())
            })?;
            tools.register(
                ctx,
                ToolContribution {
                    definition: ToolDefinition {
                        name: "browser".into(),
                        description: DESCRIPTION.into(),
                        input_schema: serde_json::from_value(schema()).expect("valid tool schema"),
                        source: ToolSource::Extension,
                        risk: Some("network".into()),
                        file_changes: None,
                        metadata: None,
                    },
                    handler: Arc::new(BrowserTool { browser }),
                },
            )?;
            Ok(Effect::Done)
        })
    }
}

struct BrowserTool {
    browser: Arc<Browser>,
}

impl ToolHandler for BrowserTool {
    fn execute(
        &self,
        call: ToolCall,
        _context: ToolExecutionContext,
        cancel: CancellationToken,
    ) -> HostFuture<'_, ToolResult> {
        let browser = self.browser.clone();
        Box::pin(async move { Ok(browser.run(call, cancel).await) })
    }
}

/// The Session's browser: started by the first `open`, closed with the Session
/// or after [`IDLE_CLOSE`] without a call or the user's input.
struct Browser {
    page: AsyncMutex<Option<Page>>,
    calls: AtomicU64,
    closing: CancellationToken,
    idle: TaskTracker,
    idle_cancel: Mutex<Option<CancellationToken>>,
    screen: Arc<Screen>,
    /// When the user's input last kept the browser open, by [`Screen::now`].
    kept: AtomicU64,
}

enum Request {
    Open(Url),
    Read,
    Click(Target),
    Type {
        target: Option<Target>,
        text: String,
        submit: bool,
    },
    Screenshot,
    Console,
}

enum Target {
    Label(String),
    Selector(String),
}

fn text_field<'a>(input: &'a JsonObject, key: &str) -> Option<&'a str> {
    input
        .get(key)
        .and_then(Value::as_str)
        .filter(|value| !value.trim().is_empty())
}

impl Request {
    fn parse(input: &JsonObject) -> Result<Self, String> {
        let target = match (text_field(input, "selector"), text_field(input, "target")) {
            (Some(selector), _) => Some(Target::Selector(selector.to_owned())),
            (None, Some(label)) => Some(Target::Label(label.to_owned())),
            (None, None) => None,
        };
        match text_field(input, "action") {
            Some("open") => {
                let raw = text_field(input, "url").ok_or("open requires a url.")?;
                let raw = if raw.contains("://") {
                    raw.to_owned()
                } else {
                    format!("http://{raw}")
                };
                let url =
                    Url::parse(&raw).map_err(|error| format!("{raw} is not a URL: {error}"))?;
                if !matches!(url.scheme(), "http" | "https") {
                    return Err("open takes an http or https URL.".into());
                }
                Ok(Self::Open(url))
            }
            Some("read") => Ok(Self::Read),
            Some("click") => target
                .map(Self::Click)
                .ok_or_else(|| "click requires target or selector.".into()),
            Some("type") => Ok(Self::Type {
                target,
                text: input
                    .get("text")
                    .and_then(Value::as_str)
                    .ok_or("type requires text.")?
                    .to_owned(),
                submit: input.get("submit").and_then(Value::as_bool) == Some(true),
            }),
            Some("screenshot") => Ok(Self::Screenshot),
            Some("console") => Ok(Self::Console),
            _ => Err("action must be open, read, click, type, screenshot or console.".into()),
        }
    }
}

impl Browser {
    async fn run(self: &Arc<Self>, call: ToolCall, cancel: CancellationToken) -> ToolResult {
        let request = match Request::parse(&call.input) {
            Ok(request) => request,
            Err(message) => return ToolResult::error(message),
        };
        let outcome = tokio::select! {
            biased;
            _ = cancel.cancelled() => Err("Call cancelled.".to_owned()),
            _ = self.closing.cancelled() => Err("Call cancelled.".to_owned()),
            page = self.page.lock() => {
                let mut page = page;
                tokio::select! {
                    _ = cancel.cancelled() => Err("Call cancelled.".to_owned()),
                    _ = self.closing.cancelled() => Err("Call cancelled.".to_owned()),
                    outcome = act(&mut page, request, &self.screen) => outcome,
                }
            }
        };
        let call = self.calls.fetch_add(1, Ordering::SeqCst) + 1;
        self.close_when_idle(call);
        outcome.unwrap_or_else(ToolResult::error)
    }

    fn close_when_idle(self: &Arc<Self>, call: u64) {
        let timer_cancel = CancellationToken::new();
        {
            let mut slot = self.idle_cancel.lock().unwrap();
            if let Some(previous) = slot.replace(timer_cancel.clone()) {
                previous.cancel();
            }
        }
        let browser = self.clone();
        self.idle.spawn(async move {
            tokio::select! {
                _ = tokio::time::sleep(IDLE_CLOSE) => {}
                _ = timer_cancel.cancelled() => return,
                _ = browser.closing.cancelled() => return,
            }
            if browser.calls.load(Ordering::SeqCst) != call {
                return;
            }
            if let Some(page) = browser.page.lock().await.take() {
                page.close().await;
            }
        });
    }

    /// The user acted in the page: it stays open as after a call.
    fn used_by_user(self: &Arc<Self>) {
        let now = self.screen.now().max(1);
        let kept = self.kept.load(Ordering::Relaxed);
        if kept != 0 && now.saturating_sub(kept) < INPUT_KEEPALIVE.as_millis() as u64 {
            return;
        }
        self.kept.store(now, Ordering::Relaxed);
        let call = self.calls.fetch_add(1, Ordering::SeqCst) + 1;
        self.close_when_idle(call);
    }

    /// A viewer asks for frames: starts the page's screencast if it has none,
    /// and stops it once no viewer has asked for [`VIEW_IDLE`].
    async fn watch(self: &Arc<Self>) {
        if self.closing.is_cancelled() {
            return;
        }
        let Some(link) = self.screen.link() else {
            return;
        };
        let mut casting = self.screen.casting.lock().await;
        if self.closing.is_cancelled() {
            return;
        }
        if casting
            .as_ref()
            .is_some_and(|cdp| Arc::ptr_eq(cdp, &link.cdp))
        {
            return;
        }
        let started = tokio::select! {
            () = self.closing.cancelled() => return,
            started = link.call(
                "Page.startScreencast",
                json!({ "format": "jpeg", "quality": 60, "maxWidth": VIEWPORT.0, "maxHeight": VIEWPORT.1 }),
            ) => started,
        };
        if started.is_err() || self.closing.is_cancelled() {
            return;
        }
        *casting = Some(link.cdp.clone());
        drop(casting);
        let browser = self.clone();
        self.idle.spawn(async move {
            loop {
                tokio::select! {
                    () = tokio::time::sleep(Duration::from_secs(1)) => {}
                    () = browser.closing.cancelled() => return,
                    () = link.cdp.closed.cancelled() => {}
                }
                let open = !link.cdp.closed.is_cancelled();
                if open && browser.screen.viewed_within(VIEW_IDLE) {
                    continue;
                }
                let mut casting = browser.screen.casting.lock().await;
                if !casting
                    .as_ref()
                    .is_some_and(|cdp| Arc::ptr_eq(cdp, &link.cdp))
                {
                    return;
                }
                if open && browser.screen.viewed_within(VIEW_IDLE) {
                    continue;
                }
                if open {
                    tokio::select! {
                        () = browser.closing.cancelled() => {}
                        _ = link.call("Page.stopScreencast", json!({})) => {}
                    }
                }
                *casting = None;
                return;
            }
        });
    }
}

async fn act(
    slot: &mut Option<Page>,
    request: Request,
    screen: &Arc<Screen>,
) -> Result<ToolResult, String> {
    if slot
        .as_ref()
        .is_some_and(|page| page.cdp.closed.is_cancelled())
        && let Some(page) = slot.take()
    {
        page.close().await;
    }
    if slot.is_none() {
        if !matches!(request, Request::Open(_)) {
            return Err("No page is open. Use action open with a URL first.".into());
        }
        *slot = Some(Page::launch(screen.clone()).await?);
    }
    let page = slot.as_mut().expect("a page was opened above");
    match request {
        Request::Open(url) => {
            page.navigate(&url).await?;
            page.snapshot("Opened").await
        }
        Request::Read => page.snapshot("Page").await,
        Request::Click(target) => {
            let clicked = page.find(&target, "click").await?;
            page.settle().await;
            page.snapshot(&format!("Clicked {clicked} on")).await
        }
        Request::Type {
            target,
            text,
            submit,
        } => {
            let field = match &target {
                Some(target) => page.find(target, "focus").await?,
                None => page.focused().await?,
            };
            page.call("Input.insertText", json!({ "text": text }))
                .await?;
            if submit {
                page.press_enter().await?;
                page.settle().await;
            }
            page.snapshot(&format!("Typed into {field} on")).await
        }
        Request::Screenshot => page.screenshot().await,
        Request::Console => Ok(ToolResult::text(page.console.lock().unwrap().report())),
    }
}

struct Page {
    child: Child,
    profile: Option<PathBuf>,
    cdp: Arc<Cdp>,
    session: String,
    console: Arc<Mutex<Console>>,
    screen: Arc<Screen>,
}

impl Drop for Page {
    fn drop(&mut self) {
        if let Some(profile) = self.profile.take() {
            cleanup_profile(profile);
        }
    }
}

struct LaunchGuard {
    profile: Option<PathBuf>,
    child: Option<Child>,
    cdp_closed: Option<CancellationToken>,
}

impl LaunchGuard {
    fn new(profile: PathBuf, child: Child) -> Self {
        Self {
            profile: Some(profile),
            child: Some(child),
            cdp_closed: None,
        }
    }

    fn disarm(&mut self) -> (PathBuf, Child) {
        self.cdp_closed = None;
        (
            self.profile
                .take()
                .expect("the launch guard owns a profile"),
            self.child.take().expect("the launch guard owns the child"),
        )
    }
}

impl Drop for LaunchGuard {
    fn drop(&mut self) {
        if let Some(closed) = self.cdp_closed.take() {
            closed.cancel();
        }
        let Some(mut child) = self.child.take() else {
            if let Some(profile) = self.profile.take() {
                cleanup_profile(profile);
            }
            return;
        };
        let _ = child.start_kill();
        let profile = self.profile.take();
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(async move {
                let _ = child.wait().await;
                if let Some(profile) = profile {
                    let _ =
                        tokio::task::spawn_blocking(move || std::fs::remove_dir_all(profile)).await;
                }
            });
        } else {
            drop(child);
            if let Some(profile) = profile {
                cleanup_profile(profile);
            }
        }
    }
}

fn cleanup_profile(profile: PathBuf) {
    let _ = std::thread::Builder::new()
        .name("lacus-browser-cleanup".into())
        .spawn(move || {
            let _ = std::fs::remove_dir_all(profile);
        });
}

impl Page {
    async fn launch(screen: Arc<Screen>) -> Result<Self, String> {
        let binary = browser_binary().ok_or(
            "No Chrome, Chromium, Edge or Brave was found. Install one, or set LACUS_BROWSER to its executable.",
        )?;
        let profile = std::env::temp_dir().join(format!("lacus-browser-{}", uuid::Uuid::new_v4()));
        let mut child = Command::new(&binary)
            .arg("--headless=new")
            .arg("--remote-debugging-port=0")
            .arg(format!("--user-data-dir={}", profile.display()))
            .arg(format!("--window-size={},{}", VIEWPORT.0, VIEWPORT.1))
            .args([
                "--no-first-run",
                "--no-default-browser-check",
                "--disable-extensions",
                "--disable-background-networking",
                "--disable-sync",
                "--mute-audio",
                "--hide-scrollbars",
                "about:blank",
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .map_err(|error| format!("{} could not start: {error}", binary.display()))?;
        let stderr = child.stderr.take().expect("stderr is piped");
        let mut guard = LaunchGuard::new(profile, child);
        let (found, endpoint) = oneshot::channel();
        tokio::spawn(read_devtools_endpoint(stderr, found));
        let deadline = tokio::time::Instant::now() + START_TIMEOUT;
        let launched = async {
            let endpoint = tokio::time::timeout_at(deadline, endpoint)
                .await
                .ok()
                .and_then(Result::ok)
                .ok_or("The browser did not open its DevTools endpoint in time.")?;
            let mut ws_config = tokio_tungstenite::tungstenite::protocol::WebSocketConfig::default();
            ws_config.max_message_size = Some(16 * 1024 * 1024);
            ws_config.max_frame_size = Some(16 * 1024 * 1024);
            let (socket, _) = tokio::time::timeout_at(
                deadline,
                tokio_tungstenite::connect_async_with_config(
                    endpoint.as_str(),
                    Some(ws_config),
                    false,
                ),
            )
            .await
            .map_err(|_| "The browser did not open its DevTools endpoint in time.".to_owned())?
            .map_err(|error| format!("The browser's DevTools endpoint refused: {error}"))?;
            let console = Arc::new(Mutex::new(Console::default()));
            let cdp = Arc::new(Cdp::start(socket, console.clone(), screen.clone()));
            guard.cdp_closed = Some(cdp.closed.clone());
            let setup = async {
                let target = cdp
                    .call(None, "Target.createTarget", json!({ "url": "about:blank" }))
                    .await?;
                let target = target["targetId"]
                    .as_str()
                    .ok_or("The browser opened no page.")?
                    .to_owned();
                let attached = cdp
                    .call(
                        None,
                        "Target.attachToTarget",
                        json!({ "targetId": &target, "flatten": true }),
                    )
                    .await?;
                let session = attached["sessionId"]
                    .as_str()
                    .ok_or("The browser did not attach to its page.")?
                    .to_owned();
                for method in ["Page.enable", "Runtime.enable", "Log.enable"] {
                    cdp.call(Some(&session), method, json!({})).await?;
                }
                cdp.call(
                    None,
                    "Target.setDiscoverTargets",
                    json!({ "discover": true }),
                )
                .await?;
                Ok::<_, String>((session, target))
            };
            let (session, target) = tokio::time::timeout_at(deadline, setup)
                .await
                .map_err(|_| "The browser did not finish opening its page in time.".to_owned())??;
            Ok::<_, String>((cdp, session, console, target))
        };
        let launched = launched.await;
        match launched {
            Ok((cdp, session, console, target)) => {
                screen.opened(Link {
                    cdp: cdp.clone(),
                    session: session.clone(),
                    target,
                });
                let (profile, child) = guard.disarm();
                Ok(Self {
                    child,
                    profile: Some(profile),
                    cdp,
                    session,
                    console,
                    screen,
                })
            }
            Err(error) => Err(error),
        }
    }

    async fn close(mut self) {
        self.screen.closed();
        self.cdp.closed.cancel();
        let _ = self.child.kill().await;
        if let Some(profile) = self.profile.take() {
            remove_profile(profile).await;
        }
    }

    async fn call(&self, method: &str, params: Value) -> Result<Value, String> {
        self.cdp.call(Some(&self.session), method, params).await
    }

    async fn evaluate(&self, expression: &str) -> Result<Value, String> {
        let result = self
            .call(
                "Runtime.evaluate",
                json!({ "expression": expression, "returnByValue": true, "awaitPromise": true }),
            )
            .await?;
        if let Some(details) = result.get("exceptionDetails") {
            let message = details["exception"]["description"]
                .as_str()
                .or(details["text"].as_str())
                .unwrap_or("The page threw an exception.");
            return Err(message.to_owned());
        }
        Ok(result["result"]["value"].clone())
    }

    async fn navigate(&self, url: &Url) -> Result<(), String> {
        let result = self
            .call("Page.navigate", json!({ "url": url.as_str() }))
            .await?;
        if let Some(error) = result["errorText"]
            .as_str()
            .filter(|error| !error.is_empty())
        {
            return Err(format!("{url} could not be opened: {error}"));
        }
        self.settle().await;
        Ok(())
    }

    /// Waits for the document to finish loading, then briefly for scripts to render.
    async fn settle(&self) {
        let deadline = tokio::time::Instant::now() + LOAD_TIMEOUT;
        loop {
            tokio::time::sleep(Duration::from_millis(150)).await;
            let state = self.evaluate("document.readyState").await;
            if state.ok().as_ref().and_then(Value::as_str) == Some("complete")
                || tokio::time::Instant::now() >= deadline
            {
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(400)).await;
    }

    async fn find(&self, target: &Target, action: &str) -> Result<String, String> {
        let (selector, label) = match target {
            Target::Selector(selector) => (Value::String(selector.clone()), Value::Null),
            Target::Label(label) => (Value::Null, Value::String(label.clone())),
        };
        let found = self
            .evaluate(&format!(
                "({FIND_SCRIPT})({selector}, {label}, {})",
                json!(action)
            ))
            .await?;
        found
            .as_str()
            .map(str::to_owned)
            .ok_or_else(|| match target {
                Target::Selector(selector) => {
                    format!("No element matches the selector {selector}.")
                }
                Target::Label(label) => format!("No visible element is named \"{label}\"."),
            })
    }

    async fn focused(&self) -> Result<String, String> {
        self.evaluate(FOCUSED_SCRIPT)
            .await?
            .as_str()
            .map(str::to_owned)
            .ok_or_else(|| "Nothing is focused; name the field with target or selector.".into())
    }

    async fn press_enter(&self) -> Result<(), String> {
        press(&self.cdp, &self.session, "Enter").await
    }

    async fn snapshot(&self, heading: &str) -> Result<ToolResult, String> {
        let page = self.evaluate(SNAPSHOT_SCRIPT).await?;
        let mut text = format!(
            "{heading} {}\nTitle: {}\n\n",
            page["url"].as_str().unwrap_or(""),
            page["title"].as_str().unwrap_or("")
        );
        let body = page["text"].as_str().unwrap_or("").trim();
        let shown: String = body.chars().take(TEXT_LIMIT).collect();
        text.push_str(if shown.is_empty() {
            "(The page shows no text.)"
        } else {
            &shown
        });
        if shown.len() < body.len() {
            text.push_str(&format!("\n[Page text cut at {TEXT_LIMIT} characters.]"));
        }
        if let Some(controls) = page["controls"]
            .as_array()
            .filter(|controls| !controls.is_empty())
        {
            text.push_str(&format!("\n\nControls ({}):", controls.len()));
            for control in controls.iter().filter_map(Value::as_str) {
                text.push_str(&format!("\n- {control}"));
            }
        }
        let (errors, count) = self.console.lock().unwrap().take_errors();
        if count > 0 {
            text.push_str(&format!("\n\nNew console errors ({count}):"));
            for error in &errors {
                text.push_str(&format!("\n- {error}"));
            }
            if count > errors.len() {
                text.push_str(&format!(
                    "\n- … use action console for the latest {CONSOLE_LIMIT} console messages."
                ));
            }
        }
        Ok(ToolResult::text(text))
    }

    async fn screenshot(&self) -> Result<ToolResult, String> {
        let url = self.evaluate("location.href").await?;
        let mut data = String::new();
        for quality in [75, 40] {
            let shot = self
                .call(
                    "Page.captureScreenshot",
                    json!({ "format": "jpeg", "quality": quality }),
                )
                .await?;
            data = shot["data"].as_str().unwrap_or("").to_owned();
            if (data.len() as u64) <= TOOL_IMAGE_BASE64_BYTES {
                break;
            }
        }
        if data.is_empty() || data.len() as u64 > TOOL_IMAGE_BASE64_BYTES {
            return Err("The screenshot is too large to return.".into());
        }
        Ok(ToolResult {
            content: ToolContent::Blocks(vec![
                ContentBlock::Text {
                    text: format!(
                        "Screenshot of {} at {}x{}.",
                        url.as_str().unwrap_or(""),
                        VIEWPORT.0,
                        VIEWPORT.1
                    ),
                },
                ContentBlock::Image {
                    source: ImageSource {
                        source_type: ImageSourceType::Base64,
                        media_type: "image/jpeg".into(),
                        data: Some(data),
                        url: None,
                    },
                },
            ]),
            ..ToolResult::text(String::new())
        })
    }
}

async fn remove_profile(profile: PathBuf) {
    let _ = tokio::task::spawn_blocking(move || std::fs::remove_dir_all(profile)).await;
}

async fn read_devtools_endpoint(stderr: ChildStderr, found: oneshot::Sender<String>) {
    let mut reader = BufReader::new(stderr);
    let mut found = Some(found);
    let mut line = Vec::new();
    let mut total = 0usize;
    let mut scratch = [0u8; 4096];
    while found.is_some() && total < STDERR_TOTAL_LIMIT {
        let bytes = match reader.fill_buf().await {
            Ok(bytes) if !bytes.is_empty() => bytes,
            _ => break,
        };
        let len = bytes.len();
        let mut consumed = 0;
        while consumed < len && found.is_some() && total < STDERR_TOTAL_LIMIT {
            let slice = &bytes[consumed..];
            let (part, advance, newline) = match slice.iter().position(|&byte| byte == b'\n') {
                Some(index) => (&slice[..index], index + 1, true),
                None => (slice, slice.len(), false),
            };
            let room = STDERR_LINE_LIMIT.saturating_sub(line.len());
            if room > 0 {
                line.extend_from_slice(&part[..part.len().min(room)]);
            }
            consumed += advance;
            total += advance;
            if newline {
                if let Ok(text) = std::str::from_utf8(&line)
                    && let Some(url) = text.strip_prefix("DevTools listening on ")
                    && let Some(found) = found.take()
                {
                    let _ = found.send(url.trim().to_owned());
                }
                line.clear();
            }
        }
        reader.consume(consumed);
        if consumed < len {
            break;
        }
    }
    loop {
        match reader.read(&mut scratch).await {
            Ok(0) | Err(_) => break,
            Ok(_) => {}
        }
    }
}

/// The browser `LACUS_BROWSER` names, else the first installed Chrome,
/// Chromium, Edge or Brave.
fn browser_binary() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("LACUS_BROWSER") {
        let path = PathBuf::from(path);
        return path.is_file().then_some(path);
    }
    let mut candidates = Vec::new();
    if cfg!(target_os = "macos") {
        let apps = [
            "Google Chrome.app/Contents/MacOS/Google Chrome",
            "Chromium.app/Contents/MacOS/Chromium",
            "Microsoft Edge.app/Contents/MacOS/Microsoft Edge",
            "Brave Browser.app/Contents/MacOS/Brave Browser",
        ];
        let mut roots = vec![PathBuf::from("/Applications")];
        if let Some(home) = std::env::var_os("HOME") {
            roots.push(PathBuf::from(home).join("Applications"));
        }
        for root in &roots {
            candidates.extend(apps.iter().map(|app| root.join(app)));
        }
    }
    if cfg!(windows) {
        for variable in ["ProgramFiles", "ProgramFiles(x86)", "LOCALAPPDATA"] {
            if let Some(root) = std::env::var_os(variable).map(PathBuf::from) {
                candidates.push(root.join(r"Google\Chrome\Application\chrome.exe"));
                candidates.push(root.join(r"Microsoft\Edge\Application\msedge.exe"));
                candidates.push(root.join(r"BraveSoftware\Brave-Browser\Application\brave.exe"));
            }
        }
    }
    if let Some(paths) = std::env::var_os("PATH") {
        for name in [
            "google-chrome",
            "google-chrome-stable",
            "chromium",
            "chromium-browser",
            "microsoft-edge",
            "brave-browser",
        ] {
            candidates.extend(std::env::split_paths(&paths).map(|dir| dir.join(name)));
        }
    }
    candidates.into_iter().find(|path| path.is_file())
}

type Pending = Arc<Mutex<HashMap<u64, oneshot::Sender<Result<Value, String>>>>>;

/// One DevTools connection: requests by id, events into the console and the
/// screen.
struct Cdp {
    outgoing: mpsc::UnboundedSender<Message>,
    pending: Pending,
    next: Arc<AtomicU64>,
    closed: CancellationToken,
}

impl Cdp {
    fn start<S>(socket: S, console: Arc<Mutex<Console>>, screen: Arc<Screen>) -> Self
    where
        S: futures_util::Sink<Message>
            + futures_util::Stream<Item = Result<Message, tokio_tungstenite::tungstenite::Error>>
            + Send
            + 'static,
    {
        let (mut sink, mut stream) = socket.split();
        let (outgoing, mut queue) = mpsc::unbounded_channel::<Message>();
        let pending = Pending::default();
        let closed = CancellationToken::new();
        let writer_closed = closed.clone();
        tokio::spawn(async move {
            loop {
                let message = tokio::select! {
                    message = queue.recv() => message,
                    _ = writer_closed.cancelled() => None,
                };
                let Some(message) = message else { break };
                if sink.send(message).await.is_err() {
                    break;
                }
            }
            writer_closed.cancel();
        });
        let (reader_pending, reader_closed) = (pending.clone(), closed.clone());
        let next = Arc::new(AtomicU64::new(1));
        let (acks, ack_ids) = (outgoing.clone(), next.clone());
        tokio::spawn(async move {
            loop {
                let message = tokio::select! {
                    message = stream.next() => message,
                    _ = reader_closed.cancelled() => None,
                };
                let Some(Ok(message)) = message else { break };
                let Message::Text(text) = message else {
                    continue;
                };
                let Ok(value) = serde_json::from_str::<Value>(text.as_str()) else {
                    continue;
                };
                if let Some(id) = value["id"].as_u64() {
                    if let Some(sender) = reader_pending.lock().unwrap().remove(&id) {
                        let _ = sender.send(match value.get("error") {
                            Some(error) => Err(error["message"]
                                .as_str()
                                .unwrap_or("The browser refused the request.")
                                .to_owned()),
                            None => Ok(value["result"].clone()),
                        });
                    }
                } else if let Some(method) = value["method"].as_str() {
                    match method {
                        "Page.screencastFrame" => {
                            // The browser sends the next frame once this one is acknowledged.
                            let ack = json!({
                                "id": ack_ids.fetch_add(1, Ordering::Relaxed),
                                "method": "Page.screencastFrameAck",
                                "params": { "sessionId": value["params"]["sessionId"] },
                                "sessionId": value["sessionId"],
                            });
                            let _ = acks.send(Message::Text(ack.to_string().into()));
                            screen.frame(&value["params"]);
                        }
                        "Target.targetInfoChanged" => {
                            screen.target_changed(&value["params"]["targetInfo"]);
                        }
                        _ => console.lock().unwrap().observe(method, &value["params"]),
                    }
                }
            }
            reader_closed.cancel();
            reader_pending.lock().unwrap().clear();
            screen.update(|_, _| {});
        });
        Self {
            outgoing,
            pending,
            next,
            closed,
        }
    }

    async fn call(
        &self,
        session: Option<&str>,
        method: &str,
        params: Value,
    ) -> Result<Value, String> {
        if self.closed.is_cancelled() {
            return Err("The browser connection closed.".into());
        }
        struct PendingGuard<'a> {
            pending: &'a Mutex<HashMap<u64, oneshot::Sender<Result<Value, String>>>>,
            id: u64,
        }
        impl Drop for PendingGuard<'_> {
            fn drop(&mut self) {
                self.pending.lock().unwrap().remove(&self.id);
            }
        }
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let (sender, receiver) = oneshot::channel();
        self.pending.lock().unwrap().insert(id, sender);
        let _guard = PendingGuard {
            pending: &self.pending,
            id,
        };
        if self.closed.is_cancelled() {
            return Err("The browser connection closed.".into());
        }
        let mut message = json!({ "id": id, "method": method, "params": params });
        if let Some(session) = session {
            message["sessionId"] = json!(session);
        }
        if self
            .outgoing
            .send(Message::Text(message.to_string().into()))
            .is_err()
        {
            return Err("The browser connection closed.".into());
        }
        tokio::select! {
            () = self.closed.cancelled() => Err("The browser connection closed.".into()),
            outcome = tokio::time::timeout(COMMAND_TIMEOUT, receiver) => match outcome {
                Ok(Ok(outcome)) => outcome,
                Ok(Err(_)) => Err("The browser connection closed.".into()),
                Err(_) => Err(format!("The browser did not answer {method} in time.")),
            },
        }
    }
}

/// Counts the screens' changes across the process, so a viewer's `after` stays
/// below every change of a browser that starts later.
static CHANGES: AtomicU64 = AtomicU64::new(0);

fn next_change() -> u64 {
    CHANGES.fetch_add(1, Ordering::Relaxed) + 1
}

/// The loaded Sessions' browsers, by Session id.
#[derive(Default)]
struct Browsers {
    loaded: Mutex<HashMap<String, Weak<Browser>>>,
    /// Sent as a Session's browser is entered, for the views waiting on it.
    entered: watch::Sender<()>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ViewRequest {
    session_id: String,
    /// The `seq` of the last answer; 0 at first.
    #[serde(default)]
    after: u64,
    #[serde(default)]
    wait_ms: u64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct InputRequest {
    session_id: String,
    event: UserEvent,
}

/// The user's input to the page. A point is a fraction of the frame's width
/// and height, from its top left corner.
#[derive(Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
enum UserEvent {
    Click {
        x: f64,
        y: f64,
        #[serde(default = "one_click")]
        count: u32,
    },
    Wheel {
        x: f64,
        y: f64,
        delta_x: f64,
        delta_y: f64,
    },
    Key {
        key: String,
    },
    Text {
        text: String,
    },
}

fn one_click() -> u32 {
    1
}

fn not_open() -> RpcError {
    RpcError::app(
        -32000,
        "browser_closed",
        "The Session's browser is not open",
    )
}

impl Browsers {
    fn enter(&self, session: &str, browser: &Arc<Browser>) {
        self.loaded
            .lock()
            .unwrap()
            .insert(session.to_owned(), Arc::downgrade(browser));
        self.entered.send_replace(());
    }

    fn get(&self, session: &str) -> Option<Arc<Browser>> {
        self.loaded
            .lock()
            .unwrap()
            .get(session)
            .and_then(Weak::upgrade)
    }

    fn forget(&self, session: &str, browser: &Arc<Browser>) {
        let mut loaded = self.loaded.lock().unwrap();
        if loaded
            .get(session)
            .is_some_and(|known| std::ptr::eq(known.as_ptr(), Arc::as_ptr(browser)))
        {
            loaded.remove(session);
        }
    }

    /// The Session's browser once it changed after `after`, or as it is when
    /// the wait ends: `{seq, open, url?, frame?: {data, width, height}}`.
    /// The frame is the newest JPEG, sent only when it is newer than `after`.
    async fn view(
        &self,
        request: ViewRequest,
        stopping: CancellationToken,
    ) -> Result<Value, RpcError> {
        let deadline =
            tokio::time::Instant::now() + Duration::from_millis(request.wait_ms).min(VIEW_MAX_WAIT);
        let mut entered = self.entered.subscribe();
        let browser = loop {
            if let Some(browser) = self.get(&request.session_id) {
                break browser;
            }
            // The Session isn't loaded: a first view hears so at once, a later
            // one once the Session loads or the wait ends.
            if request.after == 0 {
                return reply(json!({ "seq": next_change(), "open": false }));
            }
            tokio::select! {
                _ = entered.changed() => {}
                () = tokio::time::sleep_until(deadline) => {
                    return reply(json!({ "seq": request.after, "open": false }));
                }
                () = stopping.cancelled() => return Err(RpcError::interrupted()),
            }
        };
        let _viewing = Viewing::start(&browser.screen);
        let mut changes = browser.screen.changed.subscribe();
        loop {
            tokio::select! {
                () = browser.watch() => {}
                () = browser.closing.cancelled() => {
                    return reply(json!({ "seq": next_change(), "open": false }));
                }
                () = tokio::time::sleep_until(deadline) => {}
                () = stopping.cancelled() => return Err(RpcError::interrupted()),
            }
            let ended = tokio::time::Instant::now() >= deadline;
            if let Some(answer) = browser.screen.answer(request.after, ended) {
                return reply(answer);
            }
            tokio::select! {
                _ = changes.changed() => {}
                () = browser.closing.cancelled() => {
                    return reply(json!({ "seq": next_change(), "open": false }));
                }
                () = tokio::time::sleep_until(deadline) => {}
                () = stopping.cancelled() => return Err(RpcError::interrupted()),
            }
        }
    }

    async fn input(&self, request: InputRequest) -> Result<Value, RpcError> {
        request.event.check()?;
        let browser = self.get(&request.session_id).ok_or_else(not_open)?;
        let link = browser.screen.link().ok_or_else(not_open)?;
        let size = browser.screen.size();
        browser.used_by_user();
        dispatch(&link, size, request.event)
            .await
            .map_err(|error| RpcError::app(-32000, "browser_failed", error))?;
        reply(json!({}))
    }
}

impl UserEvent {
    fn check(&self) -> Result<(), RpcError> {
        let point = |x: f64, y: f64| {
            if (0.0..=1.0).contains(&x) && (0.0..=1.0).contains(&y) {
                Ok(())
            } else {
                Err(RpcError::invalid("x and y must be 0 to 1"))
            }
        };
        match self {
            Self::Click { x, y, count } => {
                point(*x, *y)?;
                if !(1..=3).contains(count) {
                    return Err(RpcError::invalid("count must be 1 to 3"));
                }
                Ok(())
            }
            Self::Wheel {
                x,
                y,
                delta_x,
                delta_y,
            } => {
                point(*x, *y)?;
                if !delta_x.is_finite() || !delta_y.is_finite() {
                    return Err(RpcError::invalid("deltaX and deltaY must be numbers"));
                }
                Ok(())
            }
            Self::Key { key } if KEYS.iter().any(|(name, _)| name == key) => Ok(()),
            Self::Key { .. } => Err(RpcError::invalid("key is not one the page takes")),
            Self::Text { text } if !text.is_empty() && text.chars().count() <= INPUT_TEXT_LIMIT => {
                Ok(())
            }
            Self::Text { .. } => Err(RpcError::invalid("text must be 1 to 10000 characters")),
        }
    }
}

async fn dispatch(
    link: &Link,
    (width, height): (f64, f64),
    event: UserEvent,
) -> Result<(), String> {
    match event {
        UserEvent::Click { x, y, count } => {
            let (x, y) = (x * width, y * height);
            link.call(
                "Input.dispatchMouseEvent",
                json!({ "type": "mouseMoved", "x": x, "y": y }),
            )
            .await?;
            for (kind, buttons) in [("mousePressed", 1), ("mouseReleased", 0)] {
                link.call(
                    "Input.dispatchMouseEvent",
                    json!({ "type": kind, "x": x, "y": y, "button": "left", "buttons": buttons, "clickCount": count }),
                )
                .await?;
            }
        }
        UserEvent::Wheel {
            x,
            y,
            delta_x,
            delta_y,
        } => {
            link.call(
                "Input.dispatchMouseEvent",
                json!({ "type": "mouseWheel", "x": x * width, "y": y * height, "deltaX": delta_x, "deltaY": delta_y }),
            )
            .await?;
        }
        UserEvent::Key { key } => press(&link.cdp, &link.session, &key).await?,
        UserEvent::Text { text } => {
            link.call("Input.insertText", json!({ "text": text }))
                .await?;
        }
    }
    Ok(())
}

/// Presses one of [`KEYS`] in the page.
async fn press(cdp: &Cdp, session: &str, key: &str) -> Result<(), String> {
    let code = KEYS
        .iter()
        .find(|(name, _)| *name == key)
        .map(|(_, code)| *code)
        .ok_or_else(|| format!("{key} is not a key the page takes."))?;
    let text = if key == "Enter" { "\r" } else { "" };
    let down = if text.is_empty() {
        "rawKeyDown"
    } else {
        "keyDown"
    };
    for (kind, text) in [(down, text), ("keyUp", "")] {
        cdp.call(
            Some(session),
            "Input.dispatchKeyEvent",
            json!({
                "type": kind,
                "key": key,
                "code": key,
                "windowsVirtualKeyCode": code,
                "nativeVirtualKeyCode": code,
                "text": text,
            }),
        )
        .await?;
    }
    Ok(())
}

/// The open page's connection, for the screencast and the user's input.
#[derive(Clone)]
struct Link {
    cdp: Arc<Cdp>,
    session: String,
    target: String,
}

impl Link {
    async fn call(&self, method: &str, params: Value) -> Result<Value, String> {
        self.cdp.call(Some(&self.session), method, params).await
    }
}

struct Frame {
    data: String,
    /// The page's viewport in CSS pixels, which a point of the frame scales to.
    width: f64,
    height: f64,
}

/// What the Session's browser shows, for `browser.view`.
struct Screen {
    state: Mutex<ScreenState>,
    changed: watch::Sender<()>,
    /// The page whose screencast runs.
    casting: AsyncMutex<Option<Arc<Cdp>>>,
    /// When a view last ended, by [`Screen::now`].
    viewed: AtomicU64,
    /// The views in progress.
    viewers: AtomicUsize,
    epoch: Instant,
}

struct ScreenState {
    /// The last change: a frame, the page opening or closing, or its address.
    seq: u64,
    link: Option<Link>,
    frame: Option<Frame>,
    frame_seq: u64,
    url: String,
}

/// A `browser.view` in progress, which keeps the screencast running.
struct Viewing<'a>(&'a Screen);

impl<'a> Viewing<'a> {
    fn start(screen: &'a Screen) -> Self {
        screen.viewers.fetch_add(1, Ordering::SeqCst);
        Self(screen)
    }
}

impl Drop for Viewing<'_> {
    fn drop(&mut self) {
        self.0.viewed.store(self.0.now(), Ordering::SeqCst);
        self.0.viewers.fetch_sub(1, Ordering::SeqCst);
    }
}

impl Screen {
    fn new() -> Self {
        Self {
            state: Mutex::new(ScreenState {
                seq: next_change(),
                link: None,
                frame: None,
                frame_seq: 0,
                url: String::new(),
            }),
            changed: watch::channel(()).0,
            casting: AsyncMutex::new(None),
            viewed: AtomicU64::new(0),
            viewers: AtomicUsize::new(0),
            epoch: Instant::now(),
        }
    }

    fn now(&self) -> u64 {
        self.epoch.elapsed().as_millis() as u64
    }

    fn viewed_within(&self, idle: Duration) -> bool {
        self.viewers.load(Ordering::SeqCst) > 0
            || self
                .now()
                .saturating_sub(self.viewed.load(Ordering::SeqCst))
                < idle.as_millis() as u64
    }

    fn update(&self, change: impl FnOnce(&mut ScreenState, u64)) {
        let mut state = self.state.lock().unwrap();
        let seq = next_change();
        change(&mut state, seq);
        state.seq = seq;
        drop(state);
        self.changed.send_replace(());
    }

    fn opened(&self, link: Link) {
        self.update(|state, _| {
            state.link = Some(link);
            state.frame = None;
            state.url.clear();
        });
    }

    fn closed(&self) {
        self.update(|state, _| {
            state.link = None;
            state.frame = None;
            state.url.clear();
        });
    }

    /// The open page's connection; none once the browser closed or exited.
    fn link(&self) -> Option<Link> {
        let state = self.state.lock().unwrap();
        state
            .link
            .clone()
            .filter(|link| !link.cdp.closed.is_cancelled())
    }

    /// The viewport the last frame showed.
    fn size(&self) -> (f64, f64) {
        let state = self.state.lock().unwrap();
        state
            .frame
            .as_ref()
            .map_or((f64::from(VIEWPORT.0), f64::from(VIEWPORT.1)), |frame| {
                (frame.width, frame.height)
            })
    }

    fn frame(&self, params: &Value) {
        let Some(data) = params["data"].as_str() else {
            return;
        };
        let metadata = &params["metadata"];
        let frame = Frame {
            data: data.to_owned(),
            width: metadata["deviceWidth"]
                .as_f64()
                .unwrap_or(f64::from(VIEWPORT.0)),
            height: metadata["deviceHeight"]
                .as_f64()
                .unwrap_or(f64::from(VIEWPORT.1)),
        };
        self.update(|state, seq| {
            state.frame = Some(frame);
            state.frame_seq = seq;
        });
    }

    fn target_changed(&self, info: &Value) {
        let url = info["url"].as_str().unwrap_or("");
        let ours = {
            let state = self.state.lock().unwrap();
            state
                .link
                .as_ref()
                .is_some_and(|link| info["targetId"].as_str() == Some(link.target.as_str()))
                && state.url != url
        };
        if ours {
            self.update(|state, _| state.url = url.to_owned());
        }
    }

    /// The answer to a view that saw change `after`: none while nothing
    /// changed and the wait goes on.
    fn answer(&self, after: u64, ended: bool) -> Option<Value> {
        let state = self.state.lock().unwrap();
        if state.seq <= after && !ended {
            return None;
        }
        let open = state
            .link
            .as_ref()
            .is_some_and(|link| !link.cdp.closed.is_cancelled());
        let mut answer = json!({ "seq": state.seq.max(after), "open": open });
        if open {
            answer["url"] = json!(state.url);
            if state.frame_seq > after
                && let Some(frame) = &state.frame
            {
                answer["frame"] =
                    json!({ "data": frame.data, "width": frame.width, "height": frame.height });
            }
        }
        Some(answer)
    }
}

/// The page's console messages and errors, newest last, and the errors not yet
/// reported with a page: the first [`REPORTED_ERRORS`] of them and how many
/// there are, so a page that keeps failing between snapshots holds no more.
#[derive(Default)]
struct Console {
    entries: VecDeque<String>,
    errors: Vec<String>,
    unreported: usize,
}

impl Console {
    fn observe(&mut self, method: &str, params: &Value) {
        let (level, text) = match method {
            "Runtime.consoleAPICalled" => (
                params["type"].as_str().unwrap_or("log").to_owned(),
                params["args"]
                    .as_array()
                    .map(|args| args.iter().map(remote_text).collect::<Vec<_>>().join(" "))
                    .unwrap_or_default(),
            ),
            "Runtime.exceptionThrown" => {
                let details = &params["exceptionDetails"];
                (
                    "error".to_owned(),
                    details["exception"]["description"]
                        .as_str()
                        .or(details["text"].as_str())
                        .unwrap_or("Uncaught exception")
                        .to_owned(),
                )
            }
            "Log.entryAdded" => {
                let entry = &params["entry"];
                let source = entry["url"]
                    .as_str()
                    .filter(|url| !url.is_empty())
                    .map(|url| format!(" ({url})"))
                    .unwrap_or_default();
                (
                    entry["level"].as_str().unwrap_or("info").to_owned(),
                    format!("{}{source}", entry["text"].as_str().unwrap_or("")),
                )
            }
            _ => return,
        };
        let mut line = format!(
            "{level}: {}",
            text.lines().take(6).collect::<Vec<_>>().join("\n  ")
        );
        const MAX_CONSOLE_ENTRY_BYTES: usize = 2_048;
        if line.len() > MAX_CONSOLE_ENTRY_BYTES {
            let mut end = MAX_CONSOLE_ENTRY_BYTES;
            while end > 0 && !line.is_char_boundary(end) {
                end -= 1;
            }
            line.truncate(end);
            line.push('…');
        }
        if level == "error" {
            self.unreported += 1;
            if self.errors.len() < REPORTED_ERRORS {
                self.errors.push(line.clone());
            }
        }
        self.entries.push_back(line);
        if self.entries.len() > CONSOLE_LIMIT {
            self.entries.pop_front();
        }
    }

    /// The new errors' first lines and how many there were.
    fn take_errors(&mut self) -> (Vec<String>, usize) {
        (
            std::mem::take(&mut self.errors),
            std::mem::take(&mut self.unreported),
        )
    }

    fn report(&mut self) -> String {
        const MAX_CONSOLE_REPORT_BYTES: usize = 32_768;
        self.errors.clear();
        self.unreported = 0;
        if self.entries.is_empty() {
            return "The console is empty.".into();
        }
        let mut kept: Vec<&str> = Vec::new();
        let mut budget = MAX_CONSOLE_REPORT_BYTES;
        for entry in self.entries.iter().rev() {
            let needed = entry.len() + 3;
            if !kept.is_empty() && needed > budget {
                break;
            }
            budget = budget.saturating_sub(needed);
            kept.push(entry.as_str());
        }
        kept.reverse();
        let omitted = self.entries.len().saturating_sub(kept.len());
        let mut text = if omitted > 0 {
            format!(
                "Console ({} messages, showing latest {}, oldest first; {} older omitted):",
                self.entries.len(),
                kept.len(),
                omitted
            )
        } else {
            format!("Console ({} messages, oldest first):", self.entries.len())
        };
        for entry in kept {
            text.push_str("\n- ");
            text.push_str(entry);
        }
        text
    }
}

fn remote_text(value: &Value) -> String {
    match &value["value"] {
        Value::String(text) => text.clone(),
        Value::Null => value["description"]
            .as_str()
            .or(value["unserializableValue"].as_str())
            .unwrap_or("")
            .to_owned(),
        other => other.to_string(),
    }
}

const SNAPSHOT_SCRIPT: &str = r#"(() => {
  const clean = (value) => (typeof value === "string" ? value : "").replace(/\s+/g, " ").trim();
  const safeValue = (node) => (node.tagName === "INPUT" && node.type === "password" ? "" : node.value);
  const controls = [];
  for (const el of document.querySelectorAll('a[href], button, input, textarea, select, summary, [role="button"], [role="link"], [role="tab"], [role="menuitem"], [role="checkbox"], [role="switch"], [contenteditable="true"]')) {
    const box = el.getBoundingClientRect();
    if (box.width === 0 && box.height === 0) continue;
    const kind = el.tagName.toLowerCase() + (el.tagName === "INPUT" ? `[${el.type}]` : "");
    const label = clean(el.getAttribute("aria-label") || el.innerText || safeValue(el) || el.placeholder || el.title || el.name).slice(0, 80);
    controls.push(label ? `${kind} "${label}"` : kind);
    if (controls.length >= 60) break;
  }
  return { url: location.href, title: document.title, text: document.body ? document.body.innerText : "", controls };
})()"#;

const FIND_SCRIPT: &str = r#"(selector, label, action) => {
  const clean = (value) => (typeof value === "string" ? value : "").replace(/\s+/g, " ").trim();
  const safeValue = (node) => (node.tagName === "INPUT" && node.type === "password" ? "" : node.value);
  const names = (node) => [node.getAttribute("aria-label"), node.innerText, safeValue(node), node.placeholder, node.title, node.name].map((name) => clean(name).toLowerCase());
  const visible = (node) => { const box = node.getBoundingClientRect(); return box.width > 0 || box.height > 0; };
  let el = null;
  if (selector) {
    el = document.querySelector(selector);
  } else {
    const want = clean(label).toLowerCase();
    const candidates = [...document.querySelectorAll('a, button, input, textarea, select, label, summary, option, [role], [contenteditable="true"], [tabindex]')].filter(visible);
    el = candidates.find((node) => names(node).includes(want))
      || candidates.filter((node) => names(node).some((name) => name.includes(want))).sort((a, b) => clean(a.innerText).length - clean(b.innerText).length)[0]
      || null;
    if (el && el.tagName === "LABEL" && el.control) el = el.control;
  }
  if (!el) return null;
  el.scrollIntoView({ block: "center", inline: "center" });
  const name = clean(el.getAttribute("aria-label") || el.innerText || safeValue(el) || el.placeholder || el.title || el.name).slice(0, 80);
  const description = el.tagName.toLowerCase() + (name ? ` "${name}"` : "");
  if (action === "click") {
    el.click();
  } else {
    el.focus();
    if (typeof el.select === "function") el.select();
    else if (el.isContentEditable) {
      const range = document.createRange();
      range.selectNodeContents(el);
      const selection = getSelection();
      selection.removeAllRanges();
      selection.addRange(range);
    }
  }
  return description;
}"#;

const FOCUSED_SCRIPT: &str = r#"(() => {
  const el = document.activeElement;
  if (!el || el === document.body) return null;
  const name = (el.getAttribute("aria-label") || el.placeholder || el.name || "").replace(/\s+/g, " ").trim().slice(0, 80);
  return el.tagName.toLowerCase() + (name ? ` "${name}"` : "");
})()"#;
