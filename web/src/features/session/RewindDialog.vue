<script setup lang="ts">
import { computed, nextTick, onBeforeUnmount, ref, useId } from "vue"
import { useI18n } from "vue-i18n"
import { useRouter } from "vue-router"
import { ArrowLeft, FilePlus, FileText } from "lucide-vue-next"
import type { TranslationKey } from "../../i18n"
import { RpcError } from "../../rpc/client"
import { MAIN_BRANCH, type FileChange, type TurnChanges } from "../../rpc/protocol"
import { useChatStore } from "../../stores/chat"
import { useSessionsStore } from "../../stores/sessions"
import { useToastStore } from "../../stores/toast"
import { useComposerDrafts } from "./composer/composer-drafts"
import { restoreMessages } from "./composer/queued-draft"
import { forkRefusal, rewindCommands, rewindFiles, turnsSince, type RewindMessage, type RewindScope, type RewindTurn } from "./rewind"
import { formatTimelineTimestamp } from "./transcript/timeline-time"

/**
 * Rewind, as Claude Code's (file-rewind.md §11): back to before a message of the main line, its
 * conversation, its code or both. Opened on a message, or without one (`/rewind`, Esc Esc) to pick it.
 * `messages` and `turns` are the loaded main line's, oldest first; `unavailable` says why nothing can
 * be rewound now; `backgroundTasks` counts the commands still running, which stay where they are.
 */
const props = defineProps<{
  sessionId: string
  messages: readonly RewindMessage[]
  turns: readonly RewindTurn[]
  cwd?: string
  canFork: boolean
  canRestore: boolean
  unavailable?: string
  backgroundTasks: number
}>()
const { t, locale } = useI18n()
const router = useRouter()
const chat = useChatStore()
const sessions = useSessionsStore()
const toast = useToastStore()
const drafts = useComposerDrafts()
const id = useId()
const dialog = ref<HTMLDialogElement>()
const list = ref<HTMLElement>()
/** The message to go back before; none while the operator picks one. */
const target = ref<RewindMessage>()
/** Opened without a message, so Back returns to the list. */
const picking = ref(false)
/** The scope the operator picked; `scope` is it where this message offers it, else the first offered. */
const picked = ref<RewindScope>("both")
/** The changes of the turns since the message, the latest first; none while they load. */
const changes = ref<TurnChanges[]>()
const loading = ref(false)
const busy = ref(false)
const error = ref("")
let request = 0
/** How long a rewind's toast offers Undo. */
const UNDO_MS = 10_000

const STATUS_KEYS = {
  restored: "changes.status.restored",
  changed: "changes.status.changed",
  unrecorded: "changes.status.unrecorded",
} as const satisfies Record<Exclude<FileChange["status"], "restorable">, TranslationKey>

const newestFirst = computed(() => [...props.messages].reverse())
const files = computed(() => rewindFiles(changes.value ?? []))
const commands = computed(() => rewindCommands(changes.value ?? []))
const restorable = computed(() => files.value.filter((file) => file.status === "restorable").length)
/** What this message offers: the code only where a file can be restored, the conversation only where the Session forks. */
const scopes = computed<RewindScope[]>(() => {
  const code = props.canRestore && restorable.value > 0
  return [...(props.canFork && code ? ["both" as const] : []), ...(props.canFork ? ["conversation" as const] : []), ...(code ? ["code" as const] : [])]
})
const scope = computed<RewindScope>({
  get: () => scopes.value.includes(picked.value) ? picked.value : scopes.value[0] ?? "conversation",
  set: (value) => { picked.value = value },
})

function messageOf(cause: unknown): string {
  return cause instanceof Error ? cause.message : String(cause)
}

/** Sentences one after another, each ending in a full stop, as the locale writes them. */
function sentences(parts: readonly string[]): string {
  const zh = locale.value.startsWith("zh")
  return parts.filter((part) => part !== "").map((part) => /[。！？.!?]$/.test(part) ? part : `${part}${zh ? "。" : "."}`).join(zh ? "" : " ")
}

function shown(path: string): string {
  const root = props.cwd?.replace(/[\\/]+$/, "")
  return root !== undefined && root !== "" && (path.startsWith(`${root}/`) || path.startsWith(`${root}\\`)) ? path.slice(root.length + 1) : path
}

/** The message as the list and the quote show it: its words, or that it carried only pictures. */
function words(message: RewindMessage): string {
  return message.text.trim() === "" ? t("message.image") : message.text
}

function changedSince(message: RewindMessage): number {
  return turnsSince(props.turns, message).reduce((sum, turn) => sum + turn.files, 0)
}

