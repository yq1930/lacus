<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, ref } from "vue"
import { RouterLink } from "vue-router"
import { useSettingsText } from "../../i18n/settings-general"
import { OWN_STYLE_PREFIX, readAuxiliaryModelSettings, readDefaultSelection, readExecShell, readModelPolicy, readOutputStyleSettings, readOwnOutputStylesSettings, readReplyLanguageSettings, readRevision, readSelectedModel, type AuxiliaryModelSettings, type DefaultSelection, type ExecShellView, type ModelPolicyView, type OutputStyleSettings, type OwnOutputStyle, type ReplyLanguageSettings } from "../../rpc/general-settings"
import { useConnectionStore } from "../../stores/connection"
import { useModelsStore } from "../../stores/models"
import { useSessionsStore } from "../../stores/sessions"
import UiSelect, { type UiSelectEntry, type UiSelectGroup, type UiSelectOption } from "../../components/UiSelect.vue"
import GeneralSettingsStatus from "./GeneralSettingsStatus.vue"
import { messageFrom, reloadSettingsOnReconnect } from "./context"
import { builtInStyles } from "./output-styles"

const s = useSettingsText()
const connection = useConnectionStore()
const models = useModelsStore()
const sessions = useSessionsStore()
const snapshot = ref<DefaultSelection>()
const policy = ref<ModelPolicyView>()
const memberModel = ref("agent")
const shell = ref<ExecShellView>()
const shellPath = ref("")
const auxiliary = ref<AuxiliaryModelSettings>()
const auxiliaryModel = ref("")
const reply = ref<ReplyLanguageSettings>()
const replyLanguage = ref("")
/** The languages replies can be set to, by interface locale code and in the interface's picker order, each named in itself. */
const REPLY_LANGUAGES = [["en", "English"], ["zh-CN", "简体中文"], ["ja", "日本語"], ["ko", "한국어"], ["zh-Hant", "繁體中文"], ["id", "Bahasa Indonesia"], ["de", "Deutsch"], ["fr", "Français"], ["es", "Español"], ["pt-BR", "Português (Brasil)"], ["pt-PT", "Português (Portugal)"]] as const
const style = ref<OutputStyleSettings>()
const outputStyle = ref("")
/** The built-in output styles, then the user's own from the Output styles page. */
const ownStyles = ref<OwnOutputStyle[]>()
const OUTPUT_STYLES = computed(() => builtInStyles(s))
const ownStyleOptions = computed(() => (ownStyles.value ?? []).map((style) => ({ value: `${OWN_STYLE_PREFIX}${style.name}`, name: style.name, note: style.description })))
/** The name of the user's own style the choice names but the list lacks, because it is gone or the list could not be read. */
const unlistedStyle = computed(() => outputStyle.value.startsWith(OWN_STYLE_PREFIX) && !ownStyleOptions.value.some((option) => option.value === outputStyle.value) ? outputStyle.value.slice(OWN_STYLE_PREFIX.length) : undefined)
/** The style the choice names when it is gone: replies then follow the default. */
const missingStyle = computed(() => ownStyles.value === undefined ? undefined : unlistedStyle.value)
/** What the chosen style changes, then when it applies; the space between the two sentences is the English text's own. */
const styleNote = computed(() => {
  const note = missingStyle.value !== undefined
    ? s(`The style “${missingStyle.value}” is gone, so replies follow the default style.`, `风格“${missingStyle.value}”已经不在了，回复按默认风格写。`)
    : [...OUTPUT_STYLES.value, ...ownStyleOptions.value].find((option) => option.value === outputStyle.value)?.note ?? ""
  // A description the user wrote may end without a full stop.
  const ended = note === "" || /[.!?。！？…]$/.test(note) ? note : `${note}${s('.', '。')}`
  return `${ended}${ended ? s(' ', '') : ''}${s('Applies to sessions started afterwards.', '对之后新开的会话生效。')}`
})
const loaded = ref(false)
const cwd = ref("")
const recentWorkspaces = computed(() => sessions.workspaces.slice(0, 5))
function pickWorkspace(next: string): void {
  cwd.value = next
  void load()
}
const loadedCwd = ref("")
const selected = ref("")
const loading = ref(false)
const writing = ref(false)
const busy = computed(() => loading.value || writing.value)
const error = ref("")
let loadSeq = 0
let mounted = true
const options = computed(() => models.providers?.flatMap((provider) => provider.models.map((model) => ({ key: JSON.stringify([provider.providerId, model.id]), providerId: provider.providerId, modelId: model.id, label: `${provider.name} / ${model.name}` }))) ?? [])
const modelGroups = computed<UiSelectGroup[]>(() => (models.providers ?? []).flatMap((provider) => {
  const models = provider.models.map((model) => ({ value: JSON.stringify([provider.providerId, model.id]), label: model.name }))
  return models.length === 0 ? [] : [{ label: provider.name, options: models }]
}))
const current = computed(() => snapshot.value ? JSON.stringify([snapshot.value.providerId, snapshot.value.modelId]) : "")
const currentAuxiliary = computed(() => auxiliary.value?.model ? JSON.stringify([auxiliary.value.model.providerId, auxiliary.value.model.modelId]) : "")
const currentPolicy = computed(() => policy.value?.policy.mode === "fixed" ? JSON.stringify([policy.value.policy.model.providerId, policy.value.policy.model.modelId]) : policy.value?.policy.mode ?? "agent")
const defaultModelOptions = computed<UiSelectEntry[]>(() => [
  { value: "", label: s('Automatic fallback', '自动回退'), disabled: true },
  ...(current.value && !options.value.some((option) => option.key === current.value)
    ? [{ value: current.value, label: `${snapshot.value?.providerId} / ${snapshot.value?.modelId} (${s('unavailable', '不可用')})`, disabled: true }]
    : []),
  ...modelGroups.value,
])
const replyLanguageOptions = computed<UiSelectOption[]>(() => [
  { value: "", label: s('Same as my messages', '跟随我的消息') },
  ...REPLY_LANGUAGES.map(([code, name]) => ({ value: code, label: name })),
])
const outputStyleOptions = computed<UiSelectEntry[]>(() => {
  const entries: UiSelectEntry[] = OUTPUT_STYLES.value.map((option) => ({ value: option.value, label: option.name }))
  if (ownStyleOptions.value.length > 0) entries.push({ label: s('Your styles', '你的风格'), options: ownStyleOptions.value.map((option) => ({ value: option.value, label: option.name })) })
  if (unlistedStyle.value !== undefined) entries.push({ value: outputStyle.value, label: missingStyle.value === undefined ? unlistedStyle.value : s('Style no longer there', '风格已不在'), disabled: true })
  return entries
})
const memberModelOptions = computed<UiSelectEntry[]>(() => [
  { value: "agent", label: s('Agent decides (profile / folder defaults)', '由代理决定（配置 / 文件夹默认值）') },
  { value: "inherit", label: s('Inherit requesting branch model', '继承请求分支的模型') },
  ...(currentPolicy.value !== 'agent' && currentPolicy.value !== 'inherit' && !options.value.some((option) => option.key === currentPolicy.value)
    ? [{ value: currentPolicy.value, label: s('Configured model unavailable', '已配置模型不可用'), disabled: true }]
    : []),
  ...modelGroups.value,
])
const auxiliaryModelOptions = computed<UiSelectEntry[]>(() => [
  { value: "", label: s('Same as the session', '跟随会话模型') },
  ...(currentAuxiliary.value && !options.value.some((option) => option.key === currentAuxiliary.value)
    ? [{ value: currentAuxiliary.value, label: `${auxiliary.value?.model?.providerId} / ${auxiliary.value?.model?.modelId} (${s('unavailable', '不可用')})`, disabled: true }]
    : []),
  ...modelGroups.value,
])
const shellPathOptions = computed<UiSelectOption[]>(() => {
  const choices = shell.value?.shells ?? []
  return [
    { value: "", label: s('Automatic detection', '自动检测') },
    ...(shellPath.value && !choices.some((choice) => choice.executablePath === shellPath.value)
      ? [{ value: shellPath.value, label: `${shellPath.value} (${s('unavailable', '不可用')})`, disabled: true }]
      : []),
    ...choices.map((choice) => ({ value: choice.executablePath, label: `${choice.name} — ${choice.executablePath}` })),
  ]
})
/** Shows what the server holds in every choice. */
function reset(): void {
  selected.value = current.value
  memberModel.value = currentPolicy.value
  auxiliaryModel.value = currentAuxiliary.value
  replyLanguage.value = reply.value?.language ?? ""
  outputStyle.value = style.value?.style ?? ""
  shellPath.value = shell.value?.executablePath ?? ""
}
async function load(): Promise<void> {
  if (writing.value) return
  const seq = ++loadSeq
  loading.value = true
  error.value = ""
  try {
    if (!connection.supports("provider.selection")) throw new Error(s('Default model selection is not available on this server.', '此服务器不支持默认模型选择。'))
    const path = cwd.value.trim()
    const [next, nextPolicy, nextShell, nextAuxiliary, nextReply, nextStyle, nextOwnStyles] = await Promise.all([connection.client.call("provider.selection", path ? { cwd: path } : {}, readDefaultSelection), connection.supports("collaboration.model_policy") ? connection.client.call("collaboration.model_policy", {}, readModelPolicy) : undefined, connection.supports("host.exec_shell.get") ? connection.client.call("host.exec_shell.get", {}, readExecShell) : undefined, connection.supports("settings.view") ? connection.client.call("settings.view", { source: "auxiliary-model", scope: "user" }, readAuxiliaryModelSettings).catch(() => undefined) : undefined, connection.supports("settings.view") ? connection.client.call("settings.view", { source: "reply-language", scope: "user" }, readReplyLanguageSettings).catch(() => undefined) : undefined, connection.supports("settings.view") ? connection.client.call("settings.view", { source: "output-style", scope: "user" }, readOutputStyleSettings).catch(() => undefined) : undefined, connection.supports("settings.view") ? connection.client.call("settings.view", { source: "output-styles", scope: "user" }, readOwnOutputStylesSettings).catch(() => undefined) : undefined, models.load()])
    if (!mounted || seq !== loadSeq) return
    snapshot.value = next
    policy.value = nextPolicy
    shell.value = nextShell
    auxiliary.value = nextAuxiliary
    reply.value = nextReply
    style.value = nextStyle
    ownStyles.value = nextOwnStyles?.styles
    loadedCwd.value = path
    reset()
    loaded.value = true
    if (models.error) error.value = models.error
  } catch (cause) { if (mounted && seq === loadSeq) error.value = messageFrom(cause) }
  finally { if (mounted && seq === loadSeq) loading.value = false }
}
/** Writes the choice just made, as a choice in settings applies when made; a failed write shows why and reloads what the server holds. */
async function apply(): Promise<void> {
  if (busy.value) return reset()
  ++loadSeq
  writing.value = true
  error.value = ""
  let failure = ""
  try {
    const target = options.value.find((option) => option.key === selected.value)
    if (selected.value !== current.value && target) {
      snapshot.value = await connection.client.call("provider.select", { ...(loadedCwd.value ? { cwd: loadedCwd.value } : {}), providerId: target.providerId, modelId: target.modelId, ...(snapshot.value ? { expectedVersion: snapshot.value.version } : {}) }, readSelectedModel)
    }
    if (policy.value && memberModel.value !== currentPolicy.value) {
      const fixed = options.value.find((option) => option.key === memberModel.value)
      const next = memberModel.value === "agent" || memberModel.value === "inherit" ? { mode: memberModel.value } as const : fixed ? { mode: "fixed", model: { providerId: fixed.providerId, modelId: fixed.modelId } } as const : undefined
      if (!next) throw new Error(s('Choose an available subagent model.', '请选择可用的子代理模型。'))
      const revision = await connection.client.call("collaboration.set_model_policy", { expectedRevision: policy.value.revision, policy: next }, readRevision)
      policy.value = { revision, policy: next }
    }
    if (auxiliary.value && auxiliaryModel.value !== currentAuxiliary.value) {
      const fixed = options.value.find((option) => option.key === auxiliaryModel.value)
      const document = fixed ? { model: { providerId: fixed.providerId, modelId: fixed.modelId } } : {}
      auxiliary.value = await connection.client.call("settings.edit", { source: "auxiliary-model", scope: "user", expectedRevision: auxiliary.value.revision, document, clear: [] }, readAuxiliaryModelSettings)
    }
    if (reply.value && replyLanguage.value !== reply.value.language) {
      reply.value = await connection.client.call("settings.edit", { source: "reply-language", scope: "user", expectedRevision: reply.value.revision, document: replyLanguage.value ? { language: replyLanguage.value } : {}, clear: [] }, readReplyLanguageSettings)
    }
    if (style.value && outputStyle.value !== style.value.style) {
      style.value = await connection.client.call("settings.edit", { source: "output-style", scope: "user", expectedRevision: style.value.revision, document: outputStyle.value ? { style: outputStyle.value } : {}, clear: [] }, readOutputStyleSettings)
    }
    if (shell.value && shellPath.value !== (shell.value.executablePath ?? "")) {
      shell.value = await connection.client.call("host.exec_shell.update", { expectedRevision: shell.value.revision, ...(shellPath.value ? { executablePath: shellPath.value } : {}) }, readExecShell)
    }
  } catch (cause) {
    if (!mounted) return
    failure = messageFrom(cause)
  }
  finally {
    if (!mounted) return
    writing.value = false
    reset()
  }
  if (!mounted || !failure) return
  // The write may have failed because the setting changed elsewhere, so show what is stored now.
  cwd.value = loadedCwd.value
  if (!mounted) return
  await load()
  if (!mounted) return
  error.value = failure
}
reloadSettingsOnReconnect(connection, load)
onMounted(load)
onBeforeUnmount(() => { mounted = false })
</script>

