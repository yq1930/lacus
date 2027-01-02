<script setup lang="ts">
import { computed, onBeforeUnmount, ref, watch } from "vue"
import { RouterLink, useRoute } from "vue-router"
import { useI18n } from "vue-i18n"
import { LoaderCircle, Menu, Play, Search, Workflow, X } from "lucide-vue-next"
import UiSelect, { type UiSelectOption } from "../../components/UiSelect.vue"
import { RpcError } from "../../rpc/client"
import { readPlugins } from "../../rpc/general-settings"
import { readAck } from "../../rpc/read"
import { readInstalledRuntime, readRuntimes, readWorkflowListing, readWorkflowRuns, readWorkflowSettings, runActive, withProjectEnabled, type RuntimeEntry, type WorkflowDefinition, type WorkflowListing, type WorkflowRun } from "../../rpc/workflow"
import { useSecretMask } from "../../secret-mask"
import { useConnectionStore } from "../../stores/connection"
import { useSessionsStore, workspaceName } from "../../stores/sessions"
import { useToastStore } from "../../stores/toast"
import { useUiStore } from "../../stores/ui"
import { recentlyComposing } from "../../components/dialog-ime"
import { formatWhen } from "../schedules/schedule-form"
import WorkflowRunDialog from "./WorkflowRunDialog.vue"
import WorkflowStartDialog from "./WorkflowStartDialog.vue"
import { RUN_TONE, megabytes } from "./workflow-state"

type Phase = "loading" | "missing" | "off" | "failed" | "runtime" | "starting" | "ready"

/** Workflows: definitions a workspace sees, their runs, and the Node runtime they need (Workflow A.3, RuntimeManager §5). */
const { t, locale } = useI18n()
const shown = useSecretMask()
const route = useRoute()
const connection = useConnectionStore()
const sessions = useSessionsStore()
const toast = useToastStore()
const ui = useUiStore()
const starter = ref<InstanceType<typeof WorkflowStartDialog>>()
const viewer = ref<InstanceType<typeof WorkflowRunDialog>>()
const phase = ref<Phase>("loading")
const pluginError = ref("")
const runtime = ref<RuntimeEntry>()
const listing = ref<WorkflowListing>()
const runs = ref<WorkflowRun[]>([])
const runQuery = ref("")
const runFilter = ref<"all" | "running" | "failed" | "completed">("all")
const error = ref("")
const busy = ref<string>()
const workspaces = computed(() => sessions.folders.flatMap((workspace) => workspace.cwd || []))
const cwd = ref(initialWorkspace())
const workspaceOptions = computed<UiSelectOption[]>(() => {
  const options = workspaces.value.map((path) => ({ value: path, label: workspaceName(path) }))
  if (cwd.value !== "" && !workspaces.value.includes(cwd.value)) options.push({ value: cwd.value, label: workspaceName(cwd.value) })
  return options
})
const reportSession = computed(() => typeof route.query.session === "string" ? sessions.byId.get(route.query.session) : undefined)
const ordered = computed(() => [...runs.value].sort((a, b) => b.createdAt.localeCompare(a.createdAt)))
const runQueryText = computed(() => runQuery.value.trim().toLocaleLowerCase())
const searchedRuns = computed(() => {
  const query = runQueryText.value
  if (query === "") return ordered.value
  return ordered.value.filter((run) => [run.name, run.runId, run.cwd, workspaceName(run.cwd)].some((text) => text.toLocaleLowerCase().includes(query)))
})
const runFilterOptions = computed(() => [
  { value: "all" as const, label: t("workflows.filterAll"), count: searchedRuns.value.length },
  { value: "running" as const, label: t("workflows.states.running"), count: searchedRuns.value.filter((run) => run.state === "running" || run.state === "stopping").length },
  { value: "failed" as const, label: t("workflows.states.failed"), count: searchedRuns.value.filter((run) => run.state === "failed" || run.state === "interrupted").length },
  { value: "completed" as const, label: t("workflows.states.completed"), count: searchedRuns.value.filter((run) => run.state === "completed").length },
])
const visibleRuns = computed(() => {
  switch (runFilter.value) {
    case "running": return searchedRuns.value.filter((run) => run.state === "running" || run.state === "stopping")
    case "failed": return searchedRuns.value.filter((run) => run.state === "failed" || run.state === "interrupted")
    case "completed": return searchedRuns.value.filter((run) => run.state === "completed")
    default: return searchedRuns.value
  }
})
const download = computed(() => {
  const progress = runtime.value?.status === "acquiring" ? runtime.value.progress : undefined
  if (progress?.step !== "download" || progress.received === undefined) return undefined
  return { received: progress.received, total: progress.total }
})
const downloadPercent = computed(() => {
  const current = download.value
  if (current === undefined || current.total === undefined || !(current.total > 0)) return 0
  return Math.min(100, Math.max(0, Math.round(current.received * 100 / current.total)))
})
const downloadValue = computed(() => {
  const current = download.value
  if (current === undefined || current.total === undefined || !(current.total > 0)) return 0
  return Math.min(current.received, current.total)
})
let generation = 0
let unmounted = false
let soon: ReturnType<typeof setTimeout> | undefined

