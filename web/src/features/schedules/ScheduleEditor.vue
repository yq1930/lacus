<script setup lang="ts">
import { computed, nextTick, onBeforeUnmount, ref, useId } from "vue"
import { useI18n } from "vue-i18n"
import { FolderOpen } from "lucide-vue-next"
import UiSelect, { type UiSelectEntry, type UiSelectOption } from "../../components/UiSelect.vue"
import { canChooseWorkspace, chooseWorkspace } from "../../desktop"
import { useDialogImeGuard } from "../../components/dialog-ime"
import type { PermissionPreset } from "../../rpc/protocol"
import { RpcError } from "../../rpc/client"
import { readSavedJob, readScheduleJobs, type ScheduleJob, type ScheduleMode } from "../../rpc/schedule"
import { useConnectionStore } from "../../stores/connection"
import { useModelsStore } from "../../stores/models"
import { useSessionsStore, workspaceName } from "../../stores/sessions"
import { formFrom, specFrom, weekdayName, zoned, type Frequency, type ScheduleForm } from "./schedule-form"
import { formatModelPriceMeta, formatPriceNumber } from "../session/composer/model-meta"

/** Creates or edits a scheduled task; saving replaces its authority with the host's (Scheduler §3.3). */
const emit = defineEmits<{ saved: [job: ScheduleJob] }>()
const { t, locale } = useI18n()
const ime = useDialogImeGuard()
const connection = useConnectionStore()
const models = useModelsStore()
const sessions = useSessionsStore()
const id = useId()
const dialog = ref<HTMLDialogElement>()
const nameField = ref<HTMLInputElement>()
const editing = ref<ScheduleJob>()
const name = ref("")
const prompt = ref("")
const cwd = ref("")
const form = ref<ScheduleForm>(formFrom(undefined))
const policy = ref<PermissionPreset>("read-only")
const model = ref("")
const mode = ref<ScheduleMode>("create")
const maxRunMinutes = ref(60)
const catchUp = ref(true)
const enabled = ref(true)
const saving = ref(false)
const error = ref("")
const initialPolicy = ref<PermissionPreset>()
const conflictLatest = ref<ScheduleJob>()
let generation = 0

/**
 * A run's approval waits for the operator until the run's time limit, and a job without a policy runs read-only
 * (Scheduler §3.3). A save from here is capped at the host's default policy, workspace-write in Lacus, so the form
 * offers the two presets at or below it and keeps a job's higher one, which the `schedule` tool may have saved, on show.
 */
const OFFERED: readonly PermissionPreset[] = ["read-only", "workspace-write"]
/** Presets above the host's workspace-write save cap (Scheduler §3.3); `ask` is below it. */
const OVER_CAP: readonly PermissionPreset[] = ["auto", "full-access"]
const POLICY_LABELS: Record<PermissionPreset, string> = {
  "read-only": "schedules.policies.readOnly",
  ask: "composer.mode.ask",
  "workspace-write": "schedules.policies.workspaceWrite",
  auto: "composer.mode.auto",
  "full-access": "schedules.policies.fullAccess",
}
const policies = computed(() => {
  const list: PermissionPreset[] = [...OFFERED]
  if (initialPolicy.value !== undefined && !list.includes(initialPolicy.value)) list.push(initialPolicy.value)
  if (!list.includes(policy.value)) list.push(policy.value)
  return list
})
const policyOverCap = computed(() => OVER_CAP.includes(policy.value))
const spec = computed(() => specFrom(form.value))
const workspaces = computed(() => sessions.folders.flatMap((workspace) => workspace.cwd || []))
const weekdays = computed(() => [1, 2, 3, 4, 5, 6, 0].map((day) => ({ day, label: weekdayName(day, locale.value) })))
const modelChoices = computed(() => (models.providers ?? []).map((provider) => ({
  name: provider.name,
  models: provider.models.map((entry) => ({ key: `${provider.providerId}\n${entry.id}`, name: entry.name, model: entry })),
})))
const workspaceOptions = computed<UiSelectOption[]>(() => workspaces.value.map((path) => ({ value: path, label: workspaceName(path), description: path })))
const frequencyOptions = computed<UiSelectOption[]>(() => (['daily', 'weekdays', 'weekly', 'interval', 'once', 'cron'] as const).map((frequency) => ({ value: frequency, label: t(`schedules.frequencies.${frequency}`) })))
const weekdayOptions = computed<UiSelectOption[]>(() => weekdays.value.map((weekday) => ({ value: String(weekday.day), label: weekday.label })))
const intervalUnitOptions = computed<UiSelectOption[]>(() => [
  { value: "minutes", label: t("schedules.minutes") },
  { value: "hours", label: t("schedules.hours") },
])
const policyOptions = computed<UiSelectOption[]>(() => policies.value.map((preset) => ({ value: preset, label: t(POLICY_LABELS[preset]) })))
const modelOptions = computed<UiSelectEntry[]>(() => {
  const entries: UiSelectEntry[] = [{ value: "", label: t("schedules.defaultModel") }]
  if (model.value !== "" && !modelChoices.value.some((group) => group.models.some((entry) => entry.key === model.value))) {
    entries.push({ value: model.value, label: model.value.split("\n")[1] ?? model.value })
  }
  entries.push(...modelChoices.value.map((group) => ({
    label: group.name,
    options: group.models.map((entry) => {
      const meta = formatModelPriceMeta(entry.model)
      return { value: entry.key, label: entry.name, ...(meta === undefined ? {} : { meta }) }
    }),
  })))
  return entries
})
const selectedModel = computed(() => {
  if (model.value === "") return undefined
  for (const group of modelChoices.value) for (const entry of group.models) if (entry.key === model.value) return entry.model
  return undefined
})
const expensiveModel = computed(() => {
  const entry = selectedModel.value
  if (entry === undefined || entry.price === undefined || entry.price.input < 2) return undefined
  return { name: entry.name, input: entry.price.input }
})
const DOW_NAMES: Record<string, number> = {
  SUN: 0, MON: 1, TUE: 2, WED: 3, THU: 4, FRI: 5, SAT: 6,
}

