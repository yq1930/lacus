/** Readers for Session events and notifications, the facts the timeline folds. */
import type { ApprovalRequest, AskCall, AutoReview, AskQuestion, PlanCall, MemberActivity, MemberApprovalDetail, BranchSource, EventContent, ImageBlock, ModelRetry, Notification, QueueEditResult, RawBlock, RetryCause, SessionEvent, ToolResult, UserInput, WithdrawResult } from "./protocol"
import { fail, obj, arr, str, optStr, num, finite, bool, modelId, readPermissionPolicy, tokenCounts, type Json } from "./read-core"
import { keepToolImage } from "../tool-images"

/** A user message's content blocks, kept as the server wrote them so a steer can resend them unchanged. */
function readUserInput(user: Json, at: string): UserInput {
  return { content: arr(user.content, `${at}.content`).map((item, index) => obj(item, `${at}.content[${index}]`)) }
}

/** `session.input.withdraw`'s status; a steer adds a replacement input that arrives as its own event. */
export function readWithdrawResult(value: unknown): WithdrawResult {
  const at = "session.input.withdraw"
  const raw = obj(value, at)
  const status = str(raw, "status", at)
  if (status !== "deleted" && status !== "notHeld") fail(`${at}.status`, "deleted or notHeld")
  if (raw.steer === undefined) return { status }
  const steer = obj(raw.steer, `${at}.steer`)
  return { status, steer: { inputId: str(steer, "inputId", `${at}.steer`), sequence: num(steer, "sequence", `${at}.steer`) } }
}

export function readQueueEditResult(value: unknown): QueueEditResult {
  const at = "session.input.edit"
  const raw = obj(value, at)
  const status = str(raw, "status", at)
  if (status === "edited") {
    const inputId = optStr(raw, "inputId", at)
    return inputId === undefined ? { status } : { status, inputId }
  }
  if (status === "notHeld") return { status }
  fail(`${at}.status`, "edited or notHeld")
}

const QUEUE_POSITION_TAG = "lacus:queue-position="
const SKILL_BLOCK = '<lacus-skill name="'

/** A loaded Skill's block names it after the marker (Skills §9). */
function loadedSkill(text: string): string | undefined {
  if (!text.startsWith(SKILL_BLOCK)) return undefined
  const end = text.indexOf('"', SKILL_BLOCK.length)
  if (end < 0) return undefined
  return text.slice(SKILL_BLOCK.length, end)
    .replaceAll("&lt;", "<")
    .replaceAll("&gt;", ">")
    .replaceAll("&quot;", '"')
    .replaceAll("&amp;", "&")
}

/** Whether a user content block at `index` is a hidden loaded Skill instruction block (Skills §9). */
export function isLoadedSkillBlock(block: Record<string, unknown>, index: number): boolean {
  return index > 0 && block.type === "text" && typeof block.text === "string" && loadedSkill(block.text) !== undefined
}

/**
 * The operator's own text of a message and the Skills its blocks loaded: a
 * text block after the first that starts with the marker is a loaded Skill,
 * shown as one line and never as its instructions.
 */
function userText(blocks: unknown, at: string): { text: string; skills: string[] } {
  const text: string[] = []
  const skills: string[] = []
  arr(blocks, at).forEach((item, index) => {
    const block = obj(item, `${at}[${index}]`)
    if (block.type !== "text" || typeof block.text !== "string") return
    const skill = index === 0 ? undefined : loadedSkill(block.text)
    if (skill === undefined) text.push(block.text)
    else skills.push(skill)
  })
  return { text: text.join("\n"), skills }
}

/** An image block carried inline as base64, the form the composer sends; any other block is not one. */
export function imageBlock(block: Record<string, unknown>): ImageBlock | undefined {
  const source = block.source
  if (block.type !== "image" || typeof source !== "object" || source === null) return undefined
  const { type, mediaType, data } = source as Record<string, unknown>
  return type === "base64" && typeof mediaType === "string" && typeof data === "string" ? { type: "image", source: { type: "base64", mediaType, data } } : undefined
}

function textOf(blocks: unknown, at: string): string {
  return arr(blocks, at).flatMap((item, index) => {
    const block = obj(item, `${at}[${index}]`)
    return block.type === "text" ? [str(block, "text", `${at}[${index}]`)] : []
  }).join("\n")
}

