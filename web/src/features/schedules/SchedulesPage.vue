<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, ref, watch } from "vue"
import { RouterLink, useRoute } from "vue-router"
import { useI18n } from "vue-i18n"
import { CalendarClock, Copy, ExternalLink, History, LoaderCircle, Menu, Pencil, Play, Plus, Search, Trash2 } from "lucide-vue-next"
import ConfirmDialog from "../../components/ConfirmDialog.vue"
import RowActionMenu from "../../components/RowActionMenu.vue"
import { readAck } from "../../rpc/read"
import { readSavedJob, readScheduleJobs, readScheduleRun, type ScheduleJob, type ScheduleSpec } from "../../rpc/schedule"
import { useSecretMask } from "../../secret-mask"
import { useConnectionStore } from "../../stores/connection"
import { useSessionsStore, workspaceName } from "../../stores/sessions"
import { useToastStore } from "../../stores/toast"
import { useUiStore } from "../../stores/ui"
import ScheduleEditor from "./ScheduleEditor.vue"
import ScheduleHistory from "./ScheduleHistory.vue"
import { formFrom, formatWhen, weekdayName } from "./schedule-form"
import { RUN_TONE, runDetail } from "./run-state"
import { formatElapsedSeconds } from "../session/transcript/timeline-time"

/** Scheduled tasks: prompts the Scheduler sends to a Session on their schedule (Scheduler A.3). */
const { t, locale } = useI18n()
const shown = useSecretMask()
const route = useRoute()
const connection = useConnectionStore()
const toast = useToastStore()
const ui = useUiStore()
const sessions = useSessionsStore()
const editor = ref<InstanceType<typeof ScheduleEditor>>()
const history = ref<InstanceType<typeof ScheduleHistory>>()
const confirm = ref<InstanceType<typeof ConfirmDialog>>()
const jobs = ref<ScheduleJob[]>([])
const jobQuery = ref("")
const jobFilter = ref<"all" | "enabled" | "paused" | "failed">("all")
const foundJob = computed(() => jobs.value.find((job) => job.id === route.query.job)?.id)
watch(foundJob, (id) => {
  if (id === undefined) return
  const item = document.getElementById(`schedule-${id}`)
  item?.focus({ preventScroll: true })
  item?.scrollIntoView({ block: "nearest" })
}, { flush: "post" })
const loaded = ref(false)
const error = ref("")
const busy = ref<string>()
const runningNow = ref<string>()
const now = ref(Date.now())
const REFRESH_MS = 30_000
/** While a run is under way its state changes within seconds. */
const ACTIVE_REFRESH_MS = 3_000
let generation = 0
let unmounted = false
let timer: ReturnType<typeof setInterval> | undefined
let countdownTimer: ReturnType<typeof setInterval> | undefined
let soon: ReturnType<typeof setTimeout> | undefined
let dueReload: ReturnType<typeof setTimeout> | undefined
/** The latest runs last read; a change means a run made or used a Session the sidebar should show. */
let seenRuns: string | undefined

function scheduleCountdown(): void {
  clearInterval(countdownTimer)
  countdownTimer = undefined
  clearTimeout(dueReload)
  dueReload = undefined
  if (unmounted) return
  const target = nextTrigger.value?.at
  if (target === undefined) return
  const remaining = target - Date.now()
  if (remaining <= 60_000 && remaining > 0) {
    countdownTimer = setInterval(() => {
      if (unmounted) return
      now.value = Date.now()
      if (now.value >= target) {
        clearInterval(countdownTimer)
        countdownTimer = undefined
        void load()
      }
    }, 1_000)
  } else if (remaining > 60_000 && remaining <= REFRESH_MS + 60_000) {
    dueReload = setTimeout(() => {
      if (!unmounted) {
        now.value = Date.now()
        scheduleCountdown()
      }
    }, Math.max(1_000, remaining - 60_000))
  }
}

function message(cause: unknown): string {
  return cause instanceof Error && cause.message ? cause.message : String(cause)
}

