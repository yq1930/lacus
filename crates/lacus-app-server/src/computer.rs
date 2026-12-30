//! The `computer` tool: operates desktop apps on the user's Mac through the
//! Accessibility API and synthesized input. It is off until the user turns it
//! on in Settings, and the first action on each app asks the user to allow
//! that app. Design: `docs/design/plugins/Computer.md`.

#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
use macos as platform;
#[cfg(not(target_os = "macos"))]
mod unsupported;
#[cfg(not(target_os = "macos"))]
use unsupported as platform;

use crate::{
    methods::ManagementMethods,
    protocol::Empty,
    settings::{
        SettingsChanged, SettingsError, SettingsScope, SettingsService, SourceDeclaration, Writer,
        settings_changes,
    },
};
use base64::Engine as _;
use lacus_agent_capabilities::{
    host::{HostError, HostFuture, ToolExecutionContext},
    methods::{Interruption, MethodDecl, RpcError, params, reply},
    permission::{AdviseTool, Permission, ToolAdviceReply, ToolAdviceRequest},
    tool_registry::{
        ToolContribution, ToolHandler, ToolProvider, ToolProviderChanged, ToolRegistry,
        ToolSourceSet, tool_provider_changes,
    },
};
use lacus_agent_runtime::{
    CollaborationRole, Names, PartRegistry, PartScope, SESSION_GROUP, SessionConfig,
};
use lacus_agent_types::{
    ApprovalCallData, BranchSource, ContentBlock, ImageSource, ImageSourceType, JsonObject,
    ToolCall, ToolContent, ToolDefinition, ToolResult, ToolSource,
};
use rutis::Ctx;
use rutis::host::{BoxFuture, CtxHost, DynPlugin, Effect, InstanceId, Key, TypeKey};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, VecDeque},
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::Mutex as AsyncMutex;
use tokio_util::sync::CancellationToken;

const SOURCE: &str = "computer";
const TOOL: &str = "computer";
const ASKED_KEPT: usize = 64;
const TEXT_LIMIT: usize = 20_000;
const QUOTE_LIMIT: usize = 200;
const SETTLE: Duration = Duration::from_millis(300);
const NO_ACCESSIBILITY: &str = "Lacus does not have the macOS Accessibility permission. Ask the user to allow it in Settings → Computer use, then try again.";

const DESCRIPTION: &str = "Operate desktop apps on the user's Mac: read an app's window, press its controls, click, type, press keys and choose menu items. Use it when the user asks for something done in a desktop app; prefer other tools for files, commands and web pages.

Actions:
- list_apps: the running apps that have a window.
- open: launch the app or bring it to the front; returns its window.
- snapshot: the app's front window as a numbered list of its controls and texts, each with its center in window points, plus a screenshot of the window.
- press: press element `element` (a button, checkbox, tab or menu item) without moving the pointer. Prefer this to click.
- click: click at `x`,`y` in window points (origin at the window's top-left, as in the screenshot) or at the center of `element`; `count` 2 double-clicks. Moves the pointer.
- type: type `text` into `element`, or into the focused field without `element`. A newline presses Return.
- key: press `keys`, such as \"return\", \"escape\", \"cmd+a\" or \"shift+tab\".
- menu: choose the menu bar item at `path`, such as [\"View\", \"Scientific\"].
- scroll: scroll `amount` lines (default 5) in `direction` at `x`,`y` or at the center of `element`. Moves the pointer.

Every action except list_apps names `app`: its name as list_apps shows it, its file name in /Applications (such as Calculator) or its bundle id. Element numbers refer to the latest list of that app; each action returns the window's new list. The first action on an app asks the user to allow it.";

fn input_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "action": {
                "type": "string",
                "enum": ["list_apps", "open", "snapshot", "press", "click", "type", "key", "menu", "scroll"]
            },
            "app": { "type": "string", "description": "The app's name, file name or bundle id" },
            "element": { "type": "integer", "minimum": 1, "description": "An element number from the app's latest list" },
            "x": { "type": "number", "description": "Points from the window's left edge" },
            "y": { "type": "number", "description": "Points from the window's top edge" },
            "count": { "type": "integer", "minimum": 1, "maximum": 3 },
            "text": { "type": "string" },
            "keys": { "type": "string" },
            "path": { "type": "array", "items": { "type": "string" }, "minItems": 1 },
            "direction": { "type": "string", "enum": ["up", "down", "left", "right"] },
            "amount": { "type": "integer", "minimum": 1, "maximum": 100 }
        },
        "required": ["action"],
        "additionalProperties": false
    })
}

