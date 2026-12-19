<script setup lang="ts">
import { computed, nextTick, onActivated, onBeforeUnmount, onDeactivated, onMounted, ref, watch } from "vue"
import { useI18n } from "vue-i18n"
import { ArrowDown, Copy, RefreshCw, Square, SquareTerminal, Terminal, Wrench } from "lucide-vue-next"
import { copyText } from "../../../clipboard"
import ConfirmDialog from "../../../components/ConfirmDialog.vue"
import { sendCommandToTerminal } from "../../../components/markdown-code"
import { RpcError } from "../../../rpc/client"
import { MAIN_BRANCH } from "../../../rpc/protocol"
import { useChatStore, type SessionTask } from "../../../stores/chat"
import { useConnectionStore } from "../../../stores/connection"
import { usePanesStore } from "../../../stores/panes"
import { useSessionsStore } from "../../../stores/sessions"
import { useTerminalsStore } from "../../../stores/terminals"
import { useToastStore } from "../../../stores/toast"
import { useUiStore } from "../../../stores/ui"
import { parseAnsi } from "../../session/transcript/ansi"
import { formatElapsedSeconds } from "../../session/transcript/timeline-time"
import { purposeText } from "../lines/line-state"

/** The detail panel's background commands of a Session across its lines; a running one shows its live output. */
const props = defineProps<{ sessionId: string }>()
const { t, locale } = useI18n()
const chat = useChatStore()
const connection = useConnectionStore()
const panes = usePanesStore()
const sessions = useSessionsStore()
const terminals = useTerminalsStore()
const toast = useToastStore()
const ui = useUiStore()
const confirm = ref<InstanceType<typeof ConfirmDialog>>()
const shown = ref(true)
const selectedKey = ref("")
const limit = ref(50)
const output = ref("")
const outputError = ref("")
const stopError = ref("")
const unavailable = ref(false)
const reading = ref(false)
const stopping = ref(false)
const outputBox = ref<HTMLElement>()
const following = ref(true)
const now = ref(Date.now())
const copying = ref(false)
const rerunning = ref(false)
const view = computed(() => chat.views[props.sessionId])
const tasks = computed(() => view.value?.backgroundTasks ?? [])
const selected = computed(() => tasks.value.find((task) => key(task) === selectedKey.value))
const detailOutput = computed(() => selected.value?.finish ? selected.value.finish.result.text : output.value)
const outputSpans = computed(() => detailOutput.value === "" ? [] : parseAnsi(detailOutput.value))
const branches = computed(() => Object.entries(view.value?.branches ?? {}))
const incomplete = computed(() => branches.value.filter(([, branch]) => branch.status === "failed"))
const loadingHistory = computed(() => view.value?.status === "loading" || branches.value.some(([, branch]) => branch.status === "loading"))
const canRead = computed(() => view.value?.methods.includes("session.exec.output") === true)
const canStop = computed(() => connection.supports("session.exec.stop") || view.value?.methods.includes("session.exec.stop") === true)
const canRerun = computed(() => selected.value !== undefined && selected.value.label.trim() !== "")
const canAskAiFix = computed(() => selected.value?.finish?.status === "failed")
const cwd = computed(() => sessions.byId.get(props.sessionId)?.cwd ?? "")
const anyRunning = computed(() => tasks.value.some((task) => task.finish === undefined))
let generation = 0
let pending = false
let timer: ReturnType<typeof setTimeout> | undefined
let ticker: ReturnType<typeof setInterval> | undefined

function key(task: SessionTask): string { return JSON.stringify([task.branchId, task.taskId]) }
function branchName(branchId: string): string {
  return branchId === MAIN_BRANCH ? t("tasks.main") : purposeText(t, view.value?.lines.find((line) => line.id === branchId)?.purpose ?? "") || branchId
}
function invalidate(): void { ++generation; clearTimeout(timer) }
function active(): boolean {
  return shown.value && !!selected.value && !selected.value.finish && canRead.value && connection.phase === "connected" && !unavailable.value && outputError.value === ""
}
async function poll(): Promise<void> {
  if (pending || !active()) return
  const task = selected.value!
  const sessionId = props.sessionId
  const request = generation
  pending = true
  reading.value = true
  try {
    const text = await chat.taskOutput(sessionId, task.branchId, task.taskId)
    if (request === generation) output.value = text
  } catch (cause) {
    if (request === generation) {
      if (cause instanceof RpcError && (cause.appError === "exec_task_unknown" || cause.appError === "unknown_method" || cause.code === -32601)) unavailable.value = true
      else outputError.value = cause instanceof Error ? cause.message : String(cause)
    }
  } finally {
    pending = false
    reading.value = false
    if (active()) timer = setTimeout(() => void poll(), request === generation ? 1000 : 0)
  }
}