function toolResult(value: unknown, at: string): ToolResult {
  const source = obj(value, at)
  const text = typeof source.content === "string" ? source.content : textOf(source.content, `${at}.content`)
  const images = typeof source.content === "string" ? [] : arr(source.content, `${at}.content`).flatMap((item, index) => {
    const image = imageBlock(obj(item, `${at}.content[${index}]`))
    return image === undefined ? [] : [keepToolImage(image)]
  })
  const structured = source.structuredContent === undefined || source.structuredContent === null ? undefined : obj(source.structuredContent, `${at}.structuredContent`)
  const diff = typeof structured?.diff === "string" ? structured.diff : undefined
  const approved = typeof structured?.approved === "boolean" ? structured.approved : undefined
  // `ask_user`'s answers in question order; read loosely, since any tool's result may carry fields of these names.
  const declined = Array.isArray(structured?.answers) && typeof structured?.declined === "boolean" ? structured.declined : undefined
  const answers = declined === undefined ? undefined : (structured!.answers as unknown[]).map((item) => {
    const answer: Record<string, unknown> = typeof item === "object" && item !== null ? item as Record<string, unknown> : {}
    const selected = Array.isArray(answer.selected) ? answer.selected.filter((label): label is string => typeof label === "string") : []
    return { selected, ...(typeof answer.custom === "string" ? { custom: answer.custom } : {}) }
  })
  const deliveredFiles = structured?.lacusDeliveredFiles === undefined ? undefined
    : arr(structured.lacusDeliveredFiles, `${at}.structuredContent.lacusDeliveredFiles`).map((item, index) => {
      const where = `${at}.structuredContent.lacusDeliveredFiles[${index}]`
      const file = obj(item, where)
      const description = optStr(file, "description", where)
      return { path: str(file, "path", where), ...(description === undefined ? {} : { description }) }
    })
  // `terminal_run`'s terminal; read loosely like the answers.
  const terminal = typeof structured?.terminalId === "string" && typeof structured.title === "string" ? { id: structured.terminalId, title: structured.title } : undefined
  const effects = source.effects === undefined || source.effects === null ? [] : arr(source.effects, `${at}.effects`)
  const filesWritten = effects.flatMap((item, index) => {
    const effect = obj(item, `${at}.effects[${index}]`)
    return effect.kind === "fileWritten" ? [str(effect, "path", `${at}.effects[${index}]`)] : []
  })
  return { text, ...(images.length === 0 ? {} : { images }), isError: source.isError === true, ...(diff === undefined ? {} : { diff }), ...(approved === undefined ? {} : { approved }), ...(filesWritten.length === 0 ? {} : { filesWritten }), ...(deliveredFiles === undefined ? {} : { deliveredFiles }), ...(answers === undefined ? {} : { answers, declined }), ...(terminal === undefined ? {} : { terminal }) }
}

function rawBlocks(blocks: unknown, at: string): RawBlock[] {
  if (blocks === undefined || blocks === null) return []
  return arr(blocks, at).flatMap((item, index) => {
    const block = obj(item, `${at}[${index}]`)
    if (block.type !== "raw") return []
    const key = optStr(block, "key", `${at}[${index}]`)
    return [{ text: str(block, "text", `${at}[${index}]`), ...(key === undefined ? {} : { key }), retire: block.retire === true }]
  })
}

function branchSource(value: unknown, at: string): BranchSource {
  const source = obj(value, at)
  const kind = str(source, "kind", at)
  if (kind === "tool") {
    return {
      kind,
      turnId: str(source, "turn_id", at),
      requestId: str(source, "request_id", at),
      callId: str(source, "call_id", at),
    }
  }
  if (kind === "host") return { kind, operationId: str(source, "operation_id", at) }
  return fail(at, "a branch source")
}

/** The member Session a request addresses, when it goes to one already on the team rather than a new one. */
function requestedSession(value: unknown, at: string): string | undefined {
  const target = obj(value, at)
  switch (str(target, "kind", at)) {
    case "agent":
    case "temporary": return undefined
    case "member": return str(target, "session_id", at)
    default: return fail(`${at}.kind`, "a member target")
  }
}

