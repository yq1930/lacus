import { alwaysRules, dirGrant, fileGrant, sameRule } from "../approvals"
import { ConnectionLost, RpcError } from "../rpc/client"
import { obj } from "../rpc/read-core"
import type { GoalCall, GoalJudge } from "../goal"
import { MAIN_BRANCH, type ApprovalDecision, type ApprovalRequest, type AutoReview, type DraftAttachments, type FileCandidate, type FileView, type ModelId, type PendingPlan, type PendingQuestion, type PermissionPolicy, type PermissionPreset, type QuestionAnswer, type QueueEditResult, type RewindResult, type SuggestionReply, type TurnChanges, type UserInput, type WithdrawResult } from "../rpc/protocol"
import { readRevision, readRules } from "../rpc/general-settings"
import { readAck, readAttachmentPath, readAutoReviews, readBranchCreate, readCompactResult, readConfigurationOutcome, readCallOutput, readContextUsage, readExecOutput, readFileCandidates, readFileView, readForkedSessionId, readMemberApproval, readModelUpdate, readPermissionState, readPermissionVersion, readPrompts, readQueueEditResult, readRewindResult, readSessionMethods, readSideAnswer, readSuggestionReply, readTurnChanges, readUsageReport, readWithdrawResult, type CallOutput } from "../rpc/read"
import type { PermissionOutcome, SessionView } from "./chat"

/** The part of the connection's client the calls use. */
type Caller = { call<T>(method: string, params: Record<string, unknown>, read: (value: unknown) => T): Promise<T> }

/**
 * The `session.submit` errors that guarantee it took no input (the App
 * Server's submission contract); after any other, and after a lost
 * connection, it may have.
 */
const NOT_TAKEN = new Set(["invalid_params", "session_invalid_input", "session_closed", "session_build_failed", "service_reloading", "unknown_method", "input_blocked"])
/** JSON-RPC's own errors: the request was refused before any method ran. */
const REFUSED = new Set([-32700, -32600, -32601, -32602])
/** How long a submit lost with its connection is looked up, as the service comes back. */
const LOST_LOOKUP_MS = 20_000
/** How long a submit the service answered with an error is looked up. */
const ANSWERED_LOOKUP_MS = 3_000

function readTaken(value: unknown): boolean {
  return obj(value, "session.input_lookup").status === "accepted"
}

/** What an attached Office file is, for the line that names it to the model. */
function officeNoun(name: string): string {
  if (/\.x[a-z]+$/i.test(name)) return "Excel workbook"
  if (/\.p[a-z]+$/i.test(name)) return "PowerPoint presentation"
  return "Word document"
}

/** A submit the service may have taken without saying so: sending it again could send it twice. */
export class SubmitUnconfirmed extends Error {
  override name = "SubmitUnconfirmed"
}

export function removeApproval(view: SessionView, branchId: string, requestId: string): void {
  view.approvals = view.approvals.filter((approval) => approval.branchId !== branchId || approval.requestId !== requestId)
}

/**
 * The calls the web workspace makes on a Session, beside the live state the chat
 * store keeps: each wraps one method, or a short sequence such as saving a rule
 * and then allowing. A reply changes `views` only where it settles something the
 * Session's own events would not; `adoptModel` hands a model change back to the
 * line it was made on. Dependencies come in, so this module reaches no store.
 */
