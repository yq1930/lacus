<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, ref } from "vue"
import { Plus, X } from "lucide-vue-next"
import ConfirmDialog from "../../components/ConfirmDialog.vue"
import UiSelect, { type UiSelectOption } from "../../components/UiSelect.vue"
import { useSettingsText } from "../../i18n/settings-general"
import { definedAgentsDocument, readAgentFiles, readDefinedAgentsSettings, readPluginAgents, type AgentFiles, type DefinedAgent, type DefinedAgentsSettings, type PluginAgent } from "../../rpc/general-settings"
import type { ModelId } from "../../rpc/protocol"
import { useConnectionStore } from "../../stores/connection"
import { useModelsStore } from "../../stores/models"
import GeneralSettingsStatus from "./GeneralSettingsStatus.vue"
import { bindSettingsDirty, messageFrom, reloadSettingsOnReconnect } from "./context"

/** All the tools a session has, the read-only ones, or the ones the user names. */
type ToolChoice = "all" | "read" | "named"
type Draft = { name: string; description: string; instructions: string; tools: ToolChoice; named: string; model: string }

const READ_TOOLS = ["read", "glob", "grep"]
const NAME_PATTERN = "[a-z0-9]+(-[a-z0-9]+)*"

const s = useSettingsText()
const connection = useConnectionStore()
const models = useModelsStore()
const confirm = ref<InstanceType<typeof ConfirmDialog>>()
const editor = ref<HTMLDialogElement>()
const snapshot = ref<DefinedAgentsSettings>()
const pluginAgents = ref<PluginAgent[]>([])
const fileAgents = ref<AgentFiles>()
const busy = ref(false)
const error = ref("")
const pluginError = ref("")
const fileError = ref("")
const draft = ref<Draft>()
/** The name of the agent the draft edits; "" while it makes a new one. */
const editing = ref("")
const original = ref("")
const dialogError = ref("")
const dirty = computed(() => draft.value !== undefined && JSON.stringify(draft.value) !== original.value)
bindSettingsDirty(dirty)
const writable = computed(() => connection.supports("settings.edit"))

const modelOptions = computed(() => models.providers?.flatMap((provider) => provider.models.map((model) => ({ key: modelKey({ providerId: provider.providerId, modelId: model.id }), label: `${provider.name} / ${model.name}` }))) ?? [])
const toolOptions = computed<UiSelectOption[]>(() => [
  { value: "all", label: s('All tools, as the session has', '全部工具，和会话一样') },
  { value: "read", label: s('Read-only: read, glob, grep', '只读：read、glob、grep') },
  { value: "named", label: s('Only the tools I name', '只用我指定的工具') },
])
const modelSelectOptions = computed<UiSelectOption[]>(() => [
  { value: "", label: s('As the subagent models setting decides', '按“子代理模型”设置') },
  ...(draft.value?.model && !modelOptions.value.some((option) => option.key === draft.value?.model)
    ? [{ value: draft.value.model, label: s('Configured model unavailable', '已配置模型不可用'), disabled: true }]
    : []),
  ...modelOptions.value.map((option) => ({ value: option.key, label: option.label })),
])

function modelKey(model: ModelId | undefined): string {
  return model ? JSON.stringify([model.providerId, model.modelId]) : ""
}
function modelLabel(model: ModelId): string {
  return modelOptions.value.find((option) => option.key === modelKey(model))?.label ?? `${model.providerId} / ${model.modelId} (${s("unavailable", "不可用")})`
}
function readOnly(tools: readonly string[]): boolean {
  return tools.length === READ_TOOLS.length && READ_TOOLS.every((tool) => tools.includes(tool))
}
function toolsLabel(tools: readonly string[]): string {
  return readOnly(tools) ? s("Read-only tools", "只读工具") : tools.join(", ")
}
function agentToolsLabel(tools: readonly string[] | undefined): string {
  return tools === undefined ? s("All tools", "全部工具") : tools.length === 0 ? s("None", "无") : toolsLabel(tools)
}
/** The tool names the user typed, once each, split at commas, spaces and Chinese list marks. */
function named(text: string): string[] {
  return [...new Set(text.split(/[\s,，、]+/).filter(Boolean))]
}

