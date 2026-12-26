<script setup lang="ts">
import { computed, nextTick, onBeforeUnmount, onMounted, ref, watch } from "vue"
import { RouterLink } from "vue-router"
import { useI18n } from "vue-i18n"
import { Archive, ArchiveRestore, Folder, FolderInput, ListChecks, LoaderCircle, Menu, MessagesSquare, Pin, Plus, Search, Trash2 } from "lucide-vue-next"
import ConfirmDialog from "../../components/ConfirmDialog.vue"
import UiSelect, { type UiSelectOption } from "../../components/UiSelect.vue"
import { readSavedSessions, type SavedSessions } from "../../rpc/general-settings"
import type { SessionSummary } from "../../rpc/protocol"
import { useConnectionStore } from "../../stores/connection"
import { useGitStore } from "../../stores/git"
import { sessionName, useSessionsStore, workspaceName } from "../../stores/sessions"
import { useUiStore, type SidebarSortBy } from "../../stores/ui"
import { useToastStore } from "../../stores/toast"
import { fuzzyMatch } from "../../fuzzy-match"
import SessionGroupDialog from "../sidebar/SessionGroupDialog.vue"
import SessionRenameDialog from "../sidebar/SessionRenameDialog.vue"
import { useSessionActions, type SessionAction } from "../sidebar/session-actions"
import { useSessionState, type SessionState } from "../sidebar/session-state"
import { groupByDate, sortSessions } from "../sidebar/sidebar-list"
import { messageFrom, reloadSettingsOnReconnect } from "../settings/context"
import SessionListRow from "./SessionListRow.vue"

type Filter = "all" | Exclude<SessionState, "idle"> | "archived"
type Kind = "archive" | "unarchive" | "delete"

/** The folder choice that keeps every folder; no path is "*". */
const ALL = "*"
const SORTS: readonly SidebarSortBy[] = ["recency", "created", "alpha"]

/**
 * Every Session in one place, as Claude Code's "View all": the sidebar's filter menu opens it. The
 * tabs count what waits on the operator, runs or has news, and keep to it; the archived ones come
 * from the catalog a page at a time. Search, a folder and the order narrow the list, and Select
 * picks Sessions to archive, restore or delete together. A running Session is not picked.
 */
const { t } = useI18n()
const connection = useConnectionStore()
const sessions = useSessionsStore()
const git = useGitStore()
const ui = useUiStore()
const toast = useToastStore()
const stateOf = useSessionState()
const actions = useSessionActions()
const confirm = ref<InstanceType<typeof ConfirmDialog>>()
const renameDialog = ref<InstanceType<typeof SessionRenameDialog>>()
const groupDialog = ref<InstanceType<typeof SessionGroupDialog>>()
const list = ref<HTMLElement>()
const searchInput = ref<HTMLInputElement>()

const filter = ref<Filter>("all")
const query = ref("")
const folder = ref(ALL)
const sort = ref<SidebarSortBy>("recency")
const selecting = ref(false)
const selected = ref<string[]>([])
const busy = computed(() => actions.busy.value)
const archiveSupported = computed(() => connection.supports("session.archive"))

// Relative times move on each minute.
const now = ref(Date.now())
let clock: ReturnType<typeof setInterval> | undefined

/** The folder a Session is filed under, as the sidebar files it. */
function folderOf(session: SessionSummary): string {
  return sessions.isScratch(session.cwd) ? "" : git.linkedMain(session.cwd) ?? session.cwd
}

const filters = computed<Filter[]>(() => ["all", "waiting", "running", "failed", "unread", ...(archiveSupported.value ? ["archived" as const] : [])])
const counts = computed(() => {
  const counted = { all: sessions.listed.length, waiting: 0, running: 0, failed: 0, unread: 0 }
  for (const session of sessions.listed) {
    const state = stateOf(session)
    if (state !== "idle") counted[state] += 1
  }
  return counted
})
function filterLabel(value: Filter): string {
  return value === "all" ? t("sessions.filter.all") : value === "archived" ? t("sessions.filter.archived") : t(`sidebar.state.${value}`)
}

