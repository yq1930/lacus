<script setup lang="ts">
import { computed, ref, watch } from "vue"
import { useI18n } from "vue-i18n"
import { Copy, GitBranch, MessageSquarePlus, Search } from "lucide-vue-next"
import { copyText } from "../../../clipboard"
import { maskSecrets } from "../../../secret-mask"
import type { LineView } from "../../../lines"
import { useChatStore } from "../../../stores/chat"
import { usePanesStore } from "../../../stores/panes"
import { usePreferencesStore } from "../../../stores/preferences"
import { useToastStore } from "../../../stores/toast"
import { useUiStore } from "../../../stores/ui"
import { latestAssistantReply, lineName, lineStateLabel, lineStateTone, previewLine, shortId } from "./line-state"

const props = defineProps<{ sessionId: string }>()
const { t } = useI18n()
const chat = useChatStore()
const ui = useUiStore()
const panes = usePanesStore()
const preferences = usePreferencesStore()
const toast = useToastStore()

const view = computed(() => chat.views[props.sessionId])
const lines = computed(() => view.value?.lines ?? [])
const hasLines = computed(() => lines.value.some((line) => line.id !== "main"))
const branchCount = computed(() => lines.value.filter((line) => line.id !== "main").length)
const showSearch = computed(() => branchCount.value >= 4)
const search = ref("")
type LineFilter = "all" | "active" | "ended"
const filter = ref<LineFilter>("all")
const isActive = (line: LineView): boolean => line.id !== "main" && (line.state.kind === "working" || line.state.kind === "waiting")
const isEnded = (line: LineView): boolean => line.id !== "main" && !isActive(line)
const statusCounts = computed(() => {
  const counts = { active: 0, ended: 0 }
  for (const line of lines.value) {
    if (line.id === "main") continue
    if (isActive(line)) counts.active++
    else counts.ended++
  }
  return counts
})
watch(statusCounts, (counts) => {
  if (filter.value === "active" && counts.active === 0) filter.value = "all"
  else if (filter.value === "ended" && counts.ended === 0) filter.value = "all"
})
const replyTexts = computed(() => new Map(lines.value.map((line) => {
  const rows = view.value?.branches[line.id]?.rows ?? (line.id === "main" ? view.value?.rows ?? [] : [])
  const raw = latestAssistantReply(rows)
  return [line.id, preferences.maskSecrets ? maskSecrets(raw) : raw] as const
})))
const replyPreviews = computed(() => new Map(lines.value.map((line) => [line.id, previewLine(replyTexts.value.get(line.id) ?? "")] as const)))
const visibleLines = computed(() => {
  const needle = search.value.trim().toLocaleLowerCase()
  return lines.value.filter((line) => {
    if (filter.value !== "all" && line.id !== "main" && (filter.value === "active" ? !isActive(line) : !isEnded(line))) return false
    if (needle === "") return true
    const haystack = `${lineName(t, line, line.id)}\n${previewFor(line)}\n${line.id}\n${lineStateLabel(t, line.state)}`.toLocaleLowerCase()
    return haystack.includes(needle)
  })
})
watch(showSearch, (show) => { if (!show) search.value = "" })
watch(() => props.sessionId, () => { search.value = "" })
function replyFor(line: LineView): string {
  return replyTexts.value.get(line.id) ?? ""
}
function previewFor(line: LineView): string {
  return replyPreviews.value.get(line.id) ?? ""
}
async function copyReply(line: LineView): Promise<void> {
  const text = replyFor(line)
  if (text === "") return
  try {
    await copyText(text)
    toast.push({ tone: "success", title: t("lines.replyCopied") })
  } catch {
    toast.push({ tone: "danger", title: t("chat.copyFailed") })
  }
}
function insertReply(line: LineView): void {
  const text = replyFor(line)
  if (text !== "") ui.requestComposerInsert(props.sessionId, text)
}

function open(line: LineView): void {
  if (line.id === "main" || line.state.kind === "creation-failed") return
  chat.ensureLine(props.sessionId, line.id)
  panes.openLine(props.sessionId, line.id)
}

function canEnd(line: LineView): boolean {
  return line.id !== "main" && (line.state.kind === "working" || line.state.kind === "waiting")
}

function awaitingApproval(line: LineView): boolean {
  return view.value?.approvals.some((request) => request.branchId === line.id) === true
}

function tone(line: LineView): "primary" | "warning" | "danger" | undefined {
  return awaitingApproval(line) ? "warning" : lineStateTone(line.state)
}

function end(line: LineView): void {
  ui.requestEndLine({ sessionId: props.sessionId, branchId: line.id, purpose: lineName(t, line, line.id) })
}

function cut(line: LineView): string {
  return line.cut === null ? "" : t("lines.afterMessage", { count: line.cut.messages })
}

