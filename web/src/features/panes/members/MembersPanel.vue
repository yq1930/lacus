<script setup lang="ts">
import { computed, onActivated, onBeforeUnmount, onDeactivated, onMounted, ref, watch } from "vue"
import { useI18n } from "vue-i18n"
import { AlertTriangle, Ban, CircleCheck, CircleX, Copy, FileCode2, GitBranch, LoaderCircle, MessageSquarePlus, Search, ShieldAlert, Square } from "lucide-vue-next"
import { copyText } from "../../../clipboard"
import { useSecretMask } from "../../../secret-mask"
import { canChooseWorkspace, openWorkspacePath } from "../../../desktop"
import { useChatStore, type SessionMember } from "../../../stores/chat"
import { useConnectionStore } from "../../../stores/connection"
import { useFilesStore } from "../../../stores/files"
import { useModelsStore } from "../../../stores/models"
import { usePanesStore } from "../../../stores/panes"
import { useSessionsStore } from "../../../stores/sessions"
import { useToastStore } from "../../../stores/toast"
import { useUiStore } from "../../../stores/ui"
import { formatElapsedSeconds } from "../../session/transcript/timeline-time"
import { formatTokens, formatUsd } from "../../session/composer/usage-format"
import { reportCost } from "../../stats/stats"
import { sessionChanges, workspacePath } from "../changes/session-changes"
import MemberConversation from "./MemberConversation.vue"
import { memberActivityOf, memberStepCountOf, useMemberApprovalDescriptors } from "./member-live"
import { memberStatus, memberTask } from "./member-state"
import { useMemberUsageReports } from "./member-usage"
import { useMemberStop } from "./stop-members"

/** The work a Session handed to team members: unfinished first, each opening the member's own transcript; while some work, a stop for them all. */
const props = defineProps<{ sessionId: string }>()
const { t, locale } = useI18n()
const chat = useChatStore()
const connection = useConnectionStore()
const fileStore = useFilesStore()
const models = useModelsStore()
const panes = usePanesStore()
const sessions = useSessionsStore()
const toast = useToastStore()
const ui = useUiStore()
const shown = useSecretMask()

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
const showFilter = computed(() => members.value.length >= 3 && distinctStates.value >= 2 && (statusCounts.value.running > 0 || statusCounts.value.failed > 0))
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
function openMemberActivity(memberSessionId: string, force = false): void {
  const existing = chat.views[memberSessionId]
  if (!force && existing !== undefined && existing.status !== "failed") return
  if (existing !== undefined) openedMembers.delete(memberSessionId)
  if (openedMembers.has(memberSessionId)) return
  openedMembers.add(memberSessionId)
  try {
    chat.open(memberSessionId)
  } catch {
    openedMembers.delete(memberSessionId)
  }
}

let active = true
let needsMemberSync = false
let needsReconnectSync = false

function openWorkingMembers(forceNotReady = false): void {
  if (!active) {
    needsMemberSync = true
    if (forceNotReady) needsReconnectSync = true
    return
  }
  for (const member of working.value) {
    if (member.sessionId === undefined) continue
    if (forceNotReady) {
      const view = chat.views[member.sessionId]
      if (view === undefined || view.status !== "ready") {
        openedMembers.delete(member.sessionId)
        openMemberActivity(member.sessionId, true)
      }
    } else {
      openMemberActivity(member.sessionId)
    }
  }
}

watch(working, () => openWorkingMembers(false), { immediate: true })
watch(() => connection.phase, (phase) => {
  if (phase !== "connected") return
  openWorkingMembers(true)
})
watch(() => props.sessionId, () => {
  openedMembers.clear()
  search.value = ""
  openWorkingMembers(false)
})
const selected = computed(() => members.value.find((member) => member.requestId === panes.activeMember[props.sessionId]))
const now = ref(Date.now())
let ticker: ReturnType<typeof setInterval> | undefined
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
onActivated(() => {
  active = true
  startTicker()
  if (needsMemberSync) {
    const forceNotReady = needsReconnectSync
    needsMemberSync = false
    needsReconnectSync = false
    openWorkingMembers(forceNotReady)
  }
})
onDeactivated(() => { active = false; stopTicker() })
onBeforeUnmount(() => { active = false; stopTicker() })

