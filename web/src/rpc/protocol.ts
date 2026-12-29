/**
 * App Server protocol v3: the methods and notifications the web workspace uses.
 *
 * Hand-written from `crates/lacus-app-server/src/protocol.rs` and
 * `tree_protocol.rs`. Values of these types come only from the readers in
 * `read.ts`; the rest of the app uses them as they are.
 */

export const PROTOCOL_VERSION = 3

/** The Session's main line; other branches are its lines. */
export const MAIN_BRANCH = "main"

export type ModelId = { providerId: string; modelId: string }

export type HelloResult = {
  instanceId: string
  serverVersion: string
  protocolVersion: number
  /** Methods and capabilities this connection may use (v3 always sends the list). */
  features: string[]
}

/** `session.summaries`: SessionInfo flattened with the summary fields. */
export type SessionSummary = {
  sessionId: string
  cwd: string
  model: ModelId
  /** Unix milliseconds. */
  createdAt: number
  running: boolean
  sequence: number
  /** Approvals waiting on the operator across the Session's lines; absent when none. */
  pendingApprovals?: number
  preview?: string
  title?: string
  titleRevision?: number
  /** Unix milliseconds of the last main-branch event. */
  updatedAt: number
  archived?: boolean
  /** The leader of a Collaboration member, which Lacus created for its own work. */
  parentSessionId?: string
}

export type CreateResult = { sessionId: string; model: ModelId; sequence: number }

export type HistoryPage = {
  events: SessionEvent[]
  through: number
  nextAfter: number
  nextBefore?: number
  done: boolean
}

export type SessionSearchHit = { sessionId: string; sequence: number; snippet: string }

/** `session.stats`: model usage across the store's Sessions by local day, oldest first, and its longest completed turn. */
export type SessionStats = { today: string; days: UsageDay[]; longestTurnMs?: number; requests: RequestUsage[]; hours: RequestUsage[]; models: UsageModel[] }
export type UsageDay = { date: string; tokens: number }
/** `session.stats`: the requests one provider's model got in a local day, or with `hour` in one hour of it. Empty ids: the call was not recorded. */
export type RequestUsage = {
  date: string; hour?: number; providerId: string; modelId: string
  requests: number; completed: number; failed: number
  tokens: number; promptTokens: number; completionTokens: number; cacheReadTokens: number; cacheWriteTokens: number; cacheWrite1hTokens?: number
  /** Completion tokens spent on reasoning, across the requests. */
  reasoningTokens: number
  /** The prompt tokens of the requests that reported cache reads. */
  cachePromptTokens: number
  /** Completion tokens of the completed requests that produced some, and the time from their calls to their output's end. */
  outputTokens: number; outputMs: number
}
/** US dollars per million tokens. */
export type UsagePrice = { input: number; output: number; cacheRead?: number; cacheWrite?: number; cacheWrite1h?: number }
export type UsageModel = { providerId: string; modelId: string; providerName?: string; modelName?: string; price?: UsagePrice }

/** `session.prompts`: an operator message the main line took, by its `input/message` sequence, with the start of its text. */
export type SessionPrompt = { sequence: number; createAt: number; preview: string }
/** `session.prompts`: a chapter a `mark_chapter` call marked on the main line, by the call's `step/tool-use` sequence. */
export type SessionChapter = { sequence: number; createAt: number; title: string; summary?: string }
/** `session.prompts`: the main line's messages and chapters, each oldest first; a daemon from before chapters lists none. */
export type SessionPromptList = { prompts: SessionPrompt[]; chapters: SessionChapter[] }

export type ModelUpdateResult = { model: ModelId; outcome: string }

/** `provider.list` entry; the reply carries no credentials. */
export type ProviderSummary = {
  providerId: string
  displayName: string
  enabled: boolean
  credentialConfigured: boolean
}