export function sessionCalls(deps: {
  client: () => Caller
  supports: (method: string) => boolean
  views: Record<string, SessionView>
  adoptModel: (sessionId: string, model: ModelId) => void
  adoptEffort?: (sessionId: string, effort: string | undefined) => void
  adoptServiceTier?: (sessionId: string, serviceTier: string | undefined) => void
  adoptPlanning?: (sessionId: string, active: boolean) => void
  /** The words for a submit the service may have taken without saying so. */
  unconfirmed: () => string
}) {
  const { client, supports, views, adoptModel, adoptEffort, adoptServiceTier, adoptPlanning, unconfirmed } = deps

  /** `queue` waits for the turn under way to end; `steer` enters it at its next tool result. */
  async function submit(sessionId: string, branchId: string, text: string, attachments: DraftAttachments = { images: [], pastes: [] }, mode: "queue" | "steer" = "queue"): Promise<void> {
    let body = text
    for (const paste of attachments.pastes) {
      const path = await client().call("attachment.put", { sessionId, text: paste }, readAttachmentPath)
      body = `${body}${body === "" ? "" : "\n"}[Pasted text: ${path} (${paste.split("\n").length} lines)]`
    }
    for (const file of attachments.files ?? []) {
      const stored = file.pdfBase64 !== undefined ? { pdfBase64: file.pdfBase64 } : file.officeBase64 !== undefined ? { officeBase64: file.officeBase64 } : { text: file.text }
      const path = await client().call("attachment.put", { sessionId, ...stored }, readAttachmentPath)
      const name = file.name.replace(/([\\`*_\[\]<>!])/g, "\\$1").replace(/[\r\n]/g, " ")
      const size = file.pdfBase64 !== undefined ? "PDF" : file.officeBase64 !== undefined ? officeNoun(file.name) : `${file.text.split("\n").length} lines`
      body = `${body}${body === "" ? "" : "\n"}[File: ${name}; ${path} (${size})]`
    }
    const submissionId = crypto.randomUUID()
    const params: Record<string, unknown> = { sessionId, branchId, submissionId, mode }
    if (attachments.images.length === 0) params.text = body
    else params.user = { content: [...(body === "" ? [] : [{ type: "text", text: body }]), ...attachments.images] }
    try {
      await client().call("session.submit", params, readAck)
    } catch (cause) {
      // Never sent, or refused in a way that proves nothing was taken.
      if (cause instanceof ConnectionLost && !cause.sent) throw cause
      if (cause instanceof RpcError && (REFUSED.has(cause.code) || (cause.appError !== undefined && NOT_TAKEN.has(cause.appError)))) throw cause
      if (!supports("session.input_lookup")) throw cause
      // The input may have been taken: sending it again would send it twice.
      const answered = cause instanceof RpcError
      if (await taken(sessionId, branchId, submissionId, answered ? ANSWERED_LOOKUP_MS : LOST_LOOKUP_MS)) return
      // An answer the lookup does not contradict says why nothing was taken; `submission_unknown` is the service not knowing either.
      if (answered && cause.appError !== "submission_unknown") throw cause
      throw new SubmitUnconfirmed(unconfirmed())
    }
  }

  /** Whether the service took the input `submissionId` names, asked each second for `within` milliseconds. */
  async function taken(sessionId: string, branchId: string, submissionId: string, within: number): Promise<boolean> {
    const deadline = Date.now() + within
    do {
      await new Promise((resolve) => setTimeout(resolve, 1_000))
      try {
        if (await client().call("session.input_lookup", { sessionId, branchId, submissionId }, readTaken)) return true
      } catch { /* not connected again yet, or the Session not attached yet: ask again */ }
    } while (Date.now() < deadline)
    return false
  }

  /** Runs the line again after a failed turn: the model reads a note to carry on, and nothing the operator wrote is sent again. */
  async function retry(sessionId: string, branchId: string): Promise<void> {
    await client().call("session.submit", { sessionId, branchId, submissionId: crypto.randomUUID(), retry: true }, readAck)
  }

  /** Stops the line's turn; `reason` reaches the turn's outcome, and a member's report carries it to its leader. */
  async function stop(sessionId: string, branchId: string, reason = "Stopped from the web workspace"): Promise<void> {
    await client().call("session.stop", { sessionId, branchId, reason }, readAck)
  }

  function taskOutput(sessionId: string, branchId: string, taskId: string): Promise<string> {
    return client().call("session.exec.output", { sessionId, branchId, taskId }, readExecOutput)
  }

  /** The output so far of a command its call still waits on. */
  function callOutput(sessionId: string, branchId: string, callId: string): Promise<CallOutput> {
    return client().call("session.exec.output", { sessionId, branchId, callId }, readCallOutput)
  }

  /** Moves the command its call still waits on to the background, where it runs on as a task. */
  async function moveCall(sessionId: string, branchId: string, callId: string): Promise<void> {
    await client().call("session.exec.background", { sessionId, branchId, callId }, readAck)
  }

  async function stopTask(sessionId: string, branchId: string, taskId: string): Promise<void> {
    await client().call("session.exec.stop", { sessionId, branchId, taskId }, readAck)
  }

  async function createLine(sessionId: string, parentBranchId: string, at: number, prompt: string): Promise<string> {
    const opened = await client().call("session.branch_create", {
      sessionId,
      parentBranchId,
      at,
      prompt,
    }, readBranchCreate)
    return opened.branchId
  }

  async function endLine(sessionId: string, branchId: string): Promise<void> {
    await client().call("session.branch_end", { sessionId, branchId }, readAck)
  }

  async function memberApproval(sessionId: string, approval: ApprovalRequest) {
    return client().call("session.collaboration.approval.get", { sessionId, branchId: approval.branchId, requestId: approval.requestId }, readMemberApproval)
  }

  async function respond(sessionId: string, approval: ApprovalRequest, decision: ApprovalDecision): Promise<void> {
    await client().call("approval.respond", {
      sessionId,
      branchId: approval.branchId,
      requestId: approval.requestId,
      decision,
    }, readAck)
    const view = views[sessionId]
    if (view !== undefined) removeApproval(view, approval.branchId, approval.requestId)
  }

  /** Allows the approval after saving the allow rules its "always" answer proposes (ADR 026). */
  async function allowAlways(sessionId: string, approval: ApprovalRequest): Promise<void> {
    const proposed = alwaysRules(approval)
    if (proposed === undefined) throw new Error("This approval has no command rule to save")
    const rules = await client().call("permission.rules", {}, readRules)
    const missing = proposed.filter((rule) => !rules.commandRules.some((existing) => sameRule(existing, rule)))
    if (missing.length > 0) {
      await client().call("permission.set_rules", { expectedRevision: rules.revision, commandRules: [...rules.commandRules, ...missing] }, readRevision)
    }
    await respond(sessionId, approval, "allow")
  }

  /** Saves a session grant for the approval's file or its directory, then allows it. */
  async function allowForSession(sessionId: string, approval: ApprovalRequest, scope: "file" | "dir" = "file"): Promise<void> {
    const grant = scope === "dir" ? dirGrant(approval) : fileGrant(approval)
    if (grant === undefined) throw new Error(scope === "dir" ? "This approval names no directory to allow" : "This approval names no file to allow")
    await client().call("session.grants.add", { sessionId, ...grant }, readAck)
    await respond(sessionId, approval, "allow")
  }

  /** Answers a waiting question; `undefined` declines it. The prompt closes when the batch's result arrives. */
  async function answerQuestion(sessionId: string, question: PendingQuestion, answers: QuestionAnswer[] | undefined): Promise<void> {
    await client().call("session.question.respond", {
      sessionId,
      branchId: question.branchId,
      requestId: question.requestId,
      callId: question.callId,
      ...(answers === undefined ? { declined: true } : { answers }),
    }, readAck)
  }

  /** Turns plan mode on or off for the main line (Planning §2). */
  async function setPlanning(sessionId: string, active: boolean): Promise<void> {
    await client().call("session.plan.set", { sessionId, branchId: MAIN_BRANCH, active }, readAck)
    adoptPlanning?.(sessionId, active)
  }

  /** Approves a waiting plan, or sends it back with the user's feedback. */
  async function reviewPlan(sessionId: string, review: PendingPlan, approved: boolean, feedback?: string): Promise<void> {
    await client().call("session.plan.respond", {
      sessionId,
      branchId: review.branchId,
      requestId: review.requestId,
      callId: review.callId,
      approved,
      ...(approved || feedback === undefined || feedback.trim() === "" ? {} : { feedback: feedback.trim() }),
    }, readAck)
  }

  /** The Session's method table; a daemon without it offers no session commands, and an unreadable table offers none either. */
  async function sessionMethods(sessionId: string): Promise<string[]> {
    if (!supports("session.methods")) return []
    return client().call("session.methods", { sessionId }, readSessionMethods).catch(() => [])
  }

  /** Asks for the message the user would send after `turnId`; the offer arrives as a notice (PromptSuggestion §4). */
  async function requestSuggestion(sessionId: string, turnId: string): Promise<SuggestionReply> {
    return client().call("session.suggestion.request", { sessionId, turnId }, readSuggestionReply)
  }

  /** Reports whether the offer after `turnId` was taken into the draft or set aside. */
  async function respondSuggestion(sessionId: string, turnId: string, action: "accept" | "dismiss"): Promise<void> {
    await client().call("session.suggestion.respond", { sessionId, turnId, action }, readAck)
  }

  /** Compacts the main line's context, optionally focusing the summary on `instructions`. */
  async function compact(sessionId: string, instructions?: string) {
    const focus = instructions?.trim()
    return client().call(
      "session.context.compact",
      { sessionId, branchId: MAIN_BRANCH, ...(focus ? { instructions: focus } : {}) },
      readCompactResult,
    )
  }

  /** Asks a side question about the main line; the answer stays out of the conversation. */
  async function askAside(sessionId: string, text: string): Promise<string> {
    return client().call("session.btw.ask", { sessionId, text }, readSideAnswer)
  }

  /**
   * Writes the main line's goal through `session.goal.<call>`; the goal changes when its events arrive.
   * `judge` goes only with `set` (Pursuit §3).
   */
  async function writeGoal(sessionId: string, call: GoalCall, objective: string | undefined, judge?: GoalJudge): Promise<void> {
    await client().call(`session.goal.${call}`, {
      sessionId,
      branchId: MAIN_BRANCH,
      ...(objective === undefined ? {} : { objective }),
      ...(call === "set" && judge !== undefined ? { judge } : {}),
    }, readAck)
  }

  /**
   * Starts the main line's `/loop` through `session.repeat.set`, or ends it through `clear`; the
   * loop changes when its events arrive. A loop without `everySeconds` is paced by the model.
   */
  async function writeLoop(sessionId: string, change: { call: "set"; prompt: string; everySeconds?: number } | { call: "clear" }): Promise<void> {
    await client().call(`session.repeat.${change.call}`, {
      sessionId,
      branchId: MAIN_BRANCH,
      ...(change.call === "set" ? { prompt: change.prompt, ...(change.everySeconds === undefined ? {} : { everySeconds: change.everySeconds }) } : {}),
    }, readAck)
  }

  /** Reads the main line's context window usage. */
  async function usage(sessionId: string) {
    return client().call("session.context.usage", { sessionId, branchId: MAIN_BRANCH }, readContextUsage)
  }

  /** Reads the model calls every line of the Session recorded, summed. */
  async function usageReport(sessionId: string) {
    return client().call("session.usage.report", { sessionId }, readUsageReport)
  }

  /** Forks the Session at `at` (a main-line cut) and returns the new Session's id. */
  async function fork(sessionId: string, at: number): Promise<string> {
    return client().call("session.fork", { sessionId, at }, readForkedSessionId)
  }

  /** The operator messages the main line took, oldest first: the transcript rail lists them all, loaded or not. */
  async function prompts(sessionId: string) {
    return client().call("session.prompts", { sessionId, branchId: MAIN_BRANCH }, readPrompts)
  }

  /** The files an `@` mention offers under the Session's workspace. */
  async function searchFiles(sessionId: string, query: string): Promise<FileCandidate[]> {
    return client().call("session.files.search", { sessionId, query, limit: 20 }, readFileCandidates)
  }

  /** A file of the Session's workspace (absolute, `~/…` or relative to it) for the file pane. */
  async function readFile(sessionId: string, path: string): Promise<FileView> {
    return client().call("session.files.read", { sessionId, path }, readFileView)
  }

  /** The files a turn's `write` and `edit` changed, with their status now, and the commands it ran. */
  async function turnChanges(sessionId: string, branchId: string, turnId: string): Promise<TurnChanges> {
    return client().call("session.files.changes", { sessionId, branchId, turnId }, readTurnChanges)
  }

  /** Restores `paths` to their content before the turn; the server refuses unless every one is still as the turn left it. */
  async function rewindTurn(sessionId: string, branchId: string, turnId: string, paths: string[]): Promise<RewindResult> {
    return client().call("session.files.rewind", { sessionId, branchId, turnId, paths }, readRewindResult)
  }

  /** Withdraws a queued message; with `steer`, the same content joins the running turn at its next boundary. */
  async function withdrawInput(sessionId: string, inputId: string, steer: UserInput | undefined): Promise<WithdrawResult> {
    return client().call("session.input.withdraw", { sessionId, branchId: MAIN_BRANCH, inputId, ...(steer === undefined ? {} : { steer }) }, readWithdrawResult)
  }

  function editQueuedInput(sessionId: string, inputId: string, user: UserInput): Promise<QueueEditResult> {
    return client().call("session.input.edit", { sessionId, branchId: MAIN_BRANCH, inputId, user }, readQueueEditResult)
  }

  /** Why the auto preset's review admitted a line's calls; none when the Session serves no such method or the read fails. */
  async function autoReviews(sessionId: string, branchId: string): Promise<AutoReview[]> {
    if (views[sessionId]?.methods.includes("session.auto_review.list") !== true) return []
    return client().call("session.auto_review.list", { sessionId, branchId }, readAutoReviews).catch(() => [])
  }

  /** The policy of `main`, or undefined when the Session serves no permission method or the read fails. */
  async function sessionPermission(sessionId: string): Promise<PermissionPolicy | undefined> {
    if (!supports("session.permission.get")) return undefined
    return client().call("session.permission.get", { sessionId, branchId: MAIN_BRANCH }, readPermissionState)
      .then((state) => state.policy, () => undefined)
  }

  /** Changes the preset, preserving tool exceptions; a conflict refreshes without retrying. */
  async function setPermission(sessionId: string, preset: PermissionPreset): Promise<PermissionOutcome> {
    const state = await client().call("session.permission.get", { sessionId, branchId: MAIN_BRANCH }, readPermissionState)
    const view = views[sessionId]
    if (view !== undefined) view.permission = state.policy
    if (state.policy.preset === preset) return "unchanged"
    const policy = { ...state.policy, preset }
    try {
      await client().call("session.permission.update", {
        sessionId,
        branchId: MAIN_BRANCH,
        expectedVersion: state.version,
        policy,
      }, readPermissionVersion)
    } catch (cause) {
      if (cause instanceof RpcError && cause.appError === "permission_conflict") {
        if (view !== undefined) view.permission = await sessionPermission(sessionId)
        return "conflict"
      }
      throw cause
    }
    if (view !== undefined) view.permission = policy
    return "updated"
  }

  async function setEffort(sessionId: string, effort: string | undefined): Promise<string> {
    const normalized = effort === undefined || effort === "" ? undefined : effort
    const outcome = await client().call("session.model.update", { sessionId, branchId: MAIN_BRANCH, modelPreferences: { reasoningEffort: normalized ?? { action: "clear" } } }, readConfigurationOutcome)
    if (outcome === "adopted") adoptEffort?.(sessionId, normalized)
    return outcome
  }

  /** Sets the main line's service tier; `undefined` clears the Session's tier back to the model's default. */
  async function setServiceTier(sessionId: string, serviceTier: string | undefined): Promise<string> {
    const normalized = serviceTier === undefined || serviceTier === "" ? undefined : serviceTier
    const outcome = await client().call("session.model.update", {
      sessionId,
      branchId: MAIN_BRANCH,
      modelPreferences: { serviceTier: normalized ?? { action: "clear" } },
    }, readConfigurationOutcome)
    if (outcome === "adopted") adoptServiceTier?.(sessionId, normalized)
    return outcome
  }

  /** Has the main line compact as if the model's window were `tokens` (`startup.autoCompactWindow`), keeping its model; `"auto"` follows the model's window again. */
  async function setAutoCompact(sessionId: string, tokens: number | "auto"): Promise<void> {
    await client().call("session.model.update", { sessionId, branchId: MAIN_BRANCH, startup: { autoCompactWindow: tokens } }, readModelUpdate)
  }

  async function setModel(sessionId: string, model: ModelId): Promise<void> {
    const result = await client().call("session.model.update", {
      sessionId,
      branchId: MAIN_BRANCH,
      providerId: model.providerId,
      modelId: model.modelId,
    }, readModelUpdate)
    adoptModel(sessionId, result.model)
  }

  return { submit, retry, stop, createLine, endLine, memberApproval, respond, allowAlways, allowForSession, answerQuestion, setPlanning, reviewPlan, sessionMethods, requestSuggestion, respondSuggestion, compact, askAside, writeGoal, writeLoop, usage, usageReport, fork, prompts, searchFiles, readFile, turnChanges, rewindTurn, withdrawInput, editQueuedInput, autoReviews, sessionPermission, setPermission, setEffort, setServiceTier, setAutoCompact, setModel, taskOutput, callOutput, moveCall, stopTask }
}
