<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, ref, watch } from "vue"
import { RouterLink } from "vue-router"
import { useSettingsText } from "../../i18n/settings-general"
import { OWN_STYLE_PREFIX, readAuxiliaryModelSettings, readDefaultSelection, readExecShell, readModelPolicy, readOutputStyleSettings, readOwnOutputStylesSettings, readReplyLanguageSettings, readRevision, readSelectedModel, type AuxiliaryModelSettings, type CacheRetentionSetting, type DefaultSelection, type ExecShellView, type ModelEfficiencySettings, type ModelPolicyView, type OutputStyleSettings, type OwnOutputStyle, type ReplyLanguageSettings, type SubagentEffortSetting } from "../../rpc/general-settings"
import { useConnectionStore } from "../../stores/connection"
import { useModelsStore } from "../../stores/models"
import { AUTO_COMPACT_WINDOWS, usePreferencesStore } from "../../stores/preferences"
import { usePromptSuggestionStore } from "../../stores/prompt-suggestion"
import { useSessionsStore } from "../../stores/sessions"
import UiSelect, { type UiSelectEntry, type UiSelectGroup, type UiSelectOption } from "../../components/UiSelect.vue"
import GeneralSettingsStatus from "./GeneralSettingsStatus.vue"
import { messageFrom, reloadSettingsOnReconnect } from "./context"
import { builtInStyles } from "./output-styles"
import { formatModelPriceMeta } from "../session/composer/model-meta"
import { EFFICIENCY_PRESETS, applyEfficiencyPreset, currentEfficiency, editModelEfficiency, efficiencyCustomMode, readModelEfficiency, setEfficiencyCustomMode, type EfficiencyPreset as EfficiencyPresetKey } from "./model-efficiency"
import { currentIntelligenceBoost, editIntelligenceBoost, readIntelligenceBoost } from "./intelligence-boost"
import type { BestOfNSetting, BoostLevelSetting, IntelligenceBoostSettings } from "../../rpc/general-settings"

