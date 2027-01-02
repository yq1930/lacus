<script setup lang="ts">
import { computed, onActivated, onBeforeUnmount, onDeactivated, onMounted, ref } from "vue"
import { useI18n } from "vue-i18n"
import { CaseSensitive, ChevronDown, ChevronUp, LoaderCircle, Regex, Search, X } from "lucide-vue-next"
import { shortcutContext } from "../../../app/shortcuts"
import { useDialogImeGuard } from "../../../components/dialog-ime"
import type { FindScope } from "./timeline-find"

/**
 * The transcript's find bar (⌘F), over its top right corner: the search, where the current match
 * is among them, match case, previous and next, close. Enter and ⇧Enter or ⌘G and ⇧⌘G move between
 * the matches, Escape closes. A transcript that has not loaded its earlier history says so and loads it.
 */
const props = defineProps<{
  total: number
  /** The current match, from 0. */
  current: number
  capped: boolean
  /** The search has caught up with the query. */
  settled: boolean
  invalidRegex?: boolean
  older: boolean
  loadingOlder: boolean
}>()
const query = defineModel<string>("query", { required: true })
const matchCase = defineModel<boolean>("matchCase", { required: true })
const useRegex = defineModel<boolean>("useRegex", { default: false })
const scope = defineModel<FindScope>("scope", { required: true })
const emit = defineEmits<{ next: []; previous: []; close: []; loadOlder: [] }>()
const { t } = useI18n()
const ime = useDialogImeGuard()
const root = ref<HTMLElement>()
const input = ref<HTMLInputElement>()
const mac = shortcutContext().mac
const scopes = computed<Array<{ value: FindScope; label: string }>>(() => [
  { value: "all", label: t("find.scopeAll") },
  { value: "replies", label: t("find.scopeReplies") },
  { value: "tools", label: t("find.scopeTools") },
  { value: "mine", label: t("find.scopeMine") },
])

const searching = computed(() => query.value.trim() !== "")
const empty = computed(() => searching.value && (props.invalidRegex === true || (props.settled && props.total === 0)))
const count = computed(() => {
  if (!searching.value) return ""
  if (props.invalidRegex) return t("find.invalidRegex")
  if (props.total === 0) return props.settled ? t("find.none") : ""
  return t("find.count", { current: props.current + 1, total: props.capped ? `${props.total}+` : props.total })
})

function focus(): void {
  input.value?.focus()
  input.value?.select()
}
defineExpose({ focus })

function clearQuery(): void {
  query.value = ""
  input.value?.focus()
}

/** ⌘G / ⇧⌘G (Ctrl elsewhere) or F3 / ⇧F3: the next and previous match. */
function isStep(event: KeyboardEvent): boolean {
  if (event.key === "F3" && !event.metaKey && !event.ctrlKey && !event.altKey) return true
  return (mac ? event.metaKey && !event.ctrlKey : event.ctrlKey && !event.metaKey) && !event.altKey && event.key.toLowerCase() === "g"
}

function move(back: boolean): void {
  if (back) emit("previous")
  else emit("next")
}

function onKey(event: KeyboardEvent): void {
  if (ime.active(event)) {
    if (event.key === "Enter") event.preventDefault()
    return
  }
  if (event.key === "Enter" || isStep(event)) {
    event.preventDefault()
    move(event.shiftKey)
  }
}

/** Escape anywhere in the bar closes it here, so a focused button's key does not bubble to the shell and stop the run. */
function onBarKey(event: KeyboardEvent): void {
  if (ime.active(event)) {
    if (event.key === "Escape") {
      event.preventDefault()
      event.stopPropagation()
    }
    return
  }
  if (event.key !== "Escape") return
  event.preventDefault()
  event.stopPropagation()
  emit("close")
}

/**
 * ⌘G away from the bar still moves between this transcript's matches: typed anywhere in its pane,
 * the composer too, or with nothing focused while its pane is the one in use.
 */
function onWindowKey(event: KeyboardEvent): void {
  if (root.value?.isConnected !== true) return
  if (ime.active(event)) return
  if (event.defaultPrevented || !isStep(event)) return
  if (document.querySelector("dialog[open]") !== null) return
  const pane = root.value.closest(".main-region, .split-region") ?? root.value.closest(".timeline-shell")
  const focused = document.activeElement
  const idle = focused === null || focused === document.body
  if (idle ? !inUse(pane) : !pane?.contains(focused)) return
  event.preventDefault()
  move(event.shiftKey)
}

/** Side by side, the pane last pointed at or typed in; alone, the only one. */
function inUse(pane: Element | null): boolean {
  return pane === null || document.querySelector(".split-region") === null || pane.getAttribute("data-active") === "true"
}
let windowKeyAttached = false
function attachWindowKey(): void {
  if (windowKeyAttached) return
  windowKeyAttached = true
  window.addEventListener("keydown", onWindowKey)
}
function detachWindowKey(): void {
  if (!windowKeyAttached) return
  windowKeyAttached = false
  window.removeEventListener("keydown", onWindowKey)
}
onMounted(attachWindowKey)
onActivated(attachWindowKey)
onDeactivated(detachWindowKey)
onBeforeUnmount(detachWindowKey)
</script>

