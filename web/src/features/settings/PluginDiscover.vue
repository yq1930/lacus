<script setup lang="ts">
import { computed, ref, watch } from "vue"
import { useI18n } from "vue-i18n"
import { Search } from "lucide-vue-next"
import UiSelect, { type UiSelectOption } from "../../components/UiSelect.vue"
import { useSettingsText } from "../../i18n/settings-general"
import type { Market, MarketPlugin } from "../../rpc/general-settings"
import { categoryLabel } from "./market-source"

/** The plugins of every added marketplace, to browse and install. */
const props = defineProps<{ markets: Market[] | undefined; loading?: boolean; busy: boolean; installing: string | undefined; canInstall: boolean; canAdd: boolean; addingOfficial: boolean }>()
const emit = defineEmits<{ install: [market: string, plugin: string]; addOfficial: []; showMarkets: [] }>()
const s = useSettingsText()
const { locale } = useI18n()
const chinese = computed(() => locale.value.startsWith("zh"))
const search = ref("")
/** The marketplace the user picked; "" shows all of them. */
const market = ref("")
const category = ref("")

type Entry = { market: string; plugin: MarketPlugin }

const entries = computed<Entry[]>(() => props.markets?.flatMap((item) => item.plugins.map((plugin) => ({ market: item.name, plugin }))) ?? [])
const matching = computed(() => {
  const query = search.value.trim().toLocaleLowerCase()
  const scoped = market.value === "" ? entries.value : entries.value.filter((entry) => entry.market === market.value)
  if (query === "") return scoped
  return scoped.filter(({ plugin }) => [plugin.name, plugin.displayName ?? "", plugin.description ?? "", plugin.category ?? "", plugin.category === undefined ? "" : categoryLabel(plugin.category, chinese.value), ...plugin.keywords].some((text) => text.toLocaleLowerCase().includes(query)))
})
const categories = computed(() => {
  const counts = new Map<string, number>()
  for (const { plugin } of matching.value) {
    if (plugin.category !== undefined) counts.set(plugin.category, (counts.get(plugin.category) ?? 0) + 1)
  }
  return [...counts.entries()].map(([name, count]) => ({ name, count })).sort((left, right) => right.count - left.count || left.name.localeCompare(right.name))
})
watch(categories, (list) => {
  if (category.value !== "" && !list.some((item) => item.name === category.value)) category.value = ""
})
const shown = computed(() => category.value === "" ? matching.value : matching.value.filter(({ plugin }) => plugin.category === category.value))
const multiple = computed(() => (props.markets?.length ?? 0) > 1)
const marketOptions = computed<UiSelectOption[]>(() => [
  { value: "", label: s("All marketplaces", "全部市场") },
  ...(props.markets ?? []).map((item) => ({ value: item.name, label: item.name })),
])
const failed = computed(() => props.markets?.filter((item) => item.error !== undefined) ?? [])
watch(() => props.markets, (next) => {
  if (market.value !== "" && !next?.some((item) => item.name === market.value)) market.value = ""
})

function key(entry: Entry): string { return `${entry.market}/${entry.plugin.name}` }
function meta(entry: Entry): string[] {
  const plugin = entry.plugin
  const parts: string[] = []
  if (plugin.category !== undefined) parts.push(categoryLabel(plugin.category, chinese.value))
  if (plugin.author !== undefined) parts.push(plugin.author)
  // Which marketplace a plugin is from only matters while all of them are listed.
  if (multiple.value && market.value === "") parts.push(entry.market)
  return parts
}
function capabilities(plugin: MarketPlugin): string[] {
  const components = plugin.components
  if (components === undefined) return []
  const parts: string[] = []
  if (components.skills > 0) parts.push(s(`${components.skills} skills`, `${components.skills} 个技能`))
  if (components.commands > 0) parts.push(s(`${components.commands} commands`, `${components.commands} 个命令`))
  if (components.agents > 0) parts.push(s(`${components.agents} subagents`, `${components.agents} 个子代理`))
  if (components.mcp) parts.push("MCP")
  if (components.hooks) parts.push(s("Hooks", "钩子"))
  if (components.lsp) parts.push(s("Language servers", "语言服务器"))
  if (components.code) parts.push(s("Code", "代码"))
  return parts
}
function reasonTitle(plugin: MarketPlugin): string | undefined {
  switch (plugin.reason) {
    case "unsupported_source": return s("Lacus cannot install from this kind of source yet.", "Lacus 暂不支持从这种来源安装。")
    case "nothing_usable": return s("It has nothing Lacus runs yet.", "它没有 Lacus 现在能运行的内容。")
    default: return undefined
  }
}
</script>