const s = useSettingsText()
const connection = useConnectionStore()
const models = useModelsStore()
const sessions = useSessionsStore()
const preferences = usePreferencesStore()
const promptSuggestion = usePromptSuggestionStore()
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
const error = ref("")
const warnings = ref<string[]>([])
const efficiency = ref<ModelEfficiencySettings>()
const efficiencyError = ref("")
const efficiencyWriting = ref(false)
const boost = ref<IntelligenceBoostSettings>()
const boostError = ref("")
const boostWriting = ref(false)
const anyWriting = computed(() => writing.value || boostWriting.value || efficiencyWriting.value)
const busy = computed(() => loading.value || anyWriting.value)
let loadSeq = 0
let mounted = true
const options = computed(() => models.providers?.flatMap((provider) => provider.models.map((model) => ({ key: JSON.stringify([provider.providerId, model.id]), providerId: provider.providerId, modelId: model.id, label: `${provider.name} / ${model.name}` }))) ?? [])
const modelGroups = computed<UiSelectGroup[]>(() => (models.providers ?? []).flatMap((provider) => {
  const models = provider.models.map((model) => {
    const meta = formatModelPriceMeta(model)
    return { value: JSON.stringify([provider.providerId, model.id]), label: model.name, ...(meta === undefined ? {} : { meta }) }
  })
  return models.length === 0 ? [] : [{ label: provider.name, options: models }]
}))
const cheapest = computed(() => models.cheapestModel())
const cheapestKey = computed(() => cheapest.value === undefined ? undefined : JSON.stringify([cheapest.value.providerId, cheapest.value.model.id]))
const cheapestChipLabel = computed(() => cheapest.value === undefined ? "" : s(`Use cheapest model: ${cheapest.value.model.name}`, `一键选用最省模型：${cheapest.value.model.name}`))
const efficiencyOptions = computed<UiSelectOption[]>(() => [
  { value: "default", label: s("Standard · 5 minutes", "标准 · 5 分钟") },
  { value: "extended", label: s("Extended · Anthropic 1h / OpenAI 24h", "扩展保留 · Anthropic 1h / OpenAI 24h") },
])
const efficiencyWindow = computed(() => efficiency.value === undefined ? preferences.autoCompactWindow : efficiency.value.autoCompactWindow ?? 0)
const efficiencyWindowOptions = computed<UiSelectOption[]>(() => {
  const options = AUTO_COMPACT_WINDOWS.map((tokens) => ({ value: String(tokens), label: tokens === 0 ? s("Follow model", "跟随模型") : `${tokens / 1000}K` }))
  const current = efficiencyWindow.value
  if (!AUTO_COMPACT_WINDOWS.includes(current)) options.push({ value: String(current), label: `${Math.round(current / 1000)}K` })
  return options
})
const subagentEffortOptions = computed<UiSelectOption[]>(() => [
  { value: "step_down", label: s("Step down one level (recommended)", "自动降一档（推荐）") },
  { value: "low", label: s("Always low", "固定低强度") },
  { value: "none", label: s("Off when supported", "尽可能关闭") },
  { value: "inherit", label: s("Inherit main session", "继承主会话") },
])
type EfficiencyPreset = EfficiencyPresetKey | "custom"
const efficiencyPresetOptions = computed<Array<{ value: EfficiencyPreset; label: string }>>(() => [
  { value: "economy", label: s("Economy", "省钱优先") },
  { value: "balanced", label: s("Balanced", "均衡") },
  { value: "max", label: s("Max", "极致性能") },
  { value: "custom", label: s("Custom", "自定义") },
])
const currentEfficiencyPreset = computed<EfficiencyPreset>(() => {
  if (efficiencyCustomMode.value) return "custom"
  const current = efficiency.value
  if (current === undefined) return "custom"
  const suggestion = promptSuggestion.setting?.enabled
  for (const key of ["economy", "balanced", "max"] as const) {
    const preset = EFFICIENCY_PRESETS[key]
    if (current.cacheRetention === preset.cacheRetention
      && efficiencyWindow.value === preset.autoCompactWindow
      && current.subagentEffort === preset.subagentEffort
      && (suggestion === undefined || suggestion === preset.suggestion)) return key
  }
  return "custom"
})
const efficiencyBusy = computed(() => busy.value || efficiencyWriting.value || promptSuggestion.saving)
const boostBusy = computed(() => busy.value || boostWriting.value)
const boostLevelOptions = computed<Array<{ value: BoostLevelSetting; label: string }>>(() => [
  { value: "off", label: s("Off", "关闭") },
  { value: "balanced", label: s("Balanced", "均衡提智") },
  { value: "max", label: s("Max Ultra", "极限超频") },
])
const bestOfNOptions = computed<Array<{ value: BestOfNSetting; label: string }>>(() => [
  { value: 1, label: s("Off (1×)", "关闭 (1×)") },
  { value: 2, label: s("2× Parallel", "双路择优 (2×)") },
  { value: 3, label: s("3× Parallel", "三路择优 (3×)") },
])
const currentCriticModel = computed(() => boost.value?.criticModel ? JSON.stringify([boost.value.criticModel.providerId, boost.value.criticModel.modelId]) : "")
const currentEscalationModel = computed(() => boost.value?.escalationModel ? JSON.stringify([boost.value.escalationModel.providerId, boost.value.escalationModel.modelId]) : "")
const criticModelOptions = computed<UiSelectEntry[]>(() => [
  { value: "", label: s("Same as session model", "跟随会话模型") },
  ...(currentCriticModel.value && !options.value.some((option) => option.key === currentCriticModel.value)
    ? [{ value: currentCriticModel.value, label: `${boost.value?.criticModel?.providerId} / ${boost.value?.criticModel?.modelId} (${s("unavailable", "不可用")})`, disabled: true }]
    : []),
  ...modelGroups.value,
])
const escalationModelOptions = computed<UiSelectEntry[]>(() => [
  { value: "", label: s("Follow Critic / session model", "跟随 Critic / 会话模型") },
  ...(currentEscalationModel.value && !options.value.some((option) => option.key === currentEscalationModel.value)
    ? [{ value: currentEscalationModel.value, label: `${boost.value?.escalationModel?.providerId} / ${boost.value?.escalationModel?.modelId} (${s("unavailable", "不可用")})`, disabled: true }]
    : []),
  ...modelGroups.value,
])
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
  if (anyWriting.value) return
  const seq = ++loadSeq
  loading.value = true
  error.value = ""
  warnings.value = []
  efficiencyError.value = ""
  boostError.value = ""
  try {
    if (!connection.supports("provider.selection")) throw new Error(s('Default model selection is not available on this server.', '此服务器不支持默认模型选择。'))
    const path = cwd.value.trim()
    const [next, nextPolicy, nextShell, nextAuxiliary, nextReply, nextStyle, nextOwnStyles, nextEfficiency, nextBoost] = await Promise.all([
      connection.client.call("provider.selection", path ? { cwd: path } : {}, readDefaultSelection),
      connection.supports("collaboration.model_policy") ? connection.client.call("collaboration.model_policy", {}, readModelPolicy) : undefined,
      connection.supports("host.exec_shell.get") ? connection.client.call("host.exec_shell.get", {}, readExecShell) : undefined,
      connection.supports("settings.view") ? optionalLoad(connection.client.call("settings.view", { source: "auxiliary-model", scope: "user" }, readAuxiliaryModelSettings), s("Auxiliary model", "辅助模型"), seq) : undefined,
      connection.supports("settings.view") ? optionalLoad(connection.client.call("settings.view", { source: "reply-language", scope: "user" }, readReplyLanguageSettings), s("Reply language", "回复语言"), seq) : undefined,
      connection.supports("settings.view") ? optionalLoad(connection.client.call("settings.view", { source: "output-style", scope: "user" }, readOutputStyleSettings), s("Output style", "回复风格"), seq) : undefined,
      connection.supports("settings.view") ? optionalLoad(connection.client.call("settings.view", { source: "output-styles", scope: "user" }, readOwnOutputStylesSettings), s("Your styles", "你的风格"), seq) : undefined,
      connection.supports("settings.view") ? optionalLoad(readModelEfficiency(), s("Efficiency & Cost", "效率与成本"), seq) : undefined,
      connection.supports("settings.view") ? optionalLoad(readIntelligenceBoost(), s("Intelligence Boost", "智能增幅"), seq) : undefined,
      promptSuggestion.load(),
      models.load(),
    ])
    if (!mounted || seq !== loadSeq) return
    snapshot.value = next
    policy.value = nextPolicy
    shell.value = nextShell
    auxiliary.value = nextAuxiliary
    reply.value = nextReply
    style.value = nextStyle
    ownStyles.value = nextOwnStyles?.styles
    efficiency.value = nextEfficiency
    boost.value = nextBoost
    if (nextEfficiency !== undefined) preferences.autoCompactWindow = nextEfficiency.autoCompactWindow ?? 0
    loadedCwd.value = path
    reset()
    loaded.value = true
    if (models.error) error.value = models.error
  } catch (cause) { if (mounted && seq === loadSeq) error.value = messageFrom(cause) }
  finally { if (mounted && seq === loadSeq) loading.value = false }
}