function elapsed(member: SessionMember): string {
  return formatElapsedSeconds((member.finish?.at ?? now.value) - member.startedAt, locale.value)
}

const activities = computed(() => new Map(members.value.map((member) => [
  member.requestId,
  memberActivityOf(member, member.sessionId === undefined ? undefined : chat.views[member.sessionId], t),
])))
const stepCounts = computed(() => new Map(members.value.map((member) => [
  member.requestId,
  memberStepCountOf(member.sessionId === undefined ? undefined : chat.views[member.sessionId]),
] as const)))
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
    return `### ${index + 1}. ${task}\n\n${shown.value(summaryOf(member).trim())}`
  })
  ui.requestComposerInsert(props.sessionId, `## ${t("members.summarizeHeading", { count: completed.length })}\n\n${blocks.join("\n\n")}`)
}
async function copySummary(member: SessionMember): Promise<void> {
  const summary = summaryOf(member)
  if (summary === "") return
  try {
    await copyText(shown.value(summary))
    toast.push({ tone: "success", title: t("members.summaryCopied") })
  } catch {
    toast.push({ tone: "danger", title: t("chat.copyFailed") })
  }
}
function insertSummary(member: SessionMember): void {
  const summary = summaryOf(member)
  if (summary !== "") ui.requestComposerInsert(props.sessionId, shown.value(summary))
}

function stopMember(member: SessionMember): void {
  if (member.sessionId === undefined) return
  void stopOne(member.sessionId)
}

function viewOf(member: SessionMember) {
  return member.sessionId === undefined ? undefined : chat.views[member.sessionId]
}

function memberModelName(member: SessionMember): string | undefined {
  const model = memberUsageReports.modelOf(member)
  return model === undefined ? undefined : models.nameOf(model)
}

function memberUsage(member: SessionMember): string | undefined {
  const view = viewOf(member)
  const report = memberUsageReports.reportOf(member)
  if (report === undefined || report.totalTokens <= 0) return undefined
  const tokens = formatTokens(report.totalTokens)
  const cost = formatUsd(reportCost(report, (id) => models.priceOf(id), view?.model ?? memberUsageReports.modelOf(member)), locale.value)
  return cost === undefined ? tokens : `${tokens} · ${cost}`
}

const memberUsageReports = useMemberUsageReports(() => members.value, () => props.sessionId)
watch(() => [props.sessionId, members.value.length], () => {
  if (models.available && models.providers === undefined) void models.load()
}, { immediate: true })

/** Aggregate tokens and estimated cost across all distinct member sessions in this run. */
const totalMemberUsage = computed<string | undefined>(() => {
  let tokens = 0
  let cost = 0
  let hasCost = false
  const seen = new Set<string>()
  for (const member of members.value) {
    const key = member.sessionId ?? member.requestId
    if (seen.has(key)) continue
    seen.add(key)
    const report = memberUsageReports.reportOf(member)
    if (report === undefined || report.totalTokens <= 0) continue
    tokens += report.totalTokens
    const view = viewOf(member)
    const sliceCost = reportCost(report, (id) => models.priceOf(id), view?.model ?? memberUsageReports.modelOf(member))
    if (sliceCost !== undefined) {
      cost += sliceCost
      hasCost = true
    }
  }
  if (tokens <= 0) return undefined
  const formattedTokens = formatTokens(tokens)
  const formattedCost = hasCost ? formatUsd(cost, locale.value) : undefined
  return formattedCost === undefined ? formattedTokens : `${formattedTokens} · ${formattedCost}`
})

type TouchedFile = { path: string; relative: string; name: string }
const parentCwd = computed(() => sessions.byId.get(props.sessionId)?.cwd)