function parseCronToken(token: string, dow: boolean): number {
  const cleaned = token.trim().toUpperCase()
  if (dow && cleaned in DOW_NAMES) return DOW_NAMES[cleaned]!
  const parsed = Number(cleaned)
  if (dow && parsed === 7) return 0
  return parsed
}

function cronFieldCount(field: string, min: number, max: number, dow = false): number {
  const values = new Set<number>()
  for (const part of field.split(",")) {
    const piece = part.trim()
    if (piece === "") continue
    const [rangePart = "", stepPart] = piece.split("/")
    const step = stepPart === undefined ? 1 : Math.max(1, Math.floor(Number(stepPart) || 1))
    let start: number
    let end: number
    if (rangePart === "*") {
      start = min
      end = max
    } else if (rangePart.includes("-")) {
      const [low, high] = rangePart.split("-")
      start = parseCronToken(low ?? "", dow)
      end = parseCronToken(high ?? "", dow)
    } else {
      start = parseCronToken(rangePart, dow)
      end = stepPart === undefined ? start : max
    }
    if (!Number.isFinite(start) || !Number.isFinite(end)) continue
    if (dow && start > end) {
      for (let value = start; value <= max; value += step) values.add(value)
      for (let value = min; value <= end; value += step) values.add(value)
      continue
    }
    const low = Math.max(min, Math.min(start, end))
    const high = Math.min(max, Math.max(start, end))
    for (let value = low; value <= high; value += step) values.add(value)
  }
  return values.size
}
function minuteFieldCount(field: string): number {
  return Math.max(1, cronFieldCount(field, 0, 59))
}
function hourFieldCount(field: string): number {
  return Math.max(1, cronFieldCount(field, 0, 23))
}
const highFrequency = computed(() => {
  if (form.value.frequency === "interval") {
    const minutes = Math.round(form.value.interval) * (form.value.intervalUnit === "hours" ? 60 : 1)
    return Number.isFinite(minutes) && minutes >= 1 && minutes <= 60
  }
  if (form.value.frequency === "cron") {
    const fields = form.value.cron.trim().split(/\s+/)
    if (fields.length !== 5) return false
    const runsPerActiveDay = minuteFieldCount(fields[0]!) * hourFieldCount(fields[1]!)
    const domRestricted = fields[2] !== "*" && fields[2] !== "?"
    const dowRestricted = fields[4] !== "*" && fields[4] !== "?"
    const domParsed = domRestricted ? cronFieldCount(fields[2]!, 1, 31) : 0
    const dowParsed = dowRestricted ? cronFieldCount(fields[4]!, 0, 6, true) : 0
    const domCoverage = domRestricted && domParsed > 0 ? Math.min(1, domParsed / 30) : 1
    const dowCoverage = dowRestricted && dowParsed > 0 ? Math.min(1, dowParsed / 7) : 1
    const averagePerDay = runsPerActiveDay * domCoverage * dowCoverage
    return averagePerDay >= 12
  }
  return false
})
const costTip = computed(() => {
  if (!highFrequency.value) return undefined
  const reuse = mode.value === "reuse"
  const expensive = expensiveModel.value
  if (reuse && expensive !== undefined) return t("schedules.costTipReuseExpensive", { model: expensive.name, price: formatPriceNumber(expensive.input) })
  if (reuse) return t("schedules.costTipReuse")
  if (expensive !== undefined) return t("schedules.costTipExpensive", { model: expensive.name, price: formatPriceNumber(expensive.input) })
  return undefined
})
const modeOptions = computed<UiSelectOption[]>(() => [
  { value: "create", label: t("schedules.modes.create") },
  { value: "reuse", label: t("schedules.modes.reuse") },
])
const CRON_PRESETS = [
  { key: "weekdays", cron: "0 9 * * 1-5" },
  { key: "daily", cron: "0 8 * * *" },
  { key: "every30m", cron: "*/30 * * * *" },
  { key: "mondays", cron: "0 9 * * 1" },
] as const
const valid = computed(() => name.value.trim() !== "" && prompt.value.trim() !== "" && cwd.value.trim() !== "" && spec.value !== undefined && maxRunMinutes.value >= 1 && !policyOverCap.value)

