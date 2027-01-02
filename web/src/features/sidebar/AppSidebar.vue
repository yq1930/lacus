<script setup lang="ts">
import { computed, nextTick, onBeforeUnmount, ref, watch } from "vue"
import { RouterLink, useRoute, useRouter, type RouteLocationRaw } from "vue-router"
import { useI18n } from "vue-i18n"
import { ArrowRight, BellRing, CalendarClock, CheckCheck, ChevronsDownUp, ChevronsUpDown, Ellipsis, LocateFixed, PanelLeftClose, Plus, Puzzle, Search, SlidersHorizontal, X } from "lucide-vue-next"
import { useConnectionStore } from "../../stores/connection"
import { useChatStore } from "../../stores/chat"
import RowActionMenu from "../../components/RowActionMenu.vue"
import { recentlyComposing } from "../../components/dialog-ime"
import { shortcutText, withKeys } from "../../app/shortcuts"
import AccountChip from "./AccountChip.vue"
import UsageMenu from "./UsageMenu.vue"
import OpenInMenu from "../session/header/OpenInMenu.vue"
import SidebarWorkspaceGroup from "./SidebarWorkspaceGroup.vue"
import SidebarSessionRow from "./SidebarSessionRow.vue"
import { sessionName, useSessionsStore } from "../../stores/sessions"
import { groupKey, useUiStore, type SessionGroupEntry, type SidebarItem } from "../../stores/ui"
import type { SessionSummary } from "../../rpc/protocol"
import WorkspaceOpenDialog from "./WorkspaceOpenDialog.vue"
import SessionRenameDialog from "./SessionRenameDialog.vue"
import ConfirmDialog from "../../components/ConfirmDialog.vue"
import SidebarSessionGroup from "./SidebarSessionGroup.vue"
import SidebarViewMenu from "./SidebarViewMenu.vue"
import SidebarCustomGroup from "./SidebarCustomGroup.vue"
import SessionGroupDialog from "./SessionGroupDialog.vue"
import SidebarEditDialog from "./SidebarEditDialog.vue"
import { offeredSidebarItems, SIDEBAR_ITEM_META } from "./sidebar-items"
import { useSessionActions, type SessionAction } from "./session-actions"
import { useSessionState } from "./session-state"
import { groupByDate, groupByState, sessionMatchesQuery, sortSessions } from "./sidebar-list"
import { useMinuteClock } from "../session/transcript/minute-clock"
import { sessionContextPressure } from "./session-metrics"
import { useAttentionItems } from "../attention/attention-items"
import { fuzzyMatch } from "../../fuzzy-match"

const emit = defineEmits<{ navigate: [] }>()
const { t } = useI18n()
const route = useRoute()
const router = useRouter()
const sessions = useSessionsStore()
const connection = useConnectionStore()
const chat = useChatStore()
const ui = useUiStore()
const search = ref("")
const filterOpen = ref(false)
const filterInput = ref<HTMLInputElement>()
const locatedSessionId = ref<string>()
let locateTimer: ReturnType<typeof setTimeout> | undefined
let unmounted = false

function toggleSidebarFilter(): void {
  filterOpen.value = !filterOpen.value
  if (filterOpen.value) void nextTick(() => filterInput.value?.focus())
  else search.value = ""
}

function clearFilterSearch(): void {
  search.value = ""
  filterInput.value?.focus()
}

function escapeFilter(): void {
  if (search.value !== "") {
    search.value = ""
    return
  }
  filterOpen.value = false
}

function visibleSessionLinks(): HTMLAnchorElement[] {
  const container = workspaceScroll.value
  if (container === undefined) return []
  return [...container.querySelectorAll<HTMLAnchorElement>("a.session-open")].filter((el) => el.offsetParent !== null)
}

function onSidebarKeydown(event: KeyboardEvent): void {
  if (event.defaultPrevented || event.isComposing || event.keyCode === 229 || recentlyComposing()) return
  if (event.key !== "/" || event.metaKey || event.ctrlKey || event.altKey || event.shiftKey) return
  if (typeof document !== "undefined" && document.querySelector("dialog[open]") !== null) return
  const target = event.target
  if (typeof Element !== "undefined" && target instanceof Element && target.closest("input, textarea, select, [contenteditable]") !== null) return
  event.preventDefault()
  if (!filterOpen.value) filterOpen.value = true
  void nextTick(() => {
    filterInput.value?.focus()
    filterInput.value?.select?.()
  })
}

function onFilterKeydown(event: KeyboardEvent): void {
  if (event.isComposing || event.keyCode === 229 || recentlyComposing()) return
  if (event.key === "Escape") {
    event.preventDefault()
    event.stopPropagation()
    escapeFilter()
    return
  }
  if (event.metaKey || event.ctrlKey || event.altKey || event.shiftKey) return
  if (event.key === "ArrowDown") {
    const first = visibleSessionLinks()[0]
    if (first === undefined) return
    event.preventDefault()
    first.focus()
    return
  }
  if (event.key === "Enter") {
    const first = visibleSessionLinks()[0]
    if (first === undefined) return
    event.preventDefault()
    first.click()
  }
}

