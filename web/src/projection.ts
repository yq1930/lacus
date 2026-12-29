/**
 * Folds one branch's events into the timeline rows the chat page draws,
 * following the TUI's `crates/lacus-cli/src/projection.rs`:
 *
 * - events apply once, in sequence order; a replayed or duplicate one is skipped;
 * - reasoning and answer text stream into one row per model request, and the
 *   unwritten tail from `session.model.progress` shows until committed deltas
 *   overtake it; a stream settles on what the Timeline holds;
 * - a tool row opens on `step/tool-use` and completes on its result.
 *
 * Rows are immutable values: a change replaces the row, so a published copy of
 * `rows` re-renders only the rows that changed.
 */
import { BudgetFold, budgetNotice, type BudgetNotice, type TokenTarget } from "./budget"
import { GoalFold, type Goal } from "./goal"
import { PlanningFold } from "./planning"
import { loopEnded, loopRun, RepeatFold, type Loop, type LoopEnd } from "./repeat"
import type { AskQuestion, DeliveredFile, EventContent, ExecStatus, ImageBlock, MemberOutcome, ModelId, ModelProgress, QueuedInput, SessionEvent, TokenCounts, ToolResult, UsageTotals } from "./rpc/protocol"
import { parseShellRecord, type ShellRecord } from "./rpc/shell"
import { fileChangeKind } from "./features/session/transcript/tool-display"

/** Why Lacus, not the operator, cut a turn off: its service stopped when Lacus quit, or found the turn unfinished when it started again. */
export type InterruptCause = "quit" | "restart"

/** What the service writes for those: closing a line stops its turn, and a turn found unfinished on loading fails as a plugin reload does. */
const CLOSED = "timeline closed"
const RELOADING = "capability reloading"

/** A turn Lacus cut off, which carrying on can finish; `undefined` for one that completed, failed on its own or that the operator stopped. */
export function interruptCause(content: Extract<EventContent, { kind: "turn-end" }>): InterruptCause | undefined {
  if (content.outcome === "cancelled" && content.reason === CLOSED) return "quit"
  if (content.outcome === "failed" ? content.error === RELOADING : content.outcome === "cancelled" && content.reason === RELOADING) return "restart"
  return undefined
}

export type BackgroundTask = {
  taskId: string
  /** The `exec` call that started the command. */
  callId: string
  label: string
  startedAt: number
  finish?: { at: number; status: ExecStatus; result: ToolResult }
}

/** Work this line handed to a team member (`collaboration/request`), and how it ended. */
export type MemberTask = {
  /** The request event's id. */
  requestId: string
  /** The member's own Session, once delivery names it. */
  sessionId?: string
  prompt: string
  startedAt: number
  /** The member works in a Git worktree of its own: made with `isolation: "worktree"`, it keeps it for later work. */
  worktree?: true
  finish?: { at: number; status: MemberOutcome; text: string; activity?: import("./rpc/protocol").MemberActivity }
}

/** Why the auto preset's review admitted or blocked a call. */
export type ReviewMark = { reason: string; blocked: boolean }

