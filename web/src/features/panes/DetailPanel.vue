<script setup lang="ts">
import { computed, defineAsyncComponent, nextTick, onBeforeUnmount, onMounted, provide, ref, useId, type Component } from "vue"
import { useI18n } from "vue-i18n"
import { Activity, AppWindow, Ellipsis, FileDiff, Files, GitBranch, GitPullRequest, List, ListChecks, Maximize2, Minimize2, SquareTerminal, Users, X } from "lucide-vue-next"
import RowActionMenu from "../../components/RowActionMenu.vue"
import { changedFileCount } from "./changes/session-changes"
import { LINK_CONTEXT } from "../../components/link-context"
import { MAIN_BRANCH } from "../../rpc/protocol"
import { useChatStore } from "../../stores/chat"
import { useConnectionStore } from "../../stores/connection"
import { useFilesStore } from "../../stores/files"
import { useGitStore } from "../../stores/git"
import { useSessionsStore } from "../../stores/sessions"
import { useTerminalsStore } from "../../stores/terminals"
import { usePanesStore, type DetailView } from "../../stores/panes"
import { shortcutText, withKeys, type ShortcutCommand } from "../../app/shortcuts"

/**
 * Each view loads when it is first shown, so the app starts without them: xterm.js with the
 * terminal, the file view's highlighter with a file, and the rest with their own tabs.
 */
const TerminalPanel = defineAsyncComponent(() => import("./terminal/TerminalPanel.vue"))
const FilesPanel = defineAsyncComponent(() => import("./files/FilesPanel.vue"))
const PreviewPanel = defineAsyncComponent(() => import("./preview/PreviewPanel.vue"))
const SessionDetailsPanel = defineAsyncComponent(() => import("./details/SessionDetailsPanel.vue"))
const SessionChangesPanel = defineAsyncComponent(() => import("./changes/SessionChangesPanel.vue"))
const GitPanel = defineAsyncComponent(() => import("./git/GitPanel.vue"))
const TasksPanel = defineAsyncComponent(() => import("./tasks/TasksPanel.vue"))
const LinesPanel = defineAsyncComponent(() => import("./lines/LinesPanel.vue"))
const MembersPanel = defineAsyncComponent(() => import("./members/MembersPanel.vue"))
const PlanPanel = defineAsyncComponent(() => import("./plan/PlanPanel.vue"))

type Tab = { view: DetailView; icon: Component; label: string; badge?: string | number; tone?: "primary" | "warning"; command?: ShortcutCommand }

/** Tab priority: the active view, active/non-zero badges, primary engineering views, then the rest. */
const BADGE_PRIORITY: readonly DetailView[] = ["lines", "tasks", "members", "plan", "changes"]
const PRIMARY_PRIORITY: readonly DetailView[] = ["changes", "files", "terminal", "git", "preview"]

/**
 * The right panel of the Session on screen, as a Claude Code pane: an adaptive tab strip for the
 * views, overflow in a compact menu, and the session header's buttons and shortcuts switch views too.
 */
const props = defineProps<{ sessionId: string }>()
const { t } = useI18n()
const chat = useChatStore()
const connection = useConnectionStore()
const files = useFilesStore()
const sessions = useSessionsStore()
const terminals = useTerminalsStore()
const git = useGitStore()
const panes = usePanesStore()
const id = useId()
provide(LINK_CONTEXT, computed(() => {
  const cwd = sessions.byId.get(props.sessionId)?.cwd
  return cwd === undefined ? undefined : { sessionId: props.sessionId, base: cwd, filePane: true }
}))