fn source_declaration() -> SourceDeclaration {
    SourceDeclaration {
        source: SOURCE.into(),
        user_file: "computer.json".into(),
        project_file: None,
        schema: json!({
            "type": "object",
            "additionalProperties": false,
            "properties": {
                "enabled": { "type": "boolean", "default": false },
                "apps": {
                    "type": "array",
                    "default": [],
                    "items": {
                        "type": "object",
                        "required": ["bundleId", "name"],
                        "additionalProperties": false,
                        "properties": {
                            "bundleId": { "type": "string", "minLength": 1 },
                            "name": { "type": "string" }
                        }
                    }
                }
            }
        }),
        // Only the user turns computer use on or allows an app: the model
        // cannot add one through the plugin tool's owner writes.
        user_only: vec!["/enabled".into(), "/apps".into()],
    }
}

/// The `computer` source as stored, with its defaults.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Document {
    enabled: bool,
    apps: Vec<AllowedApp>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AllowedApp {
    bundle_id: String,
}

impl Document {
    fn allows(&self, app: &AppInfo) -> bool {
        self.apps
            .iter()
            .any(|allowed| allowed.bundle_id == app.bundle_id)
    }
}

async fn read(settings: &SettingsService, cancel: &CancellationToken) -> Option<Document> {
    let snapshot = settings
        .read_declared(SOURCE, SettingsScope::User, cancel)
        .await
        .ok()?;
    serde_json::from_value(snapshot.document).ok()
}

/// A running or installed app, identified by its bundle id.
#[derive(Clone)]
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
struct AppInfo {
    pid: Option<i32>,
    name: String,
    bundle_id: String,
    front: bool,
}

/// One listed element of a window; `center` is in window points.
struct ElementInfo {
    role: &'static str,
    label: String,
    value: Option<String>,
    enabled: bool,
    center: (f64, f64),
}

/// An app's window as listed: its frame in screen points and its elements
/// in order.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
struct Window {
    app: AppInfo,
    title: String,
    origin: (f64, f64),
    size: (f64, f64),
    id: Option<u32>,
    elements: Vec<(platform::Element, ElementInfo)>,
    cut: bool,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "camelCase")]
enum SystemPermission {
    Accessibility,
    ScreenRecording,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Direction {
    Up,
    Down,
    Left,
    Right,
}

#[derive(Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Action {
    ListApps,
    Open,
    Snapshot,
    Press,
    Click,
    Type,
    Key,
    Menu,
    Scroll,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Input {
    action: Action,
    app: Option<String>,
    element: Option<usize>,
    x: Option<f64>,
    y: Option<f64>,
    count: Option<u8>,
    text: Option<String>,
    keys: Option<String>,
    path: Option<Vec<String>>,
    direction: Option<Direction>,
    amount: Option<u32>,
}

fn parse(input: &JsonObject) -> Result<Input, String> {
    serde_json::from_value(Value::Object(input.clone()))
        .map_err(|error| format!("Invalid arguments: {error}."))
}

/// The running app named `query`, else the installed one, compared without
/// case. An installed app that is running takes its running name and pid.
fn resolve(query: &str) -> Option<AppInfo> {
    let wanted = query.trim().to_lowercase();
    let running = platform::running_apps();
    if let Some(app) = running
        .iter()
        .find(|app| app.name.to_lowercase() == wanted || app.bundle_id.to_lowercase() == wanted)
    {
        return Some(app.clone());
    }
    let installed = platform::installed_app(query.trim())?;
    Some(
        running
            .into_iter()
            .find(|app| app.bundle_id == installed.bundle_id)
            .unwrap_or(installed),
    )
}

fn not_found(query: &str) -> String {
    format!(
        "No app named {query:?} is running or installed. Use action list_apps to see the running apps, or name an app by its bundle id."
    )
}

fn lacus_refused(app: &AppInfo) -> String {
    format!("Computer use cannot control {}: it runs Lacus.", app.name)
}

#[cfg(target_os = "macos")]
pub(crate) fn probe_screen_recording() -> bool {
    platform::probe_screen_recording_in_process()
}

async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
) -> Result<T, String> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|_| "The action stopped unexpectedly.".to_owned())
}