export type ProviderModel = {
  id: string
  name: string
  /** Set when the model cannot be selected right now. */
  unavailableReason?: string
  /** The reasoning effort values the model accepts, when it advertises reasoning preferences. */
  reasoningEfforts?: string[]
  /** The catalog-declared default/recommended reasoning effort, when explicitly declared. */
  defaultReasoningEffort?: string
  /** The model's context window in tokens, when declared. */
  contextWindow?: number
  /** The model's maximum output tokens, when declared. */
  maxOutputTokens?: number
  /** US dollars per million tokens, from the catalog's metadata pricing or raw cost. */
  price?: UsagePrice
  /** Input size from which the catalog charges a higher long-context price. */
  longContextThreshold?: number
  /** Service tier values the model accepts, when it advertises service tiers. */
  serviceTiers?: string[]
}

export type ProviderCatalog = {
  models: ProviderModel[]
  disabledModelIds: string[]
}

export type ApprovalDecision = "allow" | "deny"

export type BranchSource =
  | { kind: "tool"; turnId: string; requestId: string; callId: string }
  | { kind: "host"; operationId: string }

export type DeliveredFile = { path: string; description?: string }

export type ToolResult = {
  /** Text the model read. */
  text: string
  /** The result's pictures, as keys of `toolImage` (`tool-images.ts`). */
  images?: string[]
  isError: boolean
  /** The edit tool's display diff (`structuredContent.diff`). */
  diff?: string
  /** The operator's decision on an `exit_plan_mode` plan (`structuredContent.approved`). */
  approved?: boolean
  /** The files the call declared writing (`fileWritten` effects). */
  filesWritten?: string[]
  deliveredFiles?: DeliveredFile[]
  /** An `ask_user` call's answers, in question order (`structuredContent.answers`), and whether the user declined. */
  answers?: Array<{ selected: string[]; custom?: string }>
  declined?: boolean
  /** The terminal a `terminal_run` call started, stopped or closed (`structuredContent.terminalId` and `.title`). */
  terminal?: { id: string; title: string }
}

export type ExecStatus = "completed" | "failed" | "cancelled"

/** The Timeline facts the projection folds; every other kind is `other`. */
export type RawBlock = { text: string; key?: string; retire: boolean }

/** A user message as the server holds it: content blocks forwarded unchanged to `session.input.withdraw`. */
export type UserInput = { content: Array<Record<string, unknown>> }

/** A base64 image content block, as the server's `ContentBlock::Image` reads it. */
export type ImageBlock = { type: "image"; source: { type: "base64"; mediaType: string; data: string } }

export type DraftFile = { name: string; text: string; pdfBase64?: string; officeBase64?: string }
/** Images as content blocks; pasted text and UTF-8 files stored as Session attachments. */
export type DraftAttachments = { images: ImageBlock[]; pastes: string[]; files?: DraftFile[] }

/** A file or directory the `@` mention picker offers: its path under the workspace and its absolute path. */
export type FileCandidate = { relativePath: string; absolutePath: string; dir: boolean }

/** `session.files.read`: a file of the Session's workspace as the file pane shows it, with the line its link named. */
export type FileView = {
  path: string
  relativePath?: string
  line?: number
  endLine?: number
} & (
  | { kind: "directory" }
  | { kind: "binary"; size: number; modified?: number }
  | { kind: "image"; size: number; modified?: number; mime: string; data: string }
  | { kind: "text"; size: number; modified?: number; text: string; truncated: boolean; lossy: boolean; editable: boolean; revision?: string; converted?: string }
)

/** The session permission presets, named as the server's `PermissionPreset` serializes them. */
export type PermissionPreset = "read-only" | "ask" | "workspace-write" | "auto" | "full-access"

/** The preset and explicit tool exceptions of `main`. */
export type PermissionPolicy = {
  preset: PermissionPreset
  allowedTools: string[]
  disallowedTools: string[]
}

/** `session.permission.get`: the policy of `main` and the version a change must expect. */
export type PermissionState = { version: number; policy: PermissionPolicy }

/** A message the server holds in the queue of a running branch. */
export type QueuedInput = { id: string; text: string; skills?: string[]; user: UserInput }

/** The steer input a withdraw with a replacement wrote, which arrives as its own event. */
export type SteerRef = { inputId: string; sequence: number }
/** `session.input.withdraw`: the queued input was removed, or the server had already adopted it; a steer adds the replacement it wrote. */
export type WithdrawResult = { status: "deleted" | "notHeld"; steer?: SteerRef }
export type QueueEditResult = { status: "edited"; inputId?: string } | { status: "notHeld" }

