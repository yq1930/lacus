<script setup lang="ts">
import { onBeforeUnmount, ref } from "vue"
import { useI18n } from "vue-i18n"
import { Plus, RefreshCw, Trash2, X } from "lucide-vue-next"
import RowActionMenu from "../../components/RowActionMenu.vue"
import { useDialogImeGuard } from "../../components/dialog-ime"
import { useSettingsText } from "../../i18n/settings-general"
import type { Market, MarketSource } from "../../rpc/general-settings"
import { formatTurnTime } from "../session/transcript/timeline-time"
import { marketSource } from "./market-source"
import { pluginErrorMessage } from "./plugin-errors"

/** The added marketplaces, with the actions that fetch and remove them. */
const props = defineProps<{ markets: Market[] | undefined; busy: boolean; canAdd: boolean; canUpdate: boolean; canRemove: boolean; add: (source: Record<string, string>) => Promise<boolean> }>()
const emit = defineEmits<{ update: [name: string]; remove: [name: string] }>()
const s = useSettingsText()
const ime = useDialogImeGuard()
const { locale } = useI18n()
const dialog = ref<HTMLDialogElement>()
const text = ref("")
const dialogError = ref("")
const adding = ref(false)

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

function open(): void {
  text.value = ""
  dialogError.value = ""
  if (dialog.value && !dialog.value.open) dialog.value.showModal()
}
function close(): void {
  if (adding.value) return
  dialog.value?.close()
}
async function submit(): Promise<void> {
  if (adding.value || props.busy) return
  const source = marketSource(text.value)
  if (source === undefined) {
    dialogError.value = s("Enter a GitHub owner/repo, a Git URL or an absolute folder path.", "请填写 GitHub 的 owner/repo、Git 地址或文件夹的绝对路径。")
    return
  }
  dialogError.value = ""
  adding.value = true
  try {
    if (await props.add(source)) dialog.value?.close()
  } catch (cause) {
    dialogError.value = pluginErrorMessage(cause, s)
  } finally { adding.value = false }
}
onBeforeUnmount(() => dialog.value?.close())
</script>

<template>
  <div>
    <div class="settings-list-toolbar">
      <button class="ui-button" type="button" data-size="md" data-variant="primary" :disabled="busy || !canAdd" @click="open"><Plus aria-hidden="true" />{{ s('Add marketplace', '添加市场') }}</button>
    </div>
    <template v-if="markets !== undefined">
      <div v-if="markets.length" class="settings-panel">
        <section v-for="item in markets" :key="item.name" class="settings-item">
          <div class="settings-item-main">
            <h4 class="settings-item-title">{{ item.name }}</h4>
            <p v-if="item.description" class="settings-item-desc">{{ item.description }}</p>
            <p class="settings-item-meta">{{ meta(item).join(' · ') }}</p>
            <p v-if="item.error" class="ui-field-hint" data-tone="danger">{{ item.error }}</p>
          </div>
          <div class="settings-item-actions">
            <RowActionMenu :label="s(`More actions for ${item.name}`, `${item.name} 的更多操作`)">
              <button type="button" class="ui-menu-item" :disabled="busy || !canUpdate" @click="emit('update', item.name)"><RefreshCw aria-hidden="true" />{{ s('Update', '更新') }}</button>
              <hr class="ui-menu-separator">
              <button type="button" class="ui-menu-item" data-tone="danger" :disabled="busy || !canRemove" @click="emit('remove', item.name)"><Trash2 aria-hidden="true" />{{ s('Remove', '移除') }}</button>
            </RowActionMenu>
          </div>
        </section>
      </div>
      <p v-else class="settings-panel settings-empty" role="status">{{ s('No marketplaces added.', '还没有添加市场。') }}</p>
    </template>

    <dialog ref="dialog" class="ui-dialog" data-size="md" aria-labelledby="market-add-title" aria-describedby="market-add-note" @cancel="ime.cancel($event, close)" @compositionstart="ime.onCompositionStart" @compositionend="ime.onCompositionEnd">
      <form class="settings-form" @submit.prevent="submit">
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