/// The calls the advice asked the user about, by request id and call id, so
/// the tool runs a new app only for a call the user allowed.
#[derive(Default)]
struct Asked(Mutex<VecDeque<(String, String, String)>>);

impl Asked {
    fn record(&self, request_id: &str, call_id: &str, bundle_id: &str) {
        let mut calls = self.0.lock().unwrap();
        if calls.iter().any(|(request, call, bundle)| {
            request == request_id && call == call_id && bundle == bundle_id
        }) {
            return;
        }
        calls.push_back((request_id.into(), call_id.into(), bundle_id.into()));
        while calls.len() > ASKED_KEPT {
            calls.pop_front();
        }
    }

    fn take(&self, request_id: &str, call_id: &str, bundle_id: &str) -> bool {
        let mut calls = self.0.lock().unwrap();
        let found = calls.iter().position(|(request, call, bundle)| {
            request == request_id && call == call_id && bundle == bundle_id
        });
        found.and_then(|index| calls.remove(index)).is_some()
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Status {
    supported: bool,
    accessibility: bool,
    screen_recording: bool,
    #[serde(skip_serializing_if = "is_false")]
    screen_recording_restart_required: bool,
}

fn is_false(value: &bool) -> bool {
    !*value
}

fn status() -> Status {
    let supported = platform::SUPPORTED;
    let accessibility = platform::accessibility();
    let screen_recording = platform::screen_recording();
    let screen_recording_cached = platform::screen_recording_cached();
    Status {
        supported,
        accessibility,
        screen_recording,
        screen_recording_restart_required: supported
            && screen_recording
            && !screen_recording_cached,
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    permission: SystemPermission,
}

/// The `computer` process row: the Settings source, the permission methods,
/// and the Session and branch parts.
pub struct ComputerPlugin {
    settings: Key<SettingsService>,
    methods: Key<ManagementMethods>,
    parts: Key<PartRegistry>,
}

impl ComputerPlugin {
    pub fn new(names: &Names<'_>) -> rutis::Result<Self> {
        Ok(Self {
            settings: names.key()?,
            methods: names.key()?,
            parts: names.key()?,
        })
    }
}

impl DynPlugin for ComputerPlugin {
    fn name(&self) -> &str {
        "computer"
    }

    fn injects(&self) -> Vec<TypeKey> {
        vec![
            self.settings.erase(),
            self.methods.erase(),
            self.parts.erase(),
        ]
    }

    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        Box::pin(async move {
            let settings = ctx.require_at(&self.settings)?;
            let methods = ctx.require_at(&self.methods)?;
            let parts = ctx.require_at(&self.parts)?;
            settings.register_declared(ctx, source_declaration())?;
            methods.register(
                ctx,
                "computer",
                vec![
                    MethodDecl::new("computer.status", false, Interruption::Report),
                    MethodDecl::new("computer.request", true, Interruption::Report),
                ],
                Arc::new(|method, value, _, _| {
                    Box::pin(async move {
                        match method.as_str() {
                            "computer.status" => {
                                let _: Empty = params(value)?;
                                reply(blocking(status).await.map_err(RpcError::invalid)?)
                            }
                            "computer.request" => {
                                let request: Request = params(value)?;
                                if !platform::SUPPORTED {
                                    return Err(RpcError::invalid("Computer use needs macOS."));
                                }
                                let updated = tokio::task::spawn_blocking(move || {
                                    platform::request(request.permission);
                                    status()
                                })
                                .await
                                .map_err(|_| RpcError::invalid("The permission request failed."))?;
                                reply(updated)
                            }
                            _ => unreachable!("registered computer management method"),
                        }
                    })
                }),
            )?;
            let asked = Arc::new(Asked::default());
            let session = asked.clone();
            PartRegistry::register(&parts, ctx, PartScope::Session, "Computer", move |mount| {
                Ok(Some(Box::new(ComputerSessionPlugin::new(
                    mount.names,
                    session.clone(),
                )?)))
            })?;
            PartRegistry::register(
                &parts,
                ctx,
                PartScope::Branch,
                "ComputerAdvice",
                move |mount| {
                    Ok(Some(Box::new(ComputerAdvicePlugin::new(
                        mount.names,
                        asked.clone(),
                    )?)))
                },
            )?;
            Ok(Effect::Done)
        })
    }
}

struct ComputerAdvicePlugin {
    permission: Key<Permission>,
    settings: Key<SettingsService>,
    config: Key<SessionConfig>,
    asked: Arc<Asked>,
}

impl ComputerAdvicePlugin {
    fn new(names: &Names<'_>, asked: Arc<Asked>) -> rutis::Result<Self> {
        Ok(Self {
            permission: names.key()?,
            settings: names.key()?,
            config: names.key()?,
            asked,
        })
    }
}

impl DynPlugin for ComputerAdvicePlugin {
    fn name(&self) -> &str {
        "ComputerAdvice"
    }

    fn injects(&self) -> Vec<TypeKey> {
        vec![
            self.permission.erase(),
            self.settings.erase(),
            self.config.erase(),
        ]
    }

    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        Box::pin(async move {
            let permission = ctx.require_at(&self.permission)?;
            let settings = ctx.require_at(&self.settings)?;
            let member =
                ctx.require_at(&self.config)?.collaboration_role == CollaborationRole::Member;
            permission.register_advice(
                ctx,
                TOOL,
                Arc::new(Advice {
                    settings,
                    member,
                    asked: self.asked.clone(),
                }),
            )?;
            Ok(Effect::Done)
        })
    }
}

/// Allows `list_apps` and the allowed apps, asks for a new app and denies
/// an app that does not resolve or runs Lacus. A member Session is denied a
/// new app instead of asking: its approvals go to the leader's model, which
/// may answer them without a card, and only the user allows an app.
struct Advice {
    settings: Arc<SettingsService>,
    member: bool,
    asked: Arc<Asked>,
}

impl AdviseTool for Advice {
    fn advise(
        &self,
        request: ToolAdviceRequest,
        cancel: CancellationToken,
    ) -> HostFuture<'_, ToolAdviceReply> {
        Box::pin(async move {
            if request.call.name != TOOL || !platform::SUPPORTED {
                return Ok(ToolAdviceReply::None);
            }
            let Some(document) = read(&self.settings, &cancel)
                .await
                .filter(|document| document.enabled)
            else {
                return Ok(ToolAdviceReply::None);
            };
            let Ok(input) = parse(&request.call.input) else {
                return Ok(ToolAdviceReply::None);
            };
            if input.action == Action::ListApps {
                return Ok(ToolAdviceReply::Allow);
            }
            let Some(query) = input.app else {
                return Ok(ToolAdviceReply::None);
            };
            let (app, lacus) = {
                let query = query.clone();
                blocking(move || (resolve(&query), platform::lacus_bundles()))
                    .await
                    .map_err(HostError::failed)?
            };
            let Some(app) = app else {
                return Ok(ToolAdviceReply::Deny {
                    reason: not_found(&query),
                });
            };
            if lacus.contains(&app.bundle_id) {
                return Ok(ToolAdviceReply::Deny {
                    reason: lacus_refused(&app),
                });
            }
            if document.allows(&app) {
                return Ok(ToolAdviceReply::Allow);
            }
            if self.member {
                return Ok(ToolAdviceReply::Deny {
                    reason: format!(
                        "Computer use is not allowed to control {0} yet, and only the user can allow a new app. Tell your leader: it can ask the user by using the computer tool on {0} itself.",
                        app.name
                    ),
                });
            }
            if let BranchSource::Tool {
                request_id,
                call_id,
                ..
            } = &request.source
            {
                self.asked.record(request_id, call_id, &app.bundle_id);
            }
            Ok(ToolAdviceReply::Ask {
                reason: format!(
                    "Allow computer use to control {} ({})? Allowing adds it to the allowed apps in Settings → Computer use.",
                    app.name, app.bundle_id
                ),
            })
        })
    }