function onListKeydown(event: KeyboardEvent): void {
  if (event.defaultPrevented || event.isComposing || event.keyCode === 229 || recentlyComposing()) return
  if (event.metaKey || event.ctrlKey || event.altKey || event.shiftKey) return
  if (event.key !== "ArrowDown" && event.key !== "ArrowUp") return
  const target = event.target
  if (typeof Element !== "undefined" && target instanceof Element && target.closest("input, textarea, select, [contenteditable]") !== null) return
  const links = visibleSessionLinks()
  if (links.length === 0) return
  const current = links.indexOf(document.activeElement as HTMLAnchorElement)
  if (current === -1) return
  event.preventDefault()
  if (event.key === "ArrowUp" && current === 0 && filterOpen.value) {
    filterInput.value?.focus()
    return
  }
  const next = (current + (event.key === "ArrowDown" ? 1 : -1) + links.length) % links.length
  links[next]?.focus()
}

function openSearch(): void {
  emit("navigate")
  ui.switcherOpen = true
}
const { counts: attentionCounts } = useAttentionItems()
function openAttentionDock(): void {
  emit("navigate")
  ui.attentionDockOpen = true
}
const workspaceScroll = ref<HTMLDivElement>()
const workspaceDialog = ref<InstanceType<typeof WorkspaceOpenDialog>>()
const renameDialog = ref<InstanceType<typeof SessionRenameDialog>>()
const groupDialog = ref<InstanceType<typeof SessionGroupDialog>>()
const editDialog = ref<InstanceType<typeof SidebarEditDialog>>()
const confirm = ref<InstanceType<typeof ConfirmDialog>>()
const actions = useSessionActions()
const busy = actions.busy
const stateOf = useSessionState()
const focusFilter = ref<"all" | "running" | "waiting" | "failed" | "unread" | "context">("all")
const runningCount = computed(() => sessions.listed.filter((session) => stateOf(session) === "running").length)
const waitingCount = computed(() => sessions.listed.filter((session) => stateOf(session) === "waiting").length)
const failedCount = computed(() => sessions.listed.filter((session) => stateOf(session) === "failed").length)
const unreadCount = computed(() => sessions.listed.filter((session) => stateOf(session) === "unread").length)
const highContextCount = computed(() => sessions.listed.filter((session) => sessionContextPressure(chat.views[session.sessionId]) !== undefined).length)
const showFocusBar = computed(() => runningCount.value > 0 || waitingCount.value > 0 || failedCount.value > 0 || unreadCount.value > 0 || highContextCount.value > 0)
watch([runningCount, waitingCount, failedCount, unreadCount, highContextCount], ([running, waiting, failed, unread, highContext]) => {
  if (focusFilter.value === "running" && running === 0) focusFilter.value = "all"
  else if (focusFilter.value === "waiting" && waiting === 0) focusFilter.value = "all"
  else if (focusFilter.value === "failed" && failed === 0) focusFilter.value = "all"
  else if (focusFilter.value === "unread" && unread === 0) focusFilter.value = "all"
  else if (focusFilter.value === "context" && highContext === 0) focusFilter.value = "all"
})
function focusMatches(session: SessionSummary): boolean {
  if (focusFilter.value === "all") return true
  if (focusFilter.value === "context") return sessionContextPressure(chat.views[session.sessionId]) !== undefined
  return stateOf(session) === focusFilter.value
}
function setAllWorkspacesExpanded(expanded: boolean): void {
  ui.setAllWorkspacesExpanded(sessions.workspaces.map((workspace) => workspace.cwd), expanded)
}

async function go(to: RouteLocationRaw): Promise<void> {
  await router.push(to)
  emit("navigate")
}

/** The shortcuts this backend offers: the chosen ones at the top of the sidebar, the rest under More. */
const offered = computed(() => offeredSidebarItems(connection))
const atTop = (item: SidebarItem) => offered.value.includes(item) && ui.sidebarItems.includes(item)
const underMore = computed(() => offered.value.filter((item) => !ui.sidebarItems.includes(item)))

