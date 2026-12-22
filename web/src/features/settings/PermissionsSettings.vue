<script setup lang="ts">
import { computed, nextTick, onBeforeUnmount, onMounted, ref } from "vue"
import { Plus, Search, Trash2 } from "lucide-vue-next"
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
type EditableRule = CommandRule & { _uid: number }
type RuleFilter = "all" | "allow" | "deny"
type RuleTemplate = { command: string; match: CommandRule["match"]; decision: CommandRule["decision"] }
const RULE_FILTERS: readonly RuleFilter[] = ["all", "allow", "deny"]
const RULE_TEMPLATES: readonly RuleTemplate[] = [
  { command: "git status", match: "prefix", decision: "allow" },
  { command: "git diff", match: "prefix", decision: "allow" },
  { command: "pnpm test", match: "prefix", decision: "allow" },
  { command: "rm -rf", match: "prefix", decision: "deny" },
]
const RULE_META = /[;&|`()<>$\n\r]/
const META_CHAR = /[;&|`()<>$\n\r]/g
let ruleSeq = 0
function editableRule(rule: CommandRule): EditableRule {
  return { ...rule, _uid: ++ruleSeq }
}
function storedRule(rule: EditableRule): CommandRule {
  return { command: rule.command, match: rule.match, decision: rule.decision }
}

const s = useSettingsText()
const connection = useConnectionStore()
const confirm = ref<InstanceType<typeof ConfirmDialog>>()
const snapshot = ref<RulesView>()
const rules = ref<EditableRule[]>([])
const busy = ref(false)
const error = ref("")
const saved = ref(false)
const execution = ref<ExecutionSettings>()
const isolation = ref<Isolation>("off")
const sandboxBackend = ref<SandboxBackend>()
const executionError = ref("")
const ruleFilter = ref<RuleFilter>("all")
const ruleSearch = ref("")
const ruleInputs = new Map<number, HTMLInputElement>()
let unmounted = false
const dirty = computed(() => snapshot.value !== undefined && JSON.stringify(rules.value.map(storedRule)) !== JSON.stringify(snapshot.value.commandRules))
bindSettingsDirty(dirty)
const showRuleFilters = computed(() => rules.value.length >= 5)
const visibleRules = computed(() => {
  if (!showRuleFilters.value) return rules.value
  const needle = ruleSearch.value.trim().toLocaleLowerCase()
  return rules.value.filter((rule) =>
    (ruleFilter.value === "all" || rule.decision === ruleFilter.value)
    && (needle === "" || rule.command.toLocaleLowerCase().includes(needle)))
})

