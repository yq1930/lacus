//! Branch permission: decides a tool call by risk, its file-access facts and
//! policy. The policy is `SessionConfig.permission_policy` folded with this
//! branch's dispatched `permission/changed` events. The user's command rules,
//! read through the Session's `CommandRulesHost` on each decision, deny or
//! approve commands of process-starting calls, seeing through compound
//! commands and wrappers (ADR 025). An approval question about a command
//! carries the exact rules an "always allow" answer saves, one for each
//! command that asked (ADR 026). A file read or write reads the Session's
//! `fileAccessFacts` service, which resolves the workspace, system, owned and
//! grant facts; without that service a write keeps the workspace-only rule and
//! a read the preset rule.
//!
//! The admission decision also asks the advisors registered with it (Hooks
//! A.6.1): a branch part registers one with [`Permission::register_advice`]
//! while it runs, and the advice is folded with Permission's own decision.
//! Its own ask that no advisor answered goes first to the reviewers
//! registered with [`Permission::register_review`], which may admit it or
//! explain it.
//! [`Permission::decide`] stays the plain decision, for the admission's
//! recheck after an answer.
use crate::{
    command_wrappers,
    file_access::FileAccessFacts,
    host::{HostError, HostFuture},
    host_platform::{HostPlatform, ShellKind, ShellStatus},
    read_only_command,
    workspace_tools::files::{canonical_prefix, resolve_path},
};
use lacus_agent_runtime::{
    AgentError, Dispatcher, Names, Registration, Registrations, SessionConfig, SessionIdentity,
    StateCell, Timeline, TimelineQuery, TimelineQueryDirection, TimelineQueryOrderBy,
    TimelineQueryScope,
};
use lacus_agent_types::{
    AgentEvent, ApprovalCallData, BranchSource, COMMAND_SEPARATORS, CommandMatch, CommandRule,
    CommandRuleDecision, EventKind, FileAccess, PermissionChangedData, PermissionPolicy,
    PermissionPreset, grant::GrantMode,
};
use rutis::host::{BoxFuture, CtxHost, DynPlugin, Effect, Key, TypeKey};
use rutis::{Ctx, Error};
use std::{
    collections::HashMap,
    num::NonZeroU64,
    path::PathBuf,
    sync::{Arc, Mutex},
};
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    Allow,
    Ask { reason: String },
    Deny { reason: String },
}

const CANCELLED: &str = "Tool execution cancelled.";

/// Permission's own decision when advisors are asked: `allow` or `ask`,
/// never `deny` (Hooks A.6.1).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AdmissionDecision {
    Allow,
    Ask,
}

/// The admission decision asked of one registered advisor (Hooks A.6.1).
#[derive(Clone, Debug)]
pub struct ToolAdviceRequest {
    pub source: BranchSource,
    pub call: ApprovalCallData,
    pub risk: Option<String>,
    pub decision: AdmissionDecision,
}

/// What one advisor answers (Hooks A.6.1). It is advice, not authority:
/// Permission folds it with its own decision, and it never overrides a deny.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ToolAdviceReply {
    None,
    Allow,
    Ask { reason: String },
    Deny { reason: String },
}

/// An advisor registered with the branch's Permission (Hooks A.6.1): asked
/// at each admission whose own decision is not a deny, in name order. An
/// error counts as no advice.
pub trait AdviseTool: Send + Sync + 'static {
    fn advise(
        &self,
        request: ToolAdviceRequest,
        cancel: CancellationToken,
    ) -> HostFuture<'_, ToolAdviceReply>;

    fn may_advise<'a>(
        &'a self,
        _call: &'a ApprovalCallData,
        _risk: Option<&'a str>,
        _cancel: CancellationToken,
    ) -> HostFuture<'a, bool> {
        Box::pin(async { Ok(true) })
    }
}

/// An ask the admission is about to put to the user, put first to the
/// branch's reviewers.
#[derive(Clone, Debug)]
pub struct AskReviewRequest {
    pub source: BranchSource,
    pub call: ApprovalCallData,
    pub risk: Option<String>,
    /// The reason the user would be shown.
    pub reason: String,
}

/// What one reviewer answers: it admits the call, blocks it with a reason the
/// caller reads, or leaves the ask to the user with its own reason.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AskReview {
    None,
    Allow,
    Ask { reason: String },
    Deny { reason: String },
}

/// A reviewer registered with the branch's Permission: asked, in name order,
/// when an admission would ask the user, until one answers. An error counts
/// as no answer.
pub trait ReviewAsk: Send + Sync + 'static {
    fn review(
        &self,
        request: AskReviewRequest,
        cancel: CancellationToken,
    ) -> HostFuture<'_, AskReview>;
}

/// The dispatched policy; `version` is the local sequence of the last
/// `permission/changed` of this branch, 0 when there is none.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct PermissionState {
    pub version: u64,
    pub policy: PermissionPolicy,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PermissionUpdateError {
    #[error("permission version conflict; current version is {current}")]
    Conflict { current: u64 },
    #[error("branch is closed")]
    Closed,
    #[error("{0}")]
    Failed(String),
}

/// The user's command rules, read when a command call is decided. Errors are
/// `Failed` (unreadable) or `Cancelled`.
pub trait ReadCommandRules: Send + Sync + 'static {
    fn rules(&self, cancel: CancellationToken) -> HostFuture<'_, Vec<CommandRule>>;
}
/// Session port of the command rules; each profile binds exactly one.
pub struct CommandRulesHost(pub Arc<dyn ReadCommandRules>);

/// The rules of a host without a rules source.
pub struct NoCommandRules;
impl ReadCommandRules for NoCommandRules {
    fn rules(&self, _: CancellationToken) -> HostFuture<'_, Vec<CommandRule>> {
        Box::pin(async { Ok(Vec::new()) })
    }
}

#[derive(Default)]
struct Inner {
    closed: bool,
    /// Local sequence of the last written `permission/changed`.
    written: u64,
    /// `update` waiters by event id, released when the event is dispatched.
    waiters: HashMap<String, oneshot::Sender<u64>>,
}