function normalizeTouched(path: string): string {
  return path.replace(/\\/g, "/").replace(/^(?:\.\/)+/, "")
}

/** Files each member modified (from its loaded transcript or structured activity), plus cross-member conflict detection. */
const memberFiles = computed(() => {
  const byMember = new Map<string, TouchedFile[]>()
  const owners = new Map<string, Set<string>>()
  for (const member of members.value) {
    const view = viewOf(member)
    const rows = view?.structuralRows ?? view?.rows
    const memberCwd = member.sessionId === undefined ? undefined : sessions.byId.get(member.sessionId)?.cwd
    const transcriptPaths = rows !== undefined && rows.length > 0
      ? sessionChanges(rows, memberCwd ?? parentCwd.value).map((item) => item.path)
      : []
    const activityPaths = member.finish?.activity?.editedFiles ?? []
    const rawPaths: string[] = transcriptPaths.length > 0 && activityPaths.length > 0
      ? [...transcriptPaths, ...activityPaths]
      : (transcriptPaths.length > 0 ? transcriptPaths : activityPaths)
    if (rawPaths.length === 0) continue
    const list: TouchedFile[] = []
    const seen = new Set<string>()
    for (const rawPath of rawPaths) {
      const relative = normalizeTouched(workspacePath(rawPath, memberCwd ?? parentCwd.value))
      if (seen.has(relative)) continue
      seen.add(relative)
      const name = relative.split("/").at(-1) ?? relative
      list.push({ path: rawPath, relative, name })
      let set = owners.get(relative)
      if (set === undefined) {
        set = new Set()
        owners.set(relative, set)
      }
      set.add(member.requestId)
    }
    byMember.set(member.requestId, list)
  }
  const conflicts = new Set<string>()
  for (const [relative, set] of owners) {
    if (set.size >= 2) conflicts.add(relative)
  }
  return { byMember, conflicts }
})

function memberVerificationBadge(member: SessionMember): { label: string; tone: "success" | "warning" } | undefined {
  const activity = member.finish?.activity
  if (activity === undefined) return undefined
  if ((activity.worktreeUncommitted ?? 0) > 0) {
    return { label: t("members.uncommittedFiles", { count: activity.worktreeUncommitted }), tone: "warning" }
  }
  if (member.finish?.status !== "completed" || activity.editedFiles.length === 0) return undefined
  if (activity.verifiedAfterLastEdit && activity.unresolvedDiagnostics.length === 0) {
    return { label: t("members.verified"), tone: "success" }
  }
  return { label: t("members.unverified"), tone: "warning" }
}

function filesOf(member: SessionMember): TouchedFile[] {
  return memberFiles.value.byMember.get(member.requestId) ?? []
}

function isConflicted(relative: string): boolean {
  return memberFiles.value.conflicts.has(relative)
}

async function openMemberFile(member: SessionMember, file: TouchedFile): Promise<void> {
  const sessionId = props.sessionId
  try {
    if (member.worktree) {
      const memberCwd = member.sessionId === undefined ? undefined : sessions.byId.get(member.sessionId)?.cwd
      const root = (memberCwd ?? "").replace(/\/+$/, "")
      const target = file.path.startsWith("/") || /^[A-Za-z]:[\\/]/.test(file.path)
        ? file.path
        : root === "" ? file.path : `${root}/${file.path.replace(/^(?:\.\/)+/, "")}`
      if (canChooseWorkspace && (target.startsWith("/") || /^[A-Za-z]:[\\/]/.test(target))) {
        await openWorkspacePath(target, true)
        return
      }
      if (!active || props.sessionId !== sessionId) return
      panes.openMember(sessionId, member.requestId)
      return
    }
    const opened = await fileStore.open(sessionId, file.path)
    if (!active || props.sessionId !== sessionId) return
    if (!opened) {
      toast.push({ tone: "danger", title: t("terminal.fileNotInWorkspace"), description: file.path })
      return
    }
    panes.open(sessionId, "files")
  } catch (cause) {
    if (!active || props.sessionId !== sessionId) return
    toast.push({ tone: "danger", title: t("chat.openFailed"), description: cause instanceof Error ? cause.message : String(cause) })
  }
}