<template>
  <div>
    <template v-if="loading && markets === undefined">
      <div class="plugin-skeleton" role="status" :aria-label="s('Loading marketplaces…', '正在加载插件市场…')">
        <div class="ui-skeleton plugin-skeleton-bar" />
        <div v-for="index in 3" :key="index" class="ui-skeleton plugin-skeleton-card" />
      </div>
    </template>
    <template v-if="markets !== undefined">
      <div v-if="markets.length === 0" class="settings-panel settings-empty plugin-empty">
        <p role="status">{{ s('No plugin marketplaces yet. Add one to browse and install plugins here.', '还没有插件市场。添加一个市场后，就能在这里浏览并安装插件。') }}</p>
        <div class="settings-inline-actions plugin-empty-actions">
          <button class="ui-button" type="button" data-variant="primary" :disabled="busy || !canAdd" :aria-busy="addingOfficial" @click="emit('addOfficial')">{{ addingOfficial ? s('Adding…', '正在添加…') : s('Add the Claude plugin marketplace', '添加 Claude 官方插件市场') }}</button>
          <button class="ui-button" type="button" data-variant="secondary" @click="emit('showMarkets')">{{ s('Add another marketplace', '添加其他市场') }}</button>
        </div>
      </div>
      <template v-else>
        <div class="settings-list-toolbar">
          <label class="ui-field-wrap">
            <Search aria-hidden="true" />
            <input v-model="search" class="ui-field" type="search" data-size="md" :placeholder="s('Search plugins', '搜索插件')" :aria-label="s('Search plugins', '搜索插件')">
          </label>
          <UiSelect v-if="multiple" v-model="market" :options="marketOptions" size="md" class="plugin-market-filter" :aria-label="s('Marketplace', '市场')" />
        </div>
        <p v-for="item in failed" :key="`error:${item.name}`" class="ui-banner settings-banner" data-tone="danger" role="alert">
          {{ s(`${item.name} could not be read: ${item.error}`, `无法读取「${item.name}」：${item.error}`) }}
        </p>
        <div v-if="matching.length" class="plugin-chips">
          <button class="ui-chip" type="button" :aria-pressed="category === ''" @click="category = ''">{{ s('All', '全部') }}</button>
          <button v-for="item in categories" :key="item.name" class="ui-chip" type="button" :aria-pressed="category === item.name" @click="category = category === item.name ? '' : item.name">{{ categoryLabel(item.name, chinese) }} ({{ item.count }})</button>
        </div>
        <p class="plugin-count">{{ s(`${shown.length} plugins`, `共 ${shown.length} 个插件`) }}</p>
        <div v-if="shown.length" class="settings-panel">
          <section v-for="entry in shown" :key="key(entry)" class="settings-item">
            <div class="settings-item-main">
              <h4 class="settings-item-title">
                {{ entry.plugin.displayName || entry.plugin.name }}
                <span v-if="entry.plugin.version" class="ui-badge" data-size="sm">{{ entry.plugin.version }}</span>
              </h4>
              <p v-if="entry.plugin.description" class="settings-item-desc">{{ entry.plugin.description }}</p>
              <p v-if="meta(entry).length" class="settings-item-meta">{{ meta(entry).join(' · ') }}</p>
              <div v-if="capabilities(entry.plugin).length" class="plugin-capabilities">
                <span v-for="capability in capabilities(entry.plugin)" :key="capability" class="ui-chip plugin-capability">{{ capability }}</span>
              </div>
            </div>
            <div class="settings-item-actions">
              <span v-if="entry.plugin.installed.length" class="ui-badge" data-tone="success">{{ s('Installed', '已安装') }}</span>
              <span v-else-if="!entry.plugin.installable" class="ui-badge" :title="reasonTitle(entry.plugin)">{{ s('Not supported', '暂不支持') }}</span>
              <button v-else class="ui-button" type="button" data-variant="secondary" data-size="sm" :disabled="busy || !canInstall" :aria-busy="installing === key(entry)" @click="emit('install', entry.market, entry.plugin.name)">
                {{ installing === key(entry) ? s('Installing…', '正在安装…') : s('Install', '安装') }}
              </button>
            </div>
          </section>
        </div>
        <p v-else class="settings-panel settings-empty" role="status">{{ s('No matching plugins.', '没有匹配的插件。') }}</p>
      </template>
    </template>
  </div>
</template>
