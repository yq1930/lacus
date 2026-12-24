<script setup lang="ts">
import { computed, inject, nextTick, onBeforeUnmount, onDeactivated, ref, watch } from "vue"
import { useI18n } from "vue-i18n"
import { ArrowDown, Check, Copy, EyeOff, LoaderCircle, Square, SquareTerminal, Terminal, WrapText, Wrench, X } from "lucide-vue-next"
import { copyText } from "../../../clipboard"
import { outputWrap, sendCommandToTerminal, toggleOutputWrap } from "../../../components/markdown-code"
import { LINK_CONTEXT } from "../../../components/link-context"
import type { ShellOutcome } from "../../../rpc/shell"
import { usePanesStore } from "../../../stores/panes"
import { useTerminalsStore } from "../../../stores/terminals"
import { useToastStore } from "../../../stores/toast"
import { useUiStore } from "../../../stores/ui"
import { parseAnsi, stripAnsi, type AnsiSpan } from "./ansi"

/** A shell mode run: the command, its output and how it ended; a running one can be stopped, and a finished one started here dismissed. */
const props = defineProps<{
  command: string
  output: string
  outcome?: ShellOutcome
  /** `!!`: the output never reaches the agent. */
  private?: boolean
  stopping?: boolean
  error?: string
  dismissible?: boolean
  sessionId?: string
  cwd?: string
}>()
const emit = defineEmits<{ stop: []; dismiss: [] }>()
const { t } = useI18n()
const panes = usePanesStore()
const terminals = useTerminalsStore()
const toast = useToastStore()
const ui = useUiStore()
const link = inject(LINK_CONTEXT, undefined)
const pre = ref<HTMLElement>()
const COLLAPSED_OUTPUT_LINES = 12
const ASK_AI_OUTPUT_LINES = 30
const outputCollapsed = ref(true)
const copied = ref<"command" | "output">()
const rerunning = ref(false)
const following = ref(true)
let copiedTimer: ReturnType<typeof setTimeout> | undefined

const outputLines = computed(() => props.output === "" ? [] : props.output.replace(/\r\n?/g, "\n").split("\n"))
const outputLineCount = computed(() => outputLines.value.length)
const collapsibleOutput = computed(() => outputLineCount.value > COLLAPSED_OUTPUT_LINES)
const shownOutput = computed(() => collapsibleOutput.value && outputCollapsed.value
  ? outputLines.value.slice(-COLLAPSED_OUTPUT_LINES).join("\n")
  : props.output)
const outputSpans = computed<AnsiSpan[] | undefined>(() => shownOutput.value.includes("\x1b") ? parseAnsi(shownOutput.value) : undefined)

const running = computed(() => props.outcome === undefined && props.error === undefined)
const status = computed(() => {
  const outcome = props.outcome
  if (outcome === undefined) return undefined
  if (outcome.status === "stopped") return { tone: "muted", text: t("shell.stopped") }
  if (outcome.status === "failed") return { tone: "danger", text: t("shell.failed", { reason: outcome.reason ?? outcome.exit ?? "" }) }
  if (outcome.exit === undefined || outcome.exit === "0") return undefined
  return { tone: "danger", text: /^-?\d+$/.test(outcome.exit) ? t("shell.exit", { code: outcome.exit }) : t("shell.signal", { signal: outcome.exit }) }
})
const failed = computed(() => props.outcome === undefined
  ? props.error !== undefined
  : props.outcome.status === "failed"
    || (props.outcome.exit !== undefined && props.outcome.exit !== "" && props.outcome.exit !== "0"))
const failureDetail = computed(() => {
  const outcome = props.outcome
  if (outcome === undefined) return props.error ?? ""
  const exit = outcome.exit
  const exitLabel = exit === undefined || exit === "" || exit === "0" ? "" : /^-?\d+$/.test(exit) ? t("shell.exit", { code: exit }) : t("shell.signal", { signal: exit })
  const reason = outcome.status === "failed" && outcome.reason !== undefined && outcome.reason !== "" ? outcome.reason : ""
  return [reason, exitLabel].filter((part) => part !== "").join(" · ")
})
const sessionId = computed(() => props.sessionId ?? link?.value?.sessionId)
const cwd = computed(() => props.cwd ?? link?.value?.base)
const canRerun = computed(() => terminals.available && props.command.trim() !== "")
const canAskAiFix = computed(() => failed.value && sessionId.value !== undefined)

function onOutputScroll(event: Event): void {
  const box = event.currentTarget as HTMLElement | null
  if (box === null) return
  following.value = box.scrollHeight - box.scrollTop - box.clientHeight <= 24
}

async function followOutput(): Promise<void> {
  following.value = true
  await nextTick()
  const box = pre.value
  if (box !== null && box !== undefined) box.scrollTop = box.scrollHeight
}

