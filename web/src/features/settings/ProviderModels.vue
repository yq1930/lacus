<script setup lang="ts">
import { computed, onBeforeUnmount, ref, watch } from "vue"
import { useI18n } from "vue-i18n"
import { Plus, Search, X } from "lucide-vue-next"
import ConfirmDialog from "../../components/ConfirmDialog.vue"
import UiSelect, { type UiSelectOption } from "../../components/UiSelect.vue"
import { settingsMessages } from "../../i18n/settings"
import { RpcError } from "../../rpc/client"
import { readManagement, type ManagementModel, type ManagementProvider } from "../../rpc/management"
import { readAck } from "../../rpc/read"
import type { ProviderModel } from "../../rpc/protocol"
import { useConnectionStore } from "../../stores/connection"
import { useModelsStore } from "../../stores/models"
import { useSettingsText } from "../../i18n/settings-general"
import { formatModelPriceMeta, formatModelPriceTooltip, type ModelPriceLabels } from "../session/composer/model-meta"
import { messageFrom } from "./context"

const props = defineProps<{ provider: ManagementProvider }>()
const emit = defineEmits<{ updated: [provider: ManagementProvider] }>()
const dirty = defineModel<boolean>("dirty", { default: false })
const { t } = useI18n({ messages: settingsMessages })
const s = useSettingsText()
const connection = useConnectionStore()
const query = ref("")
const editing = ref(false)
const original = ref<ManagementModel>()
const modelId = ref("")
const name = ref("")
const context = ref<string | number>("")
const output = ref<string | number>("")
function numericText(value: string | number): string {
  return String(value ?? "").trim()
}
const tools = ref(true)
const vision = ref(false)
const reasoning = ref(false)
const efforts = ref("")
const effort = ref("")
const tier = ref("")
const endpoint = ref("")
const busy = ref(false)
const error = ref("")
const expectedVersion = ref<number | null>(null)
const baseline = ref("")
const confirm = ref<InstanceType<typeof ConfirmDialog>>()
let unmounted = false
onBeforeUnmount(() => { unmounted = true })
const models = computed(() => (props.provider.models ?? []).filter((m) => `${m.model.modelId} ${m.model.displayName}`.toLowerCase().includes(query.value.toLowerCase())))
const allowedEfforts = computed(() => {
  const list = [...(original.value?.model.metadata?.reasoning?.effortOptions ?? [])]
  if (original.value?.model.metadata?.reasoning?.off === true && !list.includes("none")) list.push("none")
  return list
})
const tiers = computed(() => original.value?.model.metadata?.serviceTier?.options ?? [])
const priceLabels = computed<ModelPriceLabels>(() => ({
  input: s("Input", "输入"),
  output: s("Output", "输出"),
  cacheRead: s("Cache read", "缓存读取"),
  cacheWrite: s("Cache write", "缓存写入"),
  contextWindow: s("Context window", "上下文窗口"),
  longContext: s("Long-context pricing from", "长上下文计费起点"),
  serviceTiers: s("Service tiers", "服务层级"),
}))
function priceModel(entry: ManagementModel["model"]): ProviderModel {
  return {
    id: entry.modelId,
    name: entry.displayName,
    contextWindow: entry.capabilities.contextWindow,
    maxOutputTokens: entry.capabilities.maxOutputTokens,
    price: entry.metadata?.price,
    longContextThreshold: entry.metadata?.longContextThreshold,
    serviceTiers: entry.metadata?.serviceTiers,
  }
}
function priceMeta(entry: ManagementModel): string | undefined {
  return formatModelPriceMeta(priceModel(entry.model))
}
function priceTooltip(entry: ManagementModel): string | undefined {
  return formatModelPriceTooltip(priceModel(entry.model), priceLabels.value)
}
function effortBadge(entry: ManagementModel): string | undefined {
  const value = props.provider.preferences[entry.model.modelId]?.reasoningEffort
  return value === undefined || value === "" ? undefined : `${t("effort")}: ${value}`
}
function tierBadge(entry: ManagementModel): string | undefined {
  const value = props.provider.preferences[entry.model.modelId]?.serviceTier
  return value === undefined || value === "" ? undefined : `${t("tier")}: ${value}`
}
const EXECUTABLE_ENDPOINTS = ["openai", "openai-response", "anthropic", "gemini"] as const
const endpointOptions = computed<UiSelectOption[]>(() => {
  const options: UiSelectOption[] = [
    { value: "", label: t("inherit") },
    ...EXECUTABLE_ENDPOINTS.map((kind) => ({ value: kind, label: kind })),
  ]
  if (endpoint.value !== "" && !(EXECUTABLE_ENDPOINTS as readonly string[]).includes(endpoint.value)) {
    options.push({ value: endpoint.value, label: `${endpoint.value} (${t("unavailable")})`, disabled: true })
  }
  return options
})
const effortOptions = computed<UiSelectOption[]>(() => [
  { value: "", label: t("inherit") },
  ...allowedEfforts.value.map((value) => ({ value, label: value })),
])
const tierOptions = computed<UiSelectOption[]>(() => [
  { value: "", label: t("inherit") },
  ...tiers.value.map((value) => ({ value, label: value })),
])
/** The model lacks a limit, so saving the suggested ones is a change on its own. */
const completing = computed(() => (original.value?.missingLimits.length ?? 0) > 0)
function snapshot(): string { return JSON.stringify([modelId.value, name.value, numericText(context.value), numericText(output.value), tools.value, vision.value, reasoning.value, efforts.value, effort.value, tier.value, endpoint.value]) }
watch(() => editing.value && snapshot() !== baseline.value, (value) => { dirty.value = value }, { flush: "sync" })
function syncForm(model?: ManagementModel): void {
  original.value = model
  modelId.value = model?.model.modelId ?? ""
  name.value = model?.model.displayName ?? ""
  // A model without both limits stays out of the model menu, so a missing one starts at a common size.
  context.value = model?.model.capabilities.contextWindow?.toString() ?? "128000"
  output.value = model?.model.capabilities.maxOutputTokens?.toString() ?? "8192"
  tools.value = model?.model.capabilities.toolCalling ?? true
  vision.value = model?.model.capabilities.vision ?? false
  reasoning.value = model?.model.capabilities.reasoning ?? false
  efforts.value = (model?.model.metadata?.reasoning?.effortOptions ?? []).join(", ")
  const preferences = model && props.provider.preferences[model.model.modelId]
  effort.value = preferences?.reasoningEffort ?? ""
  tier.value = preferences?.serviceTier ?? ""
  endpoint.value = model?.endpointOverride ?? ""
  expectedVersion.value = props.provider.version
  baseline.value = snapshot()
}
watch(() => props.provider.version, (version) => {
  if (!editing.value || dirty.value) return
  if (original.value === undefined) {
    expectedVersion.value = version
    return
  }
  const fresh = (props.provider.models ?? []).find((entry) => entry.model.modelId === original.value?.model.modelId)
  if (fresh !== undefined) syncForm(fresh)
})
function open(model?: ManagementModel): void {
  syncForm(model)
  error.value = ""
  editing.value = true
}
async function close(): Promise<void> {
  if (busy.value) return
  if (dirty.value && !await confirm.value?.open(t("discard"))) return
  if (unmounted) return
  editing.value = false
  dirty.value = false
}
async function mutate(method: string, params: Record<string, unknown>, version = props.provider.version): Promise<ManagementProvider> {
  const providerId = props.provider.providerId
  try {
    await connection.client.call(method, { providerId, expectedVersion: version, ...params }, readAck)
  } catch (cause) {
    if (unmounted) throw cause
    if (cause instanceof RpcError && cause.appError === "provider_conflict") {
      try {
        const view = await connection.client.call("provider.management", { providerId }, readManagement)
        if (unmounted) throw cause
        const fresh = view.providers.find((p) => p.providerId === providerId)
        if (fresh !== undefined) {
          emit("updated", fresh)
          if (editing.value) expectedVersion.value = fresh.version
        }
      } catch {
        // Keep the original conflict error.
      }
    }
    throw cause
  }
  if (unmounted) return props.provider
  const view = await connection.client.call("provider.management", { providerId }, readManagement)
  const updated = view.providers.find((p) => p.providerId === providerId)
  if (!updated) throw new Error(view.errors[0]?.message ?? t("unavailable"))
  if (unmounted) return updated
  emit("updated", updated)
  await useModelsStore().load(true)
  return updated
}
async function toggle(model: ManagementModel): Promise<void> {
  if (busy.value || unmounted) return
  busy.value = true
  error.value = ""
  try {
    const enabledIds = (props.provider.models ?? []).filter((m) => m.enabled !== (m.model.modelId === model.model.modelId)).map((m) => m.model.modelId)
    await mutate("provider.models.set_enabled", { modelIds: enabledIds })
  } catch (cause) { if (!unmounted) error.value = messageFrom(cause) }
  finally { if (!unmounted) busy.value = false }
}
async function remove(model: ManagementModel, reset: boolean): Promise<void> {
  const question = reset ? "resetConfirm" : model.source === "user" ? "modelDeleteConfirm" : "defaultModelDeleteConfirm"
  if (busy.value || !await confirm.value?.open(t(question), { confirmLabel: t(reset ? "reset" : "remove") })) return
  if (unmounted || busy.value || connection.phase !== "connected") return
  busy.value = true
  error.value = ""
  try { await mutate(reset ? "provider.models.reset" : "provider.models.delete", { modelId: model.model.modelId }) }
  catch (cause) { if (!unmounted) error.value = messageFrom(cause) }
  finally { if (!unmounted) busy.value = false }
}
/** A deleted default model comes back through a reset. */
async function restore(modelId: string): Promise<void> {
  if (busy.value || unmounted) return
  busy.value = true
  error.value = ""
  try { await mutate("provider.models.reset", { modelId }) }
  catch (cause) { if (!unmounted) error.value = messageFrom(cause) }
  finally { if (!unmounted) busy.value = false }
}
const REASONS: Record<string, string> = { provider_unavailable: "providerUnavailable", limits_undeclared: "limitsUndeclared" }
function reason(code: string): string {
  return REASONS[code] === undefined ? code : t(REASONS[code])
}
async function save(): Promise<void> {
  if (busy.value) return
  busy.value = true
  error.value = ""
  try {
    const existing = original.value
    const c = existing?.model.capabilities
    const edit: Record<string, unknown> = {}
    const contextText = numericText(context.value)
    const outputText = numericText(output.value)
    if (name.value !== existing?.model.displayName) edit.displayName = name.value
    if (contextText !== (c?.contextWindow?.toString() ?? "") && contextText) edit.contextWindow = Number(contextText)
    if (outputText !== (c?.maxOutputTokens?.toString() ?? "") && outputText) edit.maxOutputTokens = Number(outputText)
    if (tools.value !== c?.toolCalling) edit.toolCalling = tools.value
    if (vision.value !== c?.vision) edit.vision = vision.value
    const existingEfforts = (existing?.model.metadata?.reasoning?.effortOptions ?? []).join(", ")
    if (reasoning.value !== c?.reasoning || (reasoning.value && efforts.value !== existingEfforts)) {
      edit.reasoning = reasoning.value
        ? { supported: true, effortOptions: efforts.value.split(",").map((s) => s.trim()).filter(Boolean) }
        : { supported: false }
    }
    if (endpoint.value !== (existing?.endpointOverride ?? "")) edit.endpoint = endpoint.value ? { action: "set", value: endpoint.value } : { action: "clear" }
    const model = { modelId: modelId.value, displayName: name.value, status: "active", capabilities: { modalities: ["text"], toolCalling: tools.value, streaming: true, structuredOutput: true, vision: vision.value, audio: false, reasoning: reasoning.value, ...(contextText ? { contextWindow: Number(contextText) } : {}), ...(outputText ? { maxOutputTokens: Number(outputText) } : {}) }, ...(reasoning.value ? { metadata: { reasoning: { supported: true, effortOptions: efforts.value.split(",").map((s) => s.trim()).filter(Boolean) } } } : {}) }
    const currentPreferences = props.provider.preferences[modelId.value]
    if (!existing || Object.keys(edit).length) {
      const updated = await mutate(existing ? "provider.models.edit" : "provider.models.create", existing ? { modelId: modelId.value, edit } : { model }, expectedVersion.value)
      if (unmounted) return
      expectedVersion.value = updated.version
      const savedModel = (updated.models ?? []).find((entry) => entry.model.modelId === modelId.value)
      if (savedModel !== undefined) {
        original.value = savedModel
        const savedEfforts = (savedModel.model.metadata?.reasoning?.effortOptions ?? []).join(", ")
        const savedPrefs = updated.preferences[savedModel.model.modelId]
        baseline.value = JSON.stringify([
          savedModel.model.modelId,
          savedModel.model.displayName,
          savedModel.model.capabilities.contextWindow?.toString() ?? numericText(context.value),
          savedModel.model.capabilities.maxOutputTokens?.toString() ?? numericText(output.value),
          savedModel.model.capabilities.toolCalling,
          savedModel.model.capabilities.vision,
          savedModel.model.capabilities.reasoning,
          savedEfforts,
          savedPrefs?.reasoningEffort ?? "",
          savedPrefs?.serviceTier ?? "",
          savedModel.endpointOverride ?? "",
        ])
      }
    }
    if (existing && props.provider.actions.includes("preferences.update")) {
      const patch: Record<string, unknown> = {}
      if (effort.value !== (currentPreferences?.reasoningEffort ?? "")) patch.reasoningEffort = effort.value ? { action: "set", value: effort.value } : { action: "clear" }
      if (tier.value !== (currentPreferences?.serviceTier ?? "")) patch.serviceTier = tier.value ? { action: "set", value: tier.value } : { action: "clear" }
      if (Object.keys(patch).length) {
        const updated = await mutate("provider.preferences.update", { modelId: modelId.value, patch }, expectedVersion.value)
        if (unmounted) return
        expectedVersion.value = updated.version
      }
    }
    if (unmounted) return
    editing.value = false
    dirty.value = false
  } catch (cause) { if (!unmounted) error.value = messageFrom(cause) }
  finally { if (!unmounted) busy.value = false }
}
</script>

