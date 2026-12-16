<script setup lang="ts">
import { computed, nextTick, ref, watch } from "vue"
import { useI18n } from "vue-i18n"
import { EyeOff, LoaderCircle, Square, SquareTerminal, X } from "lucide-vue-next"
import type { ShellOutcome } from "../../../rpc/shell"
import { parseAnsi, type AnsiSpan } from "./ansi"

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
}>()
const emit = defineEmits<{ stop: []; dismiss: [] }>()
const { t } = useI18n()
const pre = ref<HTMLElement>()
const outputSpans = computed<AnsiSpan[] | undefined>(() => props.output.includes("\x1b") ? parseAnsi(props.output) : undefined)

const running = computed(() => props.outcome === undefined && props.error === undefined)
const status = computed(() => {
  const outcome = props.outcome
  if (outcome === undefined) return undefined
  if (outcome.status === "stopped") return { tone: "muted", text: t("shell.stopped") }
  if (outcome.status === "failed") return { tone: "danger", text: t("shell.failed", { reason: outcome.reason ?? outcome.exit ?? "" }) }
  if (outcome.exit === undefined || outcome.exit === "0") return undefined
  return { tone: "danger", text: /^-?\d+$/.test(outcome.exit) ? t("shell.exit", { code: outcome.exit }) : t("shell.signal", { signal: outcome.exit }) }
})
watch(() => props.output, async () => {
  if (!running.value) return
  await nextTick()
  if (pre.value) pre.value.scrollTop = pre.value.scrollHeight
})
</script>

<template>
  <div class="shell-run" :data-running="running || undefined">
    <div class="shell-run-head">
      <SquareTerminal :size="14" class="shell-run-icon" aria-hidden="true" />
      <code class="shell-run-command" data-find>{{ command }}</code>
      <span v-if="private" class="shell-run-private" :aria-label="t('shell.private')" v-tooltip="t('shell.private')"><EyeOff :size="13" aria-hidden="true" /></span>
      <span v-if="running" class="shell-run-status" role="status"><LoaderCircle :size="13" class="is-spinning" aria-hidden="true" /><span class="sr-only">{{ t("shell.running") }}</span></span>
      <span v-else-if="status" class="shell-run-status" :data-tone="status.tone">{{ status.text }}</span>
      <button v-if="running" type="button" class="ui-icon-button" data-variant="ghost" data-size="xs" :disabled="stopping" :aria-label="t('shell.stop')" v-tooltip="t('shell.stop')" @click="emit('stop')"><Square fill="currentColor" aria-hidden="true" /></button>
      <button v-else-if="dismissible" type="button" class="ui-icon-button" data-variant="ghost" data-size="xs" :aria-label="t('common.close')" @click="emit('dismiss')"><X aria-hidden="true" /></button>
    </div>
    <pre v-if="output !== ''" ref="pre" class="shell-run-output" data-find><template v-if="outputSpans"><span v-for="(span, index) in outputSpans" :key="index" class="ansi-tone" :data-tone="span.tone" :class="{ 'is-bold': span.bold, 'is-dim': span.dim }">{{ span.text }}</span></template><template v-else>{{ output }}</template></pre>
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
.shell-run-output { max-height: 320px; margin: 0; padding: var(--space-2) var(--space-3); overflow: auto; border-top: 1px solid var(--border); background: var(--muted); font: var(--text-xs)/var(--leading-relaxed) var(--font-mono); white-space: pre-wrap; overflow-wrap: anywhere; }
.shell-run-note { margin: 0; padding: var(--space-1) var(--space-3) var(--space-2); color: var(--muted-foreground); font-size: var(--text-xs); }
.shell-run-note[data-tone="danger"] { color: var(--danger); }
</style>
