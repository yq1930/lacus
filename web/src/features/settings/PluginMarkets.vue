<script setup lang="ts">
import { onBeforeUnmount, ref } from "vue"
import { useI18n } from "vue-i18n"
import { Plus, RefreshCw, Trash2, X } from "lucide-vue-next"
import { useDialogImeGuard } from "../../components/dialog-ime"
import { useSettingsText } from "../../i18n/settings-general"
import type { Market, MarketSource } from "../../rpc/general-settings"
import { formatTurnTime } from "../session/transcript/timeline-time"
import { marketSource } from "./market-source"
import { pluginErrorMessage } from "./plugin-errors"

/** The added marketplaces, with the actions that fetch and remove them. */
const props = defineProps<{ markets: Market[] | undefined; loading?: boolean; busy: boolean; canAdd: boolean; canUpdate: boolean; canRemove: boolean; add: (source: Record<string, string>) => Promise<boolean> }>()
const emit = defineEmits<{ update: [name: string]; remove: [name: string] }>()
const s = useSettingsText()
const ime = useDialogImeGuard()
const { locale } = useI18n()
const dialog = ref<HTMLDialogElement>()
const text = ref("")
const dialogError = ref("")
const adding = ref(false)
let unmounted = false

function sourceText(source: MarketSource): string {
  if ("path" in source) return source.path
  const github = /^https?:\/\/github\.com\/([^/]+)\/([^/]+?)(?:\.git)?\/?$/.exec(source.git)
  if (github !== null) {
    const [, owner, repo] = github
    if (owner !== undefined && repo !== undefined) return `${owner}/${repo}`
  }
  return source.git
}
function meta(market: Market): string[] {
  const when = formatTurnTime(new Date(market.updated * 1000), locale.value)
  return [sourceText(market.source), s(`${market.plugins.length} plugins`, `${market.plugins.length} 个插件`), s(`Updated ${when}`, `更新于 ${when}`)]
}
function capabilities(market: Market): string[] {
  const labels = new Set<string>()
  for (const plugin of market.plugins) {
    const components = plugin.components
    if (components === undefined) continue
    if (components.skills > 0) labels.add(s("Skills", "技能"))
    if (components.commands > 0) labels.add(s("Commands", "命令"))
    if (components.agents > 0) labels.add(s("Subagents", "子代理"))
    if (components.mcp) labels.add("MCP")
    if (components.hooks) labels.add(s("Hooks", "钩子"))
    if (components.lsp) labels.add(s("Language servers", "语言服务器"))
    if (components.code) labels.add(s("Code", "代码"))
  }
  return [...labels]
}

function open(): void {
  text.value = ""
  ime.composing.value = false
  dialogError.value = ""
  if (dialog.value && !dialog.value.open) dialog.value.showModal()
}
function onClose(): void {
  ime.composing.value = false
  if (!adding.value) {
    text.value = ""
    dialogError.value = ""
  }
}
function close(): void {
  if (adding.value) return
  dialog.value?.close()
}
async function submit(): Promise<void> {
  if (adding.value || props.busy || !props.canAdd) return
  const source = marketSource(text.value)
  if (source === undefined) {
    dialogError.value = s("Enter a GitHub owner/repo, a Git URL or an absolute folder path.", "请填写 GitHub 的 owner/repo、Git 地址或文件夹的绝对路径。")
    return
  }
  dialogError.value = ""
  adding.value = true
  try {
    const added = await props.add(source)
    if (!unmounted && added) dialog.value?.close()
  } catch (cause) {
    if (!unmounted) dialogError.value = pluginErrorMessage(cause, s)
  } finally { if (!unmounted) adding.value = false }
}
onBeforeUnmount(() => {
  unmounted = true
  dialog.value?.close()
})
</script>

