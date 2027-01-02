<script setup lang="ts">
import { computed, onBeforeUnmount, onDeactivated, ref, useId, watch } from "vue"
import { useI18n } from "vue-i18n"
import { ChevronRight, Copy, FilePlus, FileText, FolderOpen } from "lucide-vue-next"
import { copyText } from "../../../clipboard"
import DiffLines from "../../../components/DiffLines.vue"
import type { TranslationKey } from "../../../i18n"
import { RpcError } from "../../../rpc/client"
import { MAIN_BRANCH } from "../../../rpc/protocol"
import type { FileChange, RewindResult, TurnChanges } from "../../../rpc/protocol"
import { useSecretMask } from "../../../secret-mask"
import { useChatStore } from "../../../stores/chat"
import { useFilesStore } from "../../../stores/files"
import { usePanesStore } from "../../../stores/panes"
import { useToastStore } from "../../../stores/toast"
import { sessionChanges } from "../../panes/changes/session-changes"
import { fileLanguage } from "../../panes/files/file-language"
import type { DiffLine } from "./tool-display"

/**
 * A turn's `write` and `edit` changes and their undo (docs/design/file-rewind.md):
 * the server decides each file's status; undo sends the files it shows as restorable.
 */
const props = defineProps<{
  sessionId: string
  branchId?: string
  load: (turnId: string) => Promise<TurnChanges>
  rewind: (turnId: string, paths: string[]) => Promise<RewindResult>
  /** The Session's workspace, so paths under it show relative. */
  cwd?: string
}>()
const { t } = useI18n()
const maskText = useSecretMask()
const chat = useChatStore()
const files = useFilesStore()
const panes = usePanesStore()
const toast = useToastStore()
const id = useId()
const dialog = ref<HTMLDialogElement>()
const turnId = ref<string>()
const changes = ref<TurnChanges>()
const loading = ref(false)
const busy = ref(false)
const error = ref("")
const notice = ref("")
const selected = ref(new Set<string>())
const expanded = ref(new Set<string>())
let sequence = 0
let activeUndo = 0

type PreviewDiff = { lines: DiffLine[]; added: number; removed: number }

function normalizePath(path: string): string {
  return shown(path).replace(/\\/g, "/").replace(/^(?:\.\/)+/, "")
}

