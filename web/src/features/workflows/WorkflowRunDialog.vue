<script setup lang="ts">
import { computed, onBeforeUnmount, ref, useId } from "vue"
import { RouterLink } from "vue-router"
import { useI18n } from "vue-i18n"
import { ChevronRight, X } from "lucide-vue-next"
import ChatMarkdown from "../../components/ChatMarkdown.vue"
import { readStoppedRun, runActive, type WorkflowRun } from "../../rpc/workflow"
import { useSecretMask } from "../../secret-mask"
import { useConnectionStore } from "../../stores/connection"
import { workspaceName } from "../../stores/sessions"
import { useToastStore } from "../../stores/toast"
import { formatElapsedSeconds } from "../session/transcript/timeline-time"
import { formatWhen } from "../schedules/schedule-form"
import { RUN_TONE, STAGE_TONE } from "./workflow-state"

/** One run as the page last read it: its stages with their results, its log, and a stop while it runs. */
const props = defineProps<{ runs: WorkflowRun[] }>()
const emit = defineEmits<{ changed: [] }>()
const { t, locale } = useI18n()
const shown = useSecretMask()
const connection = useConnectionStore()
const toast = useToastStore()
const id = useId()
const dialog = ref<HTMLDialogElement>()
const runId = ref<string>()
const stoppingIds = ref<Set<string>>(new Set())
let unmounted = false
const run = computed(() => props.runs.find((entry) => entry.runId === runId.value))
const params = computed(() => Object.entries(run.value?.params ?? {}))
const duration = computed(() => {
  const current = run.value
  return current?.endedAt === undefined ? undefined : formatElapsedSeconds(new Date(current.endedAt).getTime() - new Date(current.createdAt).getTime(), locale.value)
})

function open(target: string): void {
  runId.value = target
  if (dialog.value && !dialog.value.open) dialog.value.showModal()
}

function close(): void {
  dialog.value?.close()
}

async function stop(): Promise<void> {
  const current = run.value
  if (current === undefined || stoppingIds.value.has(current.runId)) return
  stoppingIds.value = new Set(stoppingIds.value).add(current.runId)
  try {
    const settled = await connection.client.call("workflow.stop", { run_id: current.runId }, readStoppedRun)
    if (!unmounted) {
      toast.push({ tone: "success", title: t("workflows.stopped"), description: t(`workflows.states.${settled.state}`) })
    }
  } catch (cause) {
    if (!unmounted) {
      toast.push({ tone: "danger", title: t("workflows.actionFailed"), description: cause instanceof Error ? cause.message : String(cause) })
    }
  } finally {
    if (!unmounted) {
      const next = new Set(stoppingIds.value)
      next.delete(current.runId)
      stoppingIds.value = next
      emit("changed")
    }
  }
}

function onDialogClick(event: MouseEvent): void {
  const element = dialog.value
  if (!element || event.target !== element) return
  const box = element.getBoundingClientRect()
  if (event.clientX < box.left || event.clientX > box.right || event.clientY < box.top || event.clientY > box.bottom) close()
}

onBeforeUnmount(() => {
  unmounted = true
  dialog.value?.close()
})
defineExpose({ open })
</script>