/** The directories a folder files Sessions from: itself and the linked worktrees known to be its. */
function pathsOf(path: string): string[] {
  return [path, ...Object.keys(git.places).filter((cwd) => git.linkedMain(cwd) === path)]
}

// The archived Sessions, a catalog page at a time; the server searches them and keeps to a folder.
const archived = ref<SavedSessions>()
const archivedBusy = ref(false)
const archivedError = ref("")
/** What the shown pages were asked with, so a further page asks the same, with the resolved cwd frozen. */
let archivedAsked: { search: string; cwd: string | string[] | undefined } = { search: "", cwd: undefined }
let archivedQueued = false
let unmounted = false
let archivedGeneration = 0
async function loadArchived(more = false): Promise<void> {
  if (unmounted) return
  if (archivedBusy.value) { if (!more) archivedQueued = true; return }
  const request = ++archivedGeneration
  archivedBusy.value = true
  archivedError.value = ""
  try {
    let asked = archivedAsked
    if (!more) {
      const path = folder.value === ALL || folder.value === "" ? undefined : folder.value
      asked = {
        search: query.value.trim(),
        cwd: path === undefined ? undefined : connection.supports("session.catalog.workspaces") ? pathsOf(path) : path,
      }
    }
    const result = await connection.client.call("session.catalog", {
      limit: 50,
      archived: true,
      ...(asked.search ? { query: asked.search } : {}),
      ...(asked.cwd === undefined ? {} : { cwd: asked.cwd }),
      ...(more && archived.value?.nextCursor ? { cursor: archived.value.nextCursor } : {}),
    }, readSavedSessions)
    if (unmounted || request !== archivedGeneration) return
    const previous = more ? archived.value?.sessions ?? [] : []
    const seen = new Set(previous.map((session) => session.sessionId))
    const sessions = [...previous]
    for (const session of result.sessions) {
      if (seen.has(session.sessionId)) continue
      seen.add(session.sessionId)
      sessions.push(session)
    }
    archived.value = { sessions, nextCursor: result.nextCursor }
    archivedAsked = asked
    void git.inspect(result.sessions.map((session) => session.cwd)).catch(() => undefined)
  } catch (cause) {
    if (!unmounted && request === archivedGeneration) archivedError.value = messageFrom(cause)
  }
  finally {
    if (!unmounted && request === archivedGeneration) {
      archivedBusy.value = false
      if (archivedQueued) { archivedQueued = false; void loadArchived() }
    }
  }
}

const needle = computed(() => query.value.trim())
function matches(session: SessionSummary): boolean {
  if (needle.value === "") return true
  return [sessionName(session), session.preview, session.cwd, workspaceName(folderOf(session))].some((value) => value !== undefined && fuzzyMatch(needle.value, value) !== null)
}

/** The rows the tabs, search and folder leave, in the chosen order. */
const rows = computed<SessionSummary[]>(() => {
  if (filter.value === "archived") {
    const shown = (archived.value?.sessions ?? []).filter((session) => (ui.sidebarShowMembers || session.parentSessionId === undefined) && (folder.value !== "" || folderOf(session) === ""))
    return sortSessions(shown, sort.value)
  }
  return sortSessions(sessions.listed.filter((session) =>
    (filter.value === "all" || stateOf(session) === filter.value)
    && (folder.value === ALL || folderOf(session) === folder.value)
    && matches(session)), sort.value)
})
/** By day of the last activity or of creation, as the order goes; by name, one run. */
const groups = computed(() => sort.value === "alpha"
  ? [{ key: "all", label: undefined, sessions: rows.value }]
  : groupByDate(rows.value, sort.value, new Date(now.value)).map((group) => ({ key: group.key, label: t(group.label), sessions: group.sessions })))

