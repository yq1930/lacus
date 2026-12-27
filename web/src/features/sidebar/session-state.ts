import { useChatStore } from "../../stores/chat"
import { useUiStore } from "../../stores/ui"
import type { SessionSummary } from "../../rpc/protocol"

export type SessionState = "waiting" | "running" | "failed" | "unread" | "idle"

/**
 * How a Session reads in the sidebar. It waits on the operator while a line
 * holds an approval, a question or a plan review; a Session this page has not
 * opened, such as a scheduled run, waits while the directory counts an
 * approval for it. A run that ended while another page was shown leaves it
 * unread.
 */
export function useSessionState(): (session: SessionSummary) => SessionState {
  const chat = useChatStore()
  const ui = useUiStore()
  return (session) => {
    const view = chat.views[session.sessionId]
    const loadedWaiting = view !== undefined && (view.approvals.length > 0 || view.questions.length > 0 || view.reviews.length > 0)
    const waiting = loadedWaiting || ((view === undefined || view.status !== "ready") && (session.pendingApprovals ?? 0) > 0)
    if (waiting) return "waiting"
    if (session.running) return "running"
    if (view?.failedTurn !== undefined) return "failed"
    return ui.unread.includes(session.sessionId) ? "unread" : "idle"
  }
}
