<script setup lang="ts">
import { computed, nextTick, onBeforeUnmount, ref, useId } from "vue"
import { useI18n } from "vue-i18n"
import { X } from "lucide-vue-next"
import { useDialogImeGuard } from "../../components/dialog-ime"
import type { SshHost } from "../../desktop"
import { useSshHostsStore } from "../../stores/ssh-hosts"

/**
 * Adds an SSH host, as Claude Code's SSH connection has it, or edits one: a name, what `ssh`
 * connects to, its port and the key it uses. A host added opens its window right away.
 */
const { t } = useI18n()
const ime = useDialogImeGuard()
const ssh = useSshHostsStore()
const id = useId()
const dialog = ref<HTMLDialogElement>()
const nameField = ref<HTMLInputElement>()
const editing = ref<string>()
const name = ref("")
const destination = ref("")
const port = ref("")
const identityFile = ref("")
const confirmingDelete = ref(false)
const saving = ref(false)
const deleting = ref(false)
const error = ref("")
let unmounted = false

const portNumber = computed(() => port.value.trim() === "" ? undefined : Number(port.value.trim()))
const portValid = computed(() => portNumber.value === undefined || (Number.isInteger(portNumber.value) && portNumber.value > 0 && portNumber.value < 65536))
const ready = computed(() => name.value.trim() !== "" && destination.value.trim() !== "" && portValid.value && !saving.value && !deleting.value)

async function open(host?: SshHost): Promise<void> {
  editing.value = host?.id
  name.value = host?.name ?? ""
  destination.value = host?.destination ?? ""
  port.value = host?.port === undefined ? "" : String(host.port)
  identityFile.value = host?.identityFile ?? ""
  confirmingDelete.value = false
  ime.composing.value = false
  error.value = ""
  if (dialog.value && !dialog.value.open) dialog.value.showModal()
  await nextTick()
  if (!unmounted) nameField.value?.focus()
}

function close(): void {
  if (saving.value || deleting.value) return
  dialog.value?.close()
}

async function submit(): Promise<void> {
  if (!ready.value) return
  saving.value = true
  error.value = ""
  try {
    const identity = identityFile.value.trim()
    const saved = await ssh.save({
      ...(editing.value === undefined ? {} : { id: editing.value }),
      name: name.value.trim(),
      destination: destination.value.trim(),
      ...(portNumber.value === undefined ? {} : { port: portNumber.value }),
      ...(identity === "" ? {} : { identityFile: identity }),
    })
    if (unmounted) return
    const added = editing.value === undefined
    saving.value = false
    close()
    if (added) void ssh.open(saved.id)
  } catch (cause) {
    if (!unmounted) error.value = cause instanceof Error ? cause.message : String(cause)
  } finally {
    if (!unmounted) saving.value = false
  }
}

async function remove(): Promise<void> {
  if (editing.value === undefined || saving.value || deleting.value) return
  if (!confirmingDelete.value) {
    confirmingDelete.value = true
    return
  }
  deleting.value = true
  try {
    await ssh.remove(editing.value)
    if (unmounted) return
    deleting.value = false
    close()
  } catch (cause) {
    if (!unmounted) {
      error.value = cause instanceof Error ? cause.message : String(cause)
      confirmingDelete.value = false
    }
  } finally { if (!unmounted) deleting.value = false }
}

onBeforeUnmount(() => {
  unmounted = true
  dialog.value?.close()
})
defineExpose({ open })
</script>

<template>
  <dialog ref="dialog" class="ui-dialog" :aria-labelledby="id" @cancel="ime.cancel($event, close)" @compositionstart="ime.onCompositionStart" @compositionend="ime.onCompositionEnd">
    <form @keydown="ime.onFormKeydown" @submit.prevent="submit">
      <header class="ui-dialog-header">
        <h2 :id="id" class="ui-dialog-title">{{ t(editing ? "ssh.edit" : "ssh.add") }}</h2>
        <button class="ui-icon-button ui-dialog-close" type="button" data-variant="close" data-size="sm" :aria-label="t('common.close')" :disabled="saving || deleting" @click="close"><X aria-hidden="true" /></button>
      </header>
      <div class="ssh-form">
        <label class="ssh-field">
          <span class="ssh-label">{{ t("ssh.name") }}</span>
          <input ref="nameField" v-model="name" class="ui-field" data-size="md" type="text" maxlength="80" spellcheck="false" autocomplete="off" :placeholder="t('ssh.namePlaceholder')">
        </label>
        <label class="ssh-field">
          <span class="ssh-label">{{ t("ssh.destination") }}</span>
          <input v-model="destination" class="ui-field" data-size="md" data-mono type="text" maxlength="255" spellcheck="false" autocomplete="off" autocapitalize="off" placeholder="user@host">
        </label>
        <div class="ssh-pair">
          <label class="ssh-field">
            <span class="ssh-label">{{ t("ssh.port") }}</span>
            <input v-model="port" class="ui-field" data-size="md" data-mono type="text" inputmode="numeric" maxlength="5" autocomplete="off" placeholder="22" :aria-invalid="!portValid">
          </label>
          <label class="ssh-field">
            <span class="ssh-label">{{ t("ssh.identityFile") }}</span>
            <input v-model="identityFile" class="ui-field" data-size="md" data-mono type="text" spellcheck="false" autocomplete="off" autocapitalize="off" placeholder="~/.ssh/id_ed25519">
          </label>
        </div>
        <p v-if="error" class="ui-banner" data-tone="danger" role="alert">{{ error }}</p>
      </div>
      <footer class="ui-dialog-footer">
        <button v-if="editing" type="button" class="ui-button ssh-delete" :data-variant="confirmingDelete ? 'danger' : 'danger-ghost'" :disabled="saving || deleting" @click="remove">{{ t(confirmingDelete ? "ssh.removeConfirm" : "ssh.remove") }}</button>
        <button type="button" class="ui-button" data-variant="secondary" :disabled="saving || deleting" @click="close">{{ t("common.cancel") }}</button>
        <button type="submit" class="ui-button" data-variant="primary" :disabled="!ready" :aria-busy="saving">{{ t(editing ? "common.save" : "environment.add") }}</button>
      </footer>
    </form>
  </dialog>
</template>

<style scoped>
.ssh-form { display: grid; gap: var(--space-4); margin-top: var(--space-4); }
.ssh-field { display: grid; min-width: 0; gap: var(--space-2); }
.ssh-label { font-size: var(--text-md); font-weight: var(--weight-medium); }
.ssh-pair { display: grid; grid-template-columns: 96px minmax(0, 1fr); gap: var(--space-3); }
.ssh-delete { margin-right: auto; }
</style>
