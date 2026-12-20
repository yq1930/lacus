<script setup lang="ts">
import { onActivated, onBeforeUnmount, onDeactivated, onMounted, ref } from "vue"
import { useI18n } from "vue-i18n"
import { LoaderCircle, X } from "lucide-vue-next"
import ChatMarkdown from "../../components/ChatMarkdown.vue"

/**
 * The `/btw` answer above the composer: the question, then its answer. It
 * never enters the transcript; Escape or the close button dismisses it.
 */
const props = defineProps<{ id: number; question: string; answer?: string; error?: string }>()
const emit = defineEmits<{ close: [] }>()
const { t } = useI18n()
const root = ref<HTMLElement>()

// Capture phase: the composer's own Escape stops the run, and this one only dismisses.
// An open menu, and a field with an Escape of its own (editing a sent or queued
// message, the find bar, the composer's mention or command list), take it first.
function onKeydown(event: KeyboardEvent): void {
  if (event.key !== "Escape" || event.isComposing || event.keyCode === 229) return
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
onBeforeUnmount(detach)
</script>

<template>
  <section ref="root" class="aside-card" :aria-label="t('aside.title')" aria-live="polite">
    <header class="aside-header">
      <span class="aside-tag">/btw</span>
      <span class="aside-question">{{ props.question }}</span>
      <button type="button" class="ui-icon-button aside-close" data-variant="close" data-size="sm" :aria-label="t('aside.close')" @click="emit('close')">
        <X :size="14" aria-hidden="true" />
      </button>
    </header>
    <div class="aside-body">
      <ChatMarkdown v-if="props.answer !== undefined" :content="props.answer" :final="true" :message-id="`aside-${props.id}`" />
      <p v-else-if="props.error !== undefined" class="aside-error">{{ props.error }}</p>
      <p v-else class="aside-pending"><LoaderCircle :size="14" class="is-spinning" aria-hidden="true" />{{ t("aside.answering") }}</p>
    </div>
  </section>
</template>

<style scoped>
.aside-card { border: 1px solid var(--border); border-radius: var(--radius-lg); background: var(--card); font-size: var(--text-sm); }
.aside-header { display: flex; align-items: center; gap: var(--space-2); padding: var(--space-2) var(--space-2) 0 var(--space-3); }
.aside-tag { flex: none; color: var(--muted-foreground); font-family: var(--font-mono); font-size: var(--text-xs); }
.aside-question { min-width: 0; flex: 1; overflow: hidden; font-weight: var(--weight-medium); text-overflow: ellipsis; white-space: nowrap; }
.aside-close { flex: none; }
.aside-body { max-height: 40vh; padding: var(--space-1) var(--space-3) var(--space-3); overflow-y: auto; }
.aside-pending { display: flex; align-items: center; gap: var(--space-2); margin: 0; color: var(--muted-foreground); }
.aside-error { margin: 0; color: var(--danger); overflow-wrap: anywhere; }
</style>
