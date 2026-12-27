<script setup lang="ts">
import { computed, nextTick, onBeforeUnmount, onDeactivated, ref, useId } from "vue"
import { useI18n } from "vue-i18n"
import { useDialogImeGuard } from "../../components/dialog-ime"
import { useUiStore } from "../../stores/ui"

/**
 * Moves a Session into one of the sidebar's own groups or a new one,
 * renames a group, or names a new, empty one. Groups live in this browser,
 * as pinned Sessions do.
 */
const { t } = useI18n()
const ime = useDialogImeGuard()
const ui = useUiStore()
const id = useId()
const dialog = ref<HTMLDialogElement>()
const field = ref<HTMLInputElement>()
const mode = ref<"move" | "rename" | "create">("move")
const target = ref("")
const targets = ref<string[]>([])
const choice = ref("")
const name = ref("")
const initial = ref("")
const NEW = "new"

const naming = computed(() => mode.value !== "move" || choice.value === NEW)
const ready = computed(() => naming.value
  ? name.value.trim() !== "" && name.value.trim() !== initial.value
  : choice.value !== "" && (targets.value.length > 1 || choice.value !== ui.sessionGroupOf(target.value)?.id))

async function show(): Promise<void> {
  ime.composing.value = false
  if (dialog.value && !dialog.value.open) dialog.value.showModal()
  await nextTick()
  if (naming.value) field.value?.select()
}

/** Asks where one or more Sessions go: its own group is chosen, else the first one, else a new one. */
async function openMove(sessionIds: string | readonly string[]): Promise<void> {
  const list = typeof sessionIds === "string" ? [sessionIds] : [...sessionIds]
  if (list.length === 0) return
  mode.value = "move"
  targets.value = list
  target.value = list[0]!
  choice.value = ui.sessionGroupOf(target.value)?.id ?? ui.sessionGroups[0]?.id ?? NEW
  name.value = initial.value = ""
  await show()
}

async function openRename(groupId: string): Promise<void> {
  mode.value = "rename"
  target.value = groupId
  name.value = initial.value = ui.sessionGroups.find((group) => group.id === groupId)?.name ?? ""
  await show()
}

/** Names a new group, empty until Sessions move into it. */
async function openCreate(): Promise<void> {
  mode.value = "create"
  target.value = ""
  name.value = initial.value = ""
  await show()
}

async function pick(value: string): Promise<void> {
  choice.value = value
  if (value !== NEW) return
  await nextTick()
  field.value?.focus()
}

function close(): void { dialog.value?.close() }

function save(): void {
  if (!ready.value) return
  if (mode.value === "rename") ui.renameSessionGroup(target.value, name.value.trim())
  else if (mode.value === "create") ui.createSessionGroup(name.value.trim())
  else if (choice.value === NEW) {
    const created = ui.createSessionGroup(name.value.trim(), targets.value[0])
    if (created) for (const sessionId of targets.value.slice(1)) ui.moveToSessionGroup(sessionId, created)
  } else {
    for (const sessionId of targets.value) ui.moveToSessionGroup(sessionId, choice.value)
  }
  close()
}

onDeactivated(close)
onBeforeUnmount(close)
defineExpose({ openMove, openRename, openCreate })
</script>

<template>
  <dialog ref="dialog" class="ui-dialog" :aria-labelledby="id" @cancel="ime.cancel($event, close)" @compositionstart="ime.onCompositionStart" @compositionend="ime.onCompositionEnd">
    <form @keydown="ime.onFormKeydown" @submit.prevent="save">
      <header class="ui-dialog-header"><h2 :id="id" class="ui-dialog-title">{{ t({ move: "group.moveTitle", rename: "group.rename", create: "group.create" }[mode]) }}</h2></header>
      <div class="group-form">
        <template v-if="mode === 'move' && ui.sessionGroups.length">
          <label v-for="group in ui.sessionGroups" :key="group.id" class="ui-choice">
            <input class="ui-radio" type="radio" :name="id" :value="group.id" :checked="choice === group.id" @change="pick(group.id)">{{ group.name }}
          </label>
          <label class="ui-choice">
            <input class="ui-radio" type="radio" :name="id" :value="NEW" :checked="choice === NEW" @change="pick(NEW)">{{ t("group.new") }}
          </label>
        </template>
        <input v-if="naming" ref="field" v-model="name" class="ui-field" :placeholder="t('group.namePlaceholder')" :aria-label="t('group.namePlaceholder')" maxlength="60">
      </div>
      <footer class="ui-dialog-footer">
        <button type="button" class="ui-button" data-variant="secondary" @click="close">{{ t("common.cancel") }}</button>
        <button class="ui-button" data-variant="primary" :disabled="!ready">{{ t({ move: "group.move", rename: "common.save", create: "group.createAction" }[mode]) }}</button>
      </footer>
    </form>
  </dialog>
</template>

<style scoped>
.group-form { display: grid; gap: var(--space-3); margin-top: var(--space-4); }
</style>
