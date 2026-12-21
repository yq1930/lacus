<script setup lang="ts">
import { computed, nextTick, onBeforeUnmount, onMounted, ref, watch } from "vue"
import { ChevronRight, Plus, Search, X } from "lucide-vue-next"
import ConfirmDialog from "../../components/ConfirmDialog.vue"
import { useDialogImeGuard } from "../../components/dialog-ime"
import { useSettingsText } from "../../i18n/settings-general"
import { readMarketResult, readMarkets, readPlugins, type Market, type PluginEntry } from "../../rpc/general-settings"
import { readAck } from "../../rpc/read"
import { useConnectionStore } from "../../stores/connection"
import { useToastStore } from "../../stores/toast"
import GeneralSettingsStatus from "./GeneralSettingsStatus.vue"
import InstallSourceFields from "./InstallSourceFields.vue"
import PluginDiscover from "./PluginDiscover.vue"
import PluginMarkets from "./PluginMarkets.vue"
import PluginRow from "./PluginRow.vue"
import { bindSettingsDirty, reloadSettingsOnReconnect } from "./context"
import { clearSource, idParams, installSource, sourceEdited, sourceName, sourceParams } from "./install-source"
import { OFFICIAL_MARKET } from "./market-source"
import { pluginActions, shippedCandidate } from "./plugin-actions"
import { pluginErrorMessage } from "./plugin-errors"

type Tab = "installed" | "discover" | "markets"

const s = useSettingsText()
const ime = useDialogImeGuard()
const connection = useConnectionStore()
const toast = useToastStore()
const confirm = ref<InstanceType<typeof ConfirmDialog>>()
const plugins = ref<PluginEntry[]>()
const search = ref("")
const loadingPlugins = ref(false)
const loadingMarkets = ref(false)
const mutating = ref(false)
const busy = computed(() => loadingPlugins.value || loadingMarkets.value || mutating.value)
const error = ref("")
const installDialog = ref<HTMLDialogElement>()
const source = installSource()
const enable = ref(false)
const installError = ref("")
/** The plugins that ship with Lacus fold away under their heading; a search shows its matches among them. */
const shippedOpen = ref(false)
const selected = ref<Tab>("installed")
const markets = ref<Market[]>()
const marketsError = ref("")
/** The marketplace entry being installed, as `${market}/${plugin}`. */
const installing = ref<string>()
const addingOfficial = ref(false)
const dirty = computed(() => sourceEdited(source))
bindSettingsDirty(dirty)
let loadSeq = 0

const canInstall = computed(() => connection.supports("plugin.install"))
const canAdd = computed(() => connection.supports("plugin.market.add"))
const canUpdate = computed(() => connection.supports("plugin.market.update"))
const canRemove = computed(() => connection.supports("plugin.market.remove"))
const hasMarkets = computed(() => connection.supports("plugin.market.list"))
const tabs = computed<Tab[]>(() => hasMarkets.value ? ["installed", "discover", "markets"] : ["installed"])
const tab = computed<Tab>(() => tabs.value.includes(selected.value) ? selected.value : "installed")

const matches = computed(() => {
  const query = search.value.trim().toLocaleLowerCase()
  return plugins.value?.filter((plugin) => plugin.name.toLocaleLowerCase().includes(query)) ?? []
})
const installed = computed(() => matches.value.filter((plugin) => plugin.candidates.some((candidate) => !shippedCandidate(candidate.id))))
const shipped = computed(() => matches.value.filter((plugin) => plugin.candidates.every((candidate) => shippedCandidate(candidate.id))))
const shippedShown = computed(() => shippedOpen.value || search.value.trim() !== "")
const shippedProblems = computed(() => shipped.value.filter((plugin) => plugin.status === "failed" || plugin.error !== undefined || plugin.refused.length > 0).length)

