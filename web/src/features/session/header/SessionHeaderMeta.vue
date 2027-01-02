<script setup lang="ts">
import { computed, onBeforeUnmount, onDeactivated, ref } from "vue"
import { useI18n } from "vue-i18n"
import { Check, CircleAlert, Coins, Copy, FileDiff, Folder, Gauge, GitBranch, SquareTerminal } from "lucide-vue-next"
import { withKeys } from "../../../app/shortcuts"
import { copyText } from "../../../clipboard"
import { sessionChanges } from "../../panes/changes/session-changes"
import { cacheHitRatio, formatShare, formatTokens, formatUsd } from "../composer/usage-format"
import { reportCacheSavings, reportCost } from "../../stats/stats"
import { sessionContextPressure } from "../../sidebar/session-metrics"
import { useChatStore } from "../../../stores/chat"
import { useFilesStore } from "../../../stores/files"
import { useGitStore } from "../../../stores/git"
import { useModelsStore } from "../../../stores/models"
import { usePanesStore } from "../../../stores/panes"
import { useSessionsStore, workspaceName } from "../../../stores/sessions"
import { useTerminalsStore } from "../../../stores/terminals"
import { useToastStore } from "../../../stores/toast"

/**
 * Compact context and quick actions for a Session header. Mounted only inside the
 * gated `!split && summary` branch so tests without a Session summary never read
 * the git, panes or terminal stores.
 */
const props = withDefaults(defineProps<{ sessionId: string; part?: "heading" | "tools" }>(), { part: "heading" })
const emit = defineEmits<{ jumpError: []; openContext: [] }>()
const { t, locale } = useI18n()
const chat = useChatStore()
const files = useFilesStore()
const git = useGitStore()
const models = useModelsStore()
const panes = usePanesStore()
const sessions = useSessionsStore()
const terminals = useTerminalsStore()
const toast = useToastStore()

const session = computed(() => sessions.byId.get(props.sessionId))
const cwd = computed(() => session.value?.cwd ?? "")
const workspace = computed(() => cwd.value === "" ? "" : workspaceName(cwd.value))
const place = computed(() => cwd.value === "" ? undefined : git.places[cwd.value])
const branch = computed(() => place.value?.branch)
const worktree = computed(() => {
  const root = place.value?.root
  const main = place.value?.main
  return root !== undefined && main !== undefined && root !== main ? { root, main } : undefined
})
const branchText = computed(() => branch.value ?? (worktree.value === undefined ? undefined : t("git.detached")))
const branchTooltip = computed(() => worktree.value === undefined
  ? t("session.openGitPanel")
  : `${t("session.openGitPanel")}\n${t("session.worktreeTooltip", { main: worktree.value.main, path: worktree.value.root })}`)
const view = computed(() => chat.views[props.sessionId])
const canFiles = computed(() => files.readable(props.sessionId))
const layout = computed(() => panes.of(props.sessionId))
const transcriptView = computed(() => panes.transcriptOf(props.sessionId))
const customTranscript = computed(() => transcriptView.value === "thinking" || transcriptView.value === "verbose")
const structuralRows = computed(() => view.value?.structuralRows ?? view.value?.rows ?? [])
const changes = computed(() => sessionChanges(structuralRows.value, cwd.value === "" ? undefined : cwd.value))
const added = computed(() => changes.value.reduce((sum, file) => sum + file.added, 0))
const removed = computed(() => changes.value.reduce((sum, file) => sum + file.removed, 0))
const errorCount = computed(() => structuralRows.value.reduce((count, row) => count + (row.kind === "error" || (row.kind === "tool" && row.result?.isError === true) ? 1 : 0), 0))
const contextPressure = computed(() => sessionContextPressure(view.value))
const costSummary = computed(() => {
  const report = view.value?.usageReport
  if (report === undefined) return undefined
  const cost = reportCost(report, (id) => models.priceOf(id), view.value?.model)
  if (cost === undefined || cost <= 0) return undefined
  const costText = formatUsd(cost, locale.value)
  if (costText === undefined) return undefined
  const hit = cacheHitRatio(report)
  const savings = reportCacheSavings(report, (id) => models.priceOf(id), view.value?.model)
  const savedText = savings !== undefined && savings > 0 ? (formatUsd(savings, locale.value) ?? "$0") : "$0"
  const hitText = hit === undefined ? "0%" : formatShare(hit)
  return {
    text: costText,
    tooltip: t("session.costTooltip", {
      cost: costText,
      tokens: formatTokens(report.totalTokens),
      hit: hitText,
      saved: savedText,
    }),
  }
})
const contextPressureTooltip = computed(() => {
  const pressure = contextPressure.value
  if (pressure === undefined) return ""
  return t("session.contextPressure", {
    percent: pressure.percent,
    used: formatTokens(pressure.used),
    limit: formatTokens(pressure.limit),
  })
})
const branchCopied = ref(false)
const workspaceCopied = ref(false)
let branchCopyTimer: ReturnType<typeof setTimeout> | undefined
let workspaceCopyTimer: ReturnType<typeof setTimeout> | undefined
let unmounted = false