pub struct Permission {
    timeline: Arc<Timeline>,
    state: Arc<StateCell<PermissionState>>,
    rules: Arc<CommandRulesHost>,
    /// Held for reads after publication: the optional facts and platform are
    /// looked up at decision time, never while the part loads.
    ctx: Ctx,
    facts: Key<FileAccessFacts>,
    platform: Key<HostPlatform>,
    session_id: String,
    cwd: PathBuf,
    inner: Mutex<Inner>,
    advisors: Arc<Registrations<Arc<dyn AdviseTool>>>,
    reviewers: Arc<Registrations<Arc<dyn ReviewAsk>>>,
}
impl Permission {
    /// Returns the branch's live permission preset.
    pub(crate) fn current_preset(&self) -> PermissionPreset {
        self.state.get().policy.preset
    }

    /// Registers `review` under `name` on behalf of the part that owns `ctx`,
    /// until that part unloads. A second reviewer of the same name fails.
    pub fn register_review(
        &self,
        ctx: &Ctx,
        name: &str,
        review: Arc<dyn ReviewAsk>,
    ) -> Result<(), Error> {
        self.reviewers.register(ctx, name, review).map(|_| ())
    }

    /// Registers `advise` under `name` on behalf of the part that owns `ctx`,
    /// until that part unloads (Hooks A.6.1). A second advisor of the same
    /// name fails.
    pub fn register_advice(
        &self,
        ctx: &Ctx,
        name: &str,
        advise: Arc<dyn AdviseTool>,
    ) -> Result<(), Error> {
        self.advisors.register(ctx, name, advise).map(|_| ())
    }

    /// Whether any registered advisor may advise this call. An advisor that
    /// errors is treated as one that may advise, so the caller stays
    /// conservative. A cancelled batch checks no further advisors.
    pub(crate) async fn has_advisors_for(
        &self,
        call: &ApprovalCallData,
        risk: Option<&str>,
        cancel: &CancellationToken,
    ) -> bool {
        for registration in self.advisors.all() {
            if cancel.is_cancelled() {
                return true;
            }
            match registration
                .value
                .may_advise(call, risk, cancel.clone())
                .await
            {
                Ok(false) => {}
                Ok(true) | Err(_) => return true,
            }
        }
        false
    }

    pub async fn admit_decision(
        &self,
        call: &ApprovalCallData,
        source: &BranchSource,
        risk: Option<&str>,
        cancel: &CancellationToken,
    ) -> Result<Decision, HostError> {
        for attempt in 0..4 {
            let decision = self.decide(call, risk, cancel).await?;
            let version_before = self.state.get().version;
            let own = match decision {
                Decision::Deny { .. } => return Ok(decision),
                Decision::Allow => AdmissionDecision::Allow,
                Decision::Ask { .. } => AdmissionDecision::Ask,
            };
            let (mut allow, mut ask, mut deny) = (false, None, None);
            for registration in self.advisors.all() {
                if cancel.is_cancelled() {
                    return Err(HostError::Cancelled(CANCELLED.into()));
                }
                let request = ToolAdviceRequest {
                    source: source.clone(),
                    call: call.clone(),
                    risk: risk.map(str::to_owned),
                    decision: own,
                };
                let advised = tokio::select! {
                    biased;
                    advised = registration.value.advise(request, cancel.clone()) => Some(advised),
                    _ = withdrawn(&self.advisors, &registration) => None,
                    _ = cancel.cancelled() => {
                        return Err(HostError::Cancelled(CANCELLED.into()));
                    }
                };
                if cancel.is_cancelled() {
                    return Err(HostError::Cancelled(CANCELLED.into()));
                }
                match advised {
                    None | Some(Err(_)) | Some(Ok(ToolAdviceReply::None)) => {}
                    Some(Ok(ToolAdviceReply::Deny { reason })) => {
                        deny.get_or_insert(reason);
                    }
                    Some(Ok(ToolAdviceReply::Ask { reason })) => {
                        ask.get_or_insert(reason);
                    }
                    Some(Ok(ToolAdviceReply::Allow)) => allow = true,
                }
            }
            if self.state.get().version != version_before {
                if attempt < 3 {
                    continue;
                }
                return Ok(Decision::Deny {
                    reason: "Permission policy changed repeatedly during evaluation".into(),
                });
            }
            let final_decision = match (deny, ask) {
                (Some(reason), _) => Decision::Deny { reason },
                (None, Some(reason)) => Decision::Ask { reason },
                (None, None) if allow => Decision::Allow,
                (None, None) => match decision {
                    Decision::Ask { reason } => {
                        self.review(call, source, risk, reason, cancel).await?
                    }
                    decision => decision,
                },
            };
            if self.state.get().version != version_before {
                if attempt < 3 {
                    // Permission policy changed while an async advisor or reviewer was
                    // running; re-run full admission against the latest policy.
                    continue;
                }
                return Ok(Decision::Deny {
                    reason: "Permission policy changed repeatedly during evaluation".into(),
                });
            }
            return Ok(final_decision);
        }
        Ok(Decision::Deny {
            reason: "Permission policy changed repeatedly during evaluation".into(),
        })
    }

    /// Puts Permission's own ask, which no advisor answered, to the reviewers
    /// registered now, in name order, until one answers: an allow admits the
    /// call, a deny blocks it and an ask replaces the reason.
    /// Without an answer the ask stands. Cancellation and withdrawal behave
    /// as they do for advice.
    async fn review(
        &self,
        call: &ApprovalCallData,
        source: &BranchSource,
        risk: Option<&str>,
        reason: String,
        cancel: &CancellationToken,
    ) -> Result<Decision, HostError> {
        for registration in self.reviewers.all() {
            if cancel.is_cancelled() {
                return Err(HostError::Cancelled(CANCELLED.into()));
            }
            let request = AskReviewRequest {
                source: source.clone(),
                call: call.clone(),
                risk: risk.map(str::to_owned),
                reason: reason.clone(),
            };
            let reviewed = tokio::select! {
                biased;
                reviewed = registration.value.review(request, cancel.clone()) => Some(reviewed),
                _ = withdrawn(&self.reviewers, &registration) => None,
                _ = cancel.cancelled() => {
                    return Err(HostError::Cancelled(CANCELLED.into()));
                }
            };
            if cancel.is_cancelled() {
                return Err(HostError::Cancelled(CANCELLED.into()));
            }
            match reviewed {
                Some(Ok(AskReview::Allow)) => return Ok(Decision::Allow),
                Some(Ok(AskReview::Ask { reason })) => return Ok(Decision::Ask { reason }),
                Some(Ok(AskReview::Deny { reason })) => return Ok(Decision::Deny { reason }),
                None | Some(Err(_)) | Some(Ok(AskReview::None)) => {}
            }
        }
        Ok(Decision::Ask { reason })
    }