function tabLabel(value: Tab): string {
  switch (value) {
    case "installed": return s('Installed', '已安装')
    case "discover": return s('Discover', '发现')
    case "markets": return s('Marketplaces', '市场')
  }
}
function select(value: Tab): void {
  selected.value = value
}
/** Arrow keys move between the tabs, as a tab list's do. */
function onTabKey(event: KeyboardEvent): void {
  if (event.isComposing || event.keyCode === 229) return
  const index = tabs.value.indexOf(tab.value)
  if (index < 0) return
  let next: Tab | undefined
  if (event.key === "ArrowRight") next = tabs.value[(index + 1) % tabs.value.length]
  else if (event.key === "ArrowLeft") next = tabs.value[(index - 1 + tabs.value.length) % tabs.value.length]
  else if (event.key === "Home") next = tabs.value[0]
  else if (event.key === "End") next = tabs.value[tabs.value.length - 1]
  else return
  if (next === undefined) return
  event.preventDefault?.()
  select(next)
  const list = event.currentTarget as HTMLElement | undefined
  if (list !== undefined && typeof list.querySelector === "function") {
    void nextTick(() => list.querySelector<HTMLElement>(`#plugins-tab-${next}`)?.focus?.())
  }
}

async function read(): Promise<void> {
  plugins.value = await connection.client.call("plugin.list", {}, readPlugins)
}
async function load(): Promise<void> {
  const seq = ++loadSeq
  loadingPlugins.value = true
  error.value = ""
  try {
    if (!connection.supports("plugin.list")) throw new Error(s('Plugin management is not available on this server.', '此服务器不支持插件管理。'))
    const next = await connection.client.call("plugin.list", {}, readPlugins)
    if (seq !== loadSeq) return
    plugins.value = next
    await refreshMarketsIfLoaded()
  } catch (cause) { if (seq === loadSeq) error.value = pluginErrorMessage(cause, s) }
  finally { if (seq === loadSeq) loadingPlugins.value = false }
}
async function run(method: string, params: Record<string, unknown>): Promise<void> {
  if (busy.value) return
  mutating.value = true
  error.value = ""
  try {
    await connection.client.call(method, params, readAck, 180_000)
    await read()
    await refreshMarketsIfLoaded()
  } catch (cause) { error.value = pluginErrorMessage(cause, s) }
  finally { mutating.value = false }
}
const actions = pluginActions(s, async (text, options) => await confirm.value?.open(text, options) === true, run)

/** Reads the marketplaces into the page; failures go to their own banner. */
async function refreshMarkets(): Promise<void> {
  try {
    markets.value = await connection.client.call("plugin.market.list", {}, readMarkets)
    marketsError.value = ""
  } catch (cause) { marketsError.value = pluginErrorMessage(cause, s) }
}
/** Keeps the marketplace entries' installed state current after plugin changes, once the user has opened Discover or Marketplaces. */
async function refreshMarketsIfLoaded(): Promise<void> {
  if (markets.value !== undefined) await refreshMarkets()
}
async function loadMarkets(): Promise<void> {
  if (loadingMarkets.value) return
  loadingMarkets.value = true
  try { await refreshMarkets() }
  finally { loadingMarkets.value = false }
}
watch(tab, (value) => {
  if (value !== "installed" && markets.value === undefined) void loadMarkets()
})

async function installFromMarket(market: string, plugin: string): Promise<void> {
  if (busy.value) return
  if (!await confirm.value?.open(s(`Install ${plugin}?`, `安装「${plugin}」？`), { confirmLabel: s('Install', '安装'), variant: "primary", detail: s('Plugins run code and configured commands with your user privileges.', '插件会以你的用户权限运行代码和已配置的命令。') })) return
  if (busy.value || connection.phase !== "connected") return
  mutating.value = true
  error.value = ""
  installing.value = `${market}/${plugin}`
  try {
    await connection.client.call("plugin.install", { source: { market, plugin }, enable: true }, readAck, 300_000)
    toast.push({ tone: "success", title: s('Plugin installed', '插件已安装'), description: plugin })
    try { await read() } catch (cause) { error.value = pluginErrorMessage(cause, s) }
    await refreshMarkets()
  } catch (cause) { error.value = pluginErrorMessage(cause, s) }
  finally {
    mutating.value = false
    installing.value = undefined
  }
}
/** Adds a marketplace; failures reach the caller, so the add dialog shows them inline and the official shortcut in the page banner. */
async function addMarket(source: Record<string, string>): Promise<boolean> {
  if (busy.value || !canAdd.value) return false
  mutating.value = true
  try {
    const result = await connection.client.call("plugin.market.add", { source }, readMarketResult, 300_000)
    toast.push({ tone: "success", title: s('Marketplace added', '已添加插件市场'), description: result.name })
    await refreshMarkets()
    return true
  } finally { mutating.value = false }
}
async function addOfficial(): Promise<void> {
  if (addingOfficial.value || busy.value || !canAdd.value) return
  addingOfficial.value = true
  error.value = ""
  try { await addMarket({ github: OFFICIAL_MARKET }) }
  catch (cause) { error.value = pluginErrorMessage(cause, s) }
  finally { addingOfficial.value = false }
}
function showMarkets(): void {
  selected.value = "markets"
}
async function updateMarket(name: string): Promise<void> {
  if (busy.value) return
  mutating.value = true
  error.value = ""
  try {
    const result = await connection.client.call("plugin.market.update", { name }, readMarketResult, 300_000)
    toast.push({ tone: "success", title: result.changed ? s('Marketplace updated', '插件市场已更新') : s('Marketplace is up to date', '插件市场已是最新') })
    await refreshMarkets()
  } catch (cause) { error.value = pluginErrorMessage(cause, s) }
  finally { mutating.value = false }
}
async function removeMarket(name: string): Promise<void> {
  if (busy.value) return
  if (!await confirm.value?.open(s(`Remove ${name}?`, `移除市场「${name}」？`), { confirmLabel: s('Remove', '移除'), detail: s('Installed plugins stay installed.', '已安装的插件不受影响。') })) return
  if (busy.value || connection.phase !== "connected") return
  mutating.value = true
  error.value = ""
  try {
    await connection.client.call("plugin.market.remove", { name }, readAck)
    await refreshMarkets()
  } catch (cause) { error.value = pluginErrorMessage(cause, s) }
  finally { mutating.value = false }
}

