import { computed, type ComputedRef } from "vue"
import { alwaysRules, approvalRisk, dirGrant, fileGrant, type ApprovalRisk } from "../../approvals"
import { MAIN_BRANCH, type ApprovalRequest, type PendingPlan, type PendingQuestion } from "../../rpc/protocol"
import { useChatStore } from "../../stores/chat"
import { sessionName, useSessionsStore, workspaceName } from "../../stores/sessions"
import { resolveToolDisplay } from "../session/transcript/tool-display"

type AttentionBase = {
  id: string
  sessionId: string
  sessionTitle: string
  workspace: string
  branchId: string
  branchLabel?: string
  isSubagent: boolean
  updatedAt: number
}

export type AttentionItem =
  | (AttentionBase & {
    kind: "approval"
    approval: ApprovalRequest
    toolLabelKey: string
    toolName: string
    summary: string
    reason: string
    risk?: ApprovalRisk
    isMember: boolean
    canSessionGrant: boolean
    canDirGrant: boolean
    canAlwaysAllow: boolean
  })
  | (AttentionBase & {
    kind: "unloaded-approval"
    pendingCount: number
  })
  | (AttentionBase & {
    kind: "plan"
    review: PendingPlan
    preview: string
  })
  | (AttentionBase & {
    kind: "question"
    question: PendingQuestion
    prompt: string
    questionCount: number
  })

export type AttentionCounts = {
  total: number
  approvals: number
  plans: number
  questions: number
}

function oneLine(text: string, max = 180): string {
  const clean = text.replace(/\s+/g, " ").trim()
  return clean.length <= max ? clean : `${clean.slice(0, max - 1).trimEnd()}…`
}

function summarizeCallInput(input: Record<string, unknown>): string {
  for (const key of ["command", "path", "file_path", "filePath", "url", "pattern", "query", "prompt", "action", "app"] as const) {
    const value = input[key]
    if (typeof value === "string" && value.trim() !== "") return oneLine(value, 220)
  }
  if (Array.isArray(input.paths)) {
    const paths = input.paths.filter((entry): entry is string => typeof entry === "string" && entry.trim() !== "")
    if (paths.length > 0) return oneLine(paths.join(", "), 220)
  }
  const keys = Object.keys(input)
  if (keys.length === 0) return ""
  try {
    return oneLine(JSON.stringify(input), 220)
  } catch {
    return keys.join(", ")
  }
}

function planPreview(plan: string): string {
  const lines = plan
    .split("\n")
    .map((line) => line.replace(/^\s*#+\s*/, "").trim())
    .filter((line) => line !== "")
  return oneLine(lines.slice(0, 2).join(" — "), 220)
}

function itemPriority(item: AttentionItem): number {
  if (item.kind === "approval") {
    if (item.risk?.level === "danger") return 0
    if (item.risk?.level === "warning") return 1
    return 2
  }
  if (item.kind === "unloaded-approval") return 3
  if (item.kind === "plan") return 4
  return 5
}

/**
 * Aggregates every waiting approval, plan review and question across all loaded
 * sessions (main lines, child lines and subagent members) as well as unattached
 * sessions reporting pending approvals in the directory.
 */
export function useAttentionItems(): {
  items: ComputedRef<AttentionItem[]>
  counts: ComputedRef<AttentionCounts>
} {
  const chat = useChatStore()
  const sessions = useSessionsStore()

  const items = computed<AttentionItem[]>(() => {
    const list: AttentionItem[] = []
    const seenSessions = new Set<string>()

    const metaFor = (sessionId: string, branchId: string): Omit<AttentionBase, "id"> => {
      const summary = sessions.byId.get(sessionId)
      const view = chat.views[sessionId]
      const branchLabel = branchId === MAIN_BRANCH
        ? undefined
        : view?.lines.find((line) => line.id === branchId)?.purpose || branchId.slice(0, 8)
      return {
        sessionId,
        sessionTitle: summary === undefined ? sessionId.slice(0, 8) : sessionName(summary),
        workspace: summary === undefined ? "" : workspaceName(summary.cwd),
        branchId,
        ...(branchLabel === undefined ? {} : { branchLabel }),
        isSubagent: summary?.parentSessionId !== undefined,
        updatedAt: summary?.updatedAt ?? 0,
      }
    }

    for (const [sessionId, view] of Object.entries(chat.views)) {
      if (view === undefined || view.status === "closed") continue
      if (view.status === "ready" || view.approvals.length > 0) seenSessions.add(sessionId)

      for (const approval of view.approvals) {
        const isMember = approval.call.name === "member_approval_allow"
        const display = resolveToolDisplay(approval.call.name, approval.call.input)
        const risk = isMember ? undefined : approvalRisk(approval.call)
        list.push({
          ...metaFor(sessionId, approval.branchId),
          id: `approval:${sessionId}:${approval.branchId}:${approval.requestId}`,
          kind: "approval",
          approval,
          toolLabelKey: display.labelKey,
          toolName: approval.call.name,
          summary: isMember ? "" : summarizeCallInput(approval.call.input),
          reason: approval.reason,
          ...(risk === undefined ? {} : { risk }),
          isMember,
          canSessionGrant: !isMember && fileGrant(approval) !== undefined,
          canDirGrant: !isMember && dirGrant(approval) !== undefined,
          canAlwaysAllow: !isMember && alwaysRules(approval) !== undefined,
        })
      }

      for (const review of view.reviews) {
        list.push({
          ...metaFor(sessionId, review.branchId),
          id: `plan:${sessionId}:${review.branchId}:${review.requestId}:${review.callId}`,
          kind: "plan",
          review,
          preview: planPreview(review.plan),
        })
      }

      for (const question of view.questions) {
        const first = question.questions[0]
        const prompt = oneLine(first?.question ?? first?.header ?? "", 220)
        list.push({
          ...metaFor(sessionId, question.branchId),
          id: `question:${sessionId}:${question.branchId}:${question.requestId}:${question.callId}`,
          kind: "question",
          question,
          prompt,
          questionCount: question.questions.length,
        })
      }
    }

    for (const session of sessions.byId.values()) {
      if (seenSessions.has(session.sessionId)) continue
      const pending = session.pendingApprovals ?? 0
      if (pending <= 0) continue
      list.push({
        ...metaFor(session.sessionId, MAIN_BRANCH),
        id: `unloaded:${session.sessionId}`,
        kind: "unloaded-approval",
        pendingCount: pending,
      })
    }

    return list.sort((left, right) =>
      itemPriority(left) - itemPriority(right)
      || right.updatedAt - left.updatedAt
      || left.id.localeCompare(right.id),
    )
  })

  const counts = computed<AttentionCounts>(() => {
    let approvals = 0
    let plans = 0
    let questions = 0
    for (const item of items.value) {
      if (item.kind === "approval") approvals += 1
      else if (item.kind === "unloaded-approval") approvals += item.pendingCount
      else if (item.kind === "plan") plans += 1
      else questions += 1
    }
    return { total: approvals + plans + questions, approvals, plans, questions }
  })

  return { items, counts }
}