function optionalLoad<T>(promise: Promise<T>, label: string, seq: number): Promise<T | undefined> {
  return promise.catch((cause: unknown) => {
    if (mounted && seq === loadSeq) warnings.value = [...warnings.value, `${label}: ${messageFrom(cause)}`]
    return undefined
  })
}

async function writeEfficiency(patch: { cacheRetention?: CacheRetentionSetting; autoCompactWindow?: number; subagentEffort?: SubagentEffortSetting }): Promise<boolean> {
  const current = efficiency.value
  if (current === undefined) return false
  const updated = await editModelEfficiency(patch, current)
  if (!mounted) return false
  efficiency.value = updated
  preferences.autoCompactWindow = updated.autoCompactWindow ?? 0
  return true
}

watch(currentEfficiency, (next) => {
  if (next === undefined) return
  efficiency.value = next
  preferences.autoCompactWindow = next.autoCompactWindow ?? 0
})

watch(currentIntelligenceBoost, (next) => {
  if (next === undefined) return
  boost.value = next
})

async function runBoostWrite(action: () => Promise<void>): Promise<void> {
  if (boostWriting.value || busy.value) return
  boostWriting.value = true
  boostError.value = ""
  try {
    await action()
  } catch (cause) {
    if (mounted) boostError.value = messageFrom(cause)
  } finally {
    if (mounted) boostWriting.value = false
  }
}

function chooseBoostLevel(level: BoostLevelSetting): void {
  if (boost.value === undefined || boost.value.level === level) return
  void runBoostWrite(async () => {
    const updated = await editIntelligenceBoost({ level }, boost.value)
    if (mounted) boost.value = updated
  })
}

function toggleBoostFlag(
  key: "preCompletionGate" | "criticReview" | "toolEnabledCritic" | "specVerificationGate" | "autoEscalation" | "smartContextCeiling" | "modelAwareGuidance",
): void {
  if (boost.value === undefined) return
  const next = !boost.value[key]
  void runBoostWrite(async () => {
    const updated = await editIntelligenceBoost({ [key]: next }, boost.value)
    if (mounted) boost.value = updated
  })
}

function parseModelKey(value: string): { providerId: string; modelId: string } | null {
  if (value === "") return null
  try {
    const parsed: unknown = JSON.parse(value)
    if (Array.isArray(parsed) && typeof parsed[0] === "string" && typeof parsed[1] === "string" && parsed[0] !== "" && parsed[1] !== "") {
      return { providerId: parsed[0], modelId: parsed[1] }
    }
  } catch { /* ignore malformed option key */ }
  return null
}

function chooseCriticModel(value: string): void {
  if (boost.value === undefined || value === currentCriticModel.value) return
  const next = parseModelKey(value)
  void runBoostWrite(async () => {
    const updated = await editIntelligenceBoost({ criticModel: next }, boost.value)
    if (mounted) boost.value = updated
  })
}

