import { computed, ref } from "vue"
import { useI18n } from "vue-i18n"
import { MAIN_BRANCH } from "../../../rpc/protocol"
import { useChatStore } from "../../../stores/chat"
import { useToastStore } from "../../../stores/toast"

/**
 * Why a member stopped, as its report tells the leader: a stopped member still
 * reports, and its leader, idle or not, reads the report as its next input.
 */
export const MEMBER_STOP_REASON = "The user stopped this member from the Lacus workspace. Do not restart or reassign its work unless the user asks."

/**
 * The members of a Session still at work, and one call that stops them all:
 * each member's own Session, as its own stop does. A member whose Session
 * delivery has not named yet cannot be stopped from here.
 */
export function useMemberStop(sessionId: () => string) {
  const { t } = useI18n()
  const chat = useChatStore()
  const toast = useToastStore()
  const stopping = ref(false)
  const stoppingIds = ref<ReadonlySet<string>>(new Set())
  const working = computed(() => (chat.views[sessionId()]?.members ?? []).filter((member) => member.finish === undefined))
  const stoppable = computed(() => [...new Set(working.value.flatMap((member) => member.sessionId === undefined ? [] : [member.sessionId]))])

  function reportStoppedFailed(failed: readonly unknown[]): void {
    if (failed.length === 0) return
    const cause = failed[0]
    toast.push({ tone: "danger", title: t("members.stopFailed", { count: failed.length }, failed.length), description: cause instanceof Error ? cause.message : String(cause) })
  }

  async function stopAll(): Promise<void> {
    // A member already being stopped on its own is not stopped a second time.
    const targets = stoppable.value.filter((target) => !stoppingIds.value.has(target))
    if (stopping.value || targets.length === 0) return
    stopping.value = true
    try {
      const settled = await Promise.allSettled(targets.map((target) => chat.stop(target, MAIN_BRANCH, MEMBER_STOP_REASON)))
      const failed = settled.flatMap((result) => result.status === "rejected" ? [result.reason] : [])
      reportStoppedFailed(failed)
    } finally {
      stopping.value = false
    }
  }

  /** Stops one member's Session; a second click while the request is in flight is ignored. */
  async function stopOne(memberSessionId: string): Promise<void> {
    if (memberSessionId === "" || stoppingIds.value.has(memberSessionId)) return
    stoppingIds.value = new Set([...stoppingIds.value, memberSessionId])
    try {
      await chat.stop(memberSessionId, MAIN_BRANCH, MEMBER_STOP_REASON)
    } catch (cause) {
      reportStoppedFailed([cause])
    } finally {
      const next = new Set(stoppingIds.value)
      next.delete(memberSessionId)
      stoppingIds.value = next
    }
  }

  return { working, stoppable, stopping, stoppingIds, stopAll, stopOne }
}