export type MemberOutcome = "completed" | "failed" | "cancelled"

/** Structured factual activity observed from a collaboration member before it settled. */
export type MemberActivity = {
  editedFiles: string[]
  execRuns: string[]
  unresolvedDiagnostics: string[]
  verifiedAfterLastEdit: boolean
  sharedCwd: boolean
  worktreeBranch?: string
  worktreeCommits?: number
  worktreeUncommitted?: number
}

/** Most recent Intelligence Boost Gate/Critic/Escalation audit outcome observed on a session. */
export type LastAuditOutcome = {
  phase: "gate" | "critic" | "escalation"
  verdict: string
  model?: string
  toolSteps?: number
  durationMs?: number
  gapsCount?: number
  at: number
}

/** The Timeline facts the projection folds; every other kind is `other`. */
export type EventContent =
  | { kind: "input"; text?: string; user?: UserInput; skills?: string[]; images?: ImageBlock[]; blocks: RawBlock[] }
  | { kind: "source-input"; text: string; mode?: string; blocks: RawBlock[] }
  /** `mode`: how the input was taken; `steer` joins the running turn. */
  | { kind: "input-applied"; inputId: string; mode?: string }
  | { kind: "input-deleted"; inputId: string }
  | { kind: "permission-changed"; policy: PermissionPolicy }
  | { kind: "branch-start" }
  | { kind: "session-forked" }
  | { kind: "branch-create"; branchId: string; at: number | undefined; prompt: string; source: BranchSource }
  | { kind: "branch-create-failed"; branchId: string; status: "failed" | "cancelled"; error: string }
  | { kind: "branch-end"; source: BranchSource; ancestor?: string }
  | { kind: "branch-ended"; branchId: string; source: BranchSource; ancestor?: string }
  | { kind: "turn-start"; turnId: string }
  /** `reason`: why a cancelled turn stopped, as `session.stop` or the service wrote it. */
  | { kind: "turn-end"; turnId: string; outcome: "completed" | "failed" | "cancelled"; error?: string; reason?: string }
  | { kind: "model-start"; requestId: string }
  | { kind: "thinking"; requestId: string; delta: string }
  | { kind: "text"; requestId: string; delta: string }
  | { kind: "tool-use"; requestId: string; callId: string; name: string; input: Record<string, unknown> }
  | { kind: "tool-call"; requestId: string; asks: AskCall[]; plans: PlanCall[] }
  | { kind: "tool-completed"; callId: string; result: ToolResult }
  | { kind: "tool-result"; requestId: string; results: Array<{ callId: string; result: ToolResult }> }
  | { kind: "model-end"; turnId: string; requestId: string; error?: string }
  | { kind: "usage"; turnId: string; usage: TokenCounts }
  | { kind: "context-configured"; model: ModelId; reasoningEffort?: string; serviceTier?: string }
  /** Compaction started; a later `compaction` result settles it. */
  | { kind: "compaction-start"; through: number; trigger?: string; strategy?: string }
  | { kind: "compaction"; start?: number; through: number; status: "completed" | "skipped" | "failed" | "cancelled"; strategy?: string; trigger?: string; reason?: string; error?: string; beforeTokens?: number; afterTokens?: number; entriesReplaced?: number; durationMs?: number }
  | { kind: "exec-started"; taskId: string; callId: string; description: string }
  | { kind: "exec-ended"; taskId: string; status: ExecStatus; result: ToolResult }
  /** Work handed to a team member; `sessionId` when it goes to a member already on the team. */
  | { kind: "member-request"; prompt: string; sessionId?: string; worktree?: true }
  /** The outcome of a `collaboration/*` operation, by the operation's event id: the member's Session, or why not. */
  | { kind: "member-delivered"; opEventId: string; sessionId?: string; error?: string }
  | { kind: "member-result"; requestEventId: string; sessionId: string; text: string; status: MemberOutcome; reason?: string; activity?: MemberActivity }
  | { kind: "other" }

export type SessionEvent = {
  queuePosition?: number
  id: string
  sequence: number
  /** Unix milliseconds the runtime wrote the event at. */
  createAt: number
  content: EventContent
}

