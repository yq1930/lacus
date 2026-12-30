import { onBeforeUnmount, reactive, watch } from "vue"
import type { TimelineRow } from "../projection"
import { MAIN_BRANCH } from "../rpc/protocol"
import { useChatStore, type SessionView } from "../stores/chat"
import { useConnectionStore } from "../stores/connection"
import { classifyError, isAutoRecoverableError, type ErrorKind } from "../features/session/transcript/error-classify"

export type AutoRecoveryState = {
  sessionId: string
  branchId: string
  turnEnd: number
  kind: "retry" | "compact-and-retry"
  attempt: number
  maxAttempts: number
  remainingSec: number
  running: boolean
  reason: ErrorKind | "interrupted"
}

const CLAIM_PREFIX = "lacus.autoRecover.claim:"
const CLAIM_TTL_MS = 75_000
const MAX_TRACKED_KEYS = 400

const DELAYS_BY_REASON: Record<ErrorKind | "interrupted", readonly number[]> = {
  "stream-interrupted": [3, 10, 25],
  network: [3, 10, 25],
  overloaded: [5, 15, 35],
  "rate-limit": [15, 35, 60],
  "empty-reply": [2, 6],
  "context-limit": [2],
  interrupted: [2],
  auth: [],
  generic: [],
}

type PendingJob = {
  state: AutoRecoveryState
  timer?: ReturnType<typeof setInterval>
  fireAt: number
}

/** Reactive map of active auto-recovery countdowns keyed by `${sessionId}:${branchId}`. */
const pending = reactive<Record<string, AutoRecoveryState | undefined>>({})
const jobs = new Map<string, PendingJob>()
const attemptsByBranch = new Map<string, number>()
const baselineTurnEnd = new Map<string, number>()
const lastCompletedTurn = new Map<string, string>()
const wasRunningByBranch = new Set<string>()
const selfTriggeredBranches = new Set<string>()
const cancelledTurnEnds = new Set<string>()
const handledTurnEnds = new Set<string>()

function branchKey(sessionId: string, branchId: string): string {
  return `${sessionId}\0${branchId}`
}

function sessionOfBranchKey(key: string): string {
  const sep = key.indexOf("\0")
  return sep === -1 ? key : key.slice(0, sep)
}

function turnKey(sessionId: string, branchId: string, turnEnd: number): string {
  return `${sessionId}:${branchId}:${turnEnd}`
}

function rememberBounded(set: Set<string>, value: string): void {
  set.add(value)
  if (set.size > MAX_TRACKED_KEYS) {
    const first = set.values().next().value
    if (first !== undefined) set.delete(first)
  }
}

function setBounded<K, V>(map: Map<K, V>, key: K, value: V): void {
  if (map.has(key)) map.delete(key)
  map.set(key, value)
  if (map.size > MAX_TRACKED_KEYS) {
    const first = map.keys().next().value
    if (first !== undefined) map.delete(first)
  }
}

function pruneExpiredClaims(now = Date.now()): void {
  try {
    const expired: string[] = []
    for (let i = 0; i < localStorage.length; i++) {
      const storageKey = localStorage.key(i)
      if (storageKey === null || !storageKey.startsWith(CLAIM_PREFIX)) continue
      const ts = Number(localStorage.getItem(storageKey) ?? 0)
      if (!(ts > 0) || now - ts >= CLAIM_TTL_MS) expired.push(storageKey)
    }
    for (const storageKey of expired) localStorage.removeItem(storageKey)
  } catch {
    // Ignore storage iteration/removal failures.
  }
}

/** Prevents two open Lacus windows from firing duplicate retries for the same turn end. */
function claimCrossWindow(key: string): boolean {
  try {
    const storageKey = `${CLAIM_PREFIX}${key}`
    const now = Date.now()
    pruneExpiredClaims(now)
    const existing = Number(localStorage.getItem(storageKey) ?? 0)
    if (existing > 0 && now - existing < CLAIM_TTL_MS) return false
    localStorage.setItem(storageKey, String(now))
    return true
  } catch {
    return true
  }
}

function releaseCrossWindowClaim(tKey: string): void {
  try {
    localStorage.removeItem(`${CLAIM_PREFIX}${tKey}`)
  } catch {
    // Ignore storage removal failures.
  }
}

function stopJob(key: string): void {
  const job = jobs.get(key)
  if (job?.timer !== undefined) clearInterval(job.timer)
  jobs.delete(key)
  delete pending[key]
}

/** Live auto-recovery countdown state for a specific session branch, if scheduled. */
export function autoRecoveryFor(sessionId: string, branchId: string = MAIN_BRANCH): AutoRecoveryState | undefined {
  return pending[branchKey(sessionId, branchId)]
}

