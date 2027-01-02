<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, ref, watch } from "vue"
import { useRoute } from "vue-router"
import { Plus, Search, X } from "lucide-vue-next"
import ChatMarkdown from "../../components/ChatMarkdown.vue"
import ConfirmDialog from "../../components/ConfirmDialog.vue"
import UiSelect, { type UiSelectOption } from "../../components/UiSelect.vue"
import { useDialogImeGuard } from "../../components/dialog-ime"
import { useSettingsText } from "../../i18n/settings-general"
import { MEMORY_TYPES, readMemory, readMemoryList, readMemorySettings, type Memory, type MemoryEntry, type MemoryList, type MemorySettings, type MemoryType } from "../../rpc/general-settings"
import { readAck } from "../../rpc/read"
import { useSecretMask } from "../../secret-mask"
import { useConnectionStore } from "../../stores/connection"
import { useGitStore } from "../../stores/git"
import { useSessionsStore, workspaceName } from "../../stores/sessions"
import { useUiStore } from "../../stores/ui"
import GeneralSettingsStatus from "./GeneralSettingsStatus.vue"
import { bindSettingsDirty, messageFrom, reloadSettingsOnReconnect } from "./context"

type Scope = "user" | "project"
type Draft = Memory & { scope: Scope; type: MemoryType; projectCwd?: string }

const NAME_MAX = 64
const DESCRIPTION_MAX = 200
const NAME_PATTERN = /^[a-z0-9]+(?:-[a-z0-9]+)*$/

const s = useSettingsText()
const shown = useSecretMask()
const ime = useDialogImeGuard()
const connection = useConnectionStore()
const sessions = useSessionsStore()
const git = useGitStore()
const ui = useUiStore()
const confirm = ref<InstanceType<typeof ConfirmDialog>>()
const editor = ref<HTMLDialogElement>()
const snapshot = ref<MemorySettings>()
const list = ref<MemoryList>()
const cwd = ref("")
const busy = ref(false)
const projectLoading = ref(false)
let mounted = true
let readGeneration = 0
const error = ref("")
const draft = ref<Draft>()
const original = ref("")
const dialogError = ref("")
const creating = ref(false)
const previewMode = ref(false)
const search = ref("")
const typeFilter = ref<MemoryType | "all">("all")

/** The folder `?cwd=` asks for, as New environment links to it: chosen first, and listed though no Session ran there yet. */
const query = useRoute().query
const requested = typeof query.cwd === "string" && query.cwd !== "" ? query.cwd : undefined
const projects = computed(() => {
  const known = sessions.folders.filter((workspace) => workspace.cwd !== "").map(({ cwd, name }) => ({ cwd, name }))
  return requested === undefined || known.some((project) => project.cwd === requested) ? known : [{ cwd: requested, name: workspaceName(requested) }, ...known]
})
const projectOptions = computed<UiSelectOption[]>(() => projects.value.map((project) => ({ value: project.cwd, label: project.name })))
const dirty = computed(() => draft.value !== undefined && JSON.stringify(draft.value) !== original.value)
bindSettingsDirty(dirty)

const typeLabels: Record<MemoryType, [string, string]> = {
  user: ["User", "用户"],
  feedback: ["Feedback", "反馈"],
  project: ["Project", "项目"],
  reference: ["Reference", "参考"],
}
const typeOptions = computed<UiSelectOption[]>(() => MEMORY_TYPES.map((type) => ({ value: type, label: s(...typeLabels[type]) })))

function entryType(entry: MemoryEntry, scope: Scope): MemoryType {
  return entry.type ?? (scope === "user" ? "user" : "project")
}

