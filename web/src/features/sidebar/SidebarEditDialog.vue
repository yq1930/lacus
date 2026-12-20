<script setup lang="ts">
import { computed, nextTick, onBeforeUnmount, ref, useId } from "vue"
import { useI18n } from "vue-i18n"
import { useConnectionStore } from "../../stores/connection"
import { useUiStore } from "../../stores/ui"
import { offeredSidebarItems, SIDEBAR_ITEM_META } from "./sidebar-items"

/**
 * Edit sidebar, as Claude Code's: which shortcuts sit at the top of the sidebar; the others
 * wait under More. A choice applies at once, so the dialog only has Done.
 */
const { t } = useI18n()
const ui = useUiStore()
const connection = useConnectionStore()
const id = useId()
const dialog = ref<HTMLDialogElement>()
const items = computed(() => offeredSidebarItems(connection))

async function open(): Promise<void> {
  if (dialog.value && !dialog.value.open) dialog.value.showModal()
  await nextTick()
  dialog.value?.querySelector<HTMLInputElement>("input")?.focus()
}

function close(): void { dialog.value?.close() }

onBeforeUnmount(close)
defineExpose({ open })
</script>

<template>
  <dialog ref="dialog" class="ui-dialog" :aria-labelledby="id" :aria-describedby="`${id}-hint`" @cancel.prevent="close">
    <header class="ui-dialog-header">
      <div>
        <h2 :id="id" class="ui-dialog-title">{{ t("sidebar.editTitle") }}</h2>
        <p :id="`${id}-hint`" class="ui-dialog-description">{{ t("sidebar.editHint") }}</p>
      </div>
    </header>
    <div class="sidebar-edit-list">
      <label v-for="item in items" :key="item" class="ui-choice">
        <input class="ui-check" type="checkbox" :checked="ui.sidebarItems.includes(item)" @change="ui.setSidebarItem(item, ($event.target as HTMLInputElement).checked)">
        <component :is="SIDEBAR_ITEM_META[item].icon" class="sidebar-edit-icon" aria-hidden="true" />
        <span>{{ t(SIDEBAR_ITEM_META[item].label) }}</span>
      </label>
    </div>
    <footer class="ui-dialog-footer">
      <button type="button" class="ui-button" data-variant="primary" @click="close">{{ t("common.done") }}</button>
    </footer>
  </dialog>
</template>

<style scoped>
.sidebar-edit-list { display: grid; gap: var(--space-3); margin-top: var(--space-4); }
.sidebar-edit-icon { width: 16px; height: 16px; flex: none; margin-left: var(--space-1); color: var(--muted-foreground); }
.ui-choice { gap: var(--space-2); }
</style>
