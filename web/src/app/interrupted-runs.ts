import { computed, watch } from "vue"
import { useI18n } from "vue-i18n"
import { canChooseWorkspace, quitGuard } from "../desktop"
import { interruptCause } from "../projection"
import { MAIN_BRANCH, type SessionEvent, type SessionSummary } from "../rpc/protocol"
import { readHistory } from "../rpc/read"
import { useChatStore } from "../stores/chat"
import { useConnectionStore } from "../stores/connection"
import { sessionName, useSessionsStore } from "../stores/sessions"
import { useToastStore } from "../stores/toast"

/** The Sessions this page last saw running, kept across a quit so the next start can tell which it cut off. */
const RUNNING_KEY = "lacus.runningSessions"
/** When a page last looked: two windows starting together look once. */
const CLAIM_KEY = "lacus.runningSessions.checked"
const CLAIM_MS = 15_000
/** Looked into after a start, at most: a Session past these still offers "Continue" when opened. */
const MOST = 8

function read(): string[] {
  try {
    const value: unknown = JSON.parse(localStorage.getItem(RUNNING_KEY) ?? "[]")
    return Array.isArray(value) ? value.filter((id): id is string => typeof id === "string") : []
  } catch {
    return []
  }
}

function write(ids: readonly string[]): void {
  try {
    if (ids.length === 0) localStorage.removeItem(RUNNING_KEY)
    else localStorage.setItem(RUNNING_KEY, JSON.stringify(ids))
  } catch {
    // Storage full or off: the next start just offers nothing.
  }
}

/** Takes the look for this page unless another window took it a moment ago. */
function claim(): boolean {
  try {
    const last = Number(localStorage.getItem(CLAIM_KEY) ?? 0)
    if (Date.now() - last < CLAIM_MS) return false
    localStorage.setItem(CLAIM_KEY, String(Date.now()))
  } catch {
    // Without storage this page looks on its own.
  }
  return true
}

/** The `turn/end` of the line's latest turn, when the service cut it off and nothing ran after it. */
function interruptedEnd(events: readonly SessionEvent[]): number | undefined {
  for (let index = events.length - 1; index >= 0; index--) {
    const content = events[index]!.content
    if (content.kind === "turn-start") return undefined
    if (content.kind === "turn-end") return interruptCause(content) === undefined ? undefined : events[index]!.sequence
  }
  return undefined
}

/**
 * Quitting Lacus stops its service, and with it the turns of the Sessions that
 * run. The desktop app asks first while any does; after a start, or a
 * reconnect to a service that started again, the Sessions it cut off are
 * offered in one toast to continue together. Each one's transcript also
 * offers "Continue" where it stopped.
 */
export function useInterruptedRuns(): void {
  const sessions = useSessionsStore()
  const connection = useConnectionStore()
  const chat = useChatStore()
  const toast = useToastStore()
  const { t } = useI18n()

  const running = computed(() => sessions.summaries.filter((session) => session.running && session.archived !== true).map((session) => session.sessionId))
  if (canChooseWorkspace) watch(() => running.value.length, (count) => quitGuard(count), { immediate: true })

  /** What the page saw running before this start, or before the connection dropped. */
  let before = read()
  let written = before
  let wasConnected = false

  async function latestEnd(sessionId: string): Promise<number | undefined> {
    const page = await connection.client.call("session.history", { sessionId, branchId: MAIN_BRANCH, latestTurn: true }, readHistory)
    return interruptedEnd(page.events)
  }

  async function look(ids: readonly string[]): Promise<void> {
    const found: Array<{ session: SessionSummary; end: number }> = []
    for (const id of ids.slice(0, MOST)) {
      const session = sessions.byId.get(id)
      if (session === undefined || session.archived === true || session.parentSessionId !== undefined) continue
      const end = await latestEnd(id).catch(() => undefined)
      if (end !== undefined) found.push({ session, end })
    }
    if (found.length === 0) return
    const names = found.map(({ session }) => sessionName(session))
    toast.push({
      tone: "info",
      title: t("interrupted.title", { count: found.length }, found.length),
      description: names.slice(0, 3).join(t("interrupted.separator")) + (names.length > 3 ? t("interrupted.more", { count: names.length - 3 }) : ""),
      sticky: true,
      action: { label: t(found.length === 1 ? "interrupted.continueOne" : "interrupted.continueAll"), run: () => carryOn(found) },
    })
  }

  /** Continues each one still where the quit left it: one carried on meanwhile is not run twice. */
  async function carryOn(found: ReadonlyArray<{ session: SessionSummary; end: number }>): Promise<void> {
    let continued = 0
    for (const { session, end } of found) {
      try {
        if (await latestEnd(session.sessionId) !== end) continue
        await chat.retry(session.sessionId, MAIN_BRANCH)
        continued++
      } catch {
        toast.push({ tone: "danger", title: t("interrupted.failed", { name: sessionName(session) }) })
      }
    }
    if (continued > 0) toast.push({ tone: "success", title: t("interrupted.continued", { count: continued }, continued) })
  }

  watch([() => connection.phase, () => sessions.loaded, running], ([phase, loaded, ids]) => {
    if (phase !== "connected") {
      // A reconnect may find a service that started again: look at what ran before the drop.
      if (wasConnected) before = written
      wasConnected = false
      return
    }
    wasConnected = true
    if (!loaded) return
    if (before.length > 0) {
      const pending = before
      before = []
      if (claim()) void look(pending)
    }
    if (ids.length !== written.length || ids.some((id, index) => id !== written[index])) {
      written = ids
      write(ids)
    }
  }, { immediate: true })
}