<template>
  <dialog ref="dialog" class="ui-dialog workflow-run-dialog" data-size="lg" :aria-labelledby="id" @cancel.prevent="close" @close="runId = undefined" @click="onDialogClick">
    <header class="ui-dialog-header">
      <div class="run-title">
        <h2 :id="id" class="ui-dialog-title">{{ run?.name ?? t("common.loading") }}</h2>
        <span v-if="run" class="ui-badge" :data-tone="RUN_TONE[run.state]">{{ t(`workflows.states.${run.state}`) }}</span>
      </div>
      <button type="button" class="ui-icon-button ui-dialog-close" data-variant="ghost" data-size="sm" :aria-label="t('common.close')" @click="close"><X aria-hidden="true" /></button>
    </header>
    <div v-if="run" class="run-body">
      <p class="run-meta">
        <span :title="run.cwd">{{ workspaceName(run.cwd) }}</span>
        <span>{{ formatWhen(new Date(run.createdAt), locale) }}</span>
        <span v-if="duration">{{ duration }}</span>
      </p>
      <dl v-if="params.length > 0" class="run-params">
        <template v-for="[name, value] in params" :key="name"><dt>{{ name }}</dt><dd>{{ shown(String(value)) }}</dd></template>
      </dl>
      <ol class="run-stages">
        <li v-for="stage in run.stages" :key="stage.id" class="run-stage">
          <div class="run-stage-head">
            <span class="ui-badge" data-size="sm" :data-tone="STAGE_TONE[stage.state]">{{ t(`workflows.stageStates.${stage.state}`) }}</span>
            <strong>{{ stage.id }}</strong>
            <RouterLink v-if="stage.sessionId" class="run-session" :to="{ name: 'chat-session', params: { sessionId: stage.sessionId } }" @click="close">{{ t("workflows.openSession") }}</RouterLink>
          </div>
          <p v-if="stage.reason" class="run-reason" :data-tone="stage.state === 'failed' || stage.state === 'lost' ? 'danger' : undefined">{{ shown(stage.reason) }}</p>
          <div v-if="stage.result" class="run-result"><ChatMarkdown :content="stage.result" :final="true" :message-id="`workflow-${run.runId}-${stage.id}`" /></div>
        </li>
      </ol>
      <details v-if="run.log.length > 0" class="run-log ui-disclosure">
        <summary><ChevronRight class="ui-disclosure-icon" aria-hidden="true" />{{ t("workflows.log") }}</summary>
        <ol>
          <li v-for="(entry, index) in run.log" :key="index"><time :datetime="entry.at">{{ new Date(entry.at).toLocaleTimeString(locale, { hour12: false }) }}</time>{{ shown(entry.message) }}</li>
        </ol>
      </details>
    </div>
    <footer class="ui-dialog-footer">
      <button v-if="run && runActive(run)" type="button" class="ui-button" data-variant="danger-ghost" :disabled="stoppingIds.has(run.runId) || run.state === 'stopping' || connection.phase !== 'connected'" @click="stop">{{ t("workflows.stop") }}</button>
      <button type="button" class="ui-button" data-variant="primary" @click="close">{{ t("common.close") }}</button>
    </footer>
  </dialog>
</template>

<style scoped>
.run-title { display: flex; min-width: 0; flex: 1; align-items: center; gap: var(--space-2); }
.run-title .ui-dialog-title { min-width: 0; overflow-wrap: anywhere; }
.run-body { display: grid; max-height: min(64vh, 620px); gap: var(--space-4); margin-top: var(--space-3); overflow-y: auto; }
.run-meta { display: flex; flex-wrap: wrap; gap: 2px var(--space-3); margin: 0; color: var(--muted-foreground); font-size: var(--text-xs); font-variant-numeric: tabular-nums; }
.run-params { display: grid; grid-template-columns: auto minmax(0, 1fr); gap: var(--space-1) var(--space-3); margin: 0; font-size: var(--text-sm); }
.run-params dt { color: var(--muted-foreground); }
.run-params dd { margin: 0; overflow-wrap: anywhere; white-space: pre-wrap; }
.run-stages { display: grid; gap: var(--space-3); margin: 0; padding: 0; list-style: none; }
.run-stage { display: grid; gap: var(--space-2); padding: var(--space-3); border: 1px solid var(--border); border-radius: var(--radius-lg); }
.run-stage-head { display: flex; align-items: center; gap: var(--space-2); font-size: var(--text-sm); }
.run-stage-head strong { font-weight: var(--weight-medium); }
.run-session { margin-left: auto; color: var(--primary-ink); font-size: var(--text-xs); text-decoration: none; }
.run-session:hover { text-decoration: underline; }
.run-reason { margin: 0; color: var(--muted-foreground); font-size: var(--text-xs); overflow-wrap: anywhere; }
.run-reason[data-tone="danger"] { color: var(--danger); }
.run-result { max-height: 260px; overflow-y: auto; font-size: var(--text-sm); }
.run-log ol { display: grid; gap: 2px; margin: var(--space-2) 0 0; padding: 0; list-style: none; font-size: var(--text-xs); }
.run-log li { display: flex; gap: var(--space-3); overflow-wrap: anywhere; }
.run-log time { flex: none; color: var(--muted-foreground); font-variant-numeric: tabular-nums; }
</style>