/** Extracts line-level diffs from the turn's recorded edit/write tool rows so operators can review before undoing. */
const previewDiffs = computed<Map<string, PreviewDiff>>(() => {
  const result = new Map<string, PreviewDiff>()
  const view = chat.views[props.sessionId]
  const branchId = props.branchId ?? MAIN_BRANCH
  const rows = branchId === MAIN_BRANCH ? view?.rows : view?.branches[branchId]?.rows
  const targetTurn = turnId.value
  if (rows === undefined || rows.length === 0 || targetTurn === undefined) return result
  const endIndex = rows.findIndex((row) => row.kind === "turn-summary" && row.turnId === targetTurn)
  if (endIndex < 0) return result
  let startIndex = 0
  for (let index = endIndex - 1; index >= 0; index--) {
    if (rows[index]!.kind === "turn-summary") {
      startIndex = index + 1
      break
    }
  }
  const slice = rows.slice(startIndex, endIndex)
  const list = sessionChanges(slice, props.cwd)
  for (const item of list) {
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
  const next = new Set(expanded.value)
  if (next.has(path)) next.delete(path)
  else next.add(path)
  expanded.value = next
}

const STATUS_KEYS = {
  restored: "changes.status.restored",
  changed: "changes.status.changed",
  unrecorded: "changes.status.unrecorded",
} as const satisfies Record<Exclude<FileChange["status"], "restorable">, TranslationKey>

const restorable = computed(() => changes.value?.files.filter((file) => file.status === "restorable") ?? [])
const selectedRestorable = computed(() => restorable.value.filter((file) => selected.value.has(file.path)))
const allSelected = computed(() => restorable.value.length > 0 && selectedRestorable.value.length === restorable.value.length)

function shown(path: string): string {
  const root = props.cwd?.replace(/[\\/]+$/, "")
  return root !== undefined && root !== "" && (path.startsWith(`${root}/`) || path.startsWith(`${root}\\`)) ? path.slice(root.length + 1) : path
}

let unmounted = false

async function openFile(path: string): Promise<void> {
  const request = sequence
  const sessionId = props.sessionId
  try {
    const opened = await files.open(sessionId, path)
    if (unmounted || request !== sequence || props.sessionId !== sessionId) return
    if (!opened) {
      toast.push({ tone: "danger", title: t("terminal.fileNotInWorkspace"), description: shown(path) })
      return
    }
    panes.open(sessionId, "files")
    close()
  } catch (cause) {
    if (unmounted || request !== sequence || props.sessionId !== sessionId) return
    toast.push({ tone: "danger", title: t("chat.openFailed"), description: cause instanceof Error ? cause.message : String(cause) })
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

async function reload(): Promise<void> {
  const turn = turnId.value
  if (turn === undefined) return
  const request = ++sequence
  loading.value = true
  try {
    const found = await props.load(turn)
    if (!unmounted && request === sequence) {
      changes.value = found
      error.value = ""
      selected.value = new Set(found.files.filter((file) => file.status === "restorable").map((file) => file.path))
    }
  } catch (cause) {
    if (!unmounted && request === sequence) error.value = cause instanceof Error ? cause.message : String(cause)
  } finally {
    if (!unmounted && request === sequence) loading.value = false
  }
}

function open(turn: string): void {
  turnId.value = turn
  changes.value = undefined
  expanded.value = new Set()
  error.value = ""
  notice.value = ""
  loading.value = true
  if (dialog.value && !dialog.value.open) dialog.value.showModal()
  void reload()
}

function close(): void {
  ++sequence
  ++activeUndo
  busy.value = false
  loading.value = false
  turnId.value = undefined
  dialog.value?.close()
}

function cancel(): void {
  if (!busy.value) close()
}

function togglePath(path: string): void {
  const next = new Set(selected.value)
  if (next.has(path)) next.delete(path)
  else next.add(path)
  selected.value = next
}

function toggleAll(): void {
  selected.value = allSelected.value ? new Set() : new Set(restorable.value.map((file) => file.path))
}

async function undo(): Promise<void> {
  if (busy.value) return
  const turn = turnId.value
  const paths = selectedRestorable.value.map((file) => file.path)
  if (turn === undefined || paths.length === 0) return
  const req = sequence
  const runId = ++activeUndo
  busy.value = true
  notice.value = ""
  try {
    try {
      const result = await props.rewind(turn, paths)
      if (unmounted || req !== sequence) return
      const count = result.restored.length + result.removed.length
      if (count > 0) toast.push({ tone: "success", title: t("timeline.filesRewound", { count }, count) })
      if (result.failed !== undefined) notice.value = t("changes.stopped", { path: shown(result.failed.path), message: result.failed.message })
      else if (count > 0 && !result.recorded) notice.value = t("changes.notRecorded")
      if (notice.value === "") { close(); return }
    } catch (cause) {
      if (unmounted || req !== sequence) return
      notice.value = cause instanceof RpcError && cause.appError === "rewind_conflict" ? t("changes.conflict") : cause instanceof Error ? cause.message : String(cause)
    }
    if (unmounted || req !== sequence) return
    // Stay busy through the reload so the stale list cannot be undone again.
    await reload()
  } finally {
    if (!unmounted && runId === activeUndo) busy.value = false
  }
}

function onDialogClick(event: MouseEvent): void {
  const element = dialog.value
  if (!element || event.target !== element || busy.value) return
  const box = element.getBoundingClientRect()
  if (event.clientX < box.left || event.clientX > box.right || event.clientY < box.top || event.clientY > box.bottom) cancel()
}

watch(() => [props.sessionId, props.branchId], close)
onBeforeUnmount(() => {
  unmounted = true
  close()
})
onDeactivated(close)
defineExpose({ open })
</script>

<template>
  <dialog ref="dialog" class="ui-dialog changes-dialog" data-size="lg" :aria-labelledby="id" @cancel.prevent="cancel" @close="close" @click="onDialogClick">
    <header class="ui-dialog-header"><h2 :id="id" class="ui-dialog-title">{{ t("changes.title") }}</h2></header>
    <div class="changes-body">
      <p v-if="loading" role="status">{{ t("common.loading") }}</p>
      <p v-else-if="error" class="ui-banner" data-tone="danger" role="alert">{{ error }}</p>
      <template v-else-if="changes">
        <p v-if="notice" class="ui-banner" data-tone="warning" role="alert">{{ notice }}</p>
        <p v-if="!changes.files.length" role="status">{{ t("changes.empty") }}</p>
        <label v-if="restorable.length > 1" class="ui-choice changes-select-all">
          <input class="ui-check" type="checkbox" :checked="allSelected" :indeterminate="selectedRestorable.length > 0 && !allSelected" :disabled="busy || changes?.ended !== true" @change="toggleAll">
          <span>{{ t("changes.selectAllRestorable", { selected: selectedRestorable.length, total: restorable.length }) }}</span>
        </label>
        <ul v-if="changes.files.length" class="changes-files">
          <li v-for="file in changes.files" :key="file.path" class="changes-file-entry">
            <div class="changes-file">
              <input v-if="file.status === 'restorable'" class="ui-check changes-file-check" type="checkbox" :checked="selected.has(file.path)" :disabled="busy || changes?.ended !== true" :aria-label="t('changes.selectFile', { path: shown(file.path) })" @change="togglePath(file.path)">
              <button
                v-if="previewFor(file.path)"
                type="button"
                class="ui-icon-button changes-preview-toggle"
                data-variant="ghost"
                data-size="xs"
                :aria-expanded="expanded.has(file.path)"
                :aria-label="t('changes.previewDiff')"
                v-tooltip="t('changes.previewDiff')"
                @click="togglePreview(file.path)"
              >
                <ChevronRight class="changes-preview-chevron" :class="{ 'is-open': expanded.has(file.path) }" aria-hidden="true" />
              </button>
              <FilePlus v-if="file.change === 'created'" aria-hidden="true" />
              <FileText v-else aria-hidden="true" />
              <span class="changes-path" :title="maskText(file.path)">{{ maskText(shown(file.path)) }}</span>
              <span v-if="previewFor(file.path)" class="changes-diff-counts" aria-hidden="true">
                <span class="is-added">+{{ previewFor(file.path)!.added }}</span>
                <span class="is-removed">−{{ previewFor(file.path)!.removed }}</span>
              </span>
              <span v-if="file.change === 'created'" class="ui-badge" data-size="sm">{{ t("changes.created") }}</span>
              <span v-if="file.status !== 'restorable'" class="ui-badge" data-size="sm" :data-tone="file.status === 'restored' ? 'success' : 'warning'">{{ t(STATUS_KEYS[file.status]) }}</span>
              <span class="changes-file-actions">
                <button type="button" class="ui-icon-button" data-variant="ghost" data-size="xs" :aria-label="t('files.open')" v-tooltip="t('files.open')" @click="openFile(file.path)"><FolderOpen aria-hidden="true" /></button>
                <button type="button" class="ui-icon-button" data-variant="ghost" data-size="xs" :aria-label="t('files.copyRelativePath')" v-tooltip="t('files.copyRelativePath')" @click="copyPath(file.path)"><Copy aria-hidden="true" /></button>
              </span>
            </div>
            <div v-if="expanded.has(file.path) && previewFor(file.path)" class="changes-preview-diff">
              <DiffLines :lines="previewFor(file.path)!.lines" numbered :lang="fileLanguage(file.path)" />
            </div>
          </li>
        </ul>
        <div v-if="changes.commands.length" class="changes-commands">
          <p>{{ t("changes.commands") }}</p>
          <code v-for="(command, index) in changes.commands" :key="index" :title="maskText(command.command)">{{ maskText(command.command) }}</code>
        </div>
        <p v-if="!changes.ended" class="changes-hint" role="status">{{ t("changes.running") }}</p>
      </template>
    </div>
    <footer class="ui-dialog-footer">
      <button type="button" class="ui-button" data-variant="secondary" :disabled="busy" @click="close">{{ t("common.close") }}</button>
      <button
        v-if="restorable.length"
        type="button"
        class="ui-button"
        data-variant="danger"
        :disabled="busy || changes?.ended !== true || selectedRestorable.length === 0"
        @click="undo"
      >
        {{ t("changes.undo", { count: selectedRestorable.length }, selectedRestorable.length) }}
      </button>
    </footer>
  </dialog>
</template>

<style scoped>
.changes-body { display: grid; gap: var(--space-3); max-height: 60dvh; overflow: auto; padding: var(--space-3) var(--space-4); }
.changes-body > p { margin: 0; color: var(--muted-foreground); }
.changes-files { display: grid; gap: var(--space-1); margin: 0; padding: 0; list-style: none; }
.changes-select-all { padding: 0 var(--space-1) var(--space-1); color: var(--fg-2); font-size: var(--text-sm); }
.changes-file-check { flex: none; }
.changes-file-entry { display: grid; gap: var(--space-1); }
.changes-file { display: flex; min-width: 0; align-items: center; gap: var(--space-2); font-size: var(--text-md); }
.changes-file > svg { flex: none; width: 14px; height: 14px; color: var(--muted-foreground); }
.changes-preview-toggle { flex: none; color: var(--muted-foreground); }
.changes-preview-chevron { transition: transform var(--duration-press) var(--ease-out); }
.changes-preview-chevron.is-open { transform: rotate(90deg); }
.changes-diff-counts { display: inline-flex; flex: none; gap: 4px; font-family: var(--font-mono); font-size: var(--text-2xs); font-variant-numeric: tabular-nums; }
.changes-diff-counts .is-added { color: var(--success); }
.changes-diff-counts .is-removed { color: var(--danger); }
.changes-preview-diff { max-height: 240px; overflow: auto; border: 1px solid var(--border); border-radius: var(--radius-lg); background: var(--background); animation: ui-reveal-in var(--duration-hover) var(--ease-out) both; }
.changes-path { min-width: 0; flex: 1; overflow: hidden; font-family: var(--font-mono); font-size: var(--text-sm); text-overflow: ellipsis; white-space: nowrap; }
.changes-file .ui-badge { flex: none; }
.changes-file-actions { display: inline-flex; flex: none; align-items: center; gap: 1px; opacity: 0; pointer-events: none; transition: opacity var(--duration-hover) ease; }
.changes-file:is(:hover, :focus-within) .changes-file-actions { opacity: 1; pointer-events: auto; }
@media (hover: none) { .changes-file-actions { opacity: 1; pointer-events: auto; } }
@media (prefers-reduced-motion: reduce) {
  .changes-file-actions, .changes-preview-chevron { transition: none; }
  .changes-preview-diff { animation: none; }
}
.changes-commands { display: grid; gap: var(--space-1); color: var(--muted-foreground); font-size: var(--text-sm); }
.changes-commands p { margin: 0; }
.changes-commands code { overflow: hidden; font-family: var(--font-mono); font-size: var(--text-xs); text-overflow: ellipsis; white-space: nowrap; }
.changes-body > .changes-hint { font-size: var(--text-sm); }
</style>
