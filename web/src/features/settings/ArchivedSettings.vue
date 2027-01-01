<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, ref, watch } from "vue"
import { RouterLink } from "vue-router"
import { useI18n } from "vue-i18n"
import { Folder, ListChecks, Search, Trash2 } from "lucide-vue-next"
import ConfirmDialog from "../../components/ConfirmDialog.vue"
import { recentlyComposing } from "../../components/dialog-ime"
import UiSelect, { type UiSelectOption } from "../../components/UiSelect.vue"
import { useSettingsText } from "../../i18n/settings-general"
import { readSavedSessions, type SavedSessions } from "../../rpc/general-settings"
import type { SessionSummary } from "../../rpc/protocol"
import { useConnectionStore } from "../../stores/connection"
import { useSessionsStore, workspaceName } from "../../stores/sessions"
import { useComposerDrafts } from "../session/composer/composer-drafts"
import GeneralSettingsStatus from "./GeneralSettingsStatus.vue"
import { messageFrom, reloadSettingsOnReconnect } from "./context"

type ArchivedGroup = { key: string; name: string; sessions: SessionSummary[] }

const s = useSettingsText()
const { locale } = useI18n()
const connection = useConnectionStore()
const sessions = useSessionsStore()
const drafts = useComposerDrafts()
const confirm = ref<InstanceType<typeof ConfirmDialog>>()
const archiveSupported = computed(() => connection.supports("session.archive"))
const deleteSupported = computed(() => connection.supports("session.delete"))
const page = ref<SavedSessions>()
const query = ref("")
const searchInput = ref<HTMLInputElement>()
const project = ref("")
/** Every project seen in an unfiltered page, so the menu keeps its choices while one is selected. */
const projects = ref<string[]>([])
const loadedQuery = ref("")
const loadedProject = ref("")
const busy = ref(false)
const selecting = ref(false)
const selected = ref<string[]>([])
const lastToggledId = ref<string | null>(null)
/** A search that arrived while a search, a delete or an unarchive was running runs when it ends. */
let queued = false
let unmounted = false
let loadGeneration = 0
/** Ends what kept the page busy, then runs the search that waited on it. */
function settle(): void {
  busy.value = false
  if (queued && !unmounted) { queued = false; void load() }
}
const error = ref("")
const projectOptions = computed<UiSelectOption[]>(() => [
  { value: "", label: s("All folders", "所有文件夹") },
  ...projects.value.map((path) => ({ value: path, label: workspaceName(path) })),
])

async function load(more = false): Promise<void> {
  if (unmounted) return
  if (busy.value) { if (!more) queued = true; return }
  const request = ++loadGeneration
  busy.value = true
  error.value = ""
  try {
    const search = more ? loadedQuery.value : query.value.trim()
    const path = more ? loadedProject.value : project.value
    const result = await connection.client.call("session.catalog", { limit: 50, ...(archiveSupported.value ? { archived: true } : {}), ...(search ? { query: search } : {}), ...(path ? { cwd: path } : {}), ...(more && page.value?.nextCursor ? { cursor: page.value.nextCursor } : {}) }, readSavedSessions)
    if (unmounted || request !== loadGeneration) return
    page.value = { sessions: more ? [...(page.value?.sessions ?? []), ...result.sessions] : result.sessions, nextCursor: result.nextCursor }
    loadedQuery.value = search
    loadedProject.value = path
    if (!path) projects.value = [...new Set([...projects.value, ...result.sessions.map((session) => session.cwd).filter((cwd) => hasProject(cwd))])]
  } catch (cause) {
    if (!unmounted && request === loadGeneration) error.value = messageFrom(cause)
  }
  finally {
    if (!unmounted && request === loadGeneration) settle()
  }
}

function hasProject(cwd: string): boolean {
  return cwd !== "" && !sessions.isScratch(cwd)
}

