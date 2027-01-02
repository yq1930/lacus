import { onScopeDispose, shallowReactive } from "vue"
import { defineStore } from "pinia"
import { Projection, type BackgroundTask, type MemberTask, type TimelineRow, type TranscriptRows } from "../projection"
import { Lines, type LineView } from "../lines"
import { ConnectionLost, RequestTimeout, RpcError } from "../rpc/client"
import type { Goal } from "../goal"
import type { Loop } from "../repeat"
import type { TokenTarget } from "../budget"
import { canChooseWorkspace as inDesktopShell, notifyDesktop, soloWindow } from "../desktop"
import { translate, type TranslationKey } from "../i18n"
import { MAIN_BRANCH, type ApprovalRequest, type AutoReview, type ContextUsage, type CriticProgress, type LastAuditOutcome, type ModelId, type ModelProgress, type ModelRetry, type Notification, type PendingPlan, type PendingQuestion, type PermissionPolicy, type QueuedInput, type SessionEvent, type SuggestionOffer, type TodoItem, type UsageReport, type UsageTotals } from "../rpc/protocol"
import { ProtocolError, readAck, readHistory } from "../rpc/read"
import { removeApproval, sessionCalls } from "./session-calls"
import { useConnectionStore } from "./connection"
import { usePanesStore } from "./panes"
import { usePreferencesStore } from "./preferences"
import { useSessionsStore } from "./sessions"
import { useToastStore } from "./toast"
import { useUiStore } from "./ui"

/** What a permission change did: written, already in place, or refused because `main` changed first. */
export type PermissionOutcome = "updated" | "unchanged" | "conflict"

export type SessionTask = BackgroundTask & { branchId: string }
export type SessionMember = MemberTask & { branchId: string }

/** One line's transcript and history state. */
export type BranchView = {
  rows: readonly TimelineRow[]
  running: boolean
  stopping: boolean
  status: "loading" | "ready" | "failed"
  error: string
  lastTurnEnd: number | undefined
  /** When the line's turn under way started. */
  turnStartedAt: number | undefined
  /** The pause before the line's model request tries again. */
  retry: ModelRetry | undefined
}

/** A turn that failed live: its error and the model main was on. */
export type FailedTurn = { turnId: string; error: string; model: ModelId | undefined }

/** What the chat page shows of one attached session. */
export type SessionView = {
  sessionId: string
  /** `loading` until the first main-history load finishes; `closed` once the session is gone. */
  status: "loading" | "ready" | "closed" | "failed"
  error: string
  /** The main line's transcript. */
  readonly rows: readonly TimelineRow[]
  /** Snapshot whose reference changes only on structural events (tools, errors, turns, plans), staying stable during 60Hz text/thinking streaming. */
  structuralRows: readonly TimelineRow[]
  transcript: TranscriptRows
  messageHistory: readonly string[]
  hasOlder: boolean
  loadingOlder: boolean
  olderError: string
  /** Whether the Session is attaching or catching up on its history; loads asked meanwhile are turned away. */
  syncing: boolean
  /** Whether main runs, and whether it is stopping. */
  running: boolean
  stopping: boolean
  /** Whether any line of this session runs: the header and sidebar badge. */
  sessionRunning: boolean
  /** Pending approvals of every branch, oldest first. */
  approvals: ApprovalRequest[]
  /** Waiting `ask_user` questions of every branch, oldest first. */
  questions: PendingQuestion[]
  /** Waiting `exit_plan_mode` reviews of every branch, oldest first. */
  reviews: PendingPlan[]
  /** Whether plan mode is on for the main line. */
  planning: boolean
  /** The main line's persisted approved plan markdown, when available. */
  approvedPlan?: string
  /** The main line's task list. */
  todos: TodoItem[]
  backgroundTasks: SessionTask[]
  /** Work every line handed to team members, unfinished first. */
  members: SessionMember[]
  /** The method names this Session serves (`session.methods`); empty when the daemon offers no table. */
  methods: readonly string[]
  /** The policy of `main`: read after history loads, then kept current by `permission/changed`. */
  permission: PermissionPolicy | undefined
  /** The main line's goal, folded from its events. */
  goal: Goal | undefined
  /** The main line's `/loop`, folded from its events. */
  loop: Loop | undefined
  /** The token target (`+500k`) the main line is working toward, folded from its events. */
  budget: TokenTarget | undefined
  /** Messages queued on the main line while it runs, oldest first. */
  queued: readonly QueuedInput[]
  model: ModelId | undefined
  reasoningEffort: string | undefined
  serviceTier: string | undefined
  /** Every line of the session, main first, in tree order. */
  lines: LineView[]
  /** Opened line transcripts, by branch id. */
  branches: Record<string, BranchView>
  lastTurnEnd: number | undefined
  /** When the main line's turn under way started. */
  turnStartedAt: number | undefined
  /** Live token usage reported so far by completed model requests in the active turn. */
  activeTurnUsage?: UsageTotals
  /** Number of tool calls initiated so far in the active turn. */
  activeTurnSteps?: number
  /** The pause before the main line's model request tries again. */
  retry: ModelRetry | undefined
  /** The main line's latest turn that completed while this tab was attached; set with the questions and approvals it ended with. */
  completedTurn: string | undefined
  /** The main line's latest turn that failed while this tab was attached. */
  failedTurn: FailedTurn | undefined
  /** The message the Session suggests sending next, until it is taken, set aside or cleared. */
  suggestion: SuggestionOffer | undefined
  /** In-flight Intelligence Boost Critic review after a turn finishes, while active. */
  criticActive?: CriticProgress
  /** Most recent Intelligence Boost Gate/Critic/Escalation audit outcome observed on main. */
  lastAuditOutcome?: LastAuditOutcome
  /** The main line's context reading, shared by the details panel; read by the chat page. */
  contextUsage?: ContextUsage
  /** The Session's model usage report, shared by the details panel; read by the chat page. */
  usageReport?: UsageReport
}

type BranchStream = {
  projection: Projection
  syncing: boolean
  done: boolean
  error: string
  /** Live events held while this line's history is paged in. */
  queued: SessionEvent[]
  progress?: ModelProgress
}

type HistoryWindow = {
  before: number
  through: number
  state: readonly SessionEvent[]
  events: SessionEvent[]
}