function chooseEscalationModel(value: string): void {
  if (boost.value === undefined || value === currentEscalationModel.value) return
  const next = parseModelKey(value)
  void runBoostWrite(async () => {
    const updated = await editIntelligenceBoost({ escalationModel: next }, boost.value)
    if (mounted) boost.value = updated
  })
}

function chooseBestOfN(value: BestOfNSetting): void {
  if (boost.value === undefined || boost.value.bestOfN === value) return
  void runBoostWrite(async () => {
    const updated = await editIntelligenceBoost({ bestOfN: value }, boost.value)
    if (mounted) boost.value = updated
  })
}

async function runEfficiencyWrite(action: () => Promise<void>): Promise<void> {
  if (efficiencyWriting.value || busy.value) return
  efficiencyWriting.value = true
  efficiencyError.value = ""
  try {
    await action()
  } catch (cause) {
    if (mounted) efficiencyError.value = messageFrom(cause)
  } finally {
    if (mounted) efficiencyWriting.value = false
  }
}

function chooseCacheRetention(value: string): void {
  if (value !== "default" && value !== "extended") return
  void runEfficiencyWrite(async () => { await writeEfficiency({ cacheRetention: value }) })
}

function chooseEfficiencyWindow(value: string): void {
  const tokens = Number(value)
  if (!AUTO_COMPACT_WINDOWS.includes(tokens)) return
  void runEfficiencyWrite(async () => {
    await writeEfficiency({ autoCompactWindow: tokens })
  })
}

function chooseSubagentEffort(value: string): void {
  if (!["inherit", "step_down", "low", "none"].includes(value)) return
  void runEfficiencyWrite(async () => { await writeEfficiency({ subagentEffort: value as SubagentEffortSetting }) })
}

function chooseEfficiencyPreset(preset: EfficiencyPreset): void {
  if (preset === "custom") {
    setEfficiencyCustomMode(true)
    return
  }
  const target = EFFICIENCY_PRESETS[preset]
  const current = efficiency.value
  const suggestionMatches = promptSuggestion.setting === undefined
    ? promptSuggestion.error === ""
    : promptSuggestion.setting.enabled === target.suggestion
  if (
    current !== undefined
    && current.cacheRetention === target.cacheRetention
    && efficiencyWindow.value === target.autoCompactWindow
    && current.subagentEffort === target.subagentEffort
    && suggestionMatches
  ) {
    setEfficiencyCustomMode(false)
    return
  }
  void runEfficiencyWrite(async () => {
    if (efficiency.value === undefined) return
    const updated = await applyEfficiencyPreset(preset, { current: efficiency.value, promptSuggestion })
    if (!mounted) return
    efficiency.value = updated
    preferences.autoCompactWindow = updated.autoCompactWindow ?? 0
  })
}

async function togglePromptSuggestion(): Promise<void> {
  const current = promptSuggestion.setting
  if (current === undefined || promptSuggestion.saving) return
  await promptSuggestion.setEnabled(!current.enabled)
}

async function useCheapestAuxiliary(): Promise<void> {
  const target = cheapestKey.value
  if (target === undefined || auxiliaryModel.value === target || busy.value) return
  auxiliaryModel.value = target
  await apply()
}

