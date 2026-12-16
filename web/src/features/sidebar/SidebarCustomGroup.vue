<script setup lang="ts">
import { computed, ref } from "vue"
import { useI18n } from "vue-i18n"
import { ChevronRight, Loader2, Pencil, Trash2, TriangleAlert } from "lucide-vue-next"
import type { SessionSummary } from "../../rpc/protocol"
import { workspaceName } from "../../stores/sessions"
import RowActionMenu from "../../components/RowActionMenu.vue"
import SidebarSessionRow from "./SidebarSessionRow.vue"
import { useSessionState } from "./session-state"
import type { SessionAction } from "./session-actions"

/** A group the operator made, headed like a workspace; its rows name their workspace, since a group mixes them. */
const props = defineProps<{ name: string; sessions: SessionSummary[]; expanded: boolean; activeSessionId?: string; busy?: boolean }>()
const emit = defineEmits<{ toggle: []; rename: []; remove: []; navigate: []; action: [kind: SessionAction, session: SessionSummary]; copy: [path: string] }>()
const { t } = useI18n()
const stateOf = useSessionState()

// A group shows ten Sessions until "show more" walks out thirty at a time.
const FIRST = 10
const STEP = 30
const limit = ref(FIRST)
const shown = computed(() => props.sessions.slice(0, limit.value))
const hasMore = computed(() => props.sessions.length > limit.value)
const running = computed(() => !props.expanded && props.sessions.some((session) => session.running))
const waiting = computed(() => !props.expanded && props.sessions.some((session) => stateOf(session) === "waiting"))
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
        <ChevronRight class="group-chevron" :data-open="expanded ? 'true' : undefined" aria-hidden="true" />
      </button>
      <span v-if="waiting" class="group-running" data-state="waiting" aria-hidden="true"><TriangleAlert :size="13" /></span>
      <span v-else-if="running" class="group-running" aria-hidden="true"><Loader2 :size="14" class="is-spinning" /></span>
      <div class="group-row-actions" @click.stop>
        <RowActionMenu :label="t('group.actions', { name })">
          <button type="button" class="ui-menu-item" @click="emit('rename')"><Pencil aria-hidden="true" />{{ t("group.rename") }}</button>
          <button type="button" class="ui-menu-item" data-tone="danger" @click="emit('remove')"><Trash2 aria-hidden="true" />{{ t("group.delete") }}</button>
        </RowActionMenu>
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
.group-chevron { width: 14px; height: 14px; flex: none; color: var(--muted-foreground); transition: transform var(--duration-press) var(--ease-out); }
.group-chevron[data-open="true"] { transform: rotate(90deg); }
.workspace-row:is(:hover, :focus-within) .workspace-toggle { background: var(--hover); }
.group-row-actions { position: absolute; top: 0; right: var(--space-1); bottom: 0; z-index: 1; display: flex; align-items: center; gap: 1px; padding-left: var(--space-4); border-radius: 0 var(--control-sm-radius) var(--control-sm-radius) 0; background: linear-gradient(to right, transparent, color-mix(in oklab, var(--sidebar-foreground) 5%, var(--sidebar)) 16px, color-mix(in oklab, var(--sidebar-foreground) 5%, var(--sidebar))); opacity: 0; pointer-events: none; transition: opacity var(--duration-hover) ease; }
.workspace-row:is(:hover, :focus-within) .group-row-actions, .group-row-actions:has([aria-expanded="true"]) { opacity: 1; pointer-events: auto; }
.group-running { position: absolute; top: 0; right: 0; bottom: 0; display: grid; width: var(--control-sm); place-items: center; color: var(--muted-foreground); pointer-events: none; }
.group-running[data-state="waiting"] { color: var(--warning); }
.workspace-row:is(:hover, :focus-within) .group-running { opacity: 0; }
@media (hover: none) {
  .group-row-actions { position: static; padding-left: 0; border-radius: 0; background: none; opacity: 1; pointer-events: auto; }
  .group-running { display: none; }
}
@media (prefers-reduced-motion: reduce) {
  .group-chevron { transition: none; }
}
</style>
