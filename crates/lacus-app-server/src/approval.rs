//! RPC layer of branch approvals; the capability is
//! `lacus_agent_capabilities::approval`.
use crate::protocol::ApprovalDecision;
use lacus_agent_capabilities::approval::{Approval, ApprovalRespondError};
use lacus_agent_capabilities::methods::RpcError;
use lacus_agent_runtime::{AgentError, Session};
use lacus_agent_types::ApprovalRequestData;

/// `approval.respond` on the approval capability of `branch_id`.
pub(crate) async fn respond(
    session: &Session,
    branch_id: &str,
    approval_id: &str,
    decision: ApprovalDecision,
) -> Result<(), RpcError> {
    let approval = session
        .service::<Approval>(branch_id)
        .map_err(|error| match error {
            AgentError::UnknownBranch(_) => RpcError::invalid("Approval branch does not exist"),
            AgentError::BranchEnded(_) => RpcError::invalid("Approval branch has ended"),
            error => RpcError::from(error),
        })?;
    approval
        .respond(approval_id, decision)
        .await
        .map_err(|error| match error {
            ApprovalRespondError::Unknown | ApprovalRespondError::Cancelled => {
                RpcError::invalid(error.to_string())
            }
            ApprovalRespondError::Closed => RpcError::closed(),
        })
}

/// How many approvals wait on the operator across `session`'s branches;
/// none when nothing waits.
pub(crate) fn pending(session: &Session) -> Option<usize> {
    let mut count = 0;
    replay(session, |_, _| count += 1);
    (count > 0).then_some(count)
}

/// Replays the pending requests of every branch under each branch's
/// Approval lock; see `Approval::replay` for the ordering it guarantees.
pub(crate) fn replay(session: &Session, mut notify: impl FnMut(&str, &ApprovalRequestData)) {
    for branch in session.branches() {
        if let Ok(approval) = session.service::<Approval>(&branch.id) {
            approval.replay(|request| notify(&branch.id, request));
        }
    }
}
