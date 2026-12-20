<script setup lang="ts">
import { computed, onBeforeUnmount, ref, useId } from "vue"
import { useI18n } from "vue-i18n"
import { LoaderCircle } from "lucide-vue-next"
import { copyText } from "../../clipboard"
import { saveFile } from "../../desktop"
import type { TimelineRow } from "../../projection"
import { findingLabels } from "../../reply-words"
import { useChatStore } from "../../stores/chat"
import { useToastStore } from "../../stores/toast"
import { exportFileName, transcriptMarkdown } from "./transcript-markdown"

/**
 * `/export`: the whole conversation as Markdown, copied or saved as a file.
 * The history is read in full before the buttons work, so the copy happens
 * inside the click, as WebKit's clipboard asks.
 */
const { t } = useI18n()
const chat = useChatStore()
const toast = useToastStore()
const id = useId()
const dialog = ref<HTMLDialogElement>()
const title = ref("")
const rows = ref<readonly TimelineRow[] | undefined>()
const fileName = ref("")
const includeTools = ref(true)
const error = ref("")
const saving = ref(false)
let generation = 0

/** The start of the file, enough to see what it holds. */
const PREVIEW_CHARS = 4000
const markdown = computed(() => {
  const current = rows.value
  if (current === undefined) return undefined
  return transcriptMarkdown(title.value, current, {
    user: t("export.user"),
    assistant: t("export.assistant"),
    tool: t("export.tool"),
    error: t("export.error"),
    findings: findingLabels(t),
  }, { includeTools: includeTools.value })
})
const preview = computed(() => markdown.value === undefined || markdown.value.length <= PREVIEW_CHARS ? markdown.value : `${markdown.value.slice(0, PREVIEW_CHARS)}…`)

function close(): void { ++generation; dialog.value?.close() }

function normalizedFileName(): string {
  const trimmed = fileName.value.trim()
  return exportFileName(trimmed === "" ? title.value : trimmed)
}

function normalizeFileName(): void {
  fileName.value = normalizedFileName()
}

function onDialogClick(event: MouseEvent): void {
  const element = dialog.value
  if (element === undefined || event.target !== element) return
  const box = element.getBoundingClientRect()
  if (event.clientX < box.left || event.clientX > box.right || event.clientY < box.top || event.clientY > box.bottom) close()
}

async function open(sessionId: string, sessionTitle: string, name = ""): Promise<void> {
  const request = ++generation
  rows.value = undefined
  title.value = sessionTitle
  error.value = ""
  saving.value = false
  includeTools.value = true
  fileName.value = exportFileName(name === "" ? sessionTitle : name)
  if (dialog.value && !dialog.value.open) dialog.value.showModal()
  const complete = await chat.loadOlder(sessionId, 1)
  if (request !== generation) return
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
  try {
    await copyText(content)
    toast.push({ tone: "success", title: t("export.copied") })
    close()
  } catch {
    toast.push({ tone: "danger", title: t("chat.copyFailed") })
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
    if (path === undefined) return
    toast.push({ tone: "success", title: t("export.saved"), description: path })
    if (request === generation) close()
  } catch (cause) {
    toast.push({ tone: "danger", title: t("export.saveFailed"), description: cause instanceof Error ? cause.message : String(cause) })
  } finally {
    if (request === generation) saving.value = false
  }
}

onBeforeUnmount(close)
defineExpose({ open })
</script>

<template>
  <dialog ref="dialog" class="ui-dialog" data-size="lg" :aria-labelledby="id" @cancel.prevent="close" @click="onDialogClick">
    <header class="ui-dialog-header"><h2 :id="id" class="ui-dialog-title">{{ t("export.title") }}</h2></header>
    <div class="export-controls">
      <label class="export-field">
        <span>{{ t("export.fileName") }}</span>
        <input v-model="fileName" class="ui-field" data-size="md" data-mono type="text" spellcheck="false" autocomplete="off" :aria-label="t('export.fileName')" :disabled="saving" @blur="normalizeFileName">
      </label>
      <label class="ui-choice export-option">
        <input v-model="includeTools" class="ui-check" type="checkbox" :disabled="saving">
        <span>{{ t("export.includeTools") }}</span>
      </label>
    </div>
    <p v-if="error" class="ui-banner export-body" data-tone="danger" role="alert">{{ error }}</p>
    <p v-else-if="markdown === undefined" class="export-body export-loading"><LoaderCircle :size="14" class="is-spinning" aria-hidden="true" />{{ t("export.loading") }}</p>
    <pre v-else class="export-body export-preview">{{ preview }}</pre>
    <footer class="ui-dialog-footer">
      <button type="button" class="ui-button" data-variant="secondary" @click="close">{{ t("common.cancel") }}</button>
      <button type="button" class="ui-button" data-variant="secondary" :disabled="markdown === undefined" @click="copy">{{ t("export.copy") }}</button>
      <button type="button" class="ui-button" data-variant="primary" :disabled="markdown === undefined || saving" @click="save">{{ t("export.save") }}</button>
    </footer>
  </dialog>
</template>

<style scoped>
.export-controls { display: grid; gap: var(--space-3); margin-top: var(--space-4); }
.export-field { display: grid; gap: 6px; color: var(--muted-foreground); font-size: var(--text-xs); }
.export-option { color: var(--foreground); font-size: var(--text-sm); }
.export-body { margin: var(--space-4) 0 0; }
.export-loading { display: flex; align-items: center; gap: var(--space-2); color: var(--muted-foreground); font-size: var(--text-sm); }
.export-preview {
  max-height: 50vh; padding: var(--space-3); overflow: auto; border-radius: var(--radius-lg); background: var(--muted); color: var(--fg-2);
  font-family: var(--font-mono); font-size: var(--text-xs); line-height: 1.5; white-space: pre-wrap; overflow-wrap: anywhere;
}
</style>
