<script setup lang="ts">
import { computed, onBeforeUnmount, onDeactivated, onMounted, ref, useId } from "vue"
import { useI18n } from "vue-i18n"
import { Check, Copy, FileCode, GitCompareArrows, Sparkles, X } from "lucide-vue-next"
import { copyText } from "../clipboard"
import { isBackdropClick } from "./dialog-backdrop"
import { fileLink } from "../mentions"
import type { DiffLine } from "../features/session/transcript/tool-display"
import { lcsDiff } from "../features/session/transcript/tool-display"
import { useFilesStore } from "../stores/files"
import { usePanesStore } from "../stores/panes"
import { useToastStore } from "../stores/toast"
import { useUiStore } from "../stores/ui"
import { useSecretMask } from "../secret-mask"
import DiffLines from "./DiffLines.vue"

/**
 * Compares a fenced code block with the file it names in the workspace, as a
 * Lake Blue modal: a line diff with Unified / Split, the change summary, and
 * one-click open, copy patch and ask-AI actions.
 */
const props = defineProps<{
  snippet: string
  localText: string
  path: string
  language?: string
  sessionId: string
}>()
const emit = defineEmits<{ close: [] }>()
const { t } = useI18n()
const shown = useSecretMask()
const files = useFilesStore()
const panes = usePanesStore()
const toast = useToastStore()
const ui = useUiStore()
const titleId = useId()
const dialog = ref<HTMLDialogElement>()
const copied = ref(false)
const opening = ref(false)
let copiedTimer: ReturnType<typeof setTimeout> | undefined
let finished = false

const MAX_LCS_CELLS = 1_000_000
const MAX_ALIGN_LINES = 20_000
const MAX_PATCH_LINES = 600

function splitLines(text: string): string[] {
  if (text === "") return []
  const normalized = text.replace(/\r\n?/g, "\n")
  return (normalized.endsWith("\n") ? normalized.slice(0, -1) : normalized).split("\n")
}

function equalLines(left: readonly string[], right: readonly string[]): boolean {
  return left.length === right.length && left.every((line, index) => line === right[index])
}

/** The local file's line range a shorter snippet matches, if its first and last lines anchor a section. */
function alignedSection(localLines: readonly string[], snippetLines: readonly string[]): { start: number; end: number } | undefined {
  if (snippetLines.length === 0 || snippetLines.length >= localLines.length * 0.75 || localLines.length > MAX_ALIGN_LINES) return undefined
  const first = snippetLines.find((line) => line.trim() !== "")
  const last = [...snippetLines].reverse().find((line) => line.trim() !== "")
  if (first === undefined || last === undefined) return undefined
  const matches: Array<{ start: number; end: number }> = []
  for (let index = 0; index < localLines.length && matches.length < 8; index++) {
    if (localLines[index]!.trim() !== first.trim()) continue
    if (index + snippetLines.length <= localLines.length && equalLines(localLines.slice(index, index + snippetLines.length), snippetLines)) {
      return { start: index, end: index + snippetLines.length }
    }
    const limit = Math.min(localLines.length, index + Math.max(snippetLines.length * 4, snippetLines.length + 200))
    let bestEnd = -1
    let bestDelta = Infinity
    for (let end = index; end < limit; end++) {
      if (localLines[end]!.trim() !== last.trim()) continue
      const delta = Math.abs(end + 1 - index - snippetLines.length)
      if (delta < bestDelta) {
        bestDelta = delta
        bestEnd = end
        if (delta === 0) break
      }
    }
    if (bestEnd !== -1) matches.push({ start: index, end: bestEnd + 1 })
  }
  if (matches.length === 0) return undefined
  return matches.sort((left, right) =>
    Math.abs(left.end - left.start - snippetLines.length) - Math.abs(right.end - right.start - snippetLines.length))[0]
}