async function loadPluginAgents(): Promise<void> {
  if (!connection.supports("agents.plugins")) {
    pluginAgents.value = []
    pluginError.value = ""
    return
  }
  try {
    pluginAgents.value = await connection.client.call("agents.plugins", {}, readPluginAgents)
    pluginError.value = ""
  } catch (cause) { pluginError.value = messageFrom(cause) }
}

async function loadFileAgents(): Promise<void> {
  if (!connection.supports("agents.files")) {
    fileAgents.value = undefined
    fileError.value = ""
    return
  }
  try {
    fileAgents.value = await connection.client.call("agents.files", {}, readAgentFiles)
    fileError.value = ""
  } catch (cause) { fileError.value = messageFrom(cause) }
}

async function load(): Promise<void> {
  if (busy.value) return
  busy.value = true
  error.value = ""
  try {
    if (!connection.supports("settings.view")) throw new Error(s("This server has no subagents.", "此服务器不支持子代理。"))
    const [next] = await Promise.all([connection.client.call("settings.view", { source: "agents", scope: "user" }, readDefinedAgentsSettings), models.load(), loadPluginAgents(), loadFileAgents()])
    snapshot.value = next
    if (models.error) error.value = models.error
  } catch (cause) { error.value = messageFrom(cause) }
  finally { busy.value = false }
}

function open(agent?: DefinedAgent): void {
  const tools = agent?.tools
  draft.value = {
    name: agent?.name ?? "",
    description: agent?.description ?? "",
    instructions: agent?.instructions ?? "",
    tools: tools === undefined ? "all" : readOnly(tools) ? "read" : "named",
    named: tools === undefined || readOnly(tools) ? "" : tools.join(", "),
    model: modelKey(agent?.model),
  }
  editing.value = agent?.name ?? ""
  original.value = JSON.stringify(draft.value)
  dialogError.value = ""
  if (editor.value && !editor.value.open) editor.value.showModal()
}

function finishEditing(): void {
  draft.value = undefined
  editing.value = ""
  original.value = ""
  editor.value?.close()
}

async function closeEditor(): Promise<void> {
  if (busy.value) return
  if (dirty.value && await confirm.value?.open(s("Discard unsaved changes?", "放弃未保存的更改？"), { confirmLabel: s("Discard", "放弃") }) !== true) return
  finishEditing()
}

/** Stores the agents as given; the server checks them against the source's schema. */
async function write(agents: DefinedAgent[]): Promise<void> {
  const current = snapshot.value
  if (!current) return
  snapshot.value = await connection.client.call("settings.edit", { source: "agents", scope: "user", expectedRevision: current.revision, document: definedAgentsDocument(agents), clear: [] }, readDefinedAgentsSettings)
}

async function save(): Promise<void> {
  const current = draft.value
  if (!current || !snapshot.value || busy.value) return
  dialogError.value = ""
  const name = current.name.trim()
  if (name !== editing.value && snapshot.value.agents.some((agent) => agent.name === name)) {
    dialogError.value = s(`A subagent named “${name}” already exists.`, `已经有名为“${name}”的子代理。`)
    return
  }
  const tools = current.tools === "all" ? undefined : current.tools === "read" ? [...READ_TOOLS] : named(current.named)
  if (tools?.length === 0) {
    dialogError.value = s("Name at least one tool, or choose all tools.", "请至少填一个工具名，或选择全部工具。")
    return
  }
  const fixed = current.model === "" ? undefined : JSON.parse(current.model) as [string, string]
  const agent: DefinedAgent = { name, description: current.description.trim(), instructions: current.instructions.trim(), tools, model: fixed ? { providerId: fixed[0], modelId: fixed[1] } : undefined }
  const others = snapshot.value.agents.filter((existing) => existing.name !== editing.value)
  busy.value = true
  let failed = false
  try {
    await write([...others, agent])
    finishEditing()
  } catch (cause) {
    dialogError.value = messageFrom(cause)
    failed = true
  } finally { busy.value = false }
  // Reads the agents again once the page is free, so a later save starts from what is stored.
  if (failed) await load()
}

