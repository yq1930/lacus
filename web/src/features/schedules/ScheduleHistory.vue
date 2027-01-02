<script setup lang="ts">
import { computed, nextTick, onBeforeUnmount, ref, useId, watch } from "vue"
import { RouterLink } from "vue-router"
import { useI18n } from "vue-i18n"
import { Copy, RefreshCw, X } from "lucide-vue-next"
import { copyText } from "../../clipboard"
import { useSecretMask } from "../../secret-mask"
import { readScheduleRuns, type ScheduleJob, type ScheduleRun, type ScheduleRunState } from "../../rpc/schedule"
import { useConnectionStore } from "../../stores/connection"
import { useToastStore } from "../../stores/toast"
import { formatElapsedSeconds, formatToolDuration } from "../session/transcript/timeline-time"
import { formatWhen } from "./schedule-form"
import { RUN_TONE, catchUpStart, runDetail } from "./run-state"

/** A scheduled task's runs, newest first, each with the Session it ran in. */
const { t, locale } = useI18n()
const connection = useConnectionStore()
const toast = useToastStore()
const shown = useSecretMask()
const id = useId()
const dialog = ref<HTMLDialogElement>()
const job = ref<ScheduleJob>()
const runs = ref<ScheduleRun[]>([])
const loading = ref(false)
const error = ref("")
const runsList = ref<HTMLElement>()
const highlightedRun = ref<string>()
let unmounted = false
type RunFilter = "all" | "succeeded" | "failed" | "running"
const stateFilter = ref<RunFilter>("all")
const FAILED_STATES = new Set<ScheduleRunState>(["failed", "timed_out", "lost"])
const RUNNING_STATES = new Set<ScheduleRunState>(["launching", "submitted", "running"])
const ACTIVE_REFRESH_MS = 3_000
let generation = 0
let refreshTimer: ReturnType<typeof setTimeout> | undefined

function stopRefresh(): void {
  clearTimeout(refreshTimer)
  refreshTimer = undefined
}

const completedCount = computed(() => runs.value.filter((run) => run.state === "completed").length)
const failedCount = computed(() => runs.value.filter((run) => FAILED_STATES.has(run.state)).length)
const successPercent = computed(() => runs.value.length === 0 ? 0 : Math.round(completedCount.value / runs.value.length * 100))
const averageDuration = computed(() => {
  const ended = runs.value.filter((run) => run.endedAt !== undefined)
  if (ended.length === 0) return 0
  const totalMs = ended.reduce((sum, run) => sum + Math.max(0, new Date(run.endedAt!).getTime() - new Date(run.createdAt).getTime()), 0)
  return totalMs / ended.length
})
const health = computed(() => ({
  runs: runs.value.length,
  success: successPercent.value,
  avg: formatToolDuration(averageDuration.value, locale.value),
  failed: failedCount.value,
}))
const filteredRuns = computed(() => runs.value.filter((run) => {
  if (stateFilter.value === "all") return true
  if (stateFilter.value === "succeeded") return run.state === "completed"
  if (stateFilter.value === "failed") return FAILED_STATES.has(run.state)
  return RUNNING_STATES.has(run.state)
}))
const uptimeRuns = computed(() => [...runs.value.slice(0, 24)].reverse())
const successTone = computed(() => successPercent.value >= 90 ? "success" : successPercent.value >= 70 ? "warning" : "danger")

function stripTone(state: ScheduleRunState): "success" | "danger" | "warning" | "primary" {
  if (state === "completed") return "success"
  if (FAILED_STATES.has(state)) return "danger"
  if (RUNNING_STATES.has(state)) return "primary"
  return "warning"
}

function uptimeLabel(run: ScheduleRun): string {
  const state = t(`schedules.states.${run.state}`)
  const when = run.window === "manual" ? t("schedules.manual") : formatWhen(new Date(run.window), locale.value)
  return `${state} · ${when}`
}

async function focusRun(runId: string): Promise<void> {
  stateFilter.value = "all"
  highlightedRun.value = runId
  await nextTick()
  if (unmounted) return
  const element = [...(runsList.value?.querySelectorAll<HTMLElement>(".history-run") ?? [])].find((item) => item.dataset.runId === runId)
  element?.scrollIntoView?.({ block: "nearest" })
}

async function load(): Promise<void> {
  const current = job.value
  if (current === undefined || connection.phase !== "connected") return
  stopRefresh()
  const request = ++generation
  loading.value = true
  error.value = ""
  try {
    const found = await connection.client.call("schedule.history", { job_id: current.id, limit: 50 }, readScheduleRuns)
    if (request === generation) {
      runs.value = found
      if (!unmounted && dialog.value?.open && found.some((run) => RUNNING_STATES.has(run.state))) {
        refreshTimer = setTimeout(() => { if (!unmounted && dialog.value?.open) void load() }, ACTIVE_REFRESH_MS)
      }
    }
  } catch (cause) {
    if (request === generation) error.value = cause instanceof Error ? cause.message : String(cause)
  } finally {
    if (request === generation) loading.value = false
  }
}

