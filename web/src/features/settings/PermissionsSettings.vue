<script setup lang="ts">
import { computed, onMounted, ref } from "vue"
import { Plus, Trash2 } from "lucide-vue-next"
import ConfirmDialog from "../../components/ConfirmDialog.vue"
import UiSelect, { type UiSelectOption } from "../../components/UiSelect.vue"
import { useSettingsText } from "../../i18n/settings-general"
import { readExecutionSettings, readRevision, readRules, readSandboxBackend, type CommandRule, type ExecutionSettings, type RulesView, type SandboxBackend } from "../../rpc/general-settings"
import { useConnectionStore } from "../../stores/connection"
import GeneralSettingsStatus from "./GeneralSettingsStatus.vue"
import { bindSettingsDirty, messageFrom, reloadSettingsOnReconnect } from "./context"

/** The TUI's single Process isolation choice over the stored `sandbox`/`network` pair, in its order. */
type Isolation = "off" | "sandboxed" | "network"
const ISOLATIONS: readonly Isolation[] = ["off", "sandboxed", "network"]
/** How much each choice lets a command reach: a change to a wider one asks first. */
const REACH: Record<Isolation, number> = { sandboxed: 0, network: 1, off: 2 }

const s = useSettingsText()
const connection = useConnectionStore()
const confirm = ref<InstanceType<typeof ConfirmDialog>>()
const snapshot = ref<RulesView>()
const rules = ref<CommandRule[]>([])
const busy = ref(false)
const error = ref("")
const saved = ref(false)
const execution = ref<ExecutionSettings>()
const isolation = ref<Isolation>("off")
const sandboxBackend = ref<SandboxBackend>()
const executionError = ref("")
const dirty = computed(() => snapshot.value !== undefined && JSON.stringify(rules.value) !== JSON.stringify(snapshot.value.commandRules))
bindSettingsDirty(dirty)

function isolationOf(settings: ExecutionSettings): Isolation {
  return !settings.sandbox ? "off" : settings.network ? "network" : "sandboxed"
}
function isolationLabel(choice: Isolation): string {
  switch (choice) {
    case "off": return s('Off', '关闭')
    case "sandboxed": return s('Sandboxed · No network', '沙盒 · 无网络')
    case "network": return s('Sandboxed · Network allowed', '沙盒 · 允许网络')
  }
}
function isolationNote(choice: Isolation): string {
  switch (choice) {
    case "off": return s("Commands run with your OS user's permissions: its environment, home folder and network, not the file tools' limits.", '命令以你的系统用户权限运行：可用其环境变量、主目录和网络，不受文件工具的限制。')
    case "sandboxed": return s('The session workspace is writable, system folders are read-only, and there is no network.', '会话工作区可写，系统文件夹只读，没有网络。')
    case "network": return s('The same files as the sandbox, plus the host network.', '文件范围与沙盒相同，另外可以使用主机网络。')
  }
}
const isolationOptions = computed<UiSelectOption[]>(() => ISOLATIONS.map((choice) => ({ value: choice, label: isolationLabel(choice) })))
const matchOptions = computed<UiSelectOption[]>(() => [
  { value: "prefix", label: s('Prefix', '前缀') },
  { value: "exact", label: s('Exact', '精确') },
])
const decisionOptions = computed<UiSelectOption[]>(() => [
  { value: "allow", label: s('Allow', '允许') },
  { value: "deny", label: s('Deny', '拒绝') },
])

async function load(): Promise<void> {
  if (busy.value) return
  if (dirty.value && !await confirm.value?.open(s('Discard unsaved command rules?', '放弃未保存的命令规则？'), { confirmLabel: s('Discard', '放弃') })) return
  busy.value = true
  error.value = ""
  saved.value = false
  try {
    if (!connection.supports("permission.rules")) throw new Error(s('Command rules are not available on this server.', '此服务器不支持命令规则。'))
    snapshot.value = await connection.client.call("permission.rules", {}, readRules)
    rules.value = snapshot.value.commandRules.map((rule) => ({ ...rule }))
  } catch (cause) { error.value = messageFrom(cause) }
  try {
    executionError.value = ""
    if (connection.supports("settings.read")) {
      execution.value = await connection.client.call("settings.read", { source: "execution", scope: "user" }, readExecutionSettings)
      isolation.value = isolationOf(execution.value)
    }
    if (connection.supports("host.execution.backend")) {
      sandboxBackend.value = await connection.client.call("host.execution.backend", {}, readSandboxBackend)
    }
  } catch (cause) { executionError.value = messageFrom(cause) }
  busy.value = false
}