function ruleFilterLabel(filter: RuleFilter): string {
  return filter === "all" ? s("All", "全部") : filter === "allow" ? s("Allow", "允许") : s("Deny", "拒绝")
}
function templateExists(template: RuleTemplate): boolean {
  return rules.value.some((rule) => rule.command.trim() === template.command && rule.match === template.match && rule.decision === template.decision)
}
function setRuleInput(uid: number, element: unknown): void {
  if (element === null || element === undefined) {
    ruleInputs.delete(uid)
    return
  }
  ruleInputs.set(uid, element as HTMLInputElement)
}
async function focusRuleInput(uid: number): Promise<void> {
  await nextTick()
  const input = ruleInputs.get(uid)
  input?.focus()
  input?.scrollIntoView?.({ block: "nearest" })
}
function ruleWouldBeFiltered(rule: EditableRule): boolean {
  if (ruleFilter.value === "all" && ruleSearch.value.trim() === "") return false
  const needle = ruleSearch.value.trim().toLocaleLowerCase()
  return !((ruleFilter.value === "all" || rule.decision === ruleFilter.value)
    && (needle === "" || rule.command.toLocaleLowerCase().includes(needle)))
}
function addRule(rule: EditableRule): void {
  if (ruleWouldBeFiltered(rule)) {
    ruleFilter.value = "all"
    ruleSearch.value = ""
  }
  rules.value = [...rules.value, rule]
  void focusRuleInput(rule._uid)
}
function addTemplate(template: RuleTemplate): void {
  if (busy.value || !connection.supports("permission.set_rules") || templateExists(template)) return
  addRule(editableRule(template))
}
function removeRule(rule: EditableRule): void {
  rules.value = rules.value.filter((item) => item._uid !== rule._uid)
}
function ruleProblem(rule: EditableRule): string | undefined {
  return RULE_META.test(rule.command) ? s("Shell separators, substitutions and redirection are not allowed here.", "这里不允许使用 Shell 分隔符、替换或重定向。") : undefined
}
function ruleCommandParts(command: string): Array<{ text: string; bad: boolean }> {
  const parts: Array<{ text: string; bad: boolean }> = []
  META_CHAR.lastIndex = 0
  let last = 0
  for (let match = META_CHAR.exec(command); match !== null; match = META_CHAR.exec(command)) {
    const at = match.index
    if (at > last) parts.push({ text: command.slice(last, at), bad: false })
    parts.push({ text: match[0], bad: true })
    last = at + match[0].length
  }
  if (last < command.length) parts.push({ text: command.slice(last), bad: false })
  return parts
}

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
  if (unmounted || busy.value) return
  if (dirty.value && !await confirm.value?.open(s('Discard unsaved command rules?', '放弃未保存的命令规则？'), { confirmLabel: s('Discard', '放弃') })) return
  if (unmounted || busy.value) return
  busy.value = true
  error.value = ""
  saved.value = false
  try {
    try {
      if (!connection.supports("permission.rules")) throw new Error(s('Command rules are not available on this server.', '此服务器不支持命令规则。'))
      const loaded = await connection.client.call("permission.rules", {}, readRules)
      if (unmounted) return
      snapshot.value = loaded
      rules.value = loaded.commandRules.map(editableRule)
    } catch (cause) { if (!unmounted) error.value = messageFrom(cause) }
    if (unmounted) return
    try {
      executionError.value = ""
      if (connection.supports("settings.read")) {
        const read = await connection.client.call("settings.read", { source: "execution", scope: "user" }, readExecutionSettings)
        if (unmounted) return
        execution.value = read
        isolation.value = isolationOf(read)
      }
      if (connection.supports("host.execution.backend")) {
        const backend = await connection.client.call("host.execution.backend", {}, readSandboxBackend)
        if (unmounted) return
        sandboxBackend.value = backend
      }
    } catch (cause) { if (!unmounted) executionError.value = messageFrom(cause) }
  } finally {
    if (!unmounted) busy.value = false
  }
}