/** The folders the list can keep to, by name; no folder last. */
const folders = computed(() => {
  const paths = new Set(sessions.listed.map(folderOf))
  for (const session of archived.value?.sessions ?? []) paths.add(folderOf(session))
  if (folder.value !== ALL) paths.add(folder.value)
  return [...paths].sort((left, right) => left === "" ? 1 : right === "" ? -1 : workspaceName(left).localeCompare(workspaceName(right)))
})
const folderOptions = computed<UiSelectOption[]>(() => [
  { value: ALL, label: t("sessions.allFolders") },
  ...folders.value.map((path) => ({ value: path, label: workspaceName(path) })),
])
const sortOptions = computed<UiSelectOption[]>(() => SORTS.map((value) => ({ value, label: t(`sidebar.sort.${value}`) })))
const membersExist = computed(() => sessions.members.length > 0 || ui.sidebarShowMembers)

// Selection: running Sessions are never picked; picks the list no longer shows are dropped.
const selectable = computed(() => rows.value.filter((session) => !session.running))
const picked = computed(() => selectable.value.filter((session) => selected.value.includes(session.sessionId)))
const allPicked = computed(() => selectable.value.length > 0 && picked.value.length === selectable.value.length)
const allPickedPinned = computed(() => picked.value.length > 0 && picked.value.every((session) => ui.pinnedSessions.includes(session.sessionId)))
const lastSelectedId = ref<string>()
watch(selectable, (shown) => {
  const ids = new Set(shown.map((session) => session.sessionId))
  if (selected.value.some((sessionId) => !ids.has(sessionId))) selected.value = selected.value.filter((sessionId) => ids.has(sessionId))
})
function pick(session: SessionSummary, on: boolean, shiftKey = false): void {
  if (shiftKey && lastSelectedId.value !== undefined) {
    const order = selectable.value.map((item) => item.sessionId)
    const from = order.indexOf(lastSelectedId.value)
    const to = order.indexOf(session.sessionId)
    if (from !== -1 && to !== -1) {
      const range = order.slice(Math.min(from, to), Math.max(from, to) + 1)
      selected.value = on
        ? [...new Set([...selected.value, ...range])]
        : selected.value.filter((id) => !range.includes(id))
      lastSelectedId.value = session.sessionId
      return
    }
  }
  lastSelectedId.value = session.sessionId
  selected.value = on ? [...new Set([...selected.value, session.sessionId])] : selected.value.filter((sessionId) => sessionId !== session.sessionId)
}
function pickAll(): void {
  lastSelectedId.value = undefined
  selected.value = allPicked.value ? [] : selectable.value.map((session) => session.sessionId)
}
function setSelecting(on: boolean): void {
  selecting.value = on
  selected.value = []
  lastSelectedId.value = undefined
}
function bulkPin(): void {
  const ids = picked.value.map((session) => session.sessionId)
  if (ids.length === 0) return
  const unpin = allPickedPinned.value
  for (const sessionId of ids) {
    if (unpin) ui.unpin(sessionId)
    else if (!ui.pinnedSessions.includes(sessionId)) ui.togglePinSession(sessionId)
  }
  toast.push({
    tone: "success",
    title: t(unpin ? "sessions.bulkUnpinned" : "sessions.bulkPinned", { count: ids.length }, ids.length),
  })
}
async function bulkGroup(): Promise<void> {
  const ids = picked.value.map((session) => session.sessionId)
  if (ids.length === 0) return
  await groupDialog.value?.openMove(ids)
}

/** Archives, restores or deletes the picked Sessions; archiving and deleting ask first. */
async function bulk(kind: Kind): Promise<void> {
  const chosen = picked.value
  if (chosen.length === 0 || busy.value) return
  if (kind !== "unarchive") {
    const count = chosen.length
    const asked = kind === "archive"
      ? await confirm.value?.open(t("sessions.archiveConfirm", { count }, count), { confirmLabel: t("sessions.archive"), detail: t("sessions.archiveDetail") })
      : await confirm.value?.open(t("sessions.deleteConfirm", { count }, count), { confirmLabel: t("sessions.delete"), detail: t("sessions.deleteDetail") })
    if (!asked) return
  }
  const done = await actions.disposeEach(kind, chosen)
  dropArchived(done)
  selected.value = selected.value.filter((sessionId) => !done.includes(sessionId))
}

