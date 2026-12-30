import { ref } from "vue"
import { useRoute, useRouter } from "vue-router"
import { useI18n } from "vue-i18n"
import { copyText } from "../../clipboard"
import { closeDesktopWindow, openSessionWindow, soloWindow } from "../../desktop"
import type { TranslationKey } from "../../i18n"
import type { SessionSummary } from "../../rpc/protocol"
import { sessionName, useSessionsStore } from "../../stores/sessions"
import { useToastStore } from "../../stores/toast"
import { useUiStore } from "../../stores/ui"
import { useComposerDrafts } from "../session/composer/composer-drafts"

/** What a sidebar row asks its list to do with its Session. */
export type SessionAction = "rename" | "archive" | "delete" | "group" | "window"

/** What a Session's menus do beyond navigation, for the sidebar's rows and the session header's title. */
export function useSessionActions() {
  const { t } = useI18n()
  const route = useRoute()
  const router = useRouter()
  const sessions = useSessionsStore()
  const toast = useToastStore()
  const ui = useUiStore()
  const drafts = useComposerDrafts()
  const busy = ref(false)

  async function copy(text: string, done: TranslationKey): Promise<void> {
    try {
      await copyText(text)
      toast.push({ tone: "success", title: t(done) })
    } catch {
      toast.push({ tone: "danger", title: t("chat.copyFailed") })
    }
  }

  /** Clears a disposed Session's split, unread and (on delete) remembered tabs. */
  function cleanDisposed(sessionId: string, kind: "archive" | "delete"): void {
    if (ui.splitSessionId === sessionId) ui.closeSplit()
    ui.markRead(sessionId)
    if (kind === "delete") ui.resetSessionTabs(sessionId)
  }

  async function undoArchive(session: SessionSummary): Promise<void> {
    if (busy.value) return
    busy.value = true
    try {
      await sessions.setArchived(session.sessionId, false)
    } catch (cause) {
      toast.push({ tone: "danger", title: t("sidebar.actionFailed"), description: cause instanceof Error ? cause.message : String(cause) })
    } finally {
      busy.value = false
    }
  }

  /** Archives or deletes `session` (a deletion is confirmed by the caller), leaving its page for a new Session in its workspace. */
  async function dispose(kind: "archive" | "delete", session: SessionSummary): Promise<void> {
    if (busy.value) return
    busy.value = true
    try {
      if (kind === "archive") await sessions.setArchived(session.sessionId, true)
      else {
        await sessions.remove(session.sessionId)
        drafts.discardSession(session.sessionId)
        ui.unpin(session.sessionId)
        ui.moveToSessionGroup(session.sessionId, undefined)
      }
      cleanDisposed(session.sessionId, kind)
      if (ui.lastSessionId === session.sessionId) ui.lastSessionId = undefined
      if (route.params.sessionId === session.sessionId) {
        if (soloWindow) await closeDesktopWindow().catch(() => undefined)
        else await router.replace({ name: "chat-new", query: { cwd: session.cwd } })
      }
      if (kind === "archive") {
        toast.push({
          tone: "success",
          title: t("sessions.done.archive", { count: 1 }, 1),
          description: sessionName(session),
          durationMs: 6000,
          action: { label: t("common.undo"), run: () => void undoArchive(session) },
        })
      }
    } catch (cause) {
      toast.push({ tone: "danger", title: t("sidebar.actionFailed"), description: cause instanceof Error ? cause.message : String(cause) })
    } finally {
      busy.value = false
    }
  }

  /**
   * Archives, restores or deletes several Sessions at once (a deletion is confirmed by the caller), as
   * the All sessions page's selection does, and says how it went; the ids it changed.
   */
  async function disposeEach(kind: "archive" | "unarchive" | "delete", chosen: readonly SessionSummary[]): Promise<string[]> {
    if (busy.value || chosen.length === 0) return []
    busy.value = true
    try {
      const ids = chosen.map((session) => session.sessionId)
      const result = kind === "delete" ? await sessions.removeEach(ids) : await sessions.setArchivedEach(ids, kind === "archive")
      for (const sessionId of result.done) {
        if (kind === "delete") {
          drafts.discardSession(sessionId)
          ui.unpin(sessionId)
          ui.moveToSessionGroup(sessionId, undefined)
        }
        if (kind !== "unarchive") cleanDisposed(sessionId, kind)
        if (kind !== "unarchive" && ui.lastSessionId === sessionId) ui.lastSessionId = undefined
      }
      const count = result.done.length
      if (result.error === undefined) toast.push({ tone: "success", title: t(`sessions.done.${kind}`, { count }, count) })
      else toast.push({ tone: "danger", title: t("sessions.partial", { done: count, failed: ids.length - count }), description: result.error })
      return result.done
    } finally {
      busy.value = false
    }
  }

  /** Opens `sessionId` in a desktop window of its own. */
  async function openWindow(sessionId: string): Promise<void> {
    try {
      await openSessionWindow(sessionId)
    } catch (cause) {
      toast.push({ tone: "danger", title: t("sidebar.actionFailed"), description: cause instanceof Error ? cause.message : String(cause) })
    }
  }

  return { busy, copy, dispose, disposeEach, openWindow }
}
