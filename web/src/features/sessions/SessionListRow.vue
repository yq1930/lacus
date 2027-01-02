<script setup lang="ts">
import { computed, ref } from "vue"
import { RouterLink } from "vue-router"
import { useI18n } from "vue-i18n"
import { Archive, ArchiveRestore, Folder, LoaderCircle, Trash2, TriangleAlert } from "lucide-vue-next"
import type { SessionSummary } from "../../rpc/protocol"
import { useSecretMask } from "../../secret-mask"
import { useConnectionStore } from "../../stores/connection"
import { useGitStore } from "../../stores/git"
import { sessionName, useSessionsStore, workspaceName } from "../../stores/sessions"
import SessionRowMenu from "../sidebar/SessionRowMenu.vue"
import type { SessionAction } from "../sidebar/session-actions"
import { useSessionState } from "../sidebar/session-state"
import { formatTurnTime } from "../session/transcript/timeline-time"

/**
 * One Session on the All sessions page: its state, title and first message, then its folder, model
 * and last activity. It opens the Session, or picks it while the page selects; an archived one is
 * restored or deleted from its row.
 */
const props = defineProps<{ session: SessionSummary; archived: boolean; selecting: boolean; selected: boolean; now: number; busy?: boolean }>()
const emit = defineEmits<{ toggle: [selected: boolean, shiftKey: boolean]; action: [kind: SessionAction, session: SessionSummary]; copy: [path: string]; restore: [session: SessionSummary]; remove: [session: SessionSummary] }>()
const shiftPressed = ref(false)
const { t, locale } = useI18n()
const shown = useSecretMask()
const connection = useConnectionStore()
const sessions = useSessionsStore()
const git = useGitStore()
const stateOf = useSessionState()
const menu = ref<InstanceType<typeof SessionRowMenu>>()
const state = computed(() => props.archived ? "idle" : stateOf(props.session))
const name = computed(() => shown.value(sessionName(props.session)))
/** The first message, under a title of its own. */
const detail = computed(() => props.session.title !== undefined && props.session.preview !== undefined && props.session.preview !== props.session.title ? shown.value(props.session.preview) : undefined)
/** Filed as the sidebar files it: a linked worktree under its repository, a scratch directory under no folder. */
const folder = computed(() => sessions.isScratch(props.session.cwd) ? "" : git.linkedMain(props.session.cwd) ?? props.session.cwd)
const branch = computed(() => git.linkedMain(props.session.cwd) === undefined ? undefined : git.places[props.session.cwd]?.branch)
const when = computed(() => formatTurnTime(new Date(props.session.updatedAt), locale.value, props.now))
/** A running Session is neither archived nor deleted. */
const locked = computed(() => props.session.running)
const target = computed(() => props.selecting ? "label" : props.archived ? "div" : RouterLink)
const link = computed(() => props.selecting || props.archived ? {} : { to: { name: "chat-session", params: { sessionId: props.session.sessionId } } })

function context(event: MouseEvent): void {
  if (props.selecting || props.archived || menu.value === undefined) return
  event.preventDefault()
  menu.value.open(event)
}

function onRowPointerDown(event: MouseEvent): void {
  if (!props.selecting) return
  shiftPressed.value = event.shiftKey
  if (event.shiftKey) event.preventDefault()
}

function onCheckChange(event: Event): void {
  const checked = (event.target as HTMLInputElement).checked
  const shift = shiftPressed.value
  shiftPressed.value = false
  emit("toggle", checked, shift)
}

function archive(event?: MouseEvent): void {
  event?.stopPropagation?.()
  emit("action", "archive", props.session)
}
</script>