function dropArchived(sessionIds: readonly string[]): void {
  if (archived.value !== undefined && sessionIds.length > 0) archived.value = { ...archived.value, sessions: archived.value.sessions.filter((session) => !sessionIds.includes(session.sessionId)) }
}

/** What a row's menu asks, as the sidebar answers it. */
async function action(kind: SessionAction, session: SessionSummary): Promise<void> {
  if (kind === "group") { await groupDialog.value?.openMove(session.sessionId); return }
  if (kind === "window") { await actions.openWindow(session.sessionId); return }
  if (busy.value) return
  if (kind === "rename") { await renameDialog.value?.open(session); return }
  if (kind === "delete" && !await confirm.value?.open(t("sidebar.deleteConfirm", { name: sessionName(session) }), { confirmLabel: t("sidebar.delete") })) return
  await actions.dispose(kind, session)
}

async function restore(session: SessionSummary): Promise<void> {
  dropArchived(await actions.disposeEach("unarchive", [session]))
}

async function remove(session: SessionSummary): Promise<void> {
  if (busy.value || !await confirm.value?.open(t("sidebar.deleteConfirm", { name: sessionName(session) }), { confirmLabel: t("sidebar.delete") })) return
  dropArchived(await actions.disposeEach("delete", [session]))
}

function copyPath(path: string): Promise<void> {
  return actions.copy(path, "chat.pathCopied")
}

function isSearchField(element: unknown): boolean {
  if (element === null || typeof element !== "object") return false
  const node = element as { tagName?: unknown; type?: unknown; props?: { type?: unknown } }
  const tag = typeof node.tagName === "string"
    ? node.tagName.toUpperCase()
    : typeof node.type === "string" ? node.type.toUpperCase() : ""
  if (tag !== "INPUT") return false
  const type = typeof node.props?.type === "string" ? node.props.type : node.type
  return String(type ?? "").toLowerCase() === "search"
}

/** ↑ and ↓ walk the rows, Home and End jump to the ends: the links, or the boxes while selecting. */
function walk(event: KeyboardEvent): void {
  if (!["ArrowDown", "ArrowUp", "Home", "End"].includes(event.key) || list.value === undefined) return
  const stops = [...list.value.querySelectorAll<HTMLElement>(selecting.value ? ".sessions-check:not(:disabled)" : "a.sessions-open")]
  if (stops.length === 0) return
  const index = stops.findIndex((stop) => stop === document.activeElement)
  if (index === -1 && !["Home", "End"].includes(event.key)) return
  event.preventDefault()
  const next = event.key === "Home" ? 0 : event.key === "End" ? stops.length - 1 : Math.max(0, Math.min(stops.length - 1, index + (event.key === "ArrowDown" ? 1 : -1)))
  stops[next]?.focus()
}

/** While selecting, Esc stops and ⌘A picks every row, outside the fields and any dialog. */
function onKey(event: KeyboardEvent): void {
  if (event.isComposing || event.keyCode === 229) return
  if (!selecting.value || event.defaultPrevented || document.querySelector("dialog[open]") !== null) return
  const target = event.target as HTMLElement | null
  const typing = target !== null && (target.isContentEditable || (["INPUT", "TEXTAREA", "SELECT"].includes(target.tagName) && !(target instanceof HTMLInputElement && target.type === "checkbox")))
  if (event.key === "Escape") {
    const search = searchInput.value
    const searchFocused = (search !== undefined && (document.activeElement === search || event.target === search))
      || isSearchField(document.activeElement) || isSearchField(event.target)
    if (searchFocused && query.value.trim() !== "") return
    event.preventDefault()
    setSelecting(false)
  } else if (event.key.toLowerCase() === "a" && (event.metaKey || event.ctrlKey) && !event.altKey && !typing) {
    event.preventDefault()
    selected.value = selectable.value.map((session) => session.sessionId)
  }
}