async function open(job?: ScheduleJob, folder = "", clone = false): Promise<void> {
  const req = ++generation
  editing.value = clone ? undefined : job
  conflictLatest.value = undefined
  name.value = job === undefined ? "" : clone ? t("schedules.copyName", { name: job.name }) : job.name
  prompt.value = job?.prompt ?? ""
  cwd.value = job?.cwd ?? folder
  form.value = formFrom(job?.schedule)
  const rawPolicy = job?.policy ?? "read-only"
  policy.value = clone && OVER_CAP.includes(rawPolicy) ? "workspace-write" : rawPolicy
  initialPolicy.value = clone ? undefined : policy.value
  model.value = job?.model === undefined ? "" : `${job.model.providerId}\n${job.model.modelId}`
  mode.value = job?.mode ?? "create"
  maxRunMinutes.value = job?.maxRunMinutes ?? 60
  catchUp.value = job?.catchUp ?? true
  enabled.value = job?.enabled ?? true
  saving.value = false
  ime.composing.value = false
  error.value = ""
  if (dialog.value && !dialog.value.open) dialog.value.showModal()
  await nextTick()
  if (req !== generation || dialog.value?.open !== true) return
  nameField.value?.focus()
  if (models.available) void models.load().catch(() => undefined)
}

function loadLatestConflict(): void {
  const latest = conflictLatest.value
  if (latest === undefined) return
  void open(latest, latest.cwd, false)
}

function close(force = false): void {
  if (!force && saving.value) return
  ++generation
  dialog.value?.close()
}

async function pickFolder(): Promise<void> {
  const request = generation
  const chosen = await chooseWorkspace(cwd.value).catch(() => null)
  if (chosen && request === generation) cwd.value = chosen
}

async function save(): Promise<void> {
  const schedule = spec.value
  if (!valid.value || saving.value || conflictLatest.value !== undefined || connection.phase !== "connected" || schedule === undefined) return
  const request = generation
  const [providerId, modelId] = model.value.split("\n")
  saving.value = true
  error.value = ""
  try {
    const job = await connection.client.call("schedule.save", {
      job: {
        ...(editing.value === undefined ? {} : { id: editing.value.id }),
        name: name.value.trim(),
        prompt: prompt.value,
        cwd: cwd.value.trim(),
        schedule,
        mode: mode.value,
        policy: policy.value,
        ...(providerId && modelId ? { model: { providerId, modelId } } : editing.value !== undefined ? { model: null } : {}),
        max_run_minutes: Math.round(maxRunMinutes.value),
        catch_up: catchUp.value,
        enabled: enabled.value,
      },
      ...(editing.value === undefined ? {} : { revision: editing.value.revision }),
    }, readSavedJob)
    if (request !== generation) return
    conflictLatest.value = undefined
    saving.value = false
    emit("saved", job)
    close()
  } catch (cause) {
    if (request !== generation) return
    const conflict = cause instanceof RpcError && cause.appError === "schedule_conflict"
    error.value = conflict ? t("schedules.conflict") : cause instanceof Error ? cause.message : String(cause)
    if (conflict && editing.value !== undefined) {
      const jobId = editing.value.id
      try {
        const jobs = await connection.client.call("schedule.list", {}, readScheduleJobs)
        if (request === generation && editing.value?.id === jobId) {
          const latest = jobs.find((job) => job.id === jobId)
          if (latest !== undefined) conflictLatest.value = latest
        }
      } catch {
        // The conflict message stands; saving again conflicts until the list can be read.
      }
    }
  } finally {
    if (request === generation) saving.value = false
  }
}