async function save(): Promise<void> {
  if (unmounted || !snapshot.value || !dirty.value || busy.value) return
  const offending = rules.value.find((rule) => !rule.command.trim() || /[;&|`()<>$\n\r]/.test(rule.command))
  if (offending !== undefined) {
    if (showRuleFilters.value && !visibleRules.value.some((rule) => rule._uid === offending._uid)) {
      ruleFilter.value = "all"
      ruleSearch.value = ""
    }
    error.value = s('Enter a simple command without shell separators, substitutions or redirection.', '请输入不含 Shell 分隔符、替换或重定向的简单命令。')
    void focusRuleInput(offending._uid)
    return
  }
  if (rules.value.some((rule) => rule.decision === "allow") && !await confirm.value?.open(s('Save rules that allow commands without asking?', '保存允许免询问执行命令的规则？'), { confirmLabel: s('Save', '保存'), detail: s('Deny presets still take precedence.', '拒绝预设仍然优先。') })) return
  if (unmounted || busy.value) return
  busy.value = true
  error.value = ""
  saved.value = false
  try {
    const pending = rules.value.map(storedRule)
    const revision = await connection.client.call("permission.set_rules", { expectedRevision: snapshot.value.revision, commandRules: pending }, readRevision)
    if (unmounted) return
    snapshot.value = { revision, commandRules: pending.map((rule) => ({ ...rule })) }
    saved.value = true
  } catch (cause) { if (!unmounted) error.value = messageFrom(cause) }
  finally { if (!unmounted) busy.value = false }
}
/** Writes the chosen isolation at once; a wider boundary asks first. Off keeps the stored network value, which is inert while off. */
async function applyIsolation(next: Isolation): Promise<void> {
  const current = execution.value
  if (unmounted || !current || busy.value) return
  const before = isolationOf(current)
  if (next === before) return
  if (REACH[next] > REACH[before] && !await confirm.value?.open(s('Run new commands with less isolation?', '让新命令以更少的隔离运行？'), { confirmLabel: s('Change', '更改'), detail: isolationNote(next) })) {
    isolation.value = before
    return
  }
  if (unmounted || busy.value) return
  if (unmounted || execution.value?.revision !== current.revision) {
    if (!unmounted) isolation.value = execution.value ? isolationOf(execution.value) : before
    return
  }
  busy.value = true
  executionError.value = ""
  try {
    const updated = await connection.client.call("settings.update", {
      source: "execution", scope: "user", expectedRevision: current.revision,
      document: { sandbox: next !== "off", network: next === "off" ? current.network : next === "network" },
    }, readExecutionSettings)
    if (unmounted) return
    execution.value = updated
  } catch (cause) { if (!unmounted) executionError.value = messageFrom(cause) }
  finally {
    if (!unmounted) {
      busy.value = false
      if (execution.value) isolation.value = isolationOf(execution.value)
    }
  }
}
reloadSettingsOnReconnect(connection, load, dirty)
onMounted(load)
onBeforeUnmount(() => { unmounted = true })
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
        <button class="ui-button" type="button" data-size="sm" data-variant="secondary" :disabled="busy || !connection.supports('permission.set_rules')" @click="addRule(editableRule({ command: '', match: 'prefix', decision: 'deny' }))"><Plus aria-hidden="true" />{{ s('Add rule', '添加规则') }}</button>
      </div>
      <div class="permission-templates" role="group" :aria-label="s('Quick templates', '快速模板')">
        <span class="permission-templates-label">{{ s("Quick templates", "快速模板") }}</span>
        <button
          v-for="template in RULE_TEMPLATES"
          :key="`${template.decision}:${template.command}`"
          type="button"
          class="ui-chip permission-template-chip"
          :disabled="busy || !connection.supports('permission.set_rules') || templateExists(template)"
          :aria-label="s(`Add rule: ${template.decision === 'allow' ? 'allow' : 'deny'} ${template.command}`, `添加规则：${template.decision === 'allow' ? '允许' : '拒绝'} ${template.command}`)"
          @click="addTemplate(template)"
        >
          <span class="permission-template-kind">{{ template.decision === "allow" ? s("Allow", "允许") : s("Deny", "拒绝") }}</span><code>{{ template.command }}</code>
        </button>
      </div>
      <div v-if="showRuleFilters" class="permission-rule-filters">
        <div class="ui-segmented" role="group" :aria-label="s('Filter rules', '筛选规则')">
          <button v-for="option in RULE_FILTERS" :key="option" type="button" :aria-pressed="ruleFilter === option" @click="ruleFilter = option">{{ ruleFilterLabel(option) }}</button>
        </div>
        <label class="ui-field-wrap permission-rule-search">
          <Search aria-hidden="true" />
          <input v-model="ruleSearch" class="ui-field" data-size="md" type="search" :placeholder="s('Search rules', '搜索规则')" :aria-label="s('Search rules', '搜索规则')">
        </label>
      </div>
      <fieldset class="settings-fieldset" :disabled="busy || !connection.supports('permission.set_rules')">
        <div v-if="rules.length" class="settings-panel">
          <div v-for="rule in visibleRules" :key="rule._uid" class="permissions-rule" :data-invalid="ruleProblem(rule) !== undefined || undefined">
            <input :ref="(element) => setRuleInput(rule._uid, element)" v-model="rule.command" class="ui-field" data-size="md" data-mono spellcheck="false" :aria-label="s('Command', '命令')" placeholder="git status" required :aria-invalid="ruleProblem(rule) !== undefined || undefined">
            <UiSelect :model-value="rule.match" :options="matchOptions" size="md" :aria-label="s('Match', '匹配方式')" @update:model-value="rule.match = $event as CommandRule['match']" />
            <UiSelect :model-value="rule.decision" :options="decisionOptions" size="md" :aria-label="s('Decision', '决策')" @update:model-value="rule.decision = $event as CommandRule['decision']" />
            <button class="ui-icon-button" type="button" data-size="md" data-variant="danger-ghost" :aria-label="s('Remove rule', '移除规则')" v-tooltip="s('Remove', '移除')" @click="removeRule(rule)"><Trash2 aria-hidden="true" /></button>
            <p v-if="ruleProblem(rule)" class="permissions-rule-error" role="alert">
              <span>{{ ruleProblem(rule) }}</span>
              <code class="permissions-rule-preview"><template v-for="(part, partIndex) in ruleCommandParts(rule.command)" :key="partIndex"><mark v-if="part.bad" class="permission-meta-mark">{{ part.text }}</mark><template v-else>{{ part.text }}</template></template></code>
            </p>
          </div>
          <p v-if="visibleRules.length === 0" class="settings-empty permissions-rule-empty" role="status">{{ s("No rules match the filter.", "没有匹配筛选条件的规则。") }}</p>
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
.permission-templates { display: flex; flex-wrap: wrap; align-items: center; gap: var(--space-1) var(--space-2); }
.permission-templates-label { color: var(--muted-foreground); font-size: var(--text-xs); }
.permission-template-chip { height: auto; min-height: var(--control-xs); gap: 4px; border-color: color-mix(in oklab, var(--primary) 30%, var(--border)); background: var(--primary-soft); color: var(--primary-ink); }
.permission-template-chip:hover:not(:disabled) { border-color: var(--primary); color: var(--primary-ink); }
.permission-template-kind { font-size: var(--text-2xs); opacity: .85; }
.permission-template-chip code { font-size: var(--text-xs); }
.permission-rule-filters { display: flex; flex-wrap: wrap; align-items: center; gap: var(--space-2); }
.permission-rule-search { min-width: 0; flex: 1 1 12rem; max-width: 280px; }
.permissions-rule { display: grid; grid-template-columns: minmax(0, 1fr) 7.5rem 7.5rem auto; align-items: center; gap: var(--space-2); padding: var(--space-3) var(--space-4); }
.permissions-rule + .permissions-rule { border-top: 1px solid var(--border); }
.permissions-rule[data-invalid] input { border-color: var(--danger); }
.permissions-rule-error { display: flex; grid-column: 1 / -1; flex-wrap: wrap; align-items: center; gap: var(--space-1) var(--space-2); margin: 0; color: var(--danger); font-size: var(--text-xs); }
.permissions-rule-preview { padding: 1px 5px; border-radius: var(--control-xs-radius); background: var(--danger-soft); color: var(--foreground); font-family: var(--font-mono); font-size: var(--text-xs); white-space: pre-wrap; }
.permission-meta-mark { border-radius: 2px; background: color-mix(in oklab, var(--danger) 22%, transparent); color: var(--danger); font-weight: var(--weight-semibold); }
.permissions-rule-empty { padding: var(--space-4); }
.permissions-rules > .ui-field-hint { margin: 0; padding-inline: var(--space-1); line-height: var(--leading-normal); }
.permissions-rules > footer { justify-content: flex-end; }
@container settings-content (max-width: 625px) {
  .permissions-rule { grid-template-columns: minmax(0, 1fr) minmax(0, 1fr) auto; }
  .permissions-rule > input { grid-column: 1 / -1; }
}
</style>