watch(tasks, (items) => {
  if (!items.some((task) => key(task) === selectedKey.value)) selectedKey.value = items[0] ? key(items[0]) : ""
}, { immediate: true })
watch([selectedKey, () => props.sessionId, () => selected.value?.finish, () => connection.phase], (next, previous) => {
  invalidate()
  if (next[0] !== previous?.[0] || next[1] !== previous?.[1]) { output.value = ""; stopError.value = "" }
  outputError.value = ""
  unavailable.value = false
  void poll()
}, { immediate: true })

function retry(): void {
  invalidate()
  outputError.value = ""
  unavailable.value = false
  void poll()
}
function retryHistory(): void {
  for (const [branchId] of incomplete.value) chat.retryLine(props.sessionId, branchId)
}
async function stop(): Promise<void> {
  const task = selected.value
  if (!task || task.finish || stopping.value || connection.phase !== "connected") return
  const sessionId = props.sessionId
  const request = generation
  if (!await confirm.value?.open(t("tasks.stopConfirm", { command: task.label }), { confirmLabel: t("tasks.stop") })) return
  if (request !== generation || selected.value?.finish || connection.phase !== "connected") return
  stopping.value = true
  stopError.value = ""
  try { await chat.stopTask(sessionId, task.branchId, task.taskId) }
  catch (cause) { if (request === generation) stopError.value = cause instanceof Error ? cause.message : String(cause) }
  finally { stopping.value = false }
}
function elapsed(task: SessionTask): string {
  return formatElapsedSeconds(Math.max(0, now.value - task.startedAt), locale.value)
}
function startTicker(): void {
  if (!shown.value || ticker !== undefined || !anyRunning.value) return
  ticker = setInterval(() => { now.value = Date.now() }, 1000)
}
function stopTicker(): void {
  if (ticker === undefined) return
  clearInterval(ticker)
  ticker = undefined
}
watch(anyRunning, (running) => {
  stopTicker()
  now.value = Date.now()
  if (running) startTicker()
}, { immediate: true })

function outputAtBottom(): boolean {
  const element = outputBox.value
  if (element === undefined) return true
  return element.scrollHeight - element.scrollTop - element.clientHeight <= 24
}
function onOutputScroll(): void {
  following.value = outputAtBottom()
}
async function scrollOutputToBottom(): Promise<void> {
  following.value = true
  await nextTick()
  const element = outputBox.value
  if (element !== undefined) element.scrollTop = element.scrollHeight
}
watch(selectedKey, () => {
  following.value = true
  void scrollOutputToBottom()
})
watch(detailOutput, () => {
  if (following.value) void scrollOutputToBottom()
})

async function copyOutput(): Promise<void> {
  const text = detailOutput.value
  if (text === "" || copying.value) return
  copying.value = true
  try {
    await copyText(text)
    toast.push({ tone: "success", title: t("tasks.outputCopied") })
  } catch {
    toast.push({ tone: "danger", title: t("chat.copyFailed") })
  } finally {
    copying.value = false
  }
}

async function rerun(): Promise<void> {
  const task = selected.value
  if (task === undefined || rerunning.value || task.label.trim() === "") return
  rerunning.value = true
  try {
    await sendCommandToTerminal(props.sessionId, cwd.value, task.label, { panes, terminals, toast, t })
  } finally {
    rerunning.value = false
  }
}