async function remove(name: string): Promise<void> {
  if (busy.value) return
  if (await confirm.value?.open(s(`Delete the subagent “${name}”?`, `删除子代理“${name}”？`), { confirmLabel: s("Delete", "删除"), detail: s("Members already working keep their instructions.", "已经在干活的成员不受影响。") }) !== true) return
  if (!snapshot.value || busy.value) return
  const rest = snapshot.value.agents.filter((agent) => agent.name !== name)
  busy.value = true
  error.value = ""
  let message = ""
  try {
    await write(rest)
    if (editing.value === name) finishEditing()
  } catch (cause) { message = messageFrom(cause) }
  finally { busy.value = false }
  if (!message) return
  // The read clears the page's error, so the failure is said after it unless the read failed too.
  await load()
  if (!error.value) error.value = message
}

reloadSettingsOnReconnect(connection, load, dirty)
onMounted(() => void load())
onBeforeUnmount(() => editor.value?.close())
</script>

<template>
  <article class="settings-page">
    <ConfirmDialog ref="confirm" />
    <header>
      <h2 data-route-heading tabindex="-1">{{ s('Subagents', '子代理') }}</h2>
      <p>{{ s('Define agents for particular kinds of work, each with its own instructions and, if you like, its own tools and model. The agent hands them the work their descriptions fit, or uses one when you name it.', '为特定工作定义子代理：写好它的说明，需要时限定工具和模型。Agent 会把符合描述的工作交给它们，你点名时也会用它。') }}</p>
    </header>
    <GeneralSettingsStatus :busy="busy" :error="error" @reload="load" />
    <template v-if="snapshot">
      <div class="settings-list-toolbar">
        <h3>{{ s('Your subagents', '你的子代理') }}</h3>
        <button class="ui-button" type="button" data-size="md" data-variant="primary" :disabled="busy || !writable" @click="open()"><Plus aria-hidden="true" />{{ s('New subagent', '新建子代理') }}</button>
      </div>
      <div class="settings-panel">
        <p v-if="snapshot.agents.length === 0" class="settings-empty" role="status">{{ s('No subagents yet. Make one for work you hand off often, such as reviewing code.', '还没有子代理。可以为常交出去的工作建一个，比如审查代码。') }}</p>
        <section v-for="agent in snapshot.agents" :key="agent.name" class="settings-item">
          <button type="button" class="settings-item-main subagent-open" :disabled="busy" @click="open(agent)">
            <span class="settings-item-title">{{ agent.name }}</span>
            <span class="settings-item-desc">{{ agent.description }}</span>
            <span v-if="agent.tools || agent.model" class="settings-item-meta subagent-meta">
              <span v-if="agent.tools">{{ s('Tools', '工具') }}: {{ toolsLabel(agent.tools) }}</span>
              <span v-if="agent.model">{{ s('Model', '模型') }}: {{ modelLabel(agent.model) }}</span>
            </span>
          </button>
          <button type="button" class="ui-button" data-size="md" data-variant="ghost" :disabled="busy || !writable" @click="remove(agent.name)">{{ s('Delete', '删除') }}</button>
        </section>
      </div>
    </template>
    <template v-if="fileError || (fileAgents && (fileAgents.agents.length > 0 || fileAgents.issues.length > 0))">
      <div class="settings-list-toolbar">
        <h3>{{ s('From ~/.claude/agents', '来自 ~/.claude/agents') }}</h3>
      </div>
      <p class="settings-item-meta subagent-source-note">
        {{ s('Agent files in your Claude Code folder, read as Claude Code reads them. To change one, edit its file; a subagent of yours with the same name is used instead. A project\'s .claude/agents adds subagents for the sessions in that folder.', '这些子代理来自 Claude Code 目录里的代理文件，按 Claude Code 的写法读取。要修改就直接改文件；和你自己的子代理同名时，用你自己的。项目里的 .claude/agents 会给该文件夹里的会话再加上子代理。') }}<template v-if="fileAgents && fileAgents.dir"> <code class="subagent-file-dir" :title="fileAgents.dir">{{ fileAgents.dir }}</code></template>
      </p>
      <p v-if="fileError" class="ui-banner" data-tone="danger" role="alert">{{ fileError }}</p>
      <div v-if="fileAgents && fileAgents.issues.length > 0" class="ui-banner subagent-file-issues" data-tone="warning" role="status">
        <p>{{ s('These files were not used:', '这些文件没有读进来：') }}</p>
        <ul>
          <li v-for="(issue, index) in fileAgents.issues" :key="index">{{ issue }}</li>
        </ul>
      </div>
      <div class="settings-panel">
        <section v-for="agent in fileAgents?.agents ?? []" :key="agent.name" class="settings-item">
          <div class="settings-item-main">
            <span class="settings-item-title">{{ agent.name }}</span>
            <span class="settings-item-desc subagent-plugin-desc" :title="agent.description">{{ agent.description }}</span>
            <span class="settings-item-meta">{{ s('Tools', '工具') }}: {{ agentToolsLabel(agent.tools) }}</span>
            <span v-if="snapshot?.agents.some((own) => own.name === agent.name)" class="settings-item-meta">{{ s('Not used: one of your subagents has this name', '不生效：你的子代理里有同名的') }}</span>
          </div>
        </section>
      </div>
    </template>
    <template v-if="pluginAgents.length > 0 || pluginError">
      <div class="settings-list-toolbar">
        <h3>{{ s('From plugins', '来自插件') }}</h3>
      </div>
      <p class="settings-item-meta subagent-source-note">{{ s('Plugins you installed bring these subagents. They work like yours; to stop using them, turn the plugin off on the Plugins page.', '这些子代理来自你安装的插件，用法和你自己的一样。不想用时，到“插件”页关掉对应插件。') }}</p>
      <p v-if="pluginError" class="ui-banner" data-tone="danger" role="alert">{{ pluginError }}</p>
      <div class="settings-panel">
        <section v-for="agent in pluginAgents" :key="agent.name" class="settings-item">
          <div class="settings-item-main">
            <span class="settings-item-title">{{ agent.name }}</span>
            <span class="settings-item-desc subagent-plugin-desc" :title="agent.description">{{ agent.description }}</span>
            <span class="settings-item-meta">{{ s('Tools', '工具') }}: {{ agentToolsLabel(agent.tools) }}</span>
          </div>
        </section>
      </div>
    </template>

    <dialog ref="editor" class="ui-dialog" data-size="lg" aria-labelledby="subagent-editor-title" @cancel.prevent="closeEditor">
      <template v-if="draft">
        <header class="ui-dialog-header">
          <div>
            <h2 id="subagent-editor-title" class="ui-dialog-title">{{ editing ? editing : s('New subagent', '新建子代理') }}</h2>
            <p class="ui-dialog-description">{{ s('Sessions started after you save know about it.', '保存后，之后新开的会话会自动知道它。') }}</p>
          </div>
          <button class="ui-icon-button ui-dialog-close" type="button" data-variant="close" data-size="sm" :aria-label="s('Close', '关闭')" :disabled="busy" @click="closeEditor"><X aria-hidden="true" /></button>
        </header>
        <form class="settings-form subagent-form" @submit.prevent="save">
          <fieldset class="settings-fieldset" :disabled="busy">
            <label>
              <span>{{ s('Name', '名称') }}</span>
              <input v-model="draft.name" class="ui-field" data-size="md" maxlength="64" :pattern="NAME_PATTERN" required spellcheck="false" autocomplete="off" placeholder="code-reviewer" aria-describedby="subagent-name-hint">
              <small id="subagent-name-hint" class="ui-field-hint">{{ s('Lowercase letters, digits and hyphens. Use it to name the subagent in a message.', '小写字母、数字和连字符。发消息时可以用它点名。') }}</small>
            </label>
            <label>
              <span>{{ s('When to use it', '什么时候用它') }}</span>
              <textarea v-model="draft.description" class="ui-field" rows="3" maxlength="600" required aria-describedby="subagent-description-hint" :placeholder="s('Reviews changed code for bugs and risky patterns. Use after code changes.', '审查改过的代码，找出缺陷和有风险的写法。改完代码后使用。')" />
              <small id="subagent-description-hint" class="ui-field-hint">{{ s('The agent decides from this what to hand over, so say what it is good at.', 'Agent 按这段话决定交给它什么，写清它擅长什么。') }}</small>
            </label>
            <label>
              <span>{{ s('Instructions', '说明') }}</span>
              <textarea v-model="draft.instructions" class="ui-field subagent-instructions" rows="10" maxlength="32000" required spellcheck="false" aria-describedby="subagent-instructions-hint" />
              <small id="subagent-instructions-hint" class="ui-field-hint">{{ s('Its system prompt: its role, how it works and what it reports back.', '它的系统提示：角色、做事方法和要交回什么。') }}</small>
            </label>
            <label>
              <span>{{ s('Tools', '工具') }}</span>
              <UiSelect :model-value="draft.tools" :options="toolOptions" size="md" @update:model-value="draft.tools = $event as ToolChoice" />
            </label>
            <label v-if="draft.tools === 'named'">
              <span>{{ s('Tool names', '工具名') }}</span>
              <input v-model="draft.named" class="ui-field" data-size="md" required spellcheck="false" autocomplete="off" placeholder="read, grep, exec" aria-describedby="subagent-tools-hint">
              <small id="subagent-tools-hint" class="ui-field-hint">{{ s('Separate them with commas, for example read, edit, exec. It can always message its team.', '用逗号分隔，例如 read、edit、exec。它总能给团队发消息。') }}</small>
            </label>
            <label>
              <span>{{ s('Model', '模型') }}</span>
              <UiSelect v-model="draft.model" :options="modelSelectOptions" size="md" searchable aria-describedby="subagent-model-hint" />
              <small id="subagent-model-hint" class="ui-field-hint">{{ s('A model chosen here applies while Agent defaults › Subagent models is “Agent decides”.', '选了模型时，“Agent 默认设置 › 子代理模型”为“由代理决定”才会用它。') }}</small>
            </label>
          </fieldset>
          <p v-if="dialogError" class="ui-banner" data-tone="danger" role="alert">{{ dialogError }}</p>
          <footer class="ui-dialog-footer">
            <button v-if="editing" type="button" class="ui-button subagent-delete" data-variant="danger" :disabled="busy || !writable" @click="remove(editing)">{{ s('Delete', '删除') }}</button>
            <button type="button" class="ui-button" data-variant="secondary" :disabled="busy" @click="closeEditor">{{ s('Cancel', '取消') }}</button>
            <button type="submit" class="ui-button" data-variant="primary" :disabled="busy || !dirty || !writable">{{ s('Save', '保存') }}</button>
          </footer>
        </form>
      </template>
    </dialog>
  </article>