function initialWorkspace(): string {
  if (typeof route.query.cwd === "string" && route.query.cwd !== "") return route.query.cwd
  const last = ui.lastSessionId === undefined ? undefined : sessions.byId.get(ui.lastSessionId)?.cwd
  return last !== undefined && !sessions.isScratch(last) ? last : workspaces.value[0] ?? ""
}

function message(cause: unknown): string {
  return cause instanceof Error && cause.message ? cause.message : String(cause)
}

function later(milliseconds: number): void {
  if (unmounted) return
  clearTimeout(soon)
  soon = setTimeout(() => { if (!unmounted) void refresh() }, milliseconds)
}

/** Where the Workflow plugin is: absent, off, failed, waiting for its runtime, or running. */
async function readPlugin(): Promise<{ off: boolean; status?: string; error?: string } | undefined> {
  if (!connection.supports("plugin.list")) return { off: false, status: "running" }
  return (await connection.client.call("plugin.list", {}, readPlugins)).find((plugin) => plugin.name === "workflow")
}

async function refresh(): Promise<void> {
  if (unmounted || connection.phase !== "connected") return
  const request = ++generation
  clearTimeout(soon)
  try {
    const plugin = await readPlugin()
    if (unmounted || request !== generation) return
    if (plugin === undefined || plugin.off || plugin.status === "off") {
      error.value = ""
      phase.value = plugin === undefined ? "missing" : "off"
      return
    }
    if (plugin.status === "failed") {
      error.value = ""
      phase.value = "failed"
      pluginError.value = plugin.error ?? ""
      return
    }
    if (plugin.status !== "running") {
      const node = connection.supports("runtime.list") ? (await connection.client.call("runtime.list", {}, readRuntimes)).find((entry) => entry.name === "node") : undefined
      if (unmounted || request !== generation) return
      error.value = ""
      runtime.value = node
      phase.value = node === undefined || node.status === "ready" ? "starting" : "runtime"
      if (phase.value === "starting") later(2000)
      else if (node?.status === "acquiring" || node?.status === "starting") later(1000)
      return
    }
    phase.value = "ready"
    const [found, stored] = await Promise.allSettled([
      cwd.value === "" ? Promise.resolve(undefined) : connection.client.call("workflow.list", { cwd: cwd.value }, readWorkflowListing),
      connection.client.call("workflow.status", {}, readWorkflowRuns),
    ])
    if (unmounted || request !== generation) return
    if (found.status === "fulfilled") listing.value = found.value
    if (stored.status === "fulfilled") runs.value = stored.value
    const failure = found.status === "rejected" ? found.reason : stored.status === "rejected" ? stored.reason : undefined
    // The owner answers this while its row starts or reloads.
    if (failure instanceof RpcError && failure.appError === "service_reloading") {
      error.value = ""
      phase.value = "starting"
      later(2000)
      return
    }
    error.value = failure === undefined ? "" : message(failure)
    later(runs.value.some(runActive) ? 3000 : 30_000)
  } catch (cause) {
    if (!unmounted && request === generation) {
      error.value = message(cause)
      later(runs.value.some(runActive) ? 3000 : 10_000)
    }
  }
}