async function copyWorkspace(event: MouseEvent): Promise<void> {
  const dir = cwd.value
  if (dir === "") return
  const asCd = event.altKey
  const value = asCd ? `cd '${dir.replace(/'/g, "'\\''")}'` : dir
  try {
    await copyText(value)
    if (unmounted) return
    workspaceCopied.value = true
    clearTimeout(workspaceCopyTimer)
    workspaceCopyTimer = setTimeout(() => { if (!unmounted) workspaceCopied.value = false }, 1500)
    toast.push({ tone: "success", title: t(asCd ? "session.copyCdCopied" : "chat.pathCopied"), description: value })
  } catch {
    if (!unmounted) toast.push({ tone: "danger", title: t("chat.copyFailed") })
  }
}

async function copyBranch(): Promise<void> {
  const value = branch.value
  if (value === undefined) return
  try {
    await copyText(value)
    if (unmounted) return
    branchCopied.value = true
    clearTimeout(branchCopyTimer)
    branchCopyTimer = setTimeout(() => { if (!unmounted) branchCopied.value = false }, 1500)
    toast.push({ tone: "success", title: t("git.branchCopied"), description: value })
  } catch {
    if (!unmounted) toast.push({ tone: "danger", title: t("chat.copyFailed") })
  }
}

function clearTimers(): void {
  clearTimeout(branchCopyTimer)
  branchCopyTimer = undefined
  branchCopied.value = false
  clearTimeout(workspaceCopyTimer)
  workspaceCopyTimer = undefined
  workspaceCopied.value = false
}
onDeactivated(clearTimers)
onBeforeUnmount(() => {
  unmounted = true
  clearTimers()
})

function openFiles(): void {
  if (!canFiles.value) return
  panes.toggle(props.sessionId, "files")
}
function openChanges(): void { panes.toggle(props.sessionId, "changes") }
function openDetails(): void { panes.toggle(props.sessionId, "details") }
function openTerminal(): void { panes.toggle(props.sessionId, "terminal") }
function openGit(): void { panes.show(props.sessionId, "git") }
function cycleTranscript(): void { panes.cycleTranscript(props.sessionId) }
</script>

