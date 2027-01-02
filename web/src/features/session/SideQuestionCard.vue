<script setup lang="ts">
import { nextTick, onActivated, onBeforeUnmount, onDeactivated, onMounted, ref, watch } from "vue"
import { useI18n } from "vue-i18n"
import { ArrowUp, Check, ChevronLeft, ChevronRight, Copy, CornerDownLeft, GitBranch, LoaderCircle, MessageSquarePlus, RotateCcw, X } from "lucide-vue-next"
import { copyText } from "../../clipboard"
import ChatMarkdown from "../../components/ChatMarkdown.vue"
import { useDialogImeGuard } from "../../components/dialog-ime"
import { useSecretMask } from "../../secret-mask"

/**
 * The `/btw` answer above the composer: supports multi-turn history navigation,
 * inline follow-up without touching the main composer draft, and one-click
 * conversion into a child branch line.
 */
const props = defineProps<{
  id: number
  question: string
  answer?: string
  error?: string
  historyIndex?: number
  historyCount?: number
  canConvertToBranch?: boolean
  converting?: boolean
}>()
const emit = defineEmits<{
  close: []
  promote: [text: string]
  followUp: [question: string]
  retry: []
  prev: []
  next: []
  convertToBranch: []
}>()
const { t } = useI18n()
const shown = useSecretMask()
const ime = useDialogImeGuard()
const root = ref<HTMLElement>()
const followUpField = ref<HTMLInputElement>()
const followUpText = ref("")
const expanded = ref(false)
const copied = ref(false)
const altHistoryKey = typeof navigator !== "undefined" && /Mac|iPhone|iPad/i.test(navigator.platform || navigator.userAgent) ? "⌥←/→" : "Alt+←/→"
let copyTimer: ReturnType<typeof setTimeout> | undefined
let unmounted = false

watch(() => props.id, () => {
  expanded.value = false
  followUpText.value = ""
})

function focusFollowUp(): void {
  void nextTick(() => followUpField.value?.focus())
}

function submitFollowUp(): void {
  if (ime.composing.value) return
  const text = followUpText.value.trim()
  if (text === "" || props.answer === undefined) return
  followUpText.value = ""
  emit("followUp", text)
}

function onFollowUpKeydown(event: KeyboardEvent): void {
  if (ime.active(event)) {
    if (event.key === "Enter") event.preventDefault()
    if (event.key === "Escape") {
      event.preventDefault()
      event.stopPropagation()
    }
    return
  }
  if (event.key === "Escape") {
    event.preventDefault()
    event.stopPropagation()
    if (followUpText.value !== "") {
      followUpText.value = ""
    } else {
      followUpField.value?.blur()
    }
  }
}

async function copyAnswer(): Promise<void> {
  if (props.answer === undefined) return
  try {
    await copyText(shown.value(props.answer))
    if (unmounted) return
    copied.value = true
    clearTimeout(copyTimer)
    copyTimer = setTimeout(() => {
      copyTimer = undefined
      if (!unmounted) copied.value = false
    }, 1500)
  } catch {
    if (!unmounted) copied.value = false
  }
}

// Capture phase: the composer's own Escape stops the run, and this one only dismisses.
// An open menu, and a field with an Escape of its own (editing a sent or queued
// message, the find bar, the composer's mention or command list), take it first.
function onKeydown(event: KeyboardEvent): void {
  const isEscape = event.key === "Escape"
  const isHistoryNav =
    (props.historyCount ?? 1) > 1 &&
    event.altKey &&
    !event.metaKey &&
    !event.ctrlKey &&
    !event.shiftKey &&
    (event.key === "ArrowLeft" || event.key === "ArrowRight")
  if (!isEscape && !isHistoryNav) return
  if (event.isComposing || event.keyCode === 229 || ime.composing.value || ime.recentlyComposing()) return
  if (root.value?.isConnected !== true) return
  if (document.querySelector("dialog[open]") !== null) return
  if (document.querySelector("details.session-menu[open], details.composer-popover[open]") !== null) return
  const target = event.target
  const pane = root.value.closest(".main-region, .split-region")
  if (typeof Element !== "undefined" && target instanceof Element) {
    if (target.closest(".detail-panel, .app-sidebar, .history-search-popover, .file-outline-menu, .timeline-find, .terminal-search") !== null) return
    const targetPane = target.closest(".main-region, .split-region")
    if (pane !== null && targetPane !== null && targetPane !== pane) return
  }
  if (isHistoryNav) {
    // Let an active QuestionPrompt keep Alt+ArrowLeft/Right for stepping through questions.
    if ((pane ?? document).querySelector(".question-card") !== null) return
    // On macOS, Alt+ArrowLeft/Right moves by word in text fields; only intercept when not editing text.
    if (typeof HTMLElement !== "undefined" && target instanceof HTMLElement && (target.isContentEditable || ["INPUT", "TEXTAREA", "SELECT"].includes(target.tagName))) {
      const emptyRestingComposer =
        target.classList.contains("composer-input") &&
        target.getAttribute("aria-expanded") !== "true" &&
        (target instanceof HTMLTextAreaElement ? target.value === "" : true)
      if (!emptyRestingComposer) return
    }
    const idx = props.historyIndex ?? 0
    const count = props.historyCount ?? 1
    if (event.key === "ArrowLeft" && idx > 0) {
      event.preventDefault()
      event.stopPropagation()
      emit("prev")
    } else if (event.key === "ArrowRight" && idx < count - 1) {
      event.preventDefault()
      event.stopPropagation()
      emit("next")
    }
    return
  }
  if (typeof HTMLElement !== "undefined" && target instanceof HTMLElement && (target.isContentEditable || ["INPUT", "TEXTAREA", "SELECT"].includes(target.tagName))) {
    const restingComposer = target.classList.contains("composer-input") && target.getAttribute("aria-expanded") !== "true"
    if (!restingComposer) return
  }
  event.preventDefault()
  event.stopPropagation()
  emit("close")
}
let listening = false
function attach(): void {
  if (listening || typeof window === "undefined" || typeof window.addEventListener !== "function") return
  window.addEventListener("keydown", onKeydown, true)
  listening = true
}
function detach(): void {
  if (!listening) return
  if (typeof window !== "undefined") window.removeEventListener?.("keydown", onKeydown, true)
  listening = false
}
onMounted(attach)
onActivated(attach)
onDeactivated(detach)
onBeforeUnmount(() => {
  unmounted = true
  clearTimeout(copyTimer)
  copyTimer = undefined
  detach()
})
</script>

