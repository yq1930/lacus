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
  const working = computed(() => (chat.views[sessionId()]?.members ?? []).filter((member) => member.finish === undefined))
  const stoppable = computed(() => [...new Set(working.value.flatMap((member) => member.sessionId === undefined ? [] : [member.sessionId]))])

  async function stopAll(): Promise<void> {
    const targets = stoppable.value
    if (stopping.value || targets.length === 0) return
    stopping.value = true
    try {
      const settled = await Promise.allSettled(targets.map((target) => chat.stop(target, MAIN_BRANCH, MEMBER_STOP_REASON)))
      const failed = settled.flatMap((result) => result.status === "rejected" ? [result.reason] : [])
      if (failed.length > 0) {
        const cause = failed[0]
        toast.push({ tone: "danger", title: t("members.stopFailed", { count: failed.length }, failed.length), description: cause instanceof Error ? cause.message : String(cause) })
      }
    } finally {
      stopping.value = false
    }
  }

  return { working, stoppable, stopping, stopAll }
}
