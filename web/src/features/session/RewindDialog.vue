<script setup lang="ts">
import { computed, defineAsyncComponent, nextTick, onBeforeUnmount, onDeactivated, ref, useId, watch } from "vue"
import { useI18n } from "vue-i18n"
import { ArrowLeft, ChevronRight, Copy, FilePlus, FileText, FolderOpen, Search } from "lucide-vue-next"
import { copyText } from "../../clipboard"
import { useSecretMask } from "../../secret-mask"
import { useDialogImeGuard } from "../../components/dialog-ime"
import { isBackdropClick } from "../../components/dialog-backdrop"
import type { TranslationKey } from "../../i18n"
import { MAIN_BRANCH, type FileChange, type TurnChanges } from "../../rpc/protocol"
import { useChatStore } from "../../stores/chat"
import { useFilesStore } from "../../stores/files"
import { usePanesStore } from "../../stores/panes"
import { useToastStore } from "../../stores/toast"
import type { Pane } from "../../stores/ui"
import { sessionChanges } from "../panes/changes/session-changes"
import { fileLanguage } from "../panes/files/file-language"
import { rewindCommands, rewindFiles, turnsSince, type RewindMessage, type RewindScope, type RewindTurn } from "./rewind"
import { formatTimelineTimestamp } from "./transcript/timeline-time"
import type { DiffLine } from "./transcript/tool-display"
import { useRewind } from "./use-rewind"

const DiffLines = defineAsyncComponent(() => import("../../components/DiffLines.vue"))

/**
 * Rewind, as Claude Code's (file-rewind.md §11): back to before a message of the main line, its
 * conversation, its code or both. Opened on a message, or without one (`/rewind`, Esc Esc) to pick it.
 * `messages` and `turns` are the loaded main line's, oldest first; `unavailable` says why nothing can
 * be rewound now; `backgroundTasks` counts the commands still running, which stay where they are.
 */
const props = defineProps<{
  sessionId: string
  pane?: Pane
  messages: readonly RewindMessage[]
  turns: readonly RewindTurn[]
  cwd?: string
  canFork: boolean
  canRestore: boolean
  unavailable?: string
  backgroundTasks: number
}>()
const { t, locale } = useI18n()
const maskText = useSecretMask()
const ime = useDialogImeGuard()
const chat = useChatStore()
const fileStore = useFilesStore()
const panes = usePanesStore()
const toast = useToastStore()
const rewinding = useRewind({ pane: () => props.pane })
const id = useId()
const dialog = ref<HTMLDialogElement>()
const list = ref<HTMLElement>()
const searchField = ref<HTMLInputElement>()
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
const search = ref("")
const withChangesOnly = ref(false)
const expandedFiles = ref(new Set<string>())
const selectedPaths = ref(new Set<string>())
let request = 0
let activeRun = 0
let unmounted = false

type PreviewDiff = { lines: DiffLine[]; added: number; removed: number }

function normalizePath(path: string): string {
  return shown(path).replace(/\\/g, "/").replace(/^(?:\.\/)+/, "")
}

/** Line-level diffs accumulated after the chosen rewind cut so operators can inspect before reverting. */
const previewDiffs = computed<Map<string, PreviewDiff>>(() => {
  const result = new Map<string, PreviewDiff>()
  const message = target.value
  const view = chat.views[props.sessionId]
  const rows = view?.structuralRows ?? view?.rows
  if (message === undefined || rows === undefined || rows.length === 0) return result
  const sinceRows = rows.filter((row) => row.kind === "tool" && (row.sequence === undefined || row.sequence > message.cut))
  for (const item of sessionChanges(sinceRows, props.cwd)) {
    const lines = item.edits.flatMap((edit) => edit.lines)
    if (lines.length === 0) continue
    result.set(normalizePath(item.path), { lines, added: item.added, removed: item.removed })
  }
  return result
})

function previewFor(path: string): PreviewDiff | undefined {
  return previewDiffs.value.get(normalizePath(path))
}

