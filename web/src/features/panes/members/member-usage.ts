import { computed, onActivated, onBeforeUnmount, onDeactivated, reactive, watch } from "vue"
import type { ModelId, UsageReport } from "../../../rpc/protocol"
import { useChatStore, type SessionMember } from "../../../stores/chat"
import { useConnectionStore } from "../../../stores/connection"

/**
 * The usage report of each member Session, keyed by `${sessionId}:${finish?.at ?? "live"}` so a
 * running report is never mistaken for the final one. Completed members are read even when their
 * Session was never opened here; a member that finishes, changes running state or whose view
 * methods become ready triggers a fresh read.
 */
export function useMemberUsageReports(members: () => readonly SessionMember[], owner: () => string | undefined) {
  const chat = useChatStore()
  const connection = useConnectionStore()
  const reports = reactive(new Map<string, UsageReport>())
  const attempted = new Map<string, string>()
  const latest = new Map<string, number>()
  let generation = 0
  let tokenSeq = 0
  let mounted = true
  let active = true

  function cacheKey(member: SessionMember): string | undefined {
    return member.sessionId === undefined ? undefined : `${member.sessionId}:${member.finish?.at ?? "live"}`
  }

  function reportOf(member: SessionMember): UsageReport | undefined {
    const key = cacheKey(member)
    if (key === undefined) return undefined
    const fromCache = reports.get(key)
    if (fromCache !== undefined) return fromCache
    return member.sessionId === undefined ? undefined : chat.views[member.sessionId]?.usageReport
  }

  function modelOf(member: SessionMember): ModelId | undefined {
    const view = member.sessionId === undefined ? undefined : chat.views[member.sessionId]
    if (view?.model !== undefined) return view.model
    const slice = reportOf(member)?.byModel?.[0]
    return slice === undefined ? undefined : { providerId: slice.providerId, modelId: slice.modelId }
  }

  function refresh(): void {
    if (!mounted || !active) return
    const ownerId = owner()
    const current = generation
    for (const member of members()) {
      const sessionId = member.sessionId
      const key = cacheKey(member)
      if (sessionId === undefined || key === undefined) continue
      const view = chat.views[sessionId]
      if (view !== undefined && !view.methods.includes("session.usage.report")) continue
      const state = `${key}|${view?.running === true ? "running" : "idle"}|${view === undefined ? "noview" : "view"}`
      if (attempted.get(key) === state) continue
      attempted.set(key, state)
      const token = ++tokenSeq
      latest.set(key, token)
      void chat.usageReport(sessionId).then((report) => {
        if (!mounted || generation !== current || owner() !== ownerId) return
        if (latest.get(key) !== token) return
        if (!members().some((item) => item.sessionId === sessionId && cacheKey(item) === key)) return
        reports.set(key, report)
        const target = chat.views[sessionId]
        if (target !== undefined) target.usageReport = report
      }).catch(() => {
        if (latest.get(key) === token) attempted.delete(key)
      })
    }
  }

  const stateSource = computed(() => {
    owner()
    return members().map((member) => {
      const view = member.sessionId === undefined ? undefined : chat.views[member.sessionId]
      const methods = view === undefined ? "noview" : view.methods.includes("session.usage.report") ? "ready" : `wait:${view.methods.length}`
      return `${member.sessionId ?? ""}\u0001${member.finish?.at ?? "live"}\u0001${view?.running === true ? 1 : 0}\u0001${methods}`
    }).join("\u0002")
  })

  watch(() => owner(), () => {
    ++generation
    reports.clear()
    attempted.clear()
    latest.clear()
    refresh()
  }, { immediate: true })
  watch(stateSource, refresh)
  watch(() => connection.phase, (phase) => { if (phase === "connected") refresh() })
  onActivated(() => {
    active = true
    refresh()
  })
  onDeactivated(() => {
    active = false
  })
  onBeforeUnmount(() => {
    mounted = false
    active = false
    ++generation
  })

  return { reportOf, modelOf }
}