const allEntries = computed(() => [
  ...(list.value?.user ?? []).map((entry) => ({ entry, scope: "user" as const })),
  ...(list.value?.project?.entries ?? []).map((entry) => ({ entry, scope: "project" as const })),
])
const userCount = computed(() => list.value?.user.length ?? 0)
const projectCount = computed(() => list.value?.project?.entries.length ?? 0)
const filterQuery = computed(() => search.value.trim().toLocaleLowerCase())
function matchesFilter(entry: MemoryEntry, scope: Scope): boolean {
  const needle = filterQuery.value
  if (needle !== "" && !`${entry.name}\n${entry.description}`.toLocaleLowerCase().includes(needle)) return false
  return typeFilter.value === "all" || entryType(entry, scope) === typeFilter.value
}
const filteredUser = computed(() => (list.value?.user ?? []).filter((entry) => matchesFilter(entry, "user")))
const filteredProject = computed(() => (list.value?.project?.entries ?? []).filter((entry) => matchesFilter(entry, "project")))
const typeFilters = computed(() => [
  { value: "all" as const, label: s("All", "全部"), count: allEntries.value.length },
  ...MEMORY_TYPES.map((type) => ({ value: type, label: s(...typeLabels[type]), count: allEntries.value.filter(({ entry, scope }) => entryType(entry, scope) === type).length })),
])
const hasFilters = computed(() => filterQuery.value !== "" || typeFilter.value !== "all")
const filteredTotal = computed(() => filteredUser.value.length + filteredProject.value.length)
function clearFilters(): void {
  search.value = ""
  typeFilter.value = "all"
}
const slugHint = computed(() => s("Lowercase words joined by hyphens, e.g. prefers-pnpm.", "小写单词用连字符连接，例如 prefers-pnpm。"))
const draftName = computed(() => draft.value?.name.trim() ?? "")
const descriptionChars = computed(() => (draft.value === undefined ? 0 : [...draft.value.description].length))
const contentChars = computed(() => (draft.value === undefined ? 0 : [...draft.value.content].length))
const descriptionError = computed(() => descriptionChars.value > DESCRIPTION_MAX ? s(`Use at most ${DESCRIPTION_MAX} characters.`, `最多 ${DESCRIPTION_MAX} 个字符。`) : "")
const draftNameError = computed(() => {
  if (draft.value === undefined || !creating.value) return ""
  const name = draftName.value
  if (name === "") return s("Enter a memory name.", "请输入记忆名称。")
  if (name.length > NAME_MAX) return s(`Use at most ${NAME_MAX} characters.`, `最多 ${NAME_MAX} 个字符。`)
  if (name === "memory") return s("The name “memory” is reserved.", "名称“memory”已被占用。")
  if (!NAME_PATTERN.test(name)) return s("Use lowercase letters and digits joined by hyphens, like prefers-pnpm.", "请使用小写字母和数字，用连字符连接，例如 prefers-pnpm。")
  return ""
})
const duplicateName = computed(() => {
  if (draft.value === undefined || !creating.value || draftName.value === "") return false
  const name = draftName.value
  return draft.value.scope === "user"
    ? (list.value?.user ?? []).some((entry) => entry.name === name)
    : (list.value?.project?.entries ?? []).some((entry) => entry.name === name)
})
const nameValid = computed(() => !creating.value || (draftName.value !== "" && draftNameError.value === ""))

/** The project of the Session last open, else the most recent one. */
function currentProject(): string {
  const last = ui.lastSessionId === undefined ? undefined : sessions.byId.get(ui.lastSessionId)
  if (last !== undefined && !sessions.isScratch(last.cwd)) return git.linkedMain(last.cwd) ?? last.cwd
  return projects.value[0]?.cwd ?? ""
}

function scopeOf(scope: Scope, targetCwd?: string): Record<string, string> {
  const project = targetCwd ?? cwd.value
  return scope === "project" && project !== "" ? { scope, cwd: project } : { scope }
}

async function readList(): Promise<void> {
  const generation = ++readGeneration
  const target = cwd.value
  projectLoading.value = true
  try {
    const found = await connection.client.call("memory.list", target === "" ? {} : { cwd: target }, readMemoryList)
    if (mounted && generation === readGeneration) list.value = found
  } catch (cause) {
    if (mounted && generation === readGeneration) throw cause
  } finally {
    if (generation === readGeneration) projectLoading.value = false
  }
}

async function load(): Promise<void> {
  if (busy.value || !mounted) return
  busy.value = true
  error.value = ""
  try {
    if (!connection.supports("memory.list") || !connection.supports("settings.view")) throw new Error(s("This server has no memory.", "此服务器不支持记忆。"))
    if (!sessions.loaded) await sessions.refresh()
    if (!mounted) return
    if (cwd.value === "") cwd.value = requested ?? currentProject()
    const [next] = await Promise.all([connection.client.call("settings.view", { source: "memory", scope: "user" }, readMemorySettings), readList()])
    if (!mounted) return
    snapshot.value = next
  } catch (cause) { if (mounted) error.value = messageFrom(cause) }
  finally { if (mounted) busy.value = false }
}