    fn may_advise<'a>(
        &'a self,
        call: &'a ApprovalCallData,
        _risk: Option<&'a str>,
        _cancel: CancellationToken,
    ) -> HostFuture<'a, bool> {
        Box::pin(async move { Ok(call.name == TOOL && platform::SUPPORTED) })
    }
}

struct ComputerSessionPlugin {
    session: InstanceId,
    settings: Key<SettingsService>,
    tools: Key<ToolRegistry>,
    asked: Arc<Asked>,
}

impl ComputerSessionPlugin {
    fn new(names: &Names<'_>, asked: Arc<Asked>) -> rutis::Result<Self> {
        Ok(Self {
            session: names.instance(SESSION_GROUP)?,
            settings: names.key()?,
            tools: names.key()?,
            asked,
        })
    }
}

impl DynPlugin for ComputerSessionPlugin {
    fn name(&self) -> &str {
        "Computer"
    }

    fn injects(&self) -> Vec<TypeKey> {
        vec![self.settings.erase(), self.tools.erase()]
    }

    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        Box::pin(async move {
            let settings = ctx.require_at(&self.settings)?;
            let tools = ctx.require_at(&self.tools)?;
            let state = Arc::new(SessionState {
                settings: settings.clone(),
                asked: self.asked.clone(),
                windows: Mutex::default(),
                turn: AsyncMutex::new(()),
            });
            let offer = Arc::new(Offer {
                state,
                sets: Mutex::default(),
            });
            offer.update(&settings, &ctx.cancellation_token()).await;
            tools.register_source(ctx, SOURCE, offer.clone())?;
            let changed = {
                let (owner, session) = (ctx.clone(), self.session);
                ctx.listen::<SettingsChanged>()
                    .name(settings_changes(SOURCE))
                    .on(move |_, _| {
                        let (offer, settings, owner) =
                            (offer.clone(), settings.clone(), owner.clone());
                        async move {
                            if offer.update(&settings, &owner.cancellation_token()).await {
                                owner.emit(ToolProviderChanged {
                                    name: tool_provider_changes(session),
                                })?;
                            }
                            Ok(None)
                        }
                    })?
            };
            ctx.effect(move || async move {
                drop(changed);
                Ok(())
            })?;
            Ok(Effect::Done)
        })
    }
}

