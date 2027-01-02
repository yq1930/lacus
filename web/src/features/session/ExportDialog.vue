<script setup lang="ts">
import { computed, onActivated, onBeforeUnmount, onDeactivated, ref, useId, watch } from "vue"
import { useI18n } from "vue-i18n"
import { Check, LoaderCircle } from "lucide-vue-next"
import { copyText } from "../../clipboard"
import { useDialogImeGuard } from "../../components/dialog-ime"
import { saveFile } from "../../desktop"
import type { TimelineRow } from "../../projection"
import { findingLabels } from "../../reply-words"
import { maskSecrets } from "../../secret-mask"
import { useChatStore } from "../../stores/chat"
import { usePreferencesStore } from "../../stores/preferences"
import { useToastStore } from "../../stores/toast"
import { exportFileName, transcriptMarkdown, transcriptTurnCount, type ExportLabels, type TranscriptFormat, type TranscriptMarkdownOptions } from "./transcript-markdown"

/**
 * `/export`: the whole conversation as Markdown, plain dialogue or JSON, copied
 * or saved as a file. The history is read in full before the buttons work, so
 * the copy happens inside the click, as WebKit's clipboard asks.
 */
type ExportFormat = TranscriptFormat
const FORMATS: readonly ExportFormat[] = ["markdown", "dialogue", "json"]
const { t } = useI18n()
const ime = useDialogImeGuard()
const chat = useChatStore()
const preferences = usePreferencesStore()
const toast = useToastStore()
const id = useId()
const dialog = ref<HTMLDialogElement>()
const title = ref("")
const rows = ref<readonly TimelineRow[] | undefined>()
const fileName = ref("")
const format = ref<ExportFormat>("markdown")
const includeTools = ref(true)
const includeThinking = ref(false)
const includeTimestamps = ref(false)
const maskSensitive = ref(preferences.maskSecrets)
const fullPreview = ref(false)
const copied = ref(false)
const error = ref("")
const saving = ref(false)
let generation = 0
let copiedTimer: ReturnType<typeof setTimeout> | undefined
let unmounted = false
let deactivated = false

/** The start of the file, enough to see what it holds. */
const PREVIEW_CHARS = 4000
const labels = computed<ExportLabels>(() => ({
  user: t("export.user"),
  assistant: t("export.assistant"),
  tool: t("export.tool"),
  error: t("export.error"),
  findings: findingLabels(t),
  thinking: t("export.thinking"),
  auditGate: t("timeline.audit.gate"),
  auditCritic: t("timeline.audit.critic"),
}))
const options = computed<TranscriptMarkdownOptions>(() => ({
  includeTools: includeTools.value,
  includeThinking: includeThinking.value,
  includeTimestamps: includeTimestamps.value,
  format: format.value,
  ...(maskSensitive.value ? { mask: maskSecrets } : {}),
}))
const markdown = computed(() => {
  const current = rows.value
  if (current === undefined) return undefined
  return transcriptMarkdown(title.value, current, labels.value, options.value)
})
const charCount = computed(() => markdown.value?.length ?? 0)
const turnCount = computed(() => rows.value === undefined ? 0 : transcriptTurnCount(rows.value, labels.value, options.value))
const byteCount = computed(() => new TextEncoder().encode(markdown.value ?? "").byteLength)
const telemetry = computed(() => t("export.telemetry", { turns: turnCount.value, chars: charCount.value, size: (byteCount.value / 1024).toFixed(1) }))
const longPreview = computed(() => charCount.value > PREVIEW_CHARS)
const preview = computed(() => {
  const content = markdown.value
  if (content === undefined || fullPreview.value || content.length <= PREVIEW_CHARS) return content
  return `${content.slice(0, PREVIEW_CHARS)}…`
})
watch(longPreview, (long) => { if (!long) fullPreview.value = false })
watch([format, includeTools, includeThinking, includeTimestamps, maskSensitive], () => { clearCopied() })

function formatLabel(option: ExportFormat): string {
  return t(option === "markdown" ? "export.formatMarkdown" : option === "dialogue" ? "export.formatDialogue" : "export.formatJson")
}

function clearCopied(): void {
  clearTimeout(copiedTimer)
  copiedTimer = undefined
  copied.value = false
}

function close(force = false): void {
  if (saving.value && !force) return
  saving.value = false
  ++generation
  clearCopied()
  dialog.value?.close()
}

