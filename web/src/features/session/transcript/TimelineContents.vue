<script setup lang="ts">
import { computed, nextTick, onBeforeUnmount, onDeactivated, ref } from "vue"
import { useI18n } from "vue-i18n"
import { CircleAlert, CircleX, FileDiff, Pin, Search, Sparkles, TableOfContents } from "lucide-vue-next"
import { useDialogImeGuard } from "../../../components/dialog-ime"
import { moveInMenu } from "../../../components/menu-keys"
import { useSecretMask } from "../../../secret-mask"
import type { RailMarker } from "../../../timeline-markers"
import { formatUsd } from "../composer/usage-format"

const WIDTH = 300
const GAP = 8
const MARGIN = 8

/**
 * The transcript's contents (§4.17), over the message rail: every turn, the chapters the model
 * marked and the messages whose turns were pinned as chapters, oldest first, the one being read
 * marked. The filter narrows to turns, chapters or failed turns; a long history also filters by
 * words. Choosing one jumps there, as its rail marker does. It opens to the left of the rail,
 * where the markers' cards open.
 */
const props = defineProps<{ entries: readonly RailMarker[]; pinned?: readonly number[]; current?: string }>()
const emit = defineEmits<{ jump: [marker: RailMarker] }>()
const { t, locale } = useI18n()
const ime = useDialogImeGuard()
const shown = useSecretMask()
const button = ref<HTMLButtonElement>()
const dialog = ref<HTMLDialogElement>()
const menu = ref<HTMLElement>()
const expanded = ref(false)
const frame = ref({ left: 0, top: 0 })
const width = ref(WIDTH)
type ContentsMode = "turns" | "chapters" | "errors" | "files"
const mode = ref<ContentsMode>("turns")
const query = ref("")
const label = computed(() => t("timeline.contents"))
const pinnedSet = computed(() => new Set(props.pinned ?? []))
const turns = computed(() => props.entries.filter((entry) => entry.chapter !== true))
const chapters = computed(() => props.entries.filter((entry) => entry.chapter === true || pinnedSet.value.has(entry.sequence)))
const errors = computed(() => turns.value.filter((entry) => entry.hasError === true))
function fileCountOf(entry: RailMarker): number {
  return entry.fileCount ?? entry.editedFiles ?? 0
}
const files = computed(() => turns.value.filter((entry) => fileCountOf(entry) > 0))
function outlineCost(entry: RailMarker): string | undefined {
  return entry.cost === undefined || entry.cost <= 0 ? undefined : formatUsd(entry.cost, locale.value)
}
const latestError = computed(() => errors.value.at(-1))
const modes = computed(() => [
  { value: "turns" as const, label: t("timeline.outlineTurns") },
  ...(chapters.value.length > 0 ? [{ value: "chapters" as const, label: t("timeline.outlineChapters") }] : []),
  ...(files.value.length > 0 ? [{ value: "files" as const, label: t("timeline.outlineFiles") }] : []),
  ...(errors.value.length > 0 ? [{ value: "errors" as const, label: t("timeline.outlineErrors") }] : []),
])
const activeMode = computed<ContentsMode>(() => modes.value.some((entry) => entry.value === mode.value) ? mode.value : "turns")
const turnNumbers = computed(() => {
  const numbers = new Map<string, number>()
  turns.value.forEach((entry, index) => numbers.set(entry.key, index + 1))
  return numbers
})
const baseEntries = computed(() => activeMode.value === "chapters" ? chapters.value : activeMode.value === "errors" ? errors.value : activeMode.value === "files" ? files.value : turns.value)
const queryText = computed(() => query.value.trim().toLocaleLowerCase())
const shownEntries = computed(() => {
  const wanted = queryText.value
  if (wanted === "") return baseEntries.value
  const mask = shown.value
  return baseEntries.value.filter((entry) => [entry.prompt, entry.reply].some((value) => value !== undefined && mask(value).toLocaleLowerCase().includes(wanted)))
})
const showQuickFilter = computed(() => turns.value.length >= 8)
const currentTurn = computed(() => {
  if (props.current === undefined) return undefined
  let turn: string | undefined
  for (const entry of props.entries) {
    if (entry.chapter !== true) turn = entry.key
    if (entry.key === props.current) break
  }
  return turn
})
const turnProgress = computed(() => {
  const total = turns.value.length
  if (total < 2) return undefined
  const key = currentTurn.value
  if (key === undefined) return undefined
  const index = turns.value.findIndex((entry) => entry.key === key)
  return index === -1 ? undefined : { current: index + 1, total }
})
const currentChapter = computed(() => {
  if (props.current === undefined) return undefined
  let chapter: string | undefined
  for (const entry of props.entries) {
    if (entry.chapter === true || pinnedSet.value.has(entry.sequence)) chapter = entry.key
    if (entry.key === props.current) break
  }
  return chapter
})
const activeKey = computed(() => activeMode.value === "chapters" ? currentChapter.value : currentTurn.value)