/// The Session's `computer` tool source: the tool while the source is on.
struct Offer {
    state: Arc<SessionState>,
    sets: Mutex<Vec<Arc<ToolSourceSet>>>,
}

impl Offer {
    /// Offers the tool as the source says now; whether that changed the offer.
    async fn update(&self, settings: &SettingsService, cancel: &CancellationToken) -> bool {
        let enabled = platform::SUPPORTED
            && read(settings, cancel)
                .await
                .is_some_and(|document| document.enabled);
        let mut sets = self.sets.lock().unwrap();
        if enabled == !sets.is_empty() {
            return false;
        }
        *sets = if enabled {
            vec![Arc::new(ToolSourceSet {
                key: SOURCE.into(),
                version: uuid::Uuid::new_v4().to_string(),
                tools: vec![Arc::new(ToolContribution {
                    definition: ToolDefinition {
                        name: TOOL.into(),
                        description: DESCRIPTION.into(),
                        input_schema: serde_json::from_value(input_schema())
                            .expect("valid tool schema"),
                        source: ToolSource::Extension,
                        risk: None,
                        file_changes: None,
                        metadata: None,
                    },
                    handler: Arc::new(ComputerTool(self.state.clone())),
                })],
            })]
        } else {
            Vec::new()
        };
        true
    }
}

impl ToolProvider for Offer {
    fn sets(&self) -> Vec<Arc<ToolSourceSet>> {
        self.sets.lock().unwrap().clone()
    }
}

struct ComputerTool(Arc<SessionState>);

impl ToolHandler for ComputerTool {
    fn execute(
        &self,
        call: ToolCall,
        context: ToolExecutionContext,
        cancel: CancellationToken,
    ) -> HostFuture<'_, ToolResult> {
        let state = self.0.clone();
        Box::pin(async move {
            Ok(state
                .run(call, context, cancel)
                .await
                .unwrap_or_else(ToolResult::error))
        })
    }
}