function open(message?: RewindMessage): void {
  error.value = ""
  picked.value = "both"
  busy.value = false
  picking.value = message === undefined
  if (message === undefined) {
    ++request
    target.value = undefined
  } else choose(message)
  if (dialog.value?.open !== true) dialog.value?.showModal()
  if (message === undefined) void nextTick(() => list.value?.querySelector<HTMLButtonElement>("button")?.focus())
}

/** Shows what going back before `message` would do: the files changed since, read now. */
function choose(message: RewindMessage): void {
  target.value = message
  error.value = ""
  const turns = props.canRestore ? turnsSince(props.turns, message) : []
  const current = ++request
  if (turns.length === 0) {
    changes.value = []
    loading.value = false
    return
  }
  changes.value = undefined
  loading.value = true
  Promise.all(turns.map((turn) => chat.turnChanges(props.sessionId, MAIN_BRANCH, turn.turnId)))
    .then((found) => { if (current === request) changes.value = found })
    .catch((cause: unknown) => {
      if (current !== request) return
      changes.value = []
      error.value = t("rewind.loadFailed", { message: messageOf(cause) })
    })
    .finally(() => { if (current === request) loading.value = false })
}

function back(): void {
  const left = target.value?.key
  ++request
  target.value = undefined
  error.value = ""
  void nextTick(() => list.value?.querySelector<HTMLButtonElement>(`[data-key="${CSS.escape(left ?? "")}"]`)?.focus())
}

function close(): void {
  ++request
  target.value = undefined
  if (dialog.value?.open === true) dialog.value.close()
}

/** ↑ and ↓ move between the messages of the list, Home and End to its ends. */
function onListKey(event: KeyboardEvent): void {
  const buttons = [...(list.value?.querySelectorAll<HTMLButtonElement>("button") ?? [])]
  const at = buttons.indexOf(document.activeElement as HTMLButtonElement)
  const next = event.key === "ArrowDown" ? at + 1 : event.key === "ArrowUp" ? at - 1 : event.key === "Home" ? 0 : event.key === "End" ? buttons.length - 1 : undefined
  if (next === undefined) return
  event.preventDefault()
  buttons[Math.max(0, Math.min(buttons.length - 1, next))]?.focus()
}

/**
 * Undoes the file changes of `turns`, the latest first, each turn's restorable files as they are
 * when it comes up; stops at the first failure, as `session.files.rewind` stops in place.
 */
async function restore(sessionId: string, turns: readonly RewindTurn[]): Promise<{ restored: number; stopped?: string }> {
  const done = new Set<string>()
  for (const turn of turns) {
    try {
      const found = await chat.turnChanges(sessionId, MAIN_BRANCH, turn.turnId)
      const paths = found.files.filter((file) => file.status === "restorable").map((file) => file.path)
      if (paths.length === 0) continue
      const result = await chat.rewindTurn(sessionId, MAIN_BRANCH, turn.turnId, paths)
      for (const path of [...result.restored, ...result.removed]) done.add(path)
      if (result.failed !== undefined) return { restored: done.size, stopped: t("changes.stopped", { path: shown(result.failed.path), message: result.failed.message }) }
    } catch (cause) {
      return { restored: done.size, stopped: cause instanceof RpcError && cause.appError === "rewind_conflict" ? t("rewind.conflict") : messageOf(cause) }
    }
  }
  return { restored: done.size }
}

async function run(): Promise<void> {
  const message = target.value
  if (message === undefined || busy.value || loading.value || props.unavailable !== undefined || !scopes.value.includes(scope.value)) return
  const sessionId = props.sessionId
  const chosen = scope.value
  busy.value = true
  error.value = ""
  // The conversation first: a fork refused changes nothing, while files restored stay restored.
  let forked: string | undefined
  if (chosen !== "code") {
    try {
      forked = await chat.fork(sessionId, message.cut)
    } catch (cause) {
      busy.value = false
      const refused = forkRefusal(messageOf(cause))
      error.value = refused === undefined ? messageOf(cause) : t(refused)
      return
    }
  }
  const outcome = chosen === "conversation" ? { restored: 0 } : await restore(sessionId, turnsSince(props.turns, message))
  const restored = outcome.restored > 0 ? t("timeline.filesRewound", { count: outcome.restored }, outcome.restored) : ""
  if (forked === undefined) {
    busy.value = false
    if (outcome.stopped === undefined) {
      if (restored !== "") toast.push({ tone: "success", title: restored })
      close()
      return
    }
    // Stopped part way: what is left shows here, read again, for another try.
    choose(message)
    error.value = sentences([restored, outcome.stopped])
    return
  }
  restoreMessages(drafts.get(`session:${forked}:main`), [message])
  close()
  sessions.announce()
  void sessions.refresh()
  await router.push({ name: "chat-session", params: { sessionId: forked } })
  let archived = true
  try {
    await sessions.setArchived(sessionId, true)
  } catch {
    archived = false
  }
  const into = forked
  toast.push({
    tone: outcome.stopped === undefined ? "success" : "danger",
    title: t("rewind.done"),
    description: sentences([restored, outcome.stopped ?? "", t(archived ? "rewind.archived" : "rewind.notArchived")]),
    ...(archived ? { action: { label: t("rewind.undo"), run: () => undo(sessionId, into) } } : {}),
    // Time to look at the new conversation before deciding to take it back; hovering holds it.
    ...(outcome.stopped === undefined ? { durationMs: UNDO_MS } : { sticky: true }),
  })
}

