<script setup lang="ts">
import { computed, onBeforeUnmount, onDeactivated, onMounted, ref, watch } from "vue"
import { Check, Copy, Download, Plus, RefreshCw, Search, Trash2, X } from "lucide-vue-next"
import { copyText } from "../../clipboard"
import ConfirmDialog from "../../components/ConfirmDialog.vue"
import { useDialogImeGuard } from "../../components/dialog-ime"
import { useSettingsText } from "../../i18n/settings-general"
import {
  readPlugins, readSkillInstall, readSkillInstallations, readSkillPreview, readSkillSourceText, readSkills,
  type PluginEntry, type SkillEntry, type SkillInstallation, type SkillPreview, type SkillsView,
} from "../../rpc/general-settings"
import { RpcError } from "../../rpc/client"
import { readAck } from "../../rpc/read"
import { useConnectionStore } from "../../stores/connection"
import { useToastStore } from "../../stores/toast"
import GeneralSettingsStatus from "./GeneralSettingsStatus.vue"
import InstallSourceFields from "./InstallSourceFields.vue"
import PluginRow from "./PluginRow.vue"
import { bindSettingsDirty, messageFrom, reloadSettingsOnReconnect } from "./context"
import { clearSource, idParams, installSource, sourceEdited, sourceName, sourceParams } from "./install-source"
import { pluginActions } from "./plugin-actions"

const SOURCE_TIMEOUT_MS = 180_000

const s = useSettingsText()
const ime = useDialogImeGuard()
const connection = useConnectionStore()
const toast = useToastStore()
const confirm = ref<InstanceType<typeof ConfirmDialog>>()
const ask = async (text: string, options: { confirmLabel: string; detail: string; variant?: "danger" | "primary" }) => await confirm.value?.open(text, options) === true
const catalog = ref<SkillsView>()
const cwd = ref("")
const loadedCwd = ref("")
const search = ref("")
const stateFilter = ref<"all" | "enabled" | "issues">("all")
const busy = ref(false)
const error = ref("")
const packages = ref<PluginEntry[]>([])
const installations = ref<SkillInstallation[]>([])
const installationsError = ref("")
const installDialog = ref<HTMLDialogElement>()
/** `pick` previews a source without a manifest and installs the chosen skills; `package` installs a Lacus skill package as a plugin. */
const mode = ref<"pick" | "package">("pick")
const source = installSource()
const preview = ref<SkillPreview>()
const selection = ref<string[]>([])
const packageSource = installSource()
const dialogError = ref("")
const copiedSkill = ref<string>()
let copiedSkillTimer: ReturnType<typeof setTimeout> | undefined
let mounted = true
let previewSeq = 0
const dirty = computed(() => sourceEdited(source) || sourceEdited(packageSource) || selection.value.length > 0)
bindSettingsDirty(dirty)

const stateFilters = computed(() => {
  const entries = catalog.value?.entries ?? []
  return [
    { value: "all" as const, label: s("All", "全部"), count: entries.length },
    { value: "enabled" as const, label: s("Enabled", "已启用"), count: entries.filter((skill) => skill.enabled).length },
    { value: "issues" as const, label: s("Issues / shadowed", "异常或被覆盖"), count: entries.filter((skill) => skill.shadowedBy !== undefined).length },
  ]
})
const groups = computed(() => {
  const query = search.value.trim().toLocaleLowerCase()
  const shown = catalog.value?.entries.filter((skill) => {
    if ((stateFilter.value === "enabled" && !skill.enabled) || (stateFilter.value === "issues" && skill.shadowedBy === undefined)) return false
    return `${skill.name}\n${skill.description}\n${skill.filePath}`.toLocaleLowerCase().includes(query)
  }) ?? []
  return [
    { key: "user", label: s('Personal', '个人'), skills: shown.filter((skill) => skill.source === "user") },
    { key: "project", label: s('Project', '项目'), skills: shown.filter((skill) => skill.source === "project") },
    { key: "plugin", label: s('From plugins', '来自插件'), skills: shown.filter((skill) => skill.source.startsWith("plugin:")) },
  ].filter((group) => group.skills.length > 0)
})
function scope(): Record<string, unknown> { return loadedCwd.value ? { cwd: loadedCwd.value } : {} }
watch(source, () => { ++previewSeq; preview.value = undefined; selection.value = [] })