watch(() => connection.phase, (phase) => {
  if (phase !== "connected") {
    stopRefresh()
    return
  }
  if (!unmounted && dialog.value?.open && job.value !== undefined) void load()
})

async function open(target: ScheduleJob): Promise<void> {
  stopRefresh()
  const req = ++generation
  job.value = target
  runs.value = []
  stateFilter.value = "all"
  highlightedRun.value = undefined
  if (dialog.value && !dialog.value.open) dialog.value.showModal()
  await nextTick()
  if (req !== generation) return
  await load()
}

function close(): void {
  stopRefresh()
  ++generation
  loading.value = false
  highlightedRun.value = undefined
  dialog.value?.close()
}

function onDialogClick(event: MouseEvent): void {
  const element = dialog.value
  if (element === undefined || event.target !== element) return
  const box = element.getBoundingClientRect()
  if (box.width === 0 && box.height === 0) {
    close()
    return
  }
  if (event.clientX < box.left || event.clientX > box.right || event.clientY < box.top || event.clientY > box.bottom) close()
}

async function copyError(run: ScheduleRun): Promise<void> {
  const text = shown.value(runDetail(run, t) || t(`schedules.states.${run.state}`))
  try {
    await copyText(text)
    if (!unmounted) toast.push({ tone: "success", title: t("schedules.errorCopied") })
  } catch {
    if (!unmounted) toast.push({ tone: "danger", title: t("chat.copyFailed") })
  }
}

/** A catch-up's note: it made up for the window shown, starting when it says. */
function caughtUp(run: ScheduleRun): string | undefined {
  const start = catchUpStart(run)
  return start === undefined ? undefined : t("schedules.caughtUp", { time: formatWhen(start, locale.value) })
}

function duration(run: ScheduleRun): string | undefined {
  return run.endedAt === undefined ? undefined : formatElapsedSeconds(Math.max(0, new Date(run.endedAt).getTime() - new Date(run.createdAt).getTime()), locale.value)
}

onBeforeUnmount(() => {
  unmounted = true
  close()
})
defineExpose({ open })
</script>

<template>
  <dialog ref="dialog" class="ui-dialog schedule-history" data-size="lg" :aria-labelledby="id" @cancel.prevent="close" @click="onDialogClick">
    <header class="ui-dialog-header">
      <h2 :id="id" class="ui-dialog-title">{{ t("schedules.historyOf", { name: job?.name ?? "" }) }}</h2>
      <button type="button" class="ui-icon-button" data-variant="ghost" data-size="sm" :disabled="loading" :aria-label="t('schedules.refresh')" v-tooltip="t('schedules.refresh')" @click="load"><RefreshCw aria-hidden="true" /></button>
      <button type="button" class="ui-icon-button ui-dialog-close" data-variant="ghost" data-size="sm" :aria-label="t('common.close')" @click="close"><X aria-hidden="true" /></button>
    </header>
    <div v-if="runs.length" class="history-health">
      <div class="history-health-head">
        <span class="history-health-text">{{ t("schedules.historyHealth", health) }}</span>
        <span class="ui-badge" data-size="sm" :data-tone="successTone">{{ t("schedules.successRate", { percent: successPercent }) }}</span>
      </div>
      <div class="ui-progress" role="progressbar" :aria-label="t('schedules.historyHealth', health)" :aria-valuenow="health.success" aria-valuemin="0" aria-valuemax="100">
        <span :style="{ '--value': `${health.success}%` }" />
      </div>
      <div class="history-uptime" role="group" :aria-label="t('schedules.uptime')">
        <button v-for="run in uptimeRuns" :key="run.runId" type="button" class="history-uptime-block" :data-tone="stripTone(run.state)" :aria-label="uptimeLabel(run)" :title="uptimeLabel(run)" @click="focusRun(run.runId)" />
      </div>
    </div>
    <div v-if="runs.length" class="history-toolbar">
      <div class="ui-segmented history-filter" role="group" :aria-label="t('schedules.filter')">
        <button type="button" :aria-pressed="stateFilter === 'all'" @click="stateFilter = 'all'">{{ t("schedules.filterAll") }}</button>
        <button type="button" :aria-pressed="stateFilter === 'succeeded'" @click="stateFilter = 'succeeded'">{{ t("schedules.filterSucceeded") }}</button>
        <button type="button" :aria-pressed="stateFilter === 'failed'" @click="stateFilter = 'failed'">{{ t("schedules.filterFailed") }}</button>
        <button type="button" :aria-pressed="stateFilter === 'running'" @click="stateFilter = 'running'">{{ t("schedules.filterRunning") }}</button>
      </div>
    </div>
    <p v-if="error" class="ui-banner" data-tone="danger" role="alert">{{ error }}</p>
    <p v-else-if="!loading && runs.length === 0" class="history-empty">{{ t("schedules.noRuns") }}</p>
    <p v-else-if="!loading && filteredRuns.length === 0" class="history-empty">{{ t("schedules.noMatchingRuns") }}</p>
    <ol v-else ref="runsList" class="history-list">
      <li v-for="run in filteredRuns" :key="run.runId" class="history-run" :class="{ 'is-highlighted': highlightedRun === run.runId }" :data-run-id="run.runId">
        <span class="ui-badge" :data-tone="RUN_TONE[run.state]">{{ t(`schedules.states.${run.state}`) }}</span>
        <span class="history-when">{{ run.window === "manual" ? t("schedules.manual") : formatWhen(new Date(run.window), locale) }}</span>
        <span v-if="caughtUp(run)" class="history-meta">{{ caughtUp(run) }}</span>
        <span v-if="duration(run)" class="history-meta">{{ duration(run) }}</span>
        <button v-if="FAILED_STATES.has(run.state)" type="button" class="ui-icon-button history-copy-error" data-variant="ghost" data-size="xs" :aria-label="t('schedules.copyError')" v-tooltip="t('schedules.copyError')" @click="copyError(run)"><Copy aria-hidden="true" /></button>
        <RouterLink v-if="run.sessionId" class="history-session" :to="{ name: 'chat-session', params: { sessionId: run.sessionId } }" @click="close">{{ t("schedules.openSession") }}</RouterLink>
        <p v-if="runDetail(run, t)" class="history-detail">{{ shown(runDetail(run, t) ?? "") }}</p>
      </li>
    </ol>
  </dialog>