function branchCut(value: unknown, at: string): number | undefined {
  const source = obj(value, at)
  switch (str(source, "kind", at)) {
    case "sequence": return num(source, "sequence", at)
    case "create": return undefined
    default: return fail(at, "a branch cut")
  }
}

function content(type: string, name: string, data: Json, at: string): EventContent {
  switch (`${type}/${name}`) {
    case "exec/started":
      return { kind: "exec-started", taskId: str(data, "task_id", at), callId: str(data, "call_id", at), description: str(data, "description", at) }
    case "exec/ended": {
      const status = str(data, "status", at)
      if (status !== "completed" && status !== "failed" && status !== "cancelled") fail(`${at}.status`, "an exec outcome")
      return { kind: "exec-ended", taskId: str(data, "task_id", at), status, result: toolResult(data.result, `${at}.result`) }
    }
    case "input/message": {
      const blocks = rawBlocks(data.blocks, `${at}.blocks`)
      if (data.user === undefined || data.user === null) {
        if (blocks.length === 0) return { kind: "input", blocks }
        const mode = optStr(data, "mode", at)
        const text = blocks.map((block) => block.text).find((value) => value.startsWith("<lacus-branch-")) ?? blocks[0]!.text
        return { kind: "source-input", text, blocks, ...(mode === undefined ? {} : { mode }) }
      }
      const user = obj(data.user, `${at}.user`)
      const { text, skills } = userText(user.content, `${at}.user.content`)
      const input = readUserInput(user, `${at}.user`)
      const images = input.content.flatMap((block) => imageBlock(block) ?? [])
      return { kind: "input", text, user: input, skills: skills.length === 0 ? undefined : skills, ...(images.length === 0 ? {} : { images }), blocks }
    }
    case "input/applied": {
      const mode = optStr(data, "mode", at)
      return { kind: "input-applied", inputId: str(data, "input_id", at), ...(mode === undefined ? {} : { mode }) }
    }
    case "permission/changed":
      return { kind: "permission-changed", policy: readPermissionPolicy(data.policy, `${at}.policy`) }
    case "input/deleted":
      return { kind: "input-deleted", inputId: str(data, "input_id", at) }
    case "branch/start":
      return { kind: "branch-start" }
    case "session/forked":
      return { kind: "session-forked" }
    case "branch/create":
      return {
        kind: "branch-create",
        branchId: str(data, "branch", at),
        at: branchCut(data.at, `${at}.at`),
        prompt: str(data, "prompt", at),
        source: branchSource(data.source, `${at}.source`),
      }
    case "branch/create-failed": {
      const status = str(data, "status", at)
      if (status !== "failed" && status !== "cancelled") fail(`${at}.status`, "a creation outcome")
      return {
        kind: "branch-create-failed",
        branchId: str(data, "branch", at),
        status,
        error: str(data, status === "failed" ? "error" : "reason", at),
      }
    }
    case "branch/end":
      return {
        kind: "branch-end",
        source: branchSource(data.source, `${at}.source`),
        ...(data.ancestor === undefined || data.ancestor === null ? {} : { ancestor: str(data, "ancestor", at) }),
      }
    case "branch/ended":
      return {
        kind: "branch-ended",
        branchId: str(data, "branch", at),
        source: branchSource(data.source, `${at}.source`),
        ...(data.ancestor === undefined || data.ancestor === null ? {} : { ancestor: str(data, "ancestor", at) }),
      }
    case "turn/start":
      return { kind: "turn-start", turnId: str(data, "turn_id", at) }
    case "collaboration/request": {
      const sessionId = requestedSession(data.target, `${at}.target`)
      return {
        kind: "member-request",
        prompt: str(data, "prompt", at),
        ...(sessionId === undefined ? {} : { sessionId }),
        ...(data.isolation === "worktree" ? { worktree: true as const } : {}),
      }
    }
    case "collaboration/delivered": {
      const opEventId = str(data, "op_event_id", at)
      const status = str(data, "status", at)
      if (status === "ok") return { kind: "member-delivered", opEventId, sessionId: str(data, "session_id", at) }
      if (status === "error") return { kind: "member-delivered", opEventId, error: str(data, "error", at) }
      return fail(`${at}.status`, "a delivery status")
    }
    case "collaboration/result": {
      const status = str(data, "status", at)
      if (status !== "completed" && status !== "failed" && status !== "cancelled") fail(`${at}.status`, "a member outcome")
      const activity = readMemberActivity(data.activity)
      return {
        kind: "member-result",
        requestEventId: str(data, "request_event_id", at),
        sessionId: str(data, "session_id", at),
        text: str(data, "text", at),
        status,
        ...(status === "completed" ? {} : { reason: str(data, "reason", at) }),
        ...(activity === undefined ? {} : { activity }),
      }
    }
    case "turn/end": {
      const status = str(data, "status", at)
      if (status !== "completed" && status !== "failed" && status !== "cancelled") fail(`${at}.status`, "a turn outcome")
      const error = status === "failed" ? str(data, "error", at) : undefined
      const reason = status === "cancelled" && typeof data.reason === "string" ? data.reason : undefined
      return { kind: "turn-end", turnId: str(data, "turn_id", at), outcome: status, ...(error === undefined ? {} : { error }), ...(reason === undefined ? {} : { reason }) }
    }
    case "step/model-start":
      return { kind: "model-start", requestId: str(data, "request_id", at) }
    case "step/thinking":
      return { kind: "thinking", requestId: str(data, "request_id", at), delta: str(data, "delta", at) }
    case "step/text":
      return { kind: "text", requestId: str(data, "request_id", at), delta: str(data, "delta", at) }
    case "step/tool-call":
      return {
        kind: "tool-call",
        requestId: str(data, "request_id", at),
        asks: readAsks(arr(data.calls, `${at}.calls`), `${at}.calls`),
        plans: readPlans(arr(data.calls, `${at}.calls`), `${at}.calls`),
      }
    case "step/tool-use": {
      const call = obj(data.call, `${at}.call`)
      return {
        kind: "tool-use",
        requestId: str(data, "request_id", at),
        callId: str(call, "id", `${at}.call`),
        name: str(call, "name", `${at}.call`),
        input: obj(call.input, `${at}.call.input`),
      }
    }
    case "step/tool-completed":
      return { kind: "tool-completed", callId: str(data, "call_id", at), result: toolResult(data.result, `${at}.result`) }
    case "step/tool-result":
      return {
        kind: "tool-result",
        requestId: str(data, "request_id", at),
        results: arr(data.results, `${at}.results`).map((item, index) => {
          const result = obj(item, `${at}.results[${index}]`)
          return { callId: str(result, "call_id", `${at}.results[${index}]`), result: toolResult(result.result, `${at}.results[${index}].result`) }
        }),
      }
    case "step/model-output-end": {
      const error = str(data, "status", at) === "failed" ? str(data, "error", at) : undefined
      return { kind: "model-end", turnId: str(data, "turn_id", at), requestId: str(data, "request_id", at), ...(error === undefined ? {} : { error }) }
    }
    case "model/usage":
      return { kind: "usage", turnId: str(data, "turn_id", at), usage: tokenCounts(obj(data.usage, `${at}.usage`), `${at}.usage`) }
    case "context/configured": {
      const preferences = data.model_preferences === undefined ? undefined : obj(data.model_preferences, `${at}.model_preferences`)
      const reasoningEffort = preferences === undefined ? undefined : optStr(preferences, "reasoningEffort", `${at}.model_preferences`)
      const serviceTier = preferences === undefined ? undefined : optStr(preferences, "serviceTier", `${at}.model_preferences`)
      return {
        kind: "context-configured",
        model: { providerId: str(data, "provider_id", at), modelId: str(data, "model_id", at) },
        ...(reasoningEffort === undefined ? {} : { reasoningEffort }),
        ...(serviceTier === undefined ? {} : { serviceTier }),
      }
    }
    case "context/compaction-start": {
      const trigger = optStr(data, "trigger", at)
      const strategy = optStr(data, "strategy", at)
      return {
        kind: "compaction-start",
        through: num(data, "through", at),
        ...(trigger === undefined ? {} : { trigger }),
        ...(strategy === undefined ? {} : { strategy }),
      }
    }
    case "context/compaction": {
      const status = str(data, "status", at)
      if (status !== "completed" && status !== "skipped" && status !== "failed" && status !== "cancelled") fail(`${at}.status`, "a compaction outcome")
      const start = data.start === undefined || data.start === null ? undefined : num(data, "start", at)
      const strategy = optStr(data, "strategy", at)
      const reason = optStr(data, "reason", at)
      const error = optStr(data, "error", at)
      const diagnostics = data.diagnostics === undefined || data.diagnostics === null ? undefined : obj(data.diagnostics, `${at}.diagnostics`)
      const trigger = diagnostics === undefined ? undefined : optStr(diagnostics, "trigger", `${at}.diagnostics`)
      const beforeTokens = diagnostics?.estimatedInputTokens === undefined ? undefined : finite(diagnostics, "estimatedInputTokens", `${at}.diagnostics`)
      const afterTokens = diagnostics?.estimatedOutputTokens === undefined ? undefined : finite(diagnostics, "estimatedOutputTokens", `${at}.diagnostics`)
      const entriesReplaced = diagnostics?.entriesReplaced === undefined ? undefined : num(diagnostics, "entriesReplaced", `${at}.diagnostics`)
      const durationMs = diagnostics?.durationMs === undefined ? undefined : num(diagnostics, "durationMs", `${at}.diagnostics`)
      return {
        kind: "compaction",
        through: num(data, "through", at),
        status,
        ...(start === undefined ? {} : { start }),
        ...(strategy === undefined ? {} : { strategy }),
        ...(trigger === undefined ? {} : { trigger }),
        ...(reason === undefined ? {} : { reason }),
        ...(error === undefined ? {} : { error }),
        ...(beforeTokens === undefined ? {} : { beforeTokens }),
        ...(afterTokens === undefined ? {} : { afterTokens }),
        ...(entriesReplaced === undefined ? {} : { entriesReplaced }),
        ...(durationMs === undefined ? {} : { durationMs }),
      }
    }
    default:
      return { kind: "other" }
  }
}