function openInstall(): void {
  installError.value = ""
  if (installDialog.value && !installDialog.value.open) installDialog.value.showModal()
}
function resetInstall(): void {
  clearSource(source)
  enable.value = false
  installError.value = ""
}
function closeInstall(): void {
  if (busy.value) return
  installDialog.value?.close()
  resetInstall()
}
async function install(): Promise<void> {
  if (busy.value || !source.location.trim()) return
  mutating.value = true
  installError.value = ""
  try {
    await connection.client.call("plugin.install", { source: sourceParams(source), ...idParams(source), enable: enable.value }, readAck, 180_000)
  } catch (cause) {
    installError.value = pluginErrorMessage(cause, s)
    mutating.value = false
    return
  }
  toast.push({ tone: "success", title: s('Plugin installed', '插件已安装'), description: sourceName(source) })
  installDialog.value?.close()
  resetInstall()
  try {
    try { await read() } catch (cause) { error.value = pluginErrorMessage(cause, s) }
    await refreshMarketsIfLoaded()
  }
  finally { mutating.value = false }
}
reloadSettingsOnReconnect(connection, load, dirty)
onMounted(load)
onBeforeUnmount(() => {
  ++loadSeq
  installDialog.value?.close()
})
</script>

<template>
  <article class="settings-page">
    <ConfirmDialog ref="confirm" />
    <header>
      <h2 data-route-heading tabindex="-1">{{ s('Plugins', '插件') }}</h2>
      <p>{{ s('Install and manage the plugins that extend Lacus. Locked system plugins stay on.', '安装和管理扩展 Lacus 的插件。锁定的系统插件始终启用。') }}</p>
    </header>
    <GeneralSettingsStatus :busy="busy" :error="error" @reload="load" />
    <div class="ui-tabs plugin-tabs" role="tablist" :aria-label="s('Plugins', '插件')" @keydown="onTabKey">
      <button v-for="option in tabs" :id="`plugins-tab-${option}`" :key="option" type="button" role="tab" aria-controls="plugins-panel" :aria-selected="tab === option" :tabindex="tab === option ? 0 : -1" @click="select(option)">{{ tabLabel(option) }}</button>
    </div>
    <div id="plugins-panel" role="tabpanel" :aria-labelledby="`plugins-tab-${tab}`">
      <p v-if="marketsError && tab !== 'installed'" class="ui-banner settings-banner" data-tone="danger" role="alert">{{ marketsError }}</p>
      <div v-show="tab === 'installed'">
        <div class="settings-list-toolbar">
          <label class="ui-field-wrap">
            <Search aria-hidden="true" />
            <input v-model="search" class="ui-field" type="search" data-size="md" :placeholder="s('Search plugins', '搜索插件')" :aria-label="s('Search plugins', '搜索插件')">
          </label>
          <button class="ui-button" type="button" data-size="md" data-variant="primary" :disabled="busy || !connection.supports('plugin.install')" @click="openInstall"><Plus aria-hidden="true" />{{ s('Install plugin', '安装插件') }}</button>
        </div>
        <template v-if="plugins">
          <h3 class="settings-section-title">{{ s('Installed', '已安装') }}</h3>
          <div v-if="installed.length" class="settings-panel">
            <PluginRow v-for="plugin in installed" :key="plugin.name" :plugin="plugin" :busy="busy" @toggle="actions.toggle(plugin)" @use="(id) => actions.use(plugin, id)" @reload="actions.reload(plugin)" @update="actions.update" @remove="actions.remove" />
          </div>
          <p v-else class="settings-panel settings-empty" role="status">{{ search.trim() ? s('No matching installed plugins.', '没有匹配的已安装插件。') : s('No plugins installed yet.', '还没有安装插件。') }}</p>
          <template v-if="shipped.length">
            <h3 class="settings-section-title">
              <button class="settings-fold" type="button" :aria-expanded="shippedShown" aria-controls="plugins-shipped" :disabled="search.trim() !== ''" @click="shippedOpen = !shippedOpen">
                <ChevronRight class="settings-fold-icon" aria-hidden="true" />{{ s('Built in', '内置') }}
                <span class="ui-badge" data-size="sm">{{ shipped.length }}</span>
                <span v-if="shippedProblems" class="ui-badge" data-size="sm" data-tone="danger">{{ s(`${shippedProblems} failing`, `${shippedProblems} 个异常`) }}</span>
              </button>
            </h3>
            <div v-if="shippedShown" id="plugins-shipped" class="settings-panel">
              <PluginRow v-for="plugin in shipped" :key="plugin.name" :plugin="plugin" :busy="busy" @toggle="actions.toggle(plugin)" @use="(id) => actions.use(plugin, id)" @reload="actions.reload(plugin)" @update="actions.update" @remove="actions.remove" />
            </div>
          </template>
        </template>
      </div>
      <PluginDiscover v-show="tab === 'discover'" :markets="markets" :busy="busy" :installing="installing" :can-install="canInstall" :can-add="canAdd" :adding-official="addingOfficial" @install="installFromMarket" @add-official="addOfficial" @show-markets="showMarkets" />
      <PluginMarkets v-show="tab === 'markets'" :markets="markets" :busy="busy" :can-add="canAdd" :can-update="canUpdate" :can-remove="canRemove" :add="addMarket" @update="updateMarket" @remove="removeMarket" />
    </div>

    <dialog ref="installDialog" class="ui-dialog" data-size="md" aria-labelledby="plugin-install-title" aria-describedby="plugin-install-note" @cancel="ime.cancel($event, closeInstall)" @compositionstart="ime.onCompositionStart" @compositionend="ime.onCompositionEnd">
      <form class="settings-form" @submit.prevent="install">
        <header class="ui-dialog-header">
          <div>
            <h2 id="plugin-install-title" class="ui-dialog-title">{{ s('Install plugin', '安装插件') }}</h2>
            <p id="plugin-install-note" class="ui-dialog-description">{{ s('Plugins run code and configured commands with your user privileges.', '插件会以你的用户权限运行代码和已配置的命令。') }}</p>
          </div>
          <button class="ui-icon-button ui-dialog-close" type="button" data-variant="close" data-size="sm" :aria-label="s('Close', '关闭')" :disabled="busy" @click="closeInstall"><X aria-hidden="true" /></button>
        </header>
        <fieldset class="settings-fieldset" :disabled="busy">
          <InstallSourceFields :source="source" path-placeholder="/path/to/plugin" git-placeholder="https://github.com/owner/plugin.git" />
          <label class="settings-check"><button type="button" role="switch" class="ui-switch" :aria-checked="enable" @click="enable = !enable" />{{ s('Turn on after installing', '安装后启用') }}</label>
        </fieldset>
        <p v-if="installError" class="ui-banner" data-tone="danger" role="alert">{{ installError }}</p>
        <footer class="ui-dialog-footer">
          <button class="ui-button" type="button" data-variant="secondary" :disabled="busy" @click="closeInstall">{{ s('Cancel', '取消') }}</button>
          <button class="ui-button" type="submit" data-variant="primary" :disabled="busy || !source.location.trim()" :aria-busy="busy">{{ busy ? s('Installing…', '正在安装…') : s('Install', '安装') }}</button>
        </footer>
      </form>
    </dialog>
  </article>
</template>