function parent(line: LineView): string {
  if (line.parentId === null) return ""
  const found = lines.value.find((candidate) => candidate.id === line.parentId)
  return found === undefined ? shortId(line.parentId) : lineName(t, found, line.parentId)
}
</script>

<template>
  <div class="lines-tree">
    <div v-if="!hasLines" class="lines-empty">
      <span class="lines-empty-icon" aria-hidden="true"><GitBranch :size="28" /></span>
      <strong>{{ t("lines.emptyTitle") }}</strong>
      <p>{{ t("lines.emptyHint") }}</p>
    </div>

    <template v-else>
    <header class="lines-summary">
      <div class="lines-status-summary" role="group" :aria-label="t('lines.statusSummary')">
        <span class="ui-badge" data-size="sm" data-tone="primary">{{ t("lines.summary.active", { count: statusCounts.active }) }}</span>
        <span class="ui-badge" data-size="sm">{{ t("lines.summary.ended", { count: statusCounts.ended }) }}</span>
      </div>
      <div class="ui-segmented lines-filter" role="group" :aria-label="t('lines.filter')">
        <button type="button" :aria-pressed="filter === 'all'" @click="filter = 'all'">{{ t("lines.filterAll") }}</button>
        <button type="button" :aria-pressed="filter === 'active'" @click="filter = 'active'">{{ t("lines.filterActive") }}</button>
        <button type="button" :aria-pressed="filter === 'ended'" @click="filter = 'ended'">{{ t("lines.filterEnded") }}</button>
      </div>
    </header>
    <div v-if="showSearch" class="ui-field-wrap lines-search">
      <Search aria-hidden="true" />
      <input v-model="search" class="ui-field" data-size="sm" type="search" spellcheck="false" :placeholder="t('lines.searchPlaceholder')" :aria-label="t('lines.searchPlaceholder')">
    </div>
    <p v-if="visibleLines.length === 0 && search.trim() !== ''" class="lines-search-empty" role="status">{{ t("lines.noMatches") }}</p>
    <ol class="lines-list" :aria-label="t('lines.title')">
      <li
        v-for="line in visibleLines"
        :key="line.id"
        class="lines-row"
        :data-depth="line.depth"
        :style="{ '--depth': String(line.depth) }"
        :data-active="line.id !== 'main' && panes.activeLine[sessionId] === line.id"
      >
        <template v-if="line.id === 'main'">
          <span class="lines-state" :data-tone="tone(line)" aria-hidden="true" />
          <span class="lines-text">
            <span class="lines-name">{{ t("lines.main") }}</span>
            <span class="lines-meta">{{ t("lines.mainHint") }}</span>
            <span v-if="previewFor(line)" class="lines-preview" :title="previewFor(line)">{{ previewFor(line) }}</span>
          </span>
        </template>
        <template v-else>
          <button type="button" class="lines-open" :aria-label="t('lines.openLine', { name: lineName(t, line, line.id) })" :disabled="line.state.kind === 'creation-failed'" @click="open(line)">
            <span class="lines-state" :data-tone="tone(line)" aria-hidden="true" />
            <span class="lines-text">
              <span class="lines-name">{{ lineName(t, line, line.id) }}</span>
              <span class="lines-meta">
                <span v-if="line.cut !== null">{{ cut(line) }} · </span>
                <span class="lines-id">{{ shortId(line.id) }}</span>
                <span v-if="line.parentId !== 'main'"> · {{ t("lines.from", { name: parent(line) }) }}</span>
                <span> · {{ lineStateLabel(t, line.state) }}</span>
              </span>
              <span v-if="previewFor(line)" class="lines-preview" :title="previewFor(line)">{{ previewFor(line) }}</span>
            </span>
          </button>
          <span v-if="awaitingApproval(line)" class="lines-approval-wrap">
            <button type="button" class="ui-badge lines-approval" data-tone="warning" data-size="sm" :aria-label="t('lines.needsApproval')" @click.stop="open(line)">{{ t("lines.needsApproval") }}</button>
          </span>
          <span v-if="previewFor(line)" class="lines-reply-actions">
            <button type="button" class="ui-icon-button" data-variant="ghost" data-size="xs" :aria-label="t('lines.copyLatestReply')" v-tooltip="t('lines.copyLatestReply')" @click.stop="copyReply(line)"><Copy aria-hidden="true" /></button>
            <button type="button" class="ui-icon-button" data-variant="ghost" data-size="xs" :aria-label="t('lines.insertLatestReply')" v-tooltip="t('lines.insertLatestReply')" @click.stop="insertReply(line)"><MessageSquarePlus aria-hidden="true" /></button>
          </span>
          <button v-if="canEnd(line)" type="button" class="ui-button lines-end" data-variant="ghost" data-size="xs" :aria-label="t('lines.endLine', { name: lineName(t, line, line.id) })" @click="end(line)">
            {{ t("lines.end") }}
          </button>
        </template>
      </li>
    </ol>
    </template>
  </div>
