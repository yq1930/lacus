import { onBeforeUnmount, watch } from "vue"
import { canChooseWorkspace } from "../desktop"
import { useChatStore } from "../stores/chat"
import { useConnectionStore } from "../stores/connection"
import { usePreferencesStore } from "../stores/preferences"
import { useSessionsStore } from "../stores/sessions"
import { useUiStore } from "../stores/ui"

/** The directory has no change notification: it is read this often while the page is in view, the computer is kept awake or the menu bar item lists the Sessions. */
const DIRECTORY_MS = 60_000

/**
 * Runs this page did not watch, a scheduled task's or one from another window,
 * show only in the directory: each read leaves unread the Sessions that worked
 * since the one before, as a run that ends in an attached Session does.
 */
export function useBackgroundRuns(): void {
  const sessions = useSessionsStore()
  const chat = useChatStore()
  const ui = useUiStore()
  const connection = useConnectionStore()
  const preferences = usePreferencesStore()
  let read = false
  watch(() => sessions.summaries, (current, previous) => {
    if (!read) {
      read = sessions.loaded
      return
    }
    const before = new Map(previous.map((session) => [session.sessionId, session]))
    // A Session new to the list counts only for work after everything the last read showed: not one unarchived.
    const seen = previous.reduce((latest, session) => Math.max(latest, session.updatedAt), 0)
    for (const session of current) {
      // An attached Session reports its own runs.
      if (session.running || chat.views[session.sessionId] !== undefined) continue
      const last = before.get(session.sessionId)
      if (last === undefined ? session.updatedAt > seen : last.running || session.updatedAt > last.updatedAt) ui.markUnread(session.sessionId)
    }
  })
  const timer = setInterval(() => {
    const watched = document.visibilityState === "visible" || (canChooseWorkspace && (preferences.keepAwake || preferences.menuBar))
    if (watched && connection.phase === "connected") void sessions.refresh()
  }, DIRECTORY_MS)
  onBeforeUnmount(() => clearInterval(timer))
}