/**
 * The `ask_user` input as Questions A.1 checks it. `undefined` when the input
 * breaks a rule: the server rejects such a call at once, so it gets no prompt.
 */
function readAskQuestions(input: Json): AskQuestion[] | undefined {
  if (!Array.isArray(input.questions) || input.questions.length < 1 || input.questions.length > 4) return undefined
  const ids = new Set<string>()
  const questions: AskQuestion[] = []
  for (const [index, item] of input.questions.entries()) {
    const question = askQuestion(item, String(index + 1))
    if (question === undefined || ids.has(question.id)) return undefined
    ids.add(question.id)
    questions.push(question)
  }
  return questions
}

function askQuestion(value: unknown, defaultId: string): AskQuestion | undefined {
  if (value === null || typeof value !== "object" || Array.isArray(value)) return undefined
  const source = value as Json
  const id = source.id ?? defaultId
  if (typeof id !== "string" || id === "") return undefined
  const header = source.header ?? undefined
  if (header !== undefined && typeof header !== "string") return undefined
  if (typeof header === "string" && [...header].length > 40) return undefined
  if (typeof source.question !== "string" || source.question.trim() === "") return undefined
  if (!Array.isArray(source.options) || source.options.length < 2 || source.options.length > 6) return undefined
  const labels = new Set<string>()
  const options: AskQuestion["options"] = []
  for (const item of source.options) {
    if (item === null || typeof item !== "object" || Array.isArray(item)) return undefined
    const option = item as Json
    if (typeof option.label !== "string" || option.label.trim() === "" || labels.has(option.label)) return undefined
    const description = option.description ?? undefined
    const preview = option.preview ?? undefined
    if (description !== undefined && typeof description !== "string") return undefined
    if (option.recommended !== undefined && option.recommended !== null && typeof option.recommended !== "boolean") return undefined
    if (preview !== undefined && (typeof preview !== "string" || [...preview].length > 4000)) return undefined
    labels.add(option.label)
    options.push({
      label: option.label,
      ...(typeof description === "string" ? { description } : {}),
      recommended: option.recommended === true,
      ...(typeof preview === "string" ? { preview } : {}),
    })
  }
  if (
    (source.multiSelect !== undefined && source.multiSelect !== null && typeof source.multiSelect !== "boolean") ||
    (source.allowCustom !== undefined && source.allowCustom !== null && typeof source.allowCustom !== "boolean")
  ) return undefined
  return {
    id,
    ...(typeof header === "string" ? { header } : {}),
    question: source.question,
    options,
    multiSelect: source.multiSelect === true,
    allowCustom: source.allowCustom !== false,
  }
}