onBeforeUnmount(() => close(true))
defineExpose({ open })
</script>

<template>
  <dialog ref="dialog" class="ui-dialog schedule-editor" data-size="lg" :aria-labelledby="id" @cancel="ime.cancel($event, close)" @compositionstart="ime.onCompositionStart" @compositionend="ime.onCompositionEnd" @focusout="ime.composing.value = false">
    <form @keydown="ime.onFormKeydown" @submit.prevent="save">
      <header class="ui-dialog-header"><h2 :id="id" class="ui-dialog-title">{{ editing ? t("schedules.editTitle") : t("schedules.new") }}</h2></header>
      <div class="schedule-fields">
        <label><span class="ui-label">{{ t("schedules.name") }}</span><input ref="nameField" v-model="name" class="ui-field" maxlength="256" required @compositionstart="ime.onCompositionStart" @compositionend="ime.onCompositionEnd" /></label>
        <label><span class="ui-label">{{ t("schedules.prompt") }}</span><textarea v-model="prompt" class="ui-field" rows="4" required @compositionstart="ime.onCompositionStart" @compositionend="ime.onCompositionEnd" /></label>
        <div>
          <span class="ui-label">{{ t("schedules.workspace") }}</span>
          <span class="schedule-row">
            <input v-model="cwd" class="ui-field" spellcheck="false" required :aria-label="t('schedules.workspace')" @compositionstart="ime.onCompositionStart" @compositionend="ime.onCompositionEnd" />
            <UiSelect v-if="workspaces.length" class="schedule-workspace-picker" size="md" :model-value="workspaces.includes(cwd) ? cwd : ''" :options="workspaceOptions" :placeholder="t('schedules.chooseFolder')" :aria-label="t('schedules.workspace')" @change="cwd = $event" />
            <button v-if="canChooseWorkspace" type="button" class="ui-icon-button" data-variant="secondary" data-size="md" :aria-label="t('schedules.chooseFolder')" v-tooltip="t('schedules.chooseFolder')" @click="pickFolder"><FolderOpen aria-hidden="true" /></button>
          </span>
        </div>
        <div>
          <span class="ui-label">{{ t("schedules.frequency") }}</span>
          <span class="schedule-row">
            <UiSelect :model-value="form.frequency" :options="frequencyOptions" size="md" :aria-label="t('schedules.frequency')" @update:model-value="form.frequency = $event as Frequency" />
            <UiSelect v-if="form.frequency === 'weekly'" :model-value="String(form.weekday)" :options="weekdayOptions" size="md" :aria-label="t('schedules.weekday')" @update:model-value="form.weekday = Number($event)" />
            <input v-if="['daily', 'weekdays', 'weekly'].includes(form.frequency)" v-model="form.time" class="ui-field" type="time" :aria-label="t('schedules.time')" required />
            <template v-else-if="form.frequency === 'interval'">
              <input v-model.number="form.interval" class="ui-field" type="number" min="1" :aria-label="t('schedules.interval')" required />
              <UiSelect :model-value="form.intervalUnit" :options="intervalUnitOptions" size="md" :aria-label="t('schedules.interval')" @update:model-value="form.intervalUnit = $event as ScheduleForm['intervalUnit']" />
            </template>
            <input v-else-if="form.frequency === 'once'" v-model="form.at" class="ui-field" type="datetime-local" :aria-label="t('schedules.at')" required />
            <input v-else-if="form.frequency === 'cron'" v-model="form.cron" class="ui-field" spellcheck="false" placeholder="0 9 * * 1-5" :aria-label="t('schedules.cron')" required @compositionstart="ime.onCompositionStart" @compositionend="ime.onCompositionEnd" />
          </span>
          <div v-if="form.frequency === 'cron'" class="schedule-cron-presets" role="group" :aria-label="t('schedules.cronPresetsLabel')">
            <button v-for="preset in CRON_PRESETS" :key="preset.key" type="button" class="ui-chip" :aria-pressed="form.cron.trim().replace(/\s+/g, ' ') === preset.cron" @click="form.cron = preset.cron">{{ t(`schedules.cronPresets.${preset.key}`) }}</button>
          </div>
          <p v-if="zoned(form.frequency) && form.tz !== ''" class="ui-field-hint">{{ t("schedules.timeZone", { tz: form.tz }) }}</p>
        </div>
        <div class="schedule-grid">
          <label>
            <span class="ui-label">{{ t("schedules.permission") }}</span>
            <UiSelect :model-value="policy" :options="policyOptions" size="md" :aria-label="t('schedules.permission')" :aria-describedby="`${id}-policy`" @update:model-value="policy = $event as PermissionPreset" />
          </label>
          <label>
            <span class="ui-label">{{ t("schedules.model") }}</span>
            <UiSelect v-model="model" :options="modelOptions" size="md" searchable :aria-label="t('schedules.model')" />
          </label>
          <label>
            <span class="ui-label">{{ t("schedules.session") }}</span>
            <UiSelect :model-value="mode" :options="modeOptions" size="md" :aria-label="t('schedules.session')" @update:model-value="mode = $event as ScheduleMode" />
          </label>
          <label>
            <span class="ui-label">{{ t("schedules.maxRun") }}</span>
            <input v-model.number="maxRunMinutes" class="ui-field" type="number" min="1" required />
          </label>
        </div>
        <p :id="`${id}-policy`" class="ui-field-hint">{{ t("schedules.approvalHint") }}</p>
        <p v-if="policyOverCap" class="ui-banner" data-tone="warning" role="status">{{ t("schedules.policyCapHint") }}</p>
        <p v-if="costTip" class="schedule-cost-tip" role="status">{{ costTip }}</p>
        <div>
          <label class="ui-choice schedule-check"><input v-model="catchUp" class="ui-check" type="checkbox" :aria-describedby="`${id}-catch-up`" />{{ t("schedules.catchUp") }}</label>
          <p :id="`${id}-catch-up`" class="ui-field-hint schedule-check-hint">{{ t("schedules.catchUpHint") }}</p>
        </div>
        <label class="ui-choice schedule-check"><input v-model="enabled" class="ui-check" type="checkbox" />{{ t("schedules.enabled") }}</label>
        <p v-if="error" class="ui-banner" data-tone="danger" role="alert">{{ error }}</p>
      </div>
      <footer class="ui-dialog-footer">
        <button v-if="conflictLatest !== undefined" type="button" class="ui-button" data-variant="secondary" :disabled="saving" @click="loadLatestConflict">{{ t("schedules.loadLatest") }}</button>
        <button type="button" class="ui-button" data-variant="secondary" @click="close()">{{ t("common.cancel") }}</button>
        <button class="ui-button" data-variant="primary" :disabled="!valid || saving || conflictLatest !== undefined || connection.phase !== 'connected'">{{ t("common.save") }}</button>
      </footer>
    </form>
  </dialog>