export type TimelineRow =
  /**
   * `loopRun`: the message is that run of the branch's `/loop` (repeat.ts). `midTurn`: it came while a
   * turn ran, so the cut before it falls inside that turn, where no fork starts.
   */
  | { kind: "user"; key: string; text: string; skills?: string[]; images?: readonly ImageBlock[]; at: number; sequence: number; cut: number; loopRun?: number; midTurn?: true }
  | { kind: "assistant"; key: string; text: string; streaming: boolean; sequence?: number }
  /** `startedAt` is when the request began, which a thought under way counts from; `elapsedMs` is the time from it to the written thought. */
  | { kind: "thinking"; key: string; text: string; streaming: boolean; startedAt?: number; elapsedMs?: number }
  /** `review`: why the auto preset's review admitted or blocked the call; `sequence`: the call's `step/tool-use`. */
  | { kind: "tool"; key: string; callId: string; name: string; input: Record<string, unknown>; pending: boolean; result?: ToolResult; review?: ReviewMark; sequence?: number; startedAt?: number; durationMs?: number }
  | { kind: "line"; key: string; branchId: string; purpose: string; before?: string; failed?: boolean }
  | { kind: "line-ended"; key: string; issuer: "itself" | "operation" | "ancestor"; ancestor?: string }
  | { kind: "source-message"; key: string; from: string; steer: boolean; final: boolean; body: string }
  | { kind: "source-idle"; key: string; branch: string; status: string }
  | { kind: "source-ended"; key: string; branch: string }
  | { kind: "error"; key: string; text: string; turnId: string; turnEnd?: number }
  /** A `!` command the user ran, as its recorded input holds it. */
  | ({ kind: "shell"; key: string } & ShellRecord)
  | { kind: "stopped"; key: string }
  /** A turn Lacus cut off (see `interruptCause`): `turnEnd` is its `turn/end`, which carrying on answers. */
  | { kind: "interrupted"; key: string; cause: InterruptCause; turnId: string; turnEnd: number }
  /** A turn that completed, or that wrote files: its `turn/end` and when it came, how long it took, how many files it wrote and the tokens its model calls reported. */
  | { kind: "turn-summary"; key: string; turnId: string; sequence: number; at: number; outcome: "completed" | "failed" | "cancelled"; files: number; durationMs?: number; deliveries?: readonly DeliveredFile[]; usage?: UsageTotals }
  | { kind: "files-rewound"; key: string; count: number }
  /** The branch's `/loop` ended: why, and the reason the model gave when it ended it. */
  | { kind: "loop-ended"; key: string; reason: LoopEnd; note?: string }
  /** A context compaction started, completed, was skipped, failed or was cancelled. */
  | { kind: "compaction"; key: string; state: "running" | "completed" | "skipped" | "failed" | "cancelled"; strategy?: string; trigger?: string; reason?: string; error?: string; beforeTokens?: number; afterTokens?: number; entriesReplaced?: number; durationMs?: number }
  /** An automated pre-completion verification gate or independent Critic review finding from Intelligence Boost. */
  | { kind: "intelligence-audit"; key: string; stage: "verification-gate" | "critic-review" | "escalation-rescue"; items: readonly string[]; body: string }
  /** A token target (`+500k`) started, continued the line, or ended (budget.ts). */
  | ({ kind: "budget"; key: string } & BudgetNotice)
  /** A member's result came back: the request it answers, by the task's first line, with its result summary, duration and worktree mark. */
  | { kind: "member-result"; key: string; requestId: string; task: string; status: MemberOutcome; summary?: string; durationMs?: number; worktree?: true; activity?: import("./rpc/protocol").MemberActivity }

type UserRow = Extract<TimelineRow, { kind: "user" }>

export type TranscriptRows = {
  settled: readonly TimelineRow[]
  active: readonly TimelineRow[]
  readonly rows: readonly TimelineRow[]
}

/** A request's reasoning or answer while it is still arriving. */
type Stream = {
  index: number
  /** The request's committed deltas so far. */
  written: string
  /** Unicode scalar values in `written`, the unit of progress offsets. */
  writtenChars: number
  /** The latest unwritten tail and the offset it follows. */
  progress?: { text: string; offset: number }
}

export class Projection {
  rows: TimelineRow[] = []
  readonly messageHistory: string[] = []
  private settledLength = 0
  private settledRows: readonly TimelineRow[] = []
  private transcriptView: TranscriptRows | undefined
  private structuralRowsCache: readonly TimelineRow[] | undefined
  readonly backgroundTasks = new Map<string, BackgroundTask>()
  /** Work handed to team members, by request event id. */
  readonly members = new Map<string, MemberTask>()
  /** Highest event sequence applied. */
  cursor = 0
  /** The newest turn end on this line, the cut `/branch` and `+` use. */
  lastTurnEnd: number | undefined
  /** The model the branch last adopted (`context/configured`). */
  model: ModelId | undefined
  reasoningEffort: string | undefined
  serviceTier: string | undefined
  private answers = new Map<string, Stream>()
  private thoughts = new Map<string, Stream>()
  private requestStarts = new Map<string, number>()
  private answerParts = new Map<string, number>()
  private thoughtParts = new Map<string, number>()
  private tools = new Map<string, number>()
  /** Compaction rows started but not settled yet, by the start event's sequence. */
  private compactionRows = new Map<number, number>()
  /** Why the auto preset's review admitted or blocked a call, by call id; kept when older history rebuilds the projection. */
  autoReviews = new Map<string, ReviewMark>()
  /** The files `write` and `edit` changed in the turn under way. */
  private turnWrites = new Set<string>()
  /** The tokens each turn's model calls reported, until its `turn/end`. */
  private turnUsage = new Map<string, UsageTotals>()
  private turnToolSteps = 0
  private turnDeliveries = new Map<string, DeliveredFile>()
  private presentCalls = new Set<string>()
  /**
   * The turn under way and when its `turn/start` came. Inputs mark no start: an
   * appended one, such as the client snapshot written on attach, opens no turn.
   */
  private turnStart: { turnId: string; at: number } | undefined
  private lines = new Map<string, number>()
  /** `ask_user` calls whose batch has no `step/tool-result` yet, oldest first. */
  private asks: Array<{ requestId: string; callId: string; questions: AskQuestion[] }> = []
  /**
   * Messages the server holds in the queue: written, not yet adopted, not withdrawn.
   * Each enters the transcript at its `input/applied`, as the TUI's does, so the
   * transcript keeps the order the model reads and a withdrawn one never shows.
   */
  private held = new Map<string, { input: QueuedInput; row: UserRow; position: number }>()
  /** The branch's goal, folded from its events (goal.ts). */
  readonly goalFold = new GoalFold()
  /** The branch's task list and plan mode, folded from its events (planning.ts). */
  readonly planningFold = new PlanningFold()
  /** The branch's `/loop`, folded from its events (repeat.ts). */
  readonly repeatFold = new RepeatFold()
  /** The branch's token target, folded from its events (budget.ts). */
  readonly budgetFold = new BudgetFold()
  /** `exit_plan_mode` calls whose batch has no `step/tool-result` yet, oldest first. */
  private plans: Array<{ requestId: string; callId: string; plan: string }> = []