function openItem(item: SidebarItem): void {
  if (item === "search") openSearch()
  else void go({ name: item === "plugins" ? "settings-plugins" : "schedules" })
}
async function openWorkspace(cwd: string): Promise<void> {
  sessions.rememberWorkspace(cwd)
  await router.push({ name: "chat-new", query: { cwd } })
  emit("navigate")
}
function copyPath(path: string): Promise<void> {
  return actions.copy(path, "chat.pathCopied")
}
async function action(kind: SessionAction, session: SessionSummary): Promise<void> {
  if (unmounted) return
  if (kind === "group") { await groupDialog.value?.openMove(session.sessionId); return }
  if (kind === "window") { await actions.openWindow(session.sessionId); return }
  if (busy.value) return
  if (kind === "rename") { await renameDialog.value?.open(session); return }
  if (kind === "delete" && !await confirm.value?.open(t("sidebar.deleteConfirm", { name: sessionName(session) }), { confirmLabel: t("sidebar.delete") })) return
  if (unmounted || busy.value) return
  await actions.dispose(kind, session)
}
// Day groups re-render each minute without a reload.
const nowMs = useMinuteClock()

const activeSessionId = computed(() => typeof route.params.sessionId === "string" ? route.params.sessionId : undefined)
const activeCwd = computed(() => {
  const cwd = activeSessionId.value === undefined ? undefined : sessions.byId.get(activeSessionId.value)?.cwd
  return cwd !== undefined && sessions.isScratch(cwd) ? "" : cwd
})
/** A current session seeds the new one's workspace. */
const newSessionTo = computed(() => ({ name: "chat-new" as const, ...(activeCwd.value === undefined ? {} : { query: { cwd: activeCwd.value } }) }))

/** Sessions waiting on the operator first, then failed ones, keeping the sidebar's order within each group. */
const pendingSessions = computed(() => {
  const waiting: SessionSummary[] = []
  const failed: SessionSummary[] = []
  for (const session of sessions.listed) {
    const state = stateOf(session)
    if (state === "waiting") waiting.push(session)
    else if (state === "failed") failed.push(session)
  }
  return [...waiting, ...failed]
})
const nextPending = computed(() => {
  const list = pendingSessions.value
  if (list.length === 0) return undefined
  const index = list.findIndex((session) => session.sessionId === activeSessionId.value)
  if (index === -1) return list[0]
  return list.length === 1 ? undefined : list[(index + 1) % list.length]
})
function goNextPending(): void {
  const next = nextPending.value
  if (next !== undefined) void go({ name: "chat-session", params: { sessionId: next.sessionId } })
}