type Channel = {
  view: SessionView
  main: BranchStream
  branches: Map<string, BranchStream>
  lines: Lines
  states: Map<string, { running: boolean; stopping: boolean }>
  /** Which parts of the view changed since the last publish; streaming output only refreshes the transcript. */
  dirty: { transcript: boolean; meta: boolean; branches: boolean }
  /** Set once history has applied: what arrives after this happens now and may alert the user. */
  live: boolean
  /** Suppresses desktop notifications while initial `session.attach` replays already-pending approvals. */
  replayingAttach: boolean
  /** The questions, plan reviews and approvals already seen waiting, so each alerts once: a reconnect sends the waiting approvals again. */
  asked: Set<string>
  /** While `syncing`, every notification waits here so history applies first. */
  syncing: boolean
  /** Incremented by every sync that starts; only the latest sync may settle the channel. */
  syncSeq: number
  /** A sync was asked for while one was running, so it runs again once the current one finishes. */
  resyncPending: boolean
  queued: Notification[]
  historyQueue: string[]
  historyRunning: boolean
  publishTimer: ReturnType<typeof setTimeout> | undefined
  runFinishedTimer: ReturnType<typeof setTimeout> | undefined
  /** Whether main's latest run ended live and still owes a debounced desktop completion alert. */
  pendingRunFinished: boolean
  /** Marked after reconnect for inactive cached channels so they resync on demand when opened. */
  stale: boolean
  /** Last time this session was opened or actively updated, for inactive LRU eviction. */
  lastAccessedAt: number
  history?: HistoryWindow
  olderRequest?: Promise<boolean>
  /** The main line's latest turn that completed live, published with the rest of the view. */
  completedTurn?: string
  /** The main line's latest turn that failed live, published with the rest of the view. */
  failedTurn?: FailedTurn
  /** The turn a suggestion was last asked for, so each turn asks once. */
  suggested?: string
  /** Set once a `throttled` refusal was reported; later ones stay quiet. */
  throttleNoted: boolean
  /** Locally adopted model/effort/serviceTier changes not yet persisted as a `context-configured` event, preserved across `readOlder()` rebuilds. */
  adoptedConfig?: {
    model?: { value: ModelId }
    reasoningEffort?: { value: string | undefined }
    serviceTier?: { value: string | undefined }
  }
  /** Locally adopted `session.plan.set` toggle not yet persisted as a `plan:mode` block, preserved across `readOlder()` rebuilds. */
  adoptedPlanning?: boolean
}

const HISTORY_PAGE = 256
const HISTORY_SEEK_PAGE = 2048
const HISTORY_TIMEOUT_MS = 60_000
/** Attaching restores the Session on the App Server, which can take a while for a long history. */
const ATTACH_TIMEOUT_MS = 120_000
/** Snapshots go out one frame after the first change, however fast events arrive. */
const PUBLISH_INTERVAL_MS = 16
/** The tool whose calls open a pane of the workspace beside the conversation (web workspace §4.21). */
const SHOW_PANE_TOOL = "show_pane"
/** The tool whose `open` calls show the model's browser in the preview (web workspace §4.23). */
const BROWSER_TOOL = "browser"
/** The tool that starts commands in the Session's terminals, and stops and closes them (web workspace §4.4). */
const TERMINAL_RUN_TOOL = "terminal_run"

/**
 * Opens the pane a `show_pane` call asked for, given the call's input, or the
 * model's browser for `{ pane: "browser" }`. A terminal `terminal_run` started
 * comes as `{ pane: "terminal", terminal, started: true }`, and one it closed as
 * `{ closed: "terminal", terminal }`, which leaves the Terminal tab's list.
 */
export type PaneOpener = (sessionId: string, input: Record<string, unknown>) => void

function stream(): BranchStream {
  return { projection: new Projection(), syncing: false, done: false, error: "", queued: [] }
}

function idleState(): { running: boolean; stopping: boolean } {
  return { running: false, stopping: false }
}

/**
 * Attached sessions: each line's projection, running state and approvals. A
 * session stays attached for the life of the tab once opened, and every
 * attached session re-attaches and catches up after a reconnect.
 */