async function copyValue(kind: "command" | "output", value: string, title: string): Promise<void> {
  if (value === "") return
  try {
    await copyText(value)
    copied.value = kind
    clearTimeout(copiedTimer)
    copiedTimer = setTimeout(() => { if (copied.value === kind) copied.value = undefined }, 1500)
    toast.push({ tone: "success", title: t(title) })
  } catch {
    toast.push({ tone: "danger", title: t("chat.copyFailed") })
  }
}
function copyCommand(): void {
  void copyValue("command", props.command, "shell.commandCopied")
}
function copyOutput(): void {
  void copyValue("output", stripAnsi(props.output), "shell.outputCopied")
}
async function rerunInTerminal(): Promise<void> {
  const target = sessionId.value
  if (!canRerun.value || target === undefined || rerunning.value) return
  rerunning.value = true
  try {
    await sendCommandToTerminal(target, cwd.value ?? "", props.command, { panes, terminals, toast, t })
  } finally {
    rerunning.value = false
  }
}
function askAiToFix(): void {
  const target = sessionId.value
  if (target === undefined || !failed.value) return
  const detail = failureDetail.value
  const output = stripAnsi(props.output).replace(/\r\n?/g, "\n").split("\n").slice(-ASK_AI_OUTPUT_LINES).join("\n") || t("shell.noOutput")
  const exitPart = detail === "" ? "" : ` (${detail})`
  ui.requestComposerInsert(target, t("shell.askAiFixPrompt", { command: props.command, detail: exitPart, output }))
}

watch(() => props.output, async () => {
  if (!running.value || !following.value) return
  await nextTick()
  if (pre.value && following.value) pre.value.scrollTop = pre.value.scrollHeight
})
watch([running, () => props.command], ([isRunning]) => {
  if (isRunning) following.value = true
})
function clearTimers(): void {
  clearTimeout(copiedTimer)
  copiedTimer = undefined
  copied.value = undefined
}
onBeforeUnmount(clearTimers)
onDeactivated(clearTimers)
</script>

<template>
  <div class="shell-run" :data-running="running || undefined">
    <div class="shell-run-head">
      <SquareTerminal :size="14" class="shell-run-icon" aria-hidden="true" />
      <code class="shell-run-command" data-find>{{ command }}</code>
      <span v-if="private" class="shell-run-private" :aria-label="t('shell.private')" v-tooltip="t('shell.private')"><EyeOff :size="13" aria-hidden="true" /></span>
      <span v-if="running" class="shell-run-status" role="status"><LoaderCircle :size="13" class="is-spinning" aria-hidden="true" /><span class="sr-only">{{ t("shell.running") }}</span></span>
      <span v-else-if="status" class="shell-run-status" :data-tone="status.tone">{{ status.text }}</span>
      <div class="shell-run-actions">
        <button type="button" class="ui-icon-button shell-run-wrap-toggle" data-variant="ghost" data-size="xs" :aria-pressed="outputWrap" :aria-label="t(outputWrap ? 'work.unwrapLines' : 'work.wrapLines')" v-tooltip="t(outputWrap ? 'work.unwrapLines' : 'work.wrapLines')" @click="toggleOutputWrap">
          <WrapText :size="12" aria-hidden="true" />
        </button>
        <button v-if="command !== ''" type="button" class="ui-icon-button" data-variant="ghost" data-size="xs" :aria-label="t('shell.copyCommand')" v-tooltip="t('shell.copyCommand')" @click="copyCommand">
          <Check v-if="copied === 'command'" aria-hidden="true" />
          <Copy v-else aria-hidden="true" />
        </button>
        <button v-if="output !== ''" type="button" class="ui-icon-button" data-variant="ghost" data-size="xs" :aria-label="t('shell.copyOutput')" v-tooltip="t('shell.copyOutput')" @click="copyOutput">
          <Check v-if="copied === 'output'" aria-hidden="true" />
          <Copy v-else aria-hidden="true" />
        </button>
        <button v-if="canRerun" type="button" class="ui-icon-button" data-variant="ghost" data-size="xs" :disabled="rerunning" :aria-label="t('shell.rerunTerminal')" v-tooltip="t('shell.rerunTerminal')" @click="rerunInTerminal">
          <LoaderCircle v-if="rerunning" class="is-spinning" aria-hidden="true" />
          <Terminal v-else aria-hidden="true" />
        </button>
        <button v-if="canAskAiFix" type="button" class="ui-button" data-variant="secondary" data-size="xs" :aria-label="t('shell.askAiFix')" v-tooltip="t('shell.askAiFix')" @click="askAiToFix">
          <Wrench aria-hidden="true" />{{ t("shell.askAiFix") }}
        </button>
        <button v-if="running" type="button" class="ui-icon-button" data-variant="ghost" data-size="xs" :disabled="stopping" :aria-label="t('shell.stop')" v-tooltip="t('shell.stop')" @click="emit('stop')"><Square fill="currentColor" aria-hidden="true" /></button>
        <button v-else-if="dismissible" type="button" class="ui-icon-button" data-variant="ghost" data-size="xs" :aria-label="t('common.close')" @click="emit('dismiss')"><X aria-hidden="true" /></button>
      </div>
    </div>
    <div v-if="collapsibleOutput" class="shell-run-output-bar">
      <button type="button" class="ui-button shell-run-toggle" data-variant="ghost" data-size="xs" :aria-expanded="!outputCollapsed" @click="outputCollapsed = !outputCollapsed">
        {{ t(outputCollapsed ? "shell.expandOutput" : "shell.collapseOutput") }}<span class="ui-badge" data-size="sm" data-mono>{{ outputLineCount }}</span>
      </button>
    </div>
    <div v-if="output !== ''" class="shell-run-output-wrap">
      <pre ref="pre" class="shell-run-output" :class="{ 'is-nowrap': !outputWrap }" data-find @scroll.passive="onOutputScroll"><template v-if="outputSpans"><span v-for="(span, index) in outputSpans" :key="index" class="ansi-tone" :data-tone="span.tone" :class="{ 'is-bold': span.bold, 'is-dim': span.dim }">{{ span.text }}</span></template><template v-else>{{ shownOutput }}</template></pre>
      <button v-if="running && !following" type="button" class="shell-run-follow-pill" :aria-label="t('work.followOutput')" @click="followOutput">
        <ArrowDown :size="12" aria-hidden="true" />{{ t("work.followOutput") }}
      </button>
    </div>
    <p v-if="outcome?.truncated" class="shell-run-note">{{ t("shell.truncated") }}</p>
    <p v-if="error" class="shell-run-note" data-tone="danger" role="alert">{{ error }}</p>
  </div>