function normalizedFileName(): string {
  const trimmed = fileName.value.trim()
  return exportFileName(trimmed === "" ? title.value : trimmed, format.value)
}

function normalizeFileName(): void {
  fileName.value = normalizedFileName()
}

function setFormat(next: ExportFormat): void {
  if (format.value === next || saving.value) return
  format.value = next
  fullPreview.value = false
  fileName.value = exportFileName(fileName.value.trim() === "" ? title.value : fileName.value, next)
}

function onDialogClick(event: MouseEvent): void {
  const element = dialog.value
  if (element === undefined || event.target !== element) return
  if (saving.value) return
  const box = element.getBoundingClientRect()
  if (event.clientX < box.left || event.clientX > box.right || event.clientY < box.top || event.clientY > box.bottom) close()
}

function onCancel(event: Event): void {
  if (saving.value) {
    event.preventDefault()
    return
  }
  ime.cancel(event, close)
}

async function open(sessionId: string, sessionTitle: string, name = ""): Promise<void> {
  if (unmounted || deactivated) return
  const request = ++generation
  rows.value = undefined
  title.value = sessionTitle
  error.value = ""
  saving.value = false
  format.value = "markdown"
  includeTools.value = true
  includeThinking.value = false
  includeTimestamps.value = false
  maskSensitive.value = preferences.maskSecrets
  fullPreview.value = false
  clearCopied()
  fileName.value = exportFileName(name === "" ? sessionTitle : name, "markdown")
  if (dialog.value && !dialog.value.open) {
    try {
      dialog.value.showModal()
    } catch {
      return
    }
  }
  const complete = await chat.loadOlder(sessionId, 1)
  if (request !== generation || unmounted || deactivated) return
  const view = chat.views[sessionId]
  if (!complete || view === undefined) {
    error.value = view?.olderError || t("export.failed")
    return
  }
  rows.value = view.rows
}

async function copy(): Promise<void> {
  const content = markdown.value
  if (content === undefined) return
  const request = generation
  try {
    await copyText(content)
    if (request !== generation) return
    copied.value = true
    clearTimeout(copiedTimer)
    copiedTimer = setTimeout(() => {
      copiedTimer = undefined
      copied.value = false
    }, 1600)
    toast.push({ tone: "success", title: t("export.copied") })
  } catch {
    if (request === generation) toast.push({ tone: "danger", title: t("chat.copyFailed") })
  }
}

async function save(): Promise<void> {
  const content = markdown.value
  if (content === undefined || saving.value) return
  const request = generation
  saving.value = true
  try {
    const name = normalizedFileName()
    fileName.value = name
    const path = await saveFile(name, content)
    if (unmounted) return
    if (path === undefined) return
    toast.push({ tone: "success", title: t("export.saved"), description: path })
    if (request === generation) close(true)
  } catch (cause) {
    if (!unmounted) toast.push({ tone: "danger", title: t("export.saveFailed"), description: cause instanceof Error ? cause.message : String(cause) })
  } finally {
    if (!unmounted && request === generation) saving.value = false
  }
}

onActivated(() => {
  deactivated = false
})

onDeactivated(() => {
  deactivated = true
  clearCopied()
  close(true)
})

onBeforeUnmount(() => {
  unmounted = true
  deactivated = true
  clearCopied()
  close(true)
})
defineExpose({ open })
</script>

