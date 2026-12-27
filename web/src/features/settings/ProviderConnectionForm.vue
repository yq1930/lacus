<script setup lang="ts">
import { computed, onBeforeUnmount, ref, watch } from "vue"
import { useI18n } from "vue-i18n"
import { ChevronRight, Plus, X } from "lucide-vue-next"
import UiSelect, { type UiSelectOption } from "../../components/UiSelect.vue"
import { settingsMessages } from "../../i18n/settings"
import { readManagementProvider, readProbe, type ManagementProvider, type ManagementView, type ModelEntry } from "../../rpc/management"
import { RpcError } from "../../rpc/client"
import { useConnectionStore } from "../../stores/connection"
import { useModelsStore } from "../../stores/models"
import { messageFrom } from "./context"

const props = defineProps<{ provider?: ManagementProvider; drivers: ManagementView["drivers"] }>()
const emit = defineEmits<{ saved: [provider: ManagementProvider]; reload: [] }>()
const dirty = defineModel<boolean>("dirty", { default: false })
const { t } = useI18n({ messages: settingsMessages })
const connection = useConnectionStore()
const id = ref("")
const name = ref("")
const driver = ref("openai-compatible")
const auth = ref("bearer")
const authHeader = ref("Authorization")
const prefix = ref("Bearer ")
const baseUrl = ref("")
const key = ref("")
const clearKey = ref(false)
const accessKey = ref("")
const sessionToken = ref("")
const proxy = ref("")
const timeout = ref<string | number>("")
const enabled = ref(true)
const models = ref("")
/** The limits the listed models get where they declare none; a model without them stays out of the model menu. */
const CONTEXT_LIMIT = "128000"
const OUTPUT_LIMIT = "8192"
const contextLimit = ref<string | number>(CONTEXT_LIMIT)
const outputLimit = ref<string | number>(OUTPUT_LIMIT)
function numericText(value: string | number): string {
  return String(value ?? "").trim()
}
const headers = ref<{ name: string; value: string; remove: boolean; existing: boolean }[]>([])
const saving = ref(false)
const error = ref("")
const conflict = ref(false)
const probed = ref<ModelEntry[]>()
const baseline = ref("")
const version = ref<number | null>(null)
let mounted = true
const accountOwned = computed(() => !!props.provider && props.provider.credentialAuthority !== "static")
const authTypes = computed(() => props.drivers.find((d) => d.driverKind === driver.value)?.authTypes ?? [])
const driverOptions = computed<UiSelectOption[]>(() => props.drivers.map((d) => ({ value: d.driverKind, label: d.driverKind })))
const authOptions = computed<UiSelectOption[]>(() => authTypes.value.map((kind) => ({ value: kind, label: kind })))
function effectiveHeaders() {
  return headers.value
    .filter((h) => h.existing || h.name.trim() !== "" || h.value !== "")
    .map((h) => ({ name: h.existing ? h.name : h.name.trim(), value: h.value, remove: h.remove, existing: h.existing }))
}
function snapshot(): string { return JSON.stringify([id.value, name.value, driver.value, auth.value, authHeader.value, prefix.value, baseUrl.value, key.value, clearKey.value, accessKey.value, sessionToken.value, proxy.value, numericText(timeout.value), enabled.value, models.value, numericText(contextLimit.value), numericText(outputLimit.value), effectiveHeaders()]) }
function adopt(): void {
  const p = props.provider, c = p?.connection
  id.value = p?.providerId ?? crypto.randomUUID()
  name.value = p?.displayName ?? ""
  driver.value = c?.driverKind ?? "openai-compatible"
  auth.value = c?.auth.type ?? "bearer"
  authHeader.value = c?.auth.headerName ?? "Authorization"
  prefix.value = c?.auth.prefix ?? "Bearer "
  baseUrl.value = c?.baseUrl ?? ""
  key.value = ""
  clearKey.value = false
  accessKey.value = ""
  sessionToken.value = ""
  proxy.value = c?.proxyUrl ?? ""
  timeout.value = c?.timeoutMs?.toString() ?? ""
  enabled.value = p?.enabled ?? true
  models.value = ""
  contextLimit.value = CONTEXT_LIMIT
  outputLimit.value = OUTPUT_LIMIT
  headers.value = (c?.headerNames ?? []).map((name) => ({ name, value: "", remove: false, existing: true }))
  version.value = p?.version ?? null
  baseline.value = snapshot()
  dirty.value = false
  conflict.value = false
}
watch(() => props.provider, () => { if (!dirty.value) adopt() }, { immediate: true })
watch(snapshot, (current) => { dirty.value = current !== baseline.value })
watch(driver, () => { if (!props.provider && !authTypes.value.includes(auth.value)) auth.value = authTypes.value[0] ?? "anonymous" })
/** Bedrock keys typed without their pair, which the server would refuse as a whole. */
function awsIncomplete(): boolean {
  return auth.value === "aws_bedrock" && !clearKey.value && (accessKey.value !== "" || key.value !== "" || sessionToken.value !== "") && (accessKey.value === "" || key.value === "")
}
function headersIncomplete(): boolean {
  if (accountOwned.value) return false
  return headers.value.some((h) => !h.existing && !h.remove && ((h.name.trim() === "") !== (h.value === "")))
}
function credential(): Record<string, unknown> | undefined {
  if (clearKey.value) return { action: "clear" }
  if (auth.value === "aws_bedrock" && (accessKey.value || key.value || sessionToken.value)) return { action: "set_aws", value: { accessKeyId: accessKey.value, secretAccessKey: key.value, ...(sessionToken.value ? { sessionToken: sessionToken.value } : {}) } }
  return key.value ? { action: "set", value: key.value } : undefined
}
function patch(): Record<string, unknown> {
  const p = props.provider!, c = p.connection
  const changes: Record<string, unknown> = {}
  if (p.source === "custom" && name.value !== p.displayName) changes.displayName = name.value
  if (!accountOwned.value) {
    if (baseUrl.value !== c?.baseUrl) changes.baseUrl = baseUrl.value
    const secret = credential()
    if (secret) changes.credential = secret
    const updates = headers.value.flatMap((h) => {
      if (h.remove && h.existing) return [{ action: "remove", name: h.name }]
      const headerName = h.existing ? h.name : h.name.trim()
      return !h.remove && headerName !== "" && h.value !== "" ? [{ action: "set", name: headerName, value: h.value }] : []
    })
    if (updates.length) changes.headers = updates
  }
  if (enabled.value !== p.enabled) changes.enabled = enabled.value
  const network: Record<string, unknown> = {}
  const timeoutText = numericText(timeout.value)
  if (proxy.value !== (c?.proxyUrl ?? "")) network.proxy = proxy.value ? { action: "set", value: proxy.value } : { action: "clear" }
  if (timeoutText !== (c?.timeoutMs?.toString() ?? "")) network.timeoutMs = timeoutText ? { action: "set", value: Number(timeoutText) } : { action: "clear" }
  if (Object.keys(network).length) changes.network = network
  return changes
}
function newConnection(): Record<string, unknown> {
  const timeoutText = numericText(timeout.value)
  return {
    driverKind: driver.value, baseUrl: baseUrl.value,
    auth: { type: auth.value, ...(["api_key", "custom_header"].includes(auth.value) ? { headerName: authHeader.value } : {}), ...(auth.value === "api_key" ? { prefix: prefix.value } : {}) },
    ...(credential() ? { credential: credential() } : {}),
    headers: Object.fromEntries(headers.value.flatMap((h) => {
      const headerName = h.name.trim()
      return !h.remove && headerName !== "" && h.value !== "" ? [[headerName, h.value] as const] : []
    })),
    ...(proxy.value || timeoutText ? { network: { ...(proxy.value ? { proxy: proxy.value } : {}), ...(timeoutText ? { timeoutMs: Number(timeoutText) } : {}) } } : {}),
  }
}
async function save(): Promise<void> {
  if (saving.value || connection.phase !== "connected" || conflict.value) return
  if (awsIncomplete()) {
    error.value = t("awsPair")
    return
  }
  if (headersIncomplete()) {
    error.value = t("headerIncomplete")
    return
  }
  if (!validateTimeout()) return
  const p = props.provider
  const changes = p ? patch() : undefined
  if (p && Object.keys(changes ?? {}).length === 0) {
    dirty.value = false
    baseline.value = snapshot()
    return
  }
  saving.value = true
  error.value = ""
  try {
    const requestedModels = [...new Set(models.value.split(/[\n,]/).map((v) => v.trim()).filter(Boolean))]
    const entries: ModelEntry[] = requestedModels.map((modelId) => probed.value?.find((m) => m.modelId === modelId) ?? { modelId, displayName: modelId, status: "active", capabilities: { modalities: ["text"], toolCalling: true, streaming: true, structuredOutput: true, vision: false, audio: false, reasoning: false } })
      .map(({ metadata: _metadata, ...entry }) => ({ ...entry, capabilities: { ...entry.capabilities, contextWindow: entry.capabilities.contextWindow ?? Number(numericText(contextLimit.value)), maxOutputTokens: entry.capabilities.maxOutputTokens ?? Number(numericText(outputLimit.value)) } }))
    const result = await connection.client.call(p ? "provider.update" : "provider.create", p ? { providerId: p.providerId, expectedVersion: version.value, patch: changes } : { providerId: id.value, displayName: name.value, enabled: enabled.value, connection: newConnection(), models: entries }, readManagementProvider)
    if (!mounted) return
    key.value = ""
    accessKey.value = ""
    sessionToken.value = ""
    headers.value = headers.value
      .filter((h) => !h.remove && (h.existing || (h.name.trim() !== "" && h.value !== "")))
      .map((h) => ({ name: h.existing ? h.name : h.name.trim(), value: "", remove: false, existing: true }))
    dirty.value = false
    baseline.value = snapshot()
    emit("saved", result)
    await useModelsStore().load(true)
  } catch (cause) {
    if (!mounted) return
    conflict.value = cause instanceof RpcError && cause.appError === "provider_conflict"
    error.value = conflict.value ? t("conflict") : messageFrom(cause)
  } finally { if (mounted) saving.value = false }
}
function validateTimeout(): boolean {
  const timeoutValue = numericText(timeout.value)
  const timeoutNumber = Number(timeoutValue)
  if (timeoutValue !== "" && (!/^\d+$/.test(timeoutValue) || !Number.isSafeInteger(timeoutNumber) || timeoutNumber <= 0)) {
    error.value = t("timeoutInvalid")
    return false
  }
  return true
}
async function probe(): Promise<void> {
  if (saving.value || connection.phase !== "connected") return
  if (awsIncomplete()) {
    error.value = t("awsPair")
    return
  }
  if (headersIncomplete()) {
    error.value = t("headerIncomplete")
    return
  }
  if (!validateTimeout()) return
  saving.value = true
  error.value = ""
  try {
    const result = await connection.client.call("provider.probe", { providerId: props.provider?.providerId ?? id.value, connection: props.provider ? patch() : newConnection() }, readProbe)
    if (!mounted) return
    probed.value = result
    if (!props.provider && models.value === "") models.value = probed.value.map((m) => m.modelId).join("\n")
  } catch (cause) { if (mounted) error.value = messageFrom(cause) }
  finally { if (mounted) saving.value = false }
}
onBeforeUnmount(() => {
  mounted = false
  key.value = ""
  accessKey.value = ""
  sessionToken.value = ""
  headers.value = []
})
</script>