function readAsks(calls: unknown[], at: string): AskCall[] {
  const asks: AskCall[] = []
  for (const [index, item] of calls.entries()) {
    const call = obj(item, `${at}[${index}]`)
    if (str(call, "name", `${at}[${index}]`) !== "ask_user") continue
    const questions = readAskQuestions(obj(call.input, `${at}[${index}].input`))
    if (questions !== undefined) asks.push({ callId: str(call, "id", `${at}[${index}]`), questions })
  }
  return asks
}

function readPlans(calls: unknown[], at: string): PlanCall[] {
  const plans: PlanCall[] = []
  for (const [index, item] of calls.entries()) {
    const call = obj(item, `${at}[${index}]`)
    if (str(call, "name", `${at}[${index}]`) !== "exit_plan_mode") continue
    const plan = obj(call.input, `${at}[${index}].input`).plan
    if (typeof plan === "string" && plan.trim() !== "") plans.push({ callId: str(call, "id", `${at}[${index}]`), plan })
  }
  return plans
}

export function readEvent(value: unknown, at: string): SessionEvent {
  const source = obj(value, at)
  const type = str(source, "type", at)
  const name = str(source, "name", at)
  const positionTag = type === "input" && name === "message" && Array.isArray(source.tags)
    ? source.tags.find((tag): tag is string => typeof tag === "string" && tag.startsWith(QUEUE_POSITION_TAG))
    : undefined
  const queuePosition = positionTag === undefined ? undefined : Number(positionTag.slice(QUEUE_POSITION_TAG.length))
  if (queuePosition !== undefined && (!Number.isSafeInteger(queuePosition) || queuePosition < 1)) fail(`${at}.tags`, "a positive queue position")
  return {
    id: str(source, "id", at),
    sequence: num(source, "sequence", at),
    createAt: num(source, "create_at", at),
    ...(queuePosition === undefined ? {} : { queuePosition }),
    content: content(type, name, obj(source.data, `${at}.data`), `${at}.data`),
  }
}