/// A Session's computer use: the latest window list of each app, by bundle
/// id, and the lock that runs one call at a time.
struct SessionState {
    settings: Arc<SettingsService>,
    asked: Arc<Asked>,
    windows: Mutex<HashMap<String, Arc<Window>>>,
    turn: AsyncMutex<()>,
}

impl SessionState {
    async fn run(
        &self,
        call: ToolCall,
        context: ToolExecutionContext,
        cancel: CancellationToken,
    ) -> Result<ToolResult, String> {
        let input = parse(&call.input)?;
        let document = read(&self.settings, &cancel)
            .await
            .ok_or("Cannot read the computer use settings.")?;
        if !document.enabled {
            return Err("Computer use is turned off in Settings.".into());
        }
        let _turn = self.turn.lock().await;
        if input.action == Action::ListApps {
            if !platform::accessibility() {
                return Err(NO_ACCESSIBILITY.into());
            }
            let apps = blocking(platform::running_apps).await?;
            return Ok(ToolResult::text(list(&apps, &document)));
        }
        let query = input
            .app
            .clone()
            .ok_or("This action needs app: the app's name or bundle id.")?;
        let (app, lacus) = {
            let query = query.clone();
            blocking(move || (resolve(&query), platform::lacus_bundles())).await?
        };
        let app = app.ok_or_else(|| not_found(&query))?;
        if lacus.contains(&app.bundle_id) {
            return Err(lacus_refused(&app));
        }
        if !document.allows(&app) {
            if !self
                .asked
                .take(&context.request_id, &call.id, &app.bundle_id)
            {
                return Err(format!(
                    "The user has not allowed computer use to control {}. Calling again asks them.",
                    app.name
                ));
            }
            self.allow(&app, &cancel).await?;
        }
        if !platform::accessibility() {
            return Err(NO_ACCESSIBILITY.into());
        }
        self.act(input, app, cancel).await
    }

    /// Adds the app the user just allowed to the source's allowed apps. The
    /// write is the user's choice on the approval card, so it goes through
    /// the client path that may change the user-only `apps`.
    async fn allow(&self, app: &AppInfo, cancel: &CancellationToken) -> Result<(), String> {
        let failed =
            |error: SettingsError| format!("Cannot save {} as allowed: {error}.", app.name);
        for _ in 0..2 {
            let snapshot = self
                .settings
                .read_declared(SOURCE, SettingsScope::User, cancel)
                .await
                .map_err(failed)?;
            let mut document = snapshot.document;
            let Some(apps) = document.get_mut("apps").and_then(Value::as_array_mut) else {
                return Err(format!("Cannot save {} as allowed.", app.name));
            };
            if apps
                .iter()
                .any(|allowed| allowed["bundleId"] == app.bundle_id.as_str())
            {
                return Ok(());
            }
            apps.push(json!({ "bundleId": app.bundle_id, "name": app.name }));
            match self
                .settings
                .update_declared(
                    SOURCE,
                    SettingsScope::User,
                    &snapshot.revision,
                    document,
                    Writer::Client,
                    cancel,
                )
                .await
            {
                Ok(_) => return Ok(()),
                Err(SettingsError::Conflict) => continue,
                Err(error) => return Err(failed(error)),
            }
        }
        Err(format!("Cannot save {} as allowed; try again.", app.name))
    }