async function run(action: () => Promise<void>): Promise<boolean> {
  if (busy.value || !mounted) return false
  busy.value = true
  error.value = ""
  try {
    await action()
    return true
  } catch (cause) {
    if (mounted) error.value = messageFrom(cause)
    return false
  } finally { if (mounted) busy.value = false }
}

function toggle(): void {
  const current = snapshot.value
  if (!current || busy.value) return
  void run(async () => {
    const next = await connection.client.call("settings.edit", { source: "memory", scope: "user", expectedRevision: current.revision, document: { ...current.document, enabled: !current.enabled }, clear: [] }, readMemorySettings)
    if (!mounted) return
    snapshot.value = next
  })
}

function showEditor(next: Draft): void {
  draft.value = next
  original.value = JSON.stringify(next)
  ime.composing.value = false
  dialogError.value = ""
  previewMode.value = false
  if (editor.value && !editor.value.open) editor.value.showModal()
}

async function open(scope: Scope, entry: MemoryEntry, targetCwd = cwd.value): Promise<void> {
  if (busy.value || projectLoading.value || !mounted) return
  const selectedCwd = targetCwd
  await run(async () => {
    const memory = await connection.client.call("memory.read", { ...scopeOf(scope, selectedCwd), name: entry.name }, readMemory)
    if (!mounted || cwd.value !== selectedCwd) return
    creating.value = false
    showEditor({ ...memory, scope, type: memory.type ?? (scope === "user" ? "user" : "project"), projectCwd: selectedCwd })
  })
}

function openNew(): void {
  if (busy.value || projectLoading.value || !mounted || !connection.supports("memory.write")) return
  if (draft.value !== undefined) return
  const scope: Scope = cwd.value !== "" ? "project" : "user"
  creating.value = true
  showEditor({
    name: "",
    description: "",
    type: scope === "user" ? "user" : "project",
    content: "",
    scope,
    projectCwd: cwd.value,
  })
}

function setDraftScope(scope: Scope): void {
  const current = draft.value
  if (current === undefined || busy.value || !creating.value) return
  if (scope === "project" && cwd.value === "") return
  const previous = current.scope
  current.scope = scope
  if (current.type === (previous === "user" ? "user" : "project")) current.type = scope === "user" ? "user" : "project"
  dialogError.value = ""
}

function onEditorClose(): void {
  draft.value = undefined
  original.value = ""
  creating.value = false
  previewMode.value = false
  dialogError.value = ""
  ime.composing.value = false
}

function finishEditing(): void {
  onEditorClose()
  editor.value?.close()
}

async function closeEditor(): Promise<void> {
  if (busy.value || !mounted) return
  if (dirty.value && await confirm.value?.open(s("Discard unsaved changes?", "放弃未保存的更改？"), { confirmLabel: s("Discard", "放弃") }) !== true) return
  if (!mounted) return
  finishEditing()
}

async function save(): Promise<void> {
  const current = draft.value
  if (!current || busy.value || !mounted) return
  if (creating.value && !nameValid.value) return
  if (descriptionError.value !== "") return
  const targetCwd = current.projectCwd ?? cwd.value
  const isNew = creating.value
  busy.value = true
  dialogError.value = ""
  try {
    if (current.description.trim() === "" || current.content.trim() === "") {
      dialogError.value = s("Description and content are required.", "描述和内容不能为空。")
      return
    }
    await connection.client.call("memory.write", {
      ...scopeOf(current.scope, targetCwd),
      name: isNew ? draftName.value : current.name,
      description: current.description,
      type: current.type,
      content: current.content,
    }, readMemory)
    if (!mounted) return
    if (cwd.value !== targetCwd) {
      finishEditing()
      return
    }
    finishEditing()
    try {
      await readList()
    } catch (cause) {
      if (mounted) error.value = messageFrom(cause)
    }
  } catch (cause) { if (mounted) dialogError.value = messageFrom(cause) }
  finally { if (mounted) busy.value = false }
}