async function install(): Promise<void> {
  if (unmounted || busy.value !== undefined) return
  busy.value = "runtime"
  try {
    const installed = await connection.client.call("runtime.install", { name: "node" }, readInstalledRuntime)
    if (unmounted) return
    runtime.value = installed
  } catch (cause) {
    if (unmounted) return
    toast.push({ tone: "danger", title: t("workflows.runtime.failed"), description: message(cause) })
  } finally {
    if (unmounted) return
    busy.value = undefined
    await refresh()
    if (unmounted) return
  }
}

async function setEnabled(definition: WorkflowDefinition, enabled: boolean): Promise<void> {
  if (unmounted || busy.value !== undefined) return
  const targetCwd = cwd.value
  busy.value = definition.name
  try {
    const current = await connection.client.call("settings.read", { source: "workflow", scope: "user" }, readWorkflowSettings)
    if (unmounted) return
    await connection.client.call("settings.update", {
      source: "workflow",
      scope: "user",
      expectedRevision: current.revision,
      document: withProjectEnabled(current.document, targetCwd, definition.name, enabled),
    }, readAck)
    if (unmounted) return
  } catch (cause) {
    if (unmounted) return
    const changed = cause instanceof RpcError && cause.appError === "settings_conflict"
    toast.push({ tone: "danger", title: t("workflows.actionFailed"), description: changed ? t("workflows.changed") : message(cause) })
  } finally {
    if (unmounted) return
    busy.value = undefined
    await refresh()
    if (unmounted) return
  }
}

function stagesDone(run: WorkflowRun): string {
  return `${run.stages.filter((stage) => stage.state === "completed").length}/${run.stages.length}`
}

function opened(runId: string): void {
  void refresh()
  viewer.value?.open(runId)
}

function onRunQueryKeydown(event: KeyboardEvent): void {
  if (event.isComposing || event.keyCode === 229 || recentlyComposing()) {
    if (event.key === "Escape") event.stopPropagation()
    return
  }
  if (event.key !== "Escape") return
  if (runQuery.value === "") return
  event.preventDefault()
  event.stopPropagation()
  runQuery.value = ""
}

watch(() => route.query.cwd, (value) => { if (typeof value === "string" && value !== "") cwd.value = value })
watch(workspaces, (list) => {
  if (cwd.value === "" && list.length > 0) cwd.value = initialWorkspace()
}, { immediate: true })
watch(cwd, () => {
  listing.value = undefined
  void refresh()
})
watch(() => connection.phase, (value) => { if (value === "connected") void refresh() }, { immediate: true })
onBeforeUnmount(() => {
  unmounted = true
  clearTimeout(soon)
  ++generation
})
</script>