function togglePreview(path: string): void {
  const next = new Set(expandedFiles.value)
  if (next.has(path)) next.delete(path)
  else next.add(path)
  expandedFiles.value = next
}

const STATUS_KEYS = {
  restored: "changes.status.restored",
  changed: "changes.status.changed",
  unrecorded: "changes.status.unrecorded",
} as const satisfies Record<Exclude<FileChange["status"], "restorable">, TranslationKey>

const newestFirst = computed(() => [...props.messages].reverse())
const messageNumbers = computed(() => new Map(props.messages.map((message, index) => [message.key, index + 1])))
const filteredMessages = computed(() => {
  const terms = search.value.trim().toLocaleLowerCase().split(/\s+/).filter((term) => term !== "")
  return newestFirst.value.filter((message) => {
    if (withChangesOnly.value && changedSince(message) === 0) return false
    if (terms.length === 0) return true
    const haystack = words(message).toLocaleLowerCase()
    return terms.every((term) => haystack.includes(term))
  })
})
const changedMessageCount = computed(() => props.messages.filter((message) => changedSince(message) > 0).length)
const files = computed(() => rewindFiles(changes.value ?? []))
const commands = computed(() => rewindCommands(changes.value ?? []))
const restorableFiles = computed(() => files.value.filter((file) => file.status === "restorable"))
const restorable = computed(() => restorableFiles.value.length)
const selectedRestorableCount = computed(() => restorableFiles.value.filter((file) => selectedPaths.value.has(file.path)).length)
const allRestorableSelected = computed(() => restorable.value > 0 && selectedRestorableCount.value === restorable.value)
const nothingSelectedForCode = computed(() => scope.value === "code" && selectedRestorableCount.value === 0)
function toggleFileSelected(path: string): void {
  const next = new Set(selectedPaths.value)
  if (next.has(path)) next.delete(path)
  else next.add(path)
  selectedPaths.value = next
}
function toggleAllRestorable(): void {
  selectedPaths.value = allRestorableSelected.value
    ? new Set()
    : new Set(restorableFiles.value.map((file) => file.path))
}
watch(restorableFiles, (list) => {
  selectedPaths.value = new Set(list.map((file) => file.path))
})
/** What this message offers: the code only where a file can be restored, the conversation only where the Session forks. */
const scopes = computed<RewindScope[]>(() => {
  const code = props.canRestore && restorable.value > 0
  return [...(props.canFork && code ? ["both" as const] : []), ...(props.canFork ? ["conversation" as const] : []), ...(code ? ["code" as const] : [])]
})
const scope = computed<RewindScope>({
  get: () => scopes.value.includes(picked.value) ? picked.value : scopes.value[0] ?? "conversation",
  set: (value) => { picked.value = value },
})
const impact = computed(() => {
  const message = target.value
  if (message === undefined || loading.value || changes.value === undefined) return undefined
  const restoresCode = scope.value !== "conversation"
  return {
    turns: props.turns.filter((turn) => turn.sequence > message.cut).length,
    files: restoresCode ? selectedRestorableCount.value : 0,
    skipped: restoresCode ? files.value.filter((file) => file.status === "changed").length : 0,
  }
})

function messageOf(cause: unknown): string {
  return cause instanceof Error ? cause.message : String(cause)
}

function shown(path: string): string {
  return rewinding.shown(path, props.cwd)
}

/** The message as the list and the quote show it: its words, or that it carried only pictures. */
function words(message: RewindMessage): string {
  return message.text.trim() === "" ? t("message.image") : maskText.value(message.text)
}

function changedSince(message: RewindMessage): number {
  return turnsSince(props.turns, message).reduce((sum, turn) => sum + turn.files, 0)
}

function turnNumber(message: RewindMessage): number {
  return messageNumbers.value.get(message.key) ?? 0
}

async function openFile(path: string): Promise<void> {
  const sessionId = props.sessionId
  const req = request
  try {
    if (await fileStore.open(sessionId, path)) {
      if (unmounted || req !== request || props.sessionId !== sessionId) return
      panes.open(sessionId, "files")
      close()
    } else if (!unmounted && req === request && props.sessionId === sessionId) {
      toast.push({ tone: "danger", title: t("terminal.fileNotInWorkspace"), description: path })
    }
  } catch (cause) {
    if (!unmounted && req === request && props.sessionId === sessionId) {
      toast.push({ tone: "danger", title: t("chat.openFailed"), description: messageOf(cause) })
    }
  }
}