</template>

<style scoped>
.subagent-open { padding: 0; border: 0; background: none; color: inherit; font: inherit; text-align: left; cursor: pointer; }
.subagent-open:disabled { cursor: default; }
.subagent-open:focus-visible { border-radius: var(--control-md-radius); box-shadow: var(--focus-ring); outline: none; }
.subagent-meta { display: flex; flex-wrap: wrap; column-gap: var(--space-3); }
.subagent-plugin-desc { display: -webkit-box; -webkit-line-clamp: 3; -webkit-box-orient: vertical; overflow: hidden; }
.subagent-file-dir { overflow-wrap: anywhere; }
.subagent-source-note { margin: calc(-1 * var(--space-2)) 0 var(--space-3); white-space: normal; overflow-wrap: anywhere; }
.subagent-source-note ~ .ui-banner { margin-bottom: var(--space-3); }
.subagent-file-issues { flex-direction: column; align-items: stretch; gap: var(--space-1); }
.subagent-file-issues ul { margin: 0; padding-left: var(--space-4); }
.subagent-file-issues li { overflow-wrap: anywhere; }
.subagent-instructions { min-height: 200px; font-family: var(--font-mono); font-size: var(--text-sm); resize: vertical; }
.subagent-delete { margin-right: auto; }
.subagent-form { margin-top: var(--space-4); }
</style>