<template>
  <section class="workflows-page">
    <header class="session-header" data-tauri-drag-region="deep">
      <button v-if="ui.shellMode === 'compact'" class="ui-icon-button session-nav" data-variant="ghost" data-size="md" type="button" :aria-label="t('sidebar.openMenu')" @click="ui.drawerOpen = true"><Menu aria-hidden="true" /></button>
      <h1>{{ t("workflows.title") }}</h1>
      <UiSelect v-if="phase === 'ready' && workspaceOptions.length > 0" v-model="cwd" :options="workspaceOptions" size="sm" class="workflows-workspace" :aria-label="t('workflows.workspace')" :disabled="busy !== undefined" />
    </header>
    <div class="workflows-body app-scroll-viewport">
      <p v-if="error" class="ui-banner" data-tone="danger" role="alert">{{ shown(error) }}</p>
      <div v-if="phase === 'missing' || phase === 'off'" class="workflows-empty">
        <Workflow :size="28" aria-hidden="true" />
        <p>{{ phase === "missing" ? t("workflows.missing") : t("workflows.off") }}</p>
        <RouterLink class="ui-button" data-variant="secondary" data-size="sm" :to="{ name: 'settings-plugins' }">{{ t("workflows.pluginSettings") }}</RouterLink>
      </div>
      <p v-else-if="phase === 'failed'" class="ui-banner" data-tone="danger" role="alert">{{ t("workflows.failed", { error: shown(pluginError) }) }}</p>
      <p v-else-if="phase === 'starting'" class="workflows-waiting"><LoaderCircle class="is-spinning" :size="16" aria-hidden="true" />{{ t("workflows.starting") }}</p>
      <section v-else-if="phase === 'runtime' && runtime" class="ui-card workflows-runtime" aria-labelledby="workflows-runtime-title">
        <h2 id="workflows-runtime-title">{{ t("workflows.runtime.title", { version: runtime.version ?? "" }) }}</h2>
        <template v-if="runtime.status === 'acquiring'">
          <div v-if="download?.total" class="ui-progress" role="progressbar" :aria-valuenow="downloadValue" aria-valuemin="0" :aria-valuemax="download.total" :aria-label="t('workflows.runtime.title', { version: runtime.version ?? '' })"><span :style="{ '--value': `${downloadPercent}%` }" /></div>
          <p class="workflows-step" aria-live="polite">
            <LoaderCircle class="is-spinning" :size="14" aria-hidden="true" />
            <template v-if="download">{{ download.total ? t("workflows.runtime.download", { received: megabytes(download.received), total: megabytes(download.total) }) : t("workflows.runtime.downloadUnknown", { received: megabytes(download.received) }) }}</template>
            <template v-else>{{ t(`workflows.runtime.steps.${runtime.progress?.step ?? "checksum"}`) }}</template>
          </p>
        </template>
        <p v-else-if="runtime.status === 'starting'" class="workflows-step"><LoaderCircle class="is-spinning" :size="14" aria-hidden="true" />{{ t("workflows.runtime.starting") }}</p>
        <template v-else>
          <p v-if="runtime.status === 'off'" class="workflows-note">{{ t("workflows.runtime.size") }}</p>
          <div v-else class="ui-banner" data-tone="danger" role="alert">
            <div class="workflows-failure">
              <p>{{ runtime.status === "down" ? t("workflows.runtime.down") : t("workflows.runtime.failed") }}</p>
              <p v-for="(line, index) in (runtime.reason ?? '').split('; ').filter(Boolean)" :key="index" class="workflows-reason">{{ line }}</p>
            </div>
          </div>
          <div>
            <button type="button" class="ui-button" data-variant="primary" data-size="sm" :disabled="busy !== undefined || connection.phase !== 'connected'" @click="install">
              {{ runtime.status === "off" ? t("workflows.runtime.install") : runtime.status === "down" ? t("workflows.runtime.restart") : t("workflows.runtime.retry") }}
            </button>
          </div>
        </template>
      </section>
      <template v-else-if="phase === 'ready'">
        <section aria-labelledby="workflows-definitions">
          <h2 id="workflows-definitions" class="workflows-heading">{{ t("workflows.definitions") }}</h2>
          <p v-if="cwd === ''" class="workflows-note">{{ t("workflows.noWorkspace") }}</p>
          <p v-else-if="listing && listing.definitions.length === 0" class="workflows-note">{{ t("workflows.empty") }}</p>
          <ul v-else-if="listing" class="workflow-list">
            <li v-for="definition in listing.definitions" :key="`${definition.source}:${definition.name}`" class="workflow-item" :data-enabled="definition.enabled">
              <div class="workflow-main">
                <span class="workflow-title">
                  <strong>{{ definition.name }}</strong>
                  <span class="ui-badge" data-size="sm">{{ t(`workflows.sources.${definition.source}`) }}</span>
                  <span v-if="!definition.valid" class="ui-badge" data-size="sm" data-tone="danger" v-tooltip="definition.issues.join('\n')">{{ t("workflows.invalid") }}</span>
                </span>
                <span v-if="definition.description" class="workflow-description">{{ definition.description }}</span>
              </div>
              <div class="workflow-actions">
                <button v-if="definition.source === 'project'" type="button" role="switch" class="ui-switch" :aria-checked="definition.enabled" :aria-label="t('workflows.enabled', { name: definition.name })" v-tooltip="definition.enabled ? t('workflows.disable') : t('workflows.enable')" :disabled="busy !== undefined" @click="setEnabled(definition, !definition.enabled)" />
                <button type="button" class="ui-button" data-variant="ghost" data-size="sm" :disabled="!definition.enabled || !definition.valid || busy !== undefined" @click="starter?.open(definition, cwd, reportSession)"><Play aria-hidden="true" />{{ t("workflows.run") }}</button>
              </div>
            </li>
          </ul>
          <p v-if="listing?.truncated" class="workflows-note">{{ t("workflows.truncated") }}</p>
        </section>
        <section aria-labelledby="workflows-runs">
          <h2 id="workflows-runs" class="workflows-heading">{{ t("workflows.runs") }}</h2>
          <div v-if="ordered.length > 0" class="workflows-runs-toolbar">
            <div class="ui-field-wrap workflows-run-search">
              <Search aria-hidden="true" />
              <input v-model="runQuery" class="ui-field" data-size="sm" type="search" :placeholder="t('workflows.searchRuns')" :aria-label="t('workflows.searchRuns')" @keydown="onRunQueryKeydown">
              <button v-if="runQuery !== ''" type="button" class="ui-icon-button workflows-run-clear" data-variant="ghost" data-size="xs" :aria-label="t('sidebar.clearFilter')" v-tooltip="t('sidebar.clearFilter')" @click="runQuery = ''">
                <X aria-hidden="true" />
              </button>
            </div>
            <div class="ui-segmented workflows-run-filter" role="group" :aria-label="t('workflows.runs')">
              <button v-for="option in runFilterOptions" :key="option.value" type="button" :aria-pressed="runFilter === option.value" @click="runFilter = option.value">
                {{ option.label }}<span class="ui-badge" data-size="sm">{{ option.count }}</span>
              </button>
            </div>
          </div>
          <p v-if="ordered.length === 0" class="workflows-note">{{ t("workflows.noRuns") }}</p>
          <p v-else-if="visibleRuns.length === 0" class="workflows-note" role="status">{{ t("workflows.noMatchingRuns") }}</p>
          <ul v-else class="workflow-list">
            <li v-for="run in visibleRuns" :key="run.runId">
              <button type="button" class="workflow-run" @click="viewer?.open(run.runId)">
                <span class="ui-badge" data-size="sm" :data-tone="RUN_TONE[run.state]">{{ t(`workflows.states.${run.state}`) }}</span>
                <strong class="workflow-run-name">{{ run.name }}</strong>
                <span class="workflow-run-meta">
                  <span :title="run.cwd">{{ workspaceName(run.cwd) }}</span>
                  <span>{{ formatWhen(new Date(run.createdAt), locale) }}</span>
                  <span>{{ t("workflows.stagesDone", { done: stagesDone(run) }) }}</span>
                </span>
              </button>
            </li>
          </ul>
        </section>
      </template>
    </div>
    <WorkflowStartDialog ref="starter" @started="opened" />
    <WorkflowRunDialog ref="viewer" :runs="runs" @changed="refresh" />
  </section>
