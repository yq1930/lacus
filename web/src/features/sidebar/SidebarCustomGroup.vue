<script setup lang="ts">
import { computed, ref, watch } from "vue"
import { useI18n } from "vue-i18n"
import { ChevronRight, CircleDot, Loader2, Pencil, Trash2, TriangleAlert } from "lucide-vue-next"
import type { SessionSummary } from "../../rpc/protocol"
import { workspaceName } from "../../stores/sessions"
import SidebarSessionRow from "./SidebarSessionRow.vue"
import { useSessionState } from "./session-state"
import type { SessionAction } from "./session-actions"

/** A group the operator made, headed like a workspace; its rows name their workspace, since a group mixes them. */
const props = defineProps<{ name: string; sessions: SessionSummary[]; expanded: boolean; activeSessionId?: string; busy?: boolean; query?: string; locatedSessionId?: string }>()
const emit = defineEmits<{ toggle: []; rename: []; remove: []; navigate: []; action: [kind: SessionAction, session: SessionSummary]; copy: [path: string] }>()
const { t } = useI18n()
const stateOf = useSessionState()

// A group shows ten Sessions until "show more" walks out thirty at a time.
const FIRST = 10
const STEP = 30
const limit = ref(FIRST)
watch([() => props.locatedSessionId, () => props.sessions], ([sessionId, list]) => {
  if (sessionId === undefined) return
  const index = list.findIndex((session) => session.sessionId === sessionId)
  if (index >= limit.value) limit.value = index + 1
}, { immediate: true })
const shown = computed(() => props.sessions.slice(0, limit.value))
const hasMore = computed(() => props.sessions.length > limit.value)
const rollup = computed(() => {
  if (props.expanded) return undefined
  let waiting = 0
  let running = 0
  let unread = 0
  for (const session of props.sessions) {
    const state = stateOf(session)
    if (state === "waiting") waiting++
    else if (state === "running") running++
    else if (state === "unread") unread++
  }
  return waiting + running + unread === 0 ? undefined : { waiting, running, unread }
})
</script>

<template>
  <section class="custom-group">
    <div class="workspace-row" @click="emit('toggle')">
      <button
        class="workspace-toggle"
        type="button"
        :aria-expanded="expanded"
        :aria-label="t(expanded ? 'sidebar.collapseWorkspace' : 'sidebar.expandWorkspace', { name })"
        @click.stop="emit('toggle')"
      >
        <strong>{{ name }}</strong>
        <span v-if="rollup" class="group-rollup">
          <span v-if="rollup.waiting > 0" class="ui-badge group-rollup-badge" data-size="sm" data-tone="warning" :title="t('sidebar.rollupWaiting', { count: rollup.waiting }, rollup.waiting)" :aria-label="t('sidebar.rollupWaiting', { count: rollup.waiting }, rollup.waiting)"><TriangleAlert aria-hidden="true" />{{ rollup.waiting }}</span>
          <span v-if="rollup.running > 0" class="ui-badge group-rollup-badge" data-size="sm" data-tone="primary" :title="t('sidebar.rollupRunning', { count: rollup.running }, rollup.running)" :aria-label="t('sidebar.rollupRunning', { count: rollup.running }, rollup.running)"><Loader2 class="is-spinning" aria-hidden="true" />{{ rollup.running }}</span>
          <span v-if="rollup.unread > 0" class="ui-badge group-rollup-badge" data-size="sm" data-tone="info" :title="t('sidebar.rollupUnread', { count: rollup.unread }, rollup.unread)" :aria-label="t('sidebar.rollupUnread', { count: rollup.unread }, rollup.unread)"><CircleDot aria-hidden="true" />{{ rollup.unread }}</span>
        </span>
        <ChevronRight class="group-chevron" :data-open="expanded ? 'true' : undefined" aria-hidden="true" />
      </button>
      <div class="group-row-actions" @click.stop>
        <button type="button" class="ui-icon-button" data-variant="ghost" data-size="sm" :aria-label="t('group.rename')" v-tooltip="t('group.rename')" @click="emit('rename')"><Pencil aria-hidden="true" /></button>
        <button type="button" class="ui-icon-button" data-variant="danger-ghost" data-size="sm" :aria-label="t('group.delete')" v-tooltip="t('group.delete')" @click="emit('remove')"><Trash2 aria-hidden="true" /></button>
      </div>
    </div>
    <ul v-if="expanded" class="session-list">
      <SidebarSessionRow
        v-for="session in shown"
        :key="session.sessionId"
        :session="session"
        :workspace="workspaceName(session.cwd)"
        :active-session-id="activeSessionId"
        :busy="busy"
        :query="query"
        :located="session.sessionId === locatedSessionId"
        @navigate="emit('navigate')"
        @action="(kind, target) => emit('action', kind, target)"
        @copy="emit('copy', $event)"
      />
      <li v-if="sessions.length > FIRST">
        <button class="ui-button reveal-more" data-variant="ghost" data-size="sm" type="button" @click="limit = hasMore ? limit + STEP : FIRST">
          <ChevronRight :data-open="hasMore ? undefined : 'true'" aria-hidden="true" />
          {{ t(hasMore ? "sidebar.showMore" : "sidebar.showLess") }}
        </button>
      </li>
    </ul>
    <p v-if="expanded && !sessions.length" class="sidebar-empty">{{ t("workspace.empty") }}</p>
  </section>
</template>

<style scoped>
.custom-group { position: relative; }
.workspace-row { position: relative; cursor: pointer; user-select: none; }
.workspace-toggle > strong { flex: 1 1 auto; }
.group-chevron { width: 14px; height: 14px; flex: none; color: var(--muted-foreground); transition: transform var(--duration-press) var(--ease-out), opacity var(--duration-hover) ease; }
.group-chevron[data-open="true"] { transform: rotate(90deg); }
.group-rollup { display: inline-flex; flex: none; align-items: center; gap: 3px; margin-left: auto; transition: opacity var(--duration-hover) ease; }
.group-rollup-badge { gap: 3px; height: 18px; padding: 0 4px; font-family: var(--font-mono); font-size: var(--text-2xs); font-variant-numeric: tabular-nums; }
.group-rollup-badge > svg { width: 9px; height: 9px; }
.workspace-row:is(:hover, :focus-within) :is(.group-rollup, .group-chevron) { opacity: 0; }
.workspace-row:is(:hover, :focus-within) .workspace-toggle { background: var(--hover); }
.group-row-actions { position: absolute; top: 0; right: var(--space-1); bottom: 0; z-index: 1; display: flex; align-items: center; gap: 1px; padding-left: var(--space-4); border-radius: 0 var(--control-sm-radius) var(--control-sm-radius) 0; background: linear-gradient(to right, transparent, color-mix(in oklab, var(--sidebar-foreground) 5%, var(--sidebar)) 16px, color-mix(in oklab, var(--sidebar-foreground) 5%, var(--sidebar))); opacity: 0; pointer-events: none; transition: opacity var(--duration-hover) ease; }
.workspace-row:is(:hover, :focus-within) .group-row-actions { opacity: 1; pointer-events: auto; }
@media (hover: none) {
  .group-row-actions { position: static; padding-left: 0; border-radius: 0; background: none; opacity: 1; pointer-events: auto; }
  .workspace-row:is(:hover, :focus-within) :is(.group-rollup, .group-chevron) { opacity: 1; }
}
@media (prefers-reduced-motion: reduce) {
  .group-chevron, .group-rollup, .group-row-actions { transition: none; }
}
</style>
