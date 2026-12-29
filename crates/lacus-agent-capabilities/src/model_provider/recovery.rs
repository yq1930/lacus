use crate::{context_policy::check_cancel, host::*};
use lacus_agent_runtime::{ModelRetry, RetryCause};
use lacus_agent_types::ModelRequest;
use std::{
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio_util::sync::CancellationToken;

/// Reads one attempt's stream; see [`invoke`].
pub type Consume<S, T> = for<'a> fn(
    ModelStream,
    &'a mut S,
    CancellationToken,
    &'a mut bool,
) -> futures_util::future::BoxFuture<'a, Result<T, HostError>>;

/// Whose request it is, which decides how far it retries.
pub enum RetryScope<S> {
    /// A side request or a compaction: [`RetryBudget::SHORT`].
    Side,
    /// A turn's own request: its provider's conversation budget. Each pause
    /// is shown through the function before it starts and cleared with
    /// `None` when it ends.
    Turn(fn(&mut S, Option<ModelRetry>)),
}

/// Runs one request over its resolved connection under the product's failure
/// policy: transient failures back off, a rejected credential is recovered
/// once, and a terminal rejection is settled with its credential owner.
/// `consume` reads one attempt's stream into `state` and clears `replay_safe`
/// once output that cannot be replayed was handed on.
pub async fn invoke<S: Send, T>(
    host: &ModelHost,
    request: &Arc<ModelRequest>,
    resolved: ResolvedModelConnection,
    cancel: &CancellationToken,
    state: &mut S,
    consume: Consume<S, T>,
    scope: RetryScope<S>,
) -> Result<T, HostError> {
    let ResolvedModelConnection {
        mut connection,
        failure_policy: policy,
        mut recovery,
    } = resolved;
    let (budget, show) = match scope {
        RetryScope::Turn(show) => (
            policy
                .as_ref()
                .and_then(|policy| policy.conversation_budget())
                .unwrap_or(RetryBudget::SHORT),
            Some(show),
        ),
        RetryScope::Side => (RetryBudget::SHORT, None),
    };
    let mut recovery_state = RecoveryState::new(budget);
    let result = loop {
        check_cancel(cancel)?;
        recovery_state.attempts += 1;
        let attempt = cancel.child_token();
        let mut replay_safe = true;
        let result = match host
            .0
            .invoke(request.clone(), connection.clone(), attempt.clone())
            .await
        {
            Ok(stream) => consume(stream, state, attempt.clone(), &mut replay_safe).await,
            Err(error) => Err(error),
        };
        attempt.cancel();
        let Err(error @ HostError::Failed { model, .. }) = &result else {
            break result;
        };
        let forbidden = policy
            .as_ref()
            .is_some_and(|policy| policy.forbids_retry(error));
        let rejection = recovery
            .as_ref()
            .map_or(CredentialRejection::Unrelated, |recovery| {
                recovery.rejection(error, recovery_state.phase)
            });
        let action = recovery_state.decide(
            model.as_deref(),
            rejection,
            forbidden,
            replay_safe,
            uuid::Uuid::new_v4().as_bytes()[0],
        );
        let delay = match action {
            FailureAction::Stop => break result,
            FailureAction::SettleCredentials => {
                check_cancel(cancel)?;
                recovery
                    .as_ref()
                    .expect("terminal rejection has a credential owner")
                    .finish_rejected(cancel.clone())
                    .await?;
                break result;
            }
            FailureAction::Retry(delay) | FailureAction::RecoverCredentials(delay) => delay,
        };
        if !delay.is_zero() {
            // Only a plain retry is the provider's trouble worth a status
            // line; a credential recovery is over before anyone could read it.
            let show = show.filter(|_| matches!(action, FailureAction::Retry(_)));
            if let Some(show) = show {
                show(
                    state,
                    Some(retry_notice(
                        error,
                        recovery_state.attempts + 1,
                        budget.attempts,
                        delay,
                    )),
                );
            }
            let waiting = tokio::time::Instant::now();
            let cancelled = tokio::select! {
                biased;
                _ = cancel.cancelled() => true,
                _ = tokio::time::sleep(delay) => false,
            };
            if let Some(show) = show {
                show(state, None);
            }
            if cancelled {
                return Err(HostError::Cancelled("Model request cancelled".into()));
            }
            recovery_state.waited += waiting.elapsed();
        }
        if let FailureAction::RecoverCredentials(_) = action {
            check_cancel(cancel)?;
            let recovered = recovery
                .as_ref()
                .expect("recoverable rejection has a credential owner")
                .recover(cancel.clone())
                .await?;
            connection = recovered.connection;
            recovery = Some(recovered.recovery);
            recovery_state.phase = CredentialRecoveryPhase::Recovered;
        }
    };
    result.map_err(|mut error| {
        if matches!(
            &error,
            HostError::Failed {
                presentation: None,
                ..
            }
        ) {
            let display = policy
                .as_ref()
                .and_then(|policy| policy.presentation(&error));
            if let HostError::Failed { presentation, .. } = &mut error {
                *presentation = display.map(Box::new);
            }
        }
        error
    })
}