  /** The goal in force on this branch. */
  get goal(): Goal | undefined {
    return this.goalFold.goal()
  }

  /** The `/loop` in force on this branch. */
  get loop(): Loop | undefined {
    return this.repeatFold.loop()
  }

  /** The token target the branch is working toward. */
  get budget(): TokenTarget | undefined {
    return this.budgetFold.target()
  }

  /** When the turn under way started, by its `turn/start`. */
  get turnStartedAt(): number | undefined {
    return this.turnStart?.at
  }

  /** The messages still queued on this branch, oldest first. */
  queued(): readonly QueuedInput[] {
    return [...this.held.values()].sort((left, right) => left.position - right.position).map((entry) => entry.input)
  }

  /** The waiting `ask_user` calls of this branch: named by batch `requestId` and call id. */
  waiting(): readonly { requestId: string; callId: string; questions: AskQuestion[] }[] {
    return this.asks
  }

  /** The waiting `exit_plan_mode` calls of this branch: named by batch `requestId` and call id. */
  reviews(): readonly { requestId: string; callId: string; plan: string }[] {
    return this.plans
  }

  /** Applies one event; false when it was already applied. */
  apply(event: SessionEvent, visible = true): boolean {
    if (event.sequence <= this.cursor) return false
    this.cursor = event.sequence
    this.goalFold.apply(event)
    this.planningFold.apply(event)
    this.repeatFold.apply(event)
    this.budgetFold.apply(event)
    const content = event.content
    switch (content.kind) {
      case "exec-started": {
        const row = this.rows.find((item) => item.kind === "tool" && item.callId === content.callId)
        const command = row?.kind === "tool" ? row.input.command : undefined
        this.backgroundTasks.set(content.taskId, {
          taskId: content.taskId,
          callId: content.callId,
          label: typeof command === "string" && command !== "" ? command : content.description,
          startedAt: event.createAt,
        })
        break
      }
      case "exec-ended": {
        const task = this.backgroundTasks.get(content.taskId)
        if (task) this.backgroundTasks.set(content.taskId, { ...task, finish: { at: event.createAt, status: content.status, result: content.result } })
        break
      }
      case "member-request": {
        const sessionId = content.sessionId
        // A member made with its own worktree keeps working there for later work too.
        const worktree = content.worktree === true
          || (sessionId !== undefined && [...this.members.values()].some((task) => task.sessionId === sessionId && task.worktree === true))
        this.members.set(event.id, {
          requestId: event.id,
          prompt: content.prompt,
          startedAt: event.createAt,
          ...(sessionId === undefined ? {} : { sessionId }),
          ...(worktree ? { worktree: true as const } : {}),
        })
        break
      }
      case "member-delivered": {
        // Deliveries of a cancel, close or message name their own operation, not a request.
        const task = this.members.get(content.opEventId)
        if (task === undefined || task.finish !== undefined) break
        this.members.set(content.opEventId, content.error === undefined
          ? { ...task, sessionId: content.sessionId }
          : { ...task, finish: { at: event.createAt, status: "failed", text: content.error } })
        break
      }
      case "member-result": {
        const task = this.members.get(content.requestEventId)
        const text = content.reason === undefined ? content.text : `${content.reason}\n${content.text}`.trim()
        if (task !== undefined) {
          this.members.set(content.requestEventId, {
            ...task,
            sessionId: content.sessionId,
            finish: {
              at: event.createAt,
              status: content.status,
              text,
              ...(content.activity === undefined ? {} : { activity: content.activity }),
            },
          })
        }
        if (visible) {
          const summary = resultSummary(text)
          const durationMs = task === undefined ? undefined : Math.max(0, event.createAt - task.startedAt)
          this.push({
            kind: "member-result",
            key: `member-result-${event.sequence}`,
            requestId: content.requestEventId,
            task: firstLine(task?.prompt ?? ""),
            status: content.status,
            ...(summary === undefined ? {} : { summary }),
            ...(durationMs === undefined ? {} : { durationMs }),
            ...(task?.worktree === true ? { worktree: true as const } : {}),
            ...(content.activity === undefined ? {} : { activity: content.activity }),
          })
        }
        break
      }
      case "input":
        if (content.user !== undefined) {
          const text = content.text ?? ""
          const run = loopRun(content.blocks)
          this.held.set(event.id, {
            input: { id: event.id, text, skills: content.skills, user: content.user },
            position: event.queuePosition ?? event.sequence,
            row: {
              kind: "user",
              key: `user-${event.sequence}`,
              text,
              skills: content.skills,
              ...(content.images === undefined ? {} : { images: content.images }),
              at: event.createAt,
              sequence: event.sequence,
              cut: Math.max(0, event.sequence - 1),
              ...(run === undefined ? {} : { loopRun: run }),
              ...(this.turnStart === undefined ? {} : { midTurn: true as const }),
            },
          })
        }
        break
      case "input-applied": {
        const entry = this.held.get(content.inputId)
        this.held.delete(content.inputId)
        if (entry !== undefined) {
          if (entry.row.text.trim() !== "") this.messageHistory.push(entry.row.text)
          if (visible) this.push(entry.row)
        }
        break
      }
      case "input-deleted":
        this.held.delete(content.inputId)
        break
      case "source-input": {
        const shell = parseShellRecord(content.text)
        if (shell !== undefined) {
          if (visible) this.push({ kind: "shell", key: `shell-${event.sequence}`, ...shell })
          break
        }
        const ended = loopEnded(content.blocks)
        if (ended !== undefined) {
          if (visible) this.push({ kind: "loop-ended", key: `loop-ended-${event.sequence}`, ...ended })
          break
        }
        const budget = budgetNotice(content.blocks)
        if (budget !== undefined) {
          if (visible) this.push({ kind: "budget", key: `budget-${event.sequence}`, ...budget })
          break
        }
        const audit = intelligenceAuditNotice(content.blocks)
        if (audit !== undefined) {
          if (visible) this.push({ kind: "intelligence-audit", key: `audit-${event.sequence}`, ...audit })
          break
        }
        const notice = branchNotice(content.text, content.mode) ?? rewindNotice(content.text)
        if (visible && notice !== undefined) this.push({ ...notice, key: `notice-${event.sequence}` })
        break
      }
      case "branch-create": {
        if (!visible) break
        const at = content.at ?? event.sequence
        const message = this.rows.find((row) => row.kind === "user" && row.cut === at)
        const before = message?.kind === "user" ? clipFirstLine(message.text) : undefined
        this.lines.set(content.branchId, this.push({
          kind: "line",
          key: `line-${event.sequence}`,
          branchId: content.branchId,
          purpose: firstLine(content.prompt),
          ...(before === undefined ? {} : { before }),
        }))
        break
      }
      case "branch-create-failed": {
        const index = this.lines.get(content.branchId)
        if (index !== undefined) this.update(index, { failed: true })
        break
      }
      case "branch-end": {
        if (!visible) break
        const ancestor = content.ancestor
        this.push({
          kind: "line-ended",
          key: `line-ended-${event.sequence}`,
          issuer: ancestor !== undefined ? "ancestor" : content.source.kind === "tool" ? "itself" : "operation",
          ...(ancestor === undefined ? {} : { ancestor }),
        })
        break
      }
      case "model-start":
        this.requestStarts.set(content.requestId, event.createAt)
        break
      case "thinking": {
        if (!visible) break
        const thought = this.openThinking(content.requestId)
        commit(thought, content.delta)
        const start = this.requestStarts.get(content.requestId)
        this.update(thought.index, { text: shown(thought), ...(start === undefined ? {} : { elapsedMs: Math.max(0, event.createAt - start) }) }, true)
        break
      }
      case "text": {
        if (!visible) break
        this.closeThinking(content.requestId)
        const answer = this.openAnswer(content.requestId)
        const row = this.rows[answer.index]
        const firstChunk = row?.kind === "assistant" && row.sequence === undefined
        commit(answer, content.delta)
        this.update(answer.index, { text: shown(answer), ...(firstChunk ? { sequence: event.sequence } : {}) }, !firstChunk)
        break
      }
      case "tool-use":
        this.closeThinking(content.requestId)
        this.closeAnswer(content.requestId)
        this.requestStarts.delete(content.requestId)
        if (this.turnStart !== undefined) this.turnToolSteps += 1
        if (visible) {
          const review = this.autoReviews.get(content.callId)
          this.tools.set(content.callId, this.push({ kind: "tool", key: `tool-${event.sequence}-${content.callId}`, callId: content.callId, name: content.name, input: content.input, pending: true, sequence: event.sequence, startedAt: event.createAt, ...(review === undefined ? {} : { review }) }))
        }
        if (content.name === "present") this.presentCalls.add(content.callId)
        break
      case "tool-call":
        for (const ask of content.asks) this.asks.push({ requestId: content.requestId, callId: ask.callId, questions: ask.questions })
        for (const plan of content.plans) this.plans.push({ requestId: content.requestId, callId: plan.callId, plan: plan.plan })
        break
      case "tool-completed":
        this.completeTool(content.callId, content.result, event.createAt)
        break
      case "tool-result":
        for (const result of content.results) {
          this.completeTool(result.callId, result.result, event.createAt)
          if (this.presentCalls.delete(result.callId) && !result.result.isError) {
            for (const file of result.result.deliveredFiles ?? []) this.turnDeliveries.set(file.path, file)
          }
        }
        this.asks = this.asks.filter((ask) => ask.requestId !== content.requestId || !content.results.some((result) => result.callId === ask.callId))
        this.plans = this.plans.filter((plan) => plan.requestId !== content.requestId || !content.results.some((result) => result.callId === plan.callId))
        break
      case "model-end":
        this.closeThinking(content.requestId)
        this.closeAnswer(content.requestId)
        this.requestStarts.delete(content.requestId)
        // A request the service found unfinished on loading ends its turn the same way, which says so.
        if (visible && content.error !== undefined && content.error !== RELOADING) {
          this.push({ kind: "error", key: `error-${event.sequence}`, text: content.error, turnId: content.turnId })
        }
        break
      case "usage":
        this.turnUsage.set(content.turnId, addUsage(this.turnUsage.get(content.turnId), content.usage))
        break
      case "turn-start":
        this.turnStart = { turnId: content.turnId, at: event.createAt }
        this.turnToolSteps = 0
        break
      case "turn-end": {
        const start = this.turnStart
        const startedAt = start !== undefined && start.turnId === content.turnId ? start.at : undefined
        this.lastTurnEnd = event.sequence
        for (const requestId of [...this.thoughts.keys()]) this.closeThinking(requestId)
        for (const requestId of [...this.answers.keys()]) this.closeAnswer(requestId)
        this.requestStarts.clear()
        this.answerParts.clear()
        this.thoughtParts.clear()
        const cause = interruptCause(content)
        if (visible && cause !== undefined) this.push({ kind: "interrupted", key: `interrupted-${event.sequence}`, cause, turnId: content.turnId, turnEnd: event.sequence })
        else if (visible && content.outcome === "failed") {
          const text = content.error ?? ""
          let duplicate = this.rows.length - 1
          for (; duplicate >= this.settledLength; duplicate--) {
            const row = this.rows[duplicate]
            if (row?.kind === "error" && row.turnId === content.turnId && row.text === text) break
          }
          if (duplicate >= this.settledLength) this.update(duplicate, { turnEnd: event.sequence })
          else this.push({ kind: "error", key: `error-${event.sequence}`, text, turnId: content.turnId, turnEnd: event.sequence })
        } else if (visible && content.outcome === "cancelled") this.push({ kind: "stopped", key: `stopped-${event.sequence}` })
        const usage = this.turnUsage.get(content.turnId)
        this.turnUsage.delete(content.turnId)
        if (visible && (content.outcome === "completed" || this.turnWrites.size > 0 || this.turnDeliveries.size > 0)) {
          this.push({
            kind: "turn-summary",
            key: `turn-summary-${event.sequence}`,
            turnId: content.turnId,
            sequence: event.sequence,
            at: event.createAt,
            outcome: content.outcome,
            files: this.turnWrites.size,
            ...(this.turnDeliveries.size === 0 ? {} : { deliveries: [...this.turnDeliveries.values()] }),
            ...(startedAt === undefined ? {} : { durationMs: event.createAt - startedAt }),
            ...(usage === undefined ? {} : { usage }),
          })
        }
        this.turnWrites.clear()
        this.turnDeliveries.clear()
        this.presentCalls.clear()
        this.turnStart = undefined
        this.turnToolSteps = 0
        this.settledLength = this.rows.length
        break
      }
      case "context-configured":
        this.model = content.model
        this.reasoningEffort = content.reasoningEffort
        this.serviceTier = content.serviceTier
        break
      case "compaction-start": {
        if (!visible) break
        const index = this.push({
          kind: "compaction",
          key: `compaction-${event.sequence}`,
          state: "running",
          ...(content.strategy === undefined ? {} : { strategy: content.strategy }),
          ...(content.trigger === undefined ? {} : { trigger: content.trigger }),
        })
        this.compactionRows.set(event.sequence, index)
        break
      }
      case "compaction": {
        const start = content.start
        const index = start === undefined ? undefined : this.compactionRows.get(start)
        if (start !== undefined) this.compactionRows.delete(start)
        const fields = {
          state: content.status,
          ...(content.strategy === undefined ? {} : { strategy: content.strategy }),
          ...(content.trigger === undefined ? {} : { trigger: content.trigger }),
          ...(content.reason === undefined ? {} : { reason: content.reason }),
          ...(content.error === undefined ? {} : { error: content.error }),
          ...(content.beforeTokens === undefined ? {} : { beforeTokens: content.beforeTokens }),
          ...(content.afterTokens === undefined ? {} : { afterTokens: content.afterTokens }),
          ...(content.entriesReplaced === undefined ? {} : { entriesReplaced: content.entriesReplaced }),
          ...(content.durationMs === undefined ? {} : { durationMs: content.durationMs }),
        }
        if (index !== undefined && this.rows[index]?.kind === "compaction") {
          this.update(index, fields)
        } else if (visible) {
          this.push({ kind: "compaction", key: `compaction-${event.sequence}`, ...fields })
        }
        break
      }
      case "other":
        break
    }
    return true
  }