async function copyPath(path: string): Promise<void> {
  const relative = shown(path)
  try {
    await copyText(relative)
    toast.push({ tone: "success", title: t("chat.pathCopied"), description: relative })
  } catch {
    toast.push({ tone: "danger", title: t("chat.copyFailed") })
  }
}

function open(message?: RewindMessage): void {
  ime.composing.value = false
  error.value = ""
  search.value = ""
  withChangesOnly.value = false
  picked.value = "both"
  ++activeRun
  busy.value = false
  loading.value = false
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
  expandedFiles.value = new Set()
  selectedPaths.value = new Set()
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
    .then((found) => { if (!unmounted && current === request) changes.value = found })
    .catch((cause: unknown) => {
      if (unmounted || current !== request) return
      changes.value = []
      error.value = t("rewind.loadFailed", { message: messageOf(cause) })
    })
    .finally(() => { if (!unmounted && current === request) loading.value = false })
}

function back(): void {
  const left = target.value?.key
  ++request
  loading.value = false
  target.value = undefined
  error.value = ""
  void nextTick(() => list.value?.querySelector<HTMLButtonElement>(`[data-key="${CSS.escape(left ?? "")}"]`)?.focus())
}

function close(): void {
  ++request
  ++activeRun
  busy.value = false
  loading.value = false
  ime.composing.value = false
  target.value = undefined
  expandedFiles.value = new Set()
  selectedPaths.value = new Set()
  search.value = ""
  withChangesOnly.value = false
  if (dialog.value?.open === true) dialog.value.close()
}

function cancel(): void {
  if (!busy.value) close()
}

/** ↑ and ↓ move between the messages of the list, Home and End to its ends. */
function onListKey(event: KeyboardEvent): void {
  const buttons = [...(list.value?.querySelectorAll<HTMLButtonElement>("button") ?? [])]
  const at = buttons.indexOf(document.activeElement as HTMLButtonElement)
  if (event.key === "ArrowUp" && at === 0) {
    event.preventDefault()
    searchField.value?.focus()
    return
  }
  const next = event.key === "ArrowDown" ? at + 1 : event.key === "ArrowUp" ? at - 1 : event.key === "Home" ? 0 : event.key === "End" ? buttons.length - 1 : undefined
  if (next === undefined) return
  event.preventDefault()
  buttons[Math.max(0, Math.min(buttons.length - 1, next))]?.focus()
}

function onSearchKey(event: KeyboardEvent): void {
  if (ime.active(event)) {
    if (event.key === "Enter" || event.key === "Escape") {
      event.preventDefault()
      event.stopPropagation()
    }
    return
  }
  if (event.key === "Escape" && search.value !== "") {
    event.preventDefault()
    event.stopPropagation()
    search.value = ""
    return
  }
  if (event.key === "ArrowDown") {
    const first = list.value?.querySelector<HTMLButtonElement>("button")
    if (first !== undefined && first !== null) {
      event.preventDefault()
      first.focus()
    }
    return
  }
  if (event.key === "Enter" && !event.shiftKey && !event.metaKey && !event.ctrlKey && !event.altKey) {
    const first = filteredMessages.value[0]
    if (first !== undefined) {
      event.preventDefault()
      choose(first)
    }
  }
}

function focusSelectedScope(): void {
  void nextTick(() => {
    const scopeBtn = dialog.value?.querySelector<HTMLButtonElement>('.rewind-scope[aria-checked="true"]')
    if (scopeBtn !== null && scopeBtn !== undefined) scopeBtn.focus({ preventScroll: true })
    else dialog.value?.focus({ preventScroll: true })
  })
}

watch(() => [target.value?.key, loading.value] as const, ([key, isLoading]) => {
  if (key !== undefined && !isLoading) focusSelectedScope()
})

