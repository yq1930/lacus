<script setup lang="ts">
import { computed, nextTick, ref } from "vue"
import { RouterLink } from "vue-router"
import { useI18n } from "vue-i18n"
import { ChevronRight, Copy, GripVertical, Loader2, Plus, TriangleAlert, X } from "lucide-vue-next"
import { useSessionsStore, type Workspace } from "../../stores/sessions"
import type { SessionSummary } from "../../rpc/protocol"
import RowActionMenu from "../../components/RowActionMenu.vue"
import SidebarSessionRow from "./SidebarSessionRow.vue"
import type { SessionAction } from "./session-actions"
import { useSessionState } from "./session-state"

/** One workspace (a working directory, or none: an empty `cwd`) and its sessions, most recent first; `hasPinned` marks one whose other sessions sit pinned or grouped above. */
const props = defineProps<{ workspace: Workspace; expanded: boolean; activeSessionId?: string; busy?: boolean; hasPinned?: boolean; reorderable: boolean; dragging?: boolean; dropSide?: "before" | "after" }>()
const emit = defineEmits<{ toggle: []; navigate: []; action: [kind: SessionAction, session: SessionSummary]; copy: [path: string]; reorderStart: [event: PointerEvent]; move: [offset: -1 | 1] }>()
const { t } = useI18n()
const sessions = useSessionsStore()
const stateOf = useSessionState()

// A group shows five sessions until "show more" walks out twenty at a time.
const FIRST = 5
const STEP = 20
const limit = ref(FIRST)
const shown = computed(() => props.workspace.sessions.slice(0, limit.value))
const hasMore = computed(() => props.workspace.sessions.length > limit.value)
const running = computed(() => !props.expanded && props.workspace.sessions.some((session) => session.running))
const newLabel = computed(() => props.workspace.cwd ? t("sidebar.newInWorkspace", { name: props.workspace.name }) : t("sidebar.newSession"))
const waiting = computed(() => !props.expanded && props.workspace.sessions.some((session) => stateOf(session) === "waiting"))
const glance = computed(() => {
  if (props.expanded) return undefined
  let unread = 0
  let failed = 0
  for (const session of props.workspace.sessions) {
    const state = stateOf(session)
    if (state === "unread") unread++
    else if (state === "failed") failed++
  }
  return { total: props.workspace.sessions.length, unread, failed }
})
const glanceTooltip = computed(() => {
  const counts = glance.value
  if (counts === undefined) return ""
  return t("sidebar.workspaceGlance", { count: counts.total, unread: counts.unread, failed: counts.failed }, counts.total)
})
const grip = ref<HTMLButtonElement>()

async function move(offset: -1 | 1): Promise<void> {
  emit("move", offset)
  await nextTick()
  grip.value?.focus()
}

/** A mouse drags the workspace by its whole row, the + and ⋯ buttons aside; touch keeps to the grip so the list still scrolls. */
function pressRow(event: PointerEvent): void {
  if (!props.reorderable || event.pointerType === "touch") return
  if (event.target instanceof Element && event.target.closest(".workspace-row-actions") !== null) return
  emit("reorderStart", event)
}

function toggleReveal(): void {
  limit.value = hasMore.value ? limit.value + STEP : FIRST
}
</script>