<template>
  <article class="settings-page">
    <header>
      <h2 data-route-heading tabindex="-1">{{ s('Agent defaults', 'Agent 默认设置') }}</h2>
      <p>{{ s('Choose the default model, reply language and output style for new sessions. Changes apply immediately.', '为新会话选择默认模型、回复语言和回复风格。更改立即生效。') }}</p>
    </header>
    <form class="settings-panel settings-scope" @submit.prevent="load">
      <label>
        <span>{{ s('Folder', '文件夹') }}</span>
        <input v-model="cwd" class="ui-field" data-size="md" :disabled="busy" placeholder="/path/to/folder" aria-describedby="agent-scope-note">
      </label>
      <button class="ui-button" type="submit" data-size="md" data-variant="secondary" :disabled="busy">{{ s('Load defaults', '加载默认设置') }}</button>
      <p id="agent-scope-note" class="ui-field-hint">{{ s('Leave blank to load the global default model.', '留空可加载全局默认模型。') }}</p>
      <div v-if="recentWorkspaces.length > 0 || cwd !== ''" class="agent-workspaces" role="group" :aria-label="s('Recent workspaces', '最近工作区')">
        <span class="agent-workspaces-label">{{ s('Recent workspaces', '最近工作区') }}</span>
        <button v-if="cwd !== ''" type="button" class="ui-chip" :aria-pressed="cwd === ''" :disabled="busy" @click="pickWorkspace('')">{{ s('Global', '全局') }}</button>
        <button v-for="workspace in recentWorkspaces" :key="workspace.cwd || 'scratch'" type="button" class="ui-chip" :aria-pressed="cwd === workspace.cwd" :title="workspace.cwd" :disabled="busy" @click="pickWorkspace(workspace.cwd)">{{ workspace.name }}</button>
      </div>
    </form>
    <GeneralSettingsStatus :busy="loading" :error="error" @reload="load" />
    <div v-if="loaded" class="settings-panel">
      <section class="settings-control-line" aria-labelledby="agent-default-model">
        <div class="settings-control-label">
          <h3 id="agent-default-model">{{ s('Default model', '默认模型') }}</h3>
          <p id="agent-model-scope">{{ loadedCwd ? s('Folder', '文件夹') : s('Global', '全局') }}<span v-if="loadedCwd"> · {{ loadedCwd }}</span></p>
          <p v-if="!options.length">{{ s('No selectable models. Configure a provider and its model limits first.', '没有可选模型。请先配置提供商和模型限制。') }}</p>
        </div>
        <UiSelect v-model="selected" :options="defaultModelOptions" size="md" searchable aria-labelledby="agent-default-model" aria-describedby="agent-model-scope" :disabled="busy || !connection.supports('provider.select')" @change="apply" />
      </section>
      <section v-if="reply" class="settings-control-line" aria-labelledby="agent-reply-language">
        <div class="settings-control-label">
          <h3 id="agent-reply-language">{{ s('Reply language', '回复语言') }}</h3>
          <p id="agent-reply-note">{{ s('Applies globally to sessions started afterwards, whatever language your messages, files or command output are in.', '全局应用于之后新开的会话，不管消息、文件或命令输出是什么语言。') }}</p>
        </div>
        <UiSelect v-model="replyLanguage" :options="replyLanguageOptions" size="md" aria-labelledby="agent-reply-language" aria-describedby="agent-reply-note" :disabled="busy || !connection.supports('settings.edit')" @change="apply" />
      </section>
      <section v-if="style" class="settings-control-line" aria-labelledby="agent-output-style">
        <div class="settings-control-label">
          <h3 id="agent-output-style">{{ s('Output style', '回复风格') }}</h3>
          <p id="agent-output-style-note">{{ styleNote }}{{ s(' ', '') }}<RouterLink class="ui-button" data-variant="link" to="/settings/styles">{{ s('Write your own', '自己写一种') }}</RouterLink></p>
        </div>
        <UiSelect v-model="outputStyle" :options="outputStyleOptions" size="md" aria-labelledby="agent-output-style" aria-describedby="agent-output-style-note" :disabled="busy || !connection.supports('settings.edit')" @change="apply" />
      </section>
      <section v-if="policy" class="settings-control-line" aria-labelledby="agent-subagent-policy">
        <div class="settings-control-label">
          <h3 id="agent-subagent-policy">{{ s('Subagent models', '子代理模型') }}</h3>
          <p id="agent-subagent-note">{{ s('Applies globally to new native Collaboration members, including named agents.', '全局应用于新建的原生协作成员，包括命名代理。') }}</p>
        </div>
        <UiSelect v-model="memberModel" :options="memberModelOptions" size="md" searchable aria-labelledby="agent-subagent-policy" aria-describedby="agent-subagent-note" :disabled="busy || !connection.supports('collaboration.set_model_policy')" @change="apply" />
      </section>
      <section v-if="auxiliary" class="settings-control-line" aria-labelledby="agent-auxiliary-model">
        <div class="settings-control-label">
          <h3 id="agent-auxiliary-model">{{ s('Auxiliary model', '辅助模型') }}</h3>
          <p id="agent-auxiliary-note">{{ s('Session titles and auto review.', '用于会话标题和自动审批。') }}</p>
        </div>
        <UiSelect v-model="auxiliaryModel" :options="auxiliaryModelOptions" size="md" searchable aria-labelledby="agent-auxiliary-model" aria-describedby="agent-auxiliary-note" :disabled="busy || !connection.supports('settings.edit')" @change="apply" />
      </section>
      <section v-if="shell" class="settings-control-line" aria-labelledby="agent-command-shell">
        <div class="settings-control-label">
          <h3 id="agent-command-shell">{{ s('Command shell', '命令 Shell') }}</h3>
          <p id="agent-shell-note">{{ s('Applies globally to newly launched commands.', '全局应用于此后启动的命令。') }}</p>
          <p v-if="shell.configError" class="ui-field-hint" data-tone="danger" role="alert">{{ shell.configError }}</p>
        </div>
        <UiSelect v-model="shellPath" :options="shellPathOptions" size="md" aria-labelledby="agent-command-shell" aria-describedby="agent-shell-note" :disabled="busy || !connection.supports('host.exec_shell.update')" @change="apply" />
      </section>
    </div>
  </article>
</template>

<style scoped>
.agent-workspaces { display: flex; flex-basis: 100%; flex-wrap: wrap; align-items: center; gap: var(--space-1); }
.agent-workspaces-label { margin-right: var(--space-1); color: var(--muted-foreground); font-size: var(--text-xs); }
</style>
