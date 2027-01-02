<script setup lang="ts">
import { computed, nextTick, onActivated, onBeforeUnmount, onDeactivated, onMounted, ref, watch } from "vue"
import { useI18n } from "vue-i18n"
import { ArrowDown, ChevronDown, ChevronUp, Copy, RefreshCw, Search, Square, SquareTerminal, Terminal, Wrench } from "lucide-vue-next"
import { copyText } from "../../../clipboard"
import { useSecretMask } from "../../../secret-mask"
import ConfirmDialog from "../../../components/ConfirmDialog.vue"
import { recentlyComposing } from "../../../components/dialog-ime"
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
import { parseAnsi, stripAnsi, type AnsiSpan } from "../../session/transcript/ansi"
import { formatElapsedSeconds } from "../../session/transcript/timeline-time"
import { purposeText } from "../lines/line-state"

/** The detail panel's background commands of a Session across its lines; a running one shows its live output. */
const props = defineProps<{ sessionId: string }>()
const { t, locale } = useI18n()
const mask = useSecretMask()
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
const stoppingKeys = ref<Set<string>>(new Set())
let unmounted = false
const outputBox = ref<HTMLElement>()
const following = ref(true)
const now = ref(Date.now())
const copying = ref(false)
const copyingCommand = ref(false)
const rerunning = ref(false)
type TaskFilter = "all" | "running" | "failed"
const filter = ref<TaskFilter>("all")
const view = computed(() => chat.views[props.sessionId])
const tasks = computed(() => view.value?.backgroundTasks ?? [])
function taskState(task: SessionTask): "running" | "completed" | "failed" {
  if (task.finish === undefined) return "running"
  return task.finish.status === "failed" ? "failed" : "completed"
}
const statusCounts = computed(() => {
  const counts = { running: 0, completed: 0, failed: 0 }
  for (const task of tasks.value) counts[taskState(task)]++
  return counts
})
const distinctStates = computed(() => new Set(tasks.value.map(taskState)).size)
const showFilter = computed(() => tasks.value.length >= 3 && distinctStates.value >= 2)
const filteredTasks = computed(() => filter.value === "all" ? tasks.value : tasks.value.filter((task) => taskState(task) === filter.value))
watch([showFilter, statusCounts], ([show, counts]) => {
  if (!show) filter.value = "all"
  else if (filter.value === "running" && counts.running === 0) filter.value = "all"
  else if (filter.value === "failed" && counts.failed === 0) filter.value = "all"
})
const selected = computed(() => tasks.value.find((task) => key(task) === selectedKey.value))
const detailTask = computed(() => {
  const current = selected.value
  return current !== undefined && filteredTasks.value.some((task) => key(task) === key(current)) ? current : undefined
})
const stopping = computed(() => {
  const task = detailTask.value
  return task !== undefined && stoppingKeys.value.has(`${props.sessionId}:${key(task)}`)
})
const detailOutput = computed(() => selected.value?.finish ? selected.value.finish.result.text : output.value)
const outputSpans = computed(() => detailOutput.value === "" ? [] : parseAnsi(detailOutput.value))
const outputQuery = ref("")
const outputMatchIndex = ref(0)
const outputSearch = ref<HTMLInputElement>()
const outputMatches = computed(() => {
  const needle = outputQuery.value.trim().toLowerCase()
  const text = outputSpans.value.map((span) => span.text).join("").toLowerCase()
  if (needle === "" || text === "") return []
  const found: { start: number; end: number }[] = []
  let from = 0
  for (;;) {
    const at = text.indexOf(needle, from)
    if (at < 0) break
    found.push({ start: at, end: at + needle.length })
    from = at + needle.length
    if (found.length >= 1000) break
  }
  return found
})
type OutputSegment = AnsiSpan & { match?: number }
const outputSegments = computed<OutputSegment[]>(() => {
  const spans = outputSpans.value
  const matches = outputMatches.value
  if (matches.length === 0) return spans.map((span) => ({ ...span }))
  const segments: OutputSegment[] = []
  let matchIndex = 0
  let offset = 0
  const push = (text: string, span: AnsiSpan, match?: number): void => {
    if (text === "") return
    const last = segments.at(-1)
    if (last !== undefined && last.tone === span.tone && last.bold === span.bold && last.dim === span.dim && last.match === match) {
      last.text += text
      return
    }
    segments.push({
      text,
      ...(span.tone === undefined ? {} : { tone: span.tone }),
      ...(span.bold ? { bold: true } : {}),
      ...(span.dim ? { dim: true } : {}),
      ...(match === undefined ? {} : { match }),
    })
  }
  for (const span of spans) {
    const start = offset
    const end = start + span.text.length
    offset = end
    let cursor = start
    while (matchIndex < matches.length && matches[matchIndex]!.end <= cursor) matchIndex++
    while (matchIndex < matches.length && matches[matchIndex]!.start < end) {
      const match = matches[matchIndex]!
      if (match.end <= cursor) {
        matchIndex++
        continue
      }
      const from = Math.max(match.start, cursor)
      const to = Math.min(match.end, end)
      if (from > cursor) push(span.text.slice(cursor - start, from - start), span)
      push(span.text.slice(from - start, to - start), span, matchIndex)
      cursor = to
      if (match.end <= end) matchIndex++
      else break
    }
    if (cursor < end) push(span.text.slice(cursor - start), span)
  }
  return segments
})
const matchLabel = computed(() => outputMatches.value.length === 0 ? "0 / 0" : `${outputMatchIndex.value + 1} / ${outputMatches.value.length}`)
watch(outputQuery, () => { outputMatchIndex.value = 0 })
watch(outputMatches, (matches) => {
  if (matches.length === 0) outputMatchIndex.value = 0
  else if (outputMatchIndex.value >= matches.length) outputMatchIndex.value = 0
})
watch([outputQuery, () => outputMatches.value.length], ([q, len]) => {
  if (q.trim() !== "" && len > 0) scrollCurrentMatch()
})
const branches = computed(() => Object.entries(view.value?.branches ?? {}))
const incomplete = computed(() => branches.value.filter(([, branch]) => branch.status === "failed"))
const loadingHistory = computed(() => view.value?.status === "loading" || branches.value.some(([, branch]) => branch.status === "loading"))
const canRead = computed(() => view.value?.methods.includes("session.exec.output") === true)
const canStop = computed(() => connection.supports("session.exec.stop") || view.value?.methods.includes("session.exec.stop") === true)
const cwd = computed(() => sessions.byId.get(props.sessionId)?.cwd ?? "")
const canRerun = computed(() => terminals.available && connection.phase === "connected" && cwd.value !== "" && selected.value !== undefined && selected.value.label.trim() !== "")
const canAskAiFix = computed(() => selected.value?.finish?.status === "failed")
const anyRunning = computed(() => tasks.value.some((task) => task.finish === undefined))
let generation = 0
let inFlightGeneration: number | undefined
let timer: ReturnType<typeof setTimeout> | undefined
let ticker: ReturnType<typeof setInterval> | undefined