async function load(): Promise<void> {
  if (unmounted) return
  const request = ++generation
  clearTimeout(soon)
  soon = undefined
  if (connection.phase !== "connected") return
  now.value = Date.now()
  try {
    const found = await connection.client.call("schedule.list", {}, readScheduleJobs)
    if (unmounted || request !== generation) return
    now.value = Date.now()
    jobs.value = found
    error.value = ""
    const runs = found.map((job) => `${job.lastRun?.runId}:${job.lastRun?.state}`).join()
    if (seenRuns !== undefined && runs !== seenRuns) void sessions.refresh()
    seenRuns = runs
    if (found.some((job) => job.lastRun !== undefined && ["launching", "submitted", "running"].includes(job.lastRun.state))) {
      soon = setTimeout(() => { if (!unmounted) void load() }, ACTIVE_REFRESH_MS)
    }
    scheduleCountdown()
  } catch (cause) {
    if (!unmounted && request === generation) error.value = message(cause)
  } finally {
    if (!unmounted && request === generation) loaded.value = true
  }
}

function describe(spec: ScheduleSpec): string {
  const form = formFrom(spec)
  // A stored zone other than the service's own follows the time it applies to.
  const time = form.tz === "" ? form.time : `${form.time} (${form.tz})`
  switch (form.frequency) {
    case "daily": return t("schedules.describe.daily", { time })
    case "weekdays": return t("schedules.describe.weekdays", { time })
    case "weekly": return t("schedules.describe.weekly", { day: weekdayName(form.weekday, locale.value), time })
    case "interval": return t(form.intervalUnit === "hours" ? "schedules.describe.hours" : "schedules.describe.minutes", { count: form.interval })
    case "once": return t("schedules.describe.once", { time: "at" in spec ? formatWhen(new Date(spec.at), locale.value) : form.at })
    case "cron": return t("schedules.describe.cron", { cron: "cron" in spec ? `${spec.cron}${spec.tz ? ` (${spec.tz})` : ""}` : form.cron })
  }
}

function jobFailed(job: ScheduleJob): boolean {
  return job.scheduleError !== undefined || (job.lastRun !== undefined && ["failed", "timed_out", "lost"].includes(job.lastRun.state))
}

const jobQueryText = computed(() => jobQuery.value.trim().toLocaleLowerCase())
const searchedJobs = computed(() => {
  const query = jobQueryText.value
  if (query === "") return jobs.value
  return jobs.value.filter((job) => [job.name, job.cwd, workspaceName(job.cwd), describe(job.schedule), job.prompt].some((text) => text.toLocaleLowerCase().includes(query)))
})
const jobFilterOptions = computed(() => [
  { value: "all" as const, label: t("schedules.filterAll"), count: searchedJobs.value.length },
  { value: "enabled" as const, label: t("schedules.enabled"), count: searchedJobs.value.filter((job) => job.enabled).length },
  { value: "paused" as const, label: t("schedules.paused"), count: searchedJobs.value.filter((job) => !job.enabled).length },
  { value: "failed" as const, label: t("schedules.states.failed"), count: searchedJobs.value.filter(jobFailed).length },
])
const visibleJobs = computed(() => {
  switch (jobFilter.value) {
    case "enabled": return searchedJobs.value.filter((job) => job.enabled)
    case "paused": return searchedJobs.value.filter((job) => !job.enabled)
    case "failed": return searchedJobs.value.filter(jobFailed)
    default: return searchedJobs.value
  }
})

const enabledCount = computed(() => jobs.value.filter((job) => job.enabled).length)
const pausedCount = computed(() => jobs.value.filter((job) => !job.enabled).length)
const failedCount = computed(() => jobs.value.filter(jobFailed).length)
const nextTrigger = computed(() => {
  const at = jobs.value
    .filter((job) => job.enabled && job.nextWindow !== undefined)
    .map((job) => new Date(job.nextWindow!).getTime())
    .filter((time) => Number.isFinite(time) && time > now.value)
    .sort((left, right) => left - right)[0]
  return at === undefined ? undefined : { at, text: formatElapsedSeconds(at - now.value, locale.value) }
})

function toggleFailedFilter(): void {
  jobFilter.value = jobFilter.value === "failed" ? "all" : "failed"
}

async function act(job: ScheduleJob, work: () => Promise<void>): Promise<void> {
  if (unmounted || busy.value !== undefined || connection.phase !== "connected") return
  busy.value = job.id
  try {
    await work()
  } catch (cause) {
    if (!unmounted) toast.push({ tone: "danger", title: t("schedules.actionFailed"), description: message(cause) })
  } finally {
    if (!unmounted) {
      busy.value = undefined
      await load()
    }
  }
}

function toggle(job: ScheduleJob): Promise<void> {
  return act(job, async () => { await connection.client.call("schedule.set_enabled", { job_id: job.id, enabled: !job.enabled }, readSavedJob) })
}