export const useChatStore = defineStore("chat", () => {
  const views = shallowReactive<Record<string, SessionView>>({})
  const channels = new Map<string, Channel>()
  let refreshTimer: ReturnType<typeof setTimeout> | undefined
  /** Who opens the panes `show_pane` calls ask for: the window's shell, once it is up. */
  let paneOpener: PaneOpener | undefined

  function client() {
    return useConnectionStore().client
  }

  const calls = sessionCalls({
    client,
    supports: (method) => useConnectionStore().supports(method),
    views,
    adoptModel(sessionId, model) {
      const channel = channels.get(sessionId)
      if (channel === undefined) return
      channel.adoptedConfig = { ...channel.adoptedConfig, model: { value: model } }
      channel.main.projection.model = model
      flush(channel)
    },
    adoptEffort(sessionId, effort) {
      const channel = channels.get(sessionId)
      if (channel === undefined) return
      channel.adoptedConfig = { ...channel.adoptedConfig, reasoningEffort: { value: effort } }
      channel.main.projection.reasoningEffort = effort
      flush(channel)
    },
    adoptServiceTier(sessionId, serviceTier) {
      const channel = channels.get(sessionId)
      if (channel === undefined) return
      channel.adoptedConfig = { ...channel.adoptedConfig, serviceTier: { value: serviceTier } }
      channel.main.projection.serviceTier = serviceTier
      flush(channel)
    },
    adoptPlanning(sessionId, active) {
      const channel = channels.get(sessionId)
      if (channel === undefined) return
      channel.adoptedPlanning = active
      channel.main.projection.planningFold.adoptPlanning(active)
      channel.view.planning = active
      flush(channel)
    },
    unconfirmed: () => translate("composer.submitUnknown"),
  })
  const { sessionMethods, sessionPermission, autoReviews } = calls

  const MAX_CACHED_CHANNELS = 16

  function activeMemberSessionIds(ui = useUiStore()): Set<string> {
    const panes = usePanesStore()
    const ids = new Set<string>()
    for (const parentId of [ui.viewingSessionId, ui.visibleSplitSessionId]) {
      if (parentId === undefined) continue
      const layout = panes.of(parentId)
      if (!layout.open || layout.view !== "members") continue
      const requestId = panes.activeMember[parentId]
      if (requestId === undefined) continue
      const member = channels.get(parentId)?.view.members.find((m) => m.requestId === requestId)
      if (member?.sessionId !== undefined) ids.add(member.sessionId)
    }
    return ids
  }

  function evictInactiveChannels(keepSessionId: string): void {
    if (channels.size <= MAX_CACHED_CHANNELS) return
    const ui = useUiStore()
    const protectedIds = new Set<string>([keepSessionId])
    if (ui.viewingSessionId !== undefined) protectedIds.add(ui.viewingSessionId)
    if (ui.visibleSplitSessionId !== undefined) protectedIds.add(ui.visibleSplitSessionId)
    for (const memberId of activeMemberSessionIds(ui)) protectedIds.add(memberId)
    const candidates: Array<[string, number]> = []
    for (const [id, ch] of channels) {
      if (protectedIds.has(id)) continue
      if (
        ch.syncing
        || ch.historyRunning
        || ch.view.running
        || ch.view.sessionRunning
        || ch.view.approvals.length > 0
        || ch.view.questions.length > 0
        || ch.view.reviews.length > 0
        || ch.view.criticActive !== undefined
      ) continue
      candidates.push([id, ch.lastAccessedAt])
    }
    candidates.sort((a, b) => a[1] - b[1])
    let excess = channels.size - MAX_CACHED_CHANNELS
    const connection = useConnectionStore()
    const canDetach = connection.phase === "connected" && connection.supports("session.detach")
    for (const [id] of candidates) {
      if (excess <= 0) break
      const evicted = channels.get(id)
      const shouldDetach = canDetach && evicted !== undefined && !evicted.stale && evicted.view.status !== "closed"
      if (evicted !== undefined) {
        evicted.syncSeq++
        clearTimeout(evicted.publishTimer)
        evicted.publishTimer = undefined
        clearRunFinishedTimer(evicted)
        evicted.history = undefined
        evicted.historyQueue = []
        evicted.branches.clear()
        evicted.queued = []
      }
      channels.delete(id)
      delete views[id]
      if (shouldDetach) {
        void client().call("session.detach", { sessionId: id }, readAck).catch(() => {})
      }
      excess--
    }
  }

  /** Attaches the session (once) and loads its main history; opening one whose load failed or is stale loads it again. */
  function open(sessionId: string): void {
    const existing = channels.get(sessionId)
    if (existing !== undefined) {
      existing.lastAccessedAt = Date.now()
      if (existing.stale) {
        existing.stale = false
        void sync(existing)
      } else {
        reload(sessionId)
      }
      return
    }
    const stored = useSessionsStore().byId.get(sessionId)
    const view = shallowReactive<SessionView>({
      sessionId,
      status: "loading",
      error: "",
      get rows() { return this.transcript.rows },
      structuralRows: [],
      transcript: { settled: [], active: [], rows: [] },
      messageHistory: [],
      hasOlder: false,
      loadingOlder: false,
      olderError: "",
      syncing: false,
      running: stored?.running ?? false,
      stopping: false,
      sessionRunning: stored?.running ?? false,
      approvals: [],
      questions: [],
      reviews: [],
      planning: false,
      approvedPlan: undefined,
      todos: [],
      backgroundTasks: [],
      members: [],
      methods: [],
      permission: undefined,
      goal: undefined,
      loop: undefined,
      budget: undefined,
      queued: [],
      model: stored?.model,
      reasoningEffort: undefined,
      serviceTier: undefined,
      lines: [],
      branches: {},
      lastTurnEnd: undefined,
      turnStartedAt: undefined,
      retry: undefined,
      completedTurn: undefined,
      failedTurn: undefined,
      suggestion: undefined,
      criticActive: undefined,
      lastAuditOutcome: undefined,
      contextUsage: undefined,
      usageReport: undefined,
    })
    const channel: Channel = {
      view,
      main: stream(),
      branches: new Map(),
      lines: new Lines(),
      states: new Map(),
      dirty: { transcript: true, meta: true, branches: true },
      syncing: false,
      syncSeq: 0,
      resyncPending: false,
      live: false,
      replayingAttach: false,
      asked: new Set(),
      queued: [],
      historyQueue: [],
      historyRunning: false,
      publishTimer: undefined,
      runFinishedTimer: undefined,
      pendingRunFinished: false,
      stale: false,
      lastAccessedAt: Date.now(),
      throttleNoted: false,
    }
    channels.set(sessionId, channel)
    views[sessionId] = view
    evictInactiveChannels(sessionId)
    void sync(channel)
  }

  /** Loads a session whose load failed or went stale again, in place. */
  function reload(sessionId: string): void {
    const channel = channels.get(sessionId)
    if (channel !== undefined && (channel.view.status === "failed" || channel.stale)) {
      channel.lastAccessedAt = Date.now()
      channel.stale = false
      void sync(channel)
    }
  }

  /** After a reconnect: resync visible, loading, and active sessions immediately, and mark idle background caches stale for on-demand resync. */
  function resync(): void {
    const ui = useUiStore()
    const activeMembers = activeMemberSessionIds(ui)
    for (const channel of channels.values()) {
      if (channel.view.status === "closed") continue
      const isVisible = channel.view.sessionId === ui.viewingSessionId
        || channel.view.sessionId === ui.visibleSplitSessionId
        || activeMembers.has(channel.view.sessionId)
      const isActive = channel.view.status === "loading" || channel.view.running || channel.view.sessionRunning || channel.view.approvals.length > 0 || channel.view.questions.length > 0 || channel.view.reviews.length > 0 || channel.view.criticActive !== undefined
      if (isVisible || isActive) {
        channel.stale = false
        void sync(channel)
      } else {
        channel.stale = true
        clearRunFinishedTimer(channel)
      }
    }
  }

  async function sync(channel: Channel): Promise<void> {
    if (channel.syncing) {
      channel.resyncPending = true
      return
    }
    const seq = ++channel.syncSeq
    const wasLive = channel.live
    channel.syncing = true
    channel.stale = false
    channel.olderRequest = undefined
    const { view } = channel
    view.syncing = true
    view.loadingOlder = false
    const current = () => seq === channel.syncSeq && channels.get(view.sessionId) === channel
    if (view.status === "failed") {
      view.status = "loading"
      view.error = ""
    }
    view.olderError = ""
    channel.queued = []
    view.approvals = []
    view.suggestion = undefined
    view.criticActive = undefined
    clearRunFinishedTimer(channel)
    channel.main.syncing = true
    channel.main.done = false
    channel.main.error = ""
    channel.main.queued = []
    channel.main.progress = undefined
    for (const [id, branch] of channel.branches) {
      branch.syncing = true
      branch.done = false
      branch.error = ""
      branch.queued = []
      branch.progress = undefined
      if (!channel.historyQueue.includes(id)) channel.historyQueue.push(id)
    }
    let mainSyncedRef = { value: false }
    try {
      await client().call("session.attach", { sessionId: view.sessionId }, readAck, ATTACH_TIMEOUT_MS)
      if (!current()) return
      const mainRequest = channel.main.projection.cursor === 0 && channel.history === undefined
        && useConnectionStore().supports("session.history.latestTurn")
        && useConnectionStore().supports("session.history.stateBefore")
        ? openWindow(channel, seq)
        : loadHistory(channel, MAIN_BRANCH, seq)
      const [methods, main] = await Promise.all([
        sessionMethods(view.sessionId),
        mainRequest,
      ])
      if (!current()) return
      view.methods = methods
      if (main !== "ok") {
        if (main === "failed" && view.status !== "closed") {
          view.status = "failed"
          view.error = channel.main.error
        } else if (main === "lost" && view.status !== "closed") {
          channel.stale = true
        }
        return
      }
      if (view.status !== "closed") {
        // Fetch permission strictly after main history finishes so any
        // `permission-changed` at `sequence <= projection.cursor` is already
        // reflected here, and newer changes replay via `channel.queued`.
        const permission = await sessionPermission(view.sessionId)
        if (!current()) return
        if (channel.view.status === "closed") {
          flush(channel)
          return
        }
        mainSyncedRef.value = true
        view.permission = permission
        view.status = "ready"
        view.error = ""
        // Flush historical questions/reviews while `channel.live` is still false so
        // they seed `channel.asked` without firing desktop notifications or badges;
        // live mode turns on now so queued live events (`turn-end`, `show_pane`)
        // replay normally while `replayingAttach` silences initial attach approval alerts.
        flush(channel)
        channel.live = true
        void autoReviews(view.sessionId, MAIN_BRANCH).then((reviews) => {
          if (!current() || view.status === "closed" || reviews.length === 0) return
          applyReviews(channel, MAIN_BRANCH, reviews)
        }).catch(() => {})
      } else {
        flush(channel)
      }
    } catch (error) {
      if (!current()) return
      if (error instanceof RpcError && error.appError === "session_closed") closeChannel(channel)
      else if (error instanceof ConnectionLost) {
        channel.stale = true
      } else {
        view.status = "failed"
        view.error = loadError(error)
      }
    } finally {
      if (seq === channel.syncSeq) {
        const pending = channel.queued
        channel.queued = []
        channel.syncing = false
        view.syncing = false
        if (channels.get(view.sessionId) === channel) {
          const isClosed = (): boolean => view.status === "closed"
          if (mainSyncedRef.value && !isClosed()) {
            channel.main.syncing = false
            channel.replayingAttach = !wasLive
            try {
              const stateBranches = new Set<string>()
              for (const notification of pending) {
                if (notification.method === "session.state") stateBranches.add(notification.branchId)
              }
              for (const notification of pending) receive(notification)
              if (stateBranches.has(MAIN_BRANCH)) {
                for (const branchId of [...channel.states.keys()]) {
                  if (!stateBranches.has(branchId)) {
                    channel.states.delete(branchId)
                    channel.lines.setRunning(branchId, false)
                  }
                }
                changed(channel)
              }
              if (!isClosed()) flush(channel)
            } finally {
              channel.replayingAttach = false
            }
            if (channel.resyncPending && !isClosed()) {
              channel.resyncPending = false
              void sync(channel)
            } else if (!isClosed()) {
              void pumpHistory(channel)
            }
          } else {
            // Main history failed or was interrupted: keep `channel.main.syncing = true`
            // so late live `session.event` notifications cannot advance `cursor` past
            // unloaded history, while still honoring session closure and queued resyncs.
            for (const notification of pending) {
              if (notification.method === "session.closed") receive(notification)
            }
            if (!isClosed()) flush(channel)
            if (channel.resyncPending && !isClosed()) {
              channel.resyncPending = false
              void sync(channel)
            }
          }
        }
      }
    }
  }

  function resetClosedChannel(channel: Channel): void {
    const view = channel.view
    clearTimeout(channel.publishTimer)
    channel.publishTimer = undefined
    channel.syncSeq++
    channel.syncing = false
    view.syncing = false
    channel.resyncPending = false
    channel.queued = []
    channel.historyQueue = []
    channel.main.syncing = false
    channel.main.queued = []
    for (const branch of channel.branches.values()) {
      branch.syncing = false
      branch.queued = []
    }
    channel.dirty.transcript = false
    channel.dirty.meta = false
    channel.dirty.branches = false
    channel.history = undefined
    channel.olderRequest = undefined
    channel.adoptedConfig = undefined
    channel.adoptedPlanning = undefined
    channel.main.projection = new Projection()
    channel.branches.clear()
    channel.lines = new Lines()
    channel.states.clear()
    channel.stale = false
    channel.failedTurn = undefined
    channel.completedTurn = undefined
    channel.suggested = undefined
    channel.throttleNoted = false
    channel.asked.clear()
    view.status = "closed"
    view.olderError = ""
    view.failedTurn = undefined
    view.completedTurn = undefined
    view.lastTurnEnd = undefined
    view.turnStartedAt = undefined
    view.activeTurnUsage = undefined
    view.activeTurnSteps = undefined
    view.goal = undefined
    view.loop = undefined
    view.budget = undefined
    view.planning = false
    view.approvedPlan = undefined
    view.running = false
    view.stopping = false
    view.sessionRunning = false
    view.transcript = { settled: [], active: [], rows: [] }
    view.structuralRows = []
    view.messageHistory = []
    view.lines = []
    view.branches = {}
    view.todos = []
    view.backgroundTasks = []
    view.members = []
    view.approvals = []
    view.questions = []
    view.reviews = []
    view.queued = []
    view.suggestion = undefined
    view.criticActive = undefined
    view.lastAuditOutcome = undefined
    view.retry = undefined
    clearRunFinishedTimer(channel)
    view.hasOlder = false
    view.loadingOlder = false
  }

  function closeChannel(channel: Channel): void {
    const view = channel.view
    resetClosedChannel(channel)
    const ui = useUiStore()
    const isVisible = ui.viewingSessionId === view.sessionId || ui.visibleSplitSessionId === view.sessionId
    useSessionsStore().forget(view.sessionId)
    ui.resetSessionTabs(view.sessionId)
    if (!isVisible) {
      channels.delete(view.sessionId)
      delete views[view.sessionId]
    }
  }

  function clearRunFinishedTimer(channel: Channel, resetPending = true): void {
    clearTimeout(channel.runFinishedTimer)
    channel.runFinishedTimer = undefined
    if (resetPending) channel.pendingRunFinished = false
  }

  function scheduleRunFinished(channel: Channel): void {
    clearTimeout(channel.runFinishedTimer)
    channel.runFinishedTimer = setTimeout(() => {
      channel.runFinishedTimer = undefined
      if (
        !channel.pendingRunFinished
        || channel.syncing
        || channel.view.status === "closed"
        || channel.view.running
        || channel.view.criticActive !== undefined
      ) return
      channel.pendingRunFinished = false
      alertUser(channel, "desktop.runFinished")
      useUiStore().markUnread(channel.view.sessionId)
    }, 450)
  }

  onScopeDispose(() => {
    clearTimeout(refreshTimer)
    refreshTimer = undefined
    for (const channel of channels.values()) {
      clearTimeout(channel.publishTimer)
      channel.publishTimer = undefined
      clearRunFinishedTimer(channel)
    }
  })

  function alertUser(channel: Channel, key: TranslationKey): void {
    // The main window alerts for every Session; a Session window would alert twice.
    if (!channel.live || channel.replayingAttach || !inDesktopShell || soloWindow) return
    const prefs = usePreferencesStore()
    if (!prefs.desktopNotify) return
    if (key === "desktop.runFinished" && !prefs.desktopNotifyFinished) return
    if (key === "desktop.needsApproval" && !prefs.desktopNotifyApproval) return
    if ((key === "desktop.needsAnswer" || key === "desktop.needsPlanReview") && !prefs.desktopNotifyQuestion) return
    const session = useSessionsStore().byId.get(channel.view.sessionId)
    const sessionId = channel.view.sessionId
    const activeSession = typeof window !== "undefined" && (
      window.location.pathname === `/chat/${sessionId}` ||
      useUiStore().visibleSplitSessionId === sessionId
    )
    notifyDesktop(translate(key), session?.title ?? session?.preview ?? translate("sidebar.untitled"), { sessionId, activeSession, sound: prefs.desktopNotifySound })
  }

  function receive(notification: Notification): void {
    const sessionId = notification.method === "session.model.progress"
      ? notification.progress.sessionId
      : notification.method === "approval.request" ? notification.request.sessionId : notification.sessionId
    const channel = channels.get(sessionId)
    if (channel === undefined || channel.view.status === "closed") return
    if (channel.syncing) {
      channel.queued.push(notification)
      return
    }
    applyNotification(channel, notification)
  }

  function applyNotification(channel: Channel, notification: Notification): void {
    channel.lastAccessedAt = Date.now()
    const view = channel.view
    switch (notification.method) {
      case "session.event": {
        const branchId = notification.branchId
        if (branchId === MAIN_BRANCH && notification.event.content.kind === "turn-start") {
          clearRunFinishedTimer(channel)
        }
        const stream = ensureBranch(channel, branchId)
        if (stream.syncing) {
          channel.lines.apply(branchId, notification.event)
          if (stream.error === "") stream.queued.push(notification.event)
        } else {
          const panes = channel.live ? shownPanes(stream, notification.event) : []
          applyEvent(channel, branchId, notification.event)
          for (const input of panes) paneOpener?.(view.sessionId, input)
        }
        break
      }
      case "session.model.progress": {
        const branchId = notification.progress.branchId
        const stream = ensureBranch(channel, branchId)
        stream.progress = notification.progress
        if (stream.syncing) break
        stream.projection.progress(notification.progress)
        changed(channel, branchId === MAIN_BRANCH ? "transcript" : "branches")
        break
      }
      case "session.state": {
        if (notification.branchId === MAIN_BRANCH) {
          if (notification.running) {
            clearRunFinishedTimer(channel)
          } else if (view.running && !notification.running) {
            refreshDirectorySoon()
            if (!channel.replayingAttach) {
              channel.pendingRunFinished = true
              if (view.criticActive === undefined) scheduleRunFinished(channel)
            }
          }
        }
        channel.states.set(notification.branchId, { running: notification.running, stopping: notification.stopping })
        channel.lines.setRunning(notification.branchId, notification.running)
        if (notification.branchId !== MAIN_BRANCH) ensureBranch(channel, notification.branchId)
        const running = anyRunning(channel)
        view.running = stateOf(channel, MAIN_BRANCH).running
        view.stopping = stateOf(channel, MAIN_BRANCH).stopping
        view.sessionRunning = running
        useSessionsStore().setRunning(view.sessionId, running)
        changed(channel)
        break
      }
      case "approval.request":
        if (!view.approvals.some((approval) => approval.requestId === notification.request.requestId && approval.branchId === notification.request.branchId)) {
          view.approvals = [...view.approvals, notification.request]
          const seen = `approval:${notification.request.branchId}:${notification.request.requestId}`
          if (!channel.asked.has(seen)) {
            channel.asked.add(seen)
            alertUser(channel, "desktop.needsApproval")
          }
        }
        break
      case "approval.resolved":
      case "approval.cancelled":
        if (view.approvals.some((approval) => approval.branchId === notification.branchId && approval.requestId === notification.requestId)) removeApproval(view, notification.branchId, notification.requestId)
        break
      case "autoReview":
        applyReviews(channel, notification.branchId, [notification])
        break
      case "suggestionOffered":
        view.suggestion = { turnId: notification.turnId, text: notification.text }
        break
      case "suggestionCleared":
        if (view.suggestion?.turnId === notification.turnId) view.suggestion = undefined
        break
      case "intelligenceBoostGate":
        if (notification.branchId === MAIN_BRANCH) {
          clearRunFinishedTimer(channel)
          view.lastAuditOutcome = {
            phase: "gate",
            verdict: "triggered",
            ...(notification.gapsCount === undefined ? {} : { gapsCount: notification.gapsCount }),
            at: Date.now(),
          }
        }
        break
      case "intelligenceBoostCritic":
        if (notification.branchId === MAIN_BRANCH) {
          if (notification.active) {
            // Pause the completion alert while Critic/Escalation audits, keeping pendingRunFinished so terminal PASS still notifies.
            clearRunFinishedTimer(channel, false)
            view.criticActive = {
              startedAt: Date.now(),
              ...(notification.turnStartSeq === undefined ? {} : { turnStartSeq: notification.turnStartSeq }),
              ...(notification.filesCount === undefined ? {} : { filesCount: notification.filesCount }),
              ...(notification.level === undefined ? {} : { level: notification.level }),
              ...(notification.model === undefined ? {} : { model: notification.model }),
              ...(notification.phase === undefined ? {} : { phase: notification.phase }),
            }
          } else if (
            view.criticActive === undefined
            || view.criticActive.turnStartSeq === undefined
            || notification.turnStartSeq === undefined
            || notification.turnStartSeq >= view.criticActive.turnStartSeq
          ) {
            view.criticActive = undefined
            const verdict = notification.verdict ?? "done"
            view.lastAuditOutcome = {
              phase: notification.phase ?? "critic",
              verdict,
              ...(notification.model === undefined ? {} : { model: notification.model }),
              ...(notification.toolSteps === undefined ? {} : { toolSteps: notification.toolSteps }),
              ...(notification.durationMs === undefined ? {} : { durationMs: notification.durationMs }),
              at: Date.now(),
            }
            if (verdict === "revise" || verdict === "rescue" || verdict === "cancelled") {
              clearRunFinishedTimer(channel)
            } else if (channel.pendingRunFinished && !view.running && !view.stopping && !channel.replayingAttach) {
              scheduleRunFinished(channel)
            }
          }
        }
        break
      case "memberApprovalEnded": {
        const ended = view.approvals.filter((approval) => approval.branchId === notification.branchId && approval.call.name === "member_approval_allow" && approval.call.input.approvalId === notification.approvalId)
        for (const approval of ended) {
          removeApproval(view, approval.branchId, approval.requestId)
          void respond(view.sessionId, approval, "deny").catch(() => {})
        }
        break
      }
      case "session.closed":
        closeChannel(channel)
        break
    }
  }

  /**
   * The inputs of the `show_pane` calls an event completes without an error,
   * `{ pane: "browser" }` for a `browser` call that opened a page, and the
   * terminal a `terminal_run` call started or closed, read before it applies,
   * while the calls still wait for their results.
   */
  function shownPanes(stream: BranchStream, event: SessionEvent): Record<string, unknown>[] {
    const content = event.content
    const results = content.kind === "tool-completed" ? [{ callId: content.callId, result: content.result }]
      : content.kind === "tool-result" ? content.results : []
    return results.flatMap(({ callId, result }) => {
      const call = result.isError ? undefined : stream.projection.pendingTool(callId)
      if (call?.name === SHOW_PANE_TOOL) return [call.input]
      if (call?.name === TERMINAL_RUN_TOOL && result.terminal !== undefined) {
        if (call.input.action === "run") return [{ pane: "terminal", terminal: result.terminal.id, started: true }]
        if (call.input.action === "close") return [{ closed: "terminal", terminal: result.terminal.id }]
        return []
      }
      return call?.name === BROWSER_TOOL && call.input.action === "open" ? [{ pane: "browser" }] : []
    })
  }

  /** Sets who opens the panes `show_pane` calls ask for; none leaves them unopened. */
  function setPaneOpener(opener: PaneOpener | undefined): void {
    paneOpener = opener
  }

  function applyEvent(channel: Channel, branchId: string, event: SessionEvent): void {
    channel.lines.apply(branchId, event)
    const stream = ensureBranch(channel, branchId)
    if (!applyFact(channel, branchId, stream, event)) return
    if (branchId === MAIN_BRANCH && event.content.kind === "permission-changed") channel.view.permission = event.content.policy
    const content = event.content
    const streaming = content.kind === "text" || content.kind === "thinking"
    changed(channel, streaming ? (branchId === MAIN_BRANCH ? "transcript" : "branches") : "all")
  }

  function applyFact(channel: Channel, branchId: string, branch: BranchStream, event: SessionEvent, visible = true): boolean {
    if (!branch.projection.apply(event, visible)) return false
    if (branchId === MAIN_BRANCH && event.content.kind === "context-configured") {
      channel.adoptedConfig = undefined
    }
    if (
      branchId === MAIN_BRANCH
      && (event.content.kind === "branch-start"
        || ((event.content.kind === "input" || event.content.kind === "source-input")
          && event.content.blocks.some((block) => block.key === "plan:mode")))
    ) {
      channel.adoptedPlanning = undefined
    }
    if (event.content.kind === "turn-end" || (event.content.kind === "model-end" && branch.progress?.requestId === event.content.requestId)) {
      branch.progress = undefined
    }
    if (visible && branchId === MAIN_BRANCH) {
      channel.history?.events.push(event)
      if (event.content.kind === "turn-start") {
        clearTimeout(channel.runFinishedTimer)
        channel.runFinishedTimer = undefined
        channel.view.criticActive = undefined
        if (channel.live) channel.failedTurn = undefined
      } else if (event.content.kind === "turn-end" && channel.live) {
        if (event.content.outcome === "completed") channel.completedTurn = event.content.turnId
        channel.failedTurn = event.content.outcome === "failed"
          ? { turnId: event.content.turnId, error: event.content.error ?? "", model: channel.main.projection.model ?? useSessionsStore().byId.get(channel.view.sessionId)?.model }
          : undefined
      }
    }
    if (event.content.kind === "branch-create") ensureBranch(channel, event.content.branchId)
    return true
  }

  async function turnWindow(sessionId: string, through?: number): Promise<{ events: SessionEvent[]; before: number; through: number }> {
    let before: number | undefined
    const pages: SessionEvent[][] = []
    for (;;) {
      const page = await client().call("session.history", {
        sessionId, branchId: MAIN_BRANCH, latestTurn: true,
        ...(through === undefined ? {} : { through }),
        ...(before === undefined ? {} : { before }),
      }, readHistory, HISTORY_TIMEOUT_MS)
      if ((through !== undefined && through !== page.through)
        || (page.nextBefore !== undefined && (page.nextBefore < 1 || page.nextBefore > page.through || (before !== undefined && page.nextBefore >= before)))
        || (!page.done && page.nextBefore === undefined)) {
        throw new ProtocolError("Invalid history window cursor")
      }
      through = page.through
      pages.push(page.events)
      if (page.done) return { events: pages.reverse().flat(), before: page.nextBefore ?? before ?? through + 1, through }
      before = page.nextBefore
    }
  }

  async function openWindow(channel: Channel, seq: number): Promise<"ok" | "lost"> {
    const sessionId = channel.view.sessionId
    const current = (): boolean =>
      seq === channel.syncSeq && channels.get(sessionId) === channel && channel.view.status !== "closed"
    const latest = await turnWindow(sessionId)
    if (!current()) return "lost"
    const state: SessionEvent[] = []
    let after = 0
    while (after < latest.before - 1) {
      const page = await client().call("session.history", {
        sessionId, branchId: MAIN_BRANCH, stateBefore: latest.before,
        through: latest.through, after, limit: HISTORY_PAGE,
      }, readHistory, HISTORY_TIMEOUT_MS)
      if (!current()) return "lost"
      if (page.through !== latest.through || page.nextAfter <= after || page.nextAfter >= latest.before) {
        throw new ProtocolError("Invalid workspace state cursor")
      }
      state.push(...page.events)
      after = page.nextAfter
      if (page.done) break
    }
    if (!current()) return "lost"
    for (const event of state) {
      channel.lines.apply(MAIN_BRANCH, event)
      applyFact(channel, MAIN_BRANCH, channel.main, event, false)
    }
    for (const event of latest.events) {
      channel.lines.apply(MAIN_BRANCH, event)
      applyFact(channel, MAIN_BRANCH, channel.main, event)
    }
    channel.history = { before: latest.before, through: latest.through, state, events: latest.events }
    channel.main.projection.cursor = latest.through
    channel.main.done = true
    channel.view.hasOlder = latest.before > 1
    return "ok"
  }

  async function loadOlder(sessionId: string, through?: number): Promise<boolean> {
    const channel = channels.get(sessionId)
    if (channel === undefined || channel.view.status !== "ready" || channel.syncing) return false
    const { history } = channel
    if (history === undefined || history.before <= 1 || (through !== undefined && through >= history.before)) return true
    if (channel.olderRequest !== undefined) {
      const loaded = await channel.olderRequest
      return through === undefined || !loaded ? loaded : loadOlder(sessionId, through)
    }
    const request = readOlder(channel, history, through)
    channel.olderRequest = request
    try {
      return await request
    } finally {
      if (channel.olderRequest === request) channel.olderRequest = undefined
    }
  }

  async function readOlder(channel: Channel, history: HistoryWindow, through?: number): Promise<boolean> {
    const { view, main } = channel
    const sessionId = view.sessionId
    const seq = channel.syncSeq
    view.loadingOlder = true
    view.olderError = ""
    try {
      let before = history.before
      const pages: SessionEvent[][] = []
      if (through === undefined) {
        const page = await turnWindow(sessionId, before - 1)
        if (page.before >= before && page.events.length > 0) throw new ProtocolError("History window did not advance")
        pages.push(page.events)
        before = page.before >= before ? 1 : page.before
      } else {
        while (before > through) {
          const page = await client().call("session.history", {
            sessionId, branchId: MAIN_BRANCH, before,
            through: history.through, limit: HISTORY_SEEK_PAGE,
          }, readHistory, HISTORY_TIMEOUT_MS)
          if (page.through !== history.through
            || (page.nextBefore !== undefined && (page.nextBefore <= 0 || page.nextBefore >= before))
            || (!page.done && page.nextBefore === undefined)) {
            throw new ProtocolError("Invalid earlier history cursor")
          }
          pages.push(page.events)
          before = page.nextBefore ?? 1
        }
        if (before > 1) {
          const page = await turnWindow(sessionId, before - 1)
          if (page.before >= before && page.events.length > 0) throw new ProtocolError("History window did not advance")
          pages.push(page.events)
          before = page.before >= before ? 1 : page.before
        }
      }
      if (view.status !== "ready" || channel.syncing || channel.syncSeq !== seq || channels.get(sessionId) !== channel) return false
      const prepended = pages.reverse().flat()
      const events = prepended.concat(history.events)
      const state = history.state.filter((event) => event.sequence < before)
      for (const event of events) channel.lines.apply(MAIN_BRANCH, event)
      const projection = new Projection()
      projection.autoReviews = main.projection.autoReviews
      for (const event of state) projection.apply(event, false)
      for (const event of events) projection.apply(event)
      if (channel.adoptedConfig?.model !== undefined) projection.model = channel.adoptedConfig.model.value
      if (channel.adoptedConfig?.reasoningEffort !== undefined) projection.reasoningEffort = channel.adoptedConfig.reasoningEffort.value
      if (channel.adoptedConfig?.serviceTier !== undefined) projection.serviceTier = channel.adoptedConfig.serviceTier.value
      if (channel.adoptedPlanning !== undefined) projection.planningFold.adoptPlanning(channel.adoptedPlanning)
      if (main.progress !== undefined) projection.restoreProgress(main.progress)
      projection.cursor = main.projection.cursor
      main.projection = projection
      channel.history = { before, through: history.through, state, events }
      view.hasOlder = before > 1
      flush(channel)
      return true
    } catch (cause) {
      if (channel.syncing || channel.syncSeq !== seq) return false
      view.olderError = cause instanceof Error ? cause.message : String(cause)
      return false
    } finally {
      if (channel.syncSeq === seq && channels.get(sessionId) === channel) {
        view.loadingOlder = false
      }
    }
  }

  function ensureBranch(channel: Channel, branchId: string): BranchStream {
    if (branchId === MAIN_BRANCH) return channel.main
    let branch = channel.branches.get(branchId)
    if (branch === undefined) {
      branch = stream()
      branch.syncing = true
      channel.branches.set(branchId, branch)
      if (!channel.historyQueue.includes(branchId)) channel.historyQueue.push(branchId)
      if (!channel.syncing) void pumpHistory(channel)
      changed(channel)
    }
    return branch
  }

  /** Loads one line's history from its cursor, then applies the events held while it paged. */
  async function loadHistory(channel: Channel, branchId: string, seq = channel.syncSeq): Promise<"ok" | "lost" | "failed"> {
    const branch = branchId === MAIN_BRANCH ? channel.main : channel.branches.get(branchId)
    if (branch === undefined) return "failed"
    const stale = () => channel.syncSeq !== seq || channels.get(channel.view.sessionId) !== channel
    branch.syncing = true
    branch.error = ""
    branch.done = false
    let after = branch.projection.cursor
    let through: number | undefined
    for (let attempt = 0; ; attempt++) {
      try {
        for (;;) {
          const page = await client().call("session.history", {
            sessionId: channel.view.sessionId,
            branchId,
            after,
            limit: HISTORY_PAGE,
            ...(through === undefined ? {} : { through }),
          }, readHistory, HISTORY_TIMEOUT_MS)
          if (stale()) return "lost"
          if ((through !== undefined && page.through !== through) || page.nextAfter < after || page.nextAfter > page.through || (!page.done && page.nextAfter === after)) {
            throw new ProtocolError("Invalid history page cursor")
          }
          through = page.through
          for (const event of page.events) {
            channel.lines.apply(branchId, event)
            applyFact(channel, branchId, branch, event)
          }
          after = page.nextAfter
          if (page.done) break
        }
        if (stale()) return "lost"
        const queued = branch.queued
        branch.queued = []
        for (const event of queued) applyEvent(channel, branchId, event)
        if (branch.progress !== undefined) branch.projection.restoreProgress(branch.progress)
        branch.done = true
        branch.syncing = false
        changed(channel)
        if (branchId !== MAIN_BRANCH) {
          void autoReviews(channel.view.sessionId, branchId).then((records) => {
            if (!stale() && channel.view.status !== "closed") applyReviews(channel, branchId, records)
          }).catch(() => {})
        }
        return "ok"
      } catch (error) {
        if (stale()) return "lost"
        if (branchId !== MAIN_BRANCH && attempt < 10 && transientBranch(error)) {
          await new Promise((resolve) => setTimeout(resolve, 100))
          if (stale()) return "lost"
          continue
        }
        if (error instanceof ConnectionLost) {
          branch.done = false
          branch.error = ""
          changed(channel)
          return "lost"
        }
        branch.done = true
        branch.error = loadError(error)
        if (error instanceof RpcError && error.appError === "session_closed") closeChannel(channel)
        else changed(channel)
        return "failed"
      }
    }
  }

  /** A slow App Server is not a lost connection: a timeout reads in the page's own words, beside Retry. */
  function loadError(error: unknown): string {
    if (error instanceof RequestTimeout) return translate("chat.loadTimedOut")
    return error instanceof Error ? error.message : String(error)
  }

  /** Marks the calls the auto preset's review admitted or blocked on one line; a call a rule admitted without a review shows no mark. */
  function applyReviews(channel: Channel, branchId: string, records: readonly AutoReview[]): void {
    const branch = branchId === MAIN_BRANCH ? channel.main : channel.branches.get(branchId)
    if (branch === undefined) return
    let shown = false
    for (const record of records) {
      if (record.rule !== undefined && !record.blocked) continue
      shown = branch.projection.applyReview(record.callId, record.reason, record.blocked) || shown
    }
    if (shown) changed(channel)
  }

  /** A line is published just after `branch/create`; its first history read can lose the race. */
  function transientBranch(error: unknown): boolean {
    return error instanceof RpcError
      && (error.appError === "branch_missing" || error.appError === "unknown_branch" || error.message.startsWith("unknown branch"))
  }

  async function pumpHistory(channel: Channel): Promise<void> {
    if (channel.historyRunning || channel.syncing) return
    const seq = channel.syncSeq
    channel.historyRunning = true
    try {
      while (channel.historyQueue.length > 0) {
        if (channel.syncing || channel.syncSeq !== seq) return
        const branchId = channel.historyQueue.shift()!
        if (branchId === MAIN_BRANCH || !channel.branches.has(branchId)) continue
        await loadHistory(channel, branchId, seq)
        if (channel.syncing || channel.syncSeq !== seq) return
      }
    } finally {
      channel.historyRunning = false
      if (!channel.syncing && channel.syncSeq === seq) flush(channel)
      else if (!channel.syncing && channel.historyQueue.length > 0) void pumpHistory(channel)
    }
  }

  function retryLine(sessionId: string, branchId: string): void {
    const channel = channels.get(sessionId)
    if (channel === undefined || branchId === MAIN_BRANCH) return
    const branch = channel.branches.get(branchId)
    if (branch === undefined) return
    branch.error = ""
    branch.done = false
    branch.syncing = true
    branch.queued = []
    if (!channel.historyQueue.includes(branchId)) channel.historyQueue.push(branchId)
    flush(channel)
    void pumpHistory(channel)
  }

  function stateOf(channel: Channel, branchId: string): { running: boolean; stopping: boolean } {
    return channel.states.get(branchId) ?? idleState()
  }

  function anyRunning(channel: Channel): boolean {
    if (stateOf(channel, MAIN_BRANCH).running) return true
    for (const id of channel.branches.keys()) {
      if (stateOf(channel, id).running) return true
    }
    return false
  }

  type DirtyScope = "all" | "transcript" | "branches"

  function markDirty(channel: Channel, scope: DirtyScope): void {
    if (scope === "all") {
      channel.dirty.transcript = true
      channel.dirty.meta = true
      channel.dirty.branches = true
    } else if (scope === "transcript") {
      channel.dirty.transcript = true
    } else {
      channel.dirty.branches = true
    }
  }

  function changed(channel: Channel, scope: DirtyScope = "all"): void {
    markDirty(channel, scope)
    channel.publishTimer ??= setTimeout(() => publish(channel), PUBLISH_INTERVAL_MS)
  }

  function flush(channel: Channel, scope: DirtyScope = "all"): void {
    markDirty(channel, scope)
    publish(channel)
  }

  function publish(channel: Channel): void {
    clearTimeout(channel.publishTimer)
    channel.publishTimer = undefined
    const dirty = channel.dirty
    if (!dirty.transcript && !dirty.meta && !dirty.branches) return
    const view = channel.view
    if (view.status === "closed") {
      dirty.transcript = false
      dirty.meta = false
      dirty.branches = false
      return
    }
    const main = stateOf(channel, MAIN_BRANCH)
    if (dirty.transcript) {
      view.transcript = channel.main.projection.transcript()
      const structural = channel.main.projection.structuralRows()
      if (view.structuralRows !== structural) view.structuralRows = structural
      const messages = channel.main.projection.messageHistory
      if (view.messageHistory.length !== messages.length) view.messageHistory = messages.slice()
      view.retry = channel.main.progress?.retry
    }
    if (dirty.meta) {
      view.lastTurnEnd = channel.main.projection.lastTurnEnd
      view.turnStartedAt = channel.main.projection.turnStartedAt
      view.activeTurnUsage = channel.main.projection.activeTurnUsage()
      view.activeTurnSteps = channel.main.projection.activeTurnSteps()
      view.retry = channel.main.progress?.retry
      view.completedTurn = channel.completedTurn
      view.failedTurn = channel.failedTurn
      view.running = main.running
      view.stopping = main.stopping
      view.sessionRunning = anyRunning(channel)
      if (!channel.syncing && view.status === "ready") {
        useSessionsStore().setRunning?.(view.sessionId, view.sessionRunning)
      }
      view.model = channel.main.projection.model ?? useSessionsStore().byId.get(view.sessionId)?.model
      view.reasoningEffort = channel.main.projection.reasoningEffort
      view.serviceTier = channel.main.projection.serviceTier
      view.lines = channel.lines.views()
      view.goal = channel.main.projection.goal
      view.loop = channel.main.projection.loop
      view.budget = channel.main.projection.budget
      view.queued = channel.main.projection.queued()
      view.questions = [
        ...channel.main.projection.waiting().map((ask) => ({ branchId: MAIN_BRANCH, ...ask })),
        ...[...channel.branches].flatMap(([id, branch]) => branch.projection.waiting().map((ask) => ({ branchId: id, ...ask }))),
      ]
      const asked = view.questions.filter((ask) => !channel.asked.has(ask.requestId))
      for (const ask of asked) channel.asked.add(ask.requestId)
      if (asked.length > 0) alertUser(channel, "desktop.needsAnswer")
      view.reviews = [
        ...channel.main.projection.reviews().map((review) => ({ branchId: MAIN_BRANCH, ...review })),
        ...[...channel.branches].flatMap(([id, branch]) => branch.projection.reviews().map((review) => ({ branchId: id, ...review }))),
      ]
      const reviewed = view.reviews.filter((review) => !channel.asked.has(`plan:${review.requestId}:${review.callId}`))
      for (const review of reviewed) channel.asked.add(`plan:${review.requestId}:${review.callId}`)
      if (reviewed.length > 0) alertUser(channel, "desktop.needsPlanReview")
      view.planning = channel.main.projection.planningFold.planning
      view.approvedPlan = channel.main.projection.planningFold.approvedPlan
      view.todos = channel.main.projection.planningFold.todos()
      view.backgroundTasks = [
        ...[...channel.main.projection.backgroundTasks.values()].map((task) => ({ ...task, branchId: MAIN_BRANCH })),
        ...[...channel.branches].flatMap(([branchId, branch]) => [...branch.projection.backgroundTasks.values()].map((task) => ({ ...task, branchId }))),
      ].sort((left, right) => Number(!!left.finish) - Number(!!right.finish) || right.startedAt - left.startedAt || left.branchId.localeCompare(right.branchId) || left.taskId.localeCompare(right.taskId))
      view.members = [
        ...[...channel.main.projection.members.values()].map((member) => ({ ...member, branchId: MAIN_BRANCH })),
        ...[...channel.branches].flatMap(([branchId, branch]) => [...branch.projection.members.values()].map((member) => ({ ...member, branchId }))),
      ].sort((left, right) => Number(!!left.finish) - Number(!!right.finish) || right.startedAt - left.startedAt)
    }
    if (dirty.branches) {
      const branches: Record<string, BranchView> = {}
      for (const [id, branch] of channel.branches) {
        const state = stateOf(channel, id)
        branches[id] = {
          rows: branch.projection.rows.slice(),
          running: state.running,
          stopping: state.stopping,
          status: branch.error !== "" ? "failed" : branch.done ? "ready" : "loading",
          error: branch.error,
          lastTurnEnd: branch.projection.lastTurnEnd,
          turnStartedAt: branch.projection.turnStartedAt,
          retry: branch.progress?.retry,
        }
      }
      view.branches = branches
    }
    dirty.transcript = false
    dirty.meta = false
    dirty.branches = false
  }

  /** A finished turn changes the directory's preview and activity time. */
  function refreshDirectorySoon(): void {
    clearTimeout(refreshTimer)
    refreshTimer = setTimeout(() => {
      const sessions = useSessionsStore()
      sessions.announce()
      void sessions.refresh(true)
    }, 500)
  }

  /**
   * Asks once per turn for the message the user would send after `turnId`
   * (PromptSuggestion §4.2); the caller has checked that nothing else holds
   * the user's attention. A `throttled` refusal is reported once per Session.
   */
  async function suggestAfter(sessionId: string, turnId: string): Promise<void> {
    const channel = channels.get(sessionId)
    if (channel === undefined || channel.suggested === turnId) return
    channel.suggested = turnId
    const reply = await calls.requestSuggestion(sessionId, turnId)
    if (reply.reason !== "throttled" || channel.throttleNoted) return
    channel.throttleNoted = true
    useToastStore().push({ tone: "info", title: translate("composer.suggestionsPaused"), description: translate("composer.suggestionsPausedHint") })
  }

  /** Hides the offer and reports whether it went into the draft. */
  function takeSuggestion(sessionId: string, action: "accept" | "dismiss"): void {
    const view = views[sessionId]
    const offer = view?.suggestion
    if (view === undefined || offer === undefined) return
    view.suggestion = undefined
    void calls.respondSuggestion(sessionId, offer.turnId, action).catch(() => {})
  }

  function ensureLine(sessionId: string, branchId: string): void {
    const channel = channels.get(sessionId)
    if (channel === undefined || channel.view.status === "closed") return
    if (branchId !== MAIN_BRANCH && !channel.lines.has(branchId)) return
    ensureBranch(channel, branchId)
    flush(channel)
  }


  /**
   * Sends input. The daemon clears a shown offer for new input on the main line; it is hidden now,
   * so the draft emptied after sending does not show it again before the daemon's notice.
   */
  function submit(...args: Parameters<typeof calls.submit>): ReturnType<typeof calls.submit> {
    const [sessionId, branchId] = args
    const channel = channels.get(sessionId)
    if (channel !== undefined) {
      channel.lastAccessedAt = Date.now()
      if (channel.stale) {
        channel.stale = false
        void sync(channel)
      }
    }
    const view = views[sessionId]
    if (view !== undefined && branchId === MAIN_BRANCH) {
      view.suggestion = undefined
      view.criticActive = undefined
      if (channel !== undefined) clearRunFinishedTimer(channel)
    }
    return calls.submit(...args)
  }
  function stop(...args: Parameters<typeof calls.stop>): ReturnType<typeof calls.stop> {
    const [sessionId, branchId] = args
    if (branchId === undefined || branchId === MAIN_BRANCH) {
      const channel = channels.get(sessionId)
      if (channel !== undefined) clearRunFinishedTimer(channel)
    }
    return calls.stop(...args)
  }
  /** Drops a deleted Session's cached channel and view without waiting for a server `session.closed` notice. */
  function forget(sessionId: string): void {
    const channel = channels.get(sessionId)
    if (channel !== undefined) resetClosedChannel(channel)
    const ui = useUiStore()
    const isVisible = ui.viewingSessionId === sessionId || ui.visibleSplitSessionId === sessionId
    if (!isVisible) {
      channels.delete(sessionId)
      delete views[sessionId]
    }
  }

  const { retry, createLine, endLine, respond, allowAlways, allowForSession, answerQuestion, setPlanning, reviewPlan, compact, askAside, usage, usageReport, fork, prompts, writeGoal, writeLoop, setEffort, setServiceTier, setAutoCompact, setPermission, withdrawInput, searchFiles, readFile, turnChanges, rewindTurn, memberApproval, setModel } = calls
  return { views, open, reload, resync, receive, forget, setPaneOpener, suggestAfter, takeSuggestion, ensureLine, retryLine, loadOlder, submit, retry, stop, createLine, endLine, respond, allowAlways, allowForSession, answerQuestion, setPlanning, reviewPlan, compact, askAside, usage, usageReport, fork, prompts, writeGoal, writeLoop, setEffort, setServiceTier, setAutoCompact, setPermission, withdrawInput, searchFiles, readFile, turnChanges, rewindTurn, memberApproval, setModel, editQueuedInput: calls.editQueuedInput, taskOutput: calls.taskOutput, callOutput: calls.callOutput, moveCall: calls.moveCall, stopTask: calls.stopTask }
})