/** Chats under their project, in the catalog's order; those without a folder share one group. */
const groups = computed<ArchivedGroup[]>(() => {
  const byKey = new Map<string, ArchivedGroup>()
  for (const session of page.value?.sessions ?? []) {
    const key = hasProject(session.cwd) ? session.cwd : ""
    let group = byKey.get(key)
    if (!group) byKey.set(key, group = { key, name: key === "" ? s("No folder", "无文件夹") : workspaceName(key), sessions: [] })
    group.sessions.push(session)
  }
  return [...byKey.values()]
})

const count = (chats: number) => page.value?.nextCursor
  ? s(`${chats}+ chats`, `${chats}+ 个聊天`)
  : s(`${chats} ${chats === 1 ? "chat" : "chats"}`, `${chats} 个聊天`)

function archivedAt(at: number): string {
  const date = new Date(at)
  const day = new Intl.DateTimeFormat(locale.value, { year: "numeric", month: "long", day: "numeric" }).format(date)
  const time = new Intl.DateTimeFormat(locale.value, { hour: "2-digit", minute: "2-digit", hour12: false }).format(date)
  return `${day}${locale.value.startsWith("zh") ? "，" : ", "}${time}`
}

/** The rows in the order shown; a running chat cannot be selected. */
const selectableSessions = computed<SessionSummary[]>(() => groups.value.flatMap((group) => group.sessions).filter((session) => !session.running))
const selectableIds = computed(() => selectableSessions.value.map((session) => session.sessionId))
const selectedSet = computed(() => new Set(selected.value))
const selectedIds = computed(() => selectableIds.value.filter((sessionId) => selectedSet.value.has(sessionId)))
const selectedCount = computed(() => selectedIds.value.length)
const allSelected = computed(() => selectableIds.value.length > 0 && selectableIds.value.every((sessionId) => selectedSet.value.has(sessionId)))

function groupSelectableIds(group: ArchivedGroup): string[] {
  return group.sessions.filter((session) => !session.running).map((session) => session.sessionId)
}
function isGroupSelected(group: ArchivedGroup): boolean {
  const ids = groupSelectableIds(group)
  return ids.length > 0 && ids.every((sessionId) => selectedSet.value.has(sessionId))
}
function isGroupIndeterminate(group: ArchivedGroup): boolean {
  const ids = groupSelectableIds(group)
  const picked = ids.filter((sessionId) => selectedSet.value.has(sessionId)).length
  return picked > 0 && picked < ids.length
}
function clearSelection(): void {
  selected.value = []
  lastToggledId.value = null
}
function selectAll(): void {
  selected.value = [...selectableIds.value]
  lastToggledId.value = selectableIds.value.at(-1) ?? null
}
function toggleSelectAll(): void {
  if (busy.value) return
  if (allSelected.value) clearSelection()
  else selectAll()
}
function toggleGroup(group: ArchivedGroup): void {
  if (busy.value) return
  const ids = groupSelectableIds(group)
  if (ids.length === 0) return
  if (ids.every((sessionId) => selectedSet.value.has(sessionId))) {
    selected.value = selected.value.filter((sessionId) => !ids.includes(sessionId))
  } else {
    selected.value = [...new Set([...selected.value, ...ids])]
  }
  lastToggledId.value = ids.at(-1) ?? null
}
function toggleSession(session: SessionSummary, event?: { shiftKey?: boolean }): void {
  if (busy.value || session.running) return
  const id = session.sessionId
  if (event?.shiftKey && lastToggledId.value !== null) {
    const ids = selectableIds.value
    const from = ids.indexOf(lastToggledId.value)
    const to = ids.indexOf(id)
    if (from !== -1 && to !== -1) {
      const [start, end] = from <= to ? [from, to] : [to, from]
      const range = ids.slice(start, end + 1)
      const on = !selectedSet.value.has(id)
      selected.value = on
        ? [...new Set([...selected.value, ...range])]
        : selected.value.filter((sessionId) => !range.includes(sessionId))
      lastToggledId.value = id
      return
    }
  }
  selected.value = selectedSet.value.has(id)
    ? selected.value.filter((sessionId) => sessionId !== id)
    : [...selected.value, id]
  lastToggledId.value = id
}
function onRowToggle(session: SessionSummary, event: MouseEvent): void {
  toggleSession(session, event)
}
function onRowClick(session: SessionSummary, event: MouseEvent): void {
  if (!selecting.value) return
  toggleSession(session, event)
}
function setSelecting(on: boolean): void {
  selecting.value = on
  clearSelection()
}