    /// Decides with the policy dispatched when the decision is made and, for a
    /// command call, the rules read now. A file call resolves its target before
    /// sampling that policy. Cancelled reads stop admission.
    pub async fn decide(
        &self,
        call: &ApprovalCallData,
        risk: Option<&str>,
        cancel: &CancellationToken,
    ) -> Result<Decision, HostError> {
        let category = Risk::of(risk);
        let write = category == Risk::Write;
        let home = (write || category == Risk::Read)
            .then(|| {
                self.ctx
                    .get_at(&self.platform)
                    .map(|platform| platform.home.clone())
            })
            .flatten();
        let read_facts = (category == Risk::Read)
            .then(|| self.ctx.get_at(&self.facts))
            .flatten();
        let path = call
            .input
            .get("path")
            .and_then(|path| path.as_str())
            .filter(|path| !path.is_empty());
        let command = match (
            category,
            call.input.get("command").or_else(|| {
                (call.name == "evaluate_candidates")
                    .then(|| call.input.get("verifyCommand"))
                    .flatten()
            }),
        ) {
            (Risk::Execute, Some(serde_json::Value::String(command))) => Some(command.as_str()),
            _ => None,
        };
        let rules = match command {
            Some(_) => match self.rules.0.rules(cancel.clone()).await {
                Err(HostError::Cancelled(reason)) => return Err(HostError::Cancelled(reason)),
                read => Some(read),
            },
            None => None,
        };
        const MAX_POLICY_RETRIES: usize = 4;
        for attempt in 0..MAX_POLICY_RETRIES {
            let dispatched = self.state.get();
            let policy = dispatched.policy;
            let access = policy.preset.file_access();
            let target = self
                .resolve_target(
                    category,
                    access,
                    path,
                    home.clone(),
                    read_facts.is_some(),
                    cancel,
                )
                .await?;
            if self.state.get().version != dispatched.version {
                if attempt + 1 < MAX_POLICY_RETRIES {
                    continue;
                }
                return Ok(Decision::Deny {
                    reason: "Permission policy changed repeatedly during evaluation".into(),
                });
            }
            let name = &call.name;
            if policy.disallowed_tools.contains(name) {
                return Ok(Decision::Deny {
                    reason: format!("Tool `{name}` is disallowed by the permission policy"),
                });
            }
            if write && let decision @ Decision::Deny { .. } = decide(&policy, name, risk) {
                return Ok(decision);
            }
            if write && access == FileAccess::ReadOnly {
                return Ok(Decision::Deny {
                    reason: "File writes are not allowed by the read-only preset".into(),
                });
            }
            if write && access != FileAccess::Unrestricted {
                let facts = self.ctx.get_at(&self.facts);
                if let (Some(Ok((_, target))), Some(facts)) = (&target, facts) {
                    let facts = tokio::select! {
                        result = facts.0.facts(&self.session_id, access, target, GrantMode::Write, cancel.clone()) => result,
                        _ = cancel.cancelled() => return Err(HostError::Cancelled(CANCELLED.into())),
                    };
                    let facts = match facts {
                        Ok(facts) => facts,
                        Err(HostError::Cancelled(reason)) => {
                            return Err(HostError::Cancelled(reason));
                        }
                        Err(error) => {
                            return Ok(Decision::Deny {
                                reason: format!("File access facts could not be read: {error}"),
                            });
                        }
                    };
                    if self.state.get().version != dispatched.version {
                        if attempt + 1 < MAX_POLICY_RETRIES {
                            continue;
                        }
                        return Ok(Decision::Deny {
                            reason: "Permission policy changed repeatedly during evaluation".into(),
                        });
                    }
                    let scope = format!("the {} preset", policy.preset.name());
                    if facts.system {
                        return Ok(Decision::Deny {
                            reason: format!("Writing to a system path is not allowed by {scope}"),
                        });
                    }
                    if facts.owned {
                        return Ok(Decision::Deny {
                            reason: format!(
                                "Writing to a session-owned file is not allowed by {scope}"
                            ),
                        });
                    }
                    if access == FileAccess::WorkspaceReadWrite {
                        if facts.workspace || facts.grant {
                            return Ok(decide(&policy, name, risk));
                        }
                        return Ok(Decision::Ask {
                            reason: format!(
                                "Writing outside the session workspace requires approval: {}{}",
                                target.display(),
                                facts
                                    .discovery_error
                                    .as_ref()
                                    .map(|error| format!(" (worktree discovery: {error})"))
                                    .unwrap_or_default()
                            ),
                        });
                    }
                } else if access == FileAccess::WorkspaceReadWrite {
                    return Ok(match target {
                        Some(Ok((workspace, target))) if target.starts_with(&workspace) => {
                            decide(&policy, name, risk)
                        }
                        Some(Ok((_, target))) => Decision::Ask {
                            reason: format!(
                                "Writing outside the session workspace requires approval: {}",
                                target.display()
                            ),
                        },
                        Some(Err(reason)) => Decision::Deny { reason },
                        None => Decision::Ask {
                            reason:
                                "A file write without a verified workspace target requires approval"
                                    .into(),
                        },
                    });
                }
            }
            if category == Risk::Read
                && access != FileAccess::Unrestricted
                && path.is_some()
                && let Some(facts) = &read_facts
            {
                let target = match &target {
                    Some(Ok((_, target))) => target,
                    Some(Err(reason)) => {
                        return Ok(Decision::Deny {
                            reason: reason.clone(),
                        });
                    }
                    None => {
                        return Ok(Decision::Deny {
                            reason: "A file read without a resolved target cannot be allowed"
                                .into(),
                        });
                    }
                };
                let facts = tokio::select! {
                    result = facts.0.facts(&self.session_id, access, target, GrantMode::Read, cancel.clone()) => result,
                    _ = cancel.cancelled() => return Err(HostError::Cancelled(CANCELLED.into())),
                };
                let facts = match facts {
                    Ok(facts) => facts,
                    Err(HostError::Cancelled(reason)) => {
                        return Err(HostError::Cancelled(reason));
                    }
                    Err(error) => {
                        return Ok(Decision::Deny {
                            reason: format!("File access facts could not be read: {error}"),
                        });
                    }
                };
                if self.state.get().version != dispatched.version {
                    if attempt + 1 < MAX_POLICY_RETRIES {
                        continue;
                    }
                    return Ok(Decision::Deny {
                        reason: "Permission policy changed repeatedly during evaluation".into(),
                    });
                }
                if !(facts.workspace || facts.system || facts.owned || facts.grant) {
                    return Ok(Decision::Ask {
                        reason: format!(
                            "Reading outside the session workspace requires approval: {}{}",
                            target.display(),
                            facts
                                .discovery_error
                                .as_ref()
                                .map(|error| format!(" (worktree discovery: {error})"))
                                .unwrap_or_default()
                        ),
                    });
                }
            }
            if category == Risk::Read
                && access != FileAccess::Unrestricted
                && let Some(facts) = &read_facts
                && let Some(serde_json::Value::Array(paths)) = call.input.get("paths")
            {
                let path_strings: Vec<String> = paths
                    .iter()
                    .filter_map(|path| path.as_str())
                    .map(str::to_owned)
                    .collect();
                let targets = self
                    .resolve_read_paths(access, path_strings, home.clone(), cancel)
                    .await?;
                let mut policy_changed = false;
                for target in targets {
                    let target = match target {
                        Some(Ok((_, target))) => target,
                        Some(Err(reason)) => return Ok(Decision::Deny { reason }),
                        None => {
                            return Ok(Decision::Deny {
                                reason:
                                    "A file read without a resolved target cannot be allowed"
                                        .into(),
                            });
                        }
                    };
                    let facts = tokio::select! {
                        result = facts.0.facts(&self.session_id, access, &target, GrantMode::Read, cancel.clone()) => result,
                        _ = cancel.cancelled() => return Err(HostError::Cancelled(CANCELLED.into())),
                    };
                    let facts = match facts {
                        Ok(facts) => facts,
                        Err(HostError::Cancelled(reason)) => {
                            return Err(HostError::Cancelled(reason));
                        }
                        Err(error) => {
                            return Ok(Decision::Deny {
                                reason: format!("File access facts could not be read: {error}"),
                            });
                        }
                    };
                    if self.state.get().version != dispatched.version {
                        if attempt + 1 < MAX_POLICY_RETRIES {
                            policy_changed = true;
                            break;
                        }
                        return Ok(Decision::Deny {
                            reason: "Permission policy changed repeatedly during evaluation".into(),
                        });
                    }
                    if !(facts.workspace || facts.system || facts.owned || facts.grant) {
                        return Ok(Decision::Deny {
                            reason: format!(
                                "Reading outside the session workspace requires approval, which a read of several paths cannot ask for: {}. Read that file with its own read call.",
                                target.display()
                            ),
                        });
                    }
                }
                if policy_changed {
                    continue;
                }
            }
            let (Some(command), Some(rules)) = (command, rules.as_ref()) else {
                return Ok(decide(&policy, name, risk));
            };
            let rules = match rules {
                Ok(rules) => rules,
                Err(error) => {
                    return Ok(Decision::Deny {
                        reason: format!("Command rules could not be read: {error}"),
                    });
                }
            };
            // ADR 025 D3: a deny rule is tried against every separated segment as
            // written and, when the read-only rule can read the script, against
            // each command's words as the shell reads them, split again at
            // whitespace, so quoting or escaping a word does not hide a command.
            // Segments that immediately follow a redirection operator (`<`, `>`,
            // `>&`, etc.) are also checked after stripping the leading
            // redirection target token so prefixes like `</dev/null rm -rf` or
            // `2>&1 git push` cannot hide the command behind the target word.
            let shell_words = read_only_command::script_words(command).unwrap_or_default();
            let redir_tails = redir_tail_segments(command);
            if let Some(rule) = rules.iter().find(|rule| {
                rule.decision == CommandRuleDecision::Deny
                    && (command
                        .split(COMMAND_SEPARATORS)
                        .flat_map(|segment| segment.split(['{', '}']))
                        .any(|segment| {
                            denies(rule, &segment.split_whitespace().collect::<Vec<_>>())
                        })
                        || redir_tails.iter().any(|tail| {
                            let words = tail.split_whitespace().collect::<Vec<_>>();
                            !words.is_empty() && denies(rule, &words)
                        })
                        || shell_words.iter().any(|words| {
                            denies(
                                rule,
                                &words
                                    .iter()
                                    .flat_map(|word| word.split_whitespace())
                                    .collect::<Vec<_>>(),
                            )
                        }))
            }) {
                let matching = match rule.matching {
                    CommandMatch::Exact => "exact",
                    CommandMatch::Prefix => "prefix",
                };
                return Ok(Decision::Deny {
                    reason: format!(
                        "Command denied by command rule `{}` ({matching})",
                        rule.command
                    ),
                });
            }
            let has_explicit_cwd = call.input.get("cwd").is_some_and(|value| {
                !value.is_null() && value.as_str().is_none_or(|s| !s.trim().is_empty())
            });
            let decision = match decide(&policy, name, risk) {
                Decision::Ask { .. }
                    if name == "exec"
                        && !has_explicit_cwd
                        && !command.contains(COMMAND_SEPARATORS)
                        && rules.iter().any(|rule| {
                            rule.decision == CommandRuleDecision::Allow && matches(rule, command)
                        }) =>
                {
                    Decision::Allow
                }
                decision => decision,
            };
            // ADR 024: under read-only, ask and workspace-write, a command that only
            // reads inside the workspace runs without a question. ADR 025: where an
            // allow rule answers the question, it also answers it for an `exec`
            // script whose other commands only read or are allowed by a rule. Deny
            // rules and disallowedTools were settled above; under auto a script that
            // only reads still goes to the reviewer, which applies ADR 024's rule
            // after its reserved check.
            if matches!(decision, Decision::Allow)
                || matches!(policy.preset, PermissionPreset::FullAccess)
            {
                return Ok(decision);
            }
            let read_only = matches!(
                policy.preset,
                PermissionPreset::ReadOnly
                    | PermissionPreset::Ask
                    | PermissionPreset::WorkspaceWrite
            );
            let allows: Vec<CommandRule> = if matches!(decision, Decision::Ask { .. }) {
                rules
                    .iter()
                    .filter(|rule| rule.decision == CommandRuleDecision::Allow)
                    .cloned()
                    .collect()
            } else {
                Vec::new()
            };
            if !read_only && allows.is_empty() {
                return Ok(decision);
            }
            let Some(by_rule) = self.script_admission(call, risk, allows, cancel).await? else {
                return Ok(decision);
            };
            if !by_rule && !read_only {
                return Ok(decision);
            }
            if self.state.get().version != dispatched.version {
                if attempt + 1 < MAX_POLICY_RETRIES {
                    continue;
                }
                return Ok(Decision::Deny {
                    reason: "Permission policy changed repeatedly during evaluation".into(),
                });
            }
            return Ok(Decision::Allow);
        }
        unreachable!("bounded loop always returns on final attempt")
    }