let searchTimer: ReturnType<typeof setTimeout> | undefined
watch(query, () => {
  if (filter.value !== "archived") return
  clearTimeout(searchTimer)
  searchTimer = setTimeout(() => { void loadArchived() }, 250)
})
watch(folder, () => { if (filter.value === "archived") void loadArchived() })
watch(filter, (value) => {
  selected.value = []
  if (value === "archived") void loadArchived()
})
reloadSettingsOnReconnect(connection, async () => {
  await sessions.refresh()
  if (filter.value === "archived") await loadArchived()
})
onMounted(() => {
  void sessions.refresh()
  clock = setInterval(() => { now.value = Date.now() }, 60_000)
  window.addEventListener("keydown", onKey)
  void nextTick(() => searchInput.value?.focus({ preventScroll: true }))
})
onBeforeUnmount(() => {
  unmounted = true
  archivedQueued = false
  ++archivedGeneration
  clearInterval(clock)
  clearTimeout(searchTimer)
  window.removeEventListener("keydown", onKey)
})
</script>

<template>
  <section class="sessions-page">
    <header class="session-header" data-tauri-drag-region="deep">
      <button v-if="ui.shellMode === 'compact'" class="ui-icon-button session-nav" data-variant="ghost" data-size="md" type="button" :aria-label="t('sidebar.openMenu')" @click="ui.drawerOpen = true"><Menu aria-hidden="true" /></button>
      <h1>{{ t("sessions.title") }}</h1>
      <RouterLink class="ui-button sessions-new" data-variant="secondary" data-size="sm" :to="{ name: 'chat-new' }"><Plus aria-hidden="true" />{{ t("sessions.new") }}</RouterLink>
    </header>
    <div class="sessions-body app-scroll-viewport">
      <div class="sessions-controls">
        <div class="ui-tabs sessions-tabs" data-variant="pill" role="tablist" :aria-label="t('sessions.status')">
          <button v-for="value in filters" :key="value" type="button" role="tab" :aria-selected="filter === value" aria-controls="sessions-list" @click="filter = value">
            {{ filterLabel(value) }}<span v-if="value !== 'archived'" class="ui-badge sessions-count" :data-zero="counts[value] === 0 || undefined">{{ counts[value] }}</span>
          </button>
        </div>
        <div class="sessions-toolbar">
          <div class="ui-field-wrap sessions-search">
            <Search aria-hidden="true" />
            <input ref="searchInput" v-model="query" class="ui-field" data-size="md" type="search" :placeholder="t('sessions.search')" :aria-label="t('sessions.search')">
          </div>
          <div v-if="folders.length > 1" class="ui-field-wrap sessions-select">
            <Folder aria-hidden="true" />
            <UiSelect v-model="folder" :options="folderOptions" size="md" :aria-label="t('sessions.folder')" />
          </div>
          <UiSelect v-model="sort" :options="sortOptions" size="md" class="sessions-sort" :aria-label="t('sidebar.sortBy')" />
          <label v-if="membersExist" class="ui-choice sessions-members"><input v-model="ui.sidebarShowMembers" type="checkbox" class="ui-check">{{ t("sessions.showMembers") }}</label>
          <button v-if="connection.supports('session.archive') || connection.supports('session.delete')" type="button" class="ui-button sessions-select-toggle" data-variant="secondary" data-size="md" :aria-pressed="selecting" @click="setSelecting(!selecting)"><ListChecks aria-hidden="true" />{{ t("sessions.select") }}</button>
        </div>
      </div>

      <p v-if="filter !== 'archived' && sessions.error && !sessions.loaded" class="ui-banner" data-tone="danger" role="alert">{{ sessions.error }}</p>
      <p v-if="filter === 'archived' && archivedError" class="ui-banner sessions-error" data-tone="danger" role="alert">{{ archivedError }}<button type="button" class="ui-button" data-variant="ghost" data-size="xs" @click="loadArchived()">{{ t("sessions.retry") }}</button></p>

      <div id="sessions-list" ref="list" class="sessions-list" role="tabpanel" :aria-label="filterLabel(filter)" :aria-busy="(filter === 'archived' ? archivedBusy : !sessions.loaded) || undefined" @keydown="walk">
        <p v-if="filter === 'archived' ? archivedBusy && archived === undefined : !sessions.loaded && !sessions.error" class="sessions-waiting" role="status"><LoaderCircle class="is-spinning" :size="16" aria-hidden="true" />{{ t("sessions.loading") }}</p>
        <div v-else-if="rows.length === 0 && filter === 'all' && !needle && folder === ALL" class="sessions-empty">
          <MessagesSquare :size="28" aria-hidden="true" />
          <p>{{ t("sessions.empty") }}</p>
          <RouterLink class="ui-button" data-variant="primary" data-size="sm" :to="{ name: 'chat-new' }"><Plus aria-hidden="true" />{{ t("sessions.new") }}</RouterLink>
        </div>
        <p v-else-if="rows.length === 0 && !(filter === 'archived' && archived?.nextCursor)" class="sessions-none" role="status">{{ needle ? t("sessions.noMatch", { query: query.trim() }) : filter === "archived" ? t("sessions.noArchived") : t("sessions.noneHere") }}</p>
        <template v-else-if="rows.length > 0">
          <section v-for="group in groups" :key="group.key" class="sessions-group" :aria-label="group.label">
            <h2 v-if="group.label" class="sessions-group-label">{{ group.label }}</h2>
            <ul class="sessions-rows">
              <SessionListRow
                v-for="session in group.sessions"
                :key="session.sessionId"
                :session="session"
                :archived="filter === 'archived'"
                :selecting="selecting"
                :selected="selected.includes(session.sessionId)"
                :now="now"
                :busy="busy"
                @toggle="(checked, shift) => pick(session, checked, shift)"
                @action="action"
                @copy="copyPath"
                @restore="restore"
                @remove="remove"
              />
            </ul>
          </section>
        </template>
        <button v-if="filter === 'archived' && archived?.nextCursor" type="button" class="ui-button sessions-more" data-variant="secondary" data-size="sm" :disabled="archivedBusy" @click="loadArchived(true)">{{ t("sessions.loadMore") }}</button>
      </div>

      <div v-if="selecting" class="sessions-selection" role="toolbar" :aria-label="t('sessions.select')">
        <input type="checkbox" class="ui-check" :checked="allPicked" :indeterminate="picked.length > 0 && !allPicked" :disabled="selectable.length === 0" :aria-label="t('sessions.selectAll')" @change="pickAll">
        <span class="sessions-picked" aria-live="polite">{{ t("sessions.selected", { count: picked.length }, picked.length) }}</span>
        <span class="sessions-selection-actions">
          <template v-if="filter !== 'archived'">
            <button type="button" class="ui-button" data-variant="secondary" data-size="sm" :disabled="picked.length === 0 || busy" @click="bulkPin"><Pin aria-hidden="true" />{{ t(allPickedPinned ? "sessions.bulkUnpin" : "sessions.bulkPin") }}</button>
            <button type="button" class="ui-button" data-variant="secondary" data-size="sm" :disabled="picked.length === 0 || busy" @click="bulkGroup"><FolderInput aria-hidden="true" />{{ t("sessions.bulkGroup") }}</button>
          </template>
          <button v-if="filter === 'archived'" type="button" class="ui-button" data-variant="secondary" data-size="sm" :disabled="picked.length === 0 || busy" @click="bulk('unarchive')"><ArchiveRestore aria-hidden="true" />{{ t("sessions.unarchive") }}</button>
          <button v-else-if="archiveSupported" type="button" class="ui-button" data-variant="secondary" data-size="sm" :disabled="picked.length === 0 || busy" @click="bulk('archive')"><Archive aria-hidden="true" />{{ t("sessions.archive") }}</button>
          <button v-if="connection.supports('session.delete')" type="button" class="ui-button" data-variant="danger-ghost" data-size="sm" :disabled="picked.length === 0 || busy" @click="bulk('delete')"><Trash2 aria-hidden="true" />{{ t("sessions.delete") }}</button>
          <button type="button" class="ui-button" data-variant="ghost" data-size="sm" @click="setSelecting(false)">{{ t("common.done") }}</button>
        </span>
      </div>
    </div>
    <SessionRenameDialog ref="renameDialog" />
    <SessionGroupDialog ref="groupDialog" />
    <ConfirmDialog ref="confirm" />
  </section>
