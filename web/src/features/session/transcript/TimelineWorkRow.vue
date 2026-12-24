<script setup lang="ts">
import { computed, inject, ref, watch } from "vue"
import { ChevronRight, FileText } from "lucide-vue-next"
import { useI18n } from "vue-i18n"
import type { TranslationKey } from "../../../i18n"
import { useFilesStore } from "../../../stores/files"
import { formatElapsedSeconds, formatToolDuration, TIMELINE_NOW } from "./timeline-time"
import { resolveToolDisplay } from "./tool-display"
import { editStats, editTotals, readPaths, thinkingTime, type ToolCategory, type WorkItem } from "./work"
import TimelineWorkItemView from "./TimelineWorkItem.vue"
import { workspacePath } from "../../panes/changes/session-changes"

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
  sessionId?: string
  cwd?: string
  filePane?: boolean
}>()
const emit = defineEmits<{ toggle: []; toggleItem: [item: WorkItem]; setItemsExpanded: [items: WorkItem[], value: boolean]; openImage: [src: string]; openFile: [path: string] }>()
const { t, locale } = useI18n()
const files = useFilesStore()
const now = inject(TIMELINE_NOW, undefined)
type WorkFilter = "all" | "edit" | "command" | "read" | "search" | "thinking" | "failed"
const FILTER_KEYS: Record<WorkFilter, TranslationKey> = {
  all: "work.filter.all",
  edit: "work.filter.edit",
  command: "work.filter.command",
  read: "work.filter.read",
  search: "work.filter.search",
  thinking: "work.filter.thinking",
  failed: "work.filter.failed",
}
const filter = ref<WorkFilter>("all")
const failedOnly = computed(() => filter.value === "failed")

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
const firstFailedName = computed(() => {
  const item = props.items.find((entry) => entry.kind === "tool" && entry.status === "error")
  if (item === undefined || item.kind !== "tool") return ""
  const display = resolveToolDisplay(item.name, item.input)
  return display.labelKey === "prompt.useTool" ? item.name : t(display.labelKey)
})
const bucketCounts = computed(() => {
  const counts = { edit: 0, command: 0, read: 0, search: 0, thinking: 0, failed: 0 }
  for (const item of props.items) {
    if (item.kind === "thinking") {
      counts.thinking++
      continue
    }
    if (item.category === "edit" || item.category === "command" || item.category === "read" || item.category === "search") counts[item.category]++
    if (item.status === "error") counts.failed++
  }
  return counts
})
const distinctBuckets = computed(() => {
  const counts = bucketCounts.value
  return [counts.edit, counts.command, counts.read, counts.search, counts.thinking].filter((count) => count > 0).length + (counts.failed > 0 ? 1 : 0)
})
const showFilters = computed(() => props.expanded && (filter.value !== "all" || (props.items.length >= 3 && distinctBuckets.value >= 2)))
const filterOptions = computed(() => {
  const counts = bucketCounts.value
  const options: Array<{ key: WorkFilter; count: number }> = [{ key: "all", count: props.items.length }]
  for (const key of ["edit", "command", "read", "search", "thinking"] as const) {
    if (counts[key] > 0) options.push({ key, count: counts[key] })
  }
  if (counts.failed > 0) options.push({ key: "failed", count: counts.failed })
  return options
})
watch([() => props.expanded, bucketCounts], ([open, counts]) => {
  if (!open) {
    filter.value = "all"
    return
  }
  if (filter.value === "failed" && counts.failed === 0) filter.value = "all"
  else if (filter.value !== "all" && filter.value !== "failed" && counts[filter.value] === 0) filter.value = "all"
})
function matchesFilter(item: WorkItem): boolean {
  switch (filter.value) {
    case "all": return true
    case "failed": return item.kind === "tool" && item.status === "error"
    case "thinking": return item.kind === "thinking"
    default: return item.kind === "tool" && item.category === filter.value
  }
}
const visibleItems = computed(() => props.items.filter(matchesFilter))
const allItemsExpanded = computed(() => visibleItems.value.length > 0 && visibleItems.value.every((item) => props.itemExpanded(item)))
function toggleAllItems(): void {
  emit("setItemsExpanded", visibleItems.value, !allItemsExpanded.value)
}
function jumpToFailed(): void {
  if (failed.value <= 0) return
  if (props.expanded && filter.value === "failed") {
    filter.value = "all"
    return
  }
  filter.value = "failed"
  if (!props.expanded) emit("toggle")
}
function setFilter(next: WorkFilter): void {
  filter.value = next
}
const isRunning = (item: WorkItem): boolean => item.kind === "thinking" ? item.running : item.status === "running"
const running = computed(() => props.items.some(isRunning))
const runningTools = computed(() => props.items.filter((item) => item.kind === "tool" && item.status === "running").length)
/** Folded, a working group shows the running tool steps under way, so parallel calls stay visible;
    a running thought already reads in the group line and is not repeated beneath it. */