<template>
  <dialog ref="dialog" class="ui-dialog" data-size="lg" :aria-labelledby="id" @cancel="onCancel" @compositionstart="ime.onCompositionStart" @compositionend="ime.onCompositionEnd" @click="onDialogClick">
    <header class="ui-dialog-header"><h2 :id="id" class="ui-dialog-title">{{ t("export.title") }}</h2></header>
    <div class="export-controls">
      <div class="export-format">
        <span class="export-label">{{ t("export.format") }}</span>
        <div class="ui-segmented export-format-switch" role="radiogroup" :aria-label="t('export.format')">
          <button v-for="option in FORMATS" :key="option" type="button" role="radio" :aria-checked="format === option" :disabled="saving" @click="setFormat(option)">{{ formatLabel(option) }}</button>
        </div>
      </div>
      <label class="export-field">
        <span>{{ t("export.fileName") }}</span>
        <input v-model="fileName" class="ui-field" data-size="md" data-mono type="text" spellcheck="false" autocomplete="off" :aria-label="t('export.fileName')" :disabled="saving" @blur="normalizeFileName">
      </label>
      <div class="export-options">
        <label class="ui-choice export-option">
          <button type="button" role="switch" class="ui-switch" :aria-checked="includeTools" :aria-label="t('export.includeTools')" :disabled="saving" @click="includeTools = !includeTools" />
          <span>{{ t("export.includeTools") }}</span>
        </label>
        <label class="ui-choice export-option">
          <button type="button" role="switch" class="ui-switch" :aria-checked="includeThinking" :aria-label="t('export.includeThinking')" :disabled="saving" @click="includeThinking = !includeThinking" />
          <span>{{ t("export.includeThinking") }}</span>
        </label>
        <label class="ui-choice export-option">
          <button type="button" role="switch" class="ui-switch" :aria-checked="includeTimestamps" :aria-label="t('export.includeTimestamps')" :disabled="saving" @click="includeTimestamps = !includeTimestamps" />
          <span>{{ t("export.includeTimestamps") }}</span>
        </label>
        <label class="ui-choice export-option">
          <button type="button" role="switch" class="ui-switch" :aria-checked="maskSensitive" :aria-label="t('export.maskSecrets')" :disabled="saving" @click="maskSensitive = !maskSensitive" />
          <span>{{ t("export.maskSecrets") }}</span>
        </label>
      </div>
    </div>
    <p v-if="error" class="ui-banner export-body" data-tone="danger" role="alert">{{ error }}</p>
    <p v-else-if="markdown === undefined" class="export-body export-loading"><LoaderCircle :size="14" class="is-spinning" aria-hidden="true" />{{ t("export.loading") }}</p>
    <template v-else>
      <div class="export-telemetry">
        <span class="export-telemetry-text">{{ telemetry }}</span>
        <button v-if="longPreview" type="button" class="ui-button export-expand" data-variant="ghost" data-size="xs" :aria-expanded="fullPreview" @click="fullPreview = !fullPreview">{{ fullPreview ? t("export.showLess") : t("export.showFull") }}</button>
      </div>
      <pre class="export-body export-preview">{{ preview }}</pre>
    </template>
    <footer class="ui-dialog-footer">
      <button type="button" class="ui-button" data-variant="secondary" :disabled="saving" @click="close()">{{ t("common.cancel") }}</button>
      <button type="button" class="ui-button" data-variant="secondary" :disabled="markdown === undefined" @click="copy"><Check v-if="copied" aria-hidden="true" />{{ copied ? t("common.copied") : t("export.copy") }}</button>
      <button type="button" class="ui-button" data-variant="primary" :disabled="markdown === undefined || saving" @click="save">{{ t("export.save") }}</button>
    </footer>
  </dialog>
</template>

<style scoped>
.export-controls { display: grid; gap: var(--space-3); margin-top: var(--space-4); }
.export-format { display: flex; flex-wrap: wrap; align-items: center; gap: var(--space-2); }
.export-label { color: var(--muted-foreground); font-size: var(--text-xs); }
.export-format-switch > button[aria-checked="true"] { color: var(--primary-ink); }
.export-field { display: grid; gap: 6px; color: var(--muted-foreground); font-size: var(--text-xs); }
.export-options { display: flex; flex-wrap: wrap; gap: var(--space-2) var(--space-4); }
.export-option { color: var(--foreground); font-size: var(--text-sm); }
.export-body { margin: var(--space-3) 0 0; }
.export-loading { display: flex; align-items: center; gap: var(--space-2); color: var(--muted-foreground); font-size: var(--text-sm); }
.export-telemetry { display: flex; align-items: center; justify-content: space-between; gap: var(--space-2); margin-top: var(--space-3); padding: 6px var(--space-3); border-radius: var(--control-sm-radius); background: var(--muted); color: var(--fg-2); font-size: var(--text-xs); font-variant-numeric: tabular-nums; }
.export-telemetry-text { font-family: var(--font-mono); }
.export-expand { flex: none; }
.export-preview {
  max-height: 50vh; padding: var(--space-3); overflow: auto; border-radius: var(--radius-lg); background: var(--muted); color: var(--fg-2);
  font-family: var(--font-mono); font-size: var(--text-xs); line-height: 1.5; white-space: pre-wrap; overflow-wrap: anywhere;
}
</style>