    /// The workspace and home a script check reads `call` with: `call` is an
    /// `exec` call, the workspace path is absolute and HostPlatform's exec
    /// shell is a POSIX shell. `None` otherwise.
    async fn script_scope(
        &self,
        call: &ApprovalCallData,
        cancel: &CancellationToken,
    ) -> Result<Option<(PathBuf, PathBuf)>, HostError> {
        if call.name != "exec" || !self.cwd.is_absolute() {
            return Ok(None);
        }
        let Some(platform) = self.ctx.get_at(&self.platform) else {
            return Ok(None);
        };
        let shell = tokio::select! {
            shell = platform.exec_shell() => shell,
            _ = cancel.cancelled() => return Err(HostError::Cancelled(CANCELLED.into())),
        };
        if !matches!(
            shell,
            ShellStatus::Available(shell) if shell.edition.kind() == ShellKind::Posix
        ) {
            return Ok(None);
        }
        Ok(Some((self.cwd.clone(), platform.home.clone())))
    }

    /// How `call`'s `exec` script stands against the allow rules `allows` and
    /// the read-only rule ([read_only_command::admits_each], ADR 024 and 025),
    /// read as a POSIX shell reads it: `Some(true)` when an allow rule accepted
    /// one of its commands and every other only reads or is accepted too,
    /// `Some(false)` when every command only reads, `None` otherwise. Without
    /// HostPlatform, a POSIX exec shell or an absolute workspace it is `None`.
    /// Rules are compared after [`command_wrappers::unwrapped`]. The check reads
    /// the file system, so it runs off the async executor.
    async fn script_admission(
        &self,
        call: &ApprovalCallData,
        risk: Option<&str>,
        allows: Vec<CommandRule>,
        cancel: &CancellationToken,
    ) -> Result<Option<bool>, HostError> {
        let Some((workspace, home)) = self.script_scope(call, cancel).await? else {
            return Ok(None);
        };
        let (call, risk) = (call.clone(), risk.map(str::to_owned));
        let admission = tokio::task::spawn_blocking(move || {
            let rules = allow_words(&allows);
            read_only_command::admits_each(
                &call,
                risk.as_deref(),
                &workspace,
                Some(&home),
                &|words| allowed_by(&rules, words),
            )
        });
        let admitted = tokio::select! {
            result = admission => result.unwrap_or(None),
            _ = cancel.cancelled() => return Err(HostError::Cancelled(CANCELLED.into())),
        };
        Ok(admitted)
    }

