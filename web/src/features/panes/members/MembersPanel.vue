<script setup lang="ts">
import { computed, onActivated, onBeforeUnmount, onDeactivated, onMounted, ref, watch } from "vue"
import { useI18n } from "vue-i18n"
import { Ban, CircleCheck, CircleX, Copy, GitBranch, LoaderCircle, MessageSquarePlus, Search, Square } from "lucide-vue-next"
import { copyText } from "../../../clipboard"
import { useChatStore, type SessionMember } from "../../../stores/chat"
import { useConnectionStore } from "../../../stores/connection"
import { useModelsStore } from "../../../stores/models"
import { usePanesStore } from "../../../stores/panes"
import { useToastStore } from "../../../stores/toast"
import { useUiStore } from "../../../stores/ui"
import { formatElapsedSeconds } from "../../session/transcript/timeline-time"
import { formatTokens, formatUsd } from "../../session/composer/usage-format"
import { reportCost } from "../../stats/stats"
import MemberConversation from "./MemberConversation.vue"
import { memberStatus, memberTask } from "./member-state"
import { useMemberStop } from "./stop-members"

/** The work a Session handed to team members: unfinished first, each opening the member's own transcript; while some work, a stop for them all. */
const props = defineProps<{ sessionId: string }>()
const { t, locale } = useI18n()
const chat = useChatStore()
const connection = useConnectionStore()
const models = useModelsStore()
const panes = usePanesStore()
const toast = useToastStore()
const ui = useUiStore()

const members = computed(() => chat.views[props.sessionId]?.members ?? [])
type MemberFilter = "all" | "running" | "failed"
const filter = ref<MemberFilter>("all")
const search = ref("")
const showSearch = computed(() => members.value.length >= 4)
const statusCounts = computed(() => {
  const counts = { running: 0, completed: 0, failed: 0 }
  for (const member of members.value) {
    const status = memberStatus(member)
    if (status === "running") counts.running++
    else if (status === "completed") counts.completed++
    else if (status === "failed") counts.failed++
  }
  return counts
})
const distinctStates = computed(() => new Set(members.value.map(memberStatus)).size)
const showFilter = computed(() => members.value.length >= 3 && distinctStates.value >= 2)
const filteredMembers = computed(() => {
  const needle = search.value.trim().toLocaleLowerCase()
  return members.value.filter((member) => {
    if (filter.value !== "all" && memberStatus(member) !== filter.value) return false
    if (needle === "") return true
    const haystack = `${memberTask(member)}\n${summaryOf(member)}\n${activities.value.get(member.requestId) ?? ""}`.toLocaleLowerCase()
    return haystack.includes(needle)
  })
})
watch([showFilter, statusCounts], ([show, counts]) => {
  if (!show) filter.value = "all"
  else if (filter.value === "running" && counts.running === 0) filter.value = "all"
  else if (filter.value === "failed" && counts.failed === 0) filter.value = "all"
})
watch(showSearch, (show) => { if (!show) search.value = "" })
const { working, stoppable, stopping, stoppingIds, stopAll, stopOne } = useMemberStop(() => props.sessionId)
const openedMembers = new Set<string>()
function openMemberActivity(memberSessionId: string): void {
  const existing = chat.views[memberSessionId]
  if (existing !== undefined && existing.status !== "failed") return
  if (existing !== undefined) openedMembers.delete(memberSessionId)
  if (openedMembers.has(memberSessionId)) return
  openedMembers.add(memberSessionId)
  try {
    chat.open(memberSessionId)
  } catch {
    openedMembers.delete(memberSessionId)
  }
}

function openWorkingMembers(): void {
  for (const member of working.value) {
    if (member.sessionId !== undefined) openMemberActivity(member.sessionId)
  }
}