  /** Shows a request's output that is not written yet. */
  progress(progress: ModelProgress): void {
    const requestId = progress.requestId
    if (requestId === undefined || !this.requestStarts.has(requestId)) return
    if (progress.thinking !== "") {
      const thought = this.openThinking(requestId)
      thought.progress = { text: progress.thinking, offset: progress.thinkingOffset }
      this.update(thought.index, { text: shown(thought) }, true)
    } else {
      const thought = this.thoughts.get(requestId)
      if (thought !== undefined && thought.progress !== undefined) {
        thought.progress = undefined
        this.update(thought.index, { text: shown(thought) }, true)
      }
    }
    if (progress.text !== "") {
      const thought = this.thoughts.get(requestId)
      if (
        progress.thinking === ""
        && thought !== undefined
        && thought.writtenChars >= progress.thinkingOffset
      ) {
        this.closeThinking(requestId)
      }
      const answer = this.openAnswer(requestId)
      answer.progress = { text: progress.text, offset: progress.textOffset }
      this.update(answer.index, { text: shown(answer) }, true)
    } else {
      const answer = this.answers.get(requestId)
      if (answer !== undefined && answer.progress !== undefined) {
        answer.progress = undefined
        this.update(answer.index, { text: shown(answer) }, true)
      }
    }
  }

