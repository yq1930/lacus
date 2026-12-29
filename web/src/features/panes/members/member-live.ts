import { computed, onActivated, onBeforeUnmount, onDeactivated, reactive, watch } from "vue"
import type { MemberApprovalDescriptor } from "../../../rpc/protocol"
import { useChatStore, type SessionMember, type SessionView } from "../../../stores/chat"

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

/** Retry delays for descriptor reads that failed on a transient RPC error. */
const APPROVAL_RETRY_MS = [1_500, 4_000] as const

/** Lazily resolves forwarded `member_approval_allow` requests on `sessionId` to their target member descriptors. */
export function useMemberApprovalDescriptors(sessionId: () => string): Map<string, MemberApprovalDescriptor> {
  const chat = useChatStore()
  const descriptors = reactive(new Map<string, MemberApprovalDescriptor>())
  const fetching = new Set<string>()
  const retries = new Map<string, number>()
  const timers = new Set<ReturnType<typeof setTimeout>>()
  let seq = 0
  let unmounted = false
  let active = true

  const forwarded = computed(() =>
    (chat.views[sessionId()]?.approvals ?? []).filter((approval) => approval.call.name === "member_approval_allow"),
  )

  function clearTimers(): void {
    for (const timer of timers) clearTimeout(timer)
    timers.clear()
  }

  function scheduleRetry(key: string, currentSeq: number): void {
    if (!active) return
    const attempt = retries.get(key) ?? 0
    const delay = APPROVAL_RETRY_MS[attempt]
    if (delay === undefined) return
    retries.set(key, attempt + 1)
    const timer = setTimeout(() => {
      timers.delete(timer)
      if (unmounted || !active || currentSeq !== seq) return
      sync()
    }, delay)
    timers.add(timer)
  }

  function sync(): void {
    if (!active) return
    const currentSession = sessionId()
    const list = forwarded.value
    const currentSeq = seq
    const activeKeys = new Set(list.map((approval) => `${approval.branchId}:${approval.requestId}`))
    for (const key of [...descriptors.keys()]) {
      if (!activeKeys.has(key)) descriptors.delete(key)
    }
    for (const key of [...retries.keys()]) {
      if (!activeKeys.has(key)) retries.delete(key)
    }
    if (typeof chat.memberApproval !== "function") return
    for (const approval of list) {
      const key = `${approval.branchId}:${approval.requestId}`
      if (descriptors.has(key) || fetching.has(key)) continue
      fetching.add(key)
      void chat.memberApproval(currentSession, approval).then((detail) => {
        if (unmounted || currentSeq !== seq || detail.state !== "pending") return
        const stillActive = (chat.views[currentSession]?.approvals ?? []).some(
          (item) => item.call.name === "member_approval_allow" && `${item.branchId}:${item.requestId}` === key,
        )
        if (stillActive) {
          retries.delete(key)
          descriptors.set(key, detail.descriptor)
        }
      }).catch(() => {
        if (unmounted || currentSeq !== seq) return
        scheduleRetry(key, currentSeq)
      }).finally(() => {
        if (currentSeq === seq) fetching.delete(key)
      })
    }
  }

  watch([sessionId, forwarded], ([currentSession], [prevSession]) => {
    if (currentSession !== prevSession) {
      ++seq
      descriptors.clear()
      fetching.clear()
      retries.clear()
      clearTimers()
    }
    sync()
  }, { immediate: true })

  onActivated(() => {
    if (active) return
    active = true
    retries.clear()
    sync()
  })

  onDeactivated(() => {
    active = false
    ++seq
    fetching.clear()
    clearTimers()
  })

  onBeforeUnmount(() => {
    unmounted = true
    active = false
    ++seq
    clearTimers()
  })

  return descriptors
}

/** Pending approvals waiting on this member (inside its own view or forwarded via its leader). */
export function memberPendingApprovals(
  member: SessionMember,
  leaderView: SessionView | undefined,
  memberView: SessionView | undefined,
  descriptors?: ReadonlyMap<string, MemberApprovalDescriptor>,
): number {
  const own = memberView?.approvals.length ?? 0
  let forwarded = 0
  if (leaderView !== undefined) {
    // Touch reactive Map size so Vue tracks updates as descriptors resolve.
    void descriptors?.size
    for (const approval of leaderView.approvals) {
      if (approval.call.name !== "member_approval_allow") continue
      const descriptor = descriptors?.get(`${approval.branchId}:${approval.requestId}`)
      if (descriptor !== undefined) {
        if (descriptor.delegationId === member.requestId
          || (member.sessionId !== undefined && descriptor.member.sessionId === member.sessionId)) {
          forwarded++
        }
        continue
      }
      if (member.sessionId !== undefined) {
        const target = approval.call.input.memberSessionId ?? approval.call.input.sessionId
        if (typeof target === "string" && target === member.sessionId) forwarded++
      }
    }
  } else if (descriptors !== undefined && descriptors.size > 0) {
    for (const descriptor of descriptors.values()) {
      if (descriptor.delegationId === member.requestId
        || (member.sessionId !== undefined && descriptor.member.sessionId === member.sessionId)) {
        forwarded++
      }
    }
  }
  return Math.max(own, forwarded)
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