function kindOf(entry: RailMarker): "chapter" | "pinned" | "turn" {
  if (entry.chapter === true) return "chapter"
  if (pinnedSet.value.has(entry.sequence)) return "pinned"
  return "turn"
}

async function open(): Promise<void> {
  const element = dialog.value
  const anchor = button.value?.getBoundingClientRect()
  if (!element || !anchor) return
  const viewportWidth = typeof window !== "undefined" && typeof window.innerWidth === "number" && window.innerWidth > 0 ? window.innerWidth : WIDTH + 2 * MARGIN
  width.value = Math.max(0, Math.min(WIDTH, viewportWidth - 2 * MARGIN))
  const maxLeft = Math.max(MARGIN, viewportWidth - width.value - MARGIN)
  const preferredLeft = anchor.left - GAP - width.value
  const left = preferredLeft >= MARGIN ? preferredLeft : Math.min(anchor.right + GAP, maxLeft)
  frame.value = { left: Math.max(MARGIN, Math.min(left, maxLeft)), top: anchor.top }
  mode.value = "turns"
  query.value = ""
  ime.composing.value = false
  if (!element.open) element.showModal()
  expanded.value = true
  if (typeof window !== "undefined") window.addEventListener?.("resize", close)
  await nextTick()
  const viewportHeight = typeof window !== "undefined" && typeof window.innerHeight === "number" ? window.innerHeight : 0
  if (viewportHeight > 0) frame.value.top = Math.max(MARGIN, Math.min(frame.value.top, Math.max(MARGIN, viewportHeight - (element.offsetHeight || 0) - MARGIN)))
  const items = typeof menu.value?.querySelectorAll === "function" ? [...menu.value.querySelectorAll<HTMLButtonElement>('[role="menuitem"]')] : []
  const current = items.find((item) => item.dataset.current !== undefined) ?? items[0]
  current?.scrollIntoView?.({ block: "nearest" })
  current?.focus()
}

function close(): void {
  if (typeof window !== "undefined") window.removeEventListener?.("resize", close)
  dialog.value?.close()
}

defineExpose({ open, close })

function onClosed(): void {
  if (typeof window !== "undefined") window.removeEventListener?.("resize", close)
  ime.composing.value = false
  expanded.value = false
}

/** A click outside the list lands on the dialog's backdrop. */
function onClick(event: MouseEvent): void {
  event.stopPropagation?.()
  const element = dialog.value
  if (!element || event.target !== element) return
  const box = typeof element.getBoundingClientRect === "function" ? element.getBoundingClientRect() : undefined
  if (box !== undefined && box.width > 0 && box.height > 0) {
    if (event.clientX < box.left || event.clientX > box.right || event.clientY < box.top || event.clientY > box.bottom) {
      event.preventDefault?.()
      close()
    }
    return
  }
  event.preventDefault?.()
  close()
}

function choose(marker: RailMarker): void {
  close()
  emit("jump", marker)
}

