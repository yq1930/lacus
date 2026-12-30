<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, ref, watch } from "vue"
import { Info } from "lucide-vue-next"
import ConfirmDialog from "../../components/ConfirmDialog.vue"
import UiSelect, { type UiSelectOption } from "../../components/UiSelect.vue"
import { useSettingsText } from "../../i18n/settings-general"
import { readWebSearchSettings, readWebTest, type WebSearchSettings } from "../../rpc/general-settings"
import { useConnectionStore } from "../../stores/connection"
import GeneralSettingsStatus from "./GeneralSettingsStatus.vue"
import { bindSettingsDirty, messageFrom, reloadSettingsOnReconnect } from "./context"

const ACCOUNT = "account"
const BUILTIN = "duckduckgo"
const BUILTIN_ALIAS = "builtin"
const isBuiltin = (kind: string): boolean => kind === BUILTIN || kind === BUILTIN_ALIAS
const normalizeKind = (raw: string | undefined): string => raw === undefined ? ACCOUNT : isBuiltin(raw) ? BUILTIN : raw
const services: { kind: string; label: [string, string]; endpoint: string }[] = [
  { kind: "duckduckgo", label: ["Built-in Free Search (DuckDuckGo, no API key)", "内置免费搜索（DuckDuckGo，无需 API Key）"], endpoint: "https://html.duckduckgo.com/html/" },
  { kind: "brave", label: ["Brave Search", "Brave Search"], endpoint: "https://api.search.brave.com/res/v1/web/search" },
  { kind: "tavily", label: ["Tavily", "Tavily"], endpoint: "https://api.tavily.com/search" },
  { kind: "deepseek", label: ["DeepSeek", "DeepSeek"], endpoint: "https://api.deepseek.com/v1/tools/search" },
  { kind: "exa", label: ["Exa", "Exa"], endpoint: "https://api.exa.ai/search" },
  { kind: "serper", label: ["Serper", "Serper"], endpoint: "https://google.serper.dev/search" },
  { kind: "bocha", label: ["Bocha", "Bocha"], endpoint: "https://api.bochaai.com/v1/web-search" },
]

const s = useSettingsText()
const connection = useConnectionStore()
const confirm = ref<InstanceType<typeof ConfirmDialog>>()
const snapshot = ref<WebSearchSettings>()
const kind = ref(ACCOUNT)
const apiKey = ref("")
const endpoint = ref("")
const proxy = ref("")
const clearProxy = ref(false)
const busy = ref(false)
const error = ref("")
const saved = ref(false)
const testing = ref(false)
const tested = ref<{ ok: boolean; text: string }>()
let testSeq = 0
let mounted = true

function clearTest(): void {
  ++testSeq
  tested.value = undefined
  testing.value = false
}

const storedKind = computed(() => normalizeKind(snapshot.value?.kind))
const usesService = computed(() => kind.value !== ACCOUNT)
const requiresKey = computed(() => usesService.value && !isBuiltin(kind.value))
const keepsKey = computed(() => requiresKey.value && kind.value === storedKind.value && snapshot.value?.keySet === true)
const defaultEndpoint = computed(() => services.find((service) => service.kind === kind.value || (isBuiltin(kind.value) && service.kind === BUILTIN))?.endpoint ?? "")
const storedKindLabel = computed(() => isBuiltin(storedKind.value) ? s("Built-in Free Search (DuckDuckGo, no API key)", "内置免费搜索（DuckDuckGo，无需 API Key）") : storedKind.value)
const capabilityHint = computed(() => {
  if (kind.value === ACCOUNT) return s("Uses your Lacus account for web search; no API key or endpoint needed.", "使用 Lacus 账号进行网络搜索，无需 API Key 或接口地址。")
  if (isBuiltin(kind.value)) return s("Built-in search works without an API key or custom endpoint.", "内置搜索无需 API Key，也无需填写接口地址。")
  return s("Requires an API key; you can keep the default endpoint or use a compatible custom endpoint.", "需要 API Key；可以保留默认接口地址，也可以填写兼容的自定义接口地址。")
})
const kindOptions = computed<UiSelectOption[]>(() => [
  ...services.map((service) => ({ value: service.kind, label: s(...service.label) })),
  { value: ACCOUNT, label: s("Lacus account", "Lacus 账号") },
  ...(storedKind.value !== ACCOUNT && !services.some((service) => service.kind === storedKind.value)
    ? [{ value: storedKind.value, label: storedKindLabel.value }]
    : []),
])
const trimmedKey = computed(() => apiKey.value.trim())
const dirty = computed(() => snapshot.value !== undefined && (
  kind.value !== storedKind.value || trimmedKey.value !== "" || endpoint.value.trim() !== snapshot.value.endpoint || proxy.value.trim() !== "" || clearProxy.value
))
const problem = computed(() => {
  if (requiresKey.value && trimmedKey.value === "" && !keepsKey.value) return s("Enter the service's API key.", "请填写该服务的 API Key。")
  for (const url of [usesService.value ? endpoint.value.trim() : "", proxy.value.trim()]) {
    if (url !== "" && !(/^https?:\/\/[^/]/i.test(url) && URL.canParse(url))) return s("Enter a complete URL, including http:// or https://.", "请填写完整的网址，包含 http:// 或 https://。")
  }
  return ""
})
bindSettingsDirty(dirty)
watch(kind, (next) => {
  apiKey.value = ""
  endpoint.value = next === storedKind.value ? snapshot.value?.endpoint ?? "" : ""
  clearTest()
})
watch(proxy, (value) => {
  if (value.trim() !== "") clearProxy.value = false
})