/** Pending member approvals forwarded to the parent session, resolved lazily so waiting members stand out. */
const approvalDescriptors = useMemberApprovalDescriptors(() => props.sessionId)

const awaitingApprovalIds = computed(() => {
  const waiting = new Set<string>()
  for (const member of members.value) {
    if (member.finish !== undefined) continue
    if ((viewOf(member)?.approvals.length ?? 0) > 0) waiting.add(member.requestId)
  }
  for (const descriptor of approvalDescriptors.values()) {
    waiting.add(descriptor.delegationId)
    for (const member of members.value) {
      if (member.sessionId === descriptor.member.sessionId) waiting.add(member.requestId)
    }
  }
  return waiting
})

function isAwaitingApproval(member: SessionMember): boolean {
  return member.finish === undefined && awaitingApprovalIds.value.has(member.requestId)
}
</script>

<template>
  <MemberConversation v-if="selected" :key="selected.requestId" :member="selected" :session-id="sessionId" @back="panes.openMember(sessionId, undefined)" />
  <div v-else-if="members.length" class="member-pane">
    <div class="member-progress">
      <div class="member-progress-head">
        <span class="member-progress-text">{{ t("members.progressSummary", { done: doneCount, total: members.length, steps: totalSteps }) }}</span>
        <span v-if="totalMemberUsage" class="ui-badge member-total-usage" data-size="sm" data-mono>{{ t("members.totalUsage", { usage: totalMemberUsage }) }}</span>
      </div>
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
        <button v-if="statusCounts.running > 0" type="button" :aria-pressed="filter === 'running'" @click="filter = 'running'">{{ t("members.filterRunning") }}</button>
        <button v-if="statusCounts.failed > 0" type="button" :aria-pressed="filter === 'failed'" @click="filter = 'failed'">{{ t("members.filterFailed") }}</button>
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
    <p v-if="filteredMembers.length === 0" class="members-empty">{{ t("members.noMatches") }}</p>
    <ul v-else class="member-list" :aria-label="t('members.title')">
      <li v-for="member in filteredMembers" :key="member.requestId" class="member-entry" :data-awaiting-approval="isAwaitingApproval(member) || undefined">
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
            <span v-if="isAwaitingApproval(member)" class="ui-badge member-awaiting" data-size="sm" data-tone="warning"><ShieldAlert :size="11" aria-hidden="true" />{{ t("members.awaitingApproval") }}</span>
            <span v-if="memberVerificationBadge(member)" class="ui-badge member-verify" data-size="sm" :data-tone="memberVerificationBadge(member)!.tone">{{ memberVerificationBadge(member)!.label }}</span>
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
        <div v-if="filesOf(member).length > 0" class="member-files">
          <button
            v-for="file in filesOf(member).slice(0, 4)"
            :key="file.relative"
            type="button"
            class="member-file-chip"
            :data-conflict="isConflicted(file.relative) || undefined"
            :title="isConflicted(file.relative) ? `${file.relative} — ${t('members.conflictFile')}` : file.relative"
            v-tooltip="isConflicted(file.relative) ? t('members.conflictFile') : file.relative"
            @click="openMemberFile(member, file)"
          >
            <AlertTriangle v-if="isConflicted(file.relative)" :size="11" aria-hidden="true" />
            <FileCode2 v-else :size="11" aria-hidden="true" />
            <span>{{ file.name }}</span>
          </button>
          <span v-if="filesOf(member).length > 4" class="ui-badge" data-size="sm" data-mono>+{{ filesOf(member).length - 4 }}</span>
        </div>
      </li>
    </ul>
  </div>
  <p v-else class="members-empty">{{ t("members.empty") }}</p>
</template>