</template>

<style scoped>
.lines-tree { min-height: 0; flex: 1; overflow-y: auto; padding: var(--space-2); }
.lines-summary { display: flex; flex: none; flex-wrap: wrap; align-items: center; gap: var(--space-2); margin-bottom: var(--space-2); color: var(--muted-foreground); font-size: var(--text-xs); font-variant-numeric: tabular-nums; }
.lines-status-summary { display: flex; flex-wrap: wrap; align-items: center; gap: var(--space-1); margin-right: auto; }
.lines-filter { flex: none; }
.lines-search { flex: none; margin-bottom: var(--space-2); }
.lines-search .ui-field { padding-left: 30px; font-size: var(--text-xs); }
.lines-search > svg { width: 14px; height: 14px; left: 9px; }
.lines-search-empty { margin: 0; padding: var(--space-4) var(--space-3); color: var(--muted-foreground); font-size: var(--text-xs); text-align: center; }
.lines-list { display: flex; min-width: 0; flex-direction: column; gap: 1px; margin: 0; padding: 0; list-style: none; }
.lines-row { display: flex; min-width: 0; align-items: flex-start; gap: var(--space-1); padding-left: calc(var(--space-2) + var(--depth, 0) * 16px); border-radius: var(--control-sm-radius); }
.lines-row[data-active="true"] { background: var(--hover); }
.lines-state { width: 7px; height: 7px; flex: none; margin: calc(var(--space-2) + 5px) var(--space-1) 0; border-radius: 50%; background: var(--muted-foreground); }
.lines-state[data-tone="primary"] { background: var(--primary); }
.lines-state[data-tone="warning"] { background: var(--warning); }
.lines-state[data-tone="danger"] { background: var(--danger); }
.lines-open { display: flex; min-width: 0; flex: 1; align-items: flex-start; gap: var(--space-2); padding: var(--space-2) var(--space-1); border: 0; border-radius: var(--control-sm-radius); background: transparent; color: inherit; font: inherit; text-align: left; cursor: pointer; transition: background-color var(--duration-hover) ease; }
.lines-text { display: grid; min-width: 0; flex: 1; gap: 1px; text-align: left; }
.lines-open:hover:not(:disabled) { background: var(--hover); }
.lines-open:disabled { cursor: default; opacity: .7; }
.lines-name { min-width: 0; overflow: hidden; color: var(--foreground); font-size: var(--text-md); font-weight: var(--weight-ui); text-overflow: ellipsis; white-space: nowrap; }
.lines-meta { min-width: 0; overflow: hidden; color: var(--muted-foreground); font-family: var(--font-mono); font-size: var(--text-xs); text-overflow: ellipsis; white-space: nowrap; }
.lines-preview { min-width: 0; overflow: hidden; color: var(--fg-2); font-size: var(--text-xs); text-overflow: ellipsis; white-space: nowrap; }
.lines-id { color: var(--fg-2); }
.lines-end { flex: none; opacity: 0; transition: opacity var(--duration-hover) ease; }
.lines-row:hover .lines-end, .lines-row:focus-within .lines-end { opacity: 1; }
.lines-reply-actions { display: inline-flex; flex: none; align-items: center; gap: 1px; opacity: 0; transition: opacity var(--duration-hover) ease; }
.lines-row:hover .lines-reply-actions, .lines-row:focus-within .lines-reply-actions { opacity: 1; }
.lines-approval-wrap { display: inline-flex; flex: none; align-items: center; margin-top: var(--space-2); }
.lines-approval { height: 20px; justify-content: center; padding: 0 8px; border: 0; font: inherit; font-size: var(--text-xs); line-height: 1.15; cursor: pointer; transition: transform var(--duration-press) var(--ease-out); }
.lines-approval:active { transform: scale(.96); }
.lines-approval:focus-visible { box-shadow: var(--focus-ring); outline: none; }
@media (hover: none) { .lines-end, .lines-reply-actions { opacity: 1; } }
@media (prefers-reduced-motion: reduce) {
  .lines-open, .lines-end, .lines-reply-actions, .lines-approval { transition: none; }
  .lines-approval:active { transform: none; }
}
.lines-empty { display: flex; min-height: 100%; flex-direction: column; align-items: center; justify-content: center; gap: var(--space-2); padding: var(--space-6) var(--space-4); text-align: center; }
.lines-empty-icon { display: grid; width: 44px; height: 44px; place-items: center; border-radius: var(--radius-xl); background: var(--muted); color: var(--primary); }
.lines-empty strong { color: var(--foreground); font-size: var(--text-sm); font-weight: var(--weight-medium); }
.lines-empty p { max-width: 260px; margin: 0; color: var(--muted-foreground); font-size: var(--text-xs); line-height: var(--leading-normal); }
</style>
