<script setup lang="ts">
import { computed, inject, ref, watch } from "vue"
import { ChevronRight, Ellipsis, FileDiff, FileText } from "lucide-vue-next"
import { useI18n } from "vue-i18n"
import type { TranslationKey } from "../../../i18n"
import { useFilesStore } from "../../../stores/files"
import { formatElapsedSeconds, formatToolDuration, TIMELINE_NOW } from "./timeline-time"
import { fileChangeKind, fileChangePath, resolveToolDisplay } from "./tool-display"
import { editStats, editTotals, readPaths, thinkingTime, type ToolCategory, type WorkItem } from "./work"
import TimelineWorkItemView from "./TimelineWorkItem.vue"
import { workspacePath } from "../../panes/changes/session-changes"

/**
 * A work group unifies consecutive thinking + tool steps into one Claude Code–style
 * timeline block: while the turn runs it streams a live rolling window (active thought
 * prose, recent & running tool calls with real targets, plus an inline disclosure for
 * earlier steps); once finished it auto-folds into one compact summary line unless the
 * user pinned it open.
 */
const props = defineProps<{
  items: WorkItem[]
  /** `true`: user expanded all steps; `false`: user folded; `undefined`: auto (live feed while active, 1-line once done). */
  expanded?: boolean
  /** True when this group sits at the active frontier of an in-progress turn. */
  activeTurn?: boolean
  itemExpanded: (item: WorkItem) => boolean
  /** Work item ID that must remain visible even when beyond the progressive render window or filtered out. */
  revealItemId?: string
  /** Monotonic trigger incremented on each new reveal so repeated jumps to the same item can clear a manual filter. */
  revealNonce?: number
  sessionId?: string
  cwd?: string
  filePane?: boolean
}>()
const emit = defineEmits<{ toggle: []; expand: []; toggleItem: [item: WorkItem]; setItemsExpanded: [items: WorkItem[], value: boolean]; openImage: [src: string]; openFile: [path: string]; openChanges: [] }>()
const LIVE_WINDOW_MAX = 5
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