async function remove(scope: Scope, name: string, targetCwd = cwd.value): Promise<void> {
  if (busy.value || projectLoading.value || !mounted) return
  if (await confirm.value?.open(s(`Delete the memory “${name}”?`, `删除记忆“${name}”？`), { confirmLabel: s("Delete", "删除"), detail: s("This cannot be undone.", "删除后无法恢复。") }) !== true) return
  if (!mounted || busy.value || projectLoading.value || cwd.value !== targetCwd) return
  const openDraft = draft.value
  const inDialog = openDraft !== undefined && openDraft.name === name && openDraft.scope === scope && (openDraft.projectCwd ?? cwd.value) === targetCwd
  busy.value = true
  if (inDialog) dialogError.value = ""
  else error.value = ""
  try {
    await connection.client.call("memory.delete", { ...scopeOf(scope, targetCwd), name }, readAck)
    if (!mounted) return
    if (inDialog) finishEditing()
    if (cwd.value !== targetCwd) return
    try {
      await readList()
    } catch (cause) {
      if (mounted) error.value = messageFrom(cause)
    }
  } catch (cause) {
    if (!mounted) return
    if (inDialog) dialogError.value = messageFrom(cause)
    else error.value = messageFrom(cause)
  } finally {
    if (mounted) busy.value = false
  }
}

async function clearAll(): Promise<void> {
  if (busy.value || projectLoading.value || !mounted) return
  const targetCwd = cwd.value
  if (await confirm.value?.open(s("Clear all memories?", "清除全部记忆？"), { confirmLabel: s("Clear all", "全部清除"), detail: s("This deletes your user memories and the memories of every project, and cannot be undone.", "会删除用户记忆和所有项目的记忆，无法恢复。") }) !== true) return
  if (!mounted || busy.value || projectLoading.value || cwd.value !== targetCwd) return
  await run(async () => {
    await connection.client.call("memory.clear", {}, readAck)
    if (!mounted || cwd.value !== targetCwd) return
    await readList()
  })
}

watch(cwd, (next, before) => {
  if (!mounted || busy.value || next === before) return
  error.value = ""
  void readList().catch((cause) => { if (mounted) error.value = messageFrom(cause) })
})
reloadSettingsOnReconnect(connection, load, dirty)
onMounted(() => void load())
onBeforeUnmount(() => {
  mounted = false
  ++readGeneration
  if (editor.value?.open === true) editor.value.close()
})
</script>