<template>
  <div ref="root" class="timeline-find" role="search" :aria-label="t('find.label')" :data-empty="empty || undefined" @keydown="onBarKey">
    <div class="timeline-find-row">
      <Search :size="14" class="timeline-find-icon" aria-hidden="true" />
      <input
        ref="input"
        v-model="query"
        class="timeline-find-input"
        type="text"
        :placeholder="t('find.placeholder')"
        :aria-label="t('find.label')"
        :aria-invalid="invalidRegex ? 'true' : undefined"
        autocomplete="off"
        autocapitalize="off"
        spellcheck="false"
        @compositionstart="ime.onCompositionStart"
        @compositionend="ime.onCompositionEnd"
        @blur="ime.composing.value = false"
        @keydown="onKey"
      >
      <button v-if="query !== ''" type="button" class="ui-icon-button timeline-find-clear" data-variant="ghost" data-size="xs" :aria-label="t('find.clear')" v-tooltip="t('find.clear')" @click="clearQuery">
        <X aria-hidden="true" />
      </button>
      <span class="timeline-find-count" aria-live="polite">{{ count }}</span>
      <button type="button" class="ui-icon-button" data-variant="ghost" data-size="xs" :aria-pressed="matchCase" :aria-label="t('find.matchCase')" v-tooltip="t('find.matchCase')" @click="matchCase = !matchCase; input?.focus()">
        <CaseSensitive aria-hidden="true" />
      </button>
      <button type="button" class="ui-icon-button" data-variant="ghost" data-size="xs" :aria-pressed="useRegex" :aria-label="t('find.regex')" v-tooltip="t('find.regex')" @click="useRegex = !useRegex; input?.focus()">
        <Regex aria-hidden="true" />
      </button>
      <button type="button" class="ui-icon-button" data-variant="ghost" data-size="xs" :disabled="total === 0" :aria-label="t('find.previous')" v-tooltip="{ text: t('find.previous'), keys: mac ? '⇧⌘G' : 'Shift+Ctrl+G' }" @click="emit('previous')">
        <ChevronUp aria-hidden="true" />
      </button>
      <button type="button" class="ui-icon-button" data-variant="ghost" data-size="xs" :disabled="total === 0" :aria-label="t('find.next')" v-tooltip="{ text: t('find.next'), keys: mac ? '⌘G' : 'Ctrl+G' }" @click="emit('next')">
        <ChevronDown aria-hidden="true" />
      </button>
      <button type="button" class="ui-icon-button" data-variant="ghost" data-size="xs" :aria-label="t('find.close')" v-tooltip="{ text: t('find.close'), keys: 'Esc' }" @click="emit('close')">
        <X aria-hidden="true" />
      </button>
    </div>
    <div class="timeline-find-scopes" role="group" :aria-label="t('find.scopeLabel')">
      <button v-for="item in scopes" :key="item.value" type="button" class="ui-chip timeline-find-scope" :aria-pressed="scope === item.value" @click="scope = item.value; input?.focus()">{{ item.label }}</button>
    </div>
    <p v-if="older && searching" class="timeline-find-older">
      <span>{{ t("find.olderHint") }}</span>
      <button type="button" class="timeline-find-load" :disabled="loadingOlder" @click="emit('loadOlder'); input?.focus()">
        <LoaderCircle v-if="loadingOlder" :size="12" class="is-spinning" aria-hidden="true" />{{ t(loadingOlder ? "timeline.loadingOlder" : "find.loadOlder") }}
      </button>
    </p>
  </div>
</template>

<style scoped>
.timeline-find { position: absolute; top: var(--space-2); right: calc(var(--space-4) + 6px); z-index: calc(var(--z-sticky) + 1); display: grid; width: min(380px, calc(100% - var(--space-8))); border: 1px solid var(--border); border-radius: var(--radius-lg); background: var(--card); box-shadow: var(--shadow-pop); font-size: var(--text-sm); animation: ui-reveal-in var(--duration-fast) var(--ease-spring) both; transition: border-color var(--duration-hover) ease; }
.timeline-find:focus-within { border-color: color-mix(in oklab, var(--ring) 60%, var(--border)); }
.timeline-find-row { display: flex; min-width: 0; align-items: center; gap: 2px; padding: 3px 4px 3px var(--space-3); }
.timeline-find-icon { flex: none; margin-right: var(--space-2); color: var(--muted-foreground); }
.timeline-find-input { min-width: 0; flex: 1; height: var(--control-sm); padding: 0; border: 0; background: transparent; color: var(--foreground); font: inherit; outline: none; }
.timeline-find-input::placeholder { color: var(--muted-foreground); }
.timeline-find-clear { flex: none; color: var(--muted-foreground); }
.timeline-find-scopes { display: flex; flex-wrap: wrap; align-items: center; gap: 4px; padding: var(--space-1) var(--space-3) var(--space-2); border-top: 1px solid var(--border); }
.timeline-find-scope { height: 22px; padding: 0 8px; font-size: var(--text-2xs); }
.timeline-find-count { flex: none; margin-inline: var(--space-1) var(--space-1); color: var(--muted-foreground); font-size: var(--text-xs); font-variant-numeric: tabular-nums; white-space: nowrap; }
.timeline-find[data-empty] .timeline-find-count { color: var(--danger); }
.timeline-find .ui-icon-button[aria-pressed="true"] { background: var(--primary-soft); color: var(--primary-ink); }
.timeline-find-older { display: flex; flex-wrap: wrap; align-items: center; gap: var(--space-1) var(--space-2); margin: 0; padding: var(--space-1) var(--space-3) var(--space-2); border-top: 1px solid var(--border); color: var(--muted-foreground); font-size: var(--text-xs); }
.timeline-find-load { display: inline-flex; align-items: center; gap: var(--space-1); padding: 0; border: 0; background: none; color: var(--primary-ink); font: inherit; line-height: 1.2; cursor: pointer; }
.timeline-find-load:hover:not(:disabled) { text-decoration: underline; }
.timeline-find-load:disabled { color: var(--muted-foreground); cursor: default; }
@media (prefers-reduced-motion: reduce) {
  .timeline-find { animation: none; transition: none; }
}
</style>
