<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, ref, watch } from "vue"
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
const kind = ref(BUILTIN)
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

const storedKind = computed(() => snapshot.value?.kind ?? BUILTIN)
const usesService = computed(() => kind.value !== ACCOUNT)
const requiresKey = computed(() => usesService.value && !isBuiltin(kind.value))
const keepsKey = computed(() => requiresKey.value && kind.value === storedKind.value && snapshot.value?.keySet === true)
const defaultEndpoint = computed(() => services.find((service) => service.kind === kind.value || (isBuiltin(kind.value) && service.kind === BUILTIN))?.endpoint ?? "")
const storedKindLabel = computed(() => isBuiltin(storedKind.value) ? s("Built-in Free Search (DuckDuckGo, no API key)", "内置免费搜索（DuckDuckGo，无需 API Key）") : storedKind.value)
const kindOptions = computed<UiSelectOption[]>(() => [
  ...services.map((service) => ({ value: service.kind, label: s(...service.label) })),
  { value: ACCOUNT, label: s("Lacus account", "Lacus 账号") },
  ...(storedKind.value !== ACCOUNT && !services.some((service) => service.kind === storedKind.value)
    ? [{ value: storedKind.value, label: storedKindLabel.value }]
    : []),
])
const dirty = computed(() => snapshot.value !== undefined && (
  kind.value !== storedKind.value || apiKey.value !== "" || endpoint.value.trim() !== snapshot.value.endpoint || proxy.value.trim() !== "" || clearProxy.value
))
const problem = computed(() => {
  if (requiresKey.value && apiKey.value === "" && !keepsKey.value) return s("Enter the service's API key.", "请填写该服务的 API Key。")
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

function apply(next: WebSearchSettings): void {
  snapshot.value = next
  kind.value = next.kind ?? BUILTIN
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
    apply(await connection.client.call("settings.view", { source: "web", scope: "user" }, readWebSearchSettings))
  } catch (cause) { error.value = messageFrom(cause) }
  finally { busy.value = false }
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
          kind: kind.value,
          ...(requiresKey.value && apiKey.value !== "" ? { apiKey: apiKey.value } : {}),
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
    apply(await connection.client.call("settings.edit", { source: "web", scope: "user", expectedRevision: current.revision, document, clear }, readWebSearchSettings))
    saved.value = true
  } catch (cause) { error.value = messageFrom(cause) }
  finally { busy.value = false }
}
async function test(): Promise<void> {
  if (testing.value || busy.value || dirty.value) return
  const seq = ++testSeq
  testing.value = true
  error.value = ""
  tested.value = undefined
  try {
    if (!connection.supports("web.test")) throw new Error(s("This server cannot test web search.", "此服务器不支持测试网络搜索。"))
    const result = await connection.client.call("web.test", {}, readWebTest, 30_000)
    if (!mounted || seq !== testSeq) return
    tested.value = {
      ok: true,
      text: s(`Search works (${result.results.length} results).`, `搜索正常（返回 ${result.results.length} 条结果）。`),
    }
  } catch (cause) {
    if (!mounted || seq !== testSeq) return
    tested.value = { ok: false, text: s(`Search failed: ${messageFrom(cause)}`, `搜索失败：${messageFrom(cause)}`) }
  } finally { if (seq === testSeq) testing.value = false }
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
              <p v-if="snapshot.proxySet && !clearProxy" id="web-search-proxy-note">{{ s('Saved. Leave empty to keep it.', '已保存，留空则保持不变。') }}</p>
            </div>
            <input v-model="proxy" class="ui-field" data-size="md" type="url" spellcheck="false" aria-labelledby="web-search-proxy" :aria-describedby="snapshot.proxySet && !clearProxy ? 'web-search-proxy-note' : undefined" :placeholder="snapshot.proxySet && !clearProxy ? '••••••••' : 'http://127.0.0.1:7890'">
          </section>
          <section v-if="snapshot.proxySet" class="settings-control-line" data-control="switch" aria-labelledby="web-search-clear-proxy">
            <div class="settings-control-label"><h3 id="web-search-clear-proxy">{{ s('Remove the saved proxy', '删除已保存的代理') }}</h3></div>
            <button type="button" role="switch" class="ui-switch" :aria-checked="clearProxy" aria-labelledby="web-search-clear-proxy" @click="clearProxy = !clearProxy" />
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