    async fn act(
        &self,
        input: Input,
        app: AppInfo,
        cancel: CancellationToken,
    ) -> Result<ToolResult, String> {
        let done = match input.action {
            Action::ListApps => unreachable!("handled before an app is resolved"),
            Action::Open => {
                let app = blocking(move || platform::open(&app)).await??;
                return Ok(ToolResult::text(self.list_window(app).await?));
            }
            Action::Snapshot => return self.snapshot(app).await,
            Action::Press => {
                let number = input.element.ok_or("press needs element.")?;
                let (window, index, line) = self.element(&app, number)?;
                let label = format!("[{number}] {}", line_label(&line));
                blocking(move || platform::press(&window.elements[index].0))
                    .await?
                    .map_err(|error| format!("Element {number} of {}: {error}", app.name))?;
                format!("Pressed {label}.")
            }
            Action::Click => {
                let (window, point, target) = self.target(&app, &input).await?;
                let count = input.count.unwrap_or(1);
                if !(1..=3).contains(&count) {
                    return Err(format!(
                        "click count must be between 1 and 3 (got {count})."
                    ));
                }
                blocking(move || platform::click(&window, point, count)).await??;
                format!("Clicked {target}.")
            }
            Action::Type => {
                const MAX_TYPE_CHARS: usize = 10_000;
                let text = input.text.ok_or("type needs text.")?;
                let typed = text.chars().count();
                if typed > MAX_TYPE_CHARS {
                    return Err(format!(
                        "type text is too long ({typed} characters; maximum is {MAX_TYPE_CHARS})."
                    ));
                }
                let focus = match input.element {
                    Some(number) => {
                        let (window, index, _) = self.element(&app, number)?;
                        Some((number, window, index))
                    }
                    None => None,
                };
                let target = app.clone();
                let cancel_typing = cancel.clone();
                blocking(move || {
                    if let Some((number, window, index)) = &focus {
                        platform::focus(&window.elements[*index].0)
                            .map_err(|error| format!("Element {number}: {error}"))?;
                    }
                    platform::type_text(&target, &text, &cancel_typing)
                })
                .await??;
                format!("Typed {typed} characters.")
            }
            Action::Key => {
                let keys = input.keys.ok_or("key needs keys.")?;
                let (target, pressed) = (app.clone(), keys.clone());
                blocking(move || platform::key(&target, &pressed)).await??;
                format!("Pressed {keys}.")
            }
            Action::Menu => {
                let path = input.path.ok_or("menu needs path.")?;
                let chosen = path.join(" > ");
                let target = app.clone();
                blocking(move || platform::menu(&target, &path)).await??;
                format!("Chose {chosen}.")
            }
            Action::Scroll => {
                let (window, point, target) = self.target(&app, &input).await?;
                let direction = input.direction.ok_or("scroll needs direction.")?;
                let amount = input.amount.unwrap_or(5);
                blocking(move || platform::scroll(&window, point, direction, amount)).await??;
                format!("Scrolled {amount} lines {} at {target}.", direction.word())
            }
        };
        tokio::time::sleep(SETTLE).await;
        match self.list_window(app.clone()).await {
            Ok(window) => Ok(ToolResult::text(format!("{done}\n\n{window}"))),
            Err(error) => {
                self.windows
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .remove(&app.bundle_id);
                Ok(ToolResult::text(format!("{done}\n\n{error}")))
            }
        }
    }

    async fn snapshot(&self, app: AppInfo) -> Result<ToolResult, String> {
        let window = self.window(app).await?;
        let text = describe(&window);
        if !blocking(platform::screen_recording).await? {
            return Ok(ToolResult::text(format!(
                "{text}\n\nNo screenshot: Lacus does not have the macOS Screen Recording permission."
            )));
        }
        let image = {
            let window = window.clone();
            blocking(move || platform::screenshot(&window)).await?
        };
        Ok(match image {
            Ok(jpeg) => ToolResult {
                content: ToolContent::Blocks(vec![
                    ContentBlock::Text { text },
                    ContentBlock::Image {
                        source: ImageSource {
                            source_type: ImageSourceType::Base64,
                            media_type: "image/jpeg".into(),
                            data: Some(base64::engine::general_purpose::STANDARD.encode(jpeg)),
                            url: None,
                        },
                    },
                ]),
                ..ToolResult::text(String::new())
            },
            Err(error) => ToolResult::text(format!("{text}\n\nNo screenshot: {error}")),
        })
    }

    /// Lists the app's window now and keeps it as the app's latest list.
    async fn window(&self, app: AppInfo) -> Result<Arc<Window>, String> {
        let window = Arc::new(blocking(move || platform::window(&app)).await??);
        self.windows
            .lock()
            .unwrap()
            .insert(window.app.bundle_id.clone(), window.clone());
        Ok(window)
    }

    async fn list_window(&self, app: AppInfo) -> Result<String, String> {
        let window = self.window(app).await?;
        Ok(describe(&window))
    }