/** `session.branch_create`: the new line and where it was cut. */
export type BranchCreateResult = {
  branchId: string
  parentBranchId?: string
  branchPoint?: number
  createEvent?: number
}


/** Model output of a request not written to the Timeline yet; each notice replaces the last. */
export type ModelProgress = {
  sessionId: string
  branchId: string
  requestId?: string
  text: string
  /** Unicode scalar values of the request's `step/text` deltas before `text`. */
  textOffset: number
  thinking: string
  /** Unicode scalar values of the request's `step/thinking` deltas before `thinking`. */
  thinkingOffset: number
  /** The pause after a failed attempt, while the request waits to try again. */
  retry?: ModelRetry
}

/** What made an attempt of the running request fail. */
export type RetryCause = "http" | "network" | "empty-reply" | "cut-off" | "other"

/**
 * A failed attempt and the pause before the next one. `attempt`: the one after the pause (2 for the
 * first retry) of `attempts` in all; `until`: when the pause ends, on this page's clock.
 */
export type ModelRetry = { attempt: number; attempts: number; until: number; cause: RetryCause; status?: number; message: string }

export type ApprovalRequest = {
  sessionId: string
  branchId: string
  requestId: string
  /** The tool call that asks, when a tool asks. */
  callId?: string
  call: { name: string; input: Record<string, unknown> }
  reason: string
  /** The allow rules an "always allow" answer saves (ADR 026); absent from a server that does not propose them. */
  alwaysRules?: Array<{ command: string; match: "exact" | "prefix"; decision: "allow" | "deny" }>
}

/** One question of an `ask_user` call, as the model wrote it and the boundary checked it. */
export type AskQuestion = {
  id: string
  header?: string
  question: string
  /** `preview`: Markdown to show while the option is focused (a mockup, code, a comparison). */
  options: Array<{ label: string; description?: string; recommended: boolean; preview?: string }>
  multiSelect: boolean
  allowCustom: boolean
}

/** The message the Session suggests the user send after `turnId` (PromptSuggestion §7). */
export type SuggestionOffer = { turnId: string; text: string }

/** `session.suggestion.request`: whether the request started or joins one, else the gate that refused it. */
export type SuggestionReply = { accepted: boolean; reason?: string }

/** An `ask_user` call of a `step/tool-call` that waits for the user's answer. */
export type AskCall = { callId: string; questions: AskQuestion[] }

/** A waiting question, named by the branch, the batch's `requestId` and its call. */
export type PendingQuestion = { branchId: string; requestId: string; callId: string; questions: AskQuestion[] }

/** An `exit_plan_mode` call of a `step/tool-call` that waits for the user's decision (Planning §2). */
export type PlanCall = { callId: string; plan: string }
export type PendingPlan = { branchId: string; requestId: string; callId: string; plan: string }

/** One task of a branch's list, as Planning's `todo:list` block carries it. */
export type TodoItem = { id?: string; content: string; status: "pending" | "in_progress" | "completed"; verify?: string; ownerSessionId?: string }

/** One answer per question; `custom` is the typed text. */
export type QuestionAnswer = { questionId: string; selected: string[]; custom?: string }

/** A file a turn's `write` and `edit` changed, and whether undoing the turn can restore it now. */
export type FileChange = {
  path: string
  change: "modified" | "created"
  calls: number
  status: "restorable" | "restored" | "changed" | "unrecorded"
}

/** `session.files.changes`: a turn's file changes and the commands it ran, whose changes are not undone. */
export type TurnChanges = {
  ended: boolean
  files: FileChange[]
  commands: Array<{ command: string; exitCode?: number; signal?: string }>
}

/** `session.files.rewind`: the files restored and removed, the file it stopped at, and whether the Session recorded it. */
export type RewindResult = {
  restored: string[]
  removed: string[]
  failed?: { path: string; message: string }
  recorded: boolean
}

/** `session.context.compact`: the run finished, or the Session skipped it with a reason. */
export type CompactResult = { status: "completed" } | { status: "skipped"; reason: string }