watch(working, openWorkingMembers, { immediate: true })
watch(() => connection.phase, (phase) => {
  if (phase !== "connected") return
  for (const member of working.value) {
    if (member.sessionId === undefined) continue
    const view = chat.views[member.sessionId]
    if (view === undefined || view.status === "failed") {
      openedMembers.delete(member.sessionId)
      openMemberActivity(member.sessionId)
    }
  }
})
watch(() => props.sessionId, () => {
  openedMembers.clear()
  search.value = ""
  openWorkingMembers()
})
const selected = computed(() => members.value.find((member) => member.requestId === panes.activeMember[props.sessionId]))
const now = ref(Date.now())
let ticker: ReturnType<typeof setInterval> | undefined
let active = true
function startTicker(): void {
  if (!active || ticker !== undefined || !members.value.some((member) => member.finish === undefined)) return
  ticker = setInterval(() => { now.value = Date.now() }, 1000)
}
function stopTicker(): void {
  if (ticker === undefined) return
  clearInterval(ticker)
  ticker = undefined
}
watch(() => members.value.some((member) => member.finish === undefined), (running) => {
  stopTicker()
  now.value = Date.now()
  if (running) startTicker()
}, { immediate: true })
onMounted(() => { active = true; startTicker() })
onActivated(() => { active = true; startTicker() })
onDeactivated(() => { active = false; stopTicker() })
onBeforeUnmount(() => { active = false; stopTicker() })

function elapsed(member: SessionMember): string {
  return formatElapsedSeconds((member.finish?.at ?? now.value) - member.startedAt, locale.value)
}

function clipLine(text: string, max = 120): string {
  const line = text.replace(/\s+/g, " ").trim()
  if (line === "") return ""
  const characters = [...line]
  return characters.length <= max ? line : `${characters.slice(0, max).join("").trimEnd()}…`
}

/** What the member is doing now, or the first line of its result once finished. */
function activityOf(member: SessionMember): string | undefined {
  if (member.finish !== undefined) {
    const first = member.finish.text.split("\n").map((line) => line.trim()).find((line) => line !== "") ?? ""
    const summary = clipLine(first)
    return summary === "" ? undefined : summary
  }
  if (member.sessionId === undefined) return undefined
  const view = chat.views[member.sessionId]
  if (view === undefined) return undefined
  if (view.status === "loading") return t("members.starting")
  const rows = view.rows
  for (let index = rows.length - 1; index >= 0; index--) {
    const row = rows[index]!
    if (row.kind === "tool" && row.pending) return t("members.activity.tool", { name: row.name })
    if (row.kind === "thinking" && row.streaming) return t("members.activity.thinking")
  }
  let toolSteps = 0
  for (const row of rows) if (row.kind === "tool") toolSteps++
  if (toolSteps > 0) return t("members.activity.steps", { count: toolSteps }, toolSteps)
  if (view.running) return t("members.activity.working")
  return undefined
}

const activities = computed(() => new Map(members.value.map((member) => [member.requestId, activityOf(member)])))
const stepCounts = computed(() => new Map(members.value.map((member) => {
  const view = member.sessionId === undefined ? undefined : chat.views[member.sessionId]
  let count = 0
  if (view !== undefined) for (const row of view.rows) if (row.kind === "tool") count++
  return [member.requestId, count] as const
})))
function stepsOf(member: SessionMember): number {
  return stepCounts.value.get(member.requestId) ?? 0
}
const doneCount = computed(() => members.value.filter((member) => member.finish !== undefined).length)
const totalSteps = computed(() => [...stepCounts.value.values()].reduce((sum, count) => sum + count, 0))
const progressPercent = computed(() => members.value.length === 0 ? 0 : Math.round(doneCount.value / members.value.length * 100))

