import { computed, onBeforeUnmount, watch } from "vue"
import { useI18n } from "vue-i18n"
import { canChooseWorkspace, quitGuard, remoteHost } from "../desktop"
import { interruptCause } from "../projection"
import { MAIN_BRANCH, type SessionEvent, type SessionSummary } from "../rpc/protocol"
import { readHistory } from "../rpc/read"
import { useChatStore } from "../stores/chat"
import { useConnectionStore } from "../stores/connection"
import { sessionName, useSessionsStore } from "../stores/sessions"
import { useToastStore } from "../stores/toast"
import { hasAutoRecoveryClaim } from "./auto-recover"

/** The interruptions offered already, each as its Session and the sequence of its `turn/end`: one is offered once. */
const OFFERED_KEY = "lacus.interruptedRuns.offered"
const KEEP = 200
/**
 * When a page last looked: two windows starting together look once, and a look
 * asks only about the Sessions worked on since the one before, as a Session cut
 * off by a quit or a crash was.
 */
const CLAIM_KEY = "lacus.interruptedRuns.checked"
const CLAIM_MS = 15_000
/** How long before the last look a Session's latest event may count, for a service whose clock runs behind the page's. */
const SKEW_MS = 5 * 60 * 1000
/** The first look asks about the Sessions worked on in this long. */
const RECENT_MS = 7 * 24 * 60 * 60 * 1000
/** Looked into at most, the latest worked on first: a Session past these still offers "Continue" when opened. */
const MOST = 8
/** What the page kept before it asked the service: the Sessions it saw running, and when it last looked. */
const LEGACY_KEYS = ["lacus.runningSessions", "lacus.runningSessions.checked"]

function readOffered(): string[] {
  try {
    const value: unknown = JSON.parse(localStorage.getItem(OFFERED_KEY) ?? "[]")
    return Array.isArray(value) ? value.filter((key): key is string => typeof key === "string") : []
  } catch {
    return []
  }
}

function writeOffered(keys: readonly string[]): void {
  try {
    localStorage.setItem(OFFERED_KEY, JSON.stringify(keys.slice(-KEEP)))
  } catch {
    // Storage full or off: a later look may offer the same ones again.
  }
}

/**
 * Takes the look for this page unless another window took it a moment ago:
 * resolves to the time from which a Session's latest event counts.
 */
function claim(): number | undefined {
  const now = Date.now()
  try {
    const last = Number(localStorage.getItem(CLAIM_KEY) ?? 0)
    if (now - last < CLAIM_MS) return undefined
    localStorage.setItem(CLAIM_KEY, String(now))
    for (const key of LEGACY_KEYS) localStorage.removeItem(key)
    return last > 0 ? last - SKEW_MS : now - RECENT_MS
  } catch {
    // Without storage this page looks on its own, at the Sessions worked on lately.
    return now - RECENT_MS
  }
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
 * reconnect to a service that may have started again, the Sessions it cut off
 * are offered in one toast to continue together. Each one's transcript also
 * offers "Continue" where it stopped.
 *
 * The service is asked how the latest turns ended rather than this page
 * remembering what ran: quitting ends the turns while the page still listens,
 * and a crash leaves them to be found when the Session loads.
 */
export function useInterruptedRuns(): void {
  const sessions = useSessionsStore()
  const connection = useConnectionStore()
  const chat = useChatStore()
  const toast = useToastStore()
  const { t } = useI18n()

  const DEPTH = 16
  function topOf(session: SessionSummary): SessionSummary | undefined {
    let current = session
    for (let depth = 0; current.parentSessionId !== undefined; depth++) {
      const leader = sessions.byId.get(current.parentSessionId)
      if (leader === undefined || depth >= DEPTH) return undefined
      current = leader
    }
    return current
  }

  const running = computed(() => {
    const active = new Set<string>()
    for (const session of [...sessions.summaries, ...sessions.members]) {
      const busy = session.running || chat.views[session.sessionId]?.criticActive !== undefined
      if (!busy) continue
      const top = topOf(session)
      if (top !== undefined && top.archived !== true) active.add(top.sessionId)
    }
    return active.size
  })
  if (canChooseWorkspace || remoteHost !== undefined) watch(running, (count) => quitGuard(count), { immediate: true })
  let unmounted = false

  async function latestEnd(sessionId: string): Promise<number | undefined> {
    const page = await connection.client.call("session.history", { sessionId, branchId: MAIN_BRANCH, latestTurn: true }, readHistory)
    return interruptedEnd(page.events)
  }

  /** Offers the Sessions worked on since `since` whose latest turn the service cut off, the ones not offered before. */
  async function look(since: number): Promise<void> {
    // After a reconnect the list may still show running what the service stopped.
    await sessions.refresh().catch(() => undefined)
    if (unmounted) return
    const offered = readOffered()
    const recent = sessions.summaries
      .filter((session) => session.archived !== true && !session.running && session.updatedAt > since)
      .sort((left, right) => right.updatedAt - left.updatedAt)
      .slice(0, MOST)
    const found: Array<{ session: SessionSummary; end: number }> = []
    for (const session of recent) {
      if (unmounted) return
      const end = await latestEnd(session.sessionId).catch(() => undefined)
      if (unmounted) return
      if (end !== undefined && !offered.includes(`${session.sessionId}:${end}`) && !hasAutoRecoveryClaim(session.sessionId, MAIN_BRANCH, end)) {
        found.push({ session, end })
      }
    }
    if (unmounted || found.length === 0) return
    writeOffered([...offered, ...found.map(({ session, end }) => `${session.sessionId}:${end}`)])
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
        if (hasAutoRecoveryClaim(session.sessionId, MAIN_BRANCH, end)) continue
        if (await latestEnd(session.sessionId) !== end) continue
        await chat.retry(session.sessionId, MAIN_BRANCH)
        continued++
      } catch {
        toast.push({ tone: "danger", title: t("interrupted.failed", { name: sessionName(session) }) })
      }
    }
    if (continued > 0) toast.push({ tone: "success", title: t("interrupted.continued", { count: continued }, continued) })
  }

  /** Each connection looks once: a reconnect may find a service that started again. */
  let looked = false
  watch([() => connection.phase, () => sessions.loaded], ([phase, loaded]) => {
    if (phase !== "connected") {
      looked = false
      return
    }
    if (!loaded || looked) return
    looked = true
    const since = claim()
    if (since !== undefined) void look(since)
  }, { immediate: true })

  onBeforeUnmount(() => {
    unmounted = true
    if (canChooseWorkspace || remoteHost !== undefined) quitGuard(0)
  })
}