async function runNow(job: ScheduleJob): Promise<void> {
  if (unmounted || busy.value !== undefined || connection.phase !== "connected") return
  runningNow.value = job.id
  try {
    await act(job, async () => {
      const run = await connection.client.call("schedule.run_now", { job_id: job.id }, readScheduleRun)
      if (unmounted) return
      if (run.state === "skipped" || run.state === "missed") {
        const detail = runDetail(run, t)
        toast.push({ tone: "info", title: t("schedules.skipped"), description: detail === undefined ? undefined : shown.value(detail) })
      }
      else toast.push({ tone: "success", title: t("schedules.started"), description: job.name })
    })
  } finally {
    if (!unmounted && runningNow.value === job.id) runningNow.value = undefined
  }
}

async function remove(job: ScheduleJob): Promise<void> {
  if (!await confirm.value?.open(t("schedules.deleteConfirm", { name: job.name }), { confirmLabel: t("schedules.delete") })) return
  if (unmounted || connection.phase !== "connected") return
  await act(job, async () => { await connection.client.call("schedule.delete", { job_id: job.id }, readAck) })
}

function clone(job: ScheduleJob): void {
  void editor.value?.open(job, "", true)
}

/** A new task starts in the workspace of the Session last shown, unless that Session has no folder. */
function create(): void {
  const last = ui.lastSessionId === undefined ? undefined : sessions.byId.get(ui.lastSessionId)?.cwd
  void editor.value?.open(undefined, last === undefined || sessions.isScratch(last) ? "" : last)
}

watch(() => connection.phase, (phase) => { if (phase === "connected") void load() }, { immediate: true })
onMounted(() => { timer = setInterval(() => { now.value = Date.now(); void load() }, REFRESH_MS) })
onBeforeUnmount(() => {
  unmounted = true
  clearInterval(timer)
  clearInterval(countdownTimer)
  clearTimeout(soon)
  clearTimeout(dueReload)
  ++generation
})
</script>

