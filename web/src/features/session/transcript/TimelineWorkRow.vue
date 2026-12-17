<script setup lang="ts">
import { computed, inject } from "vue"
import { ChevronRight } from "lucide-vue-next"
import { useI18n } from "vue-i18n"
import type { TranslationKey } from "../../../i18n"
import { formatElapsedSeconds, formatToolDuration, TIMELINE_NOW } from "./timeline-time"
import { editTotals, readPaths, thinkingTime, type ToolCategory, type WorkItem } from "./work"
import TimelineWorkItemView from "./TimelineWorkItem.vue"

/**
 * A work group reads as one summary line ("Thought for 12s · Read 3 files, ran 1 command +12 −3")
 * that opens into its steps, one per row on a line that joins their icons; a single step shows
 * on its own. While the group works, the folded line counts its thinking time and the step
 * under way shows beneath it: a thought as the lines it is writing, a tool call as its row.
 */
const props = defineProps<{
  items: WorkItem[]
  expanded: boolean
  itemExpanded: (item: WorkItem) => boolean
}>()
const emit = defineEmits<{ toggle: []; toggleItem: [item: WorkItem]; openImage: [src: string] }>()
const { t, locale } = useI18n()
const now = inject(TIMELINE_NOW, undefined)

const CATEGORY_KEYS = {
  read: "work.read",
  edit: "work.edit",
  command: "work.command",
  search: "work.search",
  web_search: "work.webSearch",
  web_fetch: "work.webFetch",
  terminal: "work.terminal",
  history: "work.history",
  pane: "work.pane",
  loop: "work.loop",
  delegate: "work.delegate",
  question: "work.question",
  unknown: "work.unknown",
} as const satisfies Record<ToolCategory, TranslationKey>
const CATEGORY_ORDER = Object.keys(CATEGORY_KEYS) as ToolCategory[]

/** English opens each clause with a capital ("Read 3 files"); Chinese has none to raise. */
function opening(text: string): string {
  return text.charAt(0).toLocaleUpperCase(locale.value) + text.slice(1)
}

const thinking = computed(() => thinkingTime(props.items, now?.value ?? 0))
const summary = computed(() => {
  let text = ""
  let previous: "thinking" | ToolCategory | undefined
  const current = thinking.value
  if (current.count > 0) {
    const duration = formatElapsedSeconds(current.running ? Math.floor(current.ms / 1000) * 1000 : current.ms, locale.value)
    text = !current.timed ? (current.running ? t("work.thinking") : t("work.thinkingSteps", { count: current.count }, current.count))
      : t(current.running ? "work.thinkingFor" : "work.thoughtFor", { duration })
    previous = "thinking"
  }
  const counts = new Map<ToolCategory, number>()
  for (const item of props.items) {
    if (item.kind === "tool") counts.set(item.category, (counts.get(item.category) ?? 0) + Math.max(1, readPaths(item.input).length))
  }
  for (const category of CATEGORY_ORDER) {
    const count = counts.get(category)
    if (count === undefined) continue
    const phrase = t(CATEGORY_KEYS[category], { count }, count)
    if (previous === undefined || previous === "thinking") text += (previous === undefined ? "" : t("work.separator")) + opening(phrase)
    else text += t("work.actionSeparator") + phrase
    previous = category
  }
  return text
})
/** Folded tool-only groups show the steps' total time, so a command or search reports what it cost. */
const toolDuration = computed(() => {
  if (thinking.value.count > 0 && thinking.value.timed) return ""
  let total = 0
  let found = false
  for (const item of props.items) {
    if (item.kind !== "tool") continue
    let duration = item.durationMs
    if (duration === undefined && item.status === "running" && item.startedAt !== undefined && now !== undefined) {
      duration = Math.max(0, now.value - item.startedAt)
    }
    if (duration === undefined) continue
    found = true
    total += Math.max(0, duration)
  }
  return found && total > 0 ? formatToolDuration(total, locale.value) : ""
})
/** The lines the group's edits and writes added and removed. */
const totals = computed(() => editTotals(props.items))
const failed = computed(() => props.items.filter((item) => item.kind === "tool" && item.status === "error").length)
const isRunning = (item: WorkItem): boolean => item.kind === "thinking" ? item.running : item.status === "running"
const running = computed(() => props.items.some(isRunning))
const runningTools = computed(() => props.items.filter((item) => item.kind === "tool" && item.status === "running").length)
/** Folded, a working group shows every step under way, so parallel calls stay visible. */
const liveItems = computed<WorkItem[]>(() => {
  if (props.expanded) return []
  return props.items.filter(isRunning)
})
/** Folded, up to two failed steps surface below the summary so a failure needs no extra click. */
const failedItems = computed<WorkItem[]>(() => {
  if (props.expanded) return []
  return props.items.filter((item) => item.kind === "tool" && item.status === "error").slice(0, 2)
})

function toggleLive(item: WorkItem): void {
  emit("toggle")
  if ((item.kind === "tool" || item.kind === "thinking") && !props.itemExpanded(item)) emit("toggleItem", item)
}
</script>

<template>
  <div class="timeline-work-row">
    <template v-if="items.length > 1">
      <button type="button" class="timeline-work-group-toggle" :class="{ 'is-running': running }" :aria-expanded="expanded" @click="emit('toggle')">
        <span class="timeline-work-group-summary">{{ summary }}</span>
        <span v-if="toolDuration" class="timeline-work-duration">{{ toolDuration }}</span>
        <span v-if="runningTools > 1" class="timeline-work-concurrent">{{ t("work.parallelRunning", { count: runningTools }, runningTools) }}</span>
        <template v-if="totals">
          <span class="timeline-work-stat" data-tone="success">+{{ totals.added }}</span>
          <span v-if="totals.removed" class="timeline-work-stat" data-tone="danger">−{{ totals.removed }}</span>
        </template>
        <span v-if="failed" class="timeline-work-failed">{{ t("work.failed", { count: failed }, failed) }}</span>
        <ChevronRight :size="14" class="timeline-work-chevron" :class="{ 'is-expanded': expanded }" aria-hidden="true" />
      </button>
      <template v-for="item in liveItems" :key="`live-${item.id}`">
        <div class="timeline-work-live">
          <TimelineWorkItemView :item="item" :expanded="false" live @toggle="toggleLive(item)" @open-image="emit('openImage', $event)" />
        </div>
      </template>
      <template v-for="item in failedItems" :key="`failed-${item.id}`">
        <div class="timeline-work-live">
          <TimelineWorkItemView :item="item" :expanded="itemExpanded(item)" @toggle="emit('toggleItem', item)" @open-image="emit('openImage', $event)" />
        </div>
      </template>
      <div v-if="expanded" class="timeline-work-group-content">
        <TimelineWorkItemView
          v-for="item in items"
          :key="item.id"
          :item="item"
          :expanded="itemExpanded(item)"
          @toggle="emit('toggleItem', item)"
          @open-image="emit('openImage', $event)"
        />
      </div>
    </template>
    <TimelineWorkItemView
      v-else-if="items[0]"
      :item="items[0]"
      :expanded="itemExpanded(items[0])"
      @toggle="emit('toggleItem', items[0])"
      @open-image="emit('openImage', $event)"
    />
  </div>
</template>