function summaryOf(member: SessionMember): string {
  return member.finish?.text ?? ""
}
const completedWithSummaries = computed(() => members.value.filter((member) => memberStatus(member) === "completed" && summaryOf(member).trim() !== ""))
function summarizeAll(): void {
  const completed = completedWithSummaries.value
  if (completed.length < 2) return
  const blocks = completed.map((member, index) => {
    const task = memberTask(member) || t("members.member")
    return `### ${index + 1}. ${task}\n\n${summaryOf(member).trim()}`
  })
  ui.requestComposerInsert(props.sessionId, `## ${t("members.summarizeHeading", { count: completed.length })}\n\n${blocks.join("\n\n")}`)
}
async function copySummary(member: SessionMember): Promise<void> {
  const summary = summaryOf(member)
  if (summary === "") return
  try {
    await copyText(summary)
    toast.push({ tone: "success", title: t("members.summaryCopied") })
  } catch {
    toast.push({ tone: "danger", title: t("chat.copyFailed") })
  }
}
function insertSummary(member: SessionMember): void {
  const summary = summaryOf(member)
  if (summary !== "") ui.requestComposerInsert(props.sessionId, summary)
}

function stopMember(member: SessionMember): void {
  if (member.sessionId === undefined) return
  void stopOne(member.sessionId)
}

function viewOf(member: SessionMember) {
  return member.sessionId === undefined ? undefined : chat.views[member.sessionId]
}

function memberModelName(member: SessionMember): string | undefined {
  const model = viewOf(member)?.model
  return model === undefined ? undefined : models.nameOf(model)
}

function memberUsage(member: SessionMember): string | undefined {
  const view = viewOf(member)
  const report = view?.usageReport
  if (report === undefined || report.totalTokens <= 0) return undefined
  const tokens = formatTokens(report.totalTokens)
  const cost = formatUsd(reportCost(report, (id) => models.priceOf(id), view?.model), locale.value)
  return cost === undefined ? tokens : `${tokens} · ${cost}`
}

let usageMounted = true
const usagePending = new Set<string>()
onBeforeUnmount(() => { usageMounted = false })
watch(() => [props.sessionId, members.value.map((member) => `${member.sessionId ?? ""}:${member.finish?.at ?? ""}`).join("|")] as const, () => {
  if (models.available && models.providers === undefined) void models.load()
  const owner = props.sessionId
  for (const member of members.value) {
    const sessionId = member.sessionId
    if (sessionId === undefined || usagePending.has(sessionId)) continue
    const view = chat.views[sessionId]
    if (view === undefined || view.usageReport !== undefined || !view.methods.includes("session.usage.report")) continue
    usagePending.add(sessionId)
    void chat.usageReport(sessionId).then((report) => {
      if (usageMounted && props.sessionId === owner && chat.views[sessionId] === view) view.usageReport = report
    }).catch(() => undefined).finally(() => { usagePending.delete(sessionId) })
  }
}, { immediate: true })
</script>