/** Whether auto-recovery is actively scheduled or recently claimed this turn end across windows. */
export function hasAutoRecoveryClaim(sessionId: string, branchId: string, turnEnd: number): boolean {
  const key = branchKey(sessionId, branchId)
  const active = pending[key]
  if (active !== undefined && active.turnEnd === turnEnd) return true
  const tKey = turnKey(sessionId, branchId, turnEnd)
  if (handledTurnEnds.has(tKey)) return true
  try {
    const existing = Number(localStorage.getItem(`${CLAIM_PREFIX}${tKey}`) ?? 0)
    return existing > 0 && Date.now() - existing < CLAIM_TTL_MS
  } catch {
    return false
  }
}

/** Cancels a pending auto-recovery countdown and prevents re-arming for the same failed turn. */
export function cancelAutoRecovery(sessionId: string, branchId: string = MAIN_BRANCH): void {
  const key = branchKey(sessionId, branchId)
  const current = pending[key]
  if (current !== undefined) {
    rememberBounded(cancelledTurnEnds, turnKey(sessionId, branchId, current.turnEnd))
  }
  selfTriggeredBranches.delete(key)
  stopJob(key)
}

/** Clears a pending countdown when the user manually clicks Retry or submits a new message. */
export function clearAutoRecovery(sessionId: string, branchId: string = MAIN_BRANCH): void {
  const key = branchKey(sessionId, branchId)
  let turnEnd = pending[key]?.turnEnd
  if (turnEnd === undefined) {
    try {
      const view = useChatStore().views[sessionId]
      turnEnd = branchId === MAIN_BRANCH ? view?.lastTurnEnd : view?.branches[branchId]?.lastTurnEnd
    } catch {
      // Pinia may not be active in isolated unit tests.
    }
  }
  if (turnEnd !== undefined) {
    rememberBounded(cancelledTurnEnds, turnKey(sessionId, branchId, turnEnd))
    setBounded(baselineTurnEnd, key, Math.max(baselineTurnEnd.get(key) ?? 0, turnEnd))
  }
  selfTriggeredBranches.delete(key)
  stopJob(key)
  attemptsByBranch.delete(key)
}

function latestRecoverableRow(
  rows: readonly TimelineRow[],
  turnEnd: number,
): Extract<TimelineRow, { kind: "error" | "interrupted" }> | undefined {
  for (let i = rows.length - 1; i >= 0; i--) {
    const row = rows[i]!
    if (row.kind === "error" && row.turnEnd === turnEnd) return row
    if (row.kind === "interrupted" && row.turnEnd === turnEnd) return row
  }
  return undefined
}

function hasPendingPrompts(view: SessionView, branchId: string): boolean {
  return view.approvals.some((a) => a.branchId === branchId)
    || view.questions.some((q) => q.branchId === branchId)
    || view.reviews.some((r) => r.branchId === branchId)
}

/**
 * Watches open sessions for live recoverable failures (stream/body decoding
 * drops, network/timeout resets, 5xx overload, 429 rate-limit, empty reply,
 * context-limit overflow, or daemon restart interruptions) and automatically
 * runs bounded backoff retry (or compact + retry for context limits) so the
 * user does not need to manually click the Retry button.
 */