function onConfirmKey(event: KeyboardEvent): void {
  if (target.value === undefined || busy.value || loading.value) return
  if (ime.active(event)) return
  if (event.metaKey || event.ctrlKey || event.altKey) return
  const active = event.target as HTMLElement | null
  if (active?.matches("input, textarea, select")) return
  const options = scopes.value
  if (event.key === "Backspace" && picking.value) {
    event.preventDefault()
    back()
    return
  }
  if ((event.key === "ArrowDown" || event.key === "ArrowUp") && options.length > 1) {
    event.preventDefault()
    const idx = Math.max(0, options.indexOf(scope.value))
    const delta = event.key === "ArrowDown" ? 1 : -1
    scope.value = options[(idx + delta + options.length) % options.length]!
    focusSelectedScope()
    return
  }
  if (/^[1-3]$/.test(event.key) && !event.repeat) {
    const chosen = options[Number(event.key) - 1]
    if (chosen !== undefined) {
      event.preventDefault()
      scope.value = chosen
      focusSelectedScope()
    }
    return
  }
  if (event.key === "Enter" && !event.shiftKey && !event.repeat && active?.closest("button:not(.rewind-scope), input") === null) {
    event.preventDefault()
    void run()
  }
}

async function run(): Promise<void> {
  const message = target.value
  if (message === undefined || busy.value || loading.value || props.unavailable !== undefined || !scopes.value.includes(scope.value) || nothingSelectedForCode.value) return
  const req = request
  const runId = ++activeRun
  const sessionId = props.sessionId
  const chosen = scope.value
  const restoreTurns = turnsSince(props.turns, message)
  const restoreCwd = props.cwd
  const chosenPaths = new Set(selectedPaths.value)
  busy.value = true
  error.value = ""
  try {
    // The conversation first: a fork refused changes nothing, while files restored stay restored.
    let forked: string | undefined
    if (chosen !== "code") {
      try {
        forked = await rewinding.forkBefore(sessionId, message.cut)
      } catch (cause) {
        if (!unmounted && req === request) error.value = messageOf(cause)
        return
      }
      if (unmounted || req !== request) return
    }
    const outcome = chosen === "conversation" || chosenPaths.size === 0
      ? { restored: 0 }
      : await rewinding.restore(sessionId, restoreTurns, restoreCwd, chosenPaths)
    if (unmounted || req !== request) return
    if (forked !== undefined) {
      close()
      await rewinding.leave(sessionId, forked, message, outcome)
      return
    }
    const restored = rewinding.restoredWords(outcome)
    if (outcome.stopped === undefined) {
      if (restored !== "") toast.push({ tone: "success", title: restored })
      close()
      return
    }
    // Stopped part way: what is left shows here, read again, for another try.
    choose(message)
    error.value = rewinding.sentences([restored, outcome.stopped])
  } catch (cause) {
    if (!unmounted && req === request) error.value = messageOf(cause)
  } finally {
    if (!unmounted && runId === activeRun) busy.value = false
  }
}

watch(() => props.sessionId, close)
onDeactivated(close)
onBeforeUnmount(() => {
  unmounted = true
  close()
})
defineExpose({ open })
</script>

