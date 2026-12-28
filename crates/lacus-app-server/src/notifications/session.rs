//! The Session part: in a leader Session, turns its broadcast into notices
//! and hands each to the [`Notifier`] once a short delay shows it still
//! holds: the agent stayed idle after a turn, or the approval or question is
//! still unanswered. A Session no one attends (a scheduled run, a workflow
//! step) only says that an approval waits: its end is the run's own notice,
//! and it asks no questions.
use super::{
    Notifier, Reply,
    text::{Notice, NoticeKind},
};
use crate::storage::SessionStore;
use lacus_agent_capabilities::session_broadcast::{
    SessionBroadcast, SessionBroadcastEvent, session_channel,
};
use lacus_agent_runtime::{
    CollaborationRole, Names, SessionConfig, SessionIdentity, SessionLifecycle,
};
use lacus_agent_types::{AgentEvent, EventKind, JsonObject, TurnOutcome};
use rutis::Ctx;
use rutis::host::{BoxFuture, CtxHost, DynPlugin, Effect, Key, TypeKey};
use serde_json::Value;
use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio_util::{sync::CancellationToken, task::TaskTracker};

const SETTLE: Duration = Duration::from_secs(3);
const PENDING: Duration = Duration::from_secs(10);
const MAIN: &str = "main";

pub(super) struct NotificationsSession {
    identity: Key<SessionIdentity>,
    config: Key<SessionConfig>,
    lifecycle: Key<SessionLifecycle>,
    store: Key<SessionStore>,
    notifier: Arc<Notifier>,
}

impl NotificationsSession {
    pub(super) fn new(names: &Names<'_>, notifier: Arc<Notifier>) -> rutis::Result<Self> {
        Ok(Self {
            identity: names.key()?,
            config: names.key()?,
            lifecycle: names.key()?,
            store: names.key()?,
            notifier,
        })
    }
}

impl DynPlugin for NotificationsSession {
    fn name(&self) -> &str {
        "Notifications"
    }

    fn injects(&self) -> Vec<TypeKey> {
        vec![
            self.identity.erase(),
            self.config.erase(),
            self.lifecycle.erase(),
            self.store.erase(),
        ]
    }

    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        Box::pin(async move {
            let config = ctx.require_at(&self.config)?;
            if config.collaboration_role != CollaborationRole::Leader {
                return Ok(Effect::Done);
            }
            let watcher = Arc::new(Watcher {
                unattended: !config.interactive,
                id: ctx.require_at(&self.identity)?.session_id.clone(),
                store: ctx.require_at(&self.store)?,
                lifecycle: ctx.require_at(&self.lifecycle)?,
                notifier: self.notifier.clone(),
                watch: Mutex::default(),
                stop: CancellationToken::new(),
                tasks: TaskTracker::new(),
            });
            let cleanup = watcher.clone();
            ctx.effect(move || async move {
                cleanup.stop.cancel();
                cleanup.tasks.close();
                cleanup.tasks.wait().await;
                Ok(())
            })?;
            let closing = watcher.clone();
            watcher.tasks.spawn(async move {
                tokio::select! {
                    _ = closing.lifecycle.closing() => closing.stop.cancel(),
                    _ = closing.stop.cancelled() => {},
                }
            });
            let observed = watcher.clone();
            ctx.listen::<SessionBroadcast>()
                .name(session_channel(&watcher.id))
                .on(move |record, _| {
                    if let SessionBroadcastEvent::Event { branch_id, event } = &record.record {
                        observed.observe(branch_id, event);
                    }
                    async { Ok(None) }
                })?;
            Ok(Effect::Done)
        })
    }
}

#[derive(Default)]
struct Watch {
    /// When each open turn on `main` started.
    started: HashMap<String, u64>,
    /// The latest answer of each open turn on `main`.
    replies: HashMap<String, Reply>,
    /// The sequence of the latest `turn/start` on `main`.
    latest_start: u64,
    /// Approvals and `ask_user` or `exit_plan_mode` calls not yet answered.
    pending: HashSet<String>,
    /// A scheduled run's job name, from its input, for a Session that has
    /// no title.
    job: Option<String>,
}

struct Watcher {
    /// Whether no one attends the Session (not interactive).
    unattended: bool,
    id: String,
    store: Arc<SessionStore>,
    lifecycle: Arc<SessionLifecycle>,
    notifier: Arc<Notifier>,
    watch: Mutex<Watch>,
    stop: CancellationToken,
    tasks: TaskTracker,
}

