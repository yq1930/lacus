import { computed, watch } from "vue"
import { useSessionState, type SessionState } from "../features/sidebar/session-state"
import { canChooseWorkspace, menuBarStatus, type MenuBarEntry } from "../desktop"
import type { SessionSummary } from "../rpc/protocol"
import { useChatStore } from "../stores/chat"
import { usePreferencesStore } from "../stores/preferences"
import { sessionName, useSessionsStore } from "../stores/sessions"

/** How far up a member's leaders are followed: a loop in bad data stops here. */
const DEPTH = 8

/**
 * The desktop app's menu bar item lists the Sessions waiting on the operator
 * and the ones running, most recently active first, as the sidebar marks
 * them. A member counts for its top-level leader, which is in progress while
 * any member works, as the sidebar lists only the leader.
 */
export function useMenuBar(): void {
  if (!canChooseWorkspace) return
  const preferences = usePreferencesStore()
  const sessions = useSessionsStore()
  const chat = useChatStore()
  const stateOf = useSessionState()

  /** What a waiting Session waits for, as its open lines tell; one this page has not opened counts approvals. */
  function waitsFor(session: SessionSummary): MenuBarEntry["waitsFor"] {
    const view = chat.views[session.sessionId]
    if (view === undefined) return (session.pendingApprovals ?? 0) > 0 ? "approval" : undefined
    if (view.approvals.length > 0) return "approval"
    if (view.questions.length > 0) return "question"
    return view.reviews.length > 0 ? "plan" : undefined
  }

  function topOf(session: SessionSummary): SessionSummary | undefined {
    let current = session
    for (let depth = 0; current.parentSessionId !== undefined; depth++) {
      const leader = sessions.byId.get(current.parentSessionId)
      if (leader === undefined || depth >= DEPTH) return undefined
      current = leader
    }
    return current
  }

  const status = computed(() => {
    const states = new Map<string, SessionState>()
    const waits = new Map<string, MenuBarEntry["waitsFor"]>()
    for (const session of [...sessions.summaries, ...sessions.members]) {
      const state = stateOf(session)
      if (state !== "waiting" && state !== "running") continue
      const top = topOf(session)
      if (top === undefined || top.archived === true || states.get(top.sessionId) === "waiting") continue
      states.set(top.sessionId, state)
      if (state === "waiting") waits.set(top.sessionId, waitsFor(session))
    }
    const listed = [...states.keys()].flatMap((id) => sessions.byId.get(id) ?? []).sort((left, right) => right.updatedAt - left.updatedAt)
    const entries = (state: SessionState): MenuBarEntry[] =>
      listed.filter((session) => states.get(session.sessionId) === state).map((session) => {
        const waiting = waits.get(session.sessionId)
        return { id: session.sessionId, title: sessionName(session), ...(waiting === undefined ? {} : { waitsFor: waiting }) }
      })
    return { shown: preferences.menuBar, waiting: entries("waiting"), running: entries("running") }
  })
  watch(() => JSON.stringify(status.value), () => {
    const { shown, waiting, running } = status.value
    menuBarStatus(shown, waiting, running)
  }, { immediate: true })
}