<template>
  <dialog ref="dialog" class="ui-dialog rewind-dialog" data-size="lg" :aria-labelledby="id" @keydown="onConfirmKey" @cancel="ime.cancel($event, cancel)" @compositionstart="ime.onCompositionStart" @compositionend="ime.onCompositionEnd" @close="close" @click="(event) => { if (!busy && isBackdropClick(dialog, event)) close() }">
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
        <template v-else>
          <div class="rewind-list-tools">
            <div class="ui-field-wrap rewind-search">
              <Search aria-hidden="true" />
              <input ref="searchField" v-model="search" class="ui-field" data-size="sm" type="search" spellcheck="false" :placeholder="t('rewind.searchPlaceholder')" :aria-label="t('rewind.searchPlaceholder')" @keydown="onSearchKey" @compositionstart="ime.onCompositionStart" @compositionend="ime.onCompositionEnd" @blur="ime.composing.value = false">
            </div>
            <button type="button" class="ui-chip" :aria-pressed="withChangesOnly" @click="withChangesOnly = !withChangesOnly">{{ t("rewind.withChanges") }}<span v-if="changedMessageCount > 0" class="ui-badge" data-size="sm" data-mono>{{ changedMessageCount }}</span></button>
          </div>
          <p v-if="filteredMessages.length === 0" class="rewind-empty" role="status">{{ t("rewind.noMatches") }}</p>
          <div v-else ref="list" class="rewind-messages" role="list" @keydown="onListKey">
            <div v-for="message in filteredMessages" :key="message.key" role="listitem">
              <button type="button" class="rewind-message" :data-key="message.key" @click="choose(message)">
                <span class="rewind-message-words">{{ words(message) }}</span>
                <span class="rewind-message-meta">
                  <span class="ui-badge rewind-turn-number" data-size="sm" data-mono>#{{ turnNumber(message) }}</span>
                  <span v-if="changedSince(message) > 0" class="ui-badge" data-tone="primary" data-size="sm" data-mono :title="t('rewind.filesSince', { count: changedSince(message) }, changedSince(message))" :aria-label="t('rewind.filesSince', { count: changedSince(message) }, changedSince(message))">{{ t("rewind.filesBadge", { count: changedSince(message) }, changedSince(message)) }}</span>
                  <time :datetime="new Date(message.at).toISOString()">{{ formatTimelineTimestamp(new Date(message.at), locale) }}</time>
                </span>
              </button>
            </div>
          </div>
        </template>
      </template>
      <template v-else>
        <blockquote class="rewind-quote">{{ words(target) }}</blockquote>
        <p v-if="error" class="ui-banner" data-tone="danger" role="alert">{{ error }}</p>
        <p v-if="loading" class="rewind-empty" role="status">{{ t("rewind.loading") }}</p>
        <template v-else>
          <p v-if="impact" class="rewind-impact" role="status">{{ t("rewind.impact", impact) }}</p>
          <div v-if="scopes.length" class="rewind-scopes" role="radiogroup" :aria-label="t('rewind.scopeLabel')">
            <button v-for="(option, index) in scopes" :key="option" type="button" role="radio" class="rewind-scope" :class="{ 'is-selected': scope === option }" :aria-checked="scope === option" :aria-keyshortcuts="String(index + 1)" :disabled="busy" @click="scope = option">
              <span class="cc-choice-num rewind-scope-num" aria-hidden="true">{{ index + 1 }}</span>
              <span class="rewind-scope-text">
                <span class="rewind-scope-title">{{ t(`rewind.scope.${option}`) }}</span>
                <span class="rewind-scope-note">{{ t(`rewind.note.${option}`) }}</span>
              </span>
            </button>
          </div>
          <section v-if="canRestore" class="rewind-files" :aria-label="t('rewind.files', { count: files.length })">
            <div class="rewind-files-header">
              <p class="rewind-files-title">{{ files.length ? t("rewind.files", { count: files.length }) : t("rewind.noFiles") }}</p>
              <div v-if="scope !== 'conversation' && restorable > 1" class="rewind-files-select">
                <span class="rewind-files-count">{{ t("rewind.selectedCount", { selected: selectedRestorableCount, total: restorable }) }}</span>
                <button type="button" class="ui-button" data-variant="ghost" data-size="xs" :disabled="busy" @click="toggleAllRestorable">
                  {{ t(allRestorableSelected ? "rewind.deselectAll" : "rewind.selectAll") }}
                </button>
              </div>
            </div>
            <ul v-if="files.length" class="rewind-file-list">
              <li v-for="file in files" :key="file.path" class="rewind-file-entry" :data-kept="file.status !== 'restorable' || scope === 'conversation' || !selectedPaths.has(file.path) ? '' : undefined">
                <div class="rewind-file">
                  <input
                    v-if="scope !== 'conversation' && file.status === 'restorable'"
                    type="checkbox"
                    class="rewind-file-check"
                    :checked="selectedPaths.has(file.path)"
                    :disabled="busy"
                    :aria-label="shown(file.path)"
                    @change="toggleFileSelected(file.path)"
                  >
                  <button
                    v-if="previewFor(file.path)"
                    type="button"
                    class="ui-icon-button rewind-preview-toggle"
                    data-variant="ghost"
                    data-size="xs"
                    :aria-expanded="expandedFiles.has(file.path)"
                    :aria-label="t('changes.previewDiff')"
                    v-tooltip="t('changes.previewDiff')"
                    @click="togglePreview(file.path)"
                  >
                    <ChevronRight :class="{ 'is-open': expandedFiles.has(file.path) }" aria-hidden="true" />
                  </button>
                  <FilePlus v-if="file.created" aria-hidden="true" />
                  <FileText v-else aria-hidden="true" />
                  <span class="rewind-path" :title="shown(file.path)">{{ shown(file.path) }}</span>
                  <span v-if="previewFor(file.path)" class="rewind-diff-counts" aria-hidden="true">
                    <span v-if="previewFor(file.path)!.added > 0" class="is-added">+{{ previewFor(file.path)!.added }}</span>
                    <span v-if="previewFor(file.path)!.removed > 0" class="is-removed">−{{ previewFor(file.path)!.removed }}</span>
                  </span>
                  <span v-if="file.created" class="ui-badge" data-size="sm">{{ t("changes.created") }}</span>
                  <span v-if="file.status !== 'restorable'" class="ui-badge" data-size="sm" :data-tone="file.status === 'restored' ? 'success' : 'warning'">{{ t(STATUS_KEYS[file.status]) }}</span>
                  <span class="rewind-file-actions">
                    <button type="button" class="ui-icon-button" data-variant="ghost" data-size="xs" :aria-label="t('files.open')" v-tooltip="t('files.open')" @click="openFile(file.path)"><FolderOpen aria-hidden="true" /></button>
                    <button type="button" class="ui-icon-button" data-variant="ghost" data-size="xs" :aria-label="t('files.copyRelativePath')" v-tooltip="t('files.copyRelativePath')" @click="copyPath(file.path)"><Copy aria-hidden="true" /></button>
                  </span>
                </div>
                <div v-if="expandedFiles.has(file.path) && previewFor(file.path)" class="rewind-file-diff">
                  <DiffLines :lines="previewFor(file.path)!.lines" :lang="fileLanguage(file.path)" numbered view-switch />
                </div>
              </li>
            </ul>
            <div v-if="commands.length" class="rewind-commands">
              <p>{{ t("changes.commands") }}</p>
              <code v-for="(command, index) in commands.slice(0, 6)" :key="`${index}:${command}`">{{ shown(command) }}</code>
              <span v-if="commands.length > 6">…</span>
            </div>
          </section>
          <p v-if="scope !== 'code' && canFork" class="rewind-note">{{ t("rewind.conversationNote") }}</p>
          <p v-if="scope !== 'code' && canFork && backgroundTasks > 0" class="rewind-note">{{ t("rewind.tasksNote", { count: backgroundTasks }, backgroundTasks) }}</p>
        </template>
      </template>
    </div>
    <div v-if="!target && messages.length > 0" class="cc-choice-footer rewind-key-footer" aria-hidden="true">
      <span class="cc-choice-hint"><kbd class="ui-kbd">↑</kbd><kbd class="ui-kbd">↓</kbd>{{ t("quickReply.keys.navigate") }}</span>
      <span class="cc-choice-hint"><kbd class="ui-kbd">↵</kbd>{{ t("rewind.keys.pick") }}</span>
      <span class="cc-choice-hint"><kbd class="ui-kbd">Esc</kbd>{{ t("composer.keyClose") }}</span>
    </div>
    <div v-else-if="target && !loading && scopes.length > 0" class="cc-choice-footer rewind-key-footer" aria-hidden="true">
      <span v-if="scopes.length > 1" class="cc-choice-hint"><kbd class="ui-kbd">1–{{ scopes.length }}</kbd>{{ t("rewind.keys.scope") }}</span>
      <span v-if="picking" class="cc-choice-hint"><kbd class="ui-kbd">⌫</kbd>{{ t("rewind.keys.back") }}</span>
      <span class="cc-choice-hint"><kbd class="ui-kbd">↵</kbd>{{ t("rewind.keys.confirm") }}</span>
      <span class="cc-choice-hint"><kbd class="ui-kbd">Esc</kbd>{{ t("composer.keyClose") }}</span>
    </div>
    <footer class="ui-dialog-footer">
      <button v-if="target && picking" type="button" class="ui-button rewind-back" data-variant="ghost" :disabled="busy" @click="back"><ArrowLeft aria-hidden="true" />{{ t("rewind.back") }}</button>
      <button type="button" class="ui-button" data-variant="secondary" :disabled="busy" @click="close">{{ t("common.cancel") }}</button>
      <button
        v-if="target"
        type="button"
        class="ui-button"
        :data-variant="scope === 'conversation' ? 'primary' : 'danger'"
        :disabled="busy || loading || unavailable !== undefined || !scopes.length || nothingSelectedForCode"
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
.rewind-list-tools { display: flex; flex-wrap: wrap; align-items: center; gap: var(--space-2); }
.rewind-search { min-width: 160px; flex: 1 1 200px; }
.rewind-search .ui-field { padding-left: 30px; font-size: var(--text-sm); }
.rewind-search > svg { width: 14px; height: 14px; left: 9px; }
.rewind-list-tools .ui-chip { gap: 5px; }
.rewind-list-tools .ui-chip:has(> .ui-badge) { padding-right: 4px; }
.rewind-list-tools .ui-badge { min-width: 18px; height: 18px; padding: 0 5px; font-size: var(--text-2xs); }
.rewind-messages { display: grid; gap: 2px; margin: 0 calc(-1 * var(--space-2)); }
.rewind-message {
  display: grid; width: 100%; gap: 2px; padding: var(--space-2); border: 0; border-radius: var(--control-md-radius);
  background: transparent; color: inherit; font: inherit; text-align: left; cursor: pointer;
  transition: background-color var(--duration-hover) ease;
}
.rewind-message:hover { background: var(--accent); }
/* Drawn inside the row, which the scrolling body would clip outside it. */
.rewind-message:focus-visible { outline: none; box-shadow: inset 0 0 0 1px var(--primary), inset 0 0 0 3px color-mix(in oklab, var(--primary) 20%, transparent); }
.rewind-message-words { overflow: hidden; font-size: var(--text-md); text-overflow: ellipsis; white-space: nowrap; }
.rewind-message-meta { display: flex; flex-wrap: wrap; align-items: center; gap: var(--space-2); color: var(--muted-foreground); font-size: var(--text-xs); font-variant-numeric: tabular-nums; }
.rewind-turn-number { min-width: 26px; }
.rewind-quote {
  display: -webkit-box; margin: 0; padding: var(--space-2) var(--space-3); overflow: hidden; border-radius: var(--radius-lg);
  background: var(--muted); color: var(--fg-2); font-size: var(--text-md); white-space: pre-wrap; overflow-wrap: anywhere;
  -webkit-box-orient: vertical; -webkit-line-clamp: 4; line-clamp: 4;
}
.rewind-impact { padding: var(--space-2) var(--space-3); border-radius: var(--radius-lg); background: var(--primary-soft); color: var(--primary-ink); font-size: var(--text-sm); line-height: var(--leading-normal); }
.rewind-scopes { display: grid; gap: var(--space-2); }
.rewind-scope {
  display: flex; align-items: flex-start; gap: var(--space-3); padding: var(--space-3);
  border: 1px solid var(--border); border-radius: var(--radius-lg); background: var(--control-bg); color: var(--foreground);
  font: inherit; text-align: left; cursor: pointer; outline: none;
  transition: border-color var(--duration-hover) ease, background-color var(--duration-hover) ease;
}
.rewind-scope:hover:not(:disabled) { border-color: var(--border-strong); }
.rewind-scope.is-selected { border-color: var(--primary); background: var(--primary-soft); }
.rewind-scope.is-selected .rewind-scope-title { color: var(--primary-ink); }
.rewind-scope-num { margin-top: 2px; }
.rewind-scope.is-selected .rewind-scope-num { border-color: color-mix(in oklab, var(--primary) 42%, var(--border)); background: var(--card); color: var(--primary-ink); }
.rewind-key-footer { margin: var(--space-2) calc(-1 * var(--space-2)) 0; border-radius: var(--radius-md); }
.rewind-scope:focus-visible { box-shadow: var(--focus-ring); }
.rewind-scope:disabled { opacity: .5; cursor: not-allowed; }
.rewind-scope-text { display: grid; gap: 2px; }
.rewind-scope-title { font-size: var(--text-md); }
.rewind-scope-note { color: var(--muted-foreground); font-size: var(--text-sm); }
.rewind-files { display: grid; gap: var(--space-2); }
.rewind-files-header { display: flex; flex-wrap: wrap; align-items: center; justify-content: space-between; gap: var(--space-2); }
.rewind-files-select { display: inline-flex; align-items: center; gap: var(--space-2); }
.rewind-files-count { color: var(--muted-foreground); font-family: var(--font-mono); font-size: var(--text-xs); font-variant-numeric: tabular-nums; }
.rewind-files-title { margin: 0; color: var(--muted-foreground); font-size: var(--text-sm); }
.rewind-file-check { flex: none; width: 14px; height: 14px; margin: 0; cursor: pointer; accent-color: var(--primary); }
.rewind-file-list { display: grid; gap: var(--space-1); margin: 0; padding: 0; list-style: none; }
.rewind-file-entry { display: grid; gap: var(--space-1); }
.rewind-file { display: flex; min-width: 0; align-items: center; gap: var(--space-2); }
.rewind-file > svg { flex: none; width: 14px; height: 14px; color: var(--muted-foreground); }
.rewind-file-entry[data-kept] .rewind-path { color: var(--muted-foreground); }
.rewind-preview-toggle { flex: none; margin-left: -4px; }
.rewind-preview-toggle > svg { transition: transform var(--duration-hover) ease; }
.rewind-preview-toggle > svg.is-open { transform: rotate(90deg); }
.rewind-path { min-width: 0; flex: 1; overflow: hidden; font-family: var(--font-mono); font-size: var(--text-sm); text-overflow: ellipsis; white-space: nowrap; }
.rewind-diff-counts { display: inline-flex; flex: none; align-items: center; gap: 4px; font-family: var(--font-mono); font-size: var(--text-2xs); font-variant-numeric: tabular-nums; }
.rewind-diff-counts > .is-added { color: var(--success); }
.rewind-diff-counts > .is-removed { color: var(--danger); }
.rewind-file .ui-badge { flex: none; }
.rewind-file-actions { display: inline-flex; flex: none; align-items: center; gap: 1px; opacity: 0; transition: opacity var(--duration-hover) ease; }
.rewind-file:is(:hover, :focus-within) .rewind-file-actions { opacity: 1; }
@media (hover: none) { .rewind-file-actions { opacity: 1; } }
.rewind-file-diff { max-height: 240px; overflow: auto; border: 1px solid var(--border); border-radius: var(--radius-lg); background: var(--card); animation: ui-reveal-in var(--duration-hover) var(--ease-out) both; }
.rewind-commands { display: grid; gap: var(--space-1); color: var(--muted-foreground); font-size: var(--text-sm); }
.rewind-commands p { margin: 0; }
.rewind-commands code { overflow: hidden; font-family: var(--font-mono); font-size: var(--text-xs); text-overflow: ellipsis; white-space: nowrap; }
.rewind-note { color: var(--muted-foreground); font-size: var(--text-sm); }
.rewind-back { margin-right: auto; }
@media (prefers-reduced-motion: reduce) {
  .rewind-message, .rewind-scope, .rewind-preview-toggle > svg, .rewind-file-actions { transition: none; }
  .rewind-file-diff { animation: none; }
}
</style>