<template>
  <article class="settings-page">
    <ConfirmDialog ref="confirm" />
    <header class="settings-sticky-top memory-header">
      <div class="memory-header-text">
        <h2 data-route-heading tabindex="-1">{{ s('Memory', '记忆') }}</h2>
        <p>{{ s('The agent keeps what is worth knowing across sessions on this computer, and reads it when a session starts.', 'Agent 把跨会话有用的信息记在这台电脑上，新会话开始时读取。') }}</p>
      </div>
      <div class="memory-header-actions">
        <button v-if="snapshot && list" type="button" class="ui-button memory-clear" data-size="md" data-variant="danger-ghost" :disabled="busy || projectLoading || !connection.supports('memory.clear')" @click="clearAll">{{ s('Clear all', '全部清除') }}</button>
        <button type="button" class="ui-button memory-new" data-size="md" data-variant="primary" :disabled="busy || projectLoading || !list || !connection.supports('memory.write')" @click="openNew"><Plus aria-hidden="true" />{{ s('New memory', '新建记忆') }}</button>
      </div>
    </header>
    <GeneralSettingsStatus :busy="busy" :error="error" @reload="load" />
    <template v-if="snapshot && list">
      <div class="memory-kpis" role="group" :aria-label="s('Memory overview', '记忆概览')">
        <span class="memory-kpi"><span>{{ s('User memories', '用户记忆') }}</span><strong>{{ userCount }}</strong></span>
        <span class="memory-kpi"><span>{{ s('Project memories', '项目记忆') }}</span><strong>{{ projectCount }}</strong></span>
        <span class="ui-badge" data-size="sm" :data-tone="snapshot.enabled ? 'primary' : undefined">{{ snapshot.enabled ? s('Memory enabled', '记忆已启用') : s('Memory disabled', '记忆已停用') }}</span>
      </div>
      <div class="settings-panel">
        <section class="settings-control-line" data-control="switch" aria-labelledby="memory-enabled">
          <div class="settings-control-label"><h3 id="memory-enabled">{{ s('Use memory', '启用记忆') }}</h3></div>
          <button type="button" role="switch" class="ui-switch" :aria-checked="snapshot.enabled" aria-labelledby="memory-enabled" :disabled="busy || !connection.supports('settings.edit')" @click="toggle" />
        </section>
      </div>

      <div class="settings-list-toolbar memory-toolbar">
        <label class="ui-field-wrap">
          <Search aria-hidden="true" />
          <input v-model="search" class="ui-field" type="search" data-size="md" :placeholder="s('Search memories', '搜索记忆')" :aria-label="s('Search memories', '搜索记忆')">
        </label>
        <div class="memory-type-filters" role="group" :aria-label="s('Filter by type', '按类型筛选')">
          <button v-for="option in typeFilters" :key="option.value" type="button" class="ui-chip" :aria-pressed="typeFilter === option.value" @click="typeFilter = option.value">
            {{ option.label }}<span class="ui-badge" data-size="sm">{{ option.count }}</span>
          </button>
        </div>
      </div>

      <div v-if="hasFilters && filteredTotal === 0" class="settings-panel settings-empty memory-empty-state" role="status">
        <p>{{ s('No memories match your filters.', '没有匹配筛选条件的记忆。') }}</p>
        <button type="button" class="ui-button" data-variant="secondary" data-size="sm" @click="clearFilters">{{ s('Clear filters', '清除筛选') }}</button>
      </div>
      <template v-else>
        <h3 class="settings-section-title">{{ s('User', '用户') }}</h3>
        <div class="settings-panel">
          <p v-if="filteredUser.length === 0" class="settings-empty" role="status">{{ hasFilters ? s('No matching memories.', '没有匹配的记忆。') : s('None yet', '还没有') }}</p>
          <section v-for="entry in filteredUser" :key="entry.name" class="settings-item">
            <button type="button" class="settings-item-main memory-open" :disabled="busy || projectLoading" @click="open('user', entry, cwd)">
              <span class="settings-item-title">{{ entry.name }}<span v-if="entry.type" class="ui-badge">{{ s(...typeLabels[entry.type]) }}</span></span>
              <span v-if="entry.description" class="settings-item-desc">{{ shown(entry.description) }}</span>
            </button>
            <button type="button" class="ui-button" data-size="md" data-variant="ghost" :disabled="busy || projectLoading || !connection.supports('memory.delete')" @click="remove('user', entry.name, cwd)">{{ s('Delete', '删除') }}</button>
          </section>
        </div>

        <h3 class="settings-section-title memory-project-title">
          <span>{{ s('Project', '项目') }}</span>
          <UiSelect v-if="projects.length" v-model="cwd" :options="projectOptions" size="sm" :disabled="busy || projectLoading" :aria-label="s('Project', '项目')" :title="list.project?.root ?? cwd" />
        </h3>
        <div class="settings-panel">
          <p v-if="!list.project" class="settings-empty" role="status">{{ s('No project', '没有项目') }}</p>
          <p v-else-if="filteredProject.length === 0" class="settings-empty" role="status">{{ hasFilters ? s('No matching memories.', '没有匹配的记忆。') : s('None yet', '还没有') }}</p>
          <section v-for="entry in filteredProject" :key="entry.name" class="settings-item">
            <button type="button" class="settings-item-main memory-open" :disabled="busy || projectLoading" @click="open('project', entry, cwd)">
              <span class="settings-item-title">{{ entry.name }}<span v-if="entry.type" class="ui-badge">{{ s(...typeLabels[entry.type]) }}</span></span>
              <span v-if="entry.description" class="settings-item-desc">{{ shown(entry.description) }}</span>
            </button>
            <button type="button" class="ui-button" data-size="md" data-variant="ghost" :disabled="busy || projectLoading || !connection.supports('memory.delete')" @click="remove('project', entry.name, cwd)">{{ s('Delete', '删除') }}</button>
          </section>
        </div>
      </template>
    </template>

    <dialog ref="editor" class="ui-dialog" data-size="lg" aria-labelledby="memory-editor-title" @cancel="ime.cancel($event, closeEditor)" @close="onEditorClose" @compositionstart="ime.onCompositionStart" @compositionend="ime.onCompositionEnd" @focusout="ime.composing.value = false">
      <template v-if="draft">
        <header class="ui-dialog-header">
          <div>
            <h2 id="memory-editor-title" class="ui-dialog-title">{{ creating ? s('New memory', '新建记忆') : draft.name }}</h2>
            <p class="ui-dialog-description">{{ draft.scope === 'user' ? s('User', '用户') : (list?.project?.root ?? draft.projectCwd ?? cwd) }}</p>
          </div>
          <button class="ui-icon-button ui-dialog-close" type="button" data-variant="close" data-size="sm" :aria-label="s('Close', '关闭')" :disabled="busy" @click="closeEditor"><X aria-hidden="true" /></button>
        </header>
        <form class="settings-form memory-form" @keydown="ime.onFormKeydown" @submit.prevent="save">
          <div class="memory-scope-row">
            <span class="memory-scope-label">{{ s('Scope', '范围') }}</span>
            <div class="ui-segmented" role="radiogroup" :aria-label="s('Scope', '范围')">
              <button type="button" role="radio" :aria-checked="draft.scope === 'user'" :disabled="busy || !creating" @click="setDraftScope('user')">{{ s('User', '用户') }}</button>
              <button type="button" role="radio" :aria-checked="draft.scope === 'project'" :disabled="busy || !creating || cwd === ''" @click="setDraftScope('project')">{{ s('Project', '项目') }}</button>
            </div>
          </div>
          <fieldset class="settings-fieldset" :disabled="busy">
            <label>
              <span>{{ s('Name', '名称') }}</span>
              <input v-model="draft.name" class="ui-field memory-mono" data-size="md" maxlength="64" required :readonly="!creating" spellcheck="false" autocomplete="off" autocapitalize="off" :aria-invalid="draftNameError !== '' || duplicateName ? 'true' : undefined" aria-describedby="memory-name-hint">
              <small v-if="draftNameError" id="memory-name-hint" class="ui-field-hint" data-tone="danger">{{ draftNameError }}</small>
              <small v-else-if="duplicateName" id="memory-name-hint" class="ui-field-hint" data-tone="warning">{{ s('A memory with this name already exists here. Saving will replace it.', '此处已有同名记忆，保存会覆盖它。') }}</small>
              <small v-else id="memory-name-hint" class="ui-field-hint">{{ slugHint }}</small>
            </label>
            <label>
              <span class="memory-field-head"><span>{{ s('Description', '描述') }}</span><small class="memory-counter">{{ descriptionChars }}/{{ DESCRIPTION_MAX }}</small></span>
              <input v-model="draft.description" class="ui-field" data-size="md" required :aria-invalid="descriptionError ? 'true' : undefined" :aria-describedby="descriptionError ? 'memory-description-hint' : undefined">
              <small v-if="descriptionError" id="memory-description-hint" class="ui-field-hint" data-tone="danger">{{ descriptionError }}</small>
            </label>
            <label>
              <span>{{ s('Type', '类型') }}</span>
              <UiSelect :model-value="draft.type" :options="typeOptions" size="md" :disabled="busy" :aria-label="s('Type', '类型')" @update:model-value="draft.type = $event as MemoryType" />
            </label>
            <div class="memory-content-field">
              <div class="memory-content-head">
                <span>{{ s('Content', '内容') }}</span>
                <div class="ui-segmented memory-content-mode" role="group" :aria-label="s('Content view', '内容视图')">
                  <button type="button" :aria-pressed="!previewMode" @click="previewMode = false">{{ s('Write', '编写') }}</button>
                  <button type="button" :aria-pressed="previewMode" @click="previewMode = true">{{ s('Preview', '预览') }}</button>
                </div>
                <small class="memory-counter">{{ draft.content === '' ? 0 : draft.content.split('\n').length }} {{ s('lines', '行') }} · {{ contentChars }} {{ s('chars', '字符') }}</small>
              </div>
              <textarea v-if="!previewMode" v-model="draft.content" class="ui-field memory-content" rows="12" spellcheck="false" required />
              <div v-else class="memory-preview ui-field" role="region" :aria-label="s('Preview', '预览')">
                <ChatMarkdown v-if="draft.content.trim() !== ''" :content="draft.content" :final="true" :message-id="`memory-preview-${draft.name || 'new'}`" />
                <p v-else class="memory-preview-empty">{{ s('Nothing to preview yet.', '还没有可预览的内容。') }}</p>
              </div>
            </div>
          </fieldset>
          <p v-if="dialogError" class="ui-banner" data-tone="danger" role="alert">{{ dialogError }}</p>
          <footer class="ui-dialog-footer">
            <button v-if="!creating" type="button" class="ui-button memory-delete" data-variant="danger" :disabled="busy || projectLoading || !connection.supports('memory.delete')" @click="remove(draft.scope, draft.name, draft.projectCwd ?? cwd)">{{ s('Delete', '删除') }}</button>
            <button type="button" class="ui-button" data-variant="secondary" :disabled="busy" @click="closeEditor">{{ s('Cancel', '取消') }}</button>
            <button type="submit" class="ui-button" data-variant="primary" :disabled="busy || !dirty || !nameValid || descriptionError !== '' || !connection.supports('memory.write')">{{ s('Save', '保存') }}</button>
          </footer>
        </form>
      </template>
    </dialog>
  </article>