<template>
  <section class="schedules-page">
    <header class="session-header" data-tauri-drag-region="deep">
      <button v-if="ui.shellMode === 'compact'" class="ui-icon-button session-nav" data-variant="ghost" data-size="md" type="button" :aria-label="t('sidebar.openMenu')" @click="ui.drawerOpen = true"><Menu aria-hidden="true" /></button>
      <h1>{{ t("schedules.title") }}</h1>
      <button v-if="jobs.length > 0" type="button" class="ui-button schedules-new" data-variant="secondary" data-size="sm" :disabled="connection.phase !== 'connected'" @click="create"><Plus aria-hidden="true" />{{ t("schedules.new") }}</button>
    </header>
    <div class="schedules-body app-scroll-viewport">
      <p v-if="error" class="ui-banner" data-tone="danger" role="alert">{{ error }}</p>
      <div v-if="loaded && jobs.length === 0 && !error" class="schedules-empty">
        <CalendarClock :size="28" aria-hidden="true" />
        <p>{{ t("schedules.empty") }}</p>
        <button type="button" class="ui-button" data-variant="primary" data-size="sm" :disabled="connection.phase !== 'connected'" @click="create"><Plus aria-hidden="true" />{{ t("schedules.new") }}</button>
      </div>
      <template v-else>
        <div v-if="jobs.length > 0" class="schedules-kpis" :aria-label="t('schedules.title')">
          <div class="schedule-kpi">
            <span class="schedule-kpi-label">{{ t("schedules.kpi.enabled") }}</span>
            <strong class="schedule-kpi-value schedule-kpi-primary">{{ enabledCount }}</strong>
          </div>
          <div class="schedule-kpi">
            <span class="schedule-kpi-label">{{ t("schedules.kpi.paused") }}</span>
            <strong class="schedule-kpi-value schedule-kpi-paused">{{ pausedCount }}</strong>
          </div>
          <button type="button" class="schedule-kpi schedule-kpi-button" :aria-pressed="jobFilter === 'failed'" @click="toggleFailedFilter">
            <span class="schedule-kpi-label">{{ t("schedules.kpi.failed") }}</span>
            <strong class="schedule-kpi-value schedule-kpi-danger">{{ failedCount }}</strong>
          </button>
          <div class="schedule-kpi">
            <span class="schedule-kpi-label">{{ t("schedules.kpi.next") }}</span>
            <strong class="schedule-kpi-value schedule-kpi-next" :title="nextTrigger ? formatWhen(new Date(nextTrigger.at), locale) : undefined">{{ nextTrigger?.text ?? "—" }}</strong>
          </div>
        </div>
        <div v-if="jobs.length > 0" class="schedules-toolbar">
          <label class="ui-field-wrap schedules-search">
            <Search aria-hidden="true" />
            <input v-model="jobQuery" class="ui-field" data-size="sm" type="search" :placeholder="t('schedules.searchPlaceholder')" :aria-label="t('schedules.searchPlaceholder')">
          </label>
          <div class="ui-segmented schedules-filter" role="group" :aria-label="t('schedules.title')">
            <button v-for="option in jobFilterOptions" :key="option.value" type="button" :aria-pressed="jobFilter === option.value" @click="jobFilter = option.value">
              {{ option.label }}<span class="ui-badge" data-size="sm">{{ option.count }}</span>
            </button>
          </div>
        </div>
        <p v-if="loaded && jobs.length > 0 && visibleJobs.length === 0" class="schedules-note" role="status">{{ t("schedules.noMatches") }}</p>
        <ul v-else class="schedule-list">
        <li v-for="job in visibleJobs" :id="`schedule-${job.id}`" :key="job.id" class="schedule-item" :data-enabled="job.enabled" tabindex="-1">
          <button type="button" class="schedule-main" @click="history?.open(job)">
            <strong class="schedule-name">{{ job.name }}</strong>
            <span class="schedule-meta">
              <span>{{ describe(job.schedule) }}</span>
              <span :title="job.cwd">{{ workspaceName(job.cwd) }}</span>
              <span v-if="job.scheduleError" class="schedule-problem">{{ shown(job.scheduleError) }}</span>
              <span v-else-if="!job.enabled">{{ t("schedules.paused") }}</span>
              <span v-else-if="job.nextWindow">{{ t("schedules.next", { time: formatWhen(new Date(job.nextWindow), locale) }) }}</span>
            </span>
            <span v-if="job.lastRun" class="schedule-last">
              <span class="ui-badge" data-size="sm" :data-tone="RUN_TONE[job.lastRun.state]">{{ t(`schedules.states.${job.lastRun.state}`) }}</span>
              <span>{{ formatWhen(new Date(job.lastRun.createdAt), locale) }}</span>
            </span>
          </button>
          <div class="schedule-actions">
            <RouterLink v-if="job.lastRun?.sessionId" class="ui-button schedule-open-session" data-size="sm" data-variant="ghost" :to="{ name: 'chat-session', params: { sessionId: job.lastRun.sessionId } }" :aria-label="t('schedules.openLatestSession')" v-tooltip="t('schedules.openLatestSession')"><ExternalLink aria-hidden="true" /><span class="schedule-open-session-label">{{ t("schedules.openLatestSession") }}</span></RouterLink>
            <button type="button" role="switch" class="ui-switch" :aria-checked="job.enabled" :aria-label="t('schedules.enabled')" v-tooltip="job.enabled ? t('schedules.pause') : t('schedules.resume')" :disabled="connection.phase !== 'connected' || busy !== undefined" @click="toggle(job)" />
            <button type="button" class="ui-button" data-variant="ghost" data-size="sm" :disabled="connection.phase !== 'connected' || busy !== undefined || !job.enabled" :aria-busy="runningNow === job.id" @click="runNow(job)">
              <LoaderCircle v-if="runningNow === job.id" class="is-spinning" aria-hidden="true" /><Play v-else aria-hidden="true" />{{ t("schedules.runNow") }}
            </button>
            <button type="button" class="ui-icon-button" data-variant="ghost" data-size="sm" :aria-label="t('schedules.edit')" v-tooltip="t('schedules.edit')" @click="editor?.open(job)"><Pencil aria-hidden="true" /></button>
            <RowActionMenu :label="t('schedules.more')">
              <button type="button" class="ui-menu-item" @click="history?.open(job)"><History aria-hidden="true" />{{ t("schedules.history") }}</button>
              <button type="button" class="ui-menu-item" :disabled="connection.phase !== 'connected' || busy !== undefined" @click="clone(job)"><Copy aria-hidden="true" />{{ t("schedules.clone") }}</button>
              <button type="button" class="ui-menu-item" data-tone="danger" :disabled="connection.phase !== 'connected' || busy !== undefined" @click="remove(job)"><Trash2 aria-hidden="true" />{{ t("schedules.delete") }}</button>
            </RowActionMenu>
          </div>
        </li>
        </ul>
      </template>
    </div>
    <ScheduleEditor ref="editor" @saved="load" />
    <ScheduleHistory ref="history" />
    <ConfirmDialog ref="confirm" />
  </section>
