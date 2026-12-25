import type { SessionMember, SessionView } from "../../../stores/chat"

type Translate = (key: string, params?: Record<string, unknown>, plural?: number) => string

export function clipMemberLine(text: string, max = 120): string {
  const line = text.replace(/\s+/g, " ").trim()
  if (line === "") return ""
  const characters = [...line]
  return characters.length <= max ? line : `${characters.slice(0, max).join("").trimEnd()}…`
}

/** What a member is doing right now, or the first line of its result once finished. */
export function memberActivityOf(
  member: SessionMember,
  memberView: SessionView | undefined,
  t: Translate,
): string | undefined {
  if (member.finish !== undefined) {
    const first = member.finish.text.split("\n").map((line) => line.trim()).find((line) => line !== "") ?? ""
    const summary = clipMemberLine(first)
    return summary === "" ? undefined : summary
  }
  if (member.sessionId === undefined || memberView === undefined) return undefined
  if (memberView.status === "loading") return t("members.starting")
  const rows = memberView.transcript !== undefined ? memberView.transcript.active : memberView.rows
  for (let index = rows.length - 1; index >= 0; index--) {
    const row = rows[index]!
    if (row.kind === "tool" && row.pending) return t("members.activity.tool", { name: row.name })
    if (row.kind === "thinking" && row.streaming) return t("members.activity.thinking")
  }
  const toolSteps = memberStepCountOf(memberView)
  if (toolSteps > 0) return t("members.activity.steps", { count: toolSteps }, toolSteps)
  if (memberView.running) return t("members.activity.working")
  return undefined
}

/** Counts tool calls recorded on a member's own Session view. */
export function memberStepCountOf(memberView: SessionView | undefined): number {
  if (memberView === undefined) return 0
  let count = 0
  const rows = memberView.structuralRows ?? memberView.rows
  for (const row of rows) if (row.kind === "tool") count++
  return count
}

/** Pending approvals waiting on this member (inside its own view or forwarded via its leader). */
export function memberPendingApprovals(
  member: SessionMember,
  leaderView: SessionView | undefined,
  memberView: SessionView | undefined,
): number {
  let count = memberView?.approvals.length ?? 0
  if (leaderView !== undefined && member.sessionId !== undefined) {
    for (const approval of leaderView.approvals) {
      if (approval.call.name !== "member_approval_allow") continue
      const target = approval.call.input.memberSessionId ?? approval.call.input.sessionId
      if (typeof target === "string" && target === member.sessionId) count++
    }
  }
  return count
}

/** Total pending approvals across all active members (including forwarded `member_approval_allow` requests). */
export function totalPendingMemberApprovals(
  leaderView: SessionView | undefined,
  views: Readonly<Record<string, SessionView | undefined>>,
): number {
  if (leaderView === undefined) return 0
  let own = 0
  for (const member of leaderView.members) {
    if (member.finish !== undefined) continue
    const memberView = member.sessionId === undefined ? undefined : views[member.sessionId]
    own += memberView?.approvals.length ?? 0
  }
  const forwarded = leaderView.approvals.filter((approval) => approval.call.name === "member_approval_allow").length
  return Math.max(own, forwarded)
}