function onKey(event: KeyboardEvent): void {
  if (event.defaultPrevented || ime.active(event)) return
  if (event.target instanceof HTMLInputElement) return
  if (menu.value) moveInMenu(event, menu.value)
}

function onFilterKeydown(event: KeyboardEvent): void {
  if (ime.active(event)) {
    if (event.key === "Enter" || event.key === "Escape") {
      event.preventDefault()
      event.stopPropagation()
    }
    return
  }
  if (event.key === "ArrowDown") {
    const first = menu.value?.querySelector<HTMLButtonElement>('[role="menuitem"]')
    if (first) {
      event.preventDefault()
      event.stopPropagation()
      first.focus()
    }
    return
  }
  if (event.key === "Enter") {
    const first = shownEntries.value[0]
    if (first !== undefined) {
      event.preventDefault()
      event.stopPropagation()
      choose(first)
    }
    return
  }
  if (event.key !== "Escape") return
  event.preventDefault()
  event.stopPropagation()
  if (query.value !== "") query.value = ""
  else close()
}

onBeforeUnmount(close)
onDeactivated(close)
</script>

<template>
  <span v-if="turnProgress" class="timeline-turn-progress" :title="t('timeline.turnProgress', { current: turnProgress.current, total: turnProgress.total })">{{ turnProgress.current }} / {{ turnProgress.total }}</span>
  <button
    ref="button"
    type="button"
    class="ui-icon-button timeline-contents-trigger"
    data-variant="ghost"
    data-size="xs"
    :aria-label="label"
    aria-haspopup="dialog"
    :aria-expanded="expanded"
    v-tooltip="label"
    @click.stop="open"
  >
    <TableOfContents aria-hidden="true" />
  </button>
  <dialog
    ref="dialog"
    class="timeline-contents ui-popover"
    :style="{ left: `${frame.left}px`, top: `${frame.top}px`, width: `${width}px` }"
    :aria-label="t('timeline.contents')"
    @cancel="ime.cancel($event, close)"
    @compositionstart="ime.onCompositionStart"
    @compositionend="ime.onCompositionEnd"
    @close="onClosed"
    @click.stop="onClick"
    @contextmenu.prevent.stop="$event.target === dialog && close()"
    @keydown="onKey"
  >
    <div class="timeline-contents-controls">
      <p class="timeline-contents-heading" aria-hidden="true">{{ t("timeline.contents") }}</p>
      <div class="ui-segmented timeline-contents-filter" role="group" :aria-label="t('timeline.contents')">
        <button v-for="item in modes" :key="item.value" type="button" :aria-pressed="activeMode === item.value" @click="mode = item.value"><span class="timeline-contents-filter-label">{{ item.label }}</span></button>
      </div>
      <div v-if="showQuickFilter" class="ui-field-wrap timeline-contents-search">
        <Search aria-hidden="true" />
        <input v-model="query" class="ui-field" data-size="xs" type="search" :placeholder="t('timeline.outlineFilter')" :aria-label="t('timeline.outlineFilter')" @compositionstart="ime.onCompositionStart" @compositionend="ime.onCompositionEnd" @blur="ime.composing.value = false" @keydown="onFilterKeydown">
      </div>
    </div>
    <div v-if="latestError !== undefined" class="timeline-contents-error-bar">
      <button type="button" class="timeline-contents-error-pill" :aria-label="t('timeline.outlineErrorSummary', { count: errors.length }, errors.length)" v-tooltip="t('timeline.outlineErrorSummary', { count: errors.length }, errors.length)" @click="choose(latestError)">
        <CircleAlert aria-hidden="true" />
        <span>{{ t("timeline.outlineErrorSummary", { count: errors.length }, errors.length) }}</span>
      </button>
    </div>
    <div ref="menu" class="timeline-contents-list" role="menu" :aria-label="t('timeline.contents')">
      <p v-if="shownEntries.length === 0" class="timeline-contents-empty" role="status">{{ t("timeline.outlineEmpty") }}</p>
      <button
        v-for="entry in shownEntries"
        :key="entry.key"
        type="button"
        role="menuitem"
        class="timeline-contents-item"
        :data-current="entry.key === activeKey || undefined"
        :data-kind="kindOf(entry)"
        :aria-current="entry.key === activeKey ? 'location' : undefined"
        @click="choose(entry)"
      >
        <span class="timeline-contents-mark" aria-hidden="true">
          <span v-if="kindOf(entry) === 'turn'" class="timeline-contents-number">#{{ turnNumbers.get(entry.key) ?? "" }}</span>
          <Pin v-else-if="kindOf(entry) === 'pinned'" />
        </span>
        <span class="timeline-contents-text">
          <span class="timeline-contents-title">{{ shown(entry.prompt) }}</span>
          <span v-if="entry.reply" class="timeline-contents-summary">{{ shown(entry.reply) }}</span>
          <span v-else-if="kindOf(entry) === 'pinned'" class="timeline-contents-summary">{{ t("timeline.pinnedChapter") }}</span>
          <span v-if="activeMode !== 'chapters' && (entry.hasError === true || fileCountOf(entry) > 0 || (entry.auditCount ?? 0) > 0 || outlineCost(entry) !== undefined)" class="timeline-contents-badges">
            <span v-if="outlineCost(entry) !== undefined" class="ui-badge timeline-contents-cost" data-size="sm" data-mono :title="t('timeline.outlineCost')">{{ outlineCost(entry) }}</span>
            <span v-if="fileCountOf(entry) > 0" class="ui-badge" data-size="sm" data-tone="info" data-mono :title="t('timeline.outlineEdited', { count: fileCountOf(entry) }, fileCountOf(entry))">
              <FileDiff aria-hidden="true" />{{ fileCountOf(entry) }}
            </span>
            <span v-if="(entry.auditCount ?? 0) > 0" class="ui-badge" data-size="sm" data-tone="primary" data-mono :title="t('timeline.outlineAudits', { count: entry.auditCount ?? 0 }, entry.auditCount ?? 0)">
              <Sparkles aria-hidden="true" />{{ entry.auditCount }}
            </span>
            <span v-if="entry.hasError === true" class="ui-badge" data-size="sm" data-tone="danger" :title="t('timeline.outlineHasError')" :aria-label="t('timeline.outlineHasError')">
              <CircleX aria-hidden="true" />
            </span>
          </span>
        </span>
      </button>
    </div>
  </dialog>