  restoreProgress(progress: ModelProgress): void {
    if (progress.requestId !== undefined && this.requestStarts.has(progress.requestId)) this.progress(progress)
  }

  /** A call still waiting for its result: its tool's name and input. */
  pendingTool(callId: string): { name: string; input: Record<string, unknown> } | undefined {
    const index = this.tools.get(callId)
    const row = index === undefined ? undefined : this.rows[index]
    return row?.kind === "tool" ? { name: row.name, input: row.input } : undefined
  }

  /** Records why the auto preset's review admitted or blocked `callId`; true when a shown row changed. */
  applyReview(callId: string, reason: string, blocked: boolean): boolean {
    const known = this.autoReviews.get(callId)
    if (known?.reason === reason && known.blocked === blocked) return false
    const review = { reason, blocked }
    this.autoReviews.set(callId, review)
    let index = this.tools.get(callId)
    if (index === undefined) {
      for (let i = this.rows.length - 1; i >= 0; i -= 1) {
        const row = this.rows[i]!
        if (row.kind === "tool" && row.callId === callId) {
          index = i
          break
        }
      }
    }
    if (index === undefined) return false
    this.update(index, { review })
    return true
  }

  private push(row: TimelineRow): number {
    this.transcriptView = undefined
    this.structuralRowsCache = undefined
    this.rows.push(row)
    return this.rows.length - 1
  }