/** `session.context.usage` of the main line; `baselineSource` says how the input count was made. */
/** What a share of the estimated input carries. */
export type ContextPartKind = "systemPrompt" | "tools" | "mcpTools" | "instructions" | "skills" | "state" | "messages"
export const CONTEXT_PART_KINDS: readonly ContextPartKind[] = ["messages", "tools", "mcpTools", "systemPrompt", "instructions", "skills", "state"]

export type ContextUsage = {
  contextWindow: number
  outputTokens: number
  thresholdTokens: number
  estimatedInputTokens: number
  baselineSource: string
  /** The estimate split by what it carries; empty from a service that does not split it. */
  parts: { kind: ContextPartKind; tokens: number }[]
  /** The window `thresholdTokens` counts against when the Session set one (`startup.autoCompactWindow`); absent, the model's. */
  autoCompactWindow?: number
}

/** One model call's tokens, or several summed; absent cache and thinking counts mean no call reported them. */
export type TokenCounts = {
  promptTokens: number
  completionTokens: number
  totalTokens: number
  cacheReadTokens?: number
  cacheWriteTokens?: number
  /** Share of `cacheWriteTokens` written at Anthropic's 1h (2.0x) TTL tier. */
  cacheWrite1hTokens?: number
  /** The share of `completionTokens` spent thinking. */
  reasoningTokens?: number
}

/** The model calls one line or turn recorded, summed; `cachePromptTokens` is the prompts of the calls that reported cache reads, a hit rate's base. */
export type UsageTotals = TokenCounts & { calls: number; cachePromptTokens?: number }

/** A turn of `main`, by when its first call reported. */
export type TurnUsage = UsageTotals & { turnId: string; at: number }

/** `session.usage.report`: the Session's totals, the lines that produced them, `main`'s turns (empty from a service that does not list them), and totals by the provider/model that made the calls. */
export type UsageReport = UsageTotals & { branches: Array<{ branchId: string } & UsageTotals>; turns: TurnUsage[]; byModel?: Array<{ providerId: string; modelId: string } & UsageTotals> }

export type MemberApprovalDescriptor = {
  delegationId: string
  member: { agentId: string; sessionId: string; branchId: string }
  requestId: string
  call: { name: string; input: Record<string, unknown> }
  reason: string
}
/** A call the auto preset's review admitted or blocked, and why (`session.auto_review.list`). `rule`: the rule that admitted it without a review. */
export type AutoReview = { callId: string; reason: string; blocked: boolean; rule?: string }

export type MemberApprovalDetail = { state: "pending"; approvalId: string; descriptor: MemberApprovalDescriptor } | { state: "ended" }

/** Live state of an in-flight Intelligence Boost Critic pass after a turn finishes. */
export type CriticProgress = { startedAt: number; turnStartSeq?: number; filesCount?: number; level?: string; model?: string; phase?: "critic" | "escalation" }

export type Notification =
  | { method: "session.event"; sessionId: string; branchId: string; event: SessionEvent }
  | { method: "session.state"; sessionId: string; branchId: string; running: boolean; stopping: boolean }
  | { method: "session.model.progress"; progress: ModelProgress }
  | { method: "approval.request"; request: ApprovalRequest }
  | { method: "approval.cancelled" | "approval.resolved"; sessionId: string; branchId: string; requestId: string }
  | { method: "memberApprovalEnded"; sessionId: string; branchId: string; approvalId: string }
  | { method: "autoReview"; sessionId: string; branchId: string } & AutoReview
  | { method: "sessionTitleChanged"; sessionId: string; title: string | undefined; titleRevision: number }
  | { method: "suggestionOffered"; sessionId: string } & SuggestionOffer
  | { method: "suggestionCleared"; sessionId: string; turnId: string }
  | { method: "intelligenceBoostCritic"; sessionId: string; branchId: string; active: boolean; turnStartSeq?: number; filesCount?: number; level?: string; verdict?: string; durationMs?: number; model?: string; toolSteps?: number; phase?: "critic" | "escalation" }
  | { method: "intelligenceBoostGate"; sessionId: string; branchId: string; turnStartSeq?: number; gapsCount?: number }
  | { method: "session.closed"; sessionId: string; reason?: string }
