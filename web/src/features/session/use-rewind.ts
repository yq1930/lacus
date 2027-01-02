import { useI18n } from "vue-i18n"
import { useRouter } from "vue-router"
import { RpcError } from "../../rpc/client"
import { MAIN_BRANCH, type ModelId } from "../../rpc/protocol"
import { useChatStore } from "../../stores/chat"
import { useSessionsStore } from "../../stores/sessions"
import { useToastStore } from "../../stores/toast"
import { useUiStore, type Pane } from "../../stores/ui"
import { useComposerDrafts } from "./composer/composer-drafts"
import { restoreMessages, type SentMessage } from "./composer/queued-draft"
import { forkRefusal, rewindFiles, type RewindTurn } from "./rewind"

/** How long a rewind's toast offers Undo. */
const UNDO_MS = 10_000

export type Restored = { restored: number; stopped?: string }

/** A retry's send (`resend`): the message as it was, with the model it runs on when another, named as the menu shows it. */
export type RetryOptions = { model?: ModelId & { name: string } }

function messageOf(cause: unknown): string {
  return cause instanceof Error ? cause.message : String(cause)
}

/**
 * The steps a rewind is made of (file-rewind.md §11), for the rewind dialog and a message's edit: the
 * fork before a message, the undoing of the turns' file changes since, and the move to the fork, whose
 * original is archived.
 */