  private update(index: number, patch: Partial<TimelineRow>, streamingOnly = false): void {
    this.transcriptView = undefined
    if (!streamingOnly) this.structuralRowsCache = undefined
    this.rows[index] = { ...this.rows[index]!, ...patch } as TimelineRow
    if (index < this.settledLength) this.settledRows = []
  }

  /** Rows snapshot whose reference stays stable across streaming text/thinking deltas. */
  structuralRows(): readonly TimelineRow[] {
    return this.structuralRowsCache ??= this.rows.slice()
  }

  /** Live accumulated token usage for the turn currently in progress, if any. */
  activeTurnUsage(): UsageTotals | undefined {
    const active = this.turnStart
    return active === undefined ? undefined : this.turnUsage.get(active.turnId)
  }

  /** Number of tool calls initiated in the turn currently in progress. */
  activeTurnSteps(): number {
    return this.turnStart === undefined ? 0 : this.turnToolSteps
  }

  transcript(): TranscriptRows {
    if (this.transcriptView !== undefined) return this.transcriptView
    if (this.settledRows.length !== this.settledLength) this.settledRows = this.rows.slice(0, this.settledLength)
    const settled = this.settledRows
    const active = this.rows.slice(this.settledLength)
    let combined: readonly TimelineRow[] | undefined
    return this.transcriptView = {
      settled, active,
      get rows() { return combined ??= settled.length === 0 ? active : active.length === 0 ? settled : settled.concat(active) },
    }
  }