function clearCopiedSkill(): void {
  clearTimeout(copiedSkillTimer)
  copiedSkillTimer = undefined
  copiedSkill.value = undefined
}

async function copySkill(skill: SkillEntry): Promise<void> {
  try {
    await copyText(`/${skill.name}`)
    if (!mounted) return
    copiedSkill.value = skill.id
    clearTimeout(copiedSkillTimer)
    copiedSkillTimer = setTimeout(() => { copiedSkill.value = undefined }, 1500)
    toast.push({ tone: "success", title: s(`Copied /${skill.name}`, `已复制 /${skill.name}`) })
  } catch {
    if (mounted) toast.push({ tone: "danger", title: s("Clipboard access failed.", "复制失败。") })
  }
}

async function loadInstallations(): Promise<void> {
  if (!mounted || !connection.supports("skills.installations")) return
  try {
    const next = await connection.client.call("skills.installations", {}, readSkillInstallations)
    if (!mounted) return
    installations.value = next
    installationsError.value = ""
  } catch (cause) { if (mounted) installationsError.value = messageFrom(cause) }
}
async function readPackages(): Promise<void> {
  if (!mounted) return
  if (connection.supports("plugin.list")) {
    const result = await connection.client.call("plugin.list", {}, readPlugins)
    if (!mounted) return
    packages.value = result.filter((plugin) => plugin.candidates.some((candidate) => candidate.kinds.includes("skills")))
  }
}
async function readCatalog(): Promise<void> {
  if (!mounted) return
  const next = await connection.client.call("skills.catalog", scope(), readSkills)
  if (!mounted) return
  catalog.value = next
}
async function act(work: () => Promise<void>): Promise<void> {
  busy.value = true
  error.value = ""
  try { await work() } catch (cause) { if (mounted) error.value = messageFrom(cause) } finally { if (mounted) busy.value = false }
}
async function load(refresh = false): Promise<void> {
  if (busy.value || !mounted) return
  await act(async () => {
    if (!connection.supports("skills.catalog")) throw new Error(s('Skills management is not available on this server.', '此服务器不支持技能管理。'))
    const nextCwd = cwd.value.trim()
    const params = nextCwd ? { cwd: nextCwd } : {}
    if (refresh) await connection.client.call("skills.refresh", params, readAck)
    if (!mounted) return
    const next = await connection.client.call("skills.catalog", params, readSkills)
    if (!mounted) return
    catalog.value = next
    loadedCwd.value = nextCwd
    await readPackages()
    if (!mounted) return
    await loadInstallations()
  })
}
async function toggle(skill: SkillEntry): Promise<void> {
  if (busy.value || !mounted) return
  await act(async () => {
    await connection.client.call("skills.set_enabled", { ...scope(), id: skill.id, enabled: !skill.enabled }, readAck)
    if (!mounted) return
    await readCatalog()
  })
}
async function update(id: string): Promise<void> {
  if (busy.value || !mounted) return
  if (!await ask(s(`Update ${id}?`, `更新「${id}」？`), { confirmLabel: s('Update', '更新'), detail: s('Its source is read again and the installed files are replaced.', '会重新读取它的来源，并替换已安装的文件。') })) return
  if (!mounted || busy.value) return
  await act(async () => {
    const result = await connection.client.call("skills.update", { id }, readSkillInstall, SOURCE_TIMEOUT_MS)
    if (!mounted) return
    toast.push(result.previous?.revision === result.installation.revision
      ? { tone: "info", title: s(`${id} is up to date`, `${id} 已是最新`) }
      : { tone: "success", title: s(`Updated ${id}`, `已更新 ${id}`), description: result.installation.revision.slice(0, 16) })
    await readCatalog()
    if (!mounted) return
    await loadInstallations()
  })
}
async function remove(id: string): Promise<void> {
  if (busy.value || !mounted) return
  if (!await ask(s(`Remove ${id}?`, `移除「${id}」？`), { confirmLabel: s('Remove', '移除'), detail: s('The skills it installed are deleted. Its source is not.', '会删除它安装的技能，来源本身不会删除。') })) return
  if (!mounted || busy.value) return
  await act(async () => {
    await connection.client.call("skills.remove", { id }, readAck, SOURCE_TIMEOUT_MS)
    if (!mounted) return
    toast.push({ tone: "success", title: s(`Removed ${id}`, `已移除 ${id}`) })
    await readCatalog()
    if (!mounted) return
    await loadInstallations()
  })
}
async function runPackage(method: string, params: Record<string, unknown>): Promise<void> {
  if (busy.value || !mounted) return
  await act(async () => {
    await connection.client.call(method, params, readAck, SOURCE_TIMEOUT_MS)
    if (!mounted) return
    await readPackages()
    if (!mounted) return
    await connection.client.call("skills.refresh", scope(), readAck)
    if (!mounted) return
    await readCatalog()
  })
}
const packageActions = pluginActions(s, ask, runPackage)