impl Watcher {
    fn observe(self: &Arc<Self>, branch: &str, event: &AgentEvent) {
        let main = branch == MAIN;
        if self.unattended
            && !matches!(
                event.kind,
                EventKind::InputMessage(_)
                    | EventKind::ApprovalRequest(_)
                    | EventKind::ApprovalRespond(_)
                    | EventKind::ApprovalCancelled(_)
            )
        {
            return;
        }
        let mut watch = self.watch.lock().unwrap();
        match &event.kind {
            EventKind::InputMessage(input) if main && watch.job.is_none() => {
                watch.job = crate::storage::scheduled_run_name(&input.blocks);
            }
            EventKind::TurnStart(start) if main => {
                watch.started.insert(start.turn_id.clone(), event.create_at);
                watch.latest_start = event.sequence;
            }
            EventKind::Text(delta) if main => {
                watch
                    .replies
                    .entry(delta.turn_id.clone())
                    .or_default()
                    .observe(event);
            }
            EventKind::ModelContent(content) if main => {
                watch
                    .replies
                    .entry(content.turn_id.clone())
                    .or_default()
                    .observe(event);
            }
            EventKind::TurnEnd(end) if main => {
                let started = watch.started.remove(&end.turn_id);
                let reply = watch.replies.remove(&end.turn_id).and_then(Reply::text);
                let (kind, detail) = match &end.outcome {
                    TurnOutcome::Completed { .. } => (NoticeKind::TurnCompleted, reply),
                    TurnOutcome::Failed { error } => (NoticeKind::TurnFailed, Some(error.clone())),
                    TurnOutcome::Cancelled { .. } => return,
                };
                let notice = Notice {
                    kind,
                    title: None,
                    duration_ms: started.map(|start| event.create_at.saturating_sub(start)),
                    detail,
                };
                let ended = event.sequence;
                drop(watch);
                self.later(
                    SETTLE,
                    format!("turn:{}", end.turn_id),
                    notice,
                    move |watch| watch.latest_start < ended,
                );
            }
            EventKind::ApprovalRequest(request) => {
                let key = format!("approval:{}", request.approval_id);
                watch.pending.insert(key.clone());
                drop(watch);
                let detail = request
                    .call
                    .input
                    .get("command")
                    .and_then(Value::as_str)
                    .map(|command| format!("$ {command}"))
                    .or_else(|| Some(request.reason.clone()));
                let notice = Notice {
                    kind: NoticeKind::ApprovalPending {
                        tool: request.call.name.clone(),
                    },
                    title: None,
                    duration_ms: None,
                    detail,
                };
                let waiting = key.clone();
                self.later(PENDING, key, notice, move |watch| {
                    watch.pending.remove(&waiting)
                });
            }
            EventKind::ApprovalRespond(answer) => {
                watch
                    .pending
                    .remove(&format!("approval:{}", answer.approval_id));
            }
            EventKind::ApprovalCancelled(cancelled) => {
                watch
                    .pending
                    .remove(&format!("approval:{}", cancelled.approval_id));
            }
            EventKind::ToolCall(batch) => {
                let mut asked = Vec::new();
                for call in &batch.calls {
                    let (kind, detail) = match call.name.as_str() {
                        "ask_user" => (NoticeKind::QuestionPending, questions(&call.input)),
                        "exit_plan_mode" => (
                            NoticeKind::PlanPending,
                            call.input
                                .get("plan")
                                .and_then(Value::as_str)
                                .map(str::to_owned),
                        ),
                        _ => continue,
                    };
                    let key = call_key(branch, &batch.request_id, &call.id);
                    watch.pending.insert(key.clone());
                    asked.push((key, kind, detail));
                }
                drop(watch);
                for (key, kind, detail) in asked {
                    let notice = Notice {
                        kind,
                        title: None,
                        duration_ms: None,
                        detail,
                    };
                    let waiting = key.clone();
                    self.later(PENDING, key, notice, move |watch| {
                        watch.pending.remove(&waiting)
                    });
                }
            }
            EventKind::ToolCompleted(done) => {
                watch
                    .pending
                    .remove(&call_key(branch, &done.request_id, &done.call_id));
            }
            EventKind::ToolResult(batch) => {
                for result in &batch.results {
                    watch
                        .pending
                        .remove(&call_key(branch, &batch.request_id, &result.call_id));
                }
            }
            _ => {}
        }
    }

    /// After `delay`, hands `notice` over if `holds` still finds it true. A
    /// Session hold keeps the Session loaded meanwhile; closing drops it.
    fn later(
        self: &Arc<Self>,
        delay: Duration,
        key: String,
        mut notice: Notice,
        holds: impl FnOnce(&mut Watch) -> bool + Send + 'static,
    ) {
        if self.stop.is_cancelled() || !self.notifier.wants(&notice.kind) {
            return;
        }
        let hold = self.lifecycle.take_hold();
        let watcher = self.clone();
        self.tasks.spawn(async move {
            let _hold = hold;
            let waited = async {
                watcher.lifecycle.activated().await && {
                    tokio::time::sleep(delay).await;
                    true
                }
            };
            let waited = tokio::select! {
                waited = waited => waited,
                _ = watcher.stop.cancelled() => false,
            };
            let job = {
                let mut watch = watcher.watch.lock().unwrap();
                if !waited || !holds(&mut watch) {
                    return;
                }
                watch.job.clone()
            };
            notice.title = watcher
                .store
                .metadata(&watcher.id)
                .await
                .ok()
                .and_then(|metadata| metadata.title)
                .map(|title| title.text)
                .or(job);
            if watcher.stop.is_cancelled() {
                return;
            }
            watcher
                .notifier
                .submit(format!("{}:{key}", watcher.id), notice);
        });
    }
}

fn call_key(branch: &str, request: &str, call: &str) -> String {
    format!("call:{branch}:{request}:{call}")
}

fn questions(input: &JsonObject) -> Option<String> {
    let texts: Vec<&str> = input
        .get("questions")?
        .as_array()?
        .iter()
        .filter_map(|question| question.get("question")?.as_str())
        .collect();
    (!texts.is_empty()).then(|| texts.join("\n"))
}