export function useAutoRecoverErrors(): void {
  const chat = useChatStore()
  const connection = useConnectionStore()
  let unmounted = false

  function evaluateBranch(
    view: SessionView,
    branchId: string,
    rows: readonly TimelineRow[],
    running: boolean,
    stopping: boolean,
    lastTurnEnd: number | undefined,
    isLiveFailureSignal: boolean,
  ): void {
    const key = branchKey(view.sessionId, branchId)
    if (view.status === "ready" && !baselineTurnEnd.has(key) && (running || lastTurnEnd === undefined)) {
      // Brand-new session, freshly created branch, or a branch first observed
      // while a live turn is already in progress: anchor baseline at the
      // current finished turn (or 0) so the active turn can auto-recover if
      // it fails or is interrupted by a daemon restart.
      setBounded(baselineTurnEnd, key, lastTurnEnd ?? 0)
    }
    const wasRunning = wasRunningByBranch.has(key)
    if (running) wasRunningByBranch.add(key)
    else wasRunningByBranch.delete(key)
    if (running || stopping) {
      const active = jobs.get(key)
      // Do not cancel our own in-flight compact-and-retry job when `compact()`
      // briefly flips the session's running flag before `retry()` starts.
      if (active?.state.running !== true) stopJob(key)
      // A fresh run started by the user (not our own auto-recovery) gets a clean
      // retry budget if it later hits a transient error.
      if (running && !wasRunning && active?.state.running !== true && !selfTriggeredBranches.delete(key)) {
        attemptsByBranch.delete(key)
      }
      return
    }
    if (connection.phase !== "connected" || view.status !== "ready" || lastTurnEnd === undefined) {
      stopJob(key)
      return
    }
    if (!baselineTurnEnd.has(key)) {
      // First time observing this ready branch: record its existing turnEnd as
      // baseline so stale historical errors from past days are never auto-re-run,
      // unless `chat.ts` already marked a live failure on this attached tab.
      setBounded(baselineTurnEnd, key, isLiveFailureSignal ? Math.max(0, lastTurnEnd - 1) : lastTurnEnd)
    }
    if (hasPendingPrompts(view, branchId)) {
      stopJob(key)
      return
    }
    const baseline = baselineTurnEnd.get(key) ?? lastTurnEnd
    if (lastTurnEnd <= baseline) return

    const tKey = turnKey(view.sessionId, branchId, lastTurnEnd)
    if (cancelledTurnEnds.has(tKey) || handledTurnEnds.has(tKey)) return

    const existing = jobs.get(key)
    if (existing !== undefined && existing.state.turnEnd === lastTurnEnd) return
    if (existing !== undefined) stopJob(key)
    // A newer turn end means any earlier auto-triggered retry has finished, even
    // if its running state was never observed; a later user run must reset cleanly.
    selfTriggeredBranches.delete(key)

    const row = latestRecoverableRow(rows, lastTurnEnd)
    if (row === undefined) {
      // Turn ended without a recoverable error row (e.g. normal completion or user stop):
      // advance baseline and reset consecutive auto-recovery attempts.
      setBounded(baselineTurnEnd, key, lastTurnEnd)
      attemptsByBranch.delete(key)
      return
    }

    let reason: ErrorKind | "interrupted"
    let kind: "retry" | "compact-and-retry" = "retry"
    if (row.kind === "interrupted") {
      if (row.cause !== "restart") return
      reason = "interrupted"
    } else {
      const classified = classifyError(row.text)
      if (!isAutoRecoverableError(classified)) {
        setBounded(baselineTurnEnd, key, lastTurnEnd)
        return
      }
      if (classified.kind === "context-limit") {
        const canCompact = branchId === MAIN_BRANCH && view.methods.includes("session.context.compact")
        if (!canCompact) return
        kind = "compact-and-retry"
      }
      reason = classified.kind
    }

    const schedule = DELAYS_BY_REASON[reason]
    const prevAttempts = attemptsByBranch.get(key) ?? 0
    if (schedule.length === 0 || prevAttempts >= schedule.length) {
      setBounded(baselineTurnEnd, key, lastTurnEnd)
      return
    }

    const delaySec = schedule[prevAttempts]!
    const state: AutoRecoveryState = reactive({
      sessionId: view.sessionId,
      branchId,
      turnEnd: lastTurnEnd,
      kind,
      attempt: prevAttempts + 1,
      maxAttempts: schedule.length,
      remainingSec: delaySec,
      running: false,
      reason,
    })
    const job: PendingJob = {
      state,
      fireAt: Date.now() + delaySec * 1000,
    }
    pending[key] = state
    jobs.set(key, job)

    const execute = async (): Promise<void> => {
      if (unmounted || jobs.get(key) !== job) return
      if (job.timer !== undefined) {
        clearInterval(job.timer)
        job.timer = undefined
      }
      const liveView = chat.views[view.sessionId]
      const liveBranch = branchId === MAIN_BRANCH ? undefined : liveView?.branches[branchId]
      const liveRunning = branchId === MAIN_BRANCH ? (liveView?.running ?? true) : (liveBranch?.running ?? true)
      const liveStopping = branchId === MAIN_BRANCH ? (liveView?.stopping ?? false) : (liveBranch?.stopping ?? false)
      const liveLastEnd = branchId === MAIN_BRANCH ? liveView?.lastTurnEnd : liveBranch?.lastTurnEnd
      if (
        connection.phase !== "connected"
        || liveView === undefined
        || liveView.status !== "ready"
        || liveRunning
        || liveStopping
        || liveLastEnd !== lastTurnEnd
        || hasPendingPrompts(liveView, branchId)
        || cancelledTurnEnds.has(tKey)
      ) {
        stopJob(key)
        return
      }
      rememberBounded(handledTurnEnds, tKey)
      if (!claimCrossWindow(tKey)) {
        setBounded(baselineTurnEnd, key, lastTurnEnd)
        stopJob(key)
        return
      }
      state.running = true
      state.remainingSec = 0
      setBounded(attemptsByBranch, key, prevAttempts + 1)
      selfTriggeredBranches.add(key)
      let failed = false
      try {
        if (kind === "compact-and-retry") {
          const compactResult = await chat.compact(view.sessionId)
          if (unmounted || jobs.get(key) !== job || cancelledTurnEnds.has(tKey)) {
            selfTriggeredBranches.delete(key)
            handledTurnEnds.delete(tKey)
            releaseCrossWindowClaim(tKey)
            return
          }
          if (compactResult.status !== "completed") {
            selfTriggeredBranches.delete(key)
            setBounded(baselineTurnEnd, key, lastTurnEnd)
            return
          }
          // Re-arm after compact so retry's own running edge keeps the attempt count.
          selfTriggeredBranches.add(key)
        }
        await chat.retry(view.sessionId, branchId)
        setBounded(baselineTurnEnd, key, lastTurnEnd)
      } catch {
        selfTriggeredBranches.delete(key)
        handledTurnEnds.delete(tKey)
        releaseCrossWindowClaim(tKey)
        if (prevAttempts + 1 < schedule.length) {
          failed = true
        } else {
          // Quota exhausted on the final attempt: advance baseline so a later
          // manual `/compact` does not reset attempts and re-fire this turn.
          setBounded(baselineTurnEnd, key, lastTurnEnd)
        }
      } finally {
        if (jobs.get(key) === job) stopJob(key)
        if (failed && !unmounted) {
          queueMicrotask(() => {
            if (!unmounted) scanAll()
          })
        }
      }
    }

    job.timer = setInterval(() => {
      if (unmounted || jobs.get(key) !== job) {
        if (job.timer !== undefined) clearInterval(job.timer)
        return
      }
      const left = Math.ceil((job.fireAt - Date.now()) / 1000)
      if (left <= 0) {
        void execute()
      } else {
        state.remainingSec = left
      }
    }, 500)
  }

  function scanAll(): void {
    if (unmounted) return
    const openSessions = new Set(Object.keys(chat.views))
    for (const key of [...jobs.keys()]) {
      if (!openSessions.has(sessionOfBranchKey(key))) stopJob(key)
    }
    for (const map of [attemptsByBranch, baselineTurnEnd] as const) {
      for (const key of [...map.keys()]) {
        if (!openSessions.has(sessionOfBranchKey(key)) && !jobs.has(key)) map.delete(key)
      }
    }
    for (const set of [wasRunningByBranch, selfTriggeredBranches] as const) {
      for (const key of [...set]) {
        if (!openSessions.has(sessionOfBranchKey(key)) && !jobs.has(key)) set.delete(key)
      }
    }
    for (const sessionId of [...lastCompletedTurn.keys()]) {
      if (!openSessions.has(sessionId)) lastCompletedTurn.delete(sessionId)
    }
    for (const view of Object.values(chat.views)) {
      if (view === undefined) continue
      if (view.status !== "ready") {
        const prefix = `${view.sessionId}\0`
        for (const key of [...jobs.keys()]) {
          if (key.startsWith(prefix)) stopJob(key)
        }
        continue
      }
      const completed = view.completedTurn
      if (completed !== undefined && lastCompletedTurn.get(view.sessionId) !== completed) {
        setBounded(lastCompletedTurn, view.sessionId, completed)
        attemptsByBranch.delete(branchKey(view.sessionId, MAIN_BRANCH))
      }
      evaluateBranch(
        view,
        MAIN_BRANCH,
        view.structuralRows,
        view.running,
        view.stopping,
        view.lastTurnEnd,
        view.failedTurn !== undefined,
      )
      for (const [branchId, branch] of Object.entries(view.branches)) {
        if (branch.status !== "ready") {
          stopJob(branchKey(view.sessionId, branchId))
          continue
        }
        evaluateBranch(
          view,
          branchId,
          branch.rows,
          branch.running,
          branch.stopping,
          branch.lastTurnEnd,
          false,
        )
      }
    }
  }

  pruneExpiredClaims()

  watch(
    () => [
      connection.phase,
      Object.values(chat.views).map((v) => v === undefined ? "" : [
        v.sessionId,
        v.status,
        v.running,
        v.stopping,
        v.lastTurnEnd,
        v.completedTurn,
        v.failedTurn?.turnId,
        v.approvals.length,
        v.questions.length,
        v.reviews.length,
        Object.entries(v.branches).map(([id, b]) => `${id}:${b.status}:${b.running}:${b.stopping}:${b.lastTurnEnd}`).join(","),
      ].join("|")),
    ],
    () => { scanAll() },
    { immediate: true },
  )

  onBeforeUnmount(() => {
    unmounted = true
    for (const key of [...jobs.keys()]) stopJob(key)
  })
}