<template>
  <form class="settings-form" @submit.prevent="save">
    <fieldset class="settings-form" :disabled="saving || connection.phase !== 'connected'" style="border: 0; padding: 0; margin: 0; min-width: 0">
      <label><span>{{ t("name") }}</span><input v-model="name" class="ui-field" required :readonly="provider && provider.source !== 'custom'" /></label>
      <template v-if="!provider">
        <label><span>{{ t("driver") }}</span><UiSelect v-model="driver" :options="driverOptions" size="md" :aria-label="t('driver')" /></label>
        <label><span>{{ t("authType") }}</span><UiSelect v-model="auth" :options="authOptions" size="md" :aria-label="t('authType')" /></label>
        <div v-if="['api_key', 'custom_header'].includes(auth)" class="settings-grid"><label><span>{{ t("headerName") }}</span><input v-model="authHeader" class="ui-field" required /></label><label v-if="auth === 'api_key'"><span>{{ t("headerPrefix") }}</span><input v-model="prefix" class="ui-field" /></label></div>
      </template>
      <template v-if="!accountOwned">
        <label><span>{{ t("baseUrl") }}</span><input v-model="baseUrl" class="ui-field" type="url" required autocomplete="off" /></label>
        <label v-if="auth === 'aws_bedrock'"><span>AWS Access Key ID</span><input v-model="accessKey" class="ui-field" type="password" autocomplete="new-password" :placeholder="provider?.connection?.credentialConfigured ? t('keepSecret') : ''" :disabled="clearKey" /></label>
        <label v-if="auth !== 'anonymous'"><span>{{ auth === 'aws_bedrock' ? 'AWS Secret Access Key' : t("apiKey") }}</span><input v-model="key" class="ui-field" type="password" autocomplete="new-password" :placeholder="provider?.connection?.credentialConfigured ? t('keepSecret') : ''" :disabled="clearKey" /></label>
        <label v-if="auth === 'aws_bedrock'"><span>AWS Session Token</span><input v-model="sessionToken" class="ui-field" type="password" autocomplete="new-password" :disabled="clearKey" /></label>
        <label v-if="provider?.connection?.credentialConfigured" class="ui-choice"><input v-model="clearKey" class="ui-check" type="checkbox" /><span>{{ t("clearSecret") }}</span></label>
        <details class="ui-disclosure"><summary><ChevronRight class="ui-disclosure-icon" aria-hidden="true" />{{ t("headers") }}</summary><div class="settings-form">
          <div v-for="(header, index) in headers" :key="index" class="settings-header-field">
            <input v-model="header.name" class="ui-field" :readonly="header.existing" :aria-label="t('headerName')" :placeholder="t('headerName')" :disabled="header.remove" />
            <input v-model="header.value" class="ui-field" type="password" autocomplete="new-password" :aria-label="t('headerValue')" :placeholder="header.existing ? t('keepSecret') : t('headerValue')" :disabled="header.remove" />
            <button class="ui-icon-button" data-variant="ghost" type="button" :aria-label="t('remove')" :aria-pressed="header.remove" @click="header.existing ? header.remove = !header.remove : headers.splice(index, 1)"><X aria-hidden="true" /></button>
          </div>
          <button class="ui-button" data-variant="secondary" type="button" @click="headers.push({ name: '', value: '', existing: false, remove: false })"><Plus aria-hidden="true" />{{ t("addHeader") }}</button>
        </div></details>
      </template>
      <details class="ui-disclosure"><summary><ChevronRight class="ui-disclosure-icon" aria-hidden="true" />{{ t("advanced") }}</summary><div class="settings-grid"><label><span>{{ t("proxy") }}</span><input v-model="proxy" class="ui-field" autocomplete="off" type="url" /></label><label><span>{{ t("timeout") }}</span><input v-model="timeout" class="ui-field" type="number" min="1" step="1" :placeholder="t('default')" /></label></div></details>
      <label v-if="!provider"><span>{{ t("modelIds") }}</span><textarea v-model="models" class="ui-field" rows="4" /></label>
      <div v-if="!provider" class="settings-grid"><label><span>{{ t("context") }}</span><input v-model="contextLimit" class="ui-field" type="number" min="1" step="1" required /></label><label><span>{{ t("output") }}</span><input v-model="outputLimit" class="ui-field" type="number" min="1" step="1" required /></label></div>
      <label class="ui-choice"><input v-model="enabled" class="ui-check" type="checkbox" /><span>{{ t("enabled") }}</span></label>
    </fieldset>
    <p v-if="error" class="ui-banner" data-tone="danger" role="alert">{{ error }} <button v-if="conflict" class="ui-button" data-variant="ghost" type="button" @click="$emit('reload')">{{ t("reload") }}</button></p>
    <p v-if="probed" class="settings-help">{{ t("probeResult") }} {{ probed.map((m) => m.modelId).join(', ') }}</p>
    <footer class="settings-actions settings-savebar">
      <button v-if="!accountOwned" class="ui-button" data-variant="secondary" type="button" :disabled="saving || !baseUrl || connection.phase !== 'connected'" @click="probe">{{ t("probe") }}</button>
      <button class="ui-button" data-variant="primary" type="submit" :disabled="saving || conflict || connection.phase !== 'connected' || (provider && !dirty)">{{ saving ? t("saving") : provider ? t("save") : t("create") }}</button>
    </footer>
  </form>
</template>