<template>
  <section ref="root" class="aside-card" :aria-label="t('aside.title')" aria-live="polite">
    <header class="aside-header">
      <span class="ui-badge aside-tag" data-tone="primary" data-size="sm">/btw</span>
      <div v-if="(props.historyCount ?? 1) > 1" class="aside-pager" role="group" :aria-label="t('aside.history')">
        <button type="button" class="ui-icon-button" data-variant="ghost" data-size="xs" :disabled="(props.historyIndex ?? 0) <= 0" :aria-label="t('aside.prev')" v-tooltip="t('aside.prev')" @click="emit('prev')">
          <ChevronLeft aria-hidden="true" />
        </button>
        <span class="aside-page-num">{{ (props.historyIndex ?? 0) + 1 }}/{{ props.historyCount }}</span>
        <button type="button" class="ui-icon-button" data-variant="ghost" data-size="xs" :disabled="(props.historyIndex ?? 0) >= (props.historyCount ?? 1) - 1" :aria-label="t('aside.next')" v-tooltip="t('aside.next')" @click="emit('next')">
          <ChevronRight aria-hidden="true" />
        </button>
      </div>
      <button type="button" class="aside-question" :data-expanded="expanded ? '' : undefined" :aria-expanded="expanded" :title="shown(props.question)" @click="expanded = !expanded">{{ shown(props.question) }}</button>
      <div v-if="props.answer !== undefined" class="aside-actions" role="group" :aria-label="t('aside.actions')">
        <button type="button" class="ui-icon-button" data-variant="ghost" data-size="xs" :aria-label="t('aside.copy')" v-tooltip="t('aside.copy')" @click="copyAnswer">
          <Check v-if="copied" class="aside-copied" aria-hidden="true" /><Copy v-else aria-hidden="true" />
        </button>
        <button type="button" class="ui-icon-button" data-variant="ghost" data-size="xs" :aria-label="t('aside.promote')" v-tooltip="t('aside.promote')" @click="emit('promote', shown(props.answer))">
          <CornerDownLeft aria-hidden="true" />
        </button>
        <button v-if="props.canConvertToBranch" type="button" class="ui-icon-button" data-variant="ghost" data-size="xs" :disabled="props.converting === true" :aria-label="t('aside.convertToBranch')" v-tooltip="t('aside.convertToBranch')" @click="emit('convertToBranch')">
          <GitBranch aria-hidden="true" />
        </button>
        <button type="button" class="ui-icon-button" data-variant="ghost" data-size="xs" :aria-label="t('aside.followUp')" v-tooltip="t('aside.followUp')" @click="focusFollowUp">
          <MessageSquarePlus aria-hidden="true" />
        </button>
      </div>
      <button type="button" class="ui-icon-button aside-close" data-variant="close" data-size="sm" :aria-label="t('aside.close')" @click="emit('close')">
        <X aria-hidden="true" />
      </button>
    </header>
    <div class="aside-body">
      <ChatMarkdown v-if="props.answer !== undefined" :content="props.answer" :final="true" :message-id="`aside-${props.id}`" />
      <div v-else-if="props.error !== undefined" class="aside-error-row">
        <p class="aside-error">{{ shown(props.error) }}</p>
        <button type="button" class="ui-button" data-variant="secondary" data-size="xs" @click="emit('retry')">
          <RotateCcw aria-hidden="true" />{{ t("aside.retry") }}
        </button>
      </div>
      <p v-else class="aside-pending"><LoaderCircle class="is-spinning" aria-hidden="true" />{{ t("aside.answering") }}</p>
    </div>
    <form v-if="props.answer !== undefined" class="aside-followup" @keydown="ime.onFormKeydown" @submit.prevent="submitFollowUp">
      <input
        ref="followUpField"
        v-model="followUpText"
        class="ui-field aside-followup-input"
        data-size="xs"
        type="text"
        :placeholder="t('aside.followUpPlaceholder')"
        :aria-label="t('aside.followUpPlaceholder')"
        @compositionstart="ime.onCompositionStart"
        @compositionend="ime.onCompositionEnd"
        @blur="ime.composing.value = false"
        @keydown="onFollowUpKeydown"
      >
      <button type="submit" class="ui-icon-button" data-variant="primary" data-size="xs" :disabled="followUpText.trim() === ''" :aria-label="t('aside.followUpSend')" v-tooltip="t('aside.followUpSend')">
        <ArrowUp aria-hidden="true" />
      </button>
    </form>
    <footer class="aside-footer" aria-hidden="true">
      <span class="aside-ephemeral">{{ t("aside.ephemeral") }}</span>
      <span class="aside-hints">
        <span v-if="(props.historyCount ?? 1) > 1" class="aside-dismiss-hint"><kbd class="ui-kbd">{{ altHistoryKey }}</kbd>{{ t("aside.history") }}</span>
        <span class="aside-dismiss-hint"><kbd class="ui-kbd">Esc</kbd>{{ t("aside.close") }}</span>
      </span>
    </footer>
  </section>
