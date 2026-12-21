<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, ref, watch } from "vue"
import { useRoute } from "vue-router"
import { X } from "lucide-vue-next"
import ConfirmDialog from "../../components/ConfirmDialog.vue"
import UiSelect, { type UiSelectOption } from "../../components/UiSelect.vue"
import { useDialogImeGuard } from "../../components/dialog-ime"
import { useSettingsText } from "../../i18n/settings-general"
import { MEMORY_TYPES, readMemory, readMemoryList, readMemorySettings, type Memory, type MemoryEntry, type MemoryList, type MemorySettings, type MemoryType } from "../../rpc/general-settings"
import { readAck } from "../../rpc/read"
import { useConnectionStore } from "../../stores/connection"
import { useGitStore } from "../../stores/git"
import { useSessionsStore, workspaceName } from "../../stores/sessions"
import { useUiStore } from "../../stores/ui"
import GeneralSettingsStatus from "./GeneralSettingsStatus.vue"
import { bindSettingsDirty, messageFrom, reloadSettingsOnReconnect } from "./context"

type Scope = "user" | "project"
type Draft = Memory & { scope: Scope; type: MemoryType }

const s = useSettingsText()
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
let readGeneration = 0
const error = ref("")
const draft = ref<Draft>()
const original = ref("")
const dialogError = ref("")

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

/** The project of the Session last open, else the most recent one. */
function currentProject(): string {
  const last = ui.lastSessionId === undefined ? undefined : sessions.byId.get(ui.lastSessionId)
  if (last !== undefined && !sessions.isScratch(last.cwd)) return git.linkedMain(last.cwd) ?? last.cwd
  return projects.value[0]?.cwd ?? ""
}

function scopeOf(scope: Scope): Record<string, string> {
  return scope === "project" && cwd.value !== "" ? { scope, cwd: cwd.value } : { scope }
}

async function readList(): Promise<void> {
  const generation = ++readGeneration
  const target = cwd.value
  try {
    const found = await connection.client.call("memory.list", target === "" ? {} : { cwd: target }, readMemoryList)
    if (generation === readGeneration) list.value = found
  } catch (cause) {
    if (generation === readGeneration) throw cause
  }
}

async function load(): Promise<void> {
  if (busy.value) return
  busy.value = true
  error.value = ""
  try {
    if (!connection.supports("memory.list") || !connection.supports("settings.view")) throw new Error(s("This server has no memory.", "此服务器不支持记忆。"))
    if (!sessions.loaded) await sessions.refresh()
    if (cwd.value === "") cwd.value = requested ?? currentProject()
    const [next] = await Promise.all([connection.client.call("settings.view", { source: "memory", scope: "user" }, readMemorySettings), readList()])
    snapshot.value = next
  } catch (cause) { error.value = messageFrom(cause) }
  finally { busy.value = false }
}

async function run(action: () => Promise<void>): Promise<boolean> {
  if (busy.value) return false
  busy.value = true
  error.value = ""
  try {
    await action()
    return true
  } catch (cause) {
    error.value = messageFrom(cause)
    return false
  } finally { busy.value = false }
}

function toggle(): void {
  const current = snapshot.value
  if (!current) return
  void run(async () => {
    snapshot.value = await connection.client.call("settings.edit", { source: "memory", scope: "user", expectedRevision: current.revision, document: { ...current.document, enabled: !current.enabled }, clear: [] }, readMemorySettings)
  })
}

async function open(scope: Scope, entry: MemoryEntry): Promise<void> {
  await run(async () => {
    const memory = await connection.client.call("memory.read", { ...scopeOf(scope), name: entry.name }, readMemory)
    draft.value = { ...memory, scope, type: memory.type ?? (scope === "user" ? "user" : "project") }
    original.value = JSON.stringify(draft.value)
    dialogError.value = ""
    if (editor.value && !editor.value.open) editor.value.showModal()
  })
}

function finishEditing(): void {
  draft.value = undefined
  original.value = ""
  editor.value?.close()
}