<style scoped>
.member-pane { display: flex; min-height: 0; flex: 1; flex-direction: column; }
.member-progress { display: grid; flex: none; gap: var(--space-1); padding: var(--space-2) var(--space-4) 0; }
.member-progress-head { display: flex; flex-wrap: wrap; align-items: center; justify-content: space-between; gap: var(--space-2); }
.member-progress-text { color: var(--muted-foreground); font-size: var(--text-xs); font-variant-numeric: tabular-nums; }
.member-total-usage { flex: none; }
.member-progress .ui-progress { width: 100%; }
.member-summary { display: flex; flex: none; flex-wrap: wrap; align-items: center; gap: var(--space-2); padding: var(--space-2) var(--space-2) 0 var(--space-4); color: var(--muted-foreground); font-size: var(--text-xs); font-variant-numeric: tabular-nums; }
.member-status-summary { display: flex; flex-wrap: wrap; align-items: center; gap: var(--space-1); margin-right: auto; }
.member-filter { flex: none; }
.member-search { flex: none; margin: var(--space-1) var(--space-2) 0; }
.member-search .ui-field { padding-left: 30px; font-size: var(--text-xs); }
.member-search > svg { width: 14px; height: 14px; left: 9px; }
.member-working-count { flex: none; }
.member-list { display: flex; min-height: 0; flex: 1; flex-direction: column; gap: 2px; margin: 0; padding: var(--space-2); overflow-y: auto; list-style: none; }
.member-entry { display: grid; gap: 2px; border-radius: var(--control-md-radius); }
.member-entry[data-awaiting-approval] { background: color-mix(in oklab, var(--warning) 8%, transparent); box-shadow: inset 0 0 0 1px color-mix(in oklab, var(--warning) 35%, transparent); }
.member-item { display: flex; min-width: 0; align-items: center; border-radius: var(--control-md-radius); }
.member-awaiting { display: inline-flex; flex: none; align-items: center; gap: 3px; }
.member-files { display: flex; flex-wrap: wrap; align-items: center; gap: 4px; padding: 0 var(--space-2) var(--space-2) 28px; }
.member-file-chip {
  display: inline-flex; height: 20px; max-width: 180px; align-items: center; justify-content: center; gap: 4px; padding: 0 7px;
  border: 1px solid var(--border); border-radius: var(--radius-pill); background: var(--card);
  color: var(--muted-foreground); font-family: var(--font-mono); font-size: var(--text-2xs); line-height: 1.15; cursor: pointer;
  transition: border-color var(--duration-hover) ease, color var(--duration-hover) ease, background-color var(--duration-hover) ease, transform var(--duration-press) var(--ease-out);
}
.member-file-chip > span { min-width: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.member-file-chip > svg { flex: none; }
.member-file-chip:hover { border-color: var(--primary); background: var(--primary-soft); color: var(--primary-ink); }
.member-file-chip:active { transform: scale(.97); }
.member-file-chip:focus-visible { outline: none; box-shadow: var(--focus-ring); }
.member-file-chip[data-conflict] {
  border-color: color-mix(in oklab, var(--warning) 55%, var(--border));
  background: color-mix(in oklab, var(--warning) 12%, var(--card));
  color: var(--warning-ink, var(--warning));
}
.member-file-chip[data-conflict]:hover { border-color: var(--warning); background: color-mix(in oklab, var(--warning) 20%, var(--card)); }
.member-row { display: flex; min-width: 0; flex: 1 1 auto; align-items: center; gap: var(--space-2); padding: var(--space-2); border: 0; border-radius: var(--control-md-radius); background: transparent; color: var(--foreground); font: inherit; font-size: var(--text-sm); text-align: left; cursor: pointer; transition: background-color var(--duration-hover) ease; }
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
@media (prefers-reduced-motion: reduce) {
  .member-actions, .member-row, .member-file-chip { transition: none; }
  .member-file-chip:active { transform: none; }
}
.member-stop { flex: none; margin-right: var(--space-1); }
.members-empty { margin: 0; padding: var(--space-6) var(--space-4); color: var(--muted-foreground); font-size: var(--text-sm); text-align: center; }
</style>