async function save(): Promise<void> {
  if (!snapshot.value || !dirty.value || busy.value) return
  if (rules.value.some((rule) => !rule.command.trim() || /[;&|`()<>$\n\r]/.test(rule.command))) {
    error.value = s('Enter a simple command without shell separators, substitutions or redirection.', '请输入不含 Shell 分隔符、替换或重定向的简单命令。')
    return
  }
  if (rules.value.some((rule) => rule.decision === "allow") && !await confirm.value?.open(s('Save rules that allow commands without asking?', '保存允许免询问执行命令的规则？'), { confirmLabel: s('Save', '保存'), detail: s('Deny presets still take precedence.', '拒绝预设仍然优先。') })) return
  busy.value = true
  error.value = ""
  saved.value = false
  try {
    const revision = await connection.client.call("permission.set_rules", { expectedRevision: snapshot.value.revision, commandRules: rules.value }, readRevision)
    snapshot.value = { revision, commandRules: rules.value.map((rule) => ({ ...rule })) }
    saved.value = true
  } catch (cause) { error.value = messageFrom(cause) }
  finally { busy.value = false }
}
/** Writes the chosen isolation at once; a wider boundary asks first. Off keeps the stored network value, which is inert while off. */
async function applyIsolation(next: Isolation): Promise<void> {
  const current = execution.value
  if (!current || busy.value) return
  const before = isolationOf(current)
  if (next === before) return
  if (REACH[next] > REACH[before] && !await confirm.value?.open(s('Run new commands with less isolation?', '让新命令以更少的隔离运行？'), { confirmLabel: s('Change', '更改'), detail: isolationNote(next) })) {
    isolation.value = before
    return
  }
  busy.value = true
  executionError.value = ""
  try {
    execution.value = await connection.client.call("settings.update", {
      source: "execution", scope: "user", expectedRevision: current.revision,
      document: { sandbox: next !== "off", network: next === "off" ? current.network : next === "network" },
    }, readExecutionSettings)
  } catch (cause) { executionError.value = messageFrom(cause) }
  finally {
    busy.value = false
    if (execution.value) isolation.value = isolationOf(execution.value)
  }
}
reloadSettingsOnReconnect(connection, load, dirty)
onMounted(load)
</script>

<template>
  <article class="settings-page">
    <ConfirmDialog ref="confirm" />
    <header>
      <h2 data-route-heading tabindex="-1">{{ s('Permissions', '权限') }}</h2>
      <p>{{ s('Choose how isolated the agent runs commands, and which commands it may run without asking.', '设置 Agent 运行命令时的隔离方式，以及哪些命令无需询问即可运行或一律拒绝。') }}</p>
    </header>
    <GeneralSettingsStatus :busy="busy" :error="error" :saved="saved && !dirty" @reload="load" />
    <p v-if="executionError" class="ui-banner settings-banner" data-tone="danger" role="alert">{{ executionError }} <button class="ui-button" data-size="sm" data-variant="secondary" type="button" :disabled="busy" @click="load">{{ s('Reload', '重新加载') }}</button></p>

    <div v-if="execution" class="settings-panel">
      <section class="settings-control-line" aria-labelledby="permissions-isolation">
        <div class="settings-control-label">
          <h3 id="permissions-isolation">{{ s('Process isolation', '进程隔离') }}</h3>
          <p id="permissions-isolation-note">{{ isolationNote(isolation) }}{{ s(' Applies to new processes and shells; running ones keep their boundary.', '对新进程和 Shell 生效，已运行的保留原边界。') }}</p>
          <p v-if="sandboxBackend && sandboxBackend.available === false" class="ui-field-hint" data-tone="warning">{{ s('This host has no sandbox backend, so sandboxed commands fail instead of running unsandboxed: ', '此主机没有沙盒后端，开启沙盒时命令会失败，而不是不加隔离地运行：') }}{{ sandboxBackend.reason }}</p>
        </div>
        <UiSelect :model-value="isolation" :options="isolationOptions" size="md" aria-labelledby="permissions-isolation" aria-describedby="permissions-isolation-note" :disabled="busy || !connection.supports('settings.update')" @update:model-value="isolation = $event as Isolation" @change="applyIsolation($event as Isolation)" />
      </section>
    </div>

    <form v-if="snapshot" class="permissions-rules" @submit.prevent="save">
      <div class="permissions-rules-head">
        <h3 class="settings-section-title">{{ s('Command rules', '命令规则') }}</h3>
        <button class="ui-button" type="button" data-size="sm" data-variant="secondary" :disabled="busy || !connection.supports('permission.set_rules')" @click="rules.push({ command: '', match: 'prefix', decision: 'deny' })"><Plus aria-hidden="true" />{{ s('Add rule', '添加规则') }}</button>
      </div>
      <fieldset class="settings-fieldset" :disabled="busy || !connection.supports('permission.set_rules')">
        <div v-if="rules.length" class="settings-panel">
          <div v-for="(rule, index) in rules" :key="index" class="permissions-rule">
            <input v-model="rule.command" class="ui-field" data-size="md" data-mono spellcheck="false" :aria-label="s('Command', '命令')" placeholder="git status" required>
            <UiSelect :model-value="rule.match" :options="matchOptions" size="md" :aria-label="s('Match', '匹配方式')" @update:model-value="rule.match = $event as CommandRule['match']" />
            <UiSelect :model-value="rule.decision" :options="decisionOptions" size="md" :aria-label="s('Decision', '决策')" @update:model-value="rule.decision = $event as CommandRule['decision']" />
            <button class="ui-icon-button" type="button" data-size="md" data-variant="danger-ghost" :aria-label="s('Remove rule', '移除规则')" v-tooltip="s('Remove', '移除')" @click="rules.splice(index, 1)"><Trash2 aria-hidden="true" /></button>
          </div>
        </div>
        <p v-else class="settings-panel settings-empty" role="status">{{ s('No command rules. The session permission preset and approvals decide each command.', '还没有命令规则，每条命令由会话的权限预设和审批决定。') }}</p>
      </fieldset>
      <p class="ui-field-hint">{{ s('Rules are yours and apply in every session. They match commands by words, not wildcards or regular expressions. Deny wins, and Allow never overrides a preset that denies.', '规则属于你的用户配置，对所有会话生效；按单词匹配命令，不支持通配符或正则表达式。拒绝优先，允许不会越过权限预设的拒绝。') }}</p>
      <footer class="settings-actions settings-savebar">
        <button class="ui-button" type="button" data-size="md" data-variant="secondary" :disabled="busy" @click="load">{{ s('Reload', '重新加载') }}</button>
        <button class="ui-button" type="submit" data-size="md" data-variant="primary" :disabled="busy || !dirty || !connection.supports('permission.set_rules')">{{ s('Save rules', '保存规则') }}</button>
      </footer>
    </form>
  </article>
</template>

<style scoped>
.permissions-rules { display: grid; min-width: 0; gap: var(--space-2); margin-top: var(--space-6); }
.permissions-rules .settings-panel { margin: 0; }
.permissions-rules-head { display: flex; align-items: center; justify-content: space-between; gap: var(--space-3); }
.permissions-rules-head > .settings-section-title { margin: 0; }
.permissions-rule { display: grid; grid-template-columns: minmax(0, 1fr) 7.5rem 7.5rem auto; align-items: center; gap: var(--space-2); padding: var(--space-3) var(--space-4); }
.permissions-rule + .permissions-rule { border-top: 1px solid var(--border); }
.permissions-rules > .ui-field-hint { margin: 0; padding-inline: var(--space-1); line-height: var(--leading-normal); }
.permissions-rules > footer { justify-content: flex-end; }
@container settings-content (max-width: 625px) {
  .permissions-rule { grid-template-columns: minmax(0, 1fr) minmax(0, 1fr) auto; }
  .permissions-rule > input { grid-column: 1 / -1; }
}
</style>