export function useRewind(options?: { pane?: () => Pane | undefined }) {
  const { t, locale } = useI18n()
  const router = useRouter()
  const chat = useChatStore()
  const sessions = useSessionsStore()
  const toast = useToastStore()
  const ui = useUiStore()
  const drafts = useComposerDrafts()

  async function openSession(targetId: string): Promise<void> {
    if (options?.pane?.() === "split") {
      await sessions.refresh(true)
      ui.openSplit(targetId)
      return
    }
    await router.push({ name: "chat-session", params: { sessionId: targetId } })
  }

  /** Sentences one after another, each ending in a full stop, as the locale writes them. */
  function sentences(parts: readonly string[]): string {
    const zh = locale.value.startsWith("zh")
    return parts.filter((part) => part !== "").map((part) => /[。！？.!?]$/.test(part) ? part : `${part}${zh ? "。" : "."}`).join(zh ? "" : " ")
  }

  /** A path as the Session's workspace names it, where it lies inside. */
  function shown(path: string, cwd: string | undefined): string {
    const root = cwd?.replace(/[\\/]+$/, "")
    return root !== undefined && root !== "" && (path.startsWith(`${root}/`) || path.startsWith(`${root}\\`)) ? path.slice(root.length + 1) : path
  }

  /** Forks the Session before `cut`; a refusal throws in words the operator can act on. */
  async function forkBefore(sessionId: string, cut: number): Promise<string> {
    try {
      return await chat.fork(sessionId, cut)
    } catch (cause) {
      const refused = forkRefusal(messageOf(cause))
      throw new Error(refused === undefined ? messageOf(cause) : t(refused))
    }
  }

  /** How many of the files `turns` changed could be restored now. */
  async function restorableSince(sessionId: string, turns: readonly RewindTurn[]): Promise<number> {
    if (turns.length === 0) return 0
    const found = await Promise.all(turns.map((turn) => chat.turnChanges(sessionId, MAIN_BRANCH, turn.turnId)))
    return rewindFiles(found).filter((file) => file.status === "restorable").length
  }

  /**
   * Undoes the file changes of `turns`, the latest first, each turn's restorable files as they are
   * when it comes up; stops at the first failure, as `session.files.rewind` stops in place.
   */
  async function restore(sessionId: string, turns: readonly RewindTurn[], cwd: string | undefined, onlyPaths?: ReadonlySet<string>): Promise<Restored> {
    const done = new Set<string>()
    for (const turn of turns) {
      try {
        const found = await chat.turnChanges(sessionId, MAIN_BRANCH, turn.turnId)
        const paths = found.files
          .filter((file) => file.status === "restorable" && (onlyPaths === undefined || onlyPaths.has(file.path)))
          .map((file) => file.path)
        if (paths.length === 0) continue
        const result = await chat.rewindTurn(sessionId, MAIN_BRANCH, turn.turnId, paths)
        for (const path of [...result.restored, ...result.removed]) done.add(path)
        if (result.failed !== undefined) return { restored: done.size, stopped: t("changes.stopped", { path: shown(result.failed.path, cwd), message: result.failed.message }) }
      } catch (cause) {
        return { restored: done.size, stopped: cause instanceof RpcError && cause.appError === "rewind_conflict" ? t("rewind.conflict") : messageOf(cause) }
      }
    }
    return { restored: done.size }
  }

  /** What a restore did, as a sentence; nothing when it restored nothing. */
  function restoredWords(outcome: Restored): string {
    return outcome.restored > 0 ? t("timeline.filesRewound", { count: outcome.restored }, outcome.restored) : ""
  }

  /** Opens the fork in the original's place and archives the original; says whether it was archived. */
  async function moveTo(original: string, forked: string): Promise<boolean> {
    sessions.announce()
    void sessions.refresh()
    await openSession(forked)
    try {
      await sessions.setArchived(original, true)
      return true
    } catch {
      return false
    }
  }

  /** Takes a rewind's conversation back, as Claude Code's Undo rewind: the archived one returns and the fork is archived; files stay as they are. */
  async function undo(original: string, forked: string): Promise<void> {
    try {
      await sessions.setArchived(original, false)
      await openSession(original)
      await sessions.setArchived(forked, true)
      drafts.discardSession(forked)
    } catch (cause) {
      toast.push({ tone: "danger", title: t("rewind.undoFailed"), description: messageOf(cause) })
    }
  }

  /**
   * After a conversation rewind: the message goes back into the fork's composer, the fork opens and
   * the original is archived, with Undo offered for a while.
   */
  async function leave(original: string, forked: string, message: SentMessage, outcome: Restored): Promise<void> {
    restoreMessages(drafts.get(`session:${forked}:main`), [message])
    const archived = await moveTo(original, forked)
    toast.push({
      tone: outcome.stopped === undefined ? "success" : "danger",
      title: t("rewind.done"),
      description: sentences([restoredWords(outcome), outcome.stopped ?? "", t(archived ? "rewind.archived" : "rewind.notArchived")]),
      ...(archived ? { action: { label: t("rewind.undo"), run: () => undo(original, forked) } } : {}),
      // Time to look at the new conversation before deciding to take it back; hovering holds it.
      ...(outcome.stopped === undefined ? { durationMs: UNDO_MS } : { sticky: true }),
    })
  }

  /**
   * A message's edit, as Claude Code's Rewind and send: the fork before the message, the files since
   * restored when `turns` are given, and the edit sent in the fork, which opens in the original's place.
   * A refused fork throws and changes nothing; once the fork exists, a restore that stops part way or
   * a send that fails leaves the edit in the fork's composer to send when the operator is ready.
   * `retry` sends the message as it was, as a turn's Retry does, the fork switched to `retry.model`
   * first when one is given; a switch that fails sends nothing either.
   */
  async function resend(sessionId: string, cut: number, turns: readonly RewindTurn[] | undefined, edit: SentMessage, cwd: string | undefined, retry?: RetryOptions): Promise<void> {
    const forked = await forkBefore(sessionId, cut)
    const outcome = turns === undefined ? { restored: 0 } : await restore(sessionId, turns, cwd)
    let unsent = outcome.stopped === undefined ? undefined : t(retry === undefined ? "rewind.notSent" : "retry.notSent")
    if (unsent === undefined && retry?.model !== undefined) {
      try {
        await chat.setModel(forked, { providerId: retry.model.providerId, modelId: retry.model.modelId })
      } catch (cause) {
        unsent = t("retry.modelFailed", { model: retry.model.name, message: messageOf(cause) })
      }
    }
    if (unsent === undefined) {
      try {
        await chat.submit(forked, MAIN_BRANCH, edit.text, { images: [...edit.images], pastes: [] })
      } catch (cause) {
        unsent = t(retry === undefined ? "rewind.sendFailed" : "retry.sendFailed", { message: messageOf(cause) })
      }
    }
    if (unsent !== undefined) restoreMessages(drafts.get(`session:${forked}:main`), [edit])
    const archived = await moveTo(sessionId, forked)
    const after = t(archived ? "rewind.archived" : "rewind.notArchived")
    const sent = retry === undefined ? t("rewind.sent") : retry.model === undefined ? t("retry.sent") : t("retry.sentWith", { model: retry.model.name })
    toast.push(unsent === undefined
      ? { tone: "success", title: sent, description: sentences([restoredWords(outcome), after]) }
      : { tone: "danger", title: t("rewind.done"), description: sentences([restoredWords(outcome), outcome.stopped ?? "", unsent, after]), sticky: true })
  }

  return { sentences, shown, forkBefore, restorableSince, restore, restoredWords, leave, resend }
}