<template>
  <section>
    <ConfirmDialog ref="confirm" />
    <p class="settings-help models-note">{{ t("modelDescription") }}</p>
    <p v-if="error" class="ui-banner settings-banner" data-tone="danger" role="alert">{{ error }}</p>
    <form v-if="editing" class="settings-card settings-form" @submit.prevent="save">
      <div class="settings-list-toolbar"><h3>{{ t(original ? "edit" : "addModel") }}</h3><button class="ui-icon-button" data-variant="close" type="button" :disabled="busy" :aria-label="t('close')" @click="close"><X aria-hidden="true" /></button></div>
      <fieldset class="settings-form" :disabled="busy || connection.phase !== 'connected'" style="margin: 0; padding: 0; border: 0; min-width: 0">
        <label><span>{{ t("modelId") }}</span><input v-model="modelId" class="ui-field" required :readonly="!!original" /></label>
        <label><span>{{ t("name") }}</span><input v-model="name" class="ui-field" required /></label>
        <div class="settings-grid"><label><span>{{ t("context") }}</span><input v-model="context" class="ui-field" type="number" min="1" step="1" required :placeholder="t('unknownLimits')" /></label><label><span>{{ t("output") }}</span><input v-model="output" class="ui-field" type="number" min="1" step="1" required :placeholder="t('unknownLimits')" /></label></div>
        <div class="settings-inline-actions"><label class="ui-choice"><input v-model="tools" class="ui-check" type="checkbox" /><span>{{ t("tools") }}</span></label><label class="ui-choice"><input v-model="vision" class="ui-check" type="checkbox" /><span>{{ t("vision") }}</span></label><label class="ui-choice"><input v-model="reasoning" class="ui-check" type="checkbox" /><span>{{ t("reasoning") }}</span></label></div>
        <label v-if="reasoning"><span>{{ t("effort") }}</span><input v-model="efforts" class="ui-field" placeholder="low, medium, high" /></label>
        <label v-if="original && provider.connection?.driverKind === 'new-api-router'"><span>{{ t("endpoint") }}</span><UiSelect v-model="endpoint" :options="endpointOptions" size="md" :aria-label="t('endpoint')" /></label>
      </fieldset>
      <template v-if="original && provider.actions.includes('preferences.update') && (allowedEfforts.length || tiers.length)">
        <h3>{{ t("preferences") }}</h3><div class="settings-grid"><label v-if="allowedEfforts.length"><span>{{ t("effort") }}</span><UiSelect v-model="effort" :options="effortOptions" size="md" :aria-label="t('effort')" :disabled="busy || connection.phase !== 'connected'" /></label><label v-if="tiers.length"><span>{{ t("tier") }}</span><UiSelect v-model="tier" :options="tierOptions" size="md" :aria-label="t('tier')" :disabled="busy || connection.phase !== 'connected'" /></label></div>
      </template>
      <footer class="settings-actions settings-savebar"><button class="ui-button" data-variant="secondary" type="button" :disabled="busy" @click="close">{{ t("cancel") }}</button><button class="ui-button" data-variant="primary" type="submit" :disabled="busy || !(dirty || completing) || connection.phase !== 'connected'">{{ busy ? t("saving") : t("save") }}</button></footer>
    </form>
    <template v-else>
      <div class="settings-list-toolbar">
        <label class="ui-field-wrap"><Search aria-hidden="true" /><input v-model="query" class="ui-field" type="search" :placeholder="t('searchModels')" :aria-label="t('searchModels')" /></label>
        <button v-if="provider.actions.includes('models.create')" class="ui-button" data-variant="secondary" type="button" :disabled="busy || provider.version === null" @click="open()"><Plus aria-hidden="true" />{{ t("addModel") }}</button>
      </div>
      <div class="provider-models">
        <div v-for="entry in models" :key="entry.model.modelId" class="settings-row">
          <button v-if="entry.actions.includes('set_enabled')" type="button" role="switch" class="ui-switch" :aria-checked="entry.enabled" :aria-label="`${t('enabled')} ${entry.model.displayName}`" :disabled="busy || connection.phase !== 'connected'" @click="toggle(entry)" />
          <div class="settings-row-main">
            <strong>{{ entry.model.displayName }}</strong><small>{{ entry.model.modelId }}</small>
            <div v-if="priceMeta(entry) || effortBadge(entry) || tierBadge(entry)" class="provider-model-flags">
              <small v-if="priceMeta(entry)" class="provider-model-price" :title="priceTooltip(entry)">{{ priceMeta(entry) }}</small>
              <span v-if="effortBadge(entry)" class="ui-badge" data-size="sm">{{ effortBadge(entry) }}</span>
              <span v-if="tierBadge(entry)" class="ui-badge" data-size="sm" data-tone="primary">{{ tierBadge(entry) }}</span>
            </div>
            <small v-if="entry.unavailableReason">{{ reason(entry.unavailableReason) }}</small><small v-else>{{ entry.model.capabilities.contextWindow?.toLocaleString() ?? t('unknownLimits') }} · {{ entry.source }}</small>
          </div>
          <div class="settings-inline-actions"><button v-if="entry.actions.includes('edit')" class="ui-button" data-variant="ghost" data-size="sm" :disabled="busy" @click="open(entry)">{{ t("edit") }}</button><button v-if="entry.actions.includes('reset')" class="ui-button" data-variant="ghost" data-size="sm" :disabled="busy || connection.phase !== 'connected'" @click="remove(entry, true)">{{ t("reset") }}</button><button v-if="entry.actions.includes('delete')" class="ui-button" data-variant="danger-ghost" data-size="sm" :disabled="busy || connection.phase !== 'connected'" @click="remove(entry, false)">{{ t("remove") }}</button></div>
        </div>
      </div>
      <p v-if="!models.length" class="settings-empty">{{ t(query ? 'noResults' : 'noModels') }}</p>
      <template v-if="provider.removedModels.length">
        <h3 class="removed-models-title">{{ t("removedModels") }}</h3>
        <div class="provider-models">
          <div v-for="removed in provider.removedModels" :key="removed.modelId" class="settings-row">
            <div class="settings-row-main"><strong>{{ removed.displayName }}</strong><small>{{ removed.modelId }}</small></div>
            <div class="settings-inline-actions"><button class="ui-button" data-variant="ghost" data-size="sm" :disabled="busy || connection.phase !== 'connected'" @click="restore(removed.modelId)">{{ t("restore") }}</button></div>
          </div>
        </div>
      </template>
    </template>
  </section>
</template>

<style scoped>
.models-note { margin: 0 0 var(--space-4); }
.removed-models-title { margin: var(--space-6) 0 var(--space-2); font-size: var(--text-md); font-weight: var(--weight-medium); }
.provider-model-flags { display: flex; flex-wrap: wrap; align-items: center; gap: 4px 8px; }
.provider-model-price { color: var(--muted-foreground); font-family: var(--font-mono); font-size: var(--text-2xs); font-variant-numeric: tabular-nums; }
</style>