function key(task: SessionTask): string { return JSON.stringify([task.branchId, task.taskId]) }
function branchName(branchId: string): string {
  return branchId === MAIN_BRANCH ? t("tasks.main") : purposeText(t, view.value?.lines.find((line) => line.id === branchId)?.purpose ?? "") || branchId
}
function invalidate(): void { ++generation; clearTimeout(timer) }
function active(): boolean {
  return shown.value && !!detailTask.value && !detailTask.value.finish && canRead.value && connection.phase === "connected" && !unavailable.value && outputError.value === ""
}
async function poll(): Promise<void> {
  if (inFlightGeneration === generation || !active()) return
  const task = detailTask.value!
  const sessionId = props.sessionId
  const request = generation
  inFlightGeneration = request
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
    if (inFlightGeneration === request) {
      inFlightGeneration = undefined
      reading.value = false
      clearTimeout(timer)
      if (active()) timer = setTimeout(() => void poll(), request === generation ? 1000 : 0)
    }
  }
}

watch(tasks, (items) => {
  if (!items.some((task) => key(task) === selectedKey.value)) selectedKey.value = items[0] ? key(items[0]) : ""
}, { immediate: true })
watch(filteredTasks, (items) => {
  if (items.length === 0) return
  if (!items.some((task) => key(task) === selectedKey.value)) selectedKey.value = key(items[0]!)
}, { immediate: true })
watch([selectedKey, () => props.sessionId, () => detailTask.value?.finish, () => connection.phase, canRead], (next, previous) => {
  invalidate()
  if (next[0] !== previous?.[0] || next[1] !== previous?.[1]) { output.value = ""; stopError.value = "" }
  if (next[0] !== previous?.[0]) { outputQuery.value = ""; outputMatchIndex.value = 0 }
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
  const task = detailTask.value
  if (!task || task.finish || connection.phase !== "connected") return
  const sessionId = props.sessionId
  const taskKey = `${sessionId}:${key(task)}`
  if (stoppingKeys.value.has(taskKey)) return
  const request = generation
  if (!await confirm.value?.open(t("tasks.stopConfirm", { command: task.label }), { confirmLabel: t("tasks.stop") })) return
  if (unmounted || request !== generation || detailTask.value?.finish || connection.phase !== "connected" || stoppingKeys.value.has(taskKey)) return
  stoppingKeys.value = new Set(stoppingKeys.value).add(taskKey)
  stopError.value = ""
  try { await chat.stopTask(sessionId, task.branchId, task.taskId) }
  catch (cause) { if (!unmounted && request === generation) stopError.value = cause instanceof Error ? cause.message : String(cause) }
  finally {
    if (!unmounted) {
      const next = new Set(stoppingKeys.value)
      next.delete(taskKey)
      stoppingKeys.value = next
    }
  }
}
function elapsed(task: SessionTask): string {
  return formatElapsedSeconds(Math.max(0, (task.finish?.at ?? now.value) - task.startedAt), locale.value)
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
  const text = stripAnsi(detailOutput.value)
  if (text === "" || copying.value) return
  copying.value = true
  try {
    await copyText(mask.value(text))
    if (!unmounted) toast.push({ tone: "success", title: t("tasks.outputCopied") })
  } catch {
    if (!unmounted) toast.push({ tone: "danger", title: t("chat.copyFailed") })
  } finally {
    if (!unmounted) copying.value = false
  }
}

async function copyCommand(): Promise<void> {
  const command = selected.value?.label ?? ""
  if (command.trim() === "" || copyingCommand.value) return
  copyingCommand.value = true
  try {
    await copyText(mask.value(command))
    if (!unmounted) toast.push({ tone: "success", title: t("tasks.commandCopied") })
  } catch {
    if (!unmounted) toast.push({ tone: "danger", title: t("chat.copyFailed") })
  } finally {
    if (!unmounted) copyingCommand.value = false
  }
}

function scrollCurrentMatch(): void {
  void nextTick(() => {
    outputBox.value?.querySelector?.<HTMLElement>(".task-output-match.is-current")?.scrollIntoView?.({ block: "nearest" })
  })
}

function stepMatch(step: 1 | -1): void {
  const total = outputMatches.value.length
  if (total === 0) return
  outputMatchIndex.value = (outputMatchIndex.value + step + total) % total
  scrollCurrentMatch()
}

function onSearchKeydown(event: KeyboardEvent): void {
  if (event.isComposing || event.keyCode === 229 || recentlyComposing()) {
    if (event.key === "Escape") event.stopPropagation?.()
    return
  }
  if (event.key === "Escape") {
    if (outputQuery.value !== "") {
      event.preventDefault?.()
      event.stopPropagation?.()
      outputQuery.value = ""
      outputMatchIndex.value = 0
    }
    return
  }
  if (event.key === "Enter" || (event.key === "F3" && !event.metaKey && !event.ctrlKey && !event.altKey)) {
    if (outputMatches.value.length > 0) {
      event.preventDefault?.()
      stepMatch(event.shiftKey ? -1 : 1)
    }
  }
}

async function rerun(): Promise<void> {
  const task = selected.value
  if (task === undefined || rerunning.value || !canRerun.value) return
  rerunning.value = true
  try {
    await sendCommandToTerminal(props.sessionId, cwd.value, task.label, { panes, terminals, toast, t })
  } finally {
    if (!unmounted) rerunning.value = false
  }
}

const FIX_MAX_LINES = 30
const FIX_MAX_CHARS = 4000
function fixOutput(text: string): string {
  const clean = stripAnsi(text).replace(/\r\n?/g, "\n")
  const tail = clean.split("\n").slice(-FIX_MAX_LINES).join("\n").trim()
  return tail.length > FIX_MAX_CHARS ? tail.slice(-FIX_MAX_CHARS) : tail
}
function askAiToFix(): void {
  const task = selected.value
  if (task === undefined || task.finish?.status !== "failed") return
  ui.requestComposerInsert(props.sessionId, t("work.askAiFixPrompt", { tool: mask.value(task.label), output: mask.value(fixOutput(detailOutput.value)) || "(no output)" }))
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
  unmounted = true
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
    <header v-if="tasks.length" class="task-summary">
      <div class="task-status-summary" role="group" :aria-label="t('tasks.statusSummary')">
        <span class="ui-badge" data-size="sm" data-tone="primary">{{ t("tasks.summary.running", { count: statusCounts.running }) }}</span>
        <span class="ui-badge" data-size="sm" data-tone="success">{{ t("tasks.summary.completed", { count: statusCounts.completed }) }}</span>
        <span class="ui-badge" data-size="sm" data-tone="danger">{{ t("tasks.summary.failed", { count: statusCounts.failed }) }}</span>
      </div>
      <div v-if="showFilter" class="ui-segmented task-filter" role="group" :aria-label="t('tasks.filter')">
        <button type="button" :aria-pressed="filter === 'all'" @click="filter = 'all'">{{ t("tasks.filterAll") }}</button>
        <button v-if="statusCounts.running > 0" type="button" :aria-pressed="filter === 'running'" @click="filter = 'running'">{{ t("tasks.filterRunning") }}</button>
        <button v-if="statusCounts.failed > 0" type="button" :aria-pressed="filter === 'failed'" @click="filter = 'failed'">{{ t("tasks.filterFailed") }}</button>
      </div>
    </header>
    <nav v-if="tasks.length" class="tasks-list" :aria-label="t('tasks.title')">
      <button v-for="task in filteredTasks.slice(0, limit)" :key="key(task)" type="button" class="ui-menu-item task-item" :aria-pressed="key(task) === selectedKey" @click="selectedKey = key(task)">
        <Terminal aria-hidden="true" />
        <span class="task-name"><strong :title="task.label">{{ task.label }}</strong><small>{{ branchName(task.branchId) }}</small></span>
        <span class="task-item-state">
          <span v-if="!task.finish" class="status-dot task-running-dot" data-state="running" aria-hidden="true" />
          <span class="ui-badge" :data-tone="task.finish?.status === 'failed' ? 'danger' : task.finish ? undefined : 'primary'">{{ t(`tasks.${task.finish?.status ?? 'running'}`) }}</span>
          <span class="task-elapsed" :title="t(task.finish ? 'tasks.elapsed' : 'tasks.runningFor', { duration: elapsed(task) })">{{ elapsed(task) }}</span>
        </span>
      </button>
      <button v-if="filteredTasks.length > limit" type="button" class="ui-button" data-variant="ghost" data-size="sm" @click="limit += 50">{{ t("sidebar.showMore") }}</button>
      <p v-if="filteredTasks.length === 0" class="panel-empty task-filter-empty">{{ t("tasks.noMatching") }}</p>
    </nav>
    <section v-if="detailTask" class="task-detail" :aria-label="t('tasks.output')">
      <div class="task-toolbar">
        <strong>{{ branchName(detailTask.branchId) }}</strong>
        <span class="task-toolbar-status">
          <span v-if="!detailTask.finish" class="status-dot task-running-dot" data-state="running" aria-hidden="true" />
          <span>{{ t(`tasks.${detailTask.finish?.status ?? 'running'}`) }}</span>
          <span class="task-elapsed" :title="t(detailTask.finish ? 'tasks.elapsed' : 'tasks.runningFor', { duration: elapsed(detailTask) })">{{ elapsed(detailTask) }}</span>
        </span>
        <span class="task-toolbar-actions">
          <button v-if="detailOutput" type="button" class="ui-icon-button" data-variant="ghost" data-size="xs" :disabled="copying" :aria-label="t('tasks.copyOutput')" v-tooltip="t('tasks.copyOutput')" @click="copyOutput"><Copy aria-hidden="true" /></button>
          <button v-if="terminals.available" type="button" class="ui-icon-button" data-variant="ghost" data-size="xs" :disabled="rerunning || !canRerun" :aria-label="t('tasks.rerun')" v-tooltip="t('tasks.rerun')" @click="rerun"><SquareTerminal aria-hidden="true" /></button>
          <button v-if="canAskAiFix" type="button" class="ui-icon-button" data-variant="ghost" data-size="xs" :aria-label="t('work.askAiFix')" v-tooltip="t('work.askAiFix')" @click="askAiToFix"><Wrench aria-hidden="true" /></button>
          <button v-if="!detailTask.finish && canRead" type="button" class="ui-button" data-variant="secondary" data-size="sm" :disabled="reading || connection.phase !== 'connected'" @click="retry"><RefreshCw aria-hidden="true" />{{ t("tasks.refresh") }}</button>
          <button v-if="!detailTask.finish && canStop" type="button" class="ui-button" data-variant="danger" data-size="sm" :disabled="stopping || connection.phase !== 'connected'" @click="stop"><Square aria-hidden="true" />{{ t(stopping ? "tasks.stopping" : "tasks.stop") }}</button>
        </span>
      </div>
      <div class="task-command-row">
        <code class="task-command">{{ detailTask.label }}</code>
        <button type="button" class="ui-icon-button" data-variant="ghost" data-size="xs" :disabled="detailTask.label.trim() === '' || copyingCommand" :aria-label="t('tasks.copyCommand')" v-tooltip="t('tasks.copyCommand')" @click="copyCommand"><Copy aria-hidden="true" /></button>
      </div>
      <p class="task-hint">{{ t(detailTask.finish ? "tasks.finalOutput" : "tasks.preview") }}</p>
      <p v-if="!detailTask.finish && (!canRead || unavailable)" role="status">{{ t("tasks.unavailable") }}</p>
      <p v-if="outputError" class="ui-banner" data-tone="danger" role="alert">{{ outputError }}</p>
      <div v-if="detailOutput" class="task-output-wrap">
        <div class="task-search">
          <label class="ui-field-wrap task-search-field">
            <Search aria-hidden="true" />
            <input ref="outputSearch" v-model="outputQuery" class="ui-field" data-size="xs" type="search" :placeholder="t('tasks.searchOutput')" :aria-label="t('tasks.searchOutput')" @keydown="onSearchKeydown">
          </label>
          <span class="task-search-count" role="status" aria-live="polite">{{ matchLabel }}</span>
          <button type="button" class="ui-icon-button" data-variant="ghost" data-size="xs" :disabled="outputMatches.length === 0" :aria-label="t('tasks.prevMatch')" v-tooltip="t('tasks.prevMatch')" @click="stepMatch(-1)"><ChevronUp aria-hidden="true" /></button>
          <button type="button" class="ui-icon-button" data-variant="ghost" data-size="xs" :disabled="outputMatches.length === 0" :aria-label="t('tasks.nextMatch')" v-tooltip="t('tasks.nextMatch')" @click="stepMatch(1)"><ChevronDown aria-hidden="true" /></button>
        </div>
        <pre ref="outputBox" class="task-output" tabindex="0" :aria-label="t('tasks.output')" @scroll.passive="onOutputScroll"><template v-for="(segment, index) in outputSegments" :key="index"><mark v-if="segment.match !== undefined" class="task-output-match" :class="{ 'is-current': segment.match === outputMatchIndex }"><span v-if="segment.tone !== undefined || segment.bold || segment.dim" class="ansi-tone" :data-tone="segment.tone" :class="{ 'is-bold': segment.bold, 'is-dim': segment.dim }">{{ segment.text }}</span><template v-else>{{ segment.text }}</template></mark><span v-else class="ansi-tone" :data-tone="segment.tone" :class="{ 'is-bold': segment.bold, 'is-dim': segment.dim }">{{ segment.text }}</span></template></pre>
        <button v-if="!following" type="button" class="ui-button task-output-jump" data-variant="secondary" data-size="xs" :aria-label="t('terminal.backToBottom')" v-tooltip="t('terminal.backToBottom')" @click="scrollOutputToBottom"><ArrowDown :size="12" aria-hidden="true" />{{ t("terminal.backToBottom") }}</button>
      </div>
      <p v-else role="status">{{ t(reading && !detailTask.finish ? "common.loading" : "tasks.noOutput") }}</p>
      <p v-if="stopError" class="ui-banner" data-tone="danger" role="alert">{{ stopError }}</p>
    </section>
    <ConfirmDialog ref="confirm" />
  </div>
</template>

<style scoped>
.tasks-panel { display: flex; min-width: 0; min-height: 0; flex-direction: column; gap: var(--space-3); padding: var(--space-3); overflow-y: auto; font-size: var(--text-sm); }
.task-summary { display: flex; flex: none; flex-wrap: wrap; align-items: center; gap: var(--space-2); color: var(--muted-foreground); font-size: var(--text-xs); font-variant-numeric: tabular-nums; }
.task-status-summary { display: flex; flex-wrap: wrap; align-items: center; gap: var(--space-1); margin-right: auto; }
.task-filter { flex: none; }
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
.task-toolbar { position: sticky; top: calc(-1 * var(--space-3)); z-index: 2; display: flex; min-width: 0; flex-wrap: wrap; align-items: center; gap: var(--space-1) var(--space-2); margin: calc(-1 * var(--space-2)) calc(-1 * var(--space-3)) 0; padding: var(--space-2) var(--space-3); border-bottom: 1px solid var(--border); background: var(--background); }
.task-toolbar strong { min-width: 0; flex: 1 1 auto; overflow: hidden; white-space: nowrap; text-overflow: ellipsis; }
.task-toolbar-status { display: inline-flex; flex: none; align-items: center; gap: var(--space-1); color: var(--muted-foreground); font-size: var(--text-xs); white-space: nowrap; }
.task-toolbar-actions { display: inline-flex; flex: none; flex-wrap: wrap; align-items: center; justify-content: flex-end; gap: var(--space-1); margin-left: auto; }
.task-command-row { display: flex; min-width: 0; align-items: center; gap: var(--space-1); }
.task-command { display: block; min-width: 0; flex: 1 1 auto; white-space: pre-wrap; overflow-wrap: anywhere; }
.task-search { display: flex; min-width: 0; align-items: center; gap: var(--space-1); margin-bottom: var(--space-1); }
.task-search-field { min-width: 0; flex: 1 1 auto; }
.task-search-count { flex: none; min-width: 3.2em; color: var(--muted-foreground); font-family: var(--font-mono); font-size: var(--text-2xs); font-variant-numeric: tabular-nums; text-align: end; white-space: nowrap; }
.task-output-wrap { position: relative; min-width: 0; }
.task-output { min-height: 100px; max-height: 50vh; margin: 0; overflow: auto; padding: var(--space-3); background: var(--muted); border-radius: var(--radius-lg); font: var(--text-sm)/1.5 var(--font-mono); white-space: pre-wrap; overflow-wrap: anywhere; }
.task-output-match { border-radius: 2px; background: var(--highlight); color: inherit; }
.task-output-match.is-current { background: var(--highlight-current); color: var(--highlight-current-foreground); }
.task-output-jump { position: absolute; right: var(--space-2); bottom: var(--space-2); border-radius: var(--radius-pill); box-shadow: var(--shadow-sm); }
.task-filter-empty { padding: var(--space-3) var(--space-2); text-align: center; }
</style>