<template>
  <div>
    <template v-if="loading && markets === undefined">
      <div class="plugin-skeleton" role="status" :aria-label="s('Loading marketplaces…', '正在加载插件市场…')">
        <div class="ui-skeleton plugin-skeleton-bar" />
        <div v-for="index in 3" :key="index" class="ui-skeleton plugin-skeleton-card" />
      </div>
    </template>
    <div v-else class="settings-list-toolbar">
      <button class="ui-button" type="button" data-size="md" data-variant="primary" :disabled="busy || !canAdd" @click="open"><Plus aria-hidden="true" />{{ s('Add marketplace', '添加市场') }}</button>
    </div>
    <template v-if="markets !== undefined">
      <div v-if="markets.length" class="settings-panel">
        <section v-for="item in markets" :key="item.name" class="settings-item">
          <div class="settings-item-main">
            <h4 class="settings-item-title">{{ item.name }}</h4>
            <p v-if="item.description" class="settings-item-desc">{{ item.description }}</p>
            <p class="settings-item-meta">{{ meta(item).join(' · ') }}</p>
            <div v-if="capabilities(item).length" class="plugin-capabilities">
              <span v-for="capability in capabilities(item)" :key="capability" class="ui-chip plugin-capability">{{ capability }}</span>
            </div>
            <p v-if="item.error" class="ui-field-hint" data-tone="danger">{{ item.error }}</p>
          </div>
          <div class="settings-item-actions">
            <button type="button" class="ui-button" data-size="sm" data-variant="secondary" :disabled="busy || !canUpdate" @click="emit('update', item.name)"><RefreshCw aria-hidden="true" />{{ s('Update', '更新') }}</button>
            <button type="button" class="ui-button" data-size="sm" data-variant="danger-ghost" :disabled="busy || !canRemove" @click="emit('remove', item.name)"><Trash2 aria-hidden="true" />{{ s('Remove', '移除') }}</button>
          </div>
        </section>
      </div>
      <p v-else class="settings-panel settings-empty" role="status">{{ s('No marketplaces added.', '还没有添加市场。') }}</p>
    </template>

    <dialog ref="dialog" class="ui-dialog" data-size="md" aria-labelledby="market-add-title" aria-describedby="market-add-note" @cancel="ime.cancel($event, close)" @close="onClose" @compositionstart="ime.onCompositionStart" @compositionend="ime.onCompositionEnd" @focusout="ime.composing.value = false">
      <form class="settings-form" @keydown="ime.onFormKeydown" @submit.prevent="submit">
        <header class="ui-dialog-header">
          <div>
            <h2 id="market-add-title" class="ui-dialog-title">{{ s('Add marketplace', '添加插件市场') }}</h2>
            <p id="market-add-note" class="ui-dialog-description">{{ s('A GitHub repository, a Git URL or a local folder that has .claude-plugin/marketplace.json — the same format Claude Code uses.', '填写含有 .claude-plugin/marketplace.json 的 GitHub 仓库、Git 地址或本地文件夹，格式与 Claude Code 相同。') }}</p>
          </div>
          <button class="ui-icon-button ui-dialog-close" type="button" data-variant="close" data-size="sm" :aria-label="s('Close', '关闭')" :disabled="adding" @click="close"><X aria-hidden="true" /></button>
        </header>
        <label>
          <input v-model="text" class="ui-field" data-size="md" required autofocus spellcheck="false" :aria-label="s('Marketplace source', '市场来源')" placeholder="anthropics/claude-plugins-official">
          <span class="ui-field-hint">{{ s('Examples: owner/repo, https://…/repo.git, /path/to/folder', '例如：owner/repo、https://…/repo.git、/path/to/folder') }}</span>
        </label>
        <p v-if="dialogError" class="ui-field-hint" data-tone="danger" role="alert">{{ dialogError }}</p>
        <footer class="ui-dialog-footer">
          <button class="ui-button" type="button" data-variant="secondary" :disabled="adding" @click="close">{{ s('Cancel', '取消') }}</button>
          <button class="ui-button" type="submit" data-variant="primary" :disabled="adding || busy || !text.trim() || !canAdd" :aria-busy="adding">{{ adding ? s('Adding…', '正在添加…') : s('Add', '添加') }}</button>
        </footer>
      </form>
    </dialog>
  </div>
</template>