    /// The allow rules an "always allow" answer to `call` saves so that the
    /// same call runs without a question afterwards ([ADR
    /// 026](../../../docs/adr/026-always-allow-saves-a-rule-per-command.md)).
    /// For an `exec` script read as [`Self::script_admission`] reads it: an
    /// exact rule for each command that no allow rule accepts and that does
    /// not only read, its wrappers taken off. Otherwise, for a simple command,
    /// the exact rule for its words. Empty when the call runs no command, a
    /// rule could not express a command's words, or the rules cannot be read.
    pub async fn always_rules(
        &self,
        call: &ApprovalCallData,
        risk: Option<&str>,
        cancel: &CancellationToken,
    ) -> Result<Vec<CommandRule>, HostError> {
        let Some(serde_json::Value::String(command)) = call.input.get("command") else {
            return Ok(Vec::new());
        };
        if call.name != "exec" || Risk::of(risk) != Risk::Execute {
            return Ok(Vec::new());
        }
        let allows: Vec<CommandRule> = match self.rules.0.rules(cancel.clone()).await {
            Ok(rules) => rules
                .into_iter()
                .filter(|rule| rule.decision == CommandRuleDecision::Allow)
                .collect(),
            Err(HostError::Cancelled(reason)) => return Err(HostError::Cancelled(reason)),
            Err(_) => return Ok(Vec::new()),
        };
        if let Some((workspace, home)) = self.script_scope(call, cancel).await? {
            let (call, risk) = (call.clone(), risk.map(str::to_owned));
            let needed = tokio::task::spawn_blocking(move || {
                let rules = allow_words(&allows);
                read_only_command::unadmitted(
                    &call,
                    risk.as_deref(),
                    &workspace,
                    Some(&home),
                    &|words| allowed_by(&rules, words),
                )
            });
            let needed = tokio::select! {
                result = needed => result.unwrap_or(None),
                _ = cancel.cancelled() => return Err(HostError::Cancelled(CANCELLED.into())),
            };
            if let Some(needed) = needed {
                return Ok(exact_rules(&needed));
            }
        }
        if command.contains(COMMAND_SEPARATORS) {
            return Ok(Vec::new());
        }
        let words: Vec<_> = command.split_whitespace().collect();
        if words.is_empty() {
            return Ok(Vec::new());
        }
        Ok(vec![CommandRule {
            command: words.join(" "),
            matching: CommandMatch::Exact,
            decision: CommandRuleDecision::Allow,
        }])
    }