function readApproval(params: Json): ApprovalRequest {
  const at = "approval.request"
  const call = obj(params.call, `${at}.call`)
  const source = obj(params.source, `${at}.source`)
  const callId = source.kind === "tool" ? str(source, "call_id", `${at}.source`) : undefined
  const alwaysRules = params.alwaysRules === undefined ? undefined : arr(params.alwaysRules, `${at}.alwaysRules`).map((item, index): NonNullable<ApprovalRequest["alwaysRules"]>[number] => {
    const where = `${at}.alwaysRules[${index}]`
    const rule = obj(item, where)
    const command = str(rule, "command", where)
    const match = str(rule, "match", where)
    if (match !== "exact" && match !== "prefix") fail(`${where}.match`, "exact or prefix")
    const decision = str(rule, "decision", where)
    if (decision !== "allow" && decision !== "deny") fail(`${where}.decision`, "allow or deny")
    return { command, match, decision }
  })
  return {
    sessionId: str(params, "sessionId", at),
    branchId: str(params, "branchId", at),
    requestId: str(params, "requestId", at),
    ...(callId === undefined ? {} : { callId }),
    call: { name: str(call, "name", `${at}.call`), input: obj(call.input, `${at}.call.input`) },
    reason: str(params, "reason", at),
    ...(alwaysRules === undefined ? {} : { alwaysRules }),
  }
}

/** `session.auto_review.list`: the calls a line's review admitted or blocked, oldest first. */
export function readAutoReviews(value: unknown): AutoReview[] {
  return arr(obj(value, "result").records, "result.records").map((item, index) => {
    const at = `result.records[${index}]`
    const record = obj(item, at)
    const rule = optStr(record, "rule", at)
    return { callId: str(record, "callId", at), reason: str(record, "reason", at), blocked: record.decision === "blocked", ...(rule === undefined ? {} : { rule }) }
  })
}