<template>
  <span v-if="part === 'heading'" class="session-heading-meta">
    <button v-if="workspace && canFiles" type="button" class="session-meta-pill session-workspace-pill" :aria-pressed="layout.open && layout.view === 'files'" :aria-label="t('session.openFilesPanel')" v-tooltip="`${cwd}\n${t('session.openFilesPanel')}`" @click="openFiles">
      <Folder :size="12" aria-hidden="true" />
      <span class="session-workspace-name">{{ workspace }}</span>
    </button>
    <span v-else-if="workspace" class="session-workspace-label" v-tooltip="cwd">
      <Folder :size="12" aria-hidden="true" />
      <span>{{ workspace }}</span>
    </span>
    <button v-if="workspace" type="button" class="ui-icon-button session-workspace-copy" data-variant="ghost" data-size="xs" :aria-label="t('session.copyWorkspaceHint')" v-tooltip="t('session.copyWorkspaceHint')" @click="copyWorkspace($event)">
      <Check v-if="workspaceCopied" aria-hidden="true" /><Copy v-else aria-hidden="true" />
    </button>
    <button v-if="branchText" type="button" class="session-meta-pill session-branch-pill" :aria-label="t('session.openGitPanel')" v-tooltip="branchTooltip" @click="openGit">
      <GitBranch :size="12" aria-hidden="true" />
      <span class="session-branch-name">{{ branchText }}</span>
      <span v-if="worktree" class="session-worktree-tag">{{ t("session.worktree") }}</span>
    </button>
    <button v-if="branch !== undefined" type="button" class="ui-icon-button session-branch-copy" data-variant="ghost" data-size="xs" :aria-label="t('git.copyBranch')" v-tooltip="t('git.copyBranch')" @click="copyBranch">
      <Check v-if="branchCopied" aria-hidden="true" /><Copy v-else aria-hidden="true" />
    </button>
    <button v-if="customTranscript" type="button" class="session-meta-pill session-transcript-pill" :aria-label="t('transcript.title')" v-tooltip="withKeys(t('transcript.title'), 'cycleTranscriptMode')" @click="cycleTranscript">
      <span>{{ t(`transcript.${transcriptView}`) }}</span>
    </button>
  </span>
  <span v-else class="session-tools-meta">
    <button
      v-if="costSummary"
      type="button"
      class="session-meta-pill session-cost-pill"
      :aria-pressed="layout.open && layout.view === 'details'"
      :aria-label="t('session.costSummary', { cost: costSummary.text })"
      v-tooltip="costSummary.tooltip"
      @click="openDetails"
    >
      <Coins :size="12" aria-hidden="true" />
      <span class="session-cost-value">{{ costSummary.text }}</span>
    </button>
    <button
      v-if="contextPressure"
      type="button"
      class="session-meta-pill session-context-pill"
      :data-tone="contextPressure.tone"
      :aria-label="contextPressureTooltip"
      v-tooltip="contextPressureTooltip"
      @click="emit('openContext')"
    >
      <Gauge :size="12" aria-hidden="true" />
      <span class="session-context-percent">{{ contextPressure.percent }}%</span>
    </button>
    <button v-if="errorCount > 0" type="button" class="session-meta-pill session-error-pill" :aria-label="t('session.jumpError', { count: errorCount }, errorCount)" v-tooltip="withKeys(t('session.jumpError', { count: errorCount }, errorCount), 'jumpNextError')" @click="emit('jumpError')">
      <CircleAlert :size="12" aria-hidden="true" />
      <span class="session-error-count">{{ errorCount }}</span>
    </button>
    <button v-if="changes.length > 0" type="button" class="session-meta-pill session-change-pill" :aria-pressed="layout.open && layout.view === 'changes'" v-tooltip="withKeys(t('sessionChanges.title'), 'toggleDiff')" @click="openChanges">
      <FileDiff :size="12" aria-hidden="true" />
      <span class="session-change-label">{{ t("sessionChanges.title") }}</span>
      <span class="session-change-counts"><span class="session-change-add">+{{ added }}</span><span class="session-change-remove">−{{ removed }}</span></span>
    </button>
    <button v-if="terminals.available" type="button" class="ui-icon-button session-terminal-button" data-variant="ghost" data-size="sm" :aria-pressed="layout.open && layout.view === 'terminal'" :aria-label="t('terminal.title')" v-tooltip="withKeys(t('terminal.title'), 'toggleTerminal')" @click="openTerminal">
      <SquareTerminal aria-hidden="true" />
    </button>
  </span>
</template>