</template>

<style scoped>
.workflows-page { display: grid; min-width: 0; min-height: 0; grid-template-rows: auto minmax(0, 1fr); overflow: hidden; }
.workflows-page > .session-header > h1 { grid-area: 1 / 2 / 3 / 4; }
.workflows-workspace { grid-area: panel; width: auto; max-width: 40%; }
.workflows-body { display: grid; min-height: 0; grid-template-columns: minmax(0, 1fr); align-content: start; gap: var(--space-6); overflow-y: auto; padding: var(--space-6) clamp(var(--space-4), 4vw, var(--space-8)); }
.workflows-body > * { width: 100%; max-width: 880px; margin: 0 auto; }
.workflows-empty { display: grid; justify-items: center; gap: var(--space-3); margin-top: 12vh; color: var(--muted-foreground); font-size: var(--text-sm); }
.workflows-empty p { margin: 0; }
.workflows-waiting, .workflows-step { display: flex; align-items: center; gap: var(--space-2); margin: 0; color: var(--muted-foreground); font-size: var(--text-sm); }
.workflows-runtime { display: grid; gap: var(--space-3); }
.workflows-runtime h2 { margin: 0; font-size: var(--text-base); font-weight: var(--weight-medium); }
.workflows-runtime .ui-banner p { margin: 0; }
.workflows-failure { display: grid; min-width: 0; flex: 1; gap: 2px; }
.workflows-reason { color: var(--muted-foreground); font-size: var(--text-xs); overflow-wrap: anywhere; }
.workflows-note { margin: 0; color: var(--muted-foreground); font-size: var(--text-sm); }
.workflows-heading { margin: 0 0 var(--space-3); font-size: var(--text-sm); font-weight: var(--weight-medium); }
.workflows-runs-toolbar { display: flex; flex-wrap: wrap; align-items: center; gap: var(--space-2); margin-bottom: var(--space-3); }
.workflows-run-search { min-width: 180px; flex: 1 1 220px; max-width: 320px; }
.workflows-run-search:has(> .workflows-run-clear) .ui-field { padding-right: 30px; }
.workflows-run-clear { position: absolute; top: 50%; right: 3px; transform: translateY(-50%); color: var(--muted-foreground); }
.workflows-run-filter { height: var(--control-sm); padding: 2px; }
.workflows-run-filter > button { height: 22px; gap: 5px; padding: 0 var(--space-2); font-size: var(--text-xs); }
.workflows-run-filter .ui-badge { min-width: 16px; height: 16px; padding: 0 4px; font-size: var(--text-2xs); }
.workflow-list { display: grid; gap: var(--space-2); margin: 0; padding: 0; list-style: none; }
.workflow-item { display: flex; align-items: center; gap: var(--space-3); padding: var(--space-3) var(--space-3) var(--space-3) var(--space-4); border: 1px solid var(--border); border-radius: var(--radius-lg); background: var(--card); }
.workflow-item[data-enabled="false"] .workflow-main { opacity: .6; }
.workflow-main { display: grid; min-width: 0; flex: 1; gap: 4px; }
.workflow-title { display: flex; min-width: 0; align-items: center; gap: var(--space-2); font-size: var(--text-sm); }
.workflow-title strong { overflow: hidden; font-weight: var(--weight-medium); text-overflow: ellipsis; white-space: nowrap; }
.workflow-description { display: -webkit-box; overflow: hidden; color: var(--muted-foreground); font-size: var(--text-xs); -webkit-box-orient: vertical; -webkit-line-clamp: 2; }
.workflow-actions { display: flex; flex: none; align-items: center; gap: var(--space-2); }
.workflow-run { display: flex; width: 100%; min-width: 0; flex-wrap: wrap; align-items: center; gap: 4px var(--space-3); padding: var(--space-3) var(--space-4); border: 1px solid var(--border); border-radius: var(--radius-lg); background: var(--card); color: inherit; font: inherit; font-size: var(--text-sm); text-align: left; cursor: pointer; }
.workflow-run:hover { background: var(--hover); }
.workflow-run-name { font-weight: var(--weight-medium); }
.workflow-run-meta { display: flex; min-width: 0; flex-wrap: wrap; gap: 2px var(--space-3); margin-left: auto; color: var(--muted-foreground); font-size: var(--text-xs); font-variant-numeric: tabular-nums; }
</style>