async function useCheapestMember(): Promise<void> {
  const target = cheapestKey.value
  if (target === undefined || memberModel.value === target || busy.value) return
  memberModel.value = target
  await apply()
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
      const next = await connection.client.call("provider.select", { ...(loadedCwd.value ? { cwd: loadedCwd.value } : {}), providerId: target.providerId, modelId: target.modelId, ...(snapshot.value ? { expectedVersion: snapshot.value.version } : {}) }, readSelectedModel)
      if (!mounted) return
      snapshot.value = next
    }
    if (policy.value && memberModel.value !== currentPolicy.value) {
      const fixed = options.value.find((option) => option.key === memberModel.value)
      const next = memberModel.value === "agent" || memberModel.value === "inherit" ? { mode: memberModel.value } as const : fixed ? { mode: "fixed", model: { providerId: fixed.providerId, modelId: fixed.modelId } } as const : undefined
      if (!next) throw new Error(s('Choose an available subagent model.', '请选择可用的子代理模型。'))
      const revision = await connection.client.call("collaboration.set_model_policy", { expectedRevision: policy.value.revision, policy: next }, readRevision)
      if (!mounted) return
      policy.value = { revision, policy: next }
    }
    if (auxiliary.value && auxiliaryModel.value !== currentAuxiliary.value) {
      const fixed = options.value.find((option) => option.key === auxiliaryModel.value)
      const document = fixed ? { model: { providerId: fixed.providerId, modelId: fixed.modelId } } : {}
      const next = await connection.client.call("settings.edit", { source: "auxiliary-model", scope: "user", expectedRevision: auxiliary.value.revision, document, clear: [] }, readAuxiliaryModelSettings)
      if (!mounted) return
      auxiliary.value = next
    }
    if (reply.value && replyLanguage.value !== reply.value.language) {
      const next = await connection.client.call("settings.edit", { source: "reply-language", scope: "user", expectedRevision: reply.value.revision, document: replyLanguage.value ? { language: replyLanguage.value } : {}, clear: [] }, readReplyLanguageSettings)
      if (!mounted) return
      reply.value = next
    }
    if (style.value && outputStyle.value !== style.value.style) {
      const next = await connection.client.call("settings.edit", { source: "output-style", scope: "user", expectedRevision: style.value.revision, document: outputStyle.value ? { style: outputStyle.value } : {}, clear: [] }, readOutputStyleSettings)
      if (!mounted) return
      style.value = next
    }
    if (shell.value && shellPath.value !== (shell.value.executablePath ?? "")) {
      const next = await connection.client.call("host.exec_shell.update", { expectedRevision: shell.value.revision, ...(shellPath.value ? { executablePath: shellPath.value } : {}) }, readExecShell)
      if (!mounted) return
      shell.value = next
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
reloadSettingsOnReconnect(connection, load, anyWriting)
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
    <p v-if="warnings.length > 0" class="ui-banner settings-banner efficiency-warnings" data-tone="warning" role="status">{{ warnings.join(" · ") }}</p>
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
          <button v-if="cheapestKey !== undefined && memberModel !== cheapestKey" type="button" class="ui-chip agent-cheapest-chip" :disabled="busy || !connection.supports('collaboration.set_model_policy')" @click="useCheapestMember">{{ cheapestChipLabel }}</button>
        </div>
        <UiSelect v-model="memberModel" :options="memberModelOptions" size="md" searchable aria-labelledby="agent-subagent-policy" aria-describedby="agent-subagent-note" :disabled="busy || !connection.supports('collaboration.set_model_policy')" @change="apply" />
      </section>
      <section v-if="auxiliary" class="settings-control-line" aria-labelledby="agent-auxiliary-model">
        <div class="settings-control-label">
          <h3 id="agent-auxiliary-model">{{ s('Auxiliary model', '辅助模型') }}</h3>
          <p id="agent-auxiliary-note">{{ s('Session titles, auto review, and optional side analysis.', '用于会话标题、自动审批及辅助分析。') }}</p>
          <button v-if="cheapestKey !== undefined && auxiliaryModel !== cheapestKey" type="button" class="ui-chip agent-cheapest-chip" :disabled="busy || !connection.supports('settings.edit')" @click="useCheapestAuxiliary">{{ cheapestChipLabel }}</button>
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
    <section v-if="loaded && boost" class="settings-panel efficiency-panel" aria-labelledby="agent-intelligence-boost">
      <div class="settings-control-line efficiency-intro">
        <div class="settings-control-label">
          <h3 id="agent-intelligence-boost">{{ s('Intelligence Boost', '智能增幅') }}</h3>
          <p>{{ s('Harness-level verification gates, independent Critic self-review, auto-diagnostics, and anti-context-rot controls that elevate any model’s agent intelligence (especially fast 1M-context models such as DeepSeek-V4.1-Flash).', '通过完成前验证门控、独立 Critic 复核、编辑后即时诊断与长上下文防腐，从 Harness 层全面提升任意模型（尤其是 DeepSeek-V4.1-Flash 等高吞吐模型）的 Agent 智能表现。') }}</p>
        </div>
        <div class="ui-segmented efficiency-presets" role="group" :aria-label="s('Intelligence boost level', '智能增幅档位')">
          <button v-for="option in boostLevelOptions" :key="option.value" type="button" :aria-pressed="boost.level === option.value" :disabled="boostBusy || !connection.supports('settings.edit')" @click="chooseBoostLevel(option.value)">{{ option.label }}</button>
        </div>
      </div>
      <p v-if="boostError" class="ui-banner efficiency-error" data-tone="danger" role="alert">{{ boostError }}</p>
      <template v-if="boost.level !== 'off'">
        <section class="settings-control-line" data-control="switch" aria-labelledby="boost-pre-completion">
          <div class="settings-control-label">
            <h3 id="boost-pre-completion">{{ s('Pre-completion verification gate', '完成前验证门控') }}</h3>
            <p>{{ s('Pauses premature completion when code edits lack a passing build/test check, LSP/syntax errors remain unresolved, or active checklist items are unfinished.', '在代码改动缺少实测构建/测试验证、存在未解 LSP/语法报错或任务清单未闭环时自动拦截并要求补验。') }}</p>
          </div>
          <button type="button" role="switch" class="ui-switch" :aria-checked="boost.preCompletionGate" aria-labelledby="boost-pre-completion" :disabled="boostBusy || !connection.supports('settings.edit')" @click="toggleBoostFlag('preCompletionGate')" />
        </section>
        <section v-if="boost.preCompletionGate" class="settings-control-line" data-control="switch" aria-labelledby="boost-spec-gate">
          <div class="settings-control-label">
            <h3 id="boost-spec-gate">{{ s('Acceptance checklist & behavioral probe', '需求验收清单与行为探针') }}</h3>
            <p>{{ s('Cross-checks explicit requirements, blocks unverified pass claims, and requires targeted tests or behavioral probes in Max Ultra instead of build-only checks.', '提取需求清单逐条核验、拦截虚报通过断言，并在极限超频下要求通过行为单测/验证探针而非仅编译检查。') }}</p>
          </div>
          <button type="button" role="switch" class="ui-switch" :aria-checked="boost.specVerificationGate" aria-labelledby="boost-spec-gate" :disabled="boostBusy || !connection.supports('settings.edit')" @click="toggleBoostFlag('specVerificationGate')" />
        </section>
        <section class="settings-control-line" data-control="switch" aria-labelledby="boost-critic-review">
          <div class="settings-control-label">
            <h3 id="boost-critic-review">{{ s('Independent Critic verifier', '独立 Critic 自检复核') }}</h3>
            <p>{{ s('Runs a fresh-perspective audit on diffs and conclusions to catch missed requirements, edge-case bugs, and unverified claims before final delivery (Max Ultra audits every code edit and allows up to 2 repair rounds).', '以独立审查视角复核代码改动与结论，在交付前拦截漏项、边界 Bug 与未证实断言（极限超频对每次代码改动复核，最多 2 轮修复）。') }}</p>
          </div>
          <button type="button" role="switch" class="ui-switch" :aria-checked="boost.criticReview" aria-labelledby="boost-critic-review" :disabled="boostBusy || !connection.supports('settings.edit')" @click="toggleBoostFlag('criticReview')" />
        </section>
        <section v-if="boost.criticReview" class="settings-control-line" aria-labelledby="boost-critic-model">
          <div class="settings-control-label">
            <h3 id="boost-critic-model">{{ s('Critic verifier model', 'Critic 独立审查模型') }}</h3>
            <p>{{ s('Optionally route Critic audits and Best-of-N judging to a stronger heterogeneous model to break same-model blind spots while keeping fast models for execution.', '可单独为 Critic 审查与 Best-of-N 裁判指定更强的异构旗舰模型，打破同源盲区的同时保留低价高速主执行模型。') }}</p>
          </div>
          <UiSelect :model-value="currentCriticModel" :options="criticModelOptions" size="md" searchable aria-labelledby="boost-critic-model" :disabled="boostBusy || !connection.supports('settings.edit')" @change="chooseCriticModel" />
        </section>
        <section v-if="boost.criticReview" class="settings-control-line" data-control="switch" aria-labelledby="boost-tool-critic">
          <div class="settings-control-label">
            <h3 id="boost-tool-critic">{{ s('Tool-enabled read-only Critic', '工具化只读 Critic 审查') }}</h3>
            <p>{{ s('Equips Critic with sandboxed read-only file, code-search, and git-diff tools so it inspects real callers, types, and full files beyond the 20K diff summary.', '为 Critic 配备受控只读读文件、搜代码与查 Diff 工具，使其突破 20K 摘要截断，真实追查调用链与契约回归。') }}</p>
          </div>
          <button type="button" role="switch" class="ui-switch" :aria-checked="boost.toolEnabledCritic" aria-labelledby="boost-tool-critic" :disabled="boostBusy || !connection.supports('settings.edit')" @click="toggleBoostFlag('toolEnabledCritic')" />
        </section>
        <section class="settings-control-line" data-control="switch" aria-labelledby="boost-auto-escalation">
          <div class="settings-control-label">
            <h3 id="boost-auto-escalation">{{ s('Auto-escalation root-cause rescue', '卡壳自动升级与排错救援') }}</h3>
            <p>{{ s('When consecutive build/test failures stall the session (≥ 2 failures), invokes an independent tool-enabled debugger to diagnose root cause and advise clean rollback.', '当连续编译/测试失败 ≥ 2 次陷入修补死循环时，自动召唤独立工具化排错顾问定位根因并给出回滚与修复方案。') }}</p>
          </div>
          <button type="button" role="switch" class="ui-switch" :aria-checked="boost.autoEscalation" aria-labelledby="boost-auto-escalation" :disabled="boostBusy || !connection.supports('settings.edit')" @click="toggleBoostFlag('autoEscalation')" />
        </section>
        <section v-if="boost.autoEscalation" class="settings-control-line" aria-labelledby="boost-escalation-model">
          <div class="settings-control-label">
            <h3 id="boost-escalation-model">{{ s('Escalation rescue model', '自动升级救援模型') }}</h3>
            <p>{{ s('Optional flagship model used exclusively when Auto-Escalation triggers; defaults to Critic model or session model.', '仅在触发卡壳自动升级时调用的强模型；留空则复用 Critic 模型或当前会话模型。') }}</p>
          </div>
          <UiSelect :model-value="currentEscalationModel" :options="escalationModelOptions" size="md" searchable aria-labelledby="boost-escalation-model" :disabled="boostBusy || !connection.supports('settings.edit')" @change="chooseEscalationModel" />
        </section>
        <section class="settings-control-line" aria-labelledby="boost-best-of-n">
          <div class="settings-control-label">
            <h3 id="boost-best-of-n">{{ s('Parallel worktree solving (Best-of-N)', '多 Worktree 并行求解（Best-of-N）') }}</h3>
            <p>{{ s('On complex Git tasks, spawns N isolated worktree candidates with distinct strategies, verifies them identically in parallel via evaluate_candidates, and merges the winner.', '在复杂 Git 编码任务中并行启动 N 个隔离 worktree 候选方案，通过 evaluate_candidates 同口径实测与评审择优后自动合入胜出分支。') }}</p>
          </div>
          <div class="ui-segmented efficiency-presets" role="group" :aria-labelledby="'boost-best-of-n'">
            <button v-for="option in bestOfNOptions" :key="option.value" type="button" :aria-pressed="boost.bestOfN === option.value" :disabled="boostBusy || !connection.supports('settings.edit')" @click="chooseBestOfN(option.value)">{{ option.label }}</button>
          </div>
        </section>
        <section class="settings-control-line" data-control="switch" aria-labelledby="boost-smart-ceiling">
          <div class="settings-control-label">
            <h3 id="boost-smart-ceiling">{{ s('Anti-context-rot ceiling', '超大窗口上下文防腐') }}</h3>
            <p>{{ s('Automatically keeps 512K+ huge-window models (such as 1M Flash) focused via structured working-memory compaction (~220K in Balanced, ~190K in Max Ultra) when auto-compact window is set to Follow model.', '当自动压缩窗口为「跟随模型」时，为 512K+ 超大窗口模型（如 1M Flash）启用结构化工作内存压缩上限（均衡约 220K、极限超频约 190K），防止长对话注意力衰减。') }}</p>
          </div>
          <button type="button" role="switch" class="ui-switch" :aria-checked="boost.smartContextCeiling" aria-labelledby="boost-smart-ceiling" :disabled="boostBusy || !connection.supports('settings.edit')" @click="toggleBoostFlag('smartContextCeiling')" />
        </section>
        <section class="settings-control-line" data-control="switch" aria-labelledby="boost-model-guidance">
          <div class="settings-control-label">
            <h3 id="boost-model-guidance">{{ s('Model-aware engineering protocol', '模型特化认知引导') }}</h3>
            <p>{{ s('Injects impact mapping, hypothesis-driven debugging, instant steer fidelity, and Flash anti-premature-stopping discipline plus bundled model guide prompts.', '注入全影响面检索、假设驱动排错、即时纠偏响应、Flash 防过早收敛纪律以及内置模型指南提示词。') }}</p>
          </div>
          <button type="button" role="switch" class="ui-switch" :aria-checked="boost.modelAwareGuidance" aria-labelledby="boost-model-guidance" :disabled="boostBusy || !connection.supports('settings.edit')" @click="toggleBoostFlag('modelAwareGuidance')" />
        </section>
      </template>
    </section>
    <section v-if="loaded" class="settings-panel efficiency-panel" aria-labelledby="agent-efficiency">
      <div class="settings-control-line efficiency-intro">
        <div class="settings-control-label">
          <h3 id="agent-efficiency">{{ s('Efficiency & Cost', '效率与成本') }}</h3>
          <p>{{ s('One-click presets and cost controls for new sessions and subagents. Changes apply immediately.', '一键预设与成本控制，对新会话和子代理立即生效。') }}</p>
        </div>
        <div v-if="efficiency" class="ui-segmented efficiency-presets" role="group" :aria-label="s('Efficiency preset', '效率预设')">
          <button v-for="option in efficiencyPresetOptions" :key="option.value" type="button" :aria-pressed="currentEfficiencyPreset === option.value" :disabled="efficiencyBusy || !connection.supports('settings.edit')" @click="chooseEfficiencyPreset(option.value)">{{ option.label }}</button>
        </div>
      </div>
      <p v-if="efficiencyError" class="ui-banner efficiency-error" data-tone="danger" role="alert">{{ efficiencyError }}</p>
      <template v-if="efficiency">
        <section class="settings-control-line" aria-labelledby="agent-cache-retention">
          <div class="settings-control-label">
            <h3 id="agent-cache-retention">{{ s('Prompt cache retention', 'Prompt 缓存保留') }}</h3>
            <p>{{ s('Extended keeps prompt caches longer: Anthropic 1 hour and OpenAI 24 hours, instead of 5 minutes.', '扩展保留让 Prompt 缓存保存更久：Anthropic 1 小时、OpenAI 24 小时，而不是 5 分钟。') }}</p>
          </div>
          <UiSelect :model-value="efficiency.cacheRetention" :options="efficiencyOptions" size="md" aria-labelledby="agent-cache-retention" :disabled="efficiencyBusy || !connection.supports('settings.edit')" @change="chooseCacheRetention" />
        </section>
        <section class="settings-control-line" aria-labelledby="agent-auto-compact-window">
          <div class="settings-control-label">
            <h3 id="agent-auto-compact-window">{{ s('Default auto-compact window', '默认自动压缩窗口') }}</h3>
            <p>{{ s('New sessions compact as if the model’s window were this size. A window the model cannot accept is ignored.', '新会话按这个大小提前压缩上下文；模型无法接受的窗口会自动忽略。') }}</p>
          </div>
          <UiSelect :model-value="String(efficiencyWindow)" :options="efficiencyWindowOptions" size="md" aria-labelledby="agent-auto-compact-window" :disabled="efficiencyBusy || !connection.supports('settings.edit')" @change="chooseEfficiencyWindow" />
        </section>
        <section class="settings-control-line" aria-labelledby="agent-subagent-effort">
          <div class="settings-control-label">
            <h3 id="agent-subagent-effort">{{ s('Subagent reasoning effort', '子代理思考强度') }}</h3>
            <p>{{ s('Caps reasoning effort for new collaboration members so cheaper models are not run at the leader’s highest effort.', '限制新协作成员的思考强度，避免用最高强度跑便宜模型。') }}</p>
          </div>
          <UiSelect :model-value="efficiency.subagentEffort" :options="subagentEffortOptions" size="md" aria-labelledby="agent-subagent-effort" :disabled="efficiencyBusy || !connection.supports('settings.edit')" @change="chooseSubagentEffort" />
        </section>
      </template>
      <section class="settings-control-line" data-control="switch" aria-labelledby="agent-prompt-suggestion">
        <div class="settings-control-label">
          <h3 id="agent-prompt-suggestion">{{ s('Suggest the next message', '下一条消息建议') }}</h3>
          <p>{{ s('After a reply, the empty composer offers what you might send next. Turning it off saves one model request per turn.', '回复结束后，空输入框会显示下一条建议；关闭后每轮减少 1 次模型请求。') }}</p>
          <p v-if="promptSuggestion.error" class="ui-field-hint" data-tone="danger" role="alert">{{ promptSuggestion.error }}</p>
          <p v-if="promptSuggestion.setting === undefined && promptSuggestion.error === ''" class="ui-field-hint">{{ s('This server does not expose the suggestion setting.', '此服务器未提供建议设置。') }}</p>
        </div>
        <button type="button" role="switch" class="ui-switch" :aria-checked="promptSuggestion.setting?.enabled === true" aria-labelledby="agent-prompt-suggestion" :disabled="efficiencyBusy || promptSuggestion.setting === undefined" @click="togglePromptSuggestion" />
      </section>
    </section>
  </article>
</template>

<style scoped>
.agent-workspaces { display: flex; flex-basis: 100%; flex-wrap: wrap; align-items: center; gap: var(--space-1); }
.agent-workspaces-label { margin-right: var(--space-1); color: var(--muted-foreground); font-size: var(--text-xs); }
.agent-cheapest-chip { margin-top: var(--space-2); border-color: color-mix(in oklab, var(--primary) 30%, var(--border)); background: var(--primary-soft); color: var(--primary-ink); }
.efficiency-presets { flex: none; }
.efficiency-presets > button[aria-pressed="true"]:disabled { opacity: 1; cursor: default; }
.efficiency-error { margin: var(--space-3) var(--space-5); }
.efficiency-warnings { margin-bottom: var(--space-4); }
</style>