const analysis = computed<{ diff: DiffLine[]; oldLines: string[]; newLines: string[]; offset: number; identical: boolean; added: number; removed: number; largeFallback: boolean }>(() => {
  const localLines = splitLines(props.localText)
  const snippetLines = splitLines(props.snippet)
  if (equalLines(localLines, snippetLines)) {
    return { diff: [], oldLines: localLines, newLines: snippetLines, offset: 1, identical: true, added: 0, removed: 0, largeFallback: false }
  }
  const section = alignedSection(localLines, snippetLines)
  const oldLines = section === undefined ? localLines : localLines.slice(section.start, section.end)
  const offset = section === undefined ? 1 : section.start + 1
  if (equalLines(oldLines, snippetLines)) {
    return { diff: [], oldLines, newLines: snippetLines, offset, identical: true, added: 0, removed: 0, largeFallback: false }
  }
  let diff: DiffLine[]
  const largeFallback = oldLines.length * snippetLines.length > MAX_LCS_CELLS || oldLines.length > 4000 || snippetLines.length > 4000
  if (largeFallback) {
    const halfLimit = Math.floor(MAX_PATCH_LINES / 2)
    const oldShown = oldLines.slice(0, halfLimit)
    const newShown = snippetLines.slice(0, halfLimit)
    diff = [
      ...oldShown.map((text, index) => ({ sign: "-" as const, text, line: offset + index })),
      ...(oldLines.length > oldShown.length ? [{ sign: " " as const, text: "", omitted: oldLines.length - oldShown.length }] : []),
      ...newShown.map((text, index) => ({ sign: "+" as const, text, line: offset + index })),
      ...(snippetLines.length > newShown.length ? [{ sign: " " as const, text: "", omitted: snippetLines.length - newShown.length }] : []),
    ]
  } else {
    const delta = offset - 1
    const rawDiff = lcsDiff(oldLines, snippetLines)
    diff = delta === 0 ? rawDiff : rawDiff.map((item) => (
      item.omitted !== undefined ? item : {
        ...item,
        ...(item.line === undefined ? {} : { line: item.line + delta }),
        ...(item.oldLine === undefined ? {} : { oldLine: item.oldLine + delta }),
      }
    ))
  }
  const added = diff.filter((line) => line.sign === "+").length
  const removed = diff.filter((line) => line.sign === "-").length
  if (added === 0 && removed === 0) {
    return { diff: [], oldLines, newLines: snippetLines, offset, identical: true, added: 0, removed: 0, largeFallback: false }
  }
  return {
    diff,
    oldLines,
    newLines: snippetLines,
    offset,
    identical: false,
    added,
    removed,
    largeFallback,
  }
})

const patch = computed(() => {
  const { diff, offset, identical, largeFallback } = analysis.value
  if (identical) return ""
  if (largeFallback) {
    const removedLines = diff.filter((item) => item.omitted === undefined && item.sign === "-").map((item) => `-${item.text}`)
    const addedLines = diff.filter((item) => item.omitted === undefined && item.sign === "+").map((item) => `+${item.text}`)
    const os = removedLines.length === 0 ? Math.max(0, offset - 1) : offset
    const ns = addedLines.length === 0 ? Math.max(0, offset - 1) : offset
    return `--- a/${props.path}\n+++ b/${props.path}\n@@ -${os},${removedLines.length} +${ns},${addedLines.length} @@\n${[...removedLines, ...addedLines].join("\n")}\n`
  }
  const hunks: string[] = []
  let oldLine = offset
  let newLine = offset
  let hunkOldStart = oldLine
  let hunkNewStart = newLine
  let hunkOldCount = 0
  let hunkNewCount = 0
  let hunkLines: string[] = []
  let emitted = 0
  const flush = (): void => {
    if (hunkLines.length === 0) return
    const os = hunkOldCount === 0 ? Math.max(0, hunkOldStart - 1) : hunkOldStart
    const ns = hunkNewCount === 0 ? Math.max(0, hunkNewStart - 1) : hunkNewStart
    hunks.push(`@@ -${os},${hunkOldCount} +${ns},${hunkNewCount} @@\n${hunkLines.join("\n")}`)
    hunkLines = []
    hunkOldCount = 0
    hunkNewCount = 0
  }
  for (const item of diff) {
    if (item.omitted !== undefined) {
      flush()
      oldLine += item.omitted
      newLine += item.omitted
      continue
    }
    if (emitted >= MAX_PATCH_LINES) break
    if (hunkLines.length === 0) {
      hunkOldStart = oldLine
      hunkNewStart = newLine
    }
    hunkLines.push(`${item.sign}${item.text}`)
    emitted += 1
    if (item.sign === " " || item.sign === "-") {
      hunkOldCount += 1
      oldLine += 1
    }
    if (item.sign === " " || item.sign === "+") {
      hunkNewCount += 1
      newLine += 1
    }
  }
  flush()
  if (hunks.length === 0) return ""
  return `--- a/${props.path}\n+++ b/${props.path}\n${hunks.join("\n")}\n`
})

function close(): void {
  if (finished) return
  finished = true
  if (dialog.value?.open === true) dialog.value.close()
  clearTimeout(copiedTimer)
  copiedTimer = undefined
  emit("close")
}

async function copyPatch(): Promise<void> {
  try {
    await copyText(shown.value(patch.value))
    if (finished) return
    copied.value = true
    clearTimeout(copiedTimer)
    copiedTimer = setTimeout(() => {
      copiedTimer = undefined
      copied.value = false
    }, 1500)
  } catch (cause) {
    if (!finished) toast.push({ tone: "danger", title: t("chat.copyFailed"), description: cause instanceof Error ? cause.message : String(cause) })
  }
}