</template>

<style scoped>
.timeline-contents-trigger { position: absolute; right: -2px; bottom: calc(100% + var(--space-3)); left: auto; }
.timeline-turn-progress { position: absolute; right: -2px; bottom: calc(100% + var(--space-3) + 28px); display: inline-flex; height: 20px; align-items: center; justify-content: center; padding: 0 6px; border: 1px solid var(--border); border-radius: var(--radius-pill); background: var(--card); color: var(--muted-foreground); font-family: var(--font-mono); font-size: var(--text-2xs); font-variant-numeric: tabular-nums; line-height: 1.15; white-space: nowrap; pointer-events: none; }
.timeline-contents-trigger[aria-expanded="true"] { background: var(--hover); color: var(--foreground); }
.timeline-contents { position: fixed; max-width: calc(100vw - 16px); max-height: min(60vh, 480px); margin: 0; padding: var(--space-1); overflow-y: auto; transform-origin: top right; --popover-enter-x: 6px; --popover-enter-y: 0; }
.timeline-contents::backdrop { background: transparent; }
.timeline-contents-controls { display: grid; gap: var(--space-1); padding: var(--space-2) var(--space-2) var(--space-1); }
.timeline-contents-heading { margin: 0; color: var(--muted-foreground); font-size: var(--text-xs); font-weight: var(--weight-medium); }
.timeline-contents-filter { width: 100%; height: var(--control-sm); padding: 2px; border-radius: var(--control-sm-radius); }
.timeline-contents-filter > button { min-width: 0; flex: 1; height: 22px; padding: 0 var(--space-2); border-radius: var(--control-xs-radius); font-size: var(--text-xs); }
.timeline-contents-filter-label { min-width: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.timeline-contents-search { width: 100%; }
.timeline-contents-error-bar { padding: 0 var(--space-2) var(--space-1); }
.timeline-contents-error-pill { display: inline-flex; width: 100%; min-width: 0; align-items: center; gap: var(--space-2); padding: 4px 10px; border: 1px solid color-mix(in oklab, var(--danger) 32%, var(--border)); border-radius: var(--radius-pill); background: var(--danger-soft); color: color-mix(in oklab, var(--danger) 80%, var(--foreground)); font: inherit; font-size: var(--text-xs); font-weight: var(--weight-medium); line-height: 1.25; text-align: left; cursor: pointer; transition: border-color var(--duration-hover) ease, background-color var(--duration-hover) ease; }
.timeline-contents-error-pill:hover { border-color: color-mix(in oklab, var(--danger) 48%, var(--border)); background: color-mix(in oklab, var(--danger) 14%, var(--card)); }
.timeline-contents-error-pill:focus-visible { outline: none; box-shadow: var(--focus-ring); }
.timeline-contents-error-pill > svg { width: 12px; height: 12px; flex: none; }
.timeline-contents-error-pill > span { min-width: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.timeline-contents-empty { margin: 0; padding: var(--space-3) var(--space-2); color: var(--muted-foreground); font-size: var(--text-xs); }
.timeline-contents-list { display: grid; }
.timeline-contents-item { display: grid; grid-template-columns: 22px minmax(0, 1fr); align-items: start; gap: var(--space-2); width: 100%; padding: var(--space-2); border: 0; border-radius: var(--control-md-radius); background: transparent; color: var(--foreground); font: inherit; text-align: left; cursor: pointer; outline: none; transition: background-color var(--duration-hover) ease; }
.timeline-contents-item:is(:hover, :focus-visible) { background: var(--hover); }
/* The chapter mark is the rail's: a chapter's longer tick, a pinned message's pin; the one being read is colored. */
.timeline-contents-mark { display: flex; height: 1lh; align-items: center; color: var(--muted-foreground); font-size: var(--text-sm); }
.timeline-contents-item[data-kind="chapter"] .timeline-contents-mark::before { width: 12px; height: 2px; border-radius: 1px; background: currentcolor; content: ""; }
.timeline-contents-mark > svg { width: 12px; height: 12px; }
.timeline-contents-number { font-family: var(--font-mono); font-size: var(--text-2xs); font-variant-numeric: tabular-nums; }
.timeline-contents-item[data-current] .timeline-contents-mark { color: var(--primary-ink); }
.timeline-contents-text { display: grid; min-width: 0; gap: 2px; }
.timeline-contents-title { overflow: hidden; font-size: var(--text-sm); font-weight: var(--weight-medium); text-overflow: ellipsis; white-space: nowrap; }
.timeline-contents-item[data-kind="pinned"] .timeline-contents-title { font-weight: var(--weight-regular); }
.timeline-contents-summary { display: -webkit-box; overflow: hidden; color: var(--muted-foreground); font-size: var(--text-xs); -webkit-line-clamp: 2; -webkit-box-orient: vertical; }
.timeline-contents-badges { display: inline-flex; align-items: center; gap: var(--space-1); margin-top: 2px; }
.timeline-contents-badges .ui-badge { min-width: 18px; height: 18px; gap: 2px; padding: 0 5px; font-size: var(--text-2xs); }
.timeline-contents-badges .ui-badge > svg { width: 10px; height: 10px; flex: none; }
.timeline-contents-cost { color: var(--muted-foreground); font-family: var(--font-mono); font-variant-numeric: tabular-nums; }
@media (prefers-reduced-motion: reduce) {
  .timeline-contents-item, .timeline-contents-error-pill { transition: none; }
}
</style>