function toggleClearProxy(): void {
  clearProxy.value = !clearProxy.value
  if (clearProxy.value) proxy.value = ""
}

function apply(next: WebSearchSettings): void {
  snapshot.value = next
  kind.value = normalizeKind(next.kind)
  apiKey.value = ""
  endpoint.value = next.endpoint
  proxy.value = ""
  clearProxy.value = false
  clearTest()
}
async function load(): Promise<void> {
  if (busy.value) return
  if (dirty.value && !await confirm.value?.open(s("Discard unsaved search settings?", "放弃未保存的搜索设置？"), { confirmLabel: s("Discard", "放弃") })) return
  if (!mounted || busy.value) return
  busy.value = true
  error.value = ""
  saved.value = false
  try {
    if (!connection.supports("settings.view")) throw new Error(s("This server cannot change search settings.", "此服务器不支持修改搜索设置。"))
    const next = await connection.client.call("settings.view", { source: "web", scope: "user" }, readWebSearchSettings)
    if (!mounted) return
    apply(next)
  } catch (cause) { if (mounted) error.value = messageFrom(cause) }
  finally { if (mounted) busy.value = false }
}
async function save(): Promise<void> {
  const current = snapshot.value
  if (!current || !dirty.value || problem.value !== "" || busy.value) return
  busy.value = true
  error.value = ""
  saved.value = false
  clearTest()
  try {
    const { searchService: _service, ...kept } = current.document
    const url = endpoint.value.trim()
    const typedProxy = proxy.value.trim()
    const service = usesService.value
      ? {
          kind: normalizeKind(kind.value),
          ...(requiresKey.value && trimmedKey.value !== "" ? { apiKey: trimmedKey.value } : {}),
          ...(url === "" ? {} : { endpoint: url }),
        }
      : { kind: ACCOUNT }
    const document = {
      ...kept,
      searchService: service,
      ...(typedProxy === "" ? {} : { proxy: typedProxy }),
    }
    const clear = [
      ...(!requiresKey.value ? ["/searchService/apiKey"] : []),
      ...(clearProxy.value && typedProxy === "" ? ["/proxy"] : []),
    ]
    const next = await connection.client.call("settings.edit", { source: "web", scope: "user", expectedRevision: current.revision, document, clear }, readWebSearchSettings)
    if (!mounted) return
    apply(next)
    saved.value = true
  } catch (cause) { if (mounted) error.value = messageFrom(cause) }
  finally { if (mounted) busy.value = false }
}
async function test(): Promise<void> {
  if (testing.value || busy.value || dirty.value) return
  const seq = ++testSeq
  testing.value = true
  error.value = ""
  tested.value = undefined
  const started = typeof performance !== "undefined" && typeof performance.now === "function" ? performance.now() : Date.now()
  try {
    if (!connection.supports("web.test")) throw new Error(s("This server cannot test web search.", "此服务器不支持测试网络搜索。"))
    const result = await connection.client.call("web.test", {}, readWebTest, 30_000)
    if (!mounted || seq !== testSeq) return
    const latency = Math.max(0, Math.round((typeof performance !== "undefined" && typeof performance.now === "function" ? performance.now() : Date.now()) - started))
    tested.value = {
      ok: true,
      text: s(`Search works (${result.results.length} results, ${latency} ms).`, `搜索正常（返回 ${result.results.length} 条结果，用时 ${latency} ms）。`),
    }
  } catch (cause) {
    if (!mounted || seq !== testSeq) return
    tested.value = { ok: false, text: s(`Search failed: ${messageFrom(cause)}`, `搜索失败：${messageFrom(cause)}`) }
  } finally { if (mounted && seq === testSeq) testing.value = false }
}
reloadSettingsOnReconnect(connection, load, dirty)
onMounted(load)
onBeforeUnmount(() => {
  mounted = false
  clearTest()
})
</script>