function resetInstall(): void {
  ++previewSeq
  clearSource(source)
  clearSource(packageSource)
  preview.value = undefined
  selection.value = []
  dialogError.value = ""
}
function openInstall(): void {
  if (!busy.value) resetInstall()
  if (!connection.supports("skills.preview")) mode.value = "package"
  ime.composing.value = false
  dialogError.value = ""
  if (installDialog.value && !installDialog.value.open) installDialog.value.showModal()
}
function onInstallClose(): void {
  ime.composing.value = false
  if (!busy.value) resetInstall()
}
function closeInstall(): void {
  if (busy.value) return
  installDialog.value?.close()
}
/** Closes the dialog after an installation and reads what it changed. */
async function installed(refresh: () => Promise<void>): Promise<void> {
  if (!mounted) return
  busy.value = false
  installDialog.value?.close()
  resetInstall()
  if (!mounted) return
  await act(refresh)
}
async function loadPreview(): Promise<void> {
  if (busy.value || !mounted || !source.location.trim() || !connection.supports("skills.preview")) return
  const seq = ++previewSeq
  busy.value = true
  dialogError.value = ""
  try {
    const next = await connection.client.call("skills.preview", { ...scope(), source: sourceParams(source), ...idParams(source) }, readSkillPreview, SOURCE_TIMEOUT_MS)
    if (!mounted || seq !== previewSeq) return
    preview.value = next
    const conflicted = new Set(next.conflicts.map((conflict) => conflict.path))
    selection.value = next.skills.filter((skill) => !conflicted.has(skill.path)).map((skill) => skill.path)
  } catch (cause) {
    if (mounted && seq === previewSeq) { preview.value = undefined; selection.value = []; dialogError.value = messageFrom(cause) }
  }
  finally { if (mounted && seq === previewSeq) busy.value = false }
}
function toggleSelection(path: string): void {
  selection.value = selection.value.includes(path) ? selection.value.filter((value) => value !== path) : [...selection.value, path]
}
async function install(overwrite: boolean): Promise<void> {
  const picked = preview.value
  if (busy.value || !mounted || !picked || !selection.value.length) return
  if (overwrite) {
    if (!await ask(s('Replace the skills this installation installed?', '替换这次安装已有的技能？'), { confirmLabel: s('Replace', '替换'), detail: s('Files it no longer selects are deleted; the source is not affected.', '不再选中的文件会被删除，来源本身不受影响。') })) return
    if (!mounted || busy.value || preview.value !== picked || selection.value.length === 0) return
  }
  busy.value = true
  dialogError.value = ""
  try {
    const skills = picked.skills.filter((skill) => selection.value.includes(skill.path)).map((skill) => ({ path: skill.path, revision: skill.revision }))
    const result = await connection.client.call("skills.install", { source: sourceParams(source), ...idParams(source), skills, overwrite }, readSkillInstall, SOURCE_TIMEOUT_MS)
    if (!mounted) return
    toast.push({ tone: "success", title: s(`Installed ${result.installation.skills.length} skill(s)`, `已安装 ${result.installation.skills.length} 个技能`), description: result.installation.id })
  } catch (cause) {
    if (!mounted) return
    busy.value = false
    if (!overwrite && cause instanceof RpcError && cause.appError === "skills_install_exists") return install(true)
    dialogError.value = messageFrom(cause)
    return
  }
  if (!mounted) return
  await installed(async () => {
    await readCatalog()
    if (!mounted) return
    await readPackages()
    if (!mounted) return
    await loadInstallations()
  })
}
async function installPackage(): Promise<void> {
  if (busy.value || !mounted || !packageSource.location.trim()) return
  busy.value = true
  dialogError.value = ""
  try {
    await connection.client.call("plugin.install", { source: sourceParams(packageSource), ...idParams(packageSource), enable: false }, readAck, SOURCE_TIMEOUT_MS)
    if (!mounted) return
    toast.push({ tone: "success", title: s('Skill package installed', '技能包已安装'), description: sourceName(packageSource) })
  } catch (cause) {
    if (!mounted) return
    dialogError.value = messageFrom(cause)
    busy.value = false
    return
  }
  if (!mounted) return
  await installed(async () => {
    await readPackages()
    if (!mounted) return
    await connection.client.call("skills.refresh", scope(), readAck)
    if (!mounted) return
    await readCatalog()
  })
}
reloadSettingsOnReconnect(connection, () => load(), dirty)
onMounted(() => load())
onDeactivated(clearCopiedSkill)
onBeforeUnmount(() => {
  mounted = false
  ++previewSeq
  clearCopiedSkill()
  installDialog.value?.close()
})
</script>

