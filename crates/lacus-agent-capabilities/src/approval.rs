//! Branch approval: asks the user when Permission decides a call needs
//! approval. Writes `approval/*` events and waits for this branch's dispatched
//! `approval/respond`. Interrupts arrive through the caller's cancellation
//! token; branch close and reload settle what remains.
//!
//! Every path that ends a request removes it under the Approval lock and
//! writes `approval/cancelled` after releasing it, while [`Approval::replay`]
//! reads under the same lock: the end of a replayed request always follows
//! the replay, and a removed request is not replayed.
use crate::{
    host::HostError,
    permission::{Decision, Permission},
};
use lacus_agent_runtime::{
    AgentError, CAPABILITY_RELOADING, Dispatcher, Names, Timeline, rebuild_facts,
};
use lacus_agent_types::{
    AgentEvent, ApprovalCallData, ApprovalCancelledData, ApprovalDecision, ApprovalRequestData,
    ApprovalRespondData, BranchSource, EventKind,
};
use rutis::host::{BoxFuture, CtxHost, DynPlugin, Effect, Key, TypeKey};
use rutis::{Ctx, Error};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;

const CANCELLED: &str = "Tool execution cancelled";
/// The result of a call the user denied. Protocol (Permission, "Model-facing
/// texts"): the model reads it as the user's denial and does not retry.
pub const DENIED_BY_USER: &str = "Tool execution denied by user";

pub struct AdmitCall {
    pub source: BranchSource,
    pub call: ApprovalCallData,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ApprovalRespondError {
    #[error("Approval is absent or already resolved")]
    Unknown,
    #[error("Approval was cancelled")]
    Cancelled,
    #[error("branch is closed")]
    Closed,
}

/// How a request ended for the call waiting on it.
enum Outcome {
    Answered(ApprovalDecision),
    /// A response arrived after the caller's batch was cancelled.
    Late,
    /// Its owner ended it without an answer; the call fails with this text.
    Ended(String),
}

struct Pending {
    request: ApprovalRequestData,
    cancel: CancellationToken,
    /// A dropped sender means branch close or reload.
    response: oneshot::Sender<Outcome>,
}

#[derive(Default)]
struct Inner {
    closed: bool,
    /// Committed requests not yet ended, in request order.
    pending: Vec<Pending>,
    /// `respond` waiters by event id, released when the event is dispatched.
    responses: HashMap<String, oneshot::Sender<Result<(), ApprovalRespondError>>>,
}

pub struct Approval {
    timeline: Arc<Timeline>,
    permission: Arc<Permission>,
    inner: Mutex<Inner>,
}
impl Approval {
    /// Calls `notify` with each pending request, in request order, under the
    /// Approval lock; see the module documentation for the ordering.
    pub fn replay(&self, mut notify: impl FnMut(&ApprovalRequestData)) {
        for item in &self.inner.lock().unwrap().pending {
            notify(&item.request);
        }
    }
    /// `Ok` means the call may start. `cancel` is the caller's batch token;
    /// the last cancellation check before the start happens here. The
    /// admission decision asks Permission's advisors with the call's source
    /// (Hooks A.6.1); the recheck after an answer is a plain decision.
    pub(crate) async fn would_allow(
        &self,
        call: &ApprovalCallData,
        risk: Option<&str>,
        cancel: &CancellationToken,
    ) -> bool {
        if cancel.is_cancelled() || self.permission.has_advisors_for(call, risk, cancel).await {
            return false;
        }
        matches!(
            self.permission.decide(call, risk, cancel).await,
            Ok(Decision::Allow)
        )
    }