    fn latest(&self, app: &AppInfo) -> Option<Arc<Window>> {
        self.windows
            .lock()
            .unwrap()
            .get(&app.bundle_id)
            .filter(|window| window.app.pid == app.pid)
            .cloned()
    }

    /// Element `number` of the app's latest list: that list's window, the
    /// element's index in it and what to report about it.
    fn element(
        &self,
        app: &AppInfo,
        number: usize,
    ) -> Result<(Arc<Window>, usize, ElementLine), String> {
        let stale = || {
            format!(
                "Element {number} is not in the latest list of {}. Take a new snapshot.",
                app.name
            )
        };
        let window = self.latest(app).ok_or_else(stale)?;
        let index = number
            .checked_sub(1)
            .filter(|index| *index < window.elements.len())
            .ok_or_else(stale)?;
        let info = &window.elements[index].1;
        let line = ElementLine {
            role: info.role,
            label: info.label.clone(),
            center: info.center,
        };
        Ok((window, index, line))
    }

    /// The window and the point a click or scroll aims at: `x`,`y` or the
    /// center of `element` in the app's latest list.
    async fn target(
        &self,
        app: &AppInfo,
        input: &Input,
    ) -> Result<(Arc<Window>, (f64, f64), String), String> {
        if let Some(number) = input.element {
            let (window, _, line) = self.element(app, number)?;
            return Ok((
                window,
                line.center,
                format!("[{number}] {}", line_label(&line)),
            ));
        }
        let (Some(x), Some(y)) = (input.x, input.y) else {
            return Err("This action needs element, or x and y in window points.".into());
        };
        let window = match self.latest(app) {
            Some(window) => window,
            None => self.window(app.clone()).await?,
        };
        Ok((window, (x, y), format!("at {x},{y}")))
    }
}

/// What an action reports about the element it used.
struct ElementLine {
    role: &'static str,
    label: String,
    center: (f64, f64),
}

fn line_label(line: &ElementLine) -> String {
    if line.label.is_empty() {
        line.role.into()
    } else {
        format!("{} {}", line.role, quote(&line.label))
    }
}

impl Direction {
    fn word(self) -> &'static str {
        match self {
            Self::Up => "up",
            Self::Down => "down",
            Self::Left => "left",
            Self::Right => "right",
        }
    }
}

fn list(apps: &[AppInfo], document: &Document) -> String {
    if apps.is_empty() {
        return "No app has a window on screen.".into();
    }
    let mut text = String::from("Running apps with a window, front to back:\n");
    for app in apps {
        text.push_str(&format!("- {} ({})", app.name, app.bundle_id));
        if app.front {
            text.push_str(", in front");
        }
        if document.allows(app) {
            text.push_str(", allowed");
        }
        text.push('\n');
    }
    text
}

fn describe(window: &Window) -> String {
    let mut text = format!(
        "{} ({}), window {}, {}×{} points\n",
        window.app.name,
        window.app.bundle_id,
        quote(&window.title),
        window.size.0.round(),
        window.size.1.round()
    );
    if window.elements.is_empty() {
        text.push_str("(No controls or texts are visible.)\n");
    }
    for (index, (_, info)) in window.elements.iter().enumerate() {
        text.push_str(&format!("[{}] {}", index + 1, info.role));
        if !info.label.is_empty() {
            text.push_str(&format!(" {}", quote(&info.label)));
        }
        if let Some(value) = &info.value {
            text.push_str(&format!(" = {}", quote(value)));
        }
        if !info.enabled {
            text.push_str(" disabled");
        }
        text.push_str(&format!(
            " ({},{})\n",
            info.center.0.round(),
            info.center.1.round()
        ));
    }
    if window.cut {
        text.push_str("[The list stops here; the window has more elements.]\n");
    }
    if let Some((cut, _)) = text.char_indices().nth(TEXT_LIMIT) {
        text.truncate(cut);
        text.push_str(&format!("\n[Window text cut at {TEXT_LIMIT} characters.]"));
    }
    text
}

fn quote(text: &str) -> String {
    let words = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let short = match words.char_indices().nth(QUOTE_LIMIT) {
        Some((cut, _)) => format!("{}…", &words[..cut]),
        None => words,
    };
    format!("\"{}\"", short.replace('"', "\\\""))
}
