<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, ref, watch } from "vue"
import { RouterLink } from "vue-router"
import { useI18n } from "vue-i18n"
import { Folder, Search } from "lucide-vue-next"
import ConfirmDialog from "../../components/ConfirmDialog.vue"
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
const page = ref<SavedSessions>()
const query = ref("")
const project = ref("")
/** Every project seen in an unfiltered page, so the menu keeps its choices while one is selected. */
const projects = ref<string[]>([])
const loadedQuery = ref("")
const loadedProject = ref("")
const busy = ref(false)
/** A search that arrived while a search, a delete or an unarchive was running runs when it ends. */
let queued = false
/** Ends what kept the page busy, then runs the search that waited on it. */
function settle(): void {
  busy.value = false
  if (queued) { queued = false; void load() }
}
const error = ref("")
const projectOptions = computed<UiSelectOption[]>(() => [
  { value: "", label: s("All folders", "所有文件夹") },
  ...projects.value.map((path) => ({ value: path, label: workspaceName(path) })),
])

async function load(more = false): Promise<void> {
  if (busy.value) { if (!more) queued = true; return }
  busy.value = true
  error.value = ""
  try {
    const search = more ? loadedQuery.value : query.value.trim()
    const path = more ? loadedProject.value : project.value
    const result = await connection.client.call("session.catalog", { limit: 50, ...(archiveSupported.value ? { archived: true } : {}), ...(search ? { query: search } : {}), ...(path ? { cwd: path } : {}), ...(more && page.value?.nextCursor ? { cursor: page.value.nextCursor } : {}) }, readSavedSessions)
    page.value = { sessions: more ? [...(page.value?.sessions ?? []), ...result.sessions] : result.sessions, nextCursor: result.nextCursor }
    loadedQuery.value = search
    loadedProject.value = path
    if (!path) projects.value = [...new Set([...projects.value, ...result.sessions.map((session) => session.cwd).filter((cwd) => hasProject(cwd))])]
  } catch (cause) { error.value = messageFrom(cause) }
  finally { settle() }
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

async function remove(session: SessionSummary): Promise<void> {
  if (busy.value || !await confirm.value?.open(s('Delete this chat permanently?', '永久删除这个聊天？'), { confirmLabel: s('Delete', '删除'), detail: s('Its whole history is deleted. This cannot be undone.', '它的全部历史都会删除，且无法撤销。') })) return
  busy.value = true
  error.value = ""
  try {
    await sessions.remove(session.sessionId)
    if (page.value) page.value.sessions = page.value.sessions.filter((item) => item.sessionId !== session.sessionId)
    drafts.discardSession(session.sessionId)
  } catch (cause) { error.value = messageFrom(cause) }
  finally { settle() }
}
async function restore(session: SessionSummary): Promise<void> {
  if (busy.value) return
  busy.value = true
  error.value = ""
  try {
    await sessions.setArchived(session.sessionId, false)
    if (page.value) page.value.sessions = page.value.sessions.filter((item) => item.sessionId !== session.sessionId)
  } catch (cause) { error.value = messageFrom(cause) }
  finally { settle() }
}

let searchTimer: ReturnType<typeof setTimeout> | undefined
watch(query, () => {
  clearTimeout(searchTimer)
  searchTimer = setTimeout(() => { void load() }, 250)
})
watch(project, () => { void load() })
onBeforeUnmount(() => clearTimeout(searchTimer))
reloadSettingsOnReconnect(connection, () => load())
onMounted(() => load())
</script>

<template>
  <article class="settings-page archived-page">
    <ConfirmDialog ref="confirm" />
    <header>
      <h2 data-route-heading tabindex="-1">{{ archiveSupported ? s('Archived chats', '已归档的聊天') : s('Saved sessions', '已保存的会话') }}</h2>
      <p>{{ archiveSupported ? s('Find an archived chat and restore the ones you want to keep using.', '查找已归档的聊天，并恢复你想继续使用的聊天') : s('The sessions this server kept.', '此服务端保留的会话。') }}</p>
    </header>
    <div class="archived-toolbar">
      <div class="ui-field-wrap archived-search">
        <Search aria-hidden="true" />
        <input v-model="query" class="ui-field" data-size="md" type="search" :placeholder="s('Search archived chats', '搜索已归档的聊天')" :aria-label="s('Search archived chats', '搜索已归档的聊天')">
      </div>
      <div v-if="projects.length" class="ui-field-wrap archived-project">
        <Folder aria-hidden="true" />
        <UiSelect v-model="project" :options="projectOptions" size="md" :aria-label="s('Folder', '文件夹')" />
      </div>
    </div>
    <GeneralSettingsStatus :busy="busy" :error="error" @reload="load()" />
    <section v-for="group in groups" :key="group.key" class="archived-group" :aria-label="group.name">
      <header class="archived-group-head">
        <h3><Folder aria-hidden="true" /><span :title="group.key">{{ group.name }}</span></h3>
        <span class="archived-count">{{ count(group.sessions.length) }}</span>
      </header>
      <ul class="archived-list">
        <li v-for="session in group.sessions" :key="session.sessionId" class="archived-row">
          <div class="archived-row-body">
            <strong class="archived-title">{{ session.title || session.preview || session.sessionId }}</strong>
            <p class="archived-meta"><time :datetime="new Date(session.updatedAt).toISOString()">{{ archivedAt(session.updatedAt) }}</time><template v-if="session.running"> · {{ s('Running', '正在运行') }}</template></p>
          </div>
          <div class="archived-actions">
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
.archived-toolbar { display: flex; flex-wrap: wrap; align-items: center; gap: var(--space-3); margin-bottom: var(--space-6); }
.archived-search { flex: 1 1 16rem; max-width: 26rem; }
.archived-project { flex: none; }
.archived-project :deep(.ui-select) { width: auto; min-width: 10rem; }
.archived-project :deep(.ui-field) { padding-left: 36px; }
.archived-group { margin-bottom: var(--space-6); }
.archived-group-head { display: flex; align-items: center; justify-content: space-between; padding-bottom: var(--space-2); border-bottom: 1px solid var(--border); }
.archived-group-head h3 { display: flex; min-width: 0; align-items: center; gap: var(--space-2); margin: 0; font-size: var(--text-md); font-weight: var(--weight-medium); }
.archived-group-head h3 svg { flex: none; width: 16px; height: 16px; color: var(--muted-foreground); }
.archived-count { flex: none; color: var(--muted-foreground); font-size: var(--text-sm); }
.archived-list { margin: 0; padding: 0; list-style: none; }
.archived-row { display: flex; align-items: center; justify-content: space-between; gap: var(--space-4); padding: var(--space-3) 0; border-bottom: 1px solid var(--border); }
.archived-row-body { display: grid; min-width: 0; gap: var(--space-1); }
.archived-title { overflow: hidden; font-weight: var(--weight-medium); text-overflow: ellipsis; white-space: nowrap; }
.archived-meta { margin: 0; color: var(--muted-foreground); font-size: var(--text-sm); }
.archived-actions { display: flex; flex: none; gap: var(--space-2); }
.archived-actions .ui-button { border-radius: var(--radius-pill); }
.archived-actions .ui-button[data-variant="danger-ghost"] { background: var(--danger-soft); }
</style>