    pub async fn admit(
        &self,
        call: AdmitCall,
        risk: Option<&str>,
        cancel: CancellationToken,
    ) -> Result<(), HostError> {
        let reason = match self
            .permission
            .admit_decision(&call.call, &call.source, risk, &cancel)
            .await?
        {
            Decision::Allow if cancel.is_cancelled() => {
                return Err(HostError::Cancelled(CANCELLED.into()));
            }
            Decision::Allow => return Ok(()),
            Decision::Deny { reason } => return Err(HostError::failed(reason)),
            Decision::Ask { reason } => reason,
        };
        if cancel.is_cancelled() {
            return Err(HostError::Cancelled(CANCELLED.into()));
        }
        let always_rules = self
            .permission
            .always_rules(&call.call, risk, &cancel)
            .await?;
        let checked = call.call.clone();
        let (response, received) = oneshot::channel();
        let registered = cancel.clone();
        let mut registered_id = None;
        let committed = self.timeline.append_registered(
            EventKind::ApprovalRequest(ApprovalRequestData {
                approval_id: uuid::Uuid::new_v4().to_string(),
                source: call.source,
                call: call.call,
                reason,
                always_rules,
            })
            .into(),
            |event| {
                let EventKind::ApprovalRequest(data) = &event.kind else {
                    unreachable!("before transforms keep the event key");
                };
                let mut inner = self.inner.lock().unwrap();
                if inner.closed {
                    return Err(AgentError::Closed("Approval".into()));
                }
                inner.pending.push(Pending {
                    request: data.clone(),
                    cancel: registered,
                    response,
                });
                registered_id = Some(data.approval_id.clone());
                Ok(())
            },
        );
        let event = match committed {
            Ok(event) => event,
            Err(error) => {
                if let Some(id) = registered_id {
                    take(&mut self.inner.lock().unwrap(), &id);
                }
                return Err(match error {
                    AgentError::Closed(_) | AgentError::Cancelled(_) => {
                        HostError::Cancelled(error.to_string())
                    }
                    error => HostError::failed(error.to_string()),
                });
            }
        };
        let EventKind::ApprovalRequest(data) = &event.kind else {
            unreachable!("before transforms keep the event key");
        };
        let approval_id = &data.approval_id;
        struct PendingGuard<'a> {
            approval: &'a Approval,
            approval_id: String,
            armed: bool,
        }
        impl Drop for PendingGuard<'_> {
            fn drop(&mut self) {
                if self.armed {
                    let taken = take(
                        &mut self.approval.inner.lock().unwrap(),
                        &self.approval_id,
                    );
                    if taken.is_some() {
                        self.approval.cancelled(&self.approval_id, CANCELLED);
                    }
                }
            }
        }
        let mut pending_guard = PendingGuard {
            approval: self,
            approval_id: approval_id.clone(),
            armed: true,
        };
        let decision = tokio::select! {
            biased;
            decision = received => {
                pending_guard.armed = false;
                decision
            }
            _ = cancel.cancelled() => {
                pending_guard.armed = false;
                let taken = take(&mut self.inner.lock().unwrap(), approval_id);
                if taken.is_some() {
                    self.cancelled(approval_id, CANCELLED);
                }
                return Err(HostError::Cancelled(CANCELLED.into()));
            }
        };
        match decision {
            Err(_) => Err(HostError::Cancelled(CAPABILITY_RELOADING.into())),
            Ok(Outcome::Late) => Err(HostError::Cancelled(CANCELLED.into())),
            Ok(Outcome::Ended(reason)) => Err(HostError::failed(reason)),
            Ok(Outcome::Answered(ApprovalDecision::Deny)) => Err(HostError::failed(DENIED_BY_USER)),
            Ok(Outcome::Answered(ApprovalDecision::Allow)) => {
                match self.permission.decide(&checked, risk, &cancel).await {
                    Ok(Decision::Deny { reason }) => {
                        self.cancelled(approval_id, &reason);
                        Err(HostError::failed(reason))
                    }
                    Ok(_) if cancel.is_cancelled() => {
                        self.cancelled(approval_id, CANCELLED);
                        Err(HostError::Cancelled(CANCELLED.into()))
                    }
                    Ok(_) => Ok(()),
                    Err(error) => {
                        self.cancelled(approval_id, CANCELLED);
                        Err(error)
                    }
                }
            }
        }
    }
    /// `Ok` means the decision was dispatched and accepted, not that the tool
    /// started.
    pub async fn respond(
        &self,
        approval_id: &str,
        decision: ApprovalDecision,
    ) -> Result<(), ApprovalRespondError> {
        {
            let inner = self.inner.lock().unwrap();
            if inner.closed {
                return Err(ApprovalRespondError::Closed);
            }
            if !inner
                .pending
                .iter()
                .any(|item| item.request.approval_id == approval_id)
            {
                return Err(ApprovalRespondError::Unknown);
            }
        }
        let (waiter, result) = oneshot::channel();
        let mut registered_id = None;
        let committed = self.timeline.append_registered(
            EventKind::ApprovalRespond(ApprovalRespondData {
                approval_id: approval_id.to_owned(),
                decision,
            })
            .into(),
            |event| {
                let mut inner = self.inner.lock().unwrap();
                if inner.closed {
                    return Err(AgentError::Closed("Approval".into()));
                }
                inner.responses.insert(event.id.clone(), waiter);
                registered_id = Some(event.id.clone());
                Ok(())
            },
        );
        if committed.is_err() {
            if let Some(id) = registered_id {
                self.inner.lock().unwrap().responses.remove(&id);
            }
            return Err(ApprovalRespondError::Closed);
        }
        result.await.unwrap_or(Err(ApprovalRespondError::Closed))
    }
    /// Ends a pending request without an answer: `approval/cancelled` records
    /// `reason`, and the waiting call fails with it as the text its model
    /// reads. For an owner that routed the request to someone other than the
    /// user and settles it in their place (Collaboration's member route);
    /// the user's answer is [`Approval::respond`]. `Unknown` once the request
    /// has ended. A call whose batch was cancelled reports the cancellation.
    pub fn end(&self, approval_id: &str, reason: &str) -> Result<(), ApprovalRespondError> {
        let item = {
            let mut inner = self.inner.lock().unwrap();
            if inner.closed {
                return Err(ApprovalRespondError::Closed);
            }
            take(&mut inner, approval_id).ok_or(ApprovalRespondError::Unknown)?
        };
        let (outcome, reason) = if item.cancel.is_cancelled() {
            (Outcome::Late, CANCELLED)
        } else {
            (Outcome::Ended(reason.to_owned()), reason)
        };
        self.cancelled(approval_id, reason);
        let _ = item.response.send(outcome);
        Ok(())
    }
    /// Ends the requests an earlier generation left open. They were settled
    /// at its unload unless the process stopped.
    fn rebuild(&self, events: &[Arc<AgentEvent>]) -> lacus_agent_runtime::Result<()> {
        let mut open = Vec::new();
        for event in events {
            match &event.kind {
                EventKind::ApprovalRequest(data) => open.push(data.approval_id.clone()),
                EventKind::ApprovalRespond(ApprovalRespondData { approval_id, .. })
                | EventKind::ApprovalCancelled(ApprovalCancelledData { approval_id, .. }) => {
                    open.retain(|id| id != approval_id)
                }
                _ => {}
            }
        }
        for approval_id in open {
            self.timeline.append(
                EventKind::ApprovalCancelled(ApprovalCancelledData {
                    approval_id,
                    reason: "Approval cancelled: execution did not survive recovery".into(),
                })
                .into(),
            )?;
        }
        Ok(())
    }
    fn consume(&self, event: &AgentEvent) {
        let EventKind::ApprovalRespond(data) = &event.kind else {
            return;
        };
        let mut inner = self.inner.lock().unwrap();
        let mut cancelled = false;
        let result = match take(&mut inner, &data.approval_id) {
            Some(item) if item.cancel.is_cancelled() => {
                let _ = item.response.send(Outcome::Late);
                cancelled = true;
                Err(ApprovalRespondError::Cancelled)
            }
            Some(item) => {
                if item
                    .response
                    .send(Outcome::Answered(data.decision))
                    .is_ok()
                {
                    Ok(())
                } else {
                    cancelled = true;
                    Err(ApprovalRespondError::Cancelled)
                }
            }
            None => Err(ApprovalRespondError::Unknown),
        };
        if let Some(waiter) = inner.responses.remove(&event.id) {
            let _ = waiter.send(result);
        }
        drop(inner);
        if cancelled {
            self.cancelled(&data.approval_id, CANCELLED);
        }
    }
    /// Ends a request. Call without the lock: Timeline registration callbacks
    /// take it under the commit lock. A closed branch no longer records it.
    fn cancelled(&self, approval_id: &str, reason: &str) {
        let _ = self.timeline.append(
            EventKind::ApprovalCancelled(ApprovalCancelledData {
                approval_id: approval_id.to_owned(),
                reason: reason.to_owned(),
            })
            .into(),
        );
    }
    /// Settles every pending request as the branch closes or the capability
    /// reloads.
    fn close(&self) {
        let pending: Vec<_> = {
            let mut inner = self.inner.lock().unwrap();
            inner.closed = true;
            inner.responses.clear();
            std::mem::take(&mut inner.pending)
        };
        for item in pending {
            self.cancelled(&item.request.approval_id, CAPABILITY_RELOADING);
        }
    }
}