function isTextControl(element: unknown): boolean {
  if (element === null || typeof element !== "object") return false
  const node = element as { tagName?: unknown; type?: unknown; isContentEditable?: unknown; props?: { type?: unknown } }
  if (node.isContentEditable === true) return true
  const tag = typeof node.tagName === "string"
    ? node.tagName.toUpperCase()
    : typeof node.type === "string" && ["input", "textarea", "select"].includes(node.type.toLowerCase())
      ? node.type.toUpperCase()
      : ""
  if (tag === "TEXTAREA" || tag === "SELECT") return true
  if (tag !== "INPUT") return false
  const type = typeof node.props?.type === "string" ? node.props.type : node.type
  const normalized = typeof type === "string" ? type.toLowerCase() : "text"
  return !["checkbox", "radio", "button", "submit", "reset"].includes(normalized)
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

/** While selecting, Escape stops and ⌘A/Ctrl+A picks every loaded chat that can be deleted. */
function onKey(event: KeyboardEvent): void {
  if (!selecting.value || event.defaultPrevented || event.isComposing || event.keyCode === 229 || recentlyComposing()) return
  if (document.querySelector?.("dialog[open]") != null) return
  if (event.key === "Escape") {
    const search = searchInput.value
    const searchFocused = (search !== undefined && (document.activeElement === search || event.target === search))
      || isSearchField(document.activeElement) || isSearchField(event.target)
    if (searchFocused && query.value.trim() !== "") return
    event.preventDefault()
    setSelecting(false)
  } else if (event.key.toLowerCase() === "a" && (event.metaKey || event.ctrlKey) && !event.altKey && !isTextControl(event.target) && !isTextControl(document.activeElement)) {
    event.preventDefault()
    selectAll()
  }
}

async function remove(session: SessionSummary): Promise<void> {
  if (busy.value) return
  if (!await confirm.value?.open(s('Delete this chat permanently?', '永久删除这个聊天？'), { confirmLabel: s('Delete', '删除'), detail: s('Its whole history is deleted. This cannot be undone.', '它的全部历史都会删除，且无法撤销。') })) return
  if (unmounted || busy.value) return
  busy.value = true
  error.value = ""
  try {
    await sessions.remove(session.sessionId)
    if (unmounted) return
    if (page.value) page.value.sessions = page.value.sessions.filter((item) => item.sessionId !== session.sessionId)
    drafts.discardSession(session.sessionId)
  } catch (cause) { if (!unmounted) error.value = messageFrom(cause) }
  finally {
    if (!unmounted) settle()
  }
}
async function restore(session: SessionSummary): Promise<void> {
  if (busy.value || unmounted) return
  busy.value = true
  error.value = ""
  try {
    await sessions.setArchived(session.sessionId, false)
    if (unmounted) return
    if (page.value) page.value.sessions = page.value.sessions.filter((item) => item.sessionId !== session.sessionId)
  } catch (cause) { if (!unmounted) error.value = messageFrom(cause) }
  finally {
    if (!unmounted) settle()
  }
}
async function removeSelected(): Promise<void> {
  if (busy.value || selectedIds.value.length === 0 || !deleteSupported.value) return
  const ids = [...selectedIds.value]
  const count = ids.length
  if (!await confirm.value?.open(
    s(`Delete ${count} ${count === 1 ? "chat" : "chats"} permanently?`, `永久删除已选的 ${count} 个聊天？`),
    {
      confirmLabel: s(`Delete ${count} ${count === 1 ? "chat" : "chats"}`, `删除 ${count} 个聊天`),
      detail: s("Their whole history is deleted. This cannot be undone.", "它们的全部历史都会删除，且无法撤销。"),
    },
  )) return
  if (unmounted || busy.value) return
  busy.value = true
  error.value = ""
  try {
    const result = await sessions.removeEach(ids)
    if (unmounted) return
    const done = new Set(result.done)
    if (page.value) page.value.sessions = page.value.sessions.filter((item) => !done.has(item.sessionId))
    for (const sessionId of result.done) drafts.discardSession(sessionId)
    if (result.done.length > 0) selected.value = selected.value.filter((sessionId) => !done.has(sessionId))
    if (result.error !== undefined) error.value = result.error
    else if (selectedIds.value.length === 0) setSelecting(false)
    if (page.value && page.value.sessions.length === 0 && page.value.nextCursor !== undefined) queued = true
  } catch (cause) { if (!unmounted) error.value = messageFrom(cause) }
  finally {
    if (!unmounted) settle()
  }
}

let searchTimer: ReturnType<typeof setTimeout> | undefined
watch(query, () => {
  clearTimeout(searchTimer)
  searchTimer = setTimeout(() => { void load() }, 250)
})
watch(project, () => { void load() })
watch(selectableIds, (ids) => {
  const valid = new Set(ids)
  if (selected.value.some((sessionId) => !valid.has(sessionId))) selected.value = selected.value.filter((sessionId) => valid.has(sessionId))
  if (lastToggledId.value !== null && !valid.has(lastToggledId.value)) lastToggledId.value = null
})
watch(() => page.value?.sessions.length ?? 0, (length) => {
  if (length === 0 && selecting.value) setSelecting(false)
})
onBeforeUnmount(() => {
  unmounted = true
  ++loadGeneration
  queued = false
  clearTimeout(searchTimer)
  if (typeof window !== "undefined") window.removeEventListener("keydown", onKey)
})
reloadSettingsOnReconnect(connection, () => load())
onMounted(() => {
  void load()
  if (typeof window !== "undefined") window.addEventListener("keydown", onKey)
})
</script>

<template>
  <article class="settings-page archived-page">
    <ConfirmDialog ref="confirm" />
    <header>
      <h2 data-route-heading tabindex="-1">{{ archiveSupported ? s('Archived chats', '已归档的聊天') : s('Saved sessions', '已保存的会话') }}</h2>
      <p>{{ archiveSupported ? s('Find an archived chat and restore the ones you want to keep using.', '查找已归档的聊天，并恢复你想继续使用的聊天') : s('The sessions this server kept.', '此服务端保留的会话。') }}</p>
    </header>
    <div class="archived-sticky-bar settings-sticky-top">
      <div class="archived-toolbar">
        <div class="ui-field-wrap archived-search">
          <Search aria-hidden="true" />
          <input ref="searchInput" v-model="query" class="ui-field" data-size="md" type="search" :placeholder="s('Search archived chats', '搜索已归档的聊天')" :aria-label="s('Search archived chats', '搜索已归档的聊天')">
        </div>
        <div v-if="projects.length" class="ui-field-wrap archived-project">
          <Folder aria-hidden="true" />
          <UiSelect v-model="project" :options="projectOptions" size="md" :aria-label="s('Folder', '文件夹')" />
        </div>
        <button v-if="deleteSupported && (page?.sessions.length ?? 0) > 0" type="button" class="ui-button archived-batch-toggle" data-size="md" data-variant="secondary" :aria-pressed="selecting" :disabled="busy" @click="setSelecting(!selecting)">
          <ListChecks aria-hidden="true" />{{ selecting ? s('Done', '完成') : s('Batch delete', '批量删除') }}
        </button>
      </div>
      <div v-if="selecting" class="archived-selection" role="toolbar" :aria-label="s('Batch delete', '批量删除')">
        <label class="ui-choice archived-select-all">
          <input type="checkbox" class="ui-check" :checked="allSelected" :indeterminate="selectedCount > 0 && !allSelected" :disabled="busy || selectableIds.length === 0" @change="toggleSelectAll">
          <span>{{ s('Select all', '全选') }}</span>
        </label>
        <span class="archived-selected-count" aria-live="polite">{{ s(`${selectedCount} selected`, `已选 ${selectedCount} 项`) }}</span>
        <span class="archived-selection-actions">
          <button v-if="selectedCount > 0" type="button" class="ui-button" data-size="sm" data-variant="ghost" :disabled="busy" @click="clearSelection">{{ s('Clear', '取消选择') }}</button>
          <button type="button" class="ui-button" data-size="sm" data-variant="danger" :disabled="busy || selectedCount === 0 || !deleteSupported" @click="removeSelected"><Trash2 aria-hidden="true" />{{ selectedCount > 0 ? s(`Delete (${selectedCount})`, `删除 (${selectedCount})`) : s('Delete', '删除') }}</button>
          <button type="button" class="ui-button" data-size="sm" data-variant="secondary" :disabled="busy" @click="setSelecting(false)">{{ s('Done', '完成') }}</button>
        </span>
      </div>
    </div>
    <GeneralSettingsStatus :busy="busy" :error="error" @reload="load()" />
    <section v-for="group in groups" :key="group.key" class="archived-group" :aria-label="group.name">
      <header class="archived-group-head">
        <div class="archived-group-left">
          <input v-if="selecting" type="checkbox" class="ui-check" :checked="isGroupSelected(group)" :indeterminate="isGroupIndeterminate(group)" :disabled="busy || groupSelectableIds(group).length === 0" :aria-label="s(`Select all in ${group.name}`, `全选 ${group.name}`)" @change="toggleGroup(group)">
          <h3><Folder aria-hidden="true" /><span :title="group.key">{{ group.name }}</span></h3>
        </div>
        <span class="archived-count">{{ count(group.sessions.length) }}</span>
      </header>
      <ul class="archived-list">
        <li v-for="session in group.sessions" :key="session.sessionId" class="archived-row" :data-selected="(selecting && selectedSet.has(session.sessionId)) || undefined" :data-selecting="selecting || undefined" :data-locked="(selecting && session.running) || undefined" @click="onRowClick(session, $event)">
          <input v-if="selecting" type="checkbox" class="ui-check" :checked="selectedSet.has(session.sessionId)" :disabled="busy || session.running" :aria-label="session.title || session.preview || session.sessionId" @click.stop="onRowToggle(session, $event)">
          <div class="archived-row-body">
            <strong class="archived-title">{{ session.title || session.preview || session.sessionId }}</strong>
            <p class="archived-meta"><time :datetime="new Date(session.updatedAt).toISOString()">{{ archivedAt(session.updatedAt) }}</time><template v-if="session.running"> · {{ s('Running', '正在运行') }}</template></p>
          </div>
          <div v-if="!selecting" class="archived-actions">
            <button v-if="archiveSupported" class="ui-button" data-size="sm" data-variant="secondary" :disabled="busy" @click="restore(session)">{{ s('Unarchive', '取消归档') }}</button>
            <RouterLink v-else class="ui-button" data-size="sm" data-variant="secondary" :to="{ name: 'chat-session', params: { sessionId: session.sessionId } }">{{ s('Reopen', '重新打开') }}</RouterLink>
            <button class="ui-button" data-size="sm" data-variant="danger-ghost" :disabled="busy || session.running || !connection.supports('session.delete')" @click="remove(session)">{{ s('Delete', '删除') }}</button>
          </div>
        </li>
      </ul>
    </section>
    <p v-if="page && !page.sessions.length" role="status">{{ archiveSupported ? s('No matching archived chats.', '没有匹配的已归档聊天。') : s('No matching saved sessions.', '没有匹配的已保存会话。') }}</p>
    <button v-if="page?.nextCursor" class="ui-button" data-size="md" data-variant="secondary" :disabled="busy" @click="load(true)">{{ s('Load more', '加载更多') }}</button>
  </article>
</template>

<style scoped>
.archived-sticky-bar { display: grid; gap: var(--space-3); margin: calc(-1 * var(--space-2)) calc(-1 * var(--settings-page-pad-x)) var(--space-4); padding: var(--space-2) var(--settings-page-pad-x) var(--space-3); border-bottom: 1px solid var(--border); }
.archived-toolbar { display: flex; flex-wrap: wrap; align-items: center; gap: var(--space-3); }
.archived-search { flex: 1 1 16rem; max-width: 26rem; }
.archived-project { flex: none; }
.archived-project :deep(.ui-select) { width: auto; min-width: 10rem; }
.archived-project :deep(.ui-field) { padding-left: 36px; }
.archived-batch-toggle { margin-left: auto; }
.archived-batch-toggle[aria-pressed="true"] { border-color: var(--primary); color: var(--primary-ink); }
.archived-selection { display: flex; flex-wrap: wrap; align-items: center; gap: var(--space-2) var(--space-3); margin-bottom: 0; padding: var(--space-2) var(--space-3) var(--space-2) var(--space-4); border: 1px solid color-mix(in oklab, var(--primary) 28%, var(--border)); border-radius: var(--radius-lg); background: color-mix(in oklab, var(--primary) 6%, var(--card)); }
.archived-select-all { flex: none; gap: var(--space-2); font-size: var(--text-sm); white-space: nowrap; }
.archived-selected-count { color: var(--muted-foreground); font-size: var(--text-sm); font-variant-numeric: tabular-nums; }
.archived-selection-actions { display: flex; flex-wrap: wrap; align-items: center; gap: var(--space-2); margin-left: auto; }
.archived-group { margin-bottom: var(--space-6); }
.archived-group-head { display: flex; align-items: center; justify-content: space-between; padding-bottom: var(--space-2); border-bottom: 1px solid var(--border); }
.archived-group-left { display: flex; min-width: 0; flex: 1; align-items: center; gap: var(--space-2); }
.archived-group-head h3 { display: flex; min-width: 0; align-items: center; gap: var(--space-2); margin: 0; font-size: var(--text-md); font-weight: var(--weight-medium); }
.archived-group-head h3 svg { flex: none; width: 16px; height: 16px; color: var(--muted-foreground); }
.archived-count { flex: none; color: var(--muted-foreground); font-size: var(--text-sm); }
.archived-list { margin: 0; padding: 0; list-style: none; }
.archived-row { display: flex; align-items: center; justify-content: space-between; gap: var(--space-4); padding: var(--space-3) 0; border-bottom: 1px solid var(--border); }
.archived-row[data-selected] { background: color-mix(in oklab, var(--primary) 7%, transparent); }
.archived-row[data-selecting] { cursor: pointer; padding-inline: var(--space-2); margin-inline: calc(-1 * var(--space-2)); border-radius: var(--control-md-radius); user-select: none; transition: background-color var(--duration-hover) ease; }
.archived-row[data-selecting]:not([data-locked]):not([data-selected]):hover { background: var(--hover); }
.archived-row[data-selecting][data-locked] { cursor: not-allowed; }
.archived-row[data-locked] .archived-row-body { opacity: .55; }
.archived-row > .ui-check { flex: none; }
.archived-row-body { display: grid; min-width: 0; flex: 1; gap: var(--space-1); }
.archived-title { overflow: hidden; font-weight: var(--weight-medium); text-overflow: ellipsis; white-space: nowrap; }
.archived-meta { margin: 0; color: var(--muted-foreground); font-size: var(--text-sm); }
.archived-actions { display: flex; flex: none; gap: var(--space-2); }
.archived-actions .ui-button { border-radius: var(--radius-pill); }
.archived-actions .ui-button[data-variant="danger-ghost"] { background: var(--danger-soft); }
</style>