async function openFile(): Promise<void> {
  if (opening.value) return
  opening.value = true
  try {
    const opened = await files.open(props.sessionId, props.path)
    if (finished) return
    if (opened) {
      panes.show(props.sessionId, "files")
      close()
    } else {
      toast.push({ tone: "danger", title: t("terminal.fileNotInWorkspace"), description: props.path })
    }
  } catch (cause) {
    if (!finished) toast.push({ tone: "danger", title: t("chat.openFailed"), description: cause instanceof Error ? cause.message : String(cause) })
  } finally {
    opening.value = false
  }
}

function codeFence(text: string): string {
  const longest = Math.max(2, ...[...text.matchAll(/`+/g)].map((match) => match[0].length))
  return "`".repeat(longest + 1)
}

function askAiToApply(): void {
  const snippet = props.snippet.length > 8000 ? `${props.snippet.slice(0, 8000)}\n…` : props.snippet
  const fence = codeFence(snippet)
  const mention = fileLink(`@${props.path}`, props.path)
  const prompt = `${mention}\n${t("compare.askAiPrompt", { path: props.path })}\n\n${fence}${props.language ?? "text"}\n${snippet}\n${fence}`
  ui.requestComposerInsert(props.sessionId, prompt)
  close()
}

onMounted(() => {
  const element = dialog.value
  if (element === undefined) return
  if (!element.isConnected) {
    close()
    return
  }
  if (!element.open) element.showModal()
})
onDeactivated(() => {
  if (dialog.value?.open === true) close()
})
onBeforeUnmount(() => {
  finished = true
  clearTimeout(copiedTimer)
  copiedTimer = undefined
  if (dialog.value?.open === true) dialog.value.close()
})
</script>

<template>
  <dialog
    ref="dialog"
    class="ui-dialog code-compare"
    data-size="lg"
    :aria-labelledby="titleId"
    @cancel.prevent="close"
    @close="close"
    @click="(event) => { if (isBackdropClick(dialog, event)) close() }"
  >
    <header class="ui-dialog-header">
      <span class="ui-dialog-icon" data-tone="primary" aria-hidden="true"><GitCompareArrows /></span>
      <div class="compare-heading">
        <h2 :id="titleId" class="ui-dialog-title">{{ t("compare.title") }}</h2>
        <p class="ui-dialog-description compare-path">{{ path }}</p>
      </div>
      <span v-if="analysis.identical" class="ui-badge compare-identical" data-size="sm" data-tone="success">{{ t("compare.identical") }}</span>
      <template v-else>
        <span class="ui-badge compare-added" data-size="sm" data-tone="success" :aria-label="t('compare.stats', { added: analysis.added, removed: analysis.removed })">+{{ analysis.added }}</span>
        <span class="ui-badge compare-removed" data-size="sm" data-tone="danger">−{{ analysis.removed }}</span>
      </template>
      <button type="button" class="ui-icon-button ui-dialog-close" data-variant="ghost" data-size="sm" :aria-label="t('common.close')" @click="close">
        <X aria-hidden="true" />
      </button>
    </header>
    <div class="compare-body">
      <DiffLines v-if="analysis.diff.length > 0" :lines="analysis.diff" :lang="language" numbered view-switch />
      <p v-else class="compare-empty">{{ t("compare.identical") }}</p>
    </div>
    <footer class="ui-dialog-footer">
      <button type="button" class="ui-button" data-variant="secondary" data-size="sm" :disabled="opening" @click="openFile">
        <FileCode aria-hidden="true" />{{ t("compare.openFile") }}
      </button>
      <button type="button" class="ui-button" data-variant="secondary" data-size="sm" :disabled="analysis.identical" @click="copyPatch">
        <Check v-if="copied" aria-hidden="true" /><Copy v-else aria-hidden="true" />{{ t(copied ? "compare.patchCopied" : "compare.copyPatch") }}
      </button>
      <button type="button" class="ui-button" data-variant="primary" data-size="sm" @click="askAiToApply">
        <Sparkles aria-hidden="true" />{{ t("compare.askAi") }}
      </button>
    </footer>
  </dialog>
</template>

<style scoped>
.code-compare { overflow: hidden; }
.compare-heading { min-width: 0; flex: 1; }
.compare-path { overflow: hidden; font-family: var(--font-mono); font-size: var(--text-xs); text-overflow: ellipsis; white-space: nowrap; }
.compare-identical, .compare-added, .compare-removed { flex: none; align-self: center; }
.compare-body { max-height: min(60vh, 560px); margin-top: var(--space-4); overflow: auto; border: 1px solid var(--border); border-radius: var(--radius-lg); background: var(--background); }
.compare-empty { margin: 0; padding: var(--space-6) var(--space-4); color: var(--muted-foreground); font-size: var(--text-sm); text-align: center; }
</style>