fn take(inner: &mut Inner, approval_id: &str) -> Option<Pending> {
    let index = inner
        .pending
        .iter()
        .position(|item| item.request.approval_id == approval_id)?;
    Some(inner.pending.remove(index))
}

pub struct ApprovalPlugin {
    approval: Key<Approval>,
    timeline: Key<Timeline>,
    dispatcher: Key<Dispatcher>,
    permission: Key<Permission>,
}
impl ApprovalPlugin {
    pub fn new(names: &Names<'_>) -> Result<Self, Error> {
        Ok(Self {
            approval: names.key()?,
            timeline: names.key()?,
            dispatcher: names.key()?,
            permission: names.key()?,
        })
    }
}
impl DynPlugin for ApprovalPlugin {
    fn name(&self) -> &str {
        "Approval"
    }
    fn injects(&self) -> Vec<TypeKey> {
        vec![
            self.timeline.erase(),
            self.dispatcher.erase(),
            self.permission.erase(),
        ]
    }
    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        Box::pin(async move {
            let timeline = ctx.require_at(&self.timeline)?;
            let dispatcher = ctx.require_at(&self.dispatcher)?;
            let permission = ctx.require_at(&self.permission)?;
            let service = Arc::new(Approval {
                timeline,
                permission,
                inner: Mutex::new(Inner::default()),
            });
            let closing = service.clone();
            ctx.effect(move || async move {
                closing.close();
                Ok(())
            })?;
            let rebuild = service.clone();
            let live = service.clone();
            let timeline = service.timeline.clone();
            dispatcher
                .consume(
                    ctx,
                    "Approval".into(),
                    ["approval/respond"].map(String::from).to_vec(),
                    Arc::new(move || {
                        let rebuild = rebuild.clone();
                        let timeline = timeline.clone();
                        Box::pin(async move {
                            let reply = rebuild_facts(
                                &timeline,
                                &["approval/request", "approval/respond", "approval/cancelled"],
                            )
                            .await?;
                            rebuild.rebuild(&reply.events)?;
                            Ok(reply.through)
                        })
                    }),
                    Arc::new(move |event| {
                        live.consume(&event);
                        Box::pin(async { Ok(()) })
                    }),
                )
                .await?;
            ctx.provide_at(self.approval.clone(), service)?;
            Ok(Effect::Done)
        })
    }
}