export function readMemberApproval(value: unknown): MemberApprovalDetail {
  const at = "session.collaboration.approval.get"
  const source = obj(value, at)
  if (source.state === "ended") return { state: "ended" }
  if (source.state !== "pending") fail(at, "pending or ended")
  const descriptor = obj(source.descriptor, `${at}.descriptor`)
  const member = obj(descriptor.member, `${at}.member`)
  const call = obj(descriptor.call, `${at}.call`)
  return { state: "pending", approvalId: str(source, "approvalId", at), descriptor: {
    delegationId: str(descriptor, "delegationId", at), requestId: str(descriptor, "requestId", at), reason: str(descriptor, "reason", at),
    member: { agentId: str(member, "agentId", at), sessionId: str(member, "sessionId", at), branchId: str(member, "branchId", at) },
    call: { name: str(call, "name", at), input: obj(call.input, at) },
  } }
}

const RETRY_CAUSES: readonly RetryCause[] = ["http", "network", "empty-reply", "cut-off", "other"]

/** A pause before the next attempt; its end is set on this page's clock from the time left when it was sent. */
function readRetry(retry: Json, at: string): ModelRetry {
  const delay = num(retry, "delayMs", at)
  const cause = str(retry, "cause", at)
  const status = retry.status === undefined || retry.status === null ? undefined : num(retry, "status", at)
  return {
    attempt: num(retry, "attempt", at),
    attempts: num(retry, "attempts", at),
    until: Date.now() + delay,
    cause: RETRY_CAUSES.find((known) => known === cause) ?? "other",
    ...(status === undefined ? {} : { status }),
    message: str(retry, "message", at),
  }
}

