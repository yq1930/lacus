<script setup lang="ts">
import { computed, ref } from "vue"
import { useI18n } from "vue-i18n"
import { AppWindow, Archive, Circle, CircleDot, Columns2, Copy, FolderInput, FolderOutput, Pencil, Pin, PinOff, Trash2 } from "lucide-vue-next"
import RowActionMenu from "../../components/RowActionMenu.vue"
import { useConnectionStore } from "../../stores/connection"
import { sessionName } from "../../stores/sessions"
import { useUiStore } from "../../stores/ui"
import type { SessionSummary } from "../../rpc/protocol"
import type { SessionAction } from "./session-actions"
import { canChooseWorkspace as inDesktopShell, soloWindow } from "../../desktop"

/**
 * What can be done with a Session, from its row's ⋯ button or a right click on the row (`open`):
 * the sidebar's rows and the All sessions page's.
 */
const props = defineProps<{ session: SessionSummary; activeSessionId?: string; busy?: boolean }>()
const emit = defineEmits<{ action: [kind: SessionAction, session: SessionSummary]; copy: [path: string] }>()
const { t } = useI18n()
const connection = useConnectionStore()
const ui = useUiStore()
const menu = ref<InstanceType<typeof RowActionMenu>>()
const name = computed(() => sessionName(props.session))
const pinned = computed(() => ui.pinnedSessions.includes(props.session.sessionId))
const unread = computed(() => ui.unread.includes(props.session.sessionId))
const grouped = computed(() => ui.sessionGroupOf(props.session.sessionId) !== undefined)

defineExpose({ open: (event: MouseEvent) => menu.value?.open(event) })
</script>

<template>
  <RowActionMenu ref="menu" :label="t('sidebar.sessionActions', { name })">
    <button type="button" class="ui-menu-item" @click="ui.togglePinned(session.sessionId)"><PinOff v-if="pinned" aria-hidden="true" /><Pin v-else aria-hidden="true" />{{ t(pinned ? "sidebar.unpin" : "sidebar.pin") }}</button>
    <button type="button" class="ui-menu-item" @click="emit('action', 'group', session)"><FolderInput aria-hidden="true" />{{ t("sidebar.moveToGroup") }}</button>
    <button v-if="grouped" type="button" class="ui-menu-item" @click="ui.moveToSessionGroup(session.sessionId, undefined)"><FolderOutput aria-hidden="true" />{{ t("sidebar.removeFromGroup") }}</button>
    <button v-if="connection.supports('session.methods')" type="button" class="ui-menu-item" :disabled="busy || connection.phase !== 'connected'" @click="emit('action', 'rename', session)"><Pencil aria-hidden="true" />{{ t("sidebar.rename") }}</button>
    <button v-if="connection.supports('session.archive')" type="button" class="ui-menu-item" :disabled="busy || session.running || connection.phase !== 'connected'" @click="emit('action', 'archive', session)"><Archive aria-hidden="true" />{{ t("sidebar.archive") }}</button>
    <button v-if="session.sessionId !== activeSessionId && session.sessionId !== ui.visibleSplitSessionId" type="button" class="ui-menu-item" @click="ui.setUnread(session.sessionId, !unread)"><Circle v-if="unread" aria-hidden="true" /><CircleDot v-else aria-hidden="true" />{{ t(unread ? "sidebar.markRead" : "sidebar.markUnread") }}</button>
    <button v-if="ui.splitAvailable && activeSessionId !== undefined && session.sessionId !== activeSessionId && session.sessionId !== ui.visibleSplitSessionId" type="button" class="ui-menu-item" @click="ui.openSplit(session.sessionId)"><Columns2 aria-hidden="true" />{{ t("split.open") }}</button>
    <button v-if="inDesktopShell && !soloWindow" type="button" class="ui-menu-item" @click="emit('action', 'window', session)"><AppWindow aria-hidden="true" />{{ t("session.openWindow") }}</button>
    <button type="button" class="ui-menu-item" @click="emit('copy', session.cwd)"><Copy aria-hidden="true" />{{ t("workspace.copyPath") }}</button>
    <button v-if="connection.supports('session.delete')" type="button" class="ui-menu-item" data-tone="danger" :disabled="busy || session.running || connection.phase !== 'connected'" @click="emit('action', 'delete', session)"><Trash2 aria-hidden="true" />{{ t("sidebar.delete") }}</button>
  </RowActionMenu>
</template>