<template>
  <article class="settings-page">
    <ConfirmDialog ref="confirm" />
    <header>
      <h2 data-route-heading tabindex="-1">{{ s('Skills', '技能') }}</h2>
      <p>{{ s('Choose the skills the agent may use.', '选择 Agent 可以使用的技能。') }}</p>
    </header>
    <form class="settings-panel settings-scope" @keydown="ime.onFormKeydown" @compositionstart="ime.onCompositionStart" @compositionend="ime.onCompositionEnd" @focusout="ime.composing.value = false" @submit.prevent="load()">
      <label>
        <span>{{ s('Project folder (optional)', '项目文件夹（可选）') }}</span>
        <input v-model="cwd" class="ui-field" data-size="md" :disabled="busy" placeholder="/path/to/project" :aria-describedby="catalog ? 'skills-loaded-scope' : undefined">
      </label>
      <button class="ui-button" type="submit" data-size="md" data-variant="secondary" :disabled="busy">{{ s('Load', '加载') }}</button>
      <p v-if="catalog" id="skills-loaded-scope" class="ui-field-hint">{{ loadedCwd ? s('Project scope', '项目范围') : s('User scope', '用户范围') }}<span v-if="loadedCwd"> · {{ loadedCwd }}</span></p>
    </form>
    <GeneralSettingsStatus :busy="busy" :error="error" @reload="load()" />
    <div class="settings-list-toolbar">
      <label class="ui-field-wrap">
        <Search aria-hidden="true" />
        <input v-model="search" class="ui-field" type="search" data-size="md" :placeholder="s('Search skills', '搜索技能')" :aria-label="s('Search skills', '搜索技能')">
      </label>
      <div class="ui-segmented settings-state-filter" role="group" :aria-label="s('Filter by state', '按状态筛选')">
        <button v-for="filter in stateFilters" :key="filter.value" type="button" :aria-pressed="stateFilter === filter.value" @click="stateFilter = filter.value">
          {{ filter.label }}<span class="ui-badge" data-size="sm">{{ filter.count }}</span>
        </button>
      </div>
      <div class="settings-actions">
        <button class="ui-button" type="button" data-size="md" data-variant="secondary" :disabled="busy || !connection.supports('skills.refresh')" @click="load(true)"><RefreshCw aria-hidden="true" />{{ s('Rescan', '重新扫描') }}</button>
        <button class="ui-button" type="button" data-size="md" data-variant="primary" :disabled="busy || (!connection.supports('skills.preview') && !connection.supports('plugin.install'))" @click="openInstall"><Plus aria-hidden="true" />{{ s('Add skills', '添加技能') }}</button>
      </div>
    </div>
    <p v-for="issue in catalog?.issues" :key="`${issue.path}:${issue.message}`" class="ui-banner settings-banner" data-tone="warning"><code>{{ issue.path }}</code> — {{ issue.message }}</p>
    <template v-for="group in groups" :key="group.key">
      <h3 class="settings-section-title">{{ group.label }}</h3>
      <div class="settings-panel">
        <section v-for="skill in group.skills" :key="skill.filePath" class="settings-item skill-row" :aria-labelledby="`skill-${skill.id}`">
          <div class="settings-item-main">
            <h4 :id="`skill-${skill.id}`" class="settings-item-title">{{ skill.name }}<span v-if="!skill.modelInvocable" class="ui-badge" data-size="sm" :title="s('Only you can invoke this skill; the model does not see it.', '只有你能调用这个技能，模型看不到它。')">{{ s('User only', '仅用户调用') }}</span><span v-if="!skill.userInvocable" class="ui-badge" data-size="sm" :title="s('Not listed in the / menu; the model loads it when it is relevant.', '不在 / 菜单中列出，模型会在需要时加载它。')">{{ s('Model only', '仅模型调用') }}</span></h4>
            <p v-if="skill.description" class="settings-item-desc">{{ skill.description }}</p>
            <p class="settings-item-meta" :title="skill.filePath"><template v-if="group.key === 'plugin'">{{ skill.source.slice('plugin:'.length) }} · </template>{{ skill.filePath }}</p>
            <p v-if="skill.argumentHint" class="settings-item-meta">{{ s('Arguments', '参数') }}: {{ skill.argumentHint }}</p>
            <p v-if="skill.allowedTools.length" class="settings-item-meta">{{ s('Tools', '工具') }}: {{ skill.allowedTools.join(', ') }}</p>
            <p v-if="skill.shadowedBy" class="ui-field-hint" data-tone="warning">{{ s(`Hidden by ${skill.shadowedBy}`, `被 ${skill.shadowedBy} 覆盖`) }}</p>
          </div>
          <div class="settings-item-actions">
            <button type="button" class="ui-icon-button" data-variant="ghost" data-size="sm" :aria-label="s(`Copy /${skill.name}`, `复制 /${skill.name}`)" v-tooltip="s(`Copy /${skill.name}`, `复制 /${skill.name}`)" @click="copySkill(skill)">
              <Check v-if="copiedSkill === skill.id" aria-hidden="true" /><Copy v-else aria-hidden="true" />
            </button>
            <button type="button" role="switch" class="ui-switch" :aria-checked="skill.enabled" :aria-labelledby="`skill-${skill.id}`" :disabled="busy || !!skill.shadowedBy || !connection.supports('skills.set_enabled')" @click="toggle(skill)" />
          </div>
        </section>
      </div>
    </template>
    <p v-if="catalog && !groups.length" class="settings-panel settings-empty" role="status">
      {{ search.trim() || stateFilter !== 'all' ? s('No matching skills.', '没有匹配的技能。') : s('No skills yet. Add some, or put skills in a skill folder and rescan.', '还没有技能。可以添加技能，或把技能放进技能目录后重新扫描。') }}
    </p>

    <template v-if="installations.length || installationsError">
      <h3 class="settings-section-title">{{ s('Installed from sources', '从来源安装') }}</h3>
      <p v-if="installationsError" class="ui-banner settings-banner" data-tone="danger" role="alert">{{ installationsError }}</p>
      <div v-if="installations.length" class="settings-panel">
        <section v-for="item in installations" :key="item.id" class="settings-item" :aria-labelledby="`skill-installation-${item.id}`">
          <div class="settings-item-main">
            <h4 :id="`skill-installation-${item.id}`" class="settings-item-title">{{ item.id }}</h4>
            <p class="settings-item-meta" :title="readSkillSourceText(item.source)">{{ readSkillSourceText(item.source) }}</p>
            <p class="settings-item-desc">{{ item.skills.map((skill) => skill.path).join(', ') }}</p>
          </div>
          <div class="settings-item-actions">
            <button type="button" class="ui-button" data-size="sm" data-variant="secondary" :disabled="busy || !connection.supports('skills.update')" @click="update(item.id)"><Download aria-hidden="true" />{{ s('Check for updates', '检查更新') }}</button>
            <button type="button" class="ui-button" data-size="sm" data-variant="danger-ghost" :disabled="busy || !connection.supports('skills.remove')" @click="remove(item.id)"><Trash2 aria-hidden="true" />{{ s('Remove', '移除') }}</button>
          </div>
        </section>
      </div>
    </template>

    <template v-if="packages.length">
      <h3 class="settings-section-title">{{ s('Skill packages', '技能包') }}</h3>
      <div class="settings-panel">
        <PluginRow v-for="plugin in packages" :key="plugin.name" :plugin="plugin" :busy="busy" @toggle="packageActions.toggle(plugin)" @use="(id) => packageActions.use(plugin, id)" @reload="packageActions.reload(plugin)" @update="packageActions.update" @remove="packageActions.remove" />
      </div>
    </template>

    <dialog ref="installDialog" class="ui-dialog" data-size="lg" aria-labelledby="skill-install-title" @cancel="ime.cancel($event, closeInstall)" @close="onInstallClose" @compositionstart="ime.onCompositionStart" @compositionend="ime.onCompositionEnd" @focusout="ime.composing.value = false">
      <header class="ui-dialog-header">
        <div><h2 id="skill-install-title" class="ui-dialog-title">{{ s('Add skills', '添加技能') }}</h2></div>
        <button class="ui-icon-button ui-dialog-close" type="button" data-variant="close" data-size="sm" :aria-label="s('Close', '关闭')" :disabled="busy" @click="closeInstall"><X aria-hidden="true" /></button>
      </header>
      <div class="ui-segmented skill-dialog-mode" role="radiogroup" :aria-label="s('How to install', '安装方式')">
        <button type="button" role="radio" :aria-checked="mode === 'pick'" :disabled="busy || !connection.supports('skills.preview')" @click="mode = 'pick'">{{ s('Pick from a source', '从来源挑选') }}</button>
        <button type="button" role="radio" :aria-checked="mode === 'package'" :disabled="busy || !connection.supports('plugin.install')" @click="mode = 'package'">{{ s('Skill package', '技能包') }}</button>
      </div>
      <form v-if="mode === 'pick'" class="settings-form" @keydown="ime.onFormKeydown" @submit.prevent="preview ? install(false) : loadPreview()">
        <p class="ui-dialog-description">{{ s('Preview the skills of a local folder or Git repository, then install only the ones you choose into your personal skills.', '预览本地目录或 Git 仓库里的技能，只把选中的安装到个人技能。') }}</p>
        <fieldset class="settings-fieldset" :disabled="busy">
          <InstallSourceFields :source="source" path-placeholder="/path/to/skills" git-placeholder="https://github.com/owner/skills.git" />
        </fieldset>
        <template v-if="preview">
          <p class="settings-item-meta" :title="readSkillSourceText(preview.source)">{{ readSkillSourceText(preview.source) }}</p>
          <p v-for="issue in preview.issues" :key="`${issue.path}:${issue.message}`" class="ui-field-hint" data-tone="warning"><code>{{ issue.path }}</code> — {{ issue.message }}</p>
          <p v-for="conflict in preview.conflicts" :key="`conflict:${conflict.path}`" class="ui-field-hint" data-tone="warning">{{ s(`${conflict.name} conflicts with`, `${conflict.name} 与以下技能冲突：`) }} <code>{{ conflict.by }}</code></p>
          <p v-for="shadow in preview.shadows" :key="`shadow:${shadow.path}`" class="ui-field-hint" data-tone="warning">{{ s(`${shadow.name} will hide`, `${shadow.name} 将覆盖`) }} <code>{{ shadow.by }}</code></p>
          <div v-if="preview.skills.length" class="settings-panel skill-picks">
            <label v-for="skill in preview.skills" :key="skill.path" class="settings-item skill-pick">
              <input type="checkbox" class="ui-check" :checked="selection.includes(skill.path)" :disabled="busy" @change="toggleSelection(skill.path)">
              <span class="settings-item-main">
                <strong class="settings-item-title">{{ skill.name }}</strong>
                <span v-if="skill.description" class="settings-item-desc">{{ skill.description }}</span>
                <span class="settings-item-meta">{{ skill.path }}</span>
              </span>
            </label>
          </div>
          <p v-else class="settings-panel settings-empty" role="status">{{ s('This source has no skills.', '这个来源里没有技能。') }}</p>
        </template>
        <p v-if="dialogError" class="ui-banner" data-tone="danger" role="alert">{{ dialogError }}</p>
        <footer class="ui-dialog-footer">
          <span v-if="preview" class="skill-pick-count">{{ s(`${selection.length} of ${preview.skills.length} selected`, `已选 ${selection.length} / ${preview.skills.length}`) }}</span>
          <button class="ui-button" type="button" data-variant="secondary" :disabled="busy" @click="closeInstall">{{ s('Cancel', '取消') }}</button>
          <button v-if="preview" class="ui-button" type="submit" data-variant="primary" :disabled="busy || !selection.length || !connection.supports('skills.install')">{{ s('Install selected', '安装选中项') }}</button>
          <button v-else class="ui-button" type="submit" data-variant="primary" :disabled="busy || !source.location.trim()">{{ busy ? s('Reading…', '正在读取…') : s('Preview', '预览') }}</button>
        </footer>
      </form>
      <form v-else class="settings-form" @keydown="ime.onFormKeydown" @submit.prevent="installPackage">
        <p class="ui-dialog-description">{{ s('A Lacus skill package declares its skills folder in lacus-plugin.json and may carry plugin code. Turn it on under Skill packages after installing.', 'Lacus 技能包在 lacus-plugin.json 里声明技能目录，也可能带有插件代码。安装后在「技能包」里启用。') }}</p>
        <fieldset class="settings-fieldset" :disabled="busy">
          <InstallSourceFields :source="packageSource" path-placeholder="/path/to/skill-package" git-placeholder="https://github.com/owner/skills.git" />
        </fieldset>
        <p v-if="dialogError" class="ui-banner" data-tone="danger" role="alert">{{ dialogError }}</p>
        <footer class="ui-dialog-footer">
          <button class="ui-button" type="button" data-variant="secondary" :disabled="busy" @click="closeInstall">{{ s('Cancel', '取消') }}</button>
          <button class="ui-button" type="submit" data-variant="primary" :disabled="busy || !packageSource.location.trim()">{{ busy ? s('Installing…', '正在安装…') : s('Install package', '安装技能包') }}</button>
        </footer>
      </form>
    </dialog>
  </article>
</template>

<style scoped>
.skill-dialog-mode { margin-block: var(--space-4); }
.settings-state-filter { height: var(--control-sm); padding: 2px; }
.settings-state-filter > button { height: 22px; padding: 0 var(--space-2); font-size: var(--text-xs); gap: 5px; }
.settings-state-filter .ui-badge { min-width: 16px; height: 16px; padding: 0 4px; font-size: var(--text-2xs); }
.skill-picks { max-height: min(40dvh, 360px); margin: 0; overflow-y: auto; }
.skill-picks > label.skill-pick.settings-item { align-items: flex-start; gap: var(--space-3); cursor: pointer; }
.skill-pick .ui-check { margin-top: 2px; }
.skill-pick-count { margin-right: auto; align-self: center; color: var(--muted-foreground); font-size: var(--text-sm); }
</style>
