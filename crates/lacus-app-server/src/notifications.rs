//! Notifications: pushes what needs the user (a finished or failed task, an
//! approval or an answer the agent waits for, a scheduled run's result) to
//! WeCom, Feishu and DingTalk group bots. Design:
//! `docs/design/plugins/Notifications.md`.
//!
//! The process part owns the `notifications` settings source, the
//! `notifications.test` management method, Scheduler's run-end listener and
//! delivery; each interactive leader Session's part watches its broadcast and
//! hands over the notices that still hold after a short delay.
mod delivery;
mod session;
mod text;

use crate::{
    methods::ManagementMethods,
    settings::{
        SettingsChanged, SettingsScope, SettingsService, SourceDeclaration, settings_changes,
    },
};
use delivery::{Bot, Channel, post};
use lacus_agent_capabilities::methods::{Interruption, MethodDecl, RpcError, params, reply};
use lacus_agent_runtime::{Names, PartRegistry, PartScope};
use lacus_agent_types::{AgentEvent, EventKind, MessagePart};
use rutis::Ctx;
use rutis::host::{BoxFuture, CtxHost, DynPlugin, Effect, Key, TypeKey};
use rutis_bridge::session::{HostDispatch, host_key, settle};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use text::{Language, Notice, NoticeKind, test_text};
use tokio_util::{sync::CancellationToken, task::TaskTracker};

const SOURCE: &str = "notifications";
/// The group bots' own limit: WeCom and DingTalk take 20 messages a minute.
const PER_MINUTE: usize = 20;
const RETRIES: [Duration; 2] = [Duration::from_secs(1), Duration::from_secs(4)];
const SEEN: usize = 1024;