const liveItems = computed<WorkItem[]>(() => {
  if (props.expanded) return []
  return props.items.filter((item) => item.kind === "tool" && item.status === "running")
})
/** Folded, up to two failed steps surface below the summary so a failure needs no extra click. */
const failedItems = computed<WorkItem[]>(() => {
  if (props.expanded) return []
  return props.items.filter((item) => item.kind === "tool" && item.status === "error").slice(0, 2)
})

type ChangedFile = { path: string; openPath: string; relativePath: string; name: string; added: number; removed: number }
/** Successfully completed edits and writes in this group, summed per file. */
const changedFiles = computed<ChangedFile[]>(() => {
  const found = new Map<string, { path: string; added: number; removed: number }>()
  for (const item of props.items) {
    if (item.kind !== "tool" || item.status !== "complete") continue
    const name = item.name.trim().toLowerCase()
    if (name !== "edit" && name !== "write") continue
    const declared = item.result?.filesWritten?.[0]
    const raw = typeof declared === "string" && declared !== "" ? declared : typeof item.input.path === "string" ? item.input.path : ""
    if (raw === "") continue
    const stats = editStats(item)
    const added = stats?.added ?? 0
    const removed = stats?.removed ?? 0
    const existing = found.get(raw)
    if (existing !== undefined) {
      existing.added += added
      existing.removed += removed
    } else {
      found.set(raw, { path: raw, added, removed })
    }
  }
  return [...found.values()].map((file) => {
    const relativePath = workspacePath(file.path, props.cwd).replace(/^\.\//, "")
    const base = props.cwd?.replace(/\/+$/, "")
    const openPath = file.path.startsWith("/") || file.path.startsWith("~/") || base === undefined || base === "" ? file.path : `${base}/${file.path.replace(/^\.\//, "")}`
    return { ...file, openPath, relativePath, name: relativePath.split("/").at(-1) ?? relativePath }
  })
})
const canOpenFiles = computed(() => props.sessionId !== undefined && props.filePane === true && files.readable(props.sessionId))
const filesExpanded = ref(false)
const shownFiles = computed(() => filesExpanded.value ? changedFiles.value : changedFiles.value.slice(0, 4))
const hiddenFiles = computed(() => Math.max(0, changedFiles.value.length - shownFiles.value.length))
watch(() => [props.expanded, changedFiles.value.length] as const, () => { filesExpanded.value = false })
function openChangedFile(file: ChangedFile): void {
  if (!canOpenFiles.value) return
  emit("openFile", file.openPath)
}

function toggleLive(item: WorkItem): void {
  emit("toggle")
  if ((item.kind === "tool" || item.kind === "thinking") && !props.itemExpanded(item)) emit("toggleItem", item)
}
</script>

<template>
  <div class="timeline-work-row">
    <template v-if="items.length > 1">
      <div class="timeline-work-group-head" :data-expanded="expanded || undefined">
        <button type="button" class="timeline-work-group-toggle" :class="{ 'is-running': running }" :aria-expanded="expanded" @click="emit('toggle')">
          <span class="timeline-work-group-summary">{{ summary }}</span>
          <span v-if="toolDuration" class="timeline-work-duration">{{ toolDuration }}</span>
          <span v-if="runningTools > 1" class="timeline-work-concurrent">{{ t("work.parallelRunning", { count: runningTools }, runningTools) }}</span>
          <template v-if="totals">
            <span class="timeline-work-stat" data-tone="success">+{{ totals.added }}</span>
            <span v-if="totals.removed" class="timeline-work-stat" data-tone="danger">−{{ totals.removed }}</span>
          </template>
          <ChevronRight :size="14" class="timeline-work-chevron" :class="{ 'is-expanded': expanded }" aria-hidden="true" />
        </button>
        <button v-if="failed" type="button" class="timeline-work-failed timeline-work-failed-btn" :aria-pressed="failedOnly" v-tooltip="t('work.failedOnly')" @click="jumpToFailed">
          <span v-if="firstFailedName" class="timeline-work-failed-name">{{ firstFailedName }}</span>
          {{ t("work.failed", { count: failed }, failed) }}
        </button>
      </div>
      <div v-if="!expanded && changedFiles.length > 0" class="timeline-work-files" role="group" :aria-label="t('work.changedFiles')">
        <template v-if="canOpenFiles">
          <button v-for="file in shownFiles" :key="file.path" type="button" class="timeline-work-file" :title="file.relativePath" @click="openChangedFile(file)">
            <FileText aria-hidden="true" />
            <span class="timeline-work-file-name">{{ file.name }}</span>
            <span v-if="file.added > 0" class="timeline-work-file-stat" data-tone="success">+{{ file.added }}</span>
            <span v-if="file.removed > 0" class="timeline-work-file-stat" data-tone="danger">−{{ file.removed }}</span>
          </button>
        </template>
        <template v-else>
          <span v-for="file in shownFiles" :key="file.path" class="timeline-work-file is-static" :title="file.relativePath">
            <FileText aria-hidden="true" />
            <span class="timeline-work-file-name">{{ file.name }}</span>
            <span v-if="file.added > 0" class="timeline-work-file-stat" data-tone="success">+{{ file.added }}</span>
            <span v-if="file.removed > 0" class="timeline-work-file-stat" data-tone="danger">−{{ file.removed }}</span>
          </span>
        </template>
        <button v-if="hiddenFiles > 0" type="button" class="timeline-work-file timeline-work-file-more" :aria-label="t('work.moreFiles', { count: hiddenFiles }, hiddenFiles)" :title="t('work.moreFiles', { count: hiddenFiles }, hiddenFiles)" @click="filesExpanded = true">+{{ hiddenFiles }}</button>
      </div>
      <div v-if="expanded && (showFilters || visibleItems.length >= 2)" class="timeline-work-group-bar">
        <div v-if="showFilters" class="timeline-work-filters" role="group" :aria-label="t('work.filterLabel')">
          <button v-for="option in filterOptions" :key="option.key" type="button" class="ui-chip" :aria-pressed="filter === option.key" @click="setFilter(option.key)">
            {{ t(FILTER_KEYS[option.key], { count: option.count }) }}
          </button>
        </div>
        <button v-if="visibleItems.length >= 2" type="button" class="ui-button" data-variant="ghost" data-size="xs" @click="toggleAllItems">{{ t(allItemsExpanded ? "work.collapseAll" : "work.expandAll") }}</button>
      </div>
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
          v-for="item in visibleItems"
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

<style scoped>
.timeline-work-group-head { display: flex; min-width: 0; align-items: center; gap: var(--space-1); }
.timeline-work-group-head > .timeline-work-group-toggle { flex: 1 1 auto; min-width: 0; width: auto; margin-left: 0; }
.timeline-work-failed-btn { display: inline-flex; height: 22px; flex: none; align-items: center; justify-content: center; gap: 4px; padding: 0 7px; border: 0; border-radius: var(--radius-pill); background: transparent; font: inherit; line-height: 1.2; white-space: nowrap; cursor: pointer; transition: background-color var(--duration-hover) ease, transform var(--duration-press) var(--ease-out); }
.timeline-work-failed-name { font-family: var(--font-mono); font-size: var(--text-xs); }
.timeline-work-failed-btn:hover { background: color-mix(in oklab, var(--danger) 12%, transparent); }
.timeline-work-failed-btn:active { transform: scale(.97); }
.timeline-work-failed-btn[aria-pressed="true"] { background: color-mix(in oklab, var(--danger) 18%, transparent); font-weight: var(--weight-medium); }
.timeline-work-failed-btn:focus-visible { outline: none; box-shadow: var(--focus-ring); }
.timeline-work-group-bar { display: flex; flex-wrap: wrap; align-items: center; justify-content: flex-end; gap: var(--space-1); padding: 0 var(--space-1); animation: ui-reveal-in var(--duration-fast) var(--ease-out) both; }
.timeline-work-filters { display: flex; flex-wrap: wrap; align-items: center; gap: var(--space-1); margin-right: auto; }
@media (prefers-reduced-motion: reduce) {
  .timeline-work-failed-btn { transition: none; }
  .timeline-work-failed-btn:active { transform: none; }
  .timeline-work-group-bar { animation: none; }
}
</style>
