<script setup lang="ts">
import { onActivated, onBeforeUnmount, onDeactivated, onMounted, ref } from "vue"
import { useI18n } from "vue-i18n"
import { Check, Copy, CornerDownLeft, LoaderCircle, MessageSquarePlus, RotateCcw, X } from "lucide-vue-next"
import { copyText } from "../../clipboard"
import ChatMarkdown from "../../components/ChatMarkdown.vue"
import { useDialogImeGuard } from "../../components/dialog-ime"

/**
 * The `/btw` answer above the composer: the question, then its answer. It
 * never enters the transcript; Escape or the close button dismisses it.
 */
const props = defineProps<{ id: number; question: string; answer?: string; error?: string }>()
const emit = defineEmits<{ close: []; promote: [text: string]; followUp: []; retry: [] }>()
const { t } = useI18n()
const ime = useDialogImeGuard()
const root = ref<HTMLElement>()
const expanded = ref(false)
const copied = ref(false)
let copyTimer: ReturnType<typeof setTimeout> | undefined
let unmounted = false

async function copyAnswer(): Promise<void> {
  if (props.answer === undefined) return
  try {
    await copyText(props.answer)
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
  if (event.key !== "Escape") return
  if (event.isComposing || event.keyCode === 229 || ime.composing.value || ime.recentlyComposing()) return
  if (root.value?.isConnected !== true) return
  if (document.querySelector("dialog[open]") !== null) return
  if (document.querySelector("details.session-menu[open], details.composer-popover[open]") !== null) return
  const target = event.target
  if (typeof Element !== "undefined" && target instanceof Element) {
    if (target.closest(".detail-panel, .app-sidebar, .history-search-popover, .file-outline-menu, .timeline-find, .terminal-search") !== null) return
    const pane = root.value.closest(".main-region, .split-region")
    const targetPane = target.closest(".main-region, .split-region")
    if (pane !== null && targetPane !== null && targetPane !== pane) return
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
      <button type="button" class="aside-question" :data-expanded="expanded ? '' : undefined" :aria-expanded="expanded" :title="props.question" @click="expanded = !expanded">{{ props.question }}</button>
      <div v-if="props.answer !== undefined" class="aside-actions" role="group" :aria-label="t('aside.actions')">
        <button type="button" class="ui-icon-button" data-variant="ghost" data-size="xs" :aria-label="t('aside.copy')" v-tooltip="t('aside.copy')" @click="copyAnswer">
          <Check v-if="copied" class="aside-copied" aria-hidden="true" /><Copy v-else aria-hidden="true" />
        </button>
        <button type="button" class="ui-icon-button" data-variant="ghost" data-size="xs" :aria-label="t('aside.promote')" v-tooltip="t('aside.promote')" @click="emit('promote', props.answer)">
          <CornerDownLeft aria-hidden="true" />
        </button>
        <button type="button" class="ui-icon-button" data-variant="ghost" data-size="xs" :aria-label="t('aside.followUp')" v-tooltip="t('aside.followUp')" @click="emit('followUp')">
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
        <p class="aside-error">{{ props.error }}</p>
        <button type="button" class="ui-button" data-variant="secondary" data-size="xs" @click="emit('retry')">
          <RotateCcw aria-hidden="true" />{{ t("aside.retry") }}
        </button>
      </div>
      <p v-else class="aside-pending"><LoaderCircle class="is-spinning" aria-hidden="true" />{{ t("aside.answering") }}</p>
    </div>
    <footer class="aside-footer" aria-hidden="true">
      <span class="aside-ephemeral">{{ t("aside.ephemeral") }}</span>
      <span class="aside-dismiss-hint"><kbd class="ui-kbd">Esc</kbd>{{ t("aside.close") }}</span>
    </footer>
  </section>
</template>

<style scoped>
.aside-card { overflow: hidden; border: 1px solid color-mix(in oklab, var(--primary) 24%, var(--border)); border-radius: var(--radius-lg); background: var(--card); box-shadow: var(--shadow-xs); font-size: var(--text-sm); animation: ui-rise-in var(--duration-popover) var(--ease-spring) both; }
.aside-header { display: flex; align-items: center; gap: var(--space-2); padding: var(--space-2) var(--space-2) 0 var(--space-3); }
.aside-tag { flex: none; font-family: var(--font-mono); }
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
.aside-dismiss-hint { display: inline-flex; align-items: center; gap: 4px; white-space: nowrap; }
.aside-dismiss-hint .ui-kbd { min-width: 17px; height: 17px; padding: 0 4px; font-size: var(--text-2xs); }
@media (hover: none) { .aside-dismiss-hint { display: none; } }
@media (prefers-reduced-motion: reduce) {
  .aside-card { animation: none; }
  .aside-question { transition: none; }
}
</style>