  private openThinking(requestId: string): Stream {
    let thought = this.thoughts.get(requestId)
    if (thought === undefined) {
      const startedAt = this.requestStarts.get(requestId)
      const part = this.thoughtParts.get(requestId) ?? 0
      this.thoughtParts.set(requestId, part + 1)
      thought = { index: this.push({ kind: "thinking", key: `thinking-${requestId}-${part}`, text: "", streaming: true, ...(startedAt === undefined ? {} : { startedAt }) }), written: "", writtenChars: 0 }
      this.thoughts.set(requestId, thought)
    }
    return thought
  }

  private openAnswer(requestId: string): Stream {
    let answer = this.answers.get(requestId)
    if (answer === undefined) {
      const part = this.answerParts.get(requestId) ?? 0
      this.answerParts.set(requestId, part + 1)
      answer = { index: this.push({ kind: "assistant", key: `assistant-${requestId}-${part}`, text: "", streaming: true }), written: "", writtenChars: 0 }
      this.answers.set(requestId, answer)
    }
    return answer
  }

  /** A thought settles when the request moves on: progress never written (an interrupted thought) goes. */
  private closeThinking(requestId: string): void {
    const thought = this.thoughts.get(requestId)
    if (thought === undefined) return
    this.thoughts.delete(requestId)
    this.update(thought.index, { text: thought.written, streaming: false })
  }

  private closeAnswer(requestId: string): void {
    const answer = this.answers.get(requestId)
    if (answer === undefined) return
    this.answers.delete(requestId)
    this.update(answer.index, { text: answer.written, streaming: false })
  }

  private completeTool(callId: string, result: ToolResult, completedAt: number): void {
    const index = this.tools.get(callId)
    if (index === undefined) return
    this.tools.delete(callId)
    const row = this.rows[index]!
    if (row.kind === "tool" && fileChangeKind(row.name) !== undefined) {
      for (const path of result.filesWritten ?? []) this.turnWrites.add(path)
    }
    this.update(index, { pending: false, result, ...(row.kind === "tool" && row.startedAt !== undefined ? { durationMs: Math.max(0, completedAt - row.startedAt) } : {}) })
  }
}

type BranchNotice =
  | { kind: "source-message"; from: string; steer: boolean; final: boolean; body: string }
  | { kind: "source-idle"; branch: string; status: string }
  | { kind: "source-ended"; branch: string }

/** The record of an undone turn: one line per restored or removed file. */
function rewindNotice(text: string): { kind: "files-rewound"; count: number } | undefined {
  if (!text.startsWith("<lacus-file-rewind>")) return undefined
  const lines = elementBody(text, "</lacus-file-rewind>").split("\n").filter((line) => line.trim() !== "")
  return { kind: "files-rewound", count: lines.length }
}

type IntelligenceAuditNotice = {
  stage: "verification-gate" | "critic-review" | "escalation-rescue"
  items: readonly string[]
  body: string
}

/** Extracts an automated Intelligence Boost verification gate, Critic review, or Escalation rescue block, stripping raw XML tags and boilerplate. */
function intelligenceAuditNotice(blocks: readonly { text: string }[]): IntelligenceAuditNotice | undefined {
  for (const block of blocks) {
    const trimmed = block.text.trim()
    let stage: "verification-gate" | "critic-review" | "escalation-rescue" | undefined
    let closeTag = ""
    if (trimmed.startsWith("<lacus-verification-gate>")) {
      stage = "verification-gate"
      closeTag = "</lacus-verification-gate>"
    } else if (trimmed.startsWith("<lacus-critic-review>")) {
      stage = "critic-review"
      closeTag = "</lacus-critic-review>"
    } else if (trimmed.startsWith("<lacus-escalation-rescue>")) {
      stage = "escalation-rescue"
      closeTag = "</lacus-escalation-rescue>"
    }
    if (stage === undefined) continue
    const rawBody = elementBody(trimmed, closeTag).trim()
    const lines = rawBody.split("\n")
    const filtered = lines.filter((line, index) => {
      const t = line.trim()
      if (index === 0 && (
        t.startsWith("Pre-completion verification gate paused finalization")
        || t.startsWith("An independent pre-delivery audit")
        || t.startsWith("Consecutive verification failures")
      )) return false
      if (t.startsWith("Resolve these items, verify with real command output")
        || t.startsWith("Inspect the actual files to verify each finding")
        || t.startsWith("Follow the verified root cause above")) return false
      return true
    })
    const body = filtered.join("\n").trim()
    if (body === "") continue
    const items: string[] = []
    for (const line of body.split("\n")) {
      const numbered = line.match(/^\s*\d+\.\s+(.*)$/)
      if (numbered !== null) {
        items.push(numbered[1]!.trim())
      } else if (items.length > 0 && line.trim() !== "") {
        items[items.length - 1] = `${items[items.length - 1]}\n${line.trimEnd()}`
      }
    }
    return { stage, items, body }
  }
  return undefined
}