function escapeSelector(value: string): string {
  if (typeof CSS !== "undefined" && typeof CSS.escape === "function") return CSS.escape(value)
  return value.replace(/["\\]/g, "\\$&")
}

async function locateActive(): Promise<void> {
  const sessionId = activeSessionId.value
  if (sessionId === undefined) return
  const session = sessions.byId.get(sessionId)
  if (session === undefined) return
  if (!ui.pinnedSessions.includes(sessionId)) {
    const group = ui.sessionGroupOf(sessionId)
    if (group !== undefined) {
      const key = groupKey(group.id)
      if (!ui.isWorkspaceExpanded(key)) ui.toggleWorkspace(key)
    } else {
      const workspace = sessions.workspaces.find((item) => item.sessions.some((member) => member.sessionId === sessionId))
      const key = workspace?.cwd ?? session.cwd
      if (!ui.isWorkspaceExpanded(key)) ui.toggleWorkspace(key)
    }
  }
  if (query.value !== "") search.value = ""
  if (focusFilter.value !== "all") focusFilter.value = "all"
  locatedSessionId.value = sessionId
  clearTimeout(locateTimer)
  locateTimer = setTimeout(() => {
    if (!unmounted && locatedSessionId.value === sessionId) locatedSessionId.value = undefined
  }, 900)
  await nextTick()
  await nextTick()
  if (unmounted || activeSessionId.value !== sessionId) return
  const row = workspaceScroll.value?.querySelector<HTMLElement>(`[data-session-id="${escapeSelector(sessionId)}"]`)
  if (row !== null && row !== undefined && typeof row.scrollIntoView === "function") row.scrollIntoView({ block: "center" })
}

const query = computed(() => search.value.trim())
const fuzzyHit = (value: string | undefined): boolean => query.value === "" || (value !== undefined && fuzzyMatch(query.value, value) !== null)
/** Pinned Sessions head the sidebar instead of sitting in their workspace. */
const pinned = computed(() => ui.pinnedSessions
  .map((sessionId) => sessions.byId.get(sessionId))
  .filter((session): session is SessionSummary => session !== undefined && focusMatches(session) && sessionMatchesQuery(session, query.value)))
/** The operator's own groups follow the pinned Sessions; a pinned Session stays pinned. */
const groupedIds = computed(() => new Set(ui.sessionGroups.flatMap((group) => group.sessionIds).filter((sessionId) => !ui.pinnedSessions.includes(sessionId))))
const custom = computed(() => ui.sessionGroups.flatMap((group) => {
  const members = group.sessionIds
    .filter((sessionId) => groupedIds.value.has(sessionId))
    .map((sessionId) => sessions.byId.get(sessionId))
    .filter((session): session is SessionSummary => session !== undefined && focusMatches(session))
  const sorted = sortSessions(members, ui.sidebarSortBy)
  if (sorted.length === 0 && (!ui.sidebarShowEmpty || focusFilter.value !== "all")) return []
  if (query.value === "" || fuzzyHit(group.name)) return [{ ...group, sessions: sorted }]
  const matching = sorted.filter((session) => sessionMatchesQuery(session, query.value))
  return matching.length === 0 ? [] : [{ ...group, sessions: matching }]
}))
/** Workspaces whose Sessions sit pinned or grouped above them, matched as the store files them (a worktree under its repository, no folder under none). */
const liftedCwds = computed(() => new Set(sessions.workspaces
  .filter((workspace) => workspace.sessions.some((session) => ui.pinnedSessions.includes(session.sessionId) || groupedIds.value.has(session.sessionId)))
  .map((workspace) => workspace.cwd)))
/** The filter matches the workspace name or path, or the session preview. A folder left with no Session to list shows where the view keeps empty groups. */
const visible = computed(() => {
  const groups = sessions.workspaces.flatMap((workspace) => {
    const unpinned = sortSessions(workspace.sessions.filter((session) => !ui.pinnedSessions.includes(session.sessionId) && !groupedIds.value.has(session.sessionId) && focusMatches(session)), ui.sidebarSortBy)
    if (unpinned.length === 0 && (!ui.sidebarShowEmpty || focusFilter.value !== "all")) return []
    if (query.value === "") return [{ ...workspace, sessions: unpinned }]
    const matched = fuzzyHit(workspace.name) || fuzzyHit(workspace.cwd)
    const matching = matched ? unpinned : unpinned.filter((session) => sessionMatchesQuery(session, query.value))
    return !matched && matching.length === 0 ? [] : [{ ...workspace, sessions: matching }]
  })
  if (ui.sidebarSortBy === "alpha") groups.sort((left, right) => left.name.localeCompare(right.name))
  if (ui.sidebarGroupBy !== "project" || ui.workspaceOrder.length === 0) return groups
  const rank = new Map(ui.workspaceOrder.map((cwd, index) => [cwd, index]))
  return groups.sort((left, right) => (rank.get(left.cwd) ?? rank.size) - (rank.get(right.cwd) ?? rank.size))
})
/** The unpinned Sessions of every workspace in one list, grouped by day or state, or not at all. */
const flat = computed(() => {
  const all = visible.value.flatMap((workspace) => workspace.sessions)
  if (ui.sidebarGroupBy === "date") return groupByDate(all, ui.sidebarSortBy, new Date(nowMs.value)).map((group) => ({ key: group.key, label: t(group.label), sessions: group.sessions }))
  if (ui.sidebarGroupBy === "state") return groupByState(all, ui.sidebarSortBy, stateOf).map((group) => ({ key: group.key, label: t(group.label), sessions: group.sessions }))
  return [{ key: "all", label: undefined, sessions: sortSessions(all, ui.sidebarSortBy) }]
})
const filterMatchCount = computed(() => {
  if (query.value === "") return 0
  const ids = new Set<string>()
  for (const session of pinned.value) ids.add(session.sessionId)
  for (const group of custom.value) {
    for (const session of group.sessions) ids.add(session.sessionId)
  }
  const rest = ui.sidebarGroupBy === "project" ? visible.value : flat.value
  for (const group of rest) {
    for (const session of group.sessions) ids.add(session.sessionId)
  }
  return ids.size
})

type Drop = { cwd: string; side: "before" | "after" }
const reorderable = computed(() => ui.sidebarGroupBy === "project" && query.value === "" && visible.value.length > 1)
const dragging = ref<string>()
const drop = ref<Drop>()
/** A press on a workspace row or its grip, a drag once it travels 5px; Esc cancels the drag, and its release still makes no click. */
let drag: { cwd: string; id: number; startY: number; x: number; y: number; cancelled: boolean } | undefined
let scrollFrame: number | undefined

function reorder(cwd: string, target: Drop): void {
  if (cwd === target.cwd) return
  const visiblePaths = visible.value.map((item) => item.cwd)
  if (!visiblePaths.includes(cwd) || !visiblePaths.includes(target.cwd)) return
  const known = new Set(sessions.workspaces.map((workspace) => workspace.cwd))
  const full: string[] = []
  const seen = new Set<string>()
  for (const path of ui.workspaceOrder) {
    if (known.has(path) && !seen.has(path)) {
      seen.add(path)
      full.push(path)
    }
  }
  const remaining = ui.sidebarSortBy === "alpha"
    ? [...sessions.workspaces].sort((left, right) => left.name.localeCompare(right.name))
    : sessions.workspaces
  for (const workspace of remaining) {
    if (!seen.has(workspace.cwd)) {
      seen.add(workspace.cwd)
      full.push(workspace.cwd)
    }
  }
  const from = full.indexOf(cwd)
  if (from < 0 || !full.includes(target.cwd)) return
  full.splice(from, 1)
  const destination = full.indexOf(target.cwd) + (target.side === "after" ? 1 : 0)
  if (destination === from) return
  full.splice(destination, 0, cwd)
  ui.workspaceOrder = full
}

function moveWorkspace(cwd: string, offset: -1 | 1): void {
  if (!reorderable.value) return
  const index = visible.value.findIndex((item) => item.cwd === cwd)
  const adjacent = visible.value[index + offset]
  if (index >= 0 && adjacent !== undefined) reorder(cwd, { cwd: adjacent.cwd, side: offset === -1 ? "before" : "after" })
}

/**
 * Window listeners follow the press beyond the sidebar. The pointer is not
 * captured, so a press that never becomes a drag clicks its row as usual.
 */
function startDrag(cwd: string, event: PointerEvent): void {
  if (!reorderable.value || drag !== undefined || event.button !== 0 || event.ctrlKey || !event.isPrimary) return
  drag = { cwd, id: event.pointerId, startY: event.clientY, x: event.clientX, y: event.clientY, cancelled: false }
  window.addEventListener("pointermove", dragMove)
  window.addEventListener("pointerup", endDrag)
  window.addEventListener("pointercancel", endDrag)
  window.addEventListener("keydown", cancelDrag, true)
  window.addEventListener("blur", clearDrag)
}

function locateDrop(): void {
  const list = workspaceScroll.value
  if (drag === undefined || list === undefined) return
  const region = list.getBoundingClientRect()
  drop.value = undefined
  if (drag.x < region.left || drag.x > region.right || drag.y < region.top || drag.y > region.bottom) return
  for (const group of list.querySelectorAll<HTMLElement>("[data-workspace-cwd]")) {
    const bounds = group.getBoundingClientRect()
    const side = drag.y < bounds.top + bounds.height / 2 ? "before" : "after"
    drop.value = { cwd: group.dataset.workspaceCwd!, side }
    if (side === "before") break
  }
}

function scrollDuringDrag(): void {
  scrollFrame = undefined
  const list = workspaceScroll.value
  if (dragging.value === undefined || drag === undefined || list === undefined || drop.value === undefined) return
  const region = list.getBoundingClientRect()
  const direction = drag.y < region.top + 28 ? -1 : drag.y > region.bottom - 28 ? 1 : 0
  if (direction === 0) return
  const previous = list.scrollTop
  list.scrollTop += direction * 10
  if (list.scrollTop === previous) return
  locateDrop()
  scrollFrame = requestAnimationFrame(scrollDuringDrag)
}

function dragMove(event: PointerEvent): void {
  if (drag?.id !== event.pointerId || drag.cancelled) return
  if (dragging.value === undefined && Math.abs(event.clientY - drag.startY) < 5) return
  dragging.value = drag.cwd
  drag.x = event.clientX
  drag.y = event.clientY
  locateDrop()
  scrollFrame ??= requestAnimationFrame(scrollDuringDrag)
}

function clearDrag(): void {
  drag = undefined
  dragging.value = undefined
  drop.value = undefined
  if (scrollFrame !== undefined) cancelAnimationFrame(scrollFrame)
  scrollFrame = undefined
  window.removeEventListener("pointermove", dragMove)
  window.removeEventListener("pointerup", endDrag)
  window.removeEventListener("pointercancel", endDrag)
  window.removeEventListener("keydown", cancelDrag, true)
  window.removeEventListener("blur", clearDrag)
}

/** A drag's release clicks whatever row is under the pointer; that click must not toggle or open it. */
function swallowClick(event: MouseEvent): void {
  event.preventDefault()
  event.stopPropagation()
}

function endDrag(event: PointerEvent): void {
  if (drag?.id !== event.pointerId) return
  const dragged = drag.cancelled || dragging.value !== undefined
  if (event.type === "pointerup" && dragging.value !== undefined) {
    drag.x = event.clientX
    drag.y = event.clientY
    locateDrop()
    if (drop.value !== undefined && reorderable.value) reorder(drag.cwd, drop.value)
  }
  clearDrag()
  if (!dragged) return
  // The click follows its pointerup within the same task, before the timeout removes the listener.
  window.addEventListener("click", swallowClick, { capture: true, once: true })
  setTimeout(() => window.removeEventListener("click", swallowClick, { capture: true }), 0)
}

function cancelDrag(event: KeyboardEvent): void {
  if (event.key !== "Escape" || drag === undefined || dragging.value === undefined) return
  event.preventDefault()
  event.stopPropagation()
  drag.cancelled = true
  dragging.value = undefined
  drop.value = undefined
}

async function removeGroup(group: SessionGroupEntry): Promise<void> {
  if (unmounted) return
  if (await confirm.value?.open(t("group.deleteConfirm", { name: group.name }), { confirmLabel: t("group.delete") })) {
    if (!unmounted) ui.deleteSessionGroup(group.id)
  }
}

watch(reorderable, (allowed) => { if (!allowed) clearDrag() })
onBeforeUnmount(() => {
  unmounted = true
  clearDrag()
  clearTimeout(locateTimer)
})
</script>

<template>
  <aside class="app-sidebar" :aria-label="t('a11y.workspaceSessionIndex')" @keydown="onSidebarKeydown">
    <header class="sidebar-titlebar" data-tauri-drag-region="deep">
      <button class="ui-icon-button sidebar-collapse" data-variant="ghost" data-size="sm" type="button" :aria-label="t('sidebar.closeMenu')" v-tooltip="withKeys(t('sidebar.closeMenu'), 'toggleSidebar')" @click="ui.sidebarCollapsed = true">
        <PanelLeftClose aria-hidden="true" />
      </button>
      <OpenInMenu v-if="activeCwd" :path="activeCwd" />
    </header>

    <nav class="sidebar-nav" :aria-label="t('a11y.primaryNavigation')">
      <RouterLink class="sidebar-new" :data-active="route.name === 'chat-new'" :aria-current="route.name === 'chat-new' ? 'page' : undefined" :to="newSessionTo" @click="$emit('navigate')">
        <Plus aria-hidden="true" /><span>{{ t("sidebar.new") }}</span>
      </RouterLink>
      <button v-if="attentionCounts.total > 0" class="sidebar-item sidebar-attention-trigger" type="button" aria-haspopup="dialog" @click="openAttentionDock">
        <BellRing aria-hidden="true" /><span>{{ t("attention.sidebarPill") }}</span><span class="ui-badge sidebar-attention-badge" data-tone="warning" data-size="sm" data-mono>{{ attentionCounts.total }}</span>
      </button>
      <button v-if="atTop('search')" class="sidebar-item" type="button" aria-haspopup="dialog" @click="openSearch">
        <Search aria-hidden="true" /><span>{{ t("common.search") }}</span><kbd class="ui-kbd">{{ shortcutText("searchSessions") }}</kbd>
      </button>
      <RouterLink v-if="atTop('plugins')" class="sidebar-item" :data-active="route.name === 'settings-plugins'" :aria-current="route.name === 'settings-plugins' ? 'page' : undefined" :to="{ name: 'settings-plugins' }" @click="$emit('navigate')">
        <Puzzle aria-hidden="true" /><span>{{ t("sidebar.plugins") }}</span>
      </RouterLink>
      <RouterLink v-if="atTop('schedules')" class="sidebar-item" :data-active="route.name === 'schedules'" :aria-current="route.name === 'schedules' ? 'page' : undefined" :to="{ name: 'schedules' }" @click="$emit('navigate')">
        <CalendarClock aria-hidden="true" /><span>{{ t("schedules.title") }}</span>
      </RouterLink>
      <!-- As Claude Code's: the shortcuts not shown above, and the choice of which are. -->
      <RowActionMenu v-if="underMore.length > 0" :label="t('sidebar.more')" side="right">
        <template #trigger="{ open, expanded }">
          <button class="sidebar-item" type="button" aria-haspopup="dialog" :aria-expanded="expanded" @click.stop="open($event.currentTarget as HTMLElement)">
            <Ellipsis aria-hidden="true" /><span>{{ t("sidebar.more") }}</span>
          </button>
        </template>
        <button v-for="item in underMore" :key="item" type="button" class="ui-menu-item" @click="openItem(item)">
          <component :is="SIDEBAR_ITEM_META[item].icon" aria-hidden="true" /><span>{{ t(SIDEBAR_ITEM_META[item].label) }}</span><kbd v-if="item === 'search'" class="ui-menu-meta">{{ shortcutText("searchSessions") }}</kbd>
        </button>
        <hr class="ui-menu-separator">
        <button type="button" class="ui-menu-item" @click="editDialog?.open()"><SlidersHorizontal aria-hidden="true" /><span>{{ t("sidebar.edit") }}</span></button>
      </RowActionMenu>
      <button v-else class="sidebar-item" type="button" aria-haspopup="dialog" @click="editDialog?.open()">
        <SlidersHorizontal aria-hidden="true" /><span>{{ t("sidebar.edit") }}</span>
      </button>
    </nav>

    <!-- The Sessions heading, as Claude Code's: how the list is grouped, sorted and filtered, and a folder to open. -->
    <div class="sidebar-list-head">
      <p class="section-label">{{ t("sidebar.sessions") }}</p>
      <div class="sidebar-list-actions">
        <button v-if="activeSessionId" type="button" class="ui-icon-button sidebar-list-locate" data-variant="ghost" data-size="xs" :aria-label="t('sidebar.locateActive')" v-tooltip="t('sidebar.locateActive')" @click="locateActive"><LocateFixed aria-hidden="true" /></button>
        <template v-if="ui.sidebarGroupBy === 'project' && sessions.workspaces.length >= 2">
          <button type="button" class="ui-icon-button sidebar-list-expand" data-variant="ghost" data-size="xs" :aria-label="t('sidebar.expandAllWorkspaces')" v-tooltip="t('sidebar.expandAllWorkspaces')" @click="setAllWorkspacesExpanded(true)"><ChevronsUpDown aria-hidden="true" /></button>
          <button type="button" class="ui-icon-button sidebar-list-collapse" data-variant="ghost" data-size="xs" :aria-label="t('sidebar.collapseAllWorkspaces')" v-tooltip="t('sidebar.collapseAllWorkspaces')" @click="setAllWorkspacesExpanded(false)"><ChevronsDownUp aria-hidden="true" /></button>
        </template>
        <SidebarViewMenu :filtering="filterOpen" @filter="toggleSidebarFilter" @new-group="groupDialog?.openCreate()" @view-all="go({ name: 'sessions' })" />
        <button type="button" class="ui-icon-button sidebar-list-add" data-variant="ghost" data-size="xs" :aria-label="t('workspace.open')" v-tooltip="t('workspace.open')" @click="workspaceDialog?.open(activeCwd ?? '')">
          <Plus aria-hidden="true" />
        </button>
      </div>
    </div>

    <div v-if="filterOpen" class="ui-field-wrap sidebar-search">
      <Search aria-hidden="true" />
      <input ref="filterInput" v-model="search" class="ui-field" data-size="md" type="search" :placeholder="t('sidebar.filterShortcutHint')" :aria-label="t('sidebar.searchPlaceholder')" @keydown="onFilterKeydown">
      <span v-if="query !== ''" class="ui-badge sidebar-search-count" data-size="sm" data-tone="primary" :title="t('sidebar.matchCount', { count: filterMatchCount }, filterMatchCount)" :aria-label="t('sidebar.matchCount', { count: filterMatchCount }, filterMatchCount)">{{ filterMatchCount }}</span>
      <button v-if="search !== ''" type="button" class="ui-icon-button sidebar-search-clear" data-variant="ghost" data-size="xs" :aria-label="t('sidebar.clearFilter')" v-tooltip="t('sidebar.clearFilter')" @mousedown.prevent @click="clearFilterSearch">
        <X aria-hidden="true" />
      </button>
    </div>
    <div v-if="showFocusBar" class="sidebar-focus-bar" role="group" :aria-label="t('sidebar.focusFilter')">
      <button type="button" class="ui-chip sidebar-focus-pill" :aria-pressed="focusFilter === 'all'" @click="focusFilter = 'all'">{{ t("sidebar.focusAll") }}</button>
      <button v-if="runningCount > 0" type="button" class="ui-chip sidebar-focus-pill" :aria-pressed="focusFilter === 'running'" @click="focusFilter = 'running'">{{ t("sidebar.focusRunning", { count: runningCount }) }}</button>
      <button v-if="waitingCount > 0" type="button" class="ui-chip sidebar-focus-pill" :aria-pressed="focusFilter === 'waiting'" @click="focusFilter = 'waiting'">{{ t("sidebar.focusWaiting", { count: waitingCount }) }}</button>
      <button v-if="failedCount > 0" type="button" class="ui-chip sidebar-focus-pill" :aria-pressed="focusFilter === 'failed'" @click="focusFilter = 'failed'">{{ t("sidebar.focusFailed", { count: failedCount }) }}</button>
      <button v-if="unreadCount > 0" type="button" class="ui-chip sidebar-focus-pill" :aria-pressed="focusFilter === 'unread'" @click="focusFilter = 'unread'">{{ t("sidebar.focusUnread", { count: unreadCount }) }}</button>
      <button v-if="highContextCount > 0" type="button" class="ui-chip sidebar-focus-pill" :aria-pressed="focusFilter === 'context'" @click="focusFilter = 'context'">{{ t("sidebar.focusHighContext", { count: highContextCount }) }}</button>
      <button v-if="unreadCount > 0" type="button" class="ui-chip sidebar-focus-pill sidebar-mark-all-read" :aria-label="t('sidebar.markAllRead')" v-tooltip="t('sidebar.markAllRead')" @click="ui.markAllRead()"><CheckCheck aria-hidden="true" />{{ t("sidebar.markAllRead") }}</button>
      <button v-if="pendingSessions.length > 0" type="button" class="ui-button sidebar-next-pending" data-size="xs" data-variant="secondary" :disabled="nextPending === undefined" :aria-label="t('sidebar.nextPending')" v-tooltip="t('sidebar.nextPending')" @click="goNextPending">
        <ArrowRight aria-hidden="true" />{{ t("sidebar.nextPending") }}
      </button>
    </div>

    <div ref="workspaceScroll" class="workspace-scroll app-scroll-viewport" :data-reordering="dragging === undefined ? undefined : ''" @keydown="onListKeydown">
      <template v-if="pinned.length">
        <p class="section-label">{{ t("sidebar.pinned") }}</p>
        <ul class="session-list pinned-sessions">
          <SidebarSessionRow
            v-for="session in pinned"
            :key="session.sessionId"
            :session="session"
            :active-session-id="activeSessionId"
            :busy="busy"
            :query="query"
            :located="session.sessionId === locatedSessionId"
            @navigate="$emit('navigate')"
            @action="action"
            @copy="copyPath"
          />
        </ul>
      </template>
      <SidebarCustomGroup
        v-for="group in custom"
        :key="group.id"
        :name="group.name"
        :sessions="group.sessions"
        :expanded="query !== '' || focusFilter !== 'all' || ui.isWorkspaceExpanded(groupKey(group.id))"
        :active-session-id="activeSessionId"
        :busy="busy"
        :query="query"
        :located-session-id="locatedSessionId"
        @toggle="ui.toggleWorkspace(groupKey(group.id))"
        @rename="groupDialog?.openRename(group.id)"
        @remove="removeGroup(group)"
        @navigate="$emit('navigate')"
        @action="action"
        @copy="copyPath"
      />
      <p v-if="sessions.error && !sessions.loaded" class="sidebar-empty" role="alert">{{ sessions.error }}</p>
      <p v-else-if="sessions.loaded && pinned.length === 0 && custom.length === 0 && (ui.sidebarGroupBy === 'project' ? visible.length === 0 : flat.every((group) => group.sessions.length === 0))" class="sidebar-empty">{{ t(query || focusFilter !== "all" ? "sidebar.noMatches" : "sidebar.noWorkspaces") }}</p>
      <template v-if="ui.sidebarGroupBy !== 'project'">
        <SidebarSessionGroup
          v-for="group in flat"
          :key="group.key"
          :label="group.label"
          :sessions="group.sessions"
          :active-session-id="activeSessionId"
          :busy="busy"
          :query="query"
          :located-session-id="locatedSessionId"
          @navigate="$emit('navigate')"
          @action="action"
          @copy="copyPath"
        />
      </template>
      <SidebarWorkspaceGroup
        v-for="workspace in ui.sidebarGroupBy === 'project' ? visible : []"
        :key="workspace.cwd"
        :workspace="workspace"
        :expanded="query !== '' || focusFilter !== 'all' || ui.isWorkspaceExpanded(workspace.cwd)"
        :active-session-id="activeSessionId"
        :busy="busy"
        :query="query"
        :located-session-id="locatedSessionId"
        :has-pinned="liftedCwds.has(workspace.cwd)"
        :reorderable="reorderable"
        :dragging="dragging === workspace.cwd"
        :drop-side="drop?.cwd === workspace.cwd && dragging !== workspace.cwd ? drop.side : undefined"
        @toggle="ui.toggleWorkspace(workspace.cwd)"
        @navigate="$emit('navigate')"
        @action="action"
        @copy="copyPath"
        @reorder-start="startDrag(workspace.cwd, $event)"
        @move="moveWorkspace(workspace.cwd, $event)"
      />
    </div>

    <footer class="sidebar-footer">
      <AccountChip @navigate="$emit('navigate')" />
      <UsageMenu :session-id="activeSessionId ?? ui.lastSessionId" @navigate="$emit('navigate')" />
    </footer>
  </aside>
  <WorkspaceOpenDialog ref="workspaceDialog" @select="openWorkspace" />
  <SessionRenameDialog ref="renameDialog" />
  <SessionGroupDialog ref="groupDialog" />
  <SidebarEditDialog ref="editDialog" />
  <ConfirmDialog ref="confirm" />
</template>

<style scoped>
.workspace-scroll[data-reordering],
.workspace-scroll[data-reordering] :deep(*) { cursor: grabbing; }
.sidebar-search > .ui-field:has(~ .sidebar-search-clear) { padding-right: calc(var(--control-xs) + var(--space-3)); }
.sidebar-search > .ui-field:has(~ .sidebar-search-count) { padding-right: calc(var(--control-xs) + var(--space-3) + 42px); }
.sidebar-search-clear { position: absolute; top: 50%; right: 2px; transform: translateY(-50%); }
.sidebar-search-count { position: absolute; top: 50%; right: calc(var(--control-xs) + var(--space-2)); transform: translateY(-50%); pointer-events: none; }
.sidebar-next-pending { flex: none; margin-left: auto; white-space: nowrap; }
.sidebar-mark-all-read { color: var(--primary-ink); }
.sidebar-attention-trigger { background: color-mix(in oklab, var(--warning) 10%, transparent); color: var(--foreground); }
.sidebar-attention-trigger:hover { background: color-mix(in oklab, var(--warning) 16%, transparent); }
.sidebar-attention-badge { margin-left: auto; }
</style>