async function closeEditor(): Promise<void> {
  if (busy.value) return
  if (dirty.value && await confirm.value?.open(s("Discard unsaved changes?", "放弃未保存的更改？"), { confirmLabel: s("Discard", "放弃") }) !== true) return
  finishEditing()
}

async function save(): Promise<void> {
  const current = draft.value
  if (!current || busy.value) return
  busy.value = true
  dialogError.value = ""
  try {
    await connection.client.call("memory.write", { ...scopeOf(current.scope), name: current.name, description: current.description, type: current.type, content: current.content }, readMemory)
    finishEditing()
    await readList()
  } catch (cause) { dialogError.value = messageFrom(cause) }
  finally { busy.value = false }
}

async function remove(scope: Scope, name: string): Promise<void> {
  if (await confirm.value?.open(s(`Delete the memory “${name}”?`, `删除记忆“${name}”？`), { confirmLabel: s("Delete", "删除"), detail: s("This cannot be undone.", "删除后无法恢复。") }) !== true) return
  const removed = await run(async () => {
    await connection.client.call("memory.delete", { ...scopeOf(scope), name }, readAck)
    await readList()
  })
  if (removed && draft.value?.name === name && draft.value.scope === scope) finishEditing()
}

async function clearAll(): Promise<void> {
  if (await confirm.value?.open(s("Clear all memories?", "清除全部记忆？"), { confirmLabel: s("Clear all", "全部清除"), detail: s("This deletes your user memories and the memories of every project, and cannot be undone.", "会删除用户记忆和所有项目的记忆，无法恢复。") }) !== true) return
  await run(async () => {
    await connection.client.call("memory.clear", {}, readAck)
    await readList()
  })
}