const tabs = computed<Tab[]>(() => {
  const view = chat.views[props.sessionId]
  const cwd = sessions.byId.get(props.sessionId)?.cwd
  const changed = changedFileCount(view?.structuralRows ?? view?.rows ?? [], cwd)
  const todos = view?.todos ?? []
  const running = view?.backgroundTasks.filter((task) => !task.finish).length ?? 0
  const members = view?.members ?? []
  const working = members.filter((member) => !member.finish).length
  const lines = view?.lines.filter((line) => line.id !== MAIN_BRANCH) ?? []
  const linesBusy = lines.some((line) => line.state.kind === "working" || view?.approvals.some((request) => request.branchId === line.id))
  const dirtyCount = (files.bySession[props.sessionId] ?? []).filter((file) => file.draft !== undefined).length
  const gitCount = cwd !== undefined ? Object.keys(git.changesFor(cwd) ?? {}).length : 0
  return [
    { view: "details", icon: List, label: t("details.title") },
    { view: "changes", icon: FileDiff, label: t("sessionChanges.title"), command: "toggleDiff", ...(changed > 0 ? { badge: changed } : {}) },
    ...(files.readable(props.sessionId) ? [{ view: "files" as const, icon: Files, label: t("files.title"), command: "toggleFiles" as const, ...(dirtyCount > 0 ? { badge: dirtyCount, tone: "warning" as const } : {}) }] : []),
    { view: "preview", icon: AppWindow, label: t("preview.title"), command: "togglePreview" },
    { view: "plan", icon: ListChecks, label: t("plan.panel"), command: "togglePlan", ...(todos.length > 0 ? { badge: `${todos.filter((todo) => todo.status === "completed").length}/${todos.length}` } : {}) },
    { view: "tasks", icon: Activity, label: t("tasks.title"), ...(running > 0 ? { badge: running, tone: "primary" as const } : {}) },
    ...(members.length > 0 ? [{ view: "members" as const, icon: Users, label: t("members.title"), ...(working > 0 ? { badge: working, tone: "primary" as const } : {}) }] : []),
    ...(terminals.available ? [{ view: "terminal" as const, icon: SquareTerminal, label: t("terminal.title"), command: "toggleTerminal" as const }] : []),
    ...(git.available && cwd !== undefined && git.places[cwd]?.root !== undefined ? [{ view: "git" as const, icon: GitPullRequest, label: t("git.tab"), command: "toggleGit" as const, ...(gitCount > 0 ? { badge: gitCount } : {}) }] : []),
    ...(connection.supports("session.branch_end") ? [{ view: "lines" as const, icon: GitBranch, label: t("lines.title"), ...(lines.length > 0 ? { badge: lines.length, ...(linesBusy ? { tone: "warning" as const } : {}) } : {}) }] : []),
  ]
})
const layout = computed(() => panes.of(props.sessionId))
const current = computed<DetailView>(() => tabs.value.some((tab) => tab.view === layout.value.view) ? layout.value.view : "changes")
const shown = computed(() => tabs.value.find((tab) => tab.view === current.value) ?? tabs.value[0]!)
const panels: Record<DetailView, Component> = {
  details: SessionDetailsPanel,
  changes: SessionChangesPanel,
  files: FilesPanel,
  preview: PreviewPanel,
  plan: PlanPanel,
  tasks: TasksPanel,
  members: MembersPanel,
  terminal: TerminalPanel,
  git: GitPanel,
  lines: LinesPanel,
}
const panel = computed(() => panels[current.value])

function priorityOf(tab: Tab): number {
  if (tab.view === current.value) return -1
  if (tab.badge !== undefined) {
    const index = BADGE_PRIORITY.indexOf(tab.view)
    return index === -1 ? 1 : index
  }
  const primary = PRIMARY_PRIORITY.indexOf(tab.view)
  return primary === -1 ? 100 : 10 + primary
}
const orderedTabs = computed<Tab[]>(() => tabs.value
  .map((tab, index) => ({ tab, index }))
  .sort((left, right) => priorityOf(left.tab) - priorityOf(right.tab) || left.index - right.index)
  .map((entry) => entry.tab))