/** Decodes a server notification; methods the web workspace does not use read as undefined. */
export function readNotification(method: string, value: unknown): Notification | undefined {
  const params = obj(value ?? {}, method)
  switch (method) {
    case "session.event":
      return {
        method,
        sessionId: str(params, "sessionId", method),
        branchId: str(params, "branchId", method),
        event: readEvent(params.event, `${method}.event`),
      }
    case "session.state":
      return {
        method,
        sessionId: str(params, "sessionId", method),
        branchId: str(params, "branchId", method),
        running: bool(params, "running", method),
        stopping: bool(params, "stopping", method),
      }
    case "session.model.progress": {
      const requestId = optStr(params, "requestId", method)
      const retry = params.retry === undefined || params.retry === null ? undefined : readRetry(obj(params.retry, `${method}.retry`), `${method}.retry`)
      return {
        method,
        progress: {
          sessionId: str(params, "sessionId", method),
          branchId: str(params, "branchId", method),
          ...(requestId === undefined ? {} : { requestId }),
          text: str(params, "text", method),
          textOffset: num(params, "textOffset", method),
          thinking: str(params, "thinking", method),
          thinkingOffset: num(params, "thinkingOffset", method),
          ...(retry === undefined ? {} : { retry }),
        },
      }
    }
    case "approval.request":
      return { method, request: readApproval(params) }
    case "approval.resolved":
    case "approval.cancelled":
      return {
        method,
        sessionId: str(params, "sessionId", method),
        branchId: str(params, "branchId", method),
        requestId: str(params, "requestId", method),
      }
    case "session.notice": {
      if (params.source === "SessionStore" && params.kind === "title") {
        const data = obj(params.data, method)
        return { method: "sessionTitleChanged", sessionId: str(params, "sessionId", method), title: optStr(data, "title", method), titleRevision: num(data, "titleRevision", method) }
      }
      if (params.source === "AutoReview" && (params.kind === "allowed" || params.kind === "blocked")) {
        const data = obj(params.data, method)
        const rule = optStr(data, "rule", method)
        return { method: "autoReview", sessionId: str(params, "sessionId", method), branchId: str(data, "branchId", method), callId: str(data, "callId", method), reason: str(data, "reason", method), blocked: params.kind === "blocked", ...(rule === undefined ? {} : { rule }) }
      }
      if (params.source === "PromptSuggestion" && (params.kind === "offer" || params.kind === "cleared")) {
        const data = obj(params.data, method)
        const sessionId = str(params, "sessionId", method)
        const turnId = str(data, "turnId", method)
        return params.kind === "offer" ? { method: "suggestionOffered", sessionId, turnId, text: str(data, "text", method) } : { method: "suggestionCleared", sessionId, turnId }
      }
      if (params.source === "IntelligenceBoost") {
        if (params.kind === "gate_triggered") {
          const data = obj(params.data, method)
          const sessionId = str(params, "sessionId", method)
          const branchId = str(data, "branchId", method)
          const turnStartSeq = data.turnStartSeq === undefined ? undefined : num(data, "turnStartSeq", method)
          const gapsCount = data.gapsCount === undefined ? undefined : num(data, "gapsCount", method)
          return {
            method: "intelligenceBoostGate",
            sessionId,
            branchId,
            ...(turnStartSeq === undefined ? {} : { turnStartSeq }),
            ...(gapsCount === undefined ? {} : { gapsCount }),
          }
        }
        const isCritic = params.kind === "critic_started" || params.kind === "critic_finished"
        const isEscalation = params.kind === "escalation_started" || params.kind === "escalation_finished"
        if (!isCritic && !isEscalation) return undefined
        const data = obj(params.data, method)
        const sessionId = str(params, "sessionId", method)
        const branchId = str(data, "branchId", method)
        const turnStartSeq = data.turnStartSeq === undefined ? undefined : num(data, "turnStartSeq", method)
        const filesCount = data.filesCount === undefined ? undefined : num(data, "filesCount", method)
        const level = optStr(data, "level", method)
        const verdict = optStr(data, "verdict", method)
        const durationMs = data.durationMs === undefined ? undefined : num(data, "durationMs", method)
        const model = optStr(data, "model", method)
        const toolSteps = data.toolSteps === undefined ? undefined : num(data, "toolSteps", method)
        const phase: "critic" | "escalation" = isEscalation ? "escalation" : "critic"
        return {
          method: "intelligenceBoostCritic",
          sessionId,
          branchId,
          active: params.kind === "critic_started" || params.kind === "escalation_started",
          phase,
          ...(turnStartSeq === undefined ? {} : { turnStartSeq }),
          ...(filesCount === undefined ? {} : { filesCount }),
          ...(level === undefined ? {} : { level }),
          ...(verdict === undefined ? {} : { verdict }),
          ...(durationMs === undefined ? {} : { durationMs }),
          ...(model === undefined ? {} : { model }),
          ...(toolSteps === undefined ? {} : { toolSteps }),
        }
      }
      if (params.source !== "Collaboration" || params.kind !== "memberApprovalEnded") return undefined
      const data = obj(params.data, method)
      return { method: "memberApprovalEnded", sessionId: str(params, "sessionId", method), branchId: str(data, "branchId", method), approvalId: str(data, "approvalId", method) }
    }
    case "session.closed": {
      const reason = optStr(params, "reason", method)
      return { method, sessionId: str(params, "sessionId", method), ...(reason === undefined ? {} : { reason }) }
    }
    default:
      return undefined
  }
}

function readMemberActivity(raw: unknown): MemberActivity | undefined {
  if (raw === null || raw === undefined || typeof raw !== "object" || Array.isArray(raw)) return undefined
  const source = raw as Record<string, unknown>
  const strList = (value: unknown): string[] => Array.isArray(value) ? value.filter((item): item is string => typeof item === "string") : []
  const optNum = (value: unknown): number | undefined => typeof value === "number" && Number.isFinite(value) ? value : undefined
  const worktreeBranch = typeof source.worktreeBranch === "string" && source.worktreeBranch !== "" ? source.worktreeBranch : undefined
  const worktreeCommits = optNum(source.worktreeCommits)
  const worktreeUncommitted = optNum(source.worktreeUncommitted)
  return {
    editedFiles: strList(source.editedFiles),
    execRuns: strList(source.execRuns),
    unresolvedDiagnostics: strList(source.unresolvedDiagnostics),
    verifiedAfterLastEdit: source.verifiedAfterLastEdit === true,
    sharedCwd: source.sharedCwd === true,
    ...(worktreeBranch === undefined ? {} : { worktreeBranch }),
    ...(worktreeCommits === undefined ? {} : { worktreeCommits }),
    ...(worktreeUncommitted === undefined ? {} : { worktreeUncommitted }),
  }
}