<style scoped>
.session-heading-meta, .session-tools-meta { display: flex; min-width: 0; align-items: center; gap: var(--space-1); }
.session-heading-meta { flex: 0 1 auto; overflow: hidden; }
.session-tools-meta { flex: none; }
.session-workspace-label { display: inline-flex; min-width: 0; max-width: 150px; align-items: center; gap: 5px; overflow: hidden; color: var(--muted-foreground); font-size: var(--text-xs); white-space: nowrap; }
.session-workspace-label > svg { width: 12px; height: 12px; flex: none; }
.session-workspace-label > span { min-width: 0; overflow: hidden; text-overflow: ellipsis; }
.session-workspace-pill > .session-workspace-name { max-width: 140px; }
.session-workspace-copy { flex: none; width: 20px; height: 20px; color: var(--muted-foreground); opacity: 0; transition: opacity var(--duration-fast) ease, background-color var(--duration-hover) ease, color var(--duration-hover) ease; }
.session-heading-meta:is(:hover, :focus-within) .session-workspace-copy, .session-workspace-copy:focus-visible { opacity: 1; }
@media (hover: none) { .session-workspace-copy { opacity: 1; } }
.session-workspace-copy > svg { width: 12px; height: 12px; }
.session-meta-pill { display: inline-flex; height: 22px; min-width: 0; flex: none; align-items: center; justify-content: center; gap: 5px; padding: 0 var(--space-2); border: 1px solid color-mix(in oklab, var(--border) 85%, transparent); border-radius: var(--radius-pill); background: color-mix(in oklab, var(--muted) 55%, transparent); color: var(--muted-foreground); font: inherit; font-size: var(--text-2xs); font-weight: var(--weight-medium); line-height: 1.15; text-align: center; white-space: nowrap; cursor: pointer; outline: none; transition: border-color var(--duration-hover) ease, background-color var(--duration-hover) ease, color var(--duration-hover) ease, transform var(--duration-press) var(--ease-out); }
.session-meta-pill:hover { border-color: color-mix(in oklab, var(--primary) 40%, var(--border)); background: color-mix(in oklab, var(--primary) 8%, var(--card)); color: var(--foreground); }
.session-meta-pill:active { transform: scale(.97); }
.session-meta-pill:focus-visible { outline: none; box-shadow: var(--focus-ring); }
.session-meta-pill > svg { width: 12px; height: 12px; flex: none; }
.session-meta-pill > span { min-width: 0; overflow: hidden; text-overflow: ellipsis; }
.session-branch-pill > svg { color: var(--primary-ink); }
.session-branch-pill > .session-branch-name { max-width: 120px; font-family: var(--font-mono); }
.session-branch-copy { flex: none; width: 20px; height: 20px; color: var(--muted-foreground); opacity: 0; transition: opacity var(--duration-fast) ease, background-color var(--duration-hover) ease, color var(--duration-hover) ease; }
.session-heading-meta:is(:hover, :focus-within) .session-branch-copy, .session-branch-copy:focus-visible { opacity: 1; }
@media (hover: none) { .session-branch-copy { opacity: 1; } }
.session-branch-copy > svg { width: 12px; height: 12px; }
.session-worktree-tag { flex: none; color: var(--primary-ink); font-family: var(--font-sans); font-size: var(--text-2xs); font-weight: var(--weight-medium); }
.session-worktree-tag::before { content: "·"; margin-right: 4px; color: var(--muted-foreground); }
.session-transcript-pill { border-color: color-mix(in oklab, var(--primary) 25%, var(--border)); background: color-mix(in oklab, var(--primary) 9%, transparent); color: var(--primary-ink); }
.session-meta-pill[aria-pressed="true"] { border-color: color-mix(in oklab, var(--primary) 45%, var(--border)); background: var(--primary-soft); color: var(--primary-ink); }
.session-error-pill { border-color: color-mix(in oklab, var(--danger) 32%, var(--border)); background: var(--danger-soft); color: color-mix(in oklab, var(--danger) 80%, var(--foreground)); }
.session-error-pill:hover { border-color: color-mix(in oklab, var(--danger) 48%, var(--border)); background: color-mix(in oklab, var(--danger) 14%, var(--card)); color: color-mix(in oklab, var(--danger) 80%, var(--foreground)); }
.session-error-pill > svg { color: currentcolor; }
.session-error-count { font-family: var(--font-mono); font-variant-numeric: tabular-nums; }
.session-context-pill[data-tone="warning"] { border-color: color-mix(in oklab, var(--warning) 36%, var(--border)); background: var(--warning-soft); color: color-mix(in oklab, var(--warning) 80%, var(--foreground)); }
.session-context-pill[data-tone="danger"] { border-color: color-mix(in oklab, var(--danger) 36%, var(--border)); background: var(--danger-soft); color: color-mix(in oklab, var(--danger) 80%, var(--foreground)); }
.session-context-pill:hover { border-color: currentcolor; }
.session-context-pill > svg { color: currentcolor; }
.session-context-percent { font-family: var(--font-mono); font-variant-numeric: tabular-nums; }
.session-cost-value { font-family: var(--font-mono); font-variant-numeric: tabular-nums; }
.session-change-counts { display: inline-flex; align-items: center; gap: 4px; font-family: var(--font-mono); font-variant-numeric: tabular-nums; }
.session-change-add { color: var(--success); }
.session-change-remove { color: var(--danger); }
.session-terminal-button { flex: none; }
@container session-header (max-width: 620px) {
  .session-workspace-label, .session-workspace-pill, .session-workspace-copy, .session-change-label { display: none; }
  .session-worktree-tag { display: none; }
}
@container session-header (max-width: 460px) {
  .session-heading-meta { display: none; }
}
@media (prefers-reduced-motion: reduce) {
  .session-meta-pill { transition: none; }
  .session-meta-pill:active { transform: none; }
}
</style>