const ANSI_ESCAPE = /\x1b(?:\[[0-9;?]*[ -/]*[@-~]|\][^\x07\x1b]*(?:\x07|\x1b\\)|[()#][0-9A-Za-z]|[@-Z\\-_])/g
const FIX_MAX_LINES = 30
const FIX_MAX_CHARS = 4000
function fixOutput(text: string): string {
  const clean = text.replace(/\r\n?/g, "\n").replace(ANSI_ESCAPE, "")
  const tail = clean.split("\n").slice(-FIX_MAX_LINES).join("\n").trim()
  return tail.length > FIX_MAX_CHARS ? tail.slice(-FIX_MAX_CHARS) : tail
}
function askAiToFix(): void {
  const task = selected.value
  if (task === undefined || task.finish?.status !== "failed") return
  ui.requestComposerInsert(props.sessionId, t("work.askAiFixPrompt", { tool: task.label, output: fixOutput(detailOutput.value) || "(no output)" }))
}

onMounted(retryHistory)
onActivated(() => {
  shown.value = true
  now.value = Date.now()
  startTicker()
  void poll()
})
onDeactivated(() => {
  shown.value = false
  stopTicker()
  invalidate()
})
onBeforeUnmount(() => {
  shown.value = false
  stopTicker()
  invalidate()
})
</script>

<template>
  <div class="tasks-panel app-scroll-viewport" role="region" :aria-label="t('tasks.title')">
    <p v-if="connection.phase !== 'connected'" class="ui-banner" role="status">{{ t("tasks.offline") }}</p>
    <p v-if="loadingHistory" class="task-hint" role="status">{{ t("tasks.loading") }}</p>
    <div v-if="incomplete.length" class="ui-banner" data-tone="warning" role="alert"><span>{{ t("tasks.incomplete") }}</span><button type="button" class="ui-button" data-variant="ghost" data-size="sm" :disabled="connection.phase !== 'connected'" @click="retryHistory">{{ t("tasks.retry") }}</button></div>
    <p v-if="!tasks.length && !loadingHistory && !incomplete.length" class="panel-empty">{{ t("tasks.empty") }}</p>
    <nav v-if="tasks.length" class="tasks-list" :aria-label="t('tasks.title')">
      <button v-for="task in tasks.slice(0, limit)" :key="key(task)" type="button" class="ui-menu-item task-item" :aria-pressed="key(task) === selectedKey" @click="selectedKey = key(task)">
        <Terminal aria-hidden="true" />
        <span class="task-name"><strong :title="task.label">{{ task.label }}</strong><small>{{ branchName(task.branchId) }}</small></span>
        <span class="task-item-state">
          <span v-if="!task.finish" class="status-dot task-running-dot" data-state="running" aria-hidden="true" />
          <span class="ui-badge" :data-tone="task.finish?.status === 'failed' ? 'danger' : task.finish ? undefined : 'primary'">{{ t(`tasks.${task.finish?.status ?? 'running'}`) }}</span>
          <span v-if="!task.finish" class="task-elapsed" :title="t('tasks.runningFor', { duration: elapsed(task) })">{{ elapsed(task) }}</span>
        </span>
      </button>
      <button v-if="tasks.length > limit" type="button" class="ui-button" data-variant="ghost" data-size="sm" @click="limit += 50">{{ t("sidebar.showMore") }}</button>
    </nav>
    <section v-if="selected" class="task-detail" :aria-label="t('tasks.output')">
      <div class="task-toolbar">
        <strong>{{ branchName(selected.branchId) }}</strong>
        <span class="task-toolbar-status">
          <span v-if="!selected.finish" class="status-dot task-running-dot" data-state="running" aria-hidden="true" />
          <span>{{ t(`tasks.${selected.finish?.status ?? 'running'}`) }}</span>
          <span v-if="!selected.finish" class="task-elapsed">{{ elapsed(selected) }}</span>
        </span>
        <span class="task-toolbar-actions">
          <button v-if="detailOutput" type="button" class="ui-icon-button" data-variant="ghost" data-size="xs" :disabled="copying" :aria-label="t('tasks.copyOutput')" v-tooltip="t('tasks.copyOutput')" @click="copyOutput"><Copy aria-hidden="true" /></button>
          <button type="button" class="ui-icon-button" data-variant="ghost" data-size="xs" :disabled="rerunning || !canRerun" :aria-label="t('tasks.rerun')" v-tooltip="t('tasks.rerun')" @click="rerun"><SquareTerminal aria-hidden="true" /></button>
          <button v-if="canAskAiFix" type="button" class="ui-icon-button" data-variant="ghost" data-size="xs" :aria-label="t('work.askAiFix')" v-tooltip="t('work.askAiFix')" @click="askAiToFix"><Wrench aria-hidden="true" /></button>
        </span>
      </div>
      <code class="task-command">{{ selected.label }}</code>
      <p class="task-hint">{{ t(selected.finish ? "tasks.finalOutput" : "tasks.preview") }}</p>
      <p v-if="!selected.finish && (!canRead || unavailable)" role="status">{{ t("tasks.unavailable") }}</p>
      <p v-if="outputError" class="ui-banner" data-tone="danger" role="alert">{{ outputError }}</p>
      <div v-if="detailOutput" class="task-output-wrap">
        <pre ref="outputBox" class="task-output" tabindex="0" :aria-label="t('tasks.output')" @scroll.passive="onOutputScroll"><span v-for="(span, index) in outputSpans" :key="index" class="ansi-tone" :data-tone="span.tone" :class="{ 'is-bold': span.bold, 'is-dim': span.dim }">{{ span.text }}</span></pre>
        <button v-if="!following" type="button" class="ui-button task-output-jump" data-variant="secondary" data-size="xs" :aria-label="t('terminal.backToBottom')" v-tooltip="t('terminal.backToBottom')" @click="scrollOutputToBottom"><ArrowDown :size="12" aria-hidden="true" />{{ t("terminal.backToBottom") }}</button>
      </div>
      <p v-else role="status">{{ t(reading && !selected.finish ? "common.loading" : "tasks.noOutput") }}</p>
      <p v-if="stopError" class="ui-banner" data-tone="danger" role="alert">{{ stopError }}</p>
      <footer v-if="!selected.finish" class="task-actions">
        <button v-if="canRead" type="button" class="ui-button" data-variant="secondary" data-size="sm" :disabled="reading || connection.phase !== 'connected'" @click="retry"><RefreshCw aria-hidden="true" />{{ t("tasks.refresh") }}</button>
        <button v-if="canStop" type="button" class="ui-button" data-variant="danger" data-size="sm" :disabled="stopping || connection.phase !== 'connected'" @click="stop"><Square aria-hidden="true" />{{ t(stopping ? "tasks.stopping" : "tasks.stop") }}</button>
      </footer>
    </section>
    <ConfirmDialog ref="confirm" />
  </div>
</template>

<style scoped>
.tasks-panel { display: flex; min-width: 0; min-height: 0; flex-direction: column; gap: var(--space-3); padding: var(--space-3); overflow-y: auto; font-size: var(--text-sm); }
.tasks-list { display: grid; flex: none; max-height: 40%; overflow: auto; }
.task-item { align-items: flex-start; gap: var(--space-2); padding-block: var(--space-2); }
.task-item[aria-pressed="true"] { background: var(--hover); }
.task-name { min-width: 0; flex: 1; }
.task-name strong, .task-name small { display: block; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.task-name small, .task-hint { color: var(--fg-2); }
.task-name small, .task-hint { font-size: var(--text-xs); }
.task-item-state { display: inline-flex; flex: none; align-items: center; gap: 4px; }
.task-item-state .ui-badge { flex: none; }
.task-running-dot { flex: none; }
.task-elapsed { color: var(--muted-foreground); font-family: var(--font-mono); font-size: var(--text-2xs); font-variant-numeric: tabular-nums; white-space: nowrap; }
.task-detail { display: flex; min-width: 0; flex-direction: column; gap: var(--space-2); padding-top: var(--space-3); border-top: 1px solid var(--border); }
.task-detail > p { margin: 0; }
.task-toolbar { display: flex; min-width: 0; flex-wrap: wrap; align-items: center; gap: var(--space-1) var(--space-2); }
.task-toolbar strong { min-width: 0; flex: 1 1 auto; overflow: hidden; white-space: nowrap; text-overflow: ellipsis; }
.task-toolbar-status { display: inline-flex; flex: none; align-items: center; gap: var(--space-1); color: var(--muted-foreground); font-size: var(--text-xs); white-space: nowrap; }
.task-toolbar-actions { display: inline-flex; flex: none; align-items: center; gap: 1px; }
.task-command { display: block; white-space: pre-wrap; overflow-wrap: anywhere; }
.task-output-wrap { position: relative; min-width: 0; }
.task-output { min-height: 100px; max-height: 50vh; margin: 0; overflow: auto; padding: var(--space-3); background: var(--muted); border-radius: var(--radius-lg); font: var(--text-sm)/1.5 var(--font-mono); white-space: pre-wrap; overflow-wrap: anywhere; }
.task-output-jump { position: absolute; right: var(--space-2); bottom: var(--space-2); border-radius: var(--radius-pill); box-shadow: var(--shadow-sm); }
.task-actions { display: flex; justify-content: flex-end; gap: var(--space-2); }
</style>
