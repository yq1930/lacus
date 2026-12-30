<script setup lang="ts">
import { nextTick, onBeforeUnmount, ref, useId } from "vue"
import { useI18n } from "vue-i18n"
import { useDialogImeGuard } from "../../components/dialog-ime"
import { MAIN_BRANCH, type SessionSummary } from "../../rpc/protocol"
import { readStartedRun, type WorkflowDefinition } from "../../rpc/workflow"
import { useConnectionStore } from "../../stores/connection"

/** Starts a definition with the parameters typed for it (`workflow.start`). */
const emit = defineEmits<{ started: [runId: string] }>()
const { t } = useI18n()
const ime = useDialogImeGuard()
const connection = useConnectionStore()
const id = useId()
const dialog = ref<HTMLDialogElement>()
const form = ref<HTMLFormElement>()
const definition = ref<WorkflowDefinition>()
const cwd = ref("")
const session = ref<SessionSummary>()
const values = ref<Record<string, string>>({})
const report = ref(false)
const starting = ref(false)
const error = ref("")
let generation = 0

async function open(target: WorkflowDefinition, workspace: string, reportTo: SessionSummary | undefined): Promise<void> {
  ++generation
  definition.value = target
  cwd.value = workspace
  session.value = reportTo
  values.value = Object.fromEntries(target.parameters.map((parameter) => [parameter.name, parameter.default ?? ""]))
  report.value = reportTo !== undefined
  starting.value = false
  error.value = ""
  ime.composing.value = false
  if (dialog.value && !dialog.value.open) dialog.value.showModal()
  await nextTick()
  form.value?.querySelector<HTMLElement>("textarea, button[type=submit]")?.focus()
}

function close(): void {
  if (starting.value) return
  ++generation
  dialog.value?.close()
}

async function start(): Promise<void> {
  const target = definition.value
  if (target === undefined || starting.value) return
  const request = ++generation
  starting.value = true
  error.value = ""
  // A parameter left at its listed default is not sent, so the owner applies
  // the whole default even where the listing shows a cut preview of it.
  const params = Object.fromEntries(target.parameters.flatMap((parameter) => {
    const value = values.value[parameter.name] ?? ""
    return value === (parameter.default ?? "") ? [] : [[parameter.name, value]]
  }))
  try {
    const runId = await connection.client.call("workflow.start", {
      name: target.name,
      source: target.source,
      cwd: cwd.value,
      params,
      ...(report.value && session.value ? { report_to: { session_id: session.value.sessionId, branch_id: MAIN_BRANCH } } : {}),
    }, readStartedRun)
    if (request !== generation) return
    starting.value = false
    close()
    emit("started", runId)
  } catch (cause) {
    if (request === generation) error.value = cause instanceof Error ? cause.message : String(cause)
  } finally {
    if (request === generation) starting.value = false
  }
}

onBeforeUnmount(() => {
  ++generation
  starting.value = false
  dialog.value?.close()
})
defineExpose({ open })
</script>

<template>
  <dialog ref="dialog" class="ui-dialog workflow-start" data-size="lg" :aria-labelledby="id" @cancel="ime.cancel($event, close)" @compositionstart="ime.onCompositionStart" @compositionend="ime.onCompositionEnd" @focusout="ime.composing.value = false">
    <form ref="form" @keydown="ime.onFormKeydown" @submit.prevent="start">
      <header class="ui-dialog-header"><h2 :id="id" class="ui-dialog-title">{{ t("workflows.startTitle", { name: definition?.name ?? "" }) }}</h2></header>
      <div class="workflow-fields">
        <label v-for="parameter in definition?.parameters ?? []" :key="parameter.name">
          <span class="ui-label">{{ parameter.name }}</span>
          <textarea v-model="values[parameter.name]" class="ui-field" rows="2" :placeholder="parameter.description" :required="parameter.required === true && parameter.default === undefined" />
        </label>
        <label v-if="session" class="ui-choice workflow-report"><input v-model="report" class="ui-check" type="checkbox" />{{ t("workflows.reportTo", { title: session.title ?? session.preview ?? session.sessionId.slice(0, 8) }) }}</label>
        <p v-if="error" class="ui-banner" data-tone="danger" role="alert">{{ error }}</p>
      </div>
      <footer class="ui-dialog-footer">
        <button type="button" class="ui-button" data-variant="secondary" :disabled="starting" @click="close">{{ t("common.cancel") }}</button>
        <button type="submit" class="ui-button" data-variant="primary" :disabled="starting || connection.phase !== 'connected'">{{ t("workflows.run") }}</button>
      </footer>
    </form>
  </dialog>
</template>

<style scoped>
.workflow-fields { display: grid; gap: var(--space-3); margin-top: var(--space-4); }
.workflow-fields label:not(.ui-choice) { display: block; }
.workflow-fields textarea { resize: vertical; }
.workflow-report { font-size: var(--text-sm); }
</style>