function branchNotice(text: string, mode: string | undefined): BranchNotice | undefined {
  if (text.startsWith("<lacus-branch-message")) {
    const from = attr(text, "from")
    if (from === undefined) return undefined
    return {
      kind: "source-message",
      from,
      steer: mode === "steer",
      final: attr(text, "final") !== undefined,
      body: oneLine(unescape(elementBody(text, "</lacus-branch-message>"))),
    }
  }
  if (text.startsWith("<lacus-branch-idle")) {
    const branch = attr(text, "branch")
    if (branch === undefined) return undefined
    return { kind: "source-idle", branch, status: attr(text, "status") ?? "idle" }
  }
  if (text.startsWith("<lacus-branch-ended")) {
    const branch = attr(text, "branch")
    return branch === undefined ? undefined : { kind: "source-ended", branch }
  }
  return undefined
}

function firstLine(text: string): string {
  return text.split("\n")[0]?.trim() ?? ""
}

const MEMBER_SUMMARY_CHARS = 180

function resultSummary(text: string): string | undefined {
  const line = oneLine(text)
  if (line === "") return undefined
  const characters = [...line]
  return (characters.length <= MEMBER_SUMMARY_CHARS ? line : characters.slice(0, MEMBER_SUMMARY_CHARS).join("")).trimEnd()
}

function clipFirstLine(text: string): string {
  const line = firstLine(text)
  const characters = [...line]
  return characters.length <= 40 ? line : `${characters.slice(0, 40).join("")}…`
}

function oneLine(text: string): string {
  return text.split(/\s+/u).filter(Boolean).join(" ")
}

function unescape(text: string): string {
  return text.replaceAll("&lt;", "<").replaceAll("&gt;", ">").replaceAll("&amp;", "&")
}

function attr(text: string, name: string): string | undefined {
  const close = text.indexOf(">")
  const head = close < 0 ? text : text.slice(0, close)
  const needle = `${name}="`
  const start = head.indexOf(needle)
  if (start < 0) return undefined
  const from = start + needle.length
  const end = head.indexOf("\"", from)
  return end < 0 ? undefined : head.slice(from, end)
}

function elementBody(text: string, close: string): string {
  const newline = text.indexOf("\n")
  const body = newline < 0 ? "" : text.slice(newline + 1)
  const end = body.indexOf(close)
  return end < 0 ? body : body.slice(0, end)
}

function commit(stream: Stream, delta: string): void {
  stream.written += delta
  stream.writtenChars += [...delta].length
}

/**
 * Committed text plus the part of the latest progress it has not overtaken.
 * Progress that runs ahead of the committed deltas waits for the next notice.
 */
function shown(stream: Stream): string {
  const progress = stream.progress
  if (progress === undefined) return stream.written
  const overlap = stream.writtenChars - progress.offset
  if (overlap < 0) return stream.written
  const tail = [...progress.text]
  if (overlap >= tail.length) {
    stream.progress = undefined
    return stream.written
  }
  return stream.written + tail.slice(overlap).join("")
}

/** `sum` with one more call's tokens; an optional count stays absent until a call reports it. */
export function addUsage(sum: UsageTotals | undefined, call: TokenCounts): UsageTotals {
  const optional = (key: "cacheReadTokens" | "cacheWriteTokens" | "cacheWrite1hTokens" | "reasoningTokens") => {
    const left = sum?.[key]
    const right = call[key]
    return left === undefined && right === undefined ? {} : { [key]: (left ?? 0) + (right ?? 0) }
  }
  const cachePromptTokens = call.cacheReadTokens === undefined ? sum?.cachePromptTokens : (sum?.cachePromptTokens ?? 0) + call.promptTokens
  return {
    calls: (sum?.calls ?? 0) + 1,
    promptTokens: (sum?.promptTokens ?? 0) + call.promptTokens,
    completionTokens: (sum?.completionTokens ?? 0) + call.completionTokens,
    totalTokens: (sum?.totalTokens ?? 0) + call.totalTokens,
    ...optional("cacheReadTokens"),
    ...optional("cacheWriteTokens"),
    ...optional("cacheWrite1hTokens"),
    ...optional("reasoningTokens"),
    ...(cachePromptTokens === undefined ? {} : { cachePromptTokens }),
  }
}