watch(cwd, (next, before) => {
  if (before !== "" && next !== before) {
    error.value = ""
    void readList().catch((cause) => { error.value = messageFrom(cause) })
  }
})
reloadSettingsOnReconnect(connection, load, dirty)
onMounted(() => void load())
onBeforeUnmount(() => {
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
      <button v-if="snapshot && list" type="button" class="ui-button memory-clear" data-size="md" data-variant="danger-ghost" :disabled="busy || !connection.supports('memory.clear')" @click="clearAll">{{ s('Clear all', '全部清除') }}</button>
    </header>
    <GeneralSettingsStatus :busy="busy" :error="error" @reload="load" />
    <template v-if="snapshot && list">
      <div class="settings-panel">
        <section class="settings-control-line" data-control="switch" aria-labelledby="memory-enabled">
          <div class="settings-control-label"><h3 id="memory-enabled">{{ s('Use memory', '启用记忆') }}</h3></div>
          <button type="button" role="switch" class="ui-switch" :aria-checked="snapshot.enabled" aria-labelledby="memory-enabled" :disabled="busy || !connection.supports('settings.edit')" @click="toggle" />
        </section>
      </div>

      <h3 class="settings-section-title">{{ s('User', '用户') }}</h3>
      <div class="settings-panel">
        <p v-if="list.user.length === 0" class="settings-empty" role="status">{{ s('None yet', '还没有') }}</p>
        <section v-for="entry in list.user" :key="entry.name" class="settings-item">
          <button type="button" class="settings-item-main memory-open" :disabled="busy" @click="open('user', entry)">
            <span class="settings-item-title">{{ entry.name }}<span v-if="entry.type" class="ui-badge">{{ s(...typeLabels[entry.type]) }}</span></span>
            <span v-if="entry.description" class="settings-item-desc">{{ entry.description }}</span>
          </button>
          <button type="button" class="ui-button" data-size="md" data-variant="ghost" :disabled="busy || !connection.supports('memory.delete')" @click="remove('user', entry.name)">{{ s('Delete', '删除') }}</button>
        </section>
      </div>

      <h3 class="settings-section-title memory-project-title">
        <span>{{ s('Project', '项目') }}</span>
        <UiSelect v-if="projects.length" v-model="cwd" :options="projectOptions" size="sm" :disabled="busy" :aria-label="s('Project', '项目')" :title="list.project?.root ?? cwd" />
      </h3>
      <div class="settings-panel">
        <p v-if="!list.project" class="settings-empty" role="status">{{ s('No project', '没有项目') }}</p>
        <p v-else-if="list.project.entries.length === 0" class="settings-empty" role="status">{{ s('None yet', '还没有') }}</p>
        <section v-for="entry in list.project?.entries ?? []" :key="entry.name" class="settings-item">
          <button type="button" class="settings-item-main memory-open" :disabled="busy" @click="open('project', entry)">
            <span class="settings-item-title">{{ entry.name }}<span v-if="entry.type" class="ui-badge">{{ s(...typeLabels[entry.type]) }}</span></span>
            <span v-if="entry.description" class="settings-item-desc">{{ entry.description }}</span>
          </button>
          <button type="button" class="ui-button" data-size="md" data-variant="ghost" :disabled="busy || !connection.supports('memory.delete')" @click="remove('project', entry.name)">{{ s('Delete', '删除') }}</button>
        </section>
      </div>

    </template>

    <dialog ref="editor" class="ui-dialog" data-size="lg" aria-labelledby="memory-editor-title" @cancel="ime.cancel($event, closeEditor)" @compositionstart="ime.onCompositionStart" @compositionend="ime.onCompositionEnd">
      <template v-if="draft">
        <header class="ui-dialog-header">
          <div>
            <h2 id="memory-editor-title" class="ui-dialog-title">{{ draft.name }}</h2>
            <p class="ui-dialog-description">{{ draft.scope === 'user' ? s('User', '用户') : list?.project?.root }}</p>
          </div>
          <button class="ui-icon-button ui-dialog-close" type="button" data-variant="close" data-size="sm" :aria-label="s('Close', '关闭')" :disabled="busy" @click="closeEditor"><X aria-hidden="true" /></button>
        </header>
        <form class="settings-form" @submit.prevent="save">
          <fieldset class="settings-fieldset" :disabled="busy">
            <label><span>{{ s('Description', '描述') }}</span><input v-model="draft.description" class="ui-field" data-size="md" maxlength="200" required></label>
            <label>
              <span>{{ s('Type', '类型') }}</span>
              <UiSelect :model-value="draft.type" :options="typeOptions" size="md" :aria-label="s('Type', '类型')" @update:model-value="draft.type = $event as MemoryType" />
            </label>
            <label><span>{{ s('Content', '内容') }}</span><textarea v-model="draft.content" class="ui-field memory-content" rows="12" spellcheck="false" required /></label>
          </fieldset>
          <p v-if="dialogError" class="ui-banner" data-tone="danger" role="alert">{{ dialogError }}</p>
          <footer class="ui-dialog-footer">
            <button type="button" class="ui-button memory-delete" data-variant="danger" :disabled="busy || !connection.supports('memory.delete')" @click="remove(draft.scope, draft.name)">{{ s('Delete', '删除') }}</button>
            <button type="button" class="ui-button" data-variant="secondary" :disabled="busy" @click="closeEditor">{{ s('Cancel', '取消') }}</button>
            <button type="submit" class="ui-button" data-variant="primary" :disabled="busy || !dirty || !connection.supports('memory.write')">{{ s('Save', '保存') }}</button>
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
.memory-delete { margin-right: auto; }
.memory-header { display: flex; flex-wrap: wrap; align-items: flex-start; justify-content: space-between; gap: var(--space-3); margin: calc(-1 * var(--space-3)) calc(-1 * var(--settings-page-pad-x)) var(--space-5); padding: var(--space-3) var(--settings-page-pad-x) var(--space-4); border-bottom: 1px solid var(--border); }
.memory-header-text { min-width: 0; flex: 1 1 260px; }
.memory-clear { flex: none; align-self: flex-start; }
</style>
