import { computed, onBeforeUnmount, watch } from "vue"
import { useSessionState } from "../features/sidebar/session-state"
import { canChooseWorkspace, keepAwake } from "../desktop"
import type { SessionSummary } from "../rpc/protocol"
import { useChatStore } from "../stores/chat"
import { usePreferencesStore } from "../stores/preferences"
import { useSessionsStore } from "../stores/sessions"

const DEPTH = 16

/**
 * While a Session (or any collaboration member / Critic audit under an
 * unarchived leader) runs, the desktop app keeps the computer from idle-sleeping,
 * as Claude Code's "Keep computer awake while Claude works" does; one waiting
 * on the operator does not count.
 */
export function useKeepAwake(): void {
  if (!canChooseWorkspace) return
  const preferences = usePreferencesStore()
  const sessions = useSessionsStore()
  const chat = useChatStore()
  const stateOf = useSessionState()

  function topOf(session: SessionSummary): SessionSummary | undefined {
    let current = session
    for (let depth = 0; current.parentSessionId !== undefined; depth++) {
      const leader = sessions.byId.get(current.parentSessionId)
      if (leader === undefined || depth >= DEPTH) return undefined
      current = leader
    }
    return current
  }

  const active = computed(() => preferences.keepAwake && [...sessions.summaries, ...sessions.members].some((session) => {
    const top = topOf(session)
    if (top === undefined || top.archived === true) return false
    return stateOf(session) === "running" || chat.views[session.sessionId]?.criticActive !== undefined
  }))
  watch(active, (value) => keepAwake(value), { immediate: true })
  // A scheduled task's run shows only in the directory, which useBackgroundRuns reads meanwhile.
  onBeforeUnmount(() => keepAwake(false))
}