<template>
  <MemberConversation v-if="selected" :key="selected.requestId" :member="selected" :session-id="sessionId" @back="panes.openMember(sessionId, undefined)" />
  <div v-else-if="members.length" class="member-pane">
    <div class="member-progress">
      <span class="member-progress-text">{{ t("members.progressSummary", { done: doneCount, total: members.length, steps: totalSteps }) }}</span>
      <div class="ui-progress" role="progressbar" :aria-label="t('members.progressSummary', { done: doneCount, total: members.length, steps: totalSteps })" :aria-valuenow="doneCount" aria-valuemin="0" :aria-valuemax="members.length">
        <span :style="{ '--value': `${progressPercent}%` }" />
      </div>
    </div>
    <header class="member-summary">
      <div class="member-status-summary" role="group" :aria-label="t('members.statusSummary')">
        <span class="ui-badge" data-size="sm" data-tone="primary">{{ t("members.summary.running", { count: statusCounts.running }) }}</span>
        <span class="ui-badge" data-size="sm" data-tone="success">{{ t("members.summary.completed", { count: statusCounts.completed }) }}</span>
        <span class="ui-badge" data-size="sm" data-tone="danger">{{ t("members.summary.failed", { count: statusCounts.failed }) }}</span>
      </div>
      <div v-if="showFilter" class="ui-segmented member-filter" role="group" :aria-label="t('members.filter')">
        <button type="button" :aria-pressed="filter === 'all'" @click="filter = 'all'">{{ t("members.filterAll") }}</button>
        <button type="button" :aria-pressed="filter === 'running'" @click="filter = 'running'">{{ t("members.filterRunning") }}</button>
        <button type="button" :aria-pressed="filter === 'failed'" @click="filter = 'failed'">{{ t("members.filterFailed") }}</button>
      </div>
      <span v-if="working.length" class="member-working-count">{{ t("members.runningCount", { count: working.length }, working.length) }}</span>
      <button v-if="working.length" type="button" class="ui-button" data-size="xs" data-variant="ghost" :disabled="stopping || !stoppable.length" :title="t('members.stopAllHint')" @click="stopAll">
        <Square aria-hidden="true" />{{ t("members.stopAll") }}
      </button>
      <button v-if="completedWithSummaries.length >= 2" type="button" class="ui-button" data-size="xs" data-variant="primary" @click="summarizeAll">
        <MessageSquarePlus aria-hidden="true" />{{ t("members.summarizeAll") }}
      </button>
    </header>
    <div v-if="showSearch" class="ui-field-wrap member-search">
      <Search aria-hidden="true" />
      <input v-model="search" class="ui-field" data-size="sm" type="search" spellcheck="false" :placeholder="t('members.searchPlaceholder')" :aria-label="t('members.searchPlaceholder')">
    </div>
    <ul class="member-list" :aria-label="t('members.title')">
      <li v-for="member in filteredMembers" :key="member.requestId">
        <div class="member-item">
          <button type="button" class="member-row" @click="panes.openMember(sessionId, member.requestId)">
            <LoaderCircle v-if="memberStatus(member) === 'running'" :size="14" class="is-spinning member-icon" data-status="running" aria-hidden="true" />
            <CircleCheck v-else-if="memberStatus(member) === 'completed'" :size="14" class="member-icon" aria-hidden="true" />
            <CircleX v-else-if="memberStatus(member) === 'failed'" :size="14" class="member-icon" data-status="failed" aria-hidden="true" />
            <Ban v-else :size="14" class="member-icon" aria-hidden="true" />
            <span class="member-main">
              <span class="member-task">{{ memberTask(member) || t("members.member") }}</span>
              <span v-if="activities.get(member.requestId)" class="member-activity">{{ activities.get(member.requestId) }}</span>
            </span>
            <span v-if="memberModelName(member)" class="ui-badge member-model" data-size="sm">{{ memberModelName(member) }}</span>
            <span v-if="stepsOf(member) > 0" class="ui-badge member-steps" data-size="sm" data-mono>{{ t("members.toolSteps", { count: stepsOf(member) }, stepsOf(member)) }}</span>
            <GitBranch v-if="member.worktree" :size="13" class="member-worktree" role="img" :aria-label="t('members.worktree')" v-tooltip="t('members.worktreeHint')" />
            <span class="member-meta">{{ t(`members.status.${memberStatus(member)}`) }} · {{ elapsed(member) }}<template v-if="memberUsage(member)"> · {{ memberUsage(member) }}</template></span>
          </button>
          <div v-if="member.finish !== undefined" class="member-actions">
            <button type="button" class="ui-icon-button" data-variant="ghost" data-size="xs" :disabled="summaryOf(member) === ''" :aria-label="t('members.copySummary')" v-tooltip="t('members.copySummary')" @click.stop="copySummary(member)">
              <Copy aria-hidden="true" />
            </button>
            <button type="button" class="ui-icon-button" data-variant="ghost" data-size="xs" :disabled="summaryOf(member) === ''" :aria-label="t('members.insertSummary')" v-tooltip="t('members.insertSummary')" @click.stop="insertSummary(member)">
              <MessageSquarePlus aria-hidden="true" />
            </button>
          </div>
          <button
            v-if="member.finish === undefined && member.sessionId !== undefined"
            type="button"
            class="ui-icon-button member-stop"
            data-variant="ghost"
            data-size="sm"
            :disabled="stopping || stoppingIds.has(member.sessionId)"
            :aria-label="t('members.stop')"
            v-tooltip="t('members.stop')"
            @click.stop="stopMember(member)"
          >
            <LoaderCircle v-if="stoppingIds.has(member.sessionId)" :size="14" class="is-spinning" aria-hidden="true" />
            <Square v-else aria-hidden="true" />
          </button>
        </div>
      </li>
    </ul>
  </div>
  <p v-else class="members-empty">{{ t("members.empty") }}</p>