</template>

<style scoped>
.shell-run { min-width: 0; margin-block: var(--space-2); border: 1px solid var(--border); border-radius: var(--radius-lg); background: var(--card); overflow: hidden; }
.shell-run-head { display: flex; min-width: 0; align-items: center; gap: var(--space-2); padding: var(--space-2) var(--space-3); }
.shell-run-icon { flex: none; color: var(--muted-foreground); }
.shell-run-command { min-width: 0; flex: 1; overflow: hidden; font: var(--text-sm)/var(--leading-snug) var(--font-mono); text-overflow: ellipsis; white-space: nowrap; }
.shell-run-private { display: inline-flex; color: var(--muted-foreground); }
.shell-run-status { display: inline-flex; flex: none; align-items: center; color: var(--muted-foreground); font-size: var(--text-xs); }
.shell-run-status[data-tone="danger"] { color: var(--danger); }
.shell-run-actions { display: flex; flex: none; flex-wrap: wrap; align-items: center; justify-content: flex-end; gap: 1px; }
.shell-run-actions .ui-icon-button[aria-pressed="true"] { background: var(--primary-soft); color: var(--primary-ink); }
.shell-run-output-bar { display: flex; justify-content: flex-end; padding: 0 var(--space-2); border-top: 1px solid var(--border); background: var(--muted); }
.shell-run-toggle { color: var(--muted-foreground); }
.shell-run-output-wrap { position: relative; }
.shell-run-output { max-height: 320px; margin: 0; padding: var(--space-2) var(--space-3); overflow: auto; border-top: 1px solid var(--border); background: var(--muted); font: var(--text-xs)/var(--leading-relaxed) var(--font-mono); white-space: pre-wrap; overflow-wrap: anywhere; }
.shell-run-output.is-nowrap { white-space: pre; overflow-wrap: normal; }
.shell-run-output-bar + .shell-run-output-wrap .shell-run-output { border-top: 0; }
.shell-run-follow-pill { position: absolute; right: var(--space-2); bottom: var(--space-2); z-index: 1; display: inline-flex; height: 22px; align-items: center; justify-content: center; gap: 4px; padding: 0 9px; border: 1px solid color-mix(in oklab, var(--primary) 35%, var(--border)); border-radius: var(--radius-pill); background: var(--card); color: var(--primary-ink); font: inherit; font-size: var(--text-2xs); font-weight: var(--weight-medium); line-height: 1.15; white-space: nowrap; cursor: pointer; box-shadow: var(--shadow-xs); animation: ui-rise-in var(--duration-fast) var(--ease-spring) both; transition: border-color var(--duration-hover) ease, background-color var(--duration-hover) ease, transform var(--duration-press) var(--ease-out); }
.shell-run-follow-pill:hover { border-color: var(--primary); background: var(--primary-soft); }
.shell-run-follow-pill:active { transform: scale(.96); }
.shell-run-follow-pill:focus-visible { outline: none; box-shadow: var(--focus-ring); }
.shell-run-note { margin: 0; padding: var(--space-1) var(--space-3) var(--space-2); color: var(--muted-foreground); font-size: var(--text-xs); }
.shell-run-note[data-tone="danger"] { color: var(--danger); }
@media (prefers-reduced-motion: reduce) {
  .shell-run-follow-pill { animation: none; transition: none; }
  .shell-run-follow-pill:active { transform: none; }
}
</style>