</template>

<style scoped>
.sessions-page { display: grid; min-width: 0; min-height: 0; grid-template-rows: auto minmax(0, 1fr); overflow: hidden; }
.sessions-page > .session-header > h1 { grid-area: 1 / 2 / 3 / 4; }
.sessions-new { grid-area: panel; }
.sessions-body { display: flex; min-height: 0; flex-direction: column; overflow-y: auto; padding: var(--space-6) clamp(var(--space-4), 4vw, var(--space-8)) 0; }
.sessions-body > * { width: 100%; max-width: 960px; margin-inline: auto; }
.sessions-controls { display: grid; gap: var(--space-4); margin-bottom: var(--space-4); }
.sessions-tabs { flex-wrap: wrap; }
.sessions-tabs > [aria-selected="true"] .sessions-count { background: var(--background); color: var(--foreground); }
.sessions-count[data-zero] { opacity: .55; }
.sessions-toolbar { display: flex; flex-wrap: wrap; align-items: center; gap: var(--space-2) var(--space-3); }
.sessions-search { flex: 1 1 16rem; max-width: 28rem; }
.sessions-select { flex: none; }
.sessions-select :deep(.ui-select) { width: auto; min-width: 9rem; max-width: 14rem; }
.sessions-select :deep(.ui-field) { padding-left: 34px; }
.sessions-sort { width: auto; flex: none; }
.sessions-members { flex: none; font-size: var(--text-sm); white-space: nowrap; }
.sessions-select-toggle { margin-left: auto; }
.sessions-select-toggle[aria-pressed="true"] { border-color: var(--primary); color: var(--primary-ink); }
.sessions-error { display: flex; align-items: center; justify-content: space-between; gap: var(--space-3); }
.sessions-list { flex: 1 0 auto; padding-bottom: var(--space-8); }
.sessions-waiting { display: flex; align-items: center; gap: var(--space-2); margin: var(--space-6) 0; color: var(--muted-foreground); font-size: var(--text-sm); }
.sessions-empty { display: grid; justify-items: center; gap: var(--space-3); margin-top: 12vh; color: var(--muted-foreground); font-size: var(--text-sm); }
.sessions-empty p { margin: 0; }
.sessions-none { margin: var(--space-6) 0; color: var(--muted-foreground); font-size: var(--text-sm); text-align: center; }
.sessions-group + .sessions-group { margin-top: var(--space-4); }
.sessions-group-label { margin: 0 0 var(--space-1); padding: 0 var(--space-3); color: var(--muted-foreground); font-size: var(--text-xs); font-weight: var(--weight-medium); }
.sessions-rows { display: grid; gap: 2px; margin: 0; padding: 0; list-style: none; }
.sessions-more { display: flex; margin: var(--space-4) auto 0; }
/* The selection's actions stay in reach at the foot of the page. */
.sessions-selection { position: sticky; bottom: 0; z-index: 2; display: flex; flex-wrap: wrap; align-items: center; gap: var(--space-2) var(--space-3); margin-bottom: var(--space-4); padding: var(--space-2) var(--space-3) var(--space-2) var(--space-4); border: 1px solid var(--border); border-radius: var(--radius-lg); background: var(--card); box-shadow: var(--shadow-pop); }
.sessions-picked { font-size: var(--text-sm); font-variant-numeric: tabular-nums; }
.sessions-selection-actions { display: flex; flex-wrap: wrap; align-items: center; gap: var(--space-2); margin-left: auto; }
@media (max-width: 720px) {
  .sessions-body { padding-top: var(--space-4); }
  .sessions-search { max-width: none; }
  .sessions-select-toggle { margin-left: 0; }
}
</style>