    /// Resolves the call's file target before admission, like the tool owner
    /// will: `~`, cwd, `..` and symlinks are settled. `None` means no facts
    /// query needs a target: the call has no path, no facts service is bound to
    /// a read, a relative path cannot be resolved without HostPlatform, or the
    /// preset is full-access.
    async fn resolve_target(
        &self,
        category: Risk,
        access: FileAccess,
        path: Option<&str>,
        home: Option<PathBuf>,
        facts: bool,
        cancel: &CancellationToken,
    ) -> Result<Option<Result<(PathBuf, PathBuf), String>>, HostError> {
        let resolvable = match category {
            Risk::Write => {
                path.is_some_and(|path| home.is_some() || std::path::Path::new(path).is_absolute())
            }
            Risk::Read => path.is_some_and(|path| {
                facts && (home.is_some() || std::path::Path::new(path).is_absolute())
            }),
            _ => false,
        };
        let Some(path) = path.filter(|_| resolvable) else {
            return Ok(None);
        };
        if access == FileAccess::Unrestricted {
            return Ok(None);
        }
        let (cwd, path) = (self.cwd.clone(), path.to_owned());
        let target = tokio::task::spawn_blocking(move || {
            let workspace = std::fs::canonicalize(&cwd).map_err(|error| {
                format!("Failed to resolve workspace {}: {error}", cwd.display())
            })?;
            let target = match home {
                Some(home) => resolve_path(&cwd, &home, &path),
                None => canonical_prefix(PathBuf::from(path)),
            };
            target.map(|target| (workspace, target))
        });
        let target = tokio::select! {
            result = target => result.map_err(|error| HostError::failed(error.to_string()))?,
            _ = cancel.cancelled() => return Err(HostError::Cancelled(CANCELLED.into())),
        };
        Ok(Some(target))
    }

    /// Resolves a batch of `read.paths` targets in one blocking task; each
    /// entry keeps the per-target shape [`Self::resolve_target`] returns.
    async fn resolve_read_paths(
        &self,
        access: FileAccess,
        paths: Vec<String>,
        home: Option<PathBuf>,
        cancel: &CancellationToken,
    ) -> Result<Vec<Option<Result<(PathBuf, PathBuf), String>>>, HostError> {
        if access == FileAccess::Unrestricted {
            return Ok(paths.into_iter().map(|_| None).collect());
        }
        let resolvable: Vec<Option<String>> = paths
            .into_iter()
            .map(|path| {
                (!path.is_empty() && (home.is_some() || std::path::Path::new(&path).is_absolute()))
                    .then_some(path)
            })
            .collect();
        let (cwd, home) = (self.cwd.clone(), home);
        let targets = tokio::task::spawn_blocking(
            move || -> Vec<Option<Result<(PathBuf, PathBuf), String>>> {
                let workspace = std::fs::canonicalize(&cwd).map_err(|error| {
                    format!("Failed to resolve workspace {}: {error}", cwd.display())
                });
                let workspace = match workspace {
                    Ok(workspace) => workspace,
                    Err(reason) => {
                        return resolvable
                            .into_iter()
                            .map(|path| path.map(|_| Err(reason.clone())))
                            .collect();
                    }
                };
                resolvable
                    .into_iter()
                    .map(|path| {
                        path.map(|path| {
                            let target = match &home {
                                Some(home) => resolve_path(&cwd, home, &path),
                                None => canonical_prefix(PathBuf::from(path)),
                            };
                            target.map(|target| (workspace.clone(), target))
                        })
                    })
                    .collect()
            },
        );
        let targets = tokio::select! {
            result = targets => result.map_err(|error| HostError::failed(error.to_string()))?,
            _ = cancel.cancelled() => return Err(HostError::Cancelled(CANCELLED.into())),
        };
        Ok(targets)
    }

    /// Writes `permission/changed` when `expected` is the last written
    /// version; returns the new version once it is dispatched.
    pub async fn update(
        &self,
        expected: u64,
        policy: PermissionPolicy,
    ) -> Result<u64, PermissionUpdateError> {
        let (waiter, dispatched) = oneshot::channel();
        let (mut conflict, mut registered) = (None, None);
        let committed = self.timeline.append_registered(
            EventKind::PermissionChanged(PermissionChangedData { policy }).into(),
            |event| {
                let mut inner = self.inner.lock().unwrap();
                if inner.closed {
                    return Err(AgentError::Closed("Permission".into()));
                }
                if inner.written != expected {
                    conflict = Some(inner.written);
                    return Err(AgentError::InvalidInput(
                        "permission version conflict".into(),
                    ));
                }
                inner.written = event.sequence;
                inner.waiters.insert(event.id.clone(), waiter);
                registered = Some(event.id.clone());
                Ok(())
            },
        );
        if let Err(error) = committed {
            if let Some(id) = registered {
                let mut inner = self.inner.lock().unwrap();
                inner.written = expected;
                inner.waiters.remove(&id);
            }
            return Err(match (conflict, error) {
                (Some(current), _) => PermissionUpdateError::Conflict { current },
                (None, AgentError::Closed(_) | AgentError::Cancelled(_)) => {
                    PermissionUpdateError::Closed
                }
                (None, error) => PermissionUpdateError::Failed(error.to_string()),
            });
        }
        dispatched.await.map_err(|_| PermissionUpdateError::Closed)
    }
    /// Folds the chain's last `permission/changed`: its policy, and this
    /// branch's version when the change is the branch's own.
    async fn rebuild(&self) -> lacus_agent_runtime::Result<u64> {
        let reply = self
            .timeline
            .query(TimelineQuery {
                omit_request_bodies: false,
                scope: TimelineQueryScope::Chain,
                include_publishing: true,
                from_event: None,
                from_sequence: None,
                order_by: TimelineQueryOrderBy::Sequence,
                direction: TimelineQueryDirection::Descending,
                kinds: vec!["permission/changed".into()],
                flags: Vec::new(),
                event_id: None,
                predicate: None,
                limit: NonZeroU64::MIN,
                offset: 0,
            })
            .await?;
        let mut state = self.state.get();
        if let Some((event, position)) = reply.events.first().zip(reply.positions.first())
            && let EventKind::PermissionChanged(data) = &event.kind
        {
            state.policy = data.policy.clone();
            if position.branch_id == self.timeline.branch_id() {
                state.version = position.sequence;
            }
        }
        self.inner.lock().unwrap().written = state.version;
        self.state.set(state);
        Ok(reply.through)
    }
    fn consume(&self, event: &AgentEvent) {
        let EventKind::PermissionChanged(data) = &event.kind else {
            return;
        };
        let mut inner = self.inner.lock().unwrap();
        self.state.set(PermissionState {
            version: event.sequence,
            policy: data.policy.clone(),
        });
        if let Some(waiter) = inner.waiters.remove(&event.id) {
            let _ = waiter.send(event.sequence);
        }
    }
}