/** Takes a rewind's conversation back, as Claude Code's Undo rewind: the archived one returns and the fork is archived; files stay as they are. */
async function undo(original: string, forked: string): Promise<void> {
  try {
    await sessions.setArchived(original, false)
    await router.push({ name: "chat-session", params: { sessionId: original } })
    await sessions.setArchived(forked, true)
    drafts.discardSession(forked)
  } catch (cause) {
    toast.push({ tone: "danger", title: t("rewind.undoFailed"), description: messageOf(cause) })
  }
}

onBeforeUnmount(close)
defineExpose({ open })
</script>

<template>
  <dialog ref="dialog" class="ui-dialog rewind-dialog" data-size="lg" :aria-labelledby="id" @cancel.prevent="close" @close="close">
    <header class="ui-dialog-header">
      <div>
        <h2 :id="id" class="ui-dialog-title">{{ t(target ? "rewind.title" : "rewind.pickTitle") }}</h2>
        <p v-if="!target" class="ui-dialog-description">{{ t("rewind.pickHint") }}</p>
      </div>
    </header>
    <div class="rewind-body">
      <p v-if="unavailable" class="ui-banner" data-tone="warning" role="status">{{ unavailable }}</p>
      <template v-if="!target">
        <p v-if="!messages.length" class="rewind-empty" role="status">{{ t("rewind.none") }}</p>
        <div v-else ref="list" class="rewind-messages" role="list" @keydown="onListKey">
          <div v-for="message in newestFirst" :key="message.key" role="listitem">
            <button type="button" class="rewind-message" :data-key="message.key" @click="choose(message)">
              <span class="rewind-message-words">{{ words(message) }}</span>
              <span class="rewind-message-meta">
                <span v-if="changedSince(message) > 0">{{ t("rewind.filesSince", { count: changedSince(message) }, changedSince(message)) }}</span>
                <time :datetime="new Date(message.at).toISOString()">{{ formatTimelineTimestamp(new Date(message.at), locale) }}</time>
              </span>
            </button>
          </div>
        </div>
      </template>
      <template v-else>
        <blockquote class="rewind-quote">{{ words(target) }}</blockquote>
        <p v-if="error" class="ui-banner" data-tone="danger" role="alert">{{ error }}</p>
        <p v-if="loading" class="rewind-empty" role="status">{{ t("rewind.loading") }}</p>
        <template v-else>
          <fieldset v-if="scopes.length" class="rewind-scopes" :disabled="busy">
            <legend class="sr-only">{{ t("rewind.scopeLabel") }}</legend>
            <label v-for="option in scopes" :key="option" class="rewind-scope">
              <input v-model="scope" class="ui-radio" type="radio" :name="`${id}-scope`" :value="option">
              <span class="rewind-scope-text">
                <span class="rewind-scope-title">{{ t(`rewind.scope.${option}`) }}</span>
                <span class="rewind-scope-note">{{ t(`rewind.note.${option}`) }}</span>
              </span>
            </label>
          </fieldset>
          <section v-if="canRestore" class="rewind-files" :aria-label="t('rewind.files', { count: files.length })">
            <p class="rewind-files-title">{{ files.length ? t("rewind.files", { count: files.length }) : t("rewind.noFiles") }}</p>
            <ul v-if="files.length" class="rewind-file-list">
              <li v-for="file in files" :key="file.path" class="rewind-file" :data-kept="file.status !== 'restorable' || scope === 'conversation' ? '' : undefined">
                <FilePlus v-if="file.created" aria-hidden="true" />
                <FileText v-else aria-hidden="true" />
                <span class="rewind-path" :title="file.path">{{ shown(file.path) }}</span>
                <span v-if="file.created" class="ui-badge" data-size="sm">{{ t("changes.created") }}</span>
                <span v-if="file.status !== 'restorable'" class="ui-badge" data-size="sm" :data-tone="file.status === 'restored' ? 'success' : 'warning'">{{ t(STATUS_KEYS[file.status]) }}</span>
              </li>
            </ul>
            <div v-if="commands.length" class="rewind-commands">
              <p>{{ t("changes.commands") }}</p>
              <code v-for="command in commands.slice(0, 6)" :key="command">{{ command }}</code>
              <span v-if="commands.length > 6">…</span>
            </div>
          </section>
          <p v-if="scope !== 'code' && canFork" class="rewind-note">{{ t("rewind.conversationNote") }}</p>
          <p v-if="scope !== 'code' && canFork && backgroundTasks > 0" class="rewind-note">{{ t("rewind.tasksNote", { count: backgroundTasks }, backgroundTasks) }}</p>
        </template>
      </template>
    </div>
    <footer class="ui-dialog-footer">
      <button v-if="target && picking" type="button" class="ui-button rewind-back" data-variant="ghost" :disabled="busy" @click="back"><ArrowLeft aria-hidden="true" />{{ t("rewind.back") }}</button>
      <button type="button" class="ui-button" data-variant="secondary" :disabled="busy" @click="close">{{ t("common.cancel") }}</button>
      <button
        v-if="target"
        type="button"
        class="ui-button"
        :data-variant="scope === 'conversation' ? 'primary' : 'danger'"
        :disabled="busy || loading || unavailable !== undefined || !scopes.length"
        @click="run"
      >
        {{ t("rewind.confirm") }}
      </button>
    </footer>
  </dialog>