</template>

<style scoped>
.memory-open { padding: 0; border: 0; background: none; color: inherit; font: inherit; text-align: left; cursor: pointer; }
.memory-open:disabled { cursor: default; }
.memory-open:focus-visible { border-radius: var(--control-md-radius); box-shadow: var(--focus-ring); outline: none; }
.memory-project-title :deep(.ui-select) { width: auto; max-width: 60%; margin-left: auto; }
.memory-content { min-height: 240px; font-family: var(--font-mono); font-size: var(--text-sm); resize: vertical; }
.memory-preview { min-height: 240px; height: auto; overflow-y: auto; padding: var(--space-3); line-height: var(--leading-normal); animation: ui-reveal-in var(--duration-fast) var(--ease-out) both; }
.memory-preview-empty { margin: 0; color: var(--muted-foreground); font-size: var(--text-sm); }
.memory-delete { margin-right: auto; }
.memory-header { display: flex; flex-wrap: wrap; align-items: flex-start; justify-content: space-between; gap: var(--space-3); margin: calc(-1 * var(--space-3)) calc(-1 * var(--settings-page-pad-x)) var(--space-5); padding: var(--space-3) var(--settings-page-pad-x) var(--space-4); border-bottom: 1px solid var(--border); }
.memory-header-text { min-width: 0; flex: 1 1 260px; }
.memory-header-actions { display: flex; flex: none; flex-wrap: wrap; align-items: center; gap: var(--space-2); align-self: flex-start; }
.memory-clear, .memory-new { flex: none; }
.memory-form { margin-top: var(--space-4); }
.memory-scope-row { display: flex; flex-wrap: wrap; align-items: center; gap: var(--space-2); }
.memory-scope-label { color: var(--muted-foreground); font-size: var(--text-xs); font-weight: var(--weight-medium); }
.memory-mono { font-family: var(--font-mono); font-size: var(--text-sm); }
.memory-field-head { display: flex; align-items: baseline; justify-content: space-between; gap: var(--space-2); }
.memory-counter { color: var(--muted-foreground); font-family: var(--font-mono); font-size: var(--text-2xs); font-variant-numeric: tabular-nums; white-space: nowrap; }
.memory-content-field { display: grid; min-width: 0; gap: var(--space-2); }
.memory-content-head { display: flex; flex-wrap: wrap; align-items: center; gap: var(--space-2); font-size: var(--text-md); font-weight: var(--weight-medium); }
.memory-content-head > span:first-child { font-weight: var(--weight-medium); }
.memory-content-mode { height: var(--control-sm); padding: 2px; border-radius: var(--control-sm-radius); }
.memory-content-mode > button { height: 22px; padding: 0 var(--space-2); border-radius: var(--control-xs-radius); font-size: var(--text-xs); }
.memory-content-head .memory-counter { margin-left: auto; font-weight: var(--weight-regular); }
@media (prefers-reduced-motion: reduce) {
  .memory-preview { animation: none; }
}
</style>