pub fn source_declaration() -> SourceDeclaration {
    let bot = |secret: bool| {
        let mut properties = json!({
            "enabled": {"type": "boolean", "default": false},
            "webhook": {"type": "string", "format": "uri", "writeOnly": true},
        });
        if secret {
            properties["secret"] = json!({"type": "string", "minLength": 1, "writeOnly": true});
        }
        json!({"type": "object", "additionalProperties": false, "default": {}, "properties": properties})
    };
    let event = json!({"type": "boolean", "default": true});
    SourceDeclaration {
        source: SOURCE.into(),
        user_file: "notifications.json".into(),
        project_file: None,
        schema: json!({"type": "object", "additionalProperties": false, "properties": {
            "channels": {"type": "object", "additionalProperties": false, "default": {}, "properties": {
                "wecom": bot(false), "feishu": bot(true), "dingtalk": bot(true),
            }},
            "events": {"type": "object", "additionalProperties": false, "default": {}, "properties": {
                "turnCompleted": event, "turnFailed": event, "approvalPending": event,
                "questionPending": event, "scheduleEnded": event,
            }},
            "language": {"enum": ["en", "zh"], "default": "en"},
        }}),
        user_only: vec!["/channels".into(), "/events".into(), "/language".into()],
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Document {
    channels: Channels,
    events: Events,
    language: Language,
}

impl Document {
    /// Whether `kind` is on and some bot is on with a webhook.
    fn wants(&self, kind: &NoticeKind) -> bool {
        self.events.wants(kind)
            && Channel::ALL.into_iter().any(|channel| {
                let bot = self.channels.get(channel);
                bot.enabled && bot.webhook.is_some()
            })
    }
}

#[derive(Deserialize)]
struct Channels {
    wecom: Bot,
    feishu: Bot,
    dingtalk: Bot,
}

impl Channels {
    fn get(&self, channel: Channel) -> &Bot {
        match channel {
            Channel::Wecom => &self.wecom,
            Channel::Feishu => &self.feishu,
            Channel::Dingtalk => &self.dingtalk,
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Events {
    turn_completed: bool,
    turn_failed: bool,
    approval_pending: bool,
    question_pending: bool,
    schedule_ended: bool,
}

impl Events {
    fn wants(&self, kind: &NoticeKind) -> bool {
        match kind {
            NoticeKind::TurnCompleted => self.turn_completed,
            NoticeKind::TurnFailed => self.turn_failed,
            NoticeKind::ApprovalPending { .. } => self.approval_pending,
            NoticeKind::QuestionPending | NoticeKind::PlanPending => self.question_pending,
            NoticeKind::ScheduleEnded { .. } => self.schedule_ended,
        }
    }
}

/// A scheduled run's end, as Scheduler announces it by name.
#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct RunEnded {
    run_id: String,
    job_id: String,
    job_name: Option<String>,
    session_id: Option<String>,
    state: String,
    duration_ms: Option<u64>,
}

impl rutis::Event for RunEnded {
    const NAME: &'static str = "schedule/run-ended";
    type Value = ();
}

/// Delivery for the whole process: reads the settings at each send, sends a
/// notice once, keeps each bot under its rate limit and retries transient
/// failures. Its work never blocks a Session and ends with the process part.
pub(crate) struct Notifier {
    settings: Arc<SettingsService>,
    /// The settings as last read, refreshed on each change of the source.
    saved: Mutex<Option<Document>>,
    client: reqwest::Client,
    seen: Mutex<(HashSet<String>, VecDeque<String>)>,
    windows: Mutex<HashMap<Channel, VecDeque<Instant>>>,
    stop: CancellationToken,
    tasks: TaskTracker,
}

impl Notifier {
    async fn document(&self) -> Option<Document> {
        let snapshot = self
            .settings
            .read_declared(SOURCE, SettingsScope::User, &self.stop)
            .await
            .ok()?;
        serde_json::from_value(snapshot.document).ok()
    }

    /// Whether the saved settings push `kind` to some bot. Callers skip the
    /// work, and the Session hold, of a notice nobody would get.
    pub(crate) fn wants(&self, kind: &NoticeKind) -> bool {
        self.saved
            .lock()
            .unwrap()
            .as_ref()
            .is_some_and(|document| document.wants(kind))
    }

    async fn refresh(&self) {
        let document = self.document().await;
        *self.saved.lock().unwrap() = document;
    }

    /// Sends `notice` to every enabled bot, unless a notice with `key` was
    /// sent already or its event is off. Returns at once.
    pub(crate) fn submit(self: &Arc<Self>, key: String, notice: Notice) {
        if self.stop.is_cancelled() || !self.first(key) {
            return;
        }
        let notifier = self.clone();
        self.tasks
            .spawn(async move { notifier.deliver(notice).await });
    }

    fn first(&self, key: String) -> bool {
        let mut seen = self.seen.lock().unwrap();
        let (set, order) = &mut *seen;
        if !set.insert(key.clone()) {
            return false;
        }
        order.push_back(key);
        if order.len() > SEEN
            && let Some(oldest) = order.pop_front()
        {
            set.remove(&oldest);
        }
        true
    }

    async fn deliver(&self, notice: Notice) {
        let Some(document) = self.document().await else {
            return;
        };
        if !document.wants(&notice.kind) {
            return;
        }
        let text = notice.text(document.language);
        let sends = Channel::ALL.into_iter().filter_map(|channel| {
            let bot = document.channels.get(channel);
            (bot.enabled && bot.webhook.is_some()).then(|| self.send(channel, bot, &text))
        });
        futures_util::future::join_all(sends).await;
    }

    async fn send(&self, channel: Channel, bot: &Bot, text: &str) {
        if !self.admit(channel) {
            tracing::warn!(
                channel = channel.name(),
                "notification dropped at the rate limit"
            );
            return;
        }
        let mut attempt = 0;
        loop {
            let result = tokio::select! {
                result = post(&self.client, channel, bot, text) => result,
                _ = self.stop.cancelled() => return,
            };
            let failure = match result {
                Ok(()) => return,
                Err(failure) => failure,
            };
            let Some(delay) = RETRIES.get(attempt).filter(|_| failure.retry) else {
                tracing::warn!(channel = channel.name(), reason = %failure.reason, "notification not delivered");
                return;
            };
            attempt += 1;
            tokio::select! {
                _ = tokio::time::sleep(*delay) => {},
                _ = self.stop.cancelled() => return,
            }
        }
    }

    fn admit(&self, channel: Channel) -> bool {
        let mut windows = self.windows.lock().unwrap();
        let window = windows.entry(channel).or_default();
        let now = Instant::now();
        while window
            .front()
            .is_some_and(|sent| now.duration_since(*sent) >= Duration::from_secs(60))
        {
            window.pop_front();
        }
        if window.len() >= PER_MINUTE {
            return false;
        }
        window.push_back(now);
        true
    }

    /// Sends the test text to `channel`'s saved bot once, enabled or not.
    async fn test(&self, channel: Channel, cancel: &CancellationToken) -> Result<(), RpcError> {
        let cancelled = || RpcError::service("cancelled", "The notification test was cancelled.");
        let document = tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err(cancelled()),
            document = self.document() => document,
        }
        .ok_or_else(|| {
            RpcError::app(
                -32000,
                "settings_unavailable",
                "The notification settings cannot be read.",
            )
        })?;
        let bot = document.channels.get(channel);
        if bot.webhook.is_none() {
            return Err(RpcError::app(
                -32000,
                "not_configured",
                "No webhook is saved for this channel.",
            ));
        }
        let result = tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err(cancelled()),
            result = post(&self.client, channel, bot, test_text(document.language)) => result,
        };
        result.map_err(|failure| RpcError::app(-32000, "delivery_failed", failure.reason))
    }

    /// A settled scheduled run, with the run Session's last reply. Skipped and
    /// missed runs never started, so they say nothing.
    fn scheduled(self: &Arc<Self>, sessions: Arc<dyn HostDispatch>, run: &RunEnded) {
        if !matches!(
            run.state.as_str(),
            "completed" | "failed" | "timed_out" | "lost" | "cancelled"
        ) || self.stop.is_cancelled()
        {
            return;
        }
        let notice = Notice {
            kind: NoticeKind::ScheduleEnded {
                state: run.state.clone(),
            },
            title: Some(run.job_name.clone().unwrap_or_else(|| run.job_id.clone())),
            duration_ms: run.duration_ms,
            detail: None,
        };
        if !self.wants(&notice.kind) {
            return;
        }
        let notifier = self.clone();
        let key = format!("run:{}", run.run_id);
        let session = run.session_id.clone();
        self.tasks.spawn(async move {
            let detail = match session {
                Some(session) => tokio::select! {
                    reply = last_reply(&*sessions, &session) => reply,
                    _ = notifier.stop.cancelled() => return,
                },
                None => None,
            };
            notifier.submit(key, Notice { detail, ..notice });
        });
    }
}

/// The model's latest answer: the text of the newest model request that
/// wrote any, from its `step/text` deltas or its `step/model-content`.
#[derive(Default)]
pub(crate) struct Reply {
    request: String,
    text: String,
}

impl Reply {
    pub(crate) fn observe(&mut self, event: &AgentEvent) {
        match &event.kind {
            EventKind::Text(delta) => {
                if self.request != delta.request_id {
                    self.request.clone_from(&delta.request_id);
                    self.text.clear();
                }
                self.text.push_str(&delta.delta);
            }
            EventKind::ModelContent(content) => {
                let text: String = content
                    .content
                    .iter()
                    .filter_map(|part| match part {
                        MessagePart::Text { text, .. } => Some(text.as_str()),
                        _ => None,
                    })
                    .collect();
                if !text.is_empty() {
                    self.request.clone_from(&content.request_id);
                    self.text = text;
                }
            }
            _ => {}
        }
    }

    pub(crate) fn text(self) -> Option<String> {
        (!self.text.trim().is_empty()).then_some(self.text)
    }
}

async fn last_reply(sessions: &dyn HostDispatch, session_id: &str) -> Option<String> {
    match newest_reply(sessions, session_id).await {
        Ok(reply) => reply,
        Err(()) => forward_reply(sessions, session_id).await,
    }
}

fn request_id(event: &AgentEvent) -> Option<&str> {
    match &event.kind {
        EventKind::Text(delta) => Some(&delta.request_id),
        EventKind::ModelContent(content) => Some(&content.request_id),
        EventKind::ModelStart(step) => Some(&step.request_id),
        EventKind::ModelOutputEnd(data) => Some(&data.request_id),
        EventKind::ModelUsage(data) => Some(&data.request_id),
        EventKind::Thinking(delta) => Some(&delta.request_id),
        EventKind::ToolUseStart(data) => Some(&data.request_id),
        EventKind::ToolUse(data) => Some(&data.request_id),
        EventKind::ToolCall(data) => Some(&data.request_id),
        EventKind::ToolStart(data) => Some(&data.request_id),
        EventKind::ToolCompleted(data) => Some(&data.request_id),
        _ => None,
    }
}

fn has_reply_text(event: &AgentEvent) -> bool {
    match &event.kind {
        EventKind::Text(delta) => !delta.delta.is_empty(),
        EventKind::ModelContent(content) => content
            .content
            .iter()
            .any(|part| matches!(part, MessagePart::Text { text, .. } if !text.is_empty())),
        _ => false,
    }
}

fn finish_reply(collected: &[AgentEvent]) -> Option<String> {
    let mut reply = Reply::default();
    for event in collected.iter().rev() {
        reply.observe(event);
    }
    reply.text()
}

async fn newest_reply(sessions: &dyn HostDispatch, session_id: &str) -> Result<Option<String>, ()> {
    let (mut before, mut through) = (None::<u64>, None::<u64>);
    let mut target: Option<String> = None;
    let mut collected: Vec<AgentEvent> = Vec::new();
    let mut first_page = true;
    loop {
        let mut request = json!({
            "sessionId": session_id,
            "branchId": "main",
            "newestFirst": true,
        });
        if let Some(before) = before {
            request["before"] = json!(before);
        }
        if let Some(through) = through {
            request["through"] = json!(through);
        }
        let call = sessions
            .invoke("history", json!([request]).into())
            .map_err(|_| ())?;
        let mut page: Value = settle(call).await.map_err(|_| ())?.json().map_err(|_| ())?;
        if page["ok"] != true {
            return Err(());
        }
        let page = page.get_mut("value").ok_or(())?;
        let head = page["through"].as_u64().ok_or(())?;
        let pinned = *through.get_or_insert(head);
        let events: Vec<AgentEvent> =
            serde_json::from_value(page["events"].take()).map_err(|_| ())?;
        if first_page
            && events
                .windows(2)
                .any(|pair| pair[0].sequence < pair[1].sequence)
        {
            return Err(());
        }
        if first_page && events.first().is_some_and(|event| event.sequence != pinned) {
            return Err(());
        }
        first_page = false;
        if events.is_empty() {
            return Ok(target.map(|_| finish_reply(&collected)).unwrap_or(None));
        }
        let oldest = events.last().map(|event| event.sequence).ok_or(())?;
        let mut finished = false;
        for event in &events {
            match &target {
                None => {
                    if has_reply_text(event) {
                        let id = request_id(event).ok_or(())?;
                        target = Some(id.to_owned());
                        collected.push(event.clone());
                    }
                }
                Some(id) => {
                    if let Some(candidate) = request_id(event) {
                        if candidate != id {
                            finished = true;
                            break;
                        }
                        match &event.kind {
                            EventKind::Text(_) | EventKind::ModelContent(_) => {
                                collected.push(event.clone());
                            }
                            EventKind::ModelStart(_) => {
                                finished = true;
                                break;
                            }
                            _ => {}
                        }
                    }
                }
            }
        }
        if finished {
            return Ok(finish_reply(&collected));
        }
        if oldest <= 1 || pinned == 0 {
            return Ok(target.map(|_| finish_reply(&collected)).unwrap_or(None));
        }
        if before == Some(oldest) {
            return Ok(target.map(|_| finish_reply(&collected)).unwrap_or(None));
        }
        before = Some(oldest);
    }
}

async fn forward_reply(sessions: &dyn HostDispatch, session_id: &str) -> Option<String> {
    let (mut after, mut through, mut reply) = (None::<u64>, None::<u64>, Reply::default());
    loop {
        let call = sessions
            .invoke(
                "history",
                json!([{"sessionId": session_id, "branchId": "main", "after": after, "through": through}]).into(),
            )
            .ok()?;
        let mut page: Value = settle(call).await.ok()?.json().ok()?;
        if page["ok"] != true {
            return reply.text();
        }
        let page = page.get_mut("value")?;
        let head = page["through"].as_u64()?;
        let events: Vec<AgentEvent> = serde_json::from_value(page["events"].take()).ok()?;
        through = Some(head);
        for event in &events {
            reply.observe(event);
        }
        match events.last() {
            Some(last) if last.sequence < head => after = Some(last.sequence),
            _ => return reply.text(),
        }
    }
}

pub struct NotificationsPlugin {
    settings: Key<SettingsService>,
    methods: Key<ManagementMethods>,
    parts: Key<PartRegistry>,
    sessions: Key<dyn HostDispatch>,
}

impl NotificationsPlugin {
    pub fn new(names: &Names<'_>) -> rutis::Result<Self> {
        Ok(Self {
            settings: names.key()?,
            methods: names.key()?,
            parts: names.key()?,
            sessions: host_key("sessions"),
        })
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TestParams {
    channel: Channel,
}

impl DynPlugin for NotificationsPlugin {
    fn name(&self) -> &str {
        "notifications"
    }

    fn injects(&self) -> Vec<TypeKey> {
        vec![
            self.settings.erase(),
            self.methods.erase(),
            self.parts.erase(),
            self.sessions.erase(),
        ]
    }

    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        Box::pin(async move {
            let settings = ctx.require_at(&self.settings)?;
            let methods = ctx.require_at(&self.methods)?;
            let parts = ctx.require_at(&self.parts)?;
            let sessions = ctx.require_at(&self.sessions)?;
            let client = reqwest::Client::builder()
                .no_proxy()
                .timeout(Duration::from_secs(10))
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .map_err(|error| rutis::Error::msg(error.to_string()))?;
            let notifier = Arc::new(Notifier {
                settings: settings.clone(),
                saved: Mutex::default(),
                client,
                seen: Mutex::default(),
                windows: Mutex::default(),
                stop: CancellationToken::new(),
                tasks: TaskTracker::new(),
            });
            let cleanup = notifier.clone();
            ctx.effect(move || async move {
                cleanup.stop.cancel();
                cleanup.tasks.close();
                cleanup.tasks.wait().await;
                Ok(())
            })?;
            settings.register_declared(ctx, source_declaration())?;
            notifier.refresh().await;
            let refresher = notifier.clone();
            ctx.listen::<SettingsChanged>()
                .name(settings_changes(SOURCE))
                .on(move |_, _| {
                    let notifier = refresher.clone();
                    async move {
                        notifier.refresh().await;
                        Ok(None)
                    }
                })?;
            let tester = notifier.clone();
            methods.register(
                ctx,
                "notifications",
                vec![MethodDecl::new(
                    "notifications.test",
                    true,
                    Interruption::Report,
                )],
                Arc::new(move |method, value, cancel, _| {
                    let notifier = tester.clone();
                    Box::pin(async move {
                        if method != "notifications.test" {
                            return Err(RpcError::invalid("Invalid notifications method"));
                        }
                        let request: TestParams = params(value)?;
                        notifier.test(request.channel, &cancel).await?;
                        reply(json!({"delivered": true}))
                    })
                }),
            )?;
            let listener = notifier.clone();
            ctx.listen::<RunEnded>().on(move |run, _| {
                listener.scheduled(sessions.clone(), &run);
                async { Ok(None) }
            })?;
            PartRegistry::register(
                &parts,
                ctx,
                PartScope::Session,
                "Notifications",
                move |mount| {
                    Ok(Some(Box::new(session::NotificationsSession::new(
                        mount.names,
                        notifier.clone(),
                    )?)))
                },
            )?;
            Ok(Effect::Done)
        })
    }
}