<template>
  <section class="workspace-group" :data-workspace-cwd="workspace.cwd" :data-dragging="dragging || undefined" :data-drop-side="dropSide">
    <div class="workspace-row" @click="emit('toggle')" @pointerdown="pressRow">
      <button
        class="workspace-toggle"
        type="button"
        :aria-expanded="expanded"
        :aria-label="t(expanded ? 'sidebar.collapseWorkspace' : 'sidebar.expandWorkspace', { name: workspace.name })"
        @click.stop="emit('toggle')"
      >
        <strong :title="workspace.cwd || undefined">{{ workspace.name }}</strong>
        <span v-if="glance" class="workspace-glance" :title="glanceTooltip" :aria-label="glanceTooltip">
          <span class="workspace-glance-total">{{ glance.total }}</span>
          <span v-if="glance.unread > 0" class="workspace-glance-unread">{{ glance.unread }}</span>
          <span v-if="glance.failed > 0" class="workspace-glance-failed">{{ glance.failed }}</span>
        </span>
        <ChevronRight class="workspace-chevron" :data-open="expanded ? 'true' : undefined" aria-hidden="true" />
      </button>
      <!-- A collapsed group with a run in flight shows a spinner where the actions fade in. -->
      <span v-if="waiting" class="workspace-running" data-state="waiting" aria-hidden="true"><TriangleAlert :size="13" /></span>
      <span v-else-if="running" class="workspace-running" aria-hidden="true"><Loader2 :size="14" class="is-spinning" /></span>
      <div class="workspace-row-actions" @click.stop>
        <button
          v-if="reorderable" ref="grip" type="button" class="ui-icon-button workspace-grip"
          data-variant="ghost" data-size="sm"
          :aria-label="t('workspace.reorder', { name: workspace.name })" aria-keyshortcuts="ArrowUp ArrowDown"
          v-tooltip="t('workspace.reorderHint')"
          @pointerdown="emit('reorderStart', $event)"
          @keydown.up.prevent.stop="move(-1)" @keydown.down.prevent.stop="move(1)"
        ><GripVertical aria-hidden="true" /></button>
        <RouterLink
          class="ui-icon-button workspace-add" data-variant="ghost" data-size="sm"
          :to="{ name: 'chat-new', query: { cwd: workspace.cwd } }"
          :aria-label="newLabel"
          v-tooltip="newLabel"
          @click="emit('navigate')"
        ><Plus aria-hidden="true" /></RouterLink>
        <RowActionMenu v-if="workspace.cwd || !workspace.sessions.length" :label="t('workspace.actions', { name: workspace.name })">
          <button v-if="workspace.cwd" type="button" class="ui-menu-item" @click="emit('copy', workspace.cwd)"><Copy aria-hidden="true" />{{ t("workspace.copyPath") }}</button>
          <button v-if="!workspace.sessions.length" type="button" class="ui-menu-item" @click="sessions.forgetWorkspace(workspace.cwd)"><X aria-hidden="true" />{{ t("workspace.removeRecent") }}</button>
        </RowActionMenu>
      </div>
    </div>
    <ul v-if="expanded" class="session-list">
      <SidebarSessionRow
        v-for="session in shown"
        :key="session.sessionId"
        :session="session"
        :active-session-id="activeSessionId"
        :busy="busy"
        @navigate="emit('navigate')"
        @action="(kind, target) => emit('action', kind, target)"
        @copy="emit('copy', $event)"
      />
      <li v-if="workspace.sessions.length > FIRST">
        <button class="ui-button reveal-more" data-variant="ghost" data-size="sm" type="button" @click="toggleReveal">
          <ChevronRight :data-open="hasMore ? undefined : 'true'" aria-hidden="true" />
          {{ t(hasMore ? "sidebar.showMore" : "sidebar.showLess") }}
        </button>
      </li>
    </ul>
    <p v-if="expanded && !workspace.sessions.length && !hasPinned" class="sidebar-empty">{{ t("workspace.empty") }}</p>
  </section>
</template>

<style scoped>
.workspace-group { position: relative; }
.workspace-group[data-dragging] { opacity: 0.55; }
.workspace-group[data-drop-side]::after { position: absolute; z-index: 1; inset-inline: 0; height: 2px; border-radius: var(--radius-pill); background: var(--primary); pointer-events: none; content: ""; }
.workspace-group[data-drop-side="before"]::after { top: -2px; }
.workspace-group[data-drop-side="after"]::after { bottom: -2px; }
.workspace-grip { cursor: grab; touch-action: none; }
.workspace-row { position: relative; cursor: pointer; user-select: none; }
.workspace-chevron { width: 14px; height: 14px; flex: none; color: var(--muted-foreground); transition: transform var(--duration-press) var(--ease-out); }
.workspace-chevron[data-open="true"] { transform: rotate(90deg); }
.workspace-row:is(:hover, :focus-within) .workspace-toggle { background: var(--hover); }
.workspace-toggle > strong { flex: 1 1 auto; }
.workspace-glance { display: inline-flex; flex: none; align-items: center; gap: 5px; margin-left: auto; font-family: var(--font-mono); font-size: var(--text-2xs); font-variant-numeric: tabular-nums; line-height: 1; }
.workspace-glance-total { color: var(--muted-foreground); }
.workspace-glance-unread { color: var(--primary-ink); }
.workspace-glance-unread::before, .workspace-glance-failed::before { display: inline-block; width: 4px; height: 4px; margin-right: 2px; border-radius: 50%; background: currentcolor; content: ""; vertical-align: middle; }
.workspace-glance-failed { color: var(--danger); }
.workspace-row:is(:hover, :focus-within) .workspace-glance { opacity: 0; }
.workspace-row-actions { position: absolute; top: 0; right: var(--space-1); bottom: 0; z-index: 1; display: flex; align-items: center; gap: 1px; padding-left: var(--space-4); border-radius: 0 var(--control-sm-radius) var(--control-sm-radius) 0; background: linear-gradient(to right, transparent, color-mix(in oklab, var(--sidebar-foreground) 5%, var(--sidebar)) 16px, color-mix(in oklab, var(--sidebar-foreground) 5%, var(--sidebar))); opacity: 0; pointer-events: none; transition: opacity var(--duration-hover) ease; }
.workspace-row:is(:hover, :focus-within) .workspace-row-actions, .workspace-row-actions:has([aria-expanded="true"]) { opacity: 1; pointer-events: auto; }
.workspace-running { position: absolute; top: 0; right: 0; bottom: 0; display: grid; width: var(--control-sm); place-items: center; color: var(--muted-foreground); pointer-events: none; }
.workspace-running[data-state="waiting"] { color: var(--warning); }
.workspace-row:is(:hover, :focus-within) .workspace-running { opacity: 0; }
@media (hover: none) {
  .workspace-row-actions { position: static; padding-left: 0; border-radius: 0; background: none; opacity: 1; pointer-events: auto; }
  .workspace-running { display: none; }
}
</style>