</template>

<style scoped>
.schedule-fields { display: grid; gap: var(--space-3); margin-top: var(--space-4); }
.schedule-fields label:not(.ui-choice) { display: block; }
.schedule-row { display: flex; gap: var(--space-2); }
.schedule-row > .ui-field { min-width: 0; flex: 1; }
.schedule-row > .ui-select { min-width: 0; flex: 1; }
.schedule-row > .schedule-workspace-picker { flex: 0 1 11rem; }
.schedule-cron-presets { display: flex; flex-wrap: wrap; gap: 4px; margin-top: var(--space-2); }
.schedule-grid { display: grid; grid-template-columns: repeat(2, minmax(0, 1fr)); gap: var(--space-3); }
.schedule-check { font-size: var(--text-sm); }
.schedule-check-hint { margin: var(--space-1) 0 0 calc(16px + 10px); }
.schedule-cost-tip { margin: 0; padding: var(--space-2) var(--space-3); border: 1px solid color-mix(in oklab, var(--warning) 36%, var(--border)); border-radius: var(--control-md-radius); background: color-mix(in oklab, var(--primary-soft) 55%, var(--card)); color: var(--fg-2); font-size: var(--text-xs); line-height: var(--leading-snug); }
@media (max-width: 560px) { .schedule-grid { grid-template-columns: minmax(0, 1fr); } }
</style>