</template>

<style scoped>
.history-empty { margin: var(--space-6) 0 var(--space-2); color: var(--muted-foreground); font-size: var(--text-sm); text-align: center; }
.history-health { display: grid; gap: var(--space-2); margin-top: var(--space-4); padding: var(--space-3); border: 1px solid var(--border); border-radius: var(--radius-lg); background: var(--muted); }
.history-health-head { display: flex; flex-wrap: wrap; align-items: center; justify-content: space-between; gap: var(--space-2); }
.history-health-text { color: var(--fg-2); font-size: var(--text-xs); font-variant-numeric: tabular-nums; }
.history-uptime { display: flex; min-width: 0; align-items: stretch; gap: 2px; height: 14px; }
.history-uptime-block { min-width: 3px; max-width: 20px; flex: 1 1 0; padding: 0; border: 0; border-radius: 2px; background: var(--muted-foreground); cursor: pointer; transition: filter var(--duration-hover) ease; }
.history-uptime-block[data-tone="success"] { background: var(--success); }
.history-uptime-block[data-tone="danger"] { background: var(--danger); }
.history-uptime-block[data-tone="warning"] { background: var(--warning); }
.history-uptime-block[data-tone="primary"] { background: var(--primary); }
.history-uptime-block:hover { filter: brightness(1.12); }
.history-uptime-block:focus-visible { outline: none; box-shadow: var(--focus-ring); }
.history-toolbar { display: flex; flex-wrap: wrap; align-items: center; gap: var(--space-2); margin-top: var(--space-3); }
.history-filter { height: var(--control-sm); padding: 2px; border-radius: var(--control-sm-radius); }
.history-filter > button { height: 22px; padding: 0 var(--space-2); font-size: var(--text-xs); }
.history-list { display: grid; max-height: min(60vh, 520px); gap: 1px; margin: var(--space-4) calc(var(--space-2) * -1) 0; padding: 0; overflow-y: auto; list-style: none; }
.history-run { display: flex; flex-wrap: wrap; align-items: center; gap: var(--space-2) var(--space-3); padding: var(--space-2); border-radius: var(--control-sm-radius); font-size: var(--text-sm); }
.history-run:hover { background: var(--hover); }
.history-run.is-highlighted { background: var(--primary-soft); box-shadow: inset 0 0 0 1px color-mix(in oklab, var(--primary) 36%, transparent); }
.history-when { font-variant-numeric: tabular-nums; }
.history-meta { color: var(--muted-foreground); font-variant-numeric: tabular-nums; }
.history-copy-error { flex: none; color: var(--muted-foreground); }
.history-session { margin-left: auto; color: var(--primary-ink); text-decoration: none; }
.history-session:hover { text-decoration: underline; }
.history-detail { width: 100%; margin: 0; color: var(--muted-foreground); font-size: var(--text-xs); overflow-wrap: anywhere; }
@media (prefers-reduced-motion: reduce) { .history-uptime-block { transition: none; } }
</style>