</template>

<style scoped>
.schedules-page { display: grid; min-width: 0; min-height: 0; grid-template-rows: auto minmax(0, 1fr); overflow: hidden; }
.schedules-new { grid-area: panel; }
.schedules-page > .session-header > h1 { grid-area: 1 / 2 / 3 / 4; }
.schedules-body { min-height: 0; overflow-y: auto; padding: var(--space-6) clamp(var(--space-4), 4vw, var(--space-8)); }
.schedules-body > * { max-width: 880px; margin-inline: auto; }
.schedules-empty { display: grid; justify-items: center; gap: var(--space-3); margin-top: 12vh; color: var(--muted-foreground); font-size: var(--text-sm); }
.schedules-empty p { margin: 0; }
.schedules-toolbar { display: flex; flex-wrap: wrap; align-items: center; gap: var(--space-2); margin-bottom: var(--space-4); }
.schedules-kpis { display: grid; grid-template-columns: repeat(4, minmax(0, 1fr)); gap: var(--space-2); margin-bottom: var(--space-4); }
.schedule-kpi { display: grid; gap: 2px; min-width: 0; padding: var(--space-3) var(--space-4); border: 1px solid var(--border); border-radius: var(--radius-lg); background: var(--card); color: inherit; font: inherit; text-align: left; }
.schedule-kpi-button { cursor: pointer; transition: border-color var(--duration-hover) ease, background-color var(--duration-hover) ease; }
.schedule-kpi-button:hover { border-color: var(--border-strong); background: var(--hover); }
.schedule-kpi-button:focus-visible { outline: none; box-shadow: var(--focus-ring); }
.schedule-kpi-button[aria-pressed="true"] { border-color: color-mix(in oklab, var(--danger) 42%, var(--border)); background: var(--danger-soft); }
.schedule-kpi-label { overflow: hidden; color: var(--muted-foreground); font-size: var(--text-xs); font-weight: var(--weight-medium); text-overflow: ellipsis; white-space: nowrap; }
.schedule-kpi-value { font-size: var(--text-subtitle); font-weight: var(--weight-semibold); font-variant-numeric: tabular-nums; line-height: var(--leading-tight); }
.schedule-kpi-primary { color: var(--primary-ink); }
.schedule-kpi-paused { color: var(--fg-2); }
.schedule-kpi-danger { color: var(--danger); }
.schedule-kpi-next { color: var(--primary-ink); font-size: var(--text-lg); }
.schedule-open-session { flex: none; }
@media (max-width: 720px) {
  .schedules-kpis { grid-template-columns: repeat(2, minmax(0, 1fr)); }
  .schedule-open-session-label { display: none; }
  .schedule-item { flex-wrap: wrap; }
  .schedule-actions { width: 100%; justify-content: flex-end; }
}
.schedules-search { min-width: 180px; flex: 1 1 220px; max-width: 320px; }
.schedules-filter { height: var(--control-sm); padding: 2px; }
.schedules-filter > button { height: 22px; gap: 5px; padding: 0 var(--space-2); font-size: var(--text-xs); }
.schedules-filter .ui-badge { min-width: 16px; height: 16px; padding: 0 4px; font-size: var(--text-2xs); }
.schedules-note { margin: 0; color: var(--muted-foreground); font-size: var(--text-sm); }
.schedule-list { display: grid; gap: var(--space-2); padding: 0; list-style: none; }
.schedule-item { display: flex; align-items: center; gap: var(--space-3); padding: var(--space-3) var(--space-3) var(--space-3) var(--space-4); border: 1px solid var(--border); border-radius: var(--radius-lg); background: var(--card); }
.schedule-item:focus-visible { outline: 2px solid var(--ring); outline-offset: 2px; }
.schedule-item[data-enabled="false"] .schedule-main { opacity: .6; }
.schedule-main { display: grid; min-width: 0; flex: 1; gap: 4px; padding: 0; border: 0; background: none; color: inherit; font: inherit; text-align: left; cursor: pointer; }
.schedule-name { overflow: hidden; font-size: var(--text-sm); font-weight: var(--weight-medium); text-overflow: ellipsis; white-space: nowrap; }
.schedule-meta, .schedule-last { display: flex; min-width: 0; flex-wrap: wrap; align-items: center; gap: 2px var(--space-3); color: var(--muted-foreground); font-size: var(--text-xs); }
.schedule-problem { color: var(--danger); }
.schedule-actions { display: flex; flex: none; align-items: center; gap: var(--space-2); }
</style>