const strip = ref<HTMLElement>()
const stripWidth = ref(600)
let observer: ResizeObserver | undefined
onMounted(() => {
  const element = strip.value
  if (element === undefined) return
  if (element.clientWidth > 0) stripWidth.value = element.clientWidth
  if (typeof ResizeObserver === "undefined") return
  observer = new ResizeObserver(([entry]) => {
    if (entry !== undefined) stripWidth.value = entry.contentRect.width
  })
  observer.observe(element)
})
onBeforeUnmount(() => observer?.disconnect())
/** Compact strips show labels only on the active tab; non-active tabs keep their icon and badge. */
const compact = computed(() => stripWidth.value < 420)
/** The tabs that fit in the strip, reserving room for the overflow button only when needed. */
const maxVisible = computed(() => {
  const width = stripWidth.value
  if (width <= 0) return 3
  if (compact.value) {
    const capWithoutOverflow = Math.max(3, 1 + Math.floor(Math.max(0, width - 118) / 40))
    if (tabs.value.length <= capWithoutOverflow) return tabs.value.length
    return Math.min(tabs.value.length, Math.max(3, 1 + Math.floor(Math.max(0, width - 32 - 118) / 40)))
  }
  const capWithoutOverflow = Math.max(3, Math.floor(width / 104))
  if (tabs.value.length <= capWithoutOverflow) return tabs.value.length
  return Math.min(tabs.value.length, Math.max(3, Math.floor(Math.max(0, width - 32) / 104)))
})
const visibleSet = computed(() => new Set(orderedTabs.value.slice(0, maxVisible.value).map((tab) => tab.view)))
/** Visible tabs stay in their declared order so clicking one never moves it under the pointer. */
const visibleTabs = computed(() => tabs.value.filter((tab) => visibleSet.value.has(tab.view)))
const overflowTabs = computed(() => tabs.value.filter((tab) => !visibleSet.value.has(tab.view)))
const overflowAlerts = computed(() => overflowTabs.value.filter((tab) => tab.badge !== undefined && (tab.tone === "warning" || tab.tone === "primary")))
const overflowTooltip = computed(() => overflowAlerts.value.length === 0
  ? t("detail.moreViews")
  : t("detail.moreViewsActive", { names: overflowAlerts.value.map((tab) => tab.label).join(", ") }))
const overflowDotTone = computed(() => overflowAlerts.value.some((tab) => tab.tone === "warning") ? "warning" : "primary")

function tabTooltip(tab: Tab): string | { text: string; keys?: string } {
  return tab.command === undefined ? tab.label : withKeys(tab.label, tab.command)
}

function onTabKey(event: KeyboardEvent): void {
  if (event.isComposing || event.keyCode === 229 || event.defaultPrevented || event.metaKey || event.ctrlKey || event.altKey) return
  const list = visibleTabs.value
  if (list.length === 0) return
  const focused = typeof Element !== "undefined" && event.target instanceof Element ? event.target.closest<HTMLElement>('[role="tab"]') : null
  const activeView = focused?.dataset.view as DetailView | undefined ?? current.value
  const index = list.findIndex((tab) => tab.view === activeView)
  if (index < 0) return
  let nextIndex = index
  if (event.key === "ArrowRight") nextIndex = (index + 1) % list.length
  else if (event.key === "ArrowLeft") nextIndex = (index - 1 + list.length) % list.length
  else if (event.key === "Home") nextIndex = 0
  else if (event.key === "End") nextIndex = list.length - 1
  else return
  event.preventDefault?.()
  const next = list[nextIndex]!
  panes.show(props.sessionId, next.view)
  void nextTick(() => {
    const element = strip.value
    if (element === undefined || typeof element.querySelector !== "function") return
    element.querySelector<HTMLElement>(`[data-view="${next.view}"]`)?.focus?.()
  })
}
</script>