/// Resolves when `registration` is no longer the one of its name, which is
/// how its part's unload appears to an admission in flight (Hooks A.6.1).
async fn withdrawn<T: Send + Sync + 'static>(
    registrations: &Registrations<T>,
    registration: &Arc<Registration<T>>,
) {
    let mut changes = registrations.changes();
    loop {
        if !registrations
            .get(&registration.name)
            .is_some_and(|current| Arc::ptr_eq(&current, registration))
        {
            return;
        }
        if changes.changed().await.is_err() {
            return;
        }
    }
}

/// Risk categories declared by tool owners in `ToolDefinition.risk`.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Risk {
    Read,
    Write,
    Execute,
    Network,
    Session,
    Unclassified,
}
impl Risk {
    fn of(risk: Option<&str>) -> Self {
        match risk {
            Some("read_filesystem" | "read_workspace") => Self::Read,
            Some("write_filesystem") => Self::Write,
            Some("execute_process") => Self::Execute,
            Some("network") => Self::Network,
            Some("session") => Self::Session,
            _ => Self::Unclassified,
        }
    }
    fn describe(self) -> &'static str {
        match self {
            Self::Read => "reading files",
            Self::Write => "writing files",
            Self::Execute => "starting processes",
            Self::Network => "network access",
            Self::Session => "session operations",
            Self::Unclassified => "unclassified tools",
        }
    }
}

/// Compares words; `prefix` matches whole leading words.
fn matches(rule: &CommandRule, command: &str) -> bool {
    let expected: Vec<_> = rule.command.split_whitespace().collect();
    let words: Vec<_> = command.split_whitespace().collect();
    match rule.matching {
        CommandMatch::Exact => words == expected,
        CommandMatch::Prefix => words.starts_with(&expected),
    }
}

/// Whether deny `rule` matches a command read as `words`: as they are, or as
/// [`command_wrappers::deny_candidates`] reads them (ADR 025 D3).
fn denies(rule: &CommandRule, words: &[&str]) -> bool {
    let expected: Vec<_> = rule.command.split_whitespace().collect();
    command_wrappers::deny_candidates(words)
        .iter()
        .any(|candidate| match rule.matching {
            CommandMatch::Exact => candidate
                .iter()
                .map(String::as_str)
                .eq(expected.iter().copied()),
            CommandMatch::Prefix => {
                candidate.len() >= expected.len()
                    && candidate
                        .iter()
                        .zip(&expected)
                        .all(|(word, rule)| word == rule)
            }
        })
}

/// The allow rules' commands as the shell reads them, for comparing a
/// script's commands with them (ADR 025).
fn allow_words(allows: &[CommandRule]) -> Vec<(Vec<String>, CommandMatch)> {
    allows
        .iter()
        .filter_map(|rule| {
            read_only_command::command_words(&rule.command)
                .filter(|words| !words.is_empty())
                .map(|words| (words, rule.matching))
        })
        .collect()
}

/// Whether one of `rules` accepts a command's `words`, compared after
/// [`command_wrappers::unwrapped`] (ADR 025 D2).
fn allowed_by(rules: &[(Vec<String>, CommandMatch)], words: &[String]) -> bool {
    let words = command_wrappers::unwrapped(words);
    rules.iter().any(|(expected, matching)| match matching {
        CommandMatch::Exact => words == expected.as_slice(),
        CommandMatch::Prefix => words.starts_with(expected),
    })
}

/// Exact allow rules for `commands`, each with its wrappers taken off
/// ([`command_wrappers::unwrapped`]), in order and without repeats; none at all
/// when a rule cannot express one of them: a rule's command is whitespace-split
/// words without separators that the shell must read back as the same words.
fn exact_rules(commands: &[Vec<String>]) -> Vec<CommandRule> {
    let mut rules: Vec<CommandRule> = Vec::new();
    for words in commands {
        let words = command_wrappers::unwrapped(words);
        let text = words.join(" ");
        if words.is_empty()
            || text.contains(COMMAND_SEPARATORS)
            || read_only_command::command_words(&text).as_deref() != Some(words)
        {
            return Vec::new();
        }
        if !rules.iter().any(|rule| rule.command == text) {
            rules.push(CommandRule {
                command: text,
                matching: CommandMatch::Exact,
                decision: CommandRuleDecision::Allow,
            });
        }
    }
    rules
}

/// `allowedTools`, then the preset by risk; `disallowedTools` comes first.
fn decide(policy: &PermissionPolicy, name: &str, risk: Option<&str>) -> Decision {
    if policy.allowed_tools.iter().any(|item| item == name) {
        return Decision::Allow;
    }
    let risk = Risk::of(risk);
    let (preset, verdict) = match policy.preset {
        PermissionPreset::FullAccess => return Decision::Allow,
        PermissionPreset::ReadOnly => (
            "read-only",
            match risk {
                Risk::Read | Risk::Session => return Decision::Allow,
                _ => false,
            },
        ),
        PermissionPreset::Ask => (
            "ask",
            match risk {
                Risk::Read | Risk::Session => return Decision::Allow,
                _ => true,
            },
        ),
        PermissionPreset::WorkspaceWrite | PermissionPreset::Auto => (
            policy.preset.name(),
            match risk {
                Risk::Read | Risk::Write | Risk::Session => return Decision::Allow,
                _ => true,
            },
        ),
    };
    let what = risk.describe();
    if verdict {
        Decision::Ask {
            reason: format!("Tool `{name}` requires approval for {what} under the {preset} preset"),
        }
    } else {
        Decision::Deny {
            reason: format!("Tool `{name}` is not allowed by the {preset} preset ({what})"),
        }
    }
}