</template>

<style scoped>
.member-pane { display: flex; min-height: 0; flex: 1; flex-direction: column; }
.member-progress { display: grid; flex: none; gap: var(--space-1); padding: var(--space-2) var(--space-4) 0; }
.member-progress-text { color: var(--muted-foreground); font-size: var(--text-xs); font-variant-numeric: tabular-nums; }
.member-progress .ui-progress { width: 100%; }
.member-summary { display: flex; flex: none; flex-wrap: wrap; align-items: center; gap: var(--space-2); padding: var(--space-2) var(--space-2) 0 var(--space-4); color: var(--muted-foreground); font-size: var(--text-xs); font-variant-numeric: tabular-nums; }
.member-status-summary { display: flex; flex-wrap: wrap; align-items: center; gap: var(--space-1); margin-right: auto; }
.member-filter { flex: none; }
.member-search { flex: none; margin: var(--space-1) var(--space-2) 0; }
.member-search .ui-field { padding-left: 30px; font-size: var(--text-xs); }
.member-search > svg { width: 14px; height: 14px; left: 9px; }
.member-working-count { flex: none; }
.member-list { display: flex; min-height: 0; flex: 1; flex-direction: column; gap: 2px; margin: 0; padding: var(--space-2); overflow-y: auto; list-style: none; }
.member-item { display: flex; min-width: 0; align-items: center; border-radius: var(--control-md-radius); }
.member-row { display: flex; min-width: 0; flex: 1 1 auto; align-items: center; gap: var(--space-2); padding: var(--space-2); border: 0; border-radius: var(--control-md-radius); background: transparent; color: var(--foreground); font: inherit; font-size: var(--text-sm); text-align: left; cursor: pointer; }
.member-row:hover { background: var(--hover); }
.member-row:focus-visible { outline: none; box-shadow: inset 0 0 0 2px var(--ring); }
.member-icon { flex: none; color: var(--muted-foreground); }
.member-icon[data-status="running"] { color: var(--primary); }
.member-icon[data-status="failed"] { color: var(--danger); }
.member-main { display: flex; min-width: 0; flex: 1; flex-direction: column; gap: 1px; }
.member-task { min-width: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.member-activity { min-width: 0; overflow: hidden; color: var(--muted-foreground); font-size: var(--text-xs); text-overflow: ellipsis; white-space: nowrap; }
.member-worktree { flex: none; color: var(--muted-foreground); }
.member-steps { flex: none; }
.member-model { flex: none; max-width: 150px; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; color: var(--primary-ink); }
.member-meta { min-width: 0; flex: 0 1 auto; overflow: hidden; color: var(--muted-foreground); font-size: var(--text-xs); font-variant-numeric: tabular-nums; text-overflow: ellipsis; white-space: nowrap; }
.member-actions { display: flex; flex: none; align-items: center; gap: 1px; opacity: 0; transition: opacity var(--duration-hover) ease; }
.member-item:is(:hover, :focus-within) .member-actions { opacity: 1; }
@media (hover: none) { .member-actions { opacity: 1; } }
@media (prefers-reduced-motion: reduce) { .member-actions { transition: none; } }
.member-stop { flex: none; margin-right: var(--space-1); }
.members-empty { margin: 0; padding: var(--space-6) var(--space-4); color: var(--muted-foreground); font-size: var(--text-sm); text-align: center; }
</style>