function buildSummary(items: readonly WorkItem[]): string {
  let text = ""
  let previous: "thinking" | ToolCategory | undefined
  const current = thinkingTime(items, now?.value ?? 0)
  if (current.count > 0) {
    const duration = formatElapsedSeconds(current.running ? Math.floor(current.ms / 1000) * 1000 : current.ms, locale.value)
    text = !current.timed ? (current.running ? t("work.thinking") : t("work.thinkingSteps", { count: current.count }, current.count))
      : t(current.running ? "work.thinkingFor" : "work.thoughtFor", { duration })
    previous = "thinking"
  }
  const counts = new Map<ToolCategory, number>()
  for (const item of items) {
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
}

const thinking = computed(() => thinkingTime(props.items, now?.value ?? 0))
const summary = computed(() => buildSummary(props.items))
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
const isExpandedAll = computed(() => props.expanded === true)
const isRunning = (item: WorkItem): boolean => item.kind === "thinking" ? item.running : item.status === "running"
const running = computed(() => props.items.some(isRunning))
const isLiveGroup = computed(() => running.value || props.activeTurn === true)
const isLiveFeed = computed(() => !isExpandedAll.value && isLiveGroup.value && props.expanded !== false)
const isHeaderOpen = computed(() => isExpandedAll.value || isLiveFeed.value)
const runningTools = computed(() => props.items.filter((item) => item.kind === "tool" && item.status === "running").length)
const doneItems = computed(() => props.items.filter((item) => !isRunning(item)).length)
const stepBadge = computed(() => {
  const total = props.items.length
  if (total <= 1) return ""
  if (running.value) return `${doneItems.value}/${total}`
  return total >= 4 ? t("timeline.liveSteps", { count: total }, total) : ""
})

const showFilters = computed(() => isExpandedAll.value && (filter.value !== "all" || (props.items.length >= 3 && distinctBuckets.value >= 2)))
const filterOptions = computed(() => {
  const counts = bucketCounts.value
  const options: Array<{ key: WorkFilter; count: number }> = [{ key: "all", count: props.items.length }]
  for (const key of ["edit", "command", "read", "search", "thinking"] as const) {
    if (counts[key] > 0) options.push({ key, count: counts[key] })
  }
  if (counts.failed > 0) options.push({ key: "failed", count: counts.failed })
  return options
})
watch([isExpandedAll, bucketCounts], ([open, counts]) => {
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
const INITIAL_WORK_ITEMS = 60
const WORK_ITEMS_STEP = 80
const workLimit = ref(INITIAL_WORK_ITEMS)
function ensureRevealedItemVisible(resetFilter: boolean): void {
  const targetId = props.revealItemId
  if (targetId === undefined || !isExpandedAll.value) return
  const rawIdx = props.items.findIndex((item) => item.id === targetId)
  if (rawIdx === -1) return
  if (resetFilter && filter.value !== "all" && !matchesFilter(props.items[rawIdx]!)) {
    filter.value = "all"
  }
  const visibleIdx = visibleItems.value.findIndex((item) => item.id === targetId)
  if (visibleIdx >= workLimit.value) {
    workLimit.value = visibleIdx + 1
  }
}
watch(isExpandedAll, (open, before) => {
  workLimit.value = INITIAL_WORK_ITEMS
  if (open && before !== true) ensureRevealedItemVisible(true)
})
watch(filter, () => {
  workLimit.value = INITIAL_WORK_ITEMS
  ensureRevealedItemVisible(false)
})
watch([() => props.revealItemId, () => props.revealNonce], () => {
  ensureRevealedItemVisible(true)
}, { immediate: true })
watch(() => props.items, () => {
  ensureRevealedItemVisible(false)
})
const renderedItems = computed(() => visibleItems.value.length <= workLimit.value ? visibleItems.value : visibleItems.value.slice(0, workLimit.value))
const hiddenWorkItems = computed(() => Math.max(0, visibleItems.value.length - renderedItems.value.length))
function showMoreWorkItems(): void {
  workLimit.value += WORK_ITEMS_STEP
}
function showAllWorkItems(): void {
  workLimit.value = visibleItems.value.length
}
const allItemsExpanded = computed(() => renderedItems.value.length > 0 && renderedItems.value.every((item) => props.itemExpanded(item)))
function toggleAllItems(): void {
  emit("setItemsExpanded", renderedItems.value, !allItemsExpanded.value)
}
function jumpToFailed(): void {
  if (failed.value <= 0) return
  if (isExpandedAll.value && filter.value === "failed") {
    filter.value = "all"
    return
  }
  filter.value = "failed"
  if (!isExpandedAll.value) emit("expand")
}
function setFilter(next: WorkFilter): void {
  filter.value = next
}

/** Rolling live window shown while a multi-step turn runs: keeps active steps, latest thought, recent context, and failures visible in chronological order. */
const liveWindow = computed<{ items: WorkItem[]; earlier: WorkItem[] }>(() => {
  if (!isLiveFeed.value) return { items: [], earlier: [] }
  const total = props.items.length
  if (total <= LIVE_WINDOW_MAX) return { items: [...props.items], earlier: [] }
  const picked = new Set<number>()
  for (let index = 0; index < total; index++) {
    if (isRunning(props.items[index]!)) picked.add(index)
  }
  for (let index = total - 1; index >= 0; index--) {
    if (props.items[index]!.kind === "thinking") {
      picked.add(index)
      break
    }
  }
  let addedErrors = 0
  for (let index = total - 1; index >= 0 && addedErrors < 2; index--) {
    const item = props.items[index]!
    if (item.kind === "tool" && item.status === "error") {
      picked.add(index)
      addedErrors++
    }
  }
  for (let index = total - 1; index >= 0 && picked.size < LIVE_WINDOW_MAX; index--) {
    picked.add(index)
  }
  const items: WorkItem[] = []
  const earlier: WorkItem[] = []
  for (let index = 0; index < total; index++) {
    if (picked.has(index)) items.push(props.items[index]!)
    else earlier.push(props.items[index]!)
  }
  return { items, earlier }
})
const earlierSummary = computed(() => liveWindow.value.earlier.length === 0 ? "" : buildSummary(liveWindow.value.earlier))

/** Manually folded while still running: keep currently running tools reachable beneath the header. */
const liveItems = computed<WorkItem[]>(() => {
  if (isHeaderOpen.value) return []
  return props.items.filter((item) => item.kind === "tool" && item.status === "running")
})
/** Folded, up to two failed steps surface below the summary so a failure needs no extra click. */
const failedItems = computed<WorkItem[]>(() => {
  if (isHeaderOpen.value) return []
  return props.items.filter((item) => item.kind === "tool" && item.status === "error").slice(0, 2)
})

type ChangedFile = { path: string; openPath: string; relativePath: string; name: string; added: number; removed: number }
/** Successfully completed edits and writes in this group, summed per file. */
const changedFiles = computed<ChangedFile[]>(() => {
  const found = new Map<string, { path: string; added: number; removed: number }>()
  for (const item of props.items) {
    if (item.kind !== "tool" || item.status !== "complete") continue
    if (fileChangeKind(item.name) === undefined) continue
    const declared = item.result?.filesWritten?.[0]
    const raw = typeof declared === "string" && declared !== "" ? declared : fileChangePath(item.input) ?? ""
    if (raw === "") continue
    const relativePath = workspacePath(raw, props.cwd).replace(/^(?:\.\/)+/, "")
    const stats = editStats(item)
    if (stats === undefined && typeof item.input.content !== "string" && item.result?.diff === undefined) continue
    const added = stats?.added ?? 0
    const removed = stats?.removed ?? 0
    const existing = found.get(relativePath)
    if (existing !== undefined) {
      existing.added += added
      existing.removed += removed
    } else {
      found.set(relativePath, { path: raw, added, removed })
    }
  }
  return [...found.values()].map((file) => {
    const relativePath = workspacePath(file.path, props.cwd).replace(/^(?:\.\/)+/, "")
    const base = props.cwd?.replace(/\/+$/, "")
    const openPath = file.path.startsWith("/") || file.path.startsWith("~/") || /^[A-Za-z]:[\\/]/.test(file.path) || base === undefined || base === "" ? file.path : `${base}/${file.path.replace(/^(?:\.\/)+/, "")}`
    return { ...file, openPath, relativePath, name: relativePath.split("/").at(-1) ?? relativePath }
  })
})
const canOpenFiles = computed(() => props.sessionId !== undefined && props.filePane === true && files.readable(props.sessionId))
const filesExpanded = ref(false)
const shownFiles = computed(() => filesExpanded.value ? changedFiles.value : changedFiles.value.slice(0, 4))
const hiddenFiles = computed(() => Math.max(0, changedFiles.value.length - shownFiles.value.length))
watch([() => isExpandedAll.value, () => changedFiles.value.length], () => { filesExpanded.value = false })
function openChangedFile(file: ChangedFile): void {
  if (!canOpenFiles.value) return
  emit("openFile", file.openPath)
}

function toggleLive(item: WorkItem): void {
  emit("expand")
  if ((item.kind === "tool" || item.kind === "thinking") && !props.itemExpanded(item)) emit("toggleItem", item)
}
</script>

<template>
  <div class="timeline-work-row">
    <template v-if="items.length > 1">
      <div class="timeline-work-group-head" :data-expanded="isExpandedAll || undefined" :data-live="isLiveFeed || undefined">
        <button type="button" class="timeline-work-group-toggle" :class="{ 'is-running': isLiveGroup }" :aria-expanded="isHeaderOpen" v-tooltip="t(isHeaderOpen ? 'work.collapseSteps' : 'work.expandSteps')" @click="emit('toggle')">
          <span class="timeline-work-group-summary">{{ summary }}</span>
          <span v-if="stepBadge" class="timeline-work-steps" :class="{ 'is-live': running }">{{ stepBadge }}</span>
          <span v-if="toolDuration" class="timeline-work-duration">{{ toolDuration }}</span>
          <span v-if="runningTools > 1" class="timeline-work-concurrent">{{ t("work.parallelRunning", { count: runningTools }, runningTools) }}</span>
          <template v-if="totals">
            <span class="timeline-work-stat" data-tone="success">+{{ totals.added }}</span>
            <span v-if="totals.removed" class="timeline-work-stat" data-tone="danger">−{{ totals.removed }}</span>
          </template>
          <ChevronRight :size="14" class="timeline-work-chevron" :class="{ 'is-expanded': isHeaderOpen }" aria-hidden="true" />
        </button>
        <button v-if="failed" type="button" class="timeline-work-failed timeline-work-failed-btn" :aria-pressed="failedOnly" v-tooltip="t('work.failedOnly')" @click="jumpToFailed">
          <span v-if="firstFailedName" class="timeline-work-failed-name">{{ firstFailedName }}</span>
          {{ t("work.failed", { count: failed }, failed) }}
        </button>
      </div>
      <div v-if="!isExpandedAll && changedFiles.length > 0" class="timeline-work-files" role="group" :aria-label="t('work.changedFiles')">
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
        <button v-if="filePane" type="button" class="timeline-work-file timeline-work-file-changes" @click="emit('openChanges')">
          <FileDiff aria-hidden="true" />
          <span>{{ t("work.viewChanges") }}</span>
        </button>
      </div>
      <div v-if="isExpandedAll && (showFilters || visibleItems.length >= 2)" class="timeline-work-group-bar">
        <div v-if="showFilters" class="timeline-work-filters" role="group" :aria-label="t('work.filterLabel')">
          <button v-for="option in filterOptions" :key="option.key" type="button" class="ui-chip" :aria-pressed="filter === option.key" @click="setFilter(option.key)">
            {{ t(FILTER_KEYS[option.key], { count: option.count }) }}
          </button>
        </div>
        <button v-if="visibleItems.length >= 2" type="button" class="ui-button" data-variant="ghost" data-size="xs" @click="toggleAllItems">{{ t(allItemsExpanded ? "work.collapseAll" : "work.expandAll") }}</button>
      </div>
      <div v-if="isLiveFeed" class="timeline-work-group-content is-live">
        <div v-if="liveWindow.earlier.length > 0" class="timeline-work-earlier-row">
          <button type="button" class="timeline-work-earlier" @click="emit('expand')">
            <Ellipsis :size="14" class="timeline-work-icon" aria-hidden="true" />
            <span class="timeline-work-earlier-label">
              <span>{{ t("work.earlierSteps", { count: liveWindow.earlier.length }, liveWindow.earlier.length) }}</span>
              <template v-if="earlierSummary">
                <span class="thinking-card-sep" aria-hidden="true">·</span>
                <span class="timeline-work-earlier-summary">{{ earlierSummary }}</span>
              </template>
            </span>
            <span class="timeline-work-earlier-action">{{ t("work.showAllSteps") }}</span>
            <ChevronRight :size="13" class="timeline-work-chevron" aria-hidden="true" />
          </button>
        </div>
        <TimelineWorkItemView
          v-for="item in liveWindow.items"
          :key="item.id"
          :item="item"
          :expanded="itemExpanded(item)"
          in-group
          @toggle="emit('toggleItem', item)"
          @open-image="emit('openImage', $event)"
        />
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
      <div v-if="isExpandedAll" class="timeline-work-group-content">
        <TimelineWorkItemView
          v-for="item in renderedItems"
          :key="item.id"
          :item="item"
          :expanded="itemExpanded(item)"
          in-group
          @toggle="emit('toggleItem', item)"
          @open-image="emit('openImage', $event)"
        />
        <div v-if="hiddenWorkItems > 0" class="timeline-work-more-bar">
          <span class="timeline-work-more-hint">{{ t("work.hiddenSteps", { count: hiddenWorkItems }, hiddenWorkItems) }}</span>
          <button v-if="hiddenWorkItems > WORK_ITEMS_STEP" type="button" class="ui-button" data-variant="ghost" data-size="xs" @click="showMoreWorkItems">
            {{ t("work.showMoreSteps", { count: WORK_ITEMS_STEP }) }}
          </button>
          <button type="button" class="ui-button" data-variant="ghost" data-size="xs" @click="showAllWorkItems">
            {{ t("work.showAllSteps") }}
          </button>
        </div>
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
.timeline-work-steps { flex: none; padding: 0 5px; border-radius: var(--radius-pill); background: var(--muted); color: var(--muted-foreground); font-family: var(--font-mono); font-size: var(--text-2xs); font-variant-numeric: tabular-nums; line-height: 1.5; }
.timeline-work-steps.is-live { background: var(--primary-soft); color: var(--primary-ink); }
.timeline-work-file-changes { color: var(--primary-ink); }
.timeline-work-failed-btn { display: inline-flex; height: 22px; flex: none; align-items: center; justify-content: center; gap: 4px; padding: 0 7px; border: 0; border-radius: var(--radius-pill); background: transparent; font: inherit; line-height: 1.2; white-space: nowrap; cursor: pointer; transition: background-color var(--duration-hover) ease, transform var(--duration-press) var(--ease-out); }
.timeline-work-failed-name { font-family: var(--font-mono); font-size: var(--text-xs); }
.timeline-work-failed-btn:hover { background: color-mix(in oklab, var(--danger) 12%, transparent); }
.timeline-work-failed-btn:active { transform: scale(.97); }
.timeline-work-failed-btn[aria-pressed="true"] { background: color-mix(in oklab, var(--danger) 18%, transparent); font-weight: var(--weight-medium); }
.timeline-work-failed-btn:focus-visible { outline: none; box-shadow: var(--focus-ring); }
.timeline-work-group-bar { display: flex; flex-wrap: wrap; align-items: center; justify-content: flex-end; gap: var(--space-1); padding: 0 var(--space-1); animation: ui-reveal-in var(--duration-fast) var(--ease-out) both; }
.timeline-work-filters { display: flex; flex-wrap: wrap; align-items: center; gap: var(--space-1); margin-right: auto; }
.timeline-work-more-bar { display: flex; flex-wrap: wrap; align-items: center; gap: var(--space-1) var(--space-2); margin-top: var(--space-1); padding: var(--space-1) var(--space-2); border-top: 1px dashed var(--border); font-size: var(--text-xs); }
.timeline-work-more-hint { margin-right: auto; color: var(--muted-foreground); font-variant-numeric: tabular-nums; }
@media (prefers-reduced-motion: reduce) {
  .timeline-work-failed-btn { transition: none; }
  .timeline-work-failed-btn:active { transform: none; }
  .timeline-work-group-bar { animation: none; }
}
</style>