/// What the status line shows for the pause after `error`.
fn retry_notice(error: &HostError, attempt: u8, attempts: u8, delay: Duration) -> ModelRetry {
    let (cause, status) = match error {
        HostError::Failed {
            model: Some(facts), ..
        } if facts.empty_reply() => (RetryCause::EmptyReply, None),
        HostError::Failed {
            model: Some(facts), ..
        } if facts.truncated() => (RetryCause::CutOff, None),
        HostError::Failed {
            kind:
                HostErrorKind::Http {
                    status: Some(status),
                    ..
                },
            ..
        } => (RetryCause::Http, Some(*status)),
        HostError::Failed {
            kind: HostErrorKind::Transport,
            ..
        } => (RetryCause::Network, None),
        HostError::Failed {
            model: Some(facts), ..
        } if facts.origin == ModelFailureOrigin::Transport => (RetryCause::Network, None),
        _ => (RetryCause::Other, None),
    };
    let until = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .saturating_add(delay);
    ModelRetry {
        attempt,
        attempts,
        until_ms: u64::try_from(until.as_millis()).unwrap_or(u64::MAX),
        cause,
        status,
        message: error
            .to_string()
            .lines()
            .next()
            .unwrap_or_default()
            .chars()
            .take(200)
            .collect(),
    }
}

/// Invocation-local I/O control, not replayable business state or a service.
struct RecoveryState {
    pub attempts: u8,
    pub waited: Duration,
    pub phase: CredentialRecoveryPhase,
    pub budget: RetryBudget,
    /// When the first attempt started, for the budget's span.
    pub began: tokio::time::Instant,
}

enum FailureAction {
    Stop,
    SettleCredentials,
    Retry(Duration),
    RecoverCredentials(Duration),
}

impl RecoveryState {
    fn new(budget: RetryBudget) -> Self {
        Self {
            attempts: 0,
            waited: Duration::ZERO,
            phase: CredentialRecoveryPhase::default(),
            budget,
            began: tokio::time::Instant::now(),
        }
    }

    pub fn decide(
        &self,
        facts: Option<&ModelFailureFacts>,
        rejection: CredentialRejection,
        forbidden: bool,
        replay_safe: bool,
        jitter: u8,
    ) -> FailureAction {
        if rejection == CredentialRejection::Terminal {
            return FailureAction::SettleCredentials;
        }
        if forbidden || !replay_safe || self.attempts >= self.budget.attempts {
            return FailureAction::Stop;
        }
        let recovering = rejection == CredentialRejection::Recoverable;
        if recovering {
            if self.phase == CredentialRecoveryPhase::Recovered {
                return FailureAction::Stop;
            }
        } else if !facts.is_some_and(|facts| facts.transient || (replay_safe && facts.truncated()))
        {
            return FailureAction::Stop;
        }
        let delay = facts
            .and_then(|facts| facts.retry_after)
            .unwrap_or_else(|| {
                if recovering {
                    Duration::ZERO
                } else {
                    self.pause(jitter)
                }
            });
        if delay > self.budget.waiting.saturating_sub(self.waited) {
            return FailureAction::Stop;
        }
        if self
            .budget
            .span
            .is_some_and(|span| self.began.elapsed().saturating_add(delay) >= span)
        {
            return FailureAction::Stop;
        }
        if recovering {
            FailureAction::RecoverCredentials(delay)
        } else {
            FailureAction::Retry(delay)
        }
    }

    /// The pause after the latest failure, of which jitter takes up to a
    /// quarter.
    fn pause(&self, jitter: u8) -> Duration {
        let seconds = if self.budget.doubling {
            f64::from(1u32 << self.attempts.saturating_sub(1).min(5)).min(30.0)
        } else {
            0.5 * f64::from(self.attempts)
        };
        Duration::from_secs_f64(seconds * (0.75 + 0.25 * f64::from(jitter) / 255.0))
    }
}