</template>

<style scoped>
/* The body scrolls, so it reaches out by a step on either side for the list's rows to fill without overflowing it. */
.rewind-body { display: grid; gap: var(--space-3); max-height: 64dvh; overflow: auto; margin: var(--space-3) calc(-1 * var(--space-2)) 0; padding: 0 var(--space-2); }
.rewind-body > p { margin: 0; }
.rewind-empty { color: var(--muted-foreground); }
.rewind-messages { display: grid; gap: 2px; margin: 0 calc(-1 * var(--space-2)); }
.rewind-message {
  display: grid; width: 100%; gap: 2px; padding: var(--space-2); border: 0; border-radius: var(--radius-md);
  background: transparent; color: inherit; font: inherit; text-align: left; cursor: pointer;
}
.rewind-message:hover { background: var(--accent); }
/* Drawn inside the row, which the scrolling body would clip outside it. */
.rewind-message:focus-visible { outline: none; box-shadow: inset 0 0 0 1px var(--primary), inset 0 0 0 3px color-mix(in oklab, var(--primary) 20%, transparent); }
.rewind-message-words { overflow: hidden; font-size: var(--text-md); text-overflow: ellipsis; white-space: nowrap; }
.rewind-message-meta { display: flex; gap: var(--space-2); color: var(--muted-foreground); font-size: var(--text-xs); }
.rewind-quote {
  display: -webkit-box; margin: 0; padding: var(--space-2) var(--space-3); overflow: hidden; border-radius: var(--radius-lg);
  background: var(--muted); color: var(--fg-2); font-size: var(--text-md); white-space: pre-wrap; overflow-wrap: anywhere;
  -webkit-box-orient: vertical; -webkit-line-clamp: 4; line-clamp: 4;
}
.rewind-scopes { display: grid; gap: var(--space-2); margin: 0; padding: 0; border: 0; }
.rewind-scope { display: flex; align-items: flex-start; gap: var(--space-3); cursor: pointer; }
.rewind-scope .ui-radio { flex: none; margin-top: 3px; }
.rewind-scope-text { display: grid; gap: 2px; }
.rewind-scope-title { font-size: var(--text-md); }
.rewind-scope-note { color: var(--muted-foreground); font-size: var(--text-sm); }
.rewind-files { display: grid; gap: var(--space-2); }
.rewind-files-title { margin: 0; color: var(--muted-foreground); font-size: var(--text-sm); }
.rewind-file-list { display: grid; gap: var(--space-1); margin: 0; padding: 0; list-style: none; }
.rewind-file { display: flex; min-width: 0; align-items: center; gap: var(--space-2); }
.rewind-file > svg { flex: none; width: 14px; height: 14px; color: var(--muted-foreground); }
.rewind-file[data-kept] .rewind-path { color: var(--muted-foreground); }
.rewind-path { min-width: 0; flex: 1; overflow: hidden; font-family: var(--font-mono); font-size: var(--text-sm); text-overflow: ellipsis; white-space: nowrap; }
.rewind-file .ui-badge { flex: none; }
.rewind-commands { display: grid; gap: var(--space-1); color: var(--muted-foreground); font-size: var(--text-sm); }
.rewind-commands p { margin: 0; }
.rewind-commands code { overflow: hidden; font-family: var(--font-mono); font-size: var(--text-xs); text-overflow: ellipsis; white-space: nowrap; }
.rewind-note { color: var(--muted-foreground); font-size: var(--text-sm); }
.rewind-back { margin-right: auto; }
</style>