<template>
  <div class="detail-panel">
    <header class="panel-tabs" data-tauri-drag-region="deep">
      <div ref="strip" class="panel-tab-strip" role="tablist" :aria-label="t('detail.views')" @keydown="onTabKey">
        <button
          v-for="tab in visibleTabs"
          :key="tab.view"
          type="button"
          role="tab"
          class="detail-tab"
          :data-view="tab.view"
          :tabindex="tab.view === current ? 0 : -1"
          :aria-selected="tab.view === current"
          :data-active="tab.view === current ? '' : undefined"
          :aria-label="tab.view === current || !compact ? undefined : tab.label"
          v-tooltip="tabTooltip(tab)"
          @click="panes.show(sessionId, tab.view)"
        >
          <component :is="tab.icon" :size="14" aria-hidden="true" />
          <span v-if="tab.view === current || !compact" class="detail-tab-label">{{ tab.label }}</span>
          <span v-if="tab.badge !== undefined" class="ui-badge" data-size="sm" :data-tone="tab.tone">{{ tab.badge }}</span>
        </button>
        <RowActionMenu v-if="overflowTabs.length > 0" :label="t('detail.moreViews')">
          <template #trigger="{ open, expanded }">
            <button type="button" class="ui-icon-button detail-overflow" data-variant="ghost" data-size="sm" aria-haspopup="dialog" :aria-expanded="expanded" :aria-label="t('detail.moreViews')" v-tooltip="overflowTooltip" @click.stop="open($event.currentTarget as HTMLElement)">
              <Ellipsis aria-hidden="true" />
              <span v-if="overflowAlerts.length > 0" class="detail-overflow-badge" :data-tone="overflowDotTone" aria-hidden="true">{{ overflowAlerts.length }}</span>
            </button>
          </template>
          <button v-for="tab in overflowTabs" :key="tab.view" type="button" role="menuitemradio" class="ui-menu-item" :aria-checked="tab.view === current" @click="panes.show(sessionId, tab.view)">
            <component :is="tab.icon" aria-hidden="true" />
            <span>{{ tab.label }}</span>
            <span v-if="tab.badge !== undefined" class="ui-badge" data-size="sm" :data-tone="tab.tone">{{ tab.badge }}</span>
            <kbd v-if="tab.command && shortcutText(tab.command)" class="ui-menu-meta">{{ shortcutText(tab.command) }}</kbd>
          </button>
        </RowActionMenu>
      </div>
      <span :id="`${id}-title`" class="sr-only">{{ shown.label }}</span>
      <div class="panel-tab-actions">
        <button type="button" class="ui-icon-button" data-variant="ghost" data-size="sm" :aria-label="layout.expanded ? t('lines.collapse') : t('lines.expand')" v-tooltip="withKeys(layout.expanded ? t('lines.collapse') : t('lines.expand'), 'toggleExpandPane')" @click="panes.toggleExpanded(sessionId)">
          <Minimize2 v-if="layout.expanded" aria-hidden="true" />
          <Maximize2 v-else aria-hidden="true" />
        </button>
        <button type="button" class="ui-icon-button" data-variant="ghost" data-size="sm" :aria-label="t('detail.close')" v-tooltip="withKeys(t('detail.close'), 'closePane')" @click="panes.close(sessionId)">
          <X aria-hidden="true" />
        </button>
      </div>
    </header>
    <div class="detail-panel-body" role="region" :aria-labelledby="`${id}-title`">
      <KeepAlive :max="6">
        <component :is="panel" :key="`${sessionId}:${current}`" :session-id="sessionId" />
      </KeepAlive>
    </div>
  </div>
</template>

<style scoped>
.detail-overflow { position: relative; }
.detail-overflow-badge { position: absolute; top: 1px; right: 1px; display: inline-flex; min-width: 14px; height: 14px; align-items: center; justify-content: center; padding: 0 3px; border-radius: var(--radius-pill); background: var(--primary); color: var(--primary-foreground, var(--background)); font-family: var(--font-mono); font-size: 9px; font-weight: var(--weight-semibold); font-variant-numeric: tabular-nums; line-height: 1; box-shadow: 0 0 0 2px var(--card); pointer-events: none; }
.detail-overflow-badge[data-tone="warning"] { background: var(--warning); color: var(--background); }
.detail-overflow-dot[data-tone="warning"] { background: color-mix(in oklab, var(--warning) 72%, var(--foreground)); }
</style>