<template>
  <article class="settings-page">
    <ConfirmDialog ref="confirm" />
    <header>
      <h2 data-route-heading tabindex="-1">{{ s('Web search', '网络搜索') }}</h2>
      <p>{{ s('Choose the service the agent searches the web with.', '选择 Agent 联网搜索时使用的服务。') }}</p>
    </header>
    <GeneralSettingsStatus :busy="busy" :error="error" :saved="saved && !dirty" @reload="load" />
    <form v-if="snapshot" class="settings-form" @submit.prevent="save">
      <fieldset class="settings-fieldset" :disabled="busy || !connection.supports('settings.edit')">
        <div class="settings-panel">
          <section class="settings-control-line" aria-labelledby="web-search-service">
            <div class="settings-control-label"><h3 id="web-search-service">{{ s('Search service', '搜索服务') }}</h3></div>
            <UiSelect v-model="kind" :options="kindOptions" size="md" aria-labelledby="web-search-service" />
          </section>
          <p class="web-search-capability" role="note"><Info aria-hidden="true" />{{ capabilityHint }}</p>
          <section v-if="requiresKey" class="settings-control-line" aria-labelledby="web-search-key">
            <div class="settings-control-label">
              <h3 id="web-search-key">API Key</h3>
              <p v-if="keepsKey" id="web-search-key-note">{{ s('Saved. Leave empty to keep it.', '已保存，留空则保持不变。') }}</p>
            </div>
            <input v-model="apiKey" class="ui-field" data-size="md" type="password" autocomplete="new-password" spellcheck="false" aria-labelledby="web-search-key" :aria-describedby="keepsKey ? 'web-search-key-note' : undefined" :placeholder="keepsKey ? '••••••••' : ''">
          </section>
          <section v-if="usesService" class="settings-control-line" aria-labelledby="web-search-endpoint">
            <div class="settings-control-label"><h3 id="web-search-endpoint">{{ s('Endpoint', '接口地址') }}</h3></div>
            <input v-model="endpoint" class="ui-field" data-size="md" type="url" spellcheck="false" aria-labelledby="web-search-endpoint" :placeholder="defaultEndpoint">
          </section>
          <section class="settings-control-line" aria-labelledby="web-search-proxy">
            <div class="settings-control-label">
              <h3 id="web-search-proxy">{{ s('Proxy', '代理') }}</h3>
              <p v-if="clearProxy" id="web-search-proxy-note">{{ s('The saved proxy will be removed when you save.', '保存后将删除已保存的代理。') }}</p>
              <p v-else-if="snapshot.proxySet" id="web-search-proxy-note">{{ s('Saved. Leave empty to keep it.', '已保存，留空则保持不变。') }}</p>
            </div>
            <input v-model="proxy" class="ui-field" data-size="md" type="url" spellcheck="false" aria-labelledby="web-search-proxy" :aria-describedby="snapshot.proxySet || clearProxy ? 'web-search-proxy-note' : undefined" :disabled="clearProxy" :placeholder="clearProxy ? '' : snapshot.proxySet ? '••••••••' : 'http://127.0.0.1:7890'">
          </section>
          <section v-if="snapshot.proxySet" class="settings-control-line" data-control="switch" aria-labelledby="web-search-clear-proxy">
            <div class="settings-control-label"><h3 id="web-search-clear-proxy">{{ s('Remove the saved proxy', '删除已保存的代理') }}</h3></div>
            <button type="button" role="switch" class="ui-switch" :aria-checked="clearProxy" aria-labelledby="web-search-clear-proxy" @click="toggleClearProxy" />
          </section>
        </div>
      </fieldset>
      <p v-if="dirty && problem" class="ui-banner" data-tone="warning" role="alert">{{ problem }}</p>
      <p v-if="tested" class="ui-banner" :data-tone="tested.ok ? 'success' : 'danger'" role="status">{{ tested.text }}</p>
      <footer class="settings-actions settings-savebar">
        <button
          v-if="connection.supports('web.test')"
          type="button"
          class="ui-button"
          data-size="md"
          data-variant="secondary"
          :disabled="busy || dirty || testing"
          :title="dirty ? s('Save first', '请先保存') : undefined"
          @click="test"
        >{{ testing ? s('Testing…', '测试中…') : s('Test Search', '测试搜索') }}</button>
        <button class="ui-button" type="submit" data-size="md" data-variant="primary" :disabled="busy || !dirty || problem !== '' || !connection.supports('settings.edit') || connection.phase !== 'connected'">{{ s('Save', '保存') }}</button>
      </footer>
    </form>
  </article>
</template>

<style scoped>
.web-search-capability { display: flex; align-items: center; gap: var(--space-2); margin: 0; padding: var(--space-2) var(--space-4); border-radius: var(--radius-lg); background: var(--primary-soft); color: var(--primary-ink); font-size: var(--text-sm); line-height: var(--leading-snug); }
.web-search-capability > svg { width: 14px; height: 14px; flex: none; }
</style>