</template>

<style scoped>
.aside-card { overflow: hidden; border: 1px solid color-mix(in oklab, var(--primary) 24%, var(--border)); border-radius: var(--radius-lg); background: var(--card); box-shadow: var(--shadow-xs); font-size: var(--text-sm); animation: ui-rise-in var(--duration-popover) var(--ease-spring) both; }
.aside-header { display: flex; align-items: center; gap: var(--space-2); padding: var(--space-2) var(--space-2) 0 var(--space-3); }
.aside-tag { flex: none; font-family: var(--font-mono); }
.aside-pager { display: inline-flex; flex: none; align-items: center; gap: 2px; }
.aside-page-num { min-width: 28px; text-align: center; color: var(--muted-foreground); font-family: var(--font-mono); font-size: var(--text-2xs); font-variant-numeric: tabular-nums; }
.aside-followup { display: flex; align-items: center; gap: var(--space-1); padding: var(--space-1) var(--space-3) var(--space-2); border-top: 1px solid color-mix(in oklab, var(--border) 55%, transparent); }
.aside-followup-input { flex: 1; min-width: 0; }
.aside-question { min-width: 0; flex: 1; overflow: hidden; padding: 0; border: 0; background: transparent; color: var(--foreground); font: inherit; font-weight: var(--weight-medium); line-height: var(--leading-snug); text-align: left; text-overflow: ellipsis; white-space: nowrap; cursor: pointer; transition: color var(--duration-hover) ease; }
.aside-question[data-expanded] { overflow: visible; text-overflow: clip; white-space: normal; overflow-wrap: anywhere; }
.aside-question:focus-visible { border-radius: var(--control-xs-radius); box-shadow: var(--focus-ring); outline: none; }
.aside-actions { display: inline-flex; flex: none; align-items: center; gap: 1px; }
.aside-copied { color: var(--success); }
.aside-close { flex: none; }
.aside-body { max-height: 40vh; padding: var(--space-1) var(--space-3) var(--space-3); overflow-y: auto; }
.aside-pending { display: flex; align-items: center; gap: var(--space-2); margin: 0; color: var(--muted-foreground); }
.aside-error-row { display: flex; flex-wrap: wrap; align-items: center; justify-content: space-between; gap: var(--space-2); }
.aside-error { flex: 1 1 180px; margin: 0; color: var(--danger); overflow-wrap: anywhere; }
.aside-footer { display: flex; flex-wrap: wrap; align-items: center; justify-content: space-between; gap: var(--space-2); padding: 5px var(--space-3); border-top: 1px solid color-mix(in oklab, var(--border) 68%, transparent); background: color-mix(in oklab, var(--muted) 42%, transparent); color: var(--muted-foreground); font-size: var(--text-xs); line-height: 1.3; }
.aside-hints { display: inline-flex; align-items: center; gap: var(--space-3); }
.aside-dismiss-hint { display: inline-flex; align-items: center; gap: 4px; white-space: nowrap; }
.aside-dismiss-hint .ui-kbd { min-width: 17px; height: 17px; padding: 0 4px; font-size: var(--text-2xs); }
@media (hover: none) { .aside-dismiss-hint { display: none; } }
@media (prefers-reduced-motion: reduce) {
  .aside-card { animation: none; }
  .aside-question { transition: none; }
}
</style>
