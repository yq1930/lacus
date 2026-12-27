<script setup lang="ts">
import { nextTick, onBeforeUnmount, ref, useId } from "vue"
import { useI18n } from "vue-i18n"
import { useDialogImeGuard } from "../../components/dialog-ime"
import { canChooseWorkspace, chooseWorkspace } from "../../desktop"
import { isAbsolutePath } from "../../stores/sessions"

const emit = defineEmits<{ select: [cwd: string] }>()
const { t } = useI18n()
const ime = useDialogImeGuard()
const id = useId()
const dialog = ref<HTMLDialogElement>()
const field = ref<HTMLInputElement>()
const path = ref("")
const error = ref("")
const choosing = ref(false)
let unmounted = false
async function open(current = ""): Promise<void> {
  if (choosing.value) return
  path.value = current
  ime.composing.value = false
  error.value = ""
  if (canChooseWorkspace) {
    choosing.value = true
    try {
      const chosen = await chooseWorkspace(current)
      if (unmounted) return
      if (chosen !== null) emit("select", chosen)
      return
    } catch (cause) { if (!unmounted) error.value = cause instanceof Error ? cause.message : String(cause) }
    finally { if (!unmounted) choosing.value = false }
  }
  if (dialog.value && !dialog.value.open) dialog.value.showModal()
  await nextTick()
  if (!unmounted) field.value?.focus()
}
function select(): void {
  if (unmounted) return
  const value = path.value.trim()
  if (!isAbsolutePath(value)) { error.value = t("workspace.absoluteRequired"); return }
  emit("select", value)
  dialog.value?.close()
}

function close(): void { dialog.value?.close() }

onBeforeUnmount(() => {
  unmounted = true
  dialog.value?.close()
})
defineExpose({ open })
</script>

<template>
  <dialog ref="dialog" class="ui-dialog" data-size="md" :aria-labelledby="id" @cancel="ime.cancel($event, close)" @compositionstart="ime.onCompositionStart" @compositionend="ime.onCompositionEnd">
    <form @keydown="ime.onFormKeydown" @submit.prevent="select">
      <header class="ui-dialog-header"><h2 :id="id" class="ui-dialog-title">{{ t("workspace.open") }}</h2></header>
      <div class="workspace-form"><label>{{ t("newThread.pathLabel") }}<input ref="field" v-model="path" class="ui-field" required placeholder="/path/to/project" spellcheck="false" /></label><p v-if="error" class="ui-banner" data-tone="danger" role="alert">{{ error }}</p></div>
      <footer class="ui-dialog-footer"><button type="button" class="ui-button" data-variant="secondary" @click="close">{{ t("common.cancel") }}</button><button class="ui-button" data-variant="primary" :disabled="!path.trim()">{{ t("workspace.open") }}</button></footer>
    </form>
  </dialog>
</template>

<style scoped>
.workspace-form { display: grid; gap: var(--space-3); padding: var(--space-4); }
.workspace-form label { display: grid; gap: var(--space-2); }
</style>
