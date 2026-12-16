<script setup lang="ts">
import { computed, nextTick, onBeforeUnmount, ref } from "vue"
import { useI18n } from "vue-i18n"
import { Pin, TableOfContents } from "lucide-vue-next"
import { moveInMenu } from "../../../components/menu-keys"
import { useSecretMask } from "../../../secret-mask"
import type { RailMarker } from "../../../timeline-markers"

const WIDTH = 300
const GAP = 8
const MARGIN = 8

/**
 * The transcript's contents (§4.17), over the message rail: the chapters the model marked and
 * the messages whose turns were pinned as chapters, oldest first, the one being read marked.
 * Choosing one jumps there, as its rail marker does. It opens to the left of the rail, where the
 * markers' cards open.
 */
const props = defineProps<{ entries: readonly RailMarker[]; current?: string }>()
const emit = defineEmits<{ jump: [marker: RailMarker] }>()
const { t } = useI18n()
const shown = useSecretMask()
const button = ref<HTMLButtonElement>()
const dialog = ref<HTMLDialogElement>()
const menu = ref<HTMLElement>()
const expanded = ref(false)
const frame = ref({ left: 0, top: 0 })
const width = ref(WIDTH)
const label = computed(() => t("timeline.contentsCount", { count: props.entries.length }, props.entries.length))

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
  element.showModal()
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

function onClosed(): void {
  if (typeof window !== "undefined") window.removeEventListener?.("resize", close)
  expanded.value = false
}

/** A click outside the list lands on the dialog's backdrop. */
function onClick(event: MouseEvent): void {
  const element = dialog.value
  if (!element || event.target !== element) return
  const box = typeof element.getBoundingClientRect === "function" ? element.getBoundingClientRect() : undefined
  if (box !== undefined && box.width > 0 && box.height > 0) {
    if (event.clientX < box.left || event.clientX > box.right || event.clientY < box.top || event.clientY > box.bottom) close()
    return
  }
  close()
}

function choose(marker: RailMarker): void {
  close()
  emit("jump", marker)
}

function onKey(event: KeyboardEvent): void {
  if (menu.value) moveInMenu(event, menu.value)
}

onBeforeUnmount(close)
</script>

<template>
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
    @close="onClosed"
    @click="onClick"
    @keydown="onKey"
  >
    <p class="timeline-contents-heading" aria-hidden="true">{{ t("timeline.contents") }}</p>
    <div ref="menu" class="timeline-contents-list" role="menu" :aria-label="t('timeline.contents')">
      <button
        v-for="entry in entries"
        :key="entry.key"
        type="button"
        role="menuitem"
        class="timeline-contents-item"
        :data-current="entry.key === current || undefined"
        :data-kind="entry.chapter ? 'chapter' : 'pinned'"
        :aria-current="entry.key === current ? 'location' : undefined"
        @click="choose(entry)"
      >
        <span class="timeline-contents-mark" aria-hidden="true"><Pin v-if="!entry.chapter" /></span>
        <span class="timeline-contents-text">
          <span class="timeline-contents-title">{{ shown(entry.prompt) }}</span>
          <span v-if="entry.chapter && entry.reply" class="timeline-contents-summary">{{ shown(entry.reply) }}</span>
          <span v-if="!entry.chapter" class="timeline-contents-summary">{{ t("timeline.pinnedChapter") }}</span>
        </span>
      </button>
    </div>
  </dialog>
</template>

<style scoped>
.timeline-contents-trigger { position: absolute; right: -2px; bottom: calc(100% + var(--space-3)); left: auto; }
.timeline-contents-trigger[aria-expanded="true"] { background: var(--hover); color: var(--foreground); }
.timeline-contents { position: fixed; max-width: calc(100vw - 16px); max-height: min(60vh, 480px); margin: 0; padding: var(--space-1); overflow-y: auto; }
.timeline-contents::backdrop { background: transparent; }
.timeline-contents-heading { margin: 0; padding: var(--space-2) var(--space-2) var(--space-1); color: var(--muted-foreground); font-size: var(--text-xs); font-weight: var(--weight-medium); }
.timeline-contents-list { display: grid; }
.timeline-contents-item { display: grid; grid-template-columns: 14px minmax(0, 1fr); align-items: start; gap: var(--space-2); width: 100%; padding: var(--space-2); border: 0; border-radius: var(--control-md-radius); background: transparent; color: var(--foreground); font: inherit; text-align: left; cursor: pointer; outline: none; transition: background-color var(--duration-hover) ease; }
.timeline-contents-item:is(:hover, :focus-visible) { background: var(--hover); }
/* The chapter mark is the rail's: a chapter's longer tick, a pinned message's pin; the one being read is colored. */
.timeline-contents-mark { display: flex; height: 1lh; align-items: center; color: var(--muted-foreground); font-size: var(--text-sm); }
.timeline-contents-item[data-kind="chapter"] .timeline-contents-mark::before { width: 12px; height: 2px; border-radius: 1px; background: currentcolor; content: ""; }
.timeline-contents-mark > svg { width: 12px; height: 12px; }
.timeline-contents-item[data-current] .timeline-contents-mark { color: var(--primary); }
.timeline-contents-text { display: grid; min-width: 0; gap: 2px; }
.timeline-contents-title { overflow: hidden; font-size: var(--text-sm); font-weight: var(--weight-medium); text-overflow: ellipsis; white-space: nowrap; }
.timeline-contents-item[data-kind="pinned"] .timeline-contents-title { font-weight: var(--weight-regular); }
.timeline-contents-summary { display: -webkit-box; overflow: hidden; color: var(--muted-foreground); font-size: var(--text-xs); -webkit-line-clamp: 2; -webkit-box-orient: vertical; }
</style>