<template>
  <li class="sessions-row" :data-selected="selected || undefined" :data-locked="(selecting && locked) || undefined" :data-archived="archived || undefined" @contextmenu="context">
    <component :is="target" class="sessions-open" v-bind="link" :title="selecting && locked ? t('sessions.locked') : ((session.title ?? session.preview) === undefined ? undefined : shown(session.title ?? session.preview!))" @mousedown="onRowPointerDown">
      <input v-if="selecting" type="checkbox" class="ui-check sessions-check" :checked="selected" :disabled="locked" :aria-label="t('sessions.pick', { name })" @change="onCheckChange">
      <span class="sessions-state" aria-hidden="true">
        <LoaderCircle v-if="state === 'running'" class="is-spinning" :size="14" />
        <TriangleAlert v-else-if="state === 'waiting'" class="sessions-warn" :size="14" />
        <span v-else-if="state === 'failed'" class="status-dot" data-state="failed" :title="t('sidebar.state.failed')" />
        <span v-else-if="state === 'unread'" class="status-dot" data-state="unread" />
      </span>
      <span class="sessions-main">
        <span class="sessions-title">
          <strong>{{ name }}</strong>
          <span v-if="session.parentSessionId && (session.title ?? session.preview) !== undefined" class="sessions-tag">{{ t("sidebar.member") }}</span>
          <span v-if="state !== 'idle'" class="sr-only">, {{ t(`sidebar.state.${state}`) }}</span>
        </span>
        <span v-if="detail" class="sessions-detail">{{ detail }}</span>
      </span>
      <span class="sessions-meta">
        <span class="sessions-folder" :title="session.cwd || undefined"><Folder aria-hidden="true" /><span>{{ workspaceName(folder) }}</span><span v-if="branch" class="sessions-branch">{{ branch }}</span></span>
        <span class="sessions-model">{{ session.model.modelId }}</span>
        <time :datetime="new Date(session.updatedAt).toISOString()">{{ when }}</time>
      </span>
    </component>
    <span v-if="!selecting" class="sessions-actions">
      <template v-if="archived">
        <button v-if="connection.supports('session.archive')" type="button" class="ui-button" data-variant="secondary" data-size="sm" :disabled="busy || connection.phase !== 'connected'" @click="emit('restore', session)"><ArchiveRestore aria-hidden="true" />{{ t("sessions.unarchive") }}</button>
        <button v-if="connection.supports('session.delete')" type="button" class="ui-icon-button" data-variant="danger-ghost" data-size="sm" :aria-label="t('sidebar.delete')" :title="locked ? t('sessions.locked') : undefined" v-tooltip="locked ? t('sessions.locked') : t('sidebar.delete')" :disabled="busy || locked || connection.phase !== 'connected'" @click="emit('remove', session)"><Trash2 aria-hidden="true" /></button>
      </template>
      <template v-else>
        <button
          v-if="connection.supports('session.archive')"
          type="button"
          class="ui-icon-button"
          data-variant="ghost"
          data-size="sm"
          :aria-label="t('sidebar.archiveSession', { name })"
          :title="locked ? t('sessions.locked') : undefined"
          v-tooltip="locked ? t('sessions.locked') : t('sidebar.archive')"
          :disabled="busy || locked || connection.phase !== 'connected'"
          @click="archive"
        ><Archive aria-hidden="true" /></button>
        <SessionRowMenu ref="menu" :session="session" :busy="busy" @action="(kind, row) => emit('action', kind, row)" @copy="(path) => emit('copy', path)" />
      </template>
    </span>
  </li>
</template>

<style scoped>
.sessions-row { display: flex; min-width: 0; align-items: center; gap: var(--space-1); border-radius: var(--control-md-radius); }
.sessions-open { display: flex; min-width: 0; flex: 1; align-items: center; gap: var(--space-3); padding: 10px var(--space-3); border-radius: var(--control-md-radius); color: inherit; text-decoration: none; cursor: pointer; }
div.sessions-open { cursor: default; }
.sessions-open:hover { background: var(--hover); }
.sessions-open:focus-visible { outline: none; box-shadow: var(--focus-ring); }
.sessions-row[data-selected] .sessions-open { background: var(--primary-soft); }
.sessions-row[data-locked] .sessions-open { cursor: not-allowed; }
.sessions-row[data-locked] :is(.sessions-main, .sessions-meta) { opacity: .55; }
.sessions-check { flex: none; }
.sessions-state { display: grid; width: 16px; height: 16px; flex: none; place-items: center; color: var(--muted-foreground); }
.sessions-warn { color: var(--warning); }
.sessions-main { display: grid; min-width: 0; flex: 1; gap: 2px; }
.sessions-title { display: flex; min-width: 0; align-items: center; gap: var(--space-2); }
.sessions-title strong { min-width: 0; overflow: hidden; font-size: var(--text-sm); font-weight: var(--weight-medium); text-overflow: ellipsis; white-space: nowrap; }
.sessions-tag { flex: none; padding: 0 6px; border: 1px solid var(--border); border-radius: var(--radius-pill); color: var(--muted-foreground); font-size: var(--text-2xs); }
.sessions-detail { overflow: hidden; color: var(--muted-foreground); font-size: var(--text-xs); text-overflow: ellipsis; white-space: nowrap; }
.sessions-meta { display: flex; min-width: 0; flex: none; align-items: center; gap: var(--space-3); color: var(--muted-foreground); font-size: var(--text-xs); white-space: nowrap; }
.sessions-folder { display: inline-flex; min-width: 0; max-width: 14rem; align-items: center; gap: 4px; }
.sessions-folder > span:first-of-type { overflow: hidden; text-overflow: ellipsis; }
.sessions-folder > svg { width: 13px; height: 13px; flex: none; }
.sessions-branch { overflow: hidden; font-family: var(--font-mono); font-size: var(--text-2xs); text-overflow: ellipsis; }
.sessions-model { max-width: 11rem; overflow: hidden; font-family: var(--font-mono); font-size: var(--text-2xs); text-overflow: ellipsis; }
.sessions-meta time { min-width: 4.5em; text-align: right; }
.sessions-actions { display: flex; flex: none; align-items: center; gap: var(--space-1); opacity: 0; transition: opacity var(--duration-hover) ease; }
.sessions-row:is(:hover, :focus-within) .sessions-actions,
.sessions-row[data-archived] .sessions-actions,
.sessions-actions:has([aria-expanded="true"]) { opacity: 1; }
.sessions-actions .ui-button { border-radius: var(--radius-pill); }
@media (hover: none) {
  .sessions-actions { opacity: 1; }
}
@media (max-width: 720px) {
  .sessions-open { flex-wrap: wrap; row-gap: 4px; }
  .sessions-meta { width: 100%; padding-left: 28px; }
  .sessions-row:has(.sessions-check) .sessions-meta { padding-left: 56px; }
  .sessions-model { display: none; }
  .sessions-meta time { min-width: 0; margin-left: auto; }
}
</style>