pub struct PermissionPlugin {
    state: Key<StateCell<PermissionState>>,
    permission: Key<Permission>,
    config: Key<SessionConfig>,
    rules: Key<CommandRulesHost>,
    facts: Key<FileAccessFacts>,
    identity: Key<SessionIdentity>,
    platform: Key<HostPlatform>,
    timeline: Key<Timeline>,
    dispatcher: Key<Dispatcher>,
}
impl PermissionPlugin {
    pub fn new(names: &Names<'_>) -> Result<Self, Error> {
        Ok(Self {
            state: names.state_cell()?,
            permission: names.key()?,
            config: names.key()?,
            rules: names.key()?,
            facts: names.key()?,
            identity: names.key()?,
            platform: names.key()?,
            timeline: names.key()?,
            dispatcher: names.key()?,
        })
    }
}
/// Scans `command` with shell quote/escape awareness for redirection operators
/// (`<`, `>`, `>>`, `>&`, `<&`, `&>`, `>|`, etc. — excluding process
/// substitutions `<(` / `>(`), skips the single redirection target shell word
/// (even when it contains quoted separators, `$VAR`, or `{a,b}`), and yields
/// the remaining command tail up to the next unquoted command separator.
fn redir_tail_segments(command: &str) -> Vec<&str> {
    let mut tails = Vec::new();
    let bytes = command.as_bytes();
    let len = bytes.len();
    let mut i = 0;
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;
    while i < len {
        let b = bytes[i];
        if escaped {
            escaped = false;
            i += 1;
            continue;
        }
        if in_single {
            if b == b'\'' {
                in_single = false;
            }
            i += 1;
            continue;
        }
        if in_double {
            if b == b'\\' {
                escaped = true;
            } else if b == b'"' {
                in_double = false;
            }
            i += 1;
            continue;
        }
        match b {
            b'\\' => {
                escaped = true;
                i += 1;
            }
            b'\'' => {
                in_single = true;
                i += 1;
            }
            b'"' => {
                in_double = true;
                i += 1;
            }
            b'<' | b'>' => {
                // Consume the full redirection operator (e.g. `<<`, `>>`, `>&`, `<&`, `>|`, `<<<`).
                let mut op_end = i + 1;
                while op_end < len && matches!(bytes[op_end], b'<' | b'>' | b'&' | b'|') {
                    op_end += 1;
                }
                // Process substitution `<(` / `>(` is not a file redirection target.
                if op_end < len && bytes[op_end] == b'(' {
                    i = op_end + 1;
                    continue;
                }
                // Skip optional whitespace between redirection operator and target word.
                let mut target_start = op_end;
                while target_start < len && matches!(bytes[target_start], b' ' | b'\t') {
                    target_start += 1;
                }
                // Advance past one full shell word (honoring quotes and escapes).
                let target_end = scan_shell_word_end(command, target_start);
                if target_end > target_start {
                    // Find the end of the current command (up to the next unquoted command separator).
                    let tail_end = scan_command_tail_end(command, target_end);
                    let tail = command[target_end..tail_end].trim();
                    if !tail.is_empty() {
                        tails.push(tail);
                    }
                    i = target_end;
                } else {
                    i = op_end;
                }
            }
            _ => i += 1,
        }
    }
    tails
}

fn scan_shell_word_end(s: &str, start: usize) -> usize {
    let bytes = s.as_bytes();
    let len = bytes.len();
    let mut i = start;
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;
    while i < len {
        let b = bytes[i];
        if escaped {
            escaped = false;
            i += 1;
            continue;
        }
        if in_single {
            if b == b'\'' {
                in_single = false;
            }
            i += 1;
            continue;
        }
        if in_double {
            if b == b'\\' {
                escaped = true;
            } else if b == b'"' {
                in_double = false;
            }
            i += 1;
            continue;
        }
        match b {
            b'\\' => {
                escaped = true;
                i += 1;
            }
            b'\'' => {
                in_single = true;
                i += 1;
            }
            b'"' => {
                in_double = true;
                i += 1;
            }
            b' ' | b'\t' | b'\r' | b'\n' | b';' | b'|' | b'&' | b'(' | b')' | b'<' | b'>' => {
                break;
            }
            _ => i += 1,
        }
    }
    i
}

fn scan_command_tail_end(s: &str, start: usize) -> usize {
    let bytes = s.as_bytes();
    let len = bytes.len();
    let mut i = start;
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;
    while i < len {
        let b = bytes[i];
        if escaped {
            escaped = false;
            i += 1;
            continue;
        }
        if in_single {
            if b == b'\'' {
                in_single = false;
            }
            i += 1;
            continue;
        }
        if in_double {
            if b == b'\\' {
                escaped = true;
            } else if b == b'"' {
                in_double = false;
            }
            i += 1;
            continue;
        }
        match b {
            b'\\' => {
                escaped = true;
                i += 1;
            }
            b'\'' => {
                in_single = true;
                i += 1;
            }
            b'"' => {
                in_double = true;
                i += 1;
            }
            b'\r' | b'\n' | b';' | b'|' | b'&' | b'(' | b')' => break,
            _ => i += 1,
        }
    }
    i
}

impl DynPlugin for PermissionPlugin {
    fn name(&self) -> &str {
        "Permission"
    }
    fn injects(&self) -> Vec<TypeKey> {
        vec![
            self.config.erase(),
            self.rules.erase(),
            self.identity.erase(),
            self.timeline.erase(),
            self.dispatcher.erase(),
        ]
    }
    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        Box::pin(async move {
            let config = ctx.require_at(&self.config)?;
            let rules = ctx.require_at(&self.rules)?;
            let identity = ctx.require_at(&self.identity)?;
            let timeline = ctx.require_at(&self.timeline)?;
            let dispatcher = ctx.require_at(&self.dispatcher)?;
            let service = Arc::new(Permission {
                timeline,
                state: Arc::new(StateCell::new(PermissionState {
                    version: 0,
                    policy: config.permission_policy.clone(),
                })),
                rules,
                ctx: ctx.clone(),
                facts: self.facts.clone(),
                platform: self.platform.clone(),
                session_id: identity.session_id.clone(),
                cwd: PathBuf::from(&config.cwd),
                inner: Mutex::new(Inner::default()),
                advisors: Arc::new(Registrations::default()),
                reviewers: Arc::new(Registrations::default()),
            });
            let closing = service.clone();
            ctx.effect(move || async move {
                let mut inner = closing.inner.lock().unwrap();
                inner.closed = true;
                inner.waiters.clear();
                Ok(())
            })?;
            let rebuild = service.clone();
            let live = service.clone();
            dispatcher
                .consume(
                    ctx,
                    "Permission".into(),
                    ["permission/changed"].map(String::from).to_vec(),
                    Arc::new(move || {
                        let rebuild = rebuild.clone();
                        Box::pin(async move { rebuild.rebuild().await })
                    }),
                    Arc::new(move |event| {
                        let live = live.clone();
                        Box::pin(async move {
                            live.consume(&event);
                            Ok(())
                        })
                    }),
                )
                .await?;
            ctx.provide_at(self.state.clone(), service.state.clone())?;
            ctx.provide_at(self.permission.clone(), service)?;
            Ok(Effect::Done)
        })
    }
}
