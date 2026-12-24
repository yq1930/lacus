<script setup lang="ts">
import { computed } from "vue"
import { Check, Download, RefreshCw, Trash2 } from "lucide-vue-next"
import RowActionMenu from "../../components/RowActionMenu.vue"
import { useSettingsText } from "../../i18n/settings-general"
import type { PluginEntry } from "../../rpc/general-settings"
import { useConnectionStore } from "../../stores/connection"
import { shippedCandidate } from "./plugin-actions"

/** One plugin in a settings list: its state, an on/off switch and a menu with its other actions. */
const props = defineProps<{ plugin: PluginEntry; busy: boolean }>()
const emit = defineEmits<{ toggle: []; use: [id: string]; reload: []; update: [id: string]; remove: [id: string] }>()
const s = useSettingsText()
const connection = useConnectionStore()

const installed = computed(() => props.plugin.candidates.filter((candidate) => !shippedCandidate(candidate.id)))
const singleInstalled = computed(() => props.plugin.candidates.length <= 1 && installed.value.length === 1 ? installed.value[0] : undefined)
const hasOverflow = computed(() => props.plugin.candidates.length > 1 || installed.value.length > 1)
const current = computed(() => props.plugin.candidates.find((candidate) => candidate.id === props.plugin.use) ?? props.plugin.candidates[0])
const origin = computed(() => current.value?.origin)
/** A plugin is in use once an implementation is chosen; one without code reports no status of its own. */
const inUse = computed(() => props.plugin.use !== undefined)
const state = computed(() => {
  switch (props.plugin.status ?? (inUse.value ? "content" : "unused")) {
    case "running": return { tone: "success", label: s("Running", "运行中") }
    case "content": return { tone: "success", label: s("On", "已启用") }
    case "unused": return { tone: undefined, label: s("Not turned on", "未启用") }
    case "off": return { tone: undefined, label: s("Off", "已关闭") }
    case "stopped": return { tone: "warning", label: s("Stopped", "已停止") }
    case "pending": return { tone: "warning", label: s("Waiting for dependencies", "等待依赖") }
    case "failed": return { tone: "danger", label: s("Failed", "失败") }
    default: return { tone: "warning", label: props.plugin.status }
  }
})
function kindLabel(kind: string): string {
  switch (kind) {
    case "code": return s("Code", "代码")
    case "skills": return s("Skills", "技能")
    case "agents": return s("Subagents", "子代理")
    case "mcp": return "MCP"
    case "hooks": return s("Hooks", "钩子")
    case "lsp": return s("Language servers", "语言服务器")
    default: return kind
  }
}
const kinds = computed(() => [...new Set(current.value?.kinds.map((kind) => kindLabel(kind)) ?? [])])
</script>

<template>
  <section class="settings-item plugin-row" :aria-labelledby="`plugin-${plugin.name}`">
    <span class="settings-status" :data-tone="state.tone" aria-hidden="true" />
    <div class="settings-item-main">
      <h4 :id="`plugin-${plugin.name}`" class="settings-item-title">{{ plugin.name }}<span v-if="plugin.locked" class="ui-badge" data-size="sm">{{ s('Locked', '已锁定') }}</span></h4>
      <p class="settings-item-meta">{{ state.label }}<template v-if="current && !shippedCandidate(current.id) && current.id !== plugin.name"> · {{ current.id }}</template><template v-if="origin"> · {{ s(`From ${origin.market}`, `来自 ${origin.market}`) }}</template></p>
      <div v-if="kinds.length" class="plugin-capabilities" :aria-label="s('Capabilities', '能力')">
        <span v-for="kind in kinds" :key="kind" class="ui-chip plugin-capability">{{ kind }}</span>
      </div>
      <p v-if="plugin.error" class="ui-field-hint" data-tone="danger">{{ plugin.error }}</p>
      <p v-for="refusal in plugin.refused" :key="refusal.kind" class="ui-field-hint" data-tone="danger">{{ kindLabel(refusal.kind) }}{{ s(": ", "：") }}{{ refusal.error }}</p>
    </div>
    <div class="settings-item-actions">
      <button
        type="button"
        role="switch"
        class="ui-switch"
        :aria-checked="inUse"
        :aria-labelledby="`plugin-${plugin.name}`"
        :disabled="busy || connection.phase !== 'connected' || plugin.locked || !current || !connection.supports(inUse ? 'plugin.disable' : 'plugin.enable')"
        @click="emit('toggle')"
      />
      <button
        type="button"
        class="ui-icon-button"
        data-variant="ghost"
        data-size="sm"
        :aria-label="s('Reload', '重新加载')"
        v-tooltip="s('Reload', '重新加载')"
        :disabled="busy || connection.phase !== 'connected' || !inUse || !connection.supports('plugin.reload')"
        @click="emit('reload')"
      ><RefreshCw aria-hidden="true" /></button>
      <button
        v-if="singleInstalled?.git"
        type="button"
        class="ui-icon-button"
        data-variant="ghost"
        data-size="sm"
        :aria-label="s('Check for updates', '检查更新')"
        v-tooltip="s('Check for updates', '检查更新')"
        :disabled="busy || connection.phase !== 'connected' || !connection.supports('plugin.update')"
        @click="emit('update', singleInstalled.id)"
      ><Download aria-hidden="true" /></button>
      <button
        v-if="singleInstalled"
        type="button"
        class="ui-icon-button"
        data-variant="danger-ghost"
        data-size="sm"
        :aria-label="s('Remove', '移除')"
        v-tooltip="s('Remove', '移除')"
        :disabled="busy || connection.phase !== 'connected' || plugin.locked || !connection.supports('plugin.remove')"
        @click="emit('remove', singleInstalled.id)"
      ><Trash2 aria-hidden="true" /></button>
      <RowActionMenu v-if="hasOverflow" :label="s(`More actions for ${plugin.name}`, `${plugin.name} 的更多操作`)">
        <template v-if="plugin.candidates.length > 1">
          <p class="ui-menu-label">{{ s('Implementation', '实现') }}</p>
          <button v-for="candidate in plugin.candidates" :key="candidate.id" type="button" class="ui-menu-item" role="menuitemradio" :aria-checked="candidate.id === plugin.use" :disabled="busy || connection.phase !== 'connected' || plugin.locked || !connection.supports('plugin.enable')" @click="emit('use', candidate.id)">
            <span>{{ candidate.id }}</span><Check v-if="candidate.id === plugin.use" class="ui-menu-check" aria-hidden="true" />
          </button>
          <hr v-if="installed.length" class="ui-menu-separator">
        </template>
        <button v-for="candidate in installed.filter((item) => item.git)" :key="`update:${candidate.id}`" type="button" class="ui-menu-item" :disabled="busy || connection.phase !== 'connected' || !connection.supports('plugin.update')" @click="emit('update', candidate.id)">
          <Download aria-hidden="true" />{{ installed.length > 1 ? s(`Update ${candidate.id}`, `更新 ${candidate.id}`) : s('Check for updates', '检查更新') }}
        </button>
        <template v-if="installed.length">
          <hr v-if="installed.some((item) => item.git)" class="ui-menu-separator">
          <button v-for="candidate in installed" :key="`remove:${candidate.id}`" type="button" class="ui-menu-item" data-tone="danger" :disabled="busy || connection.phase !== 'connected' || plugin.locked || !connection.supports('plugin.remove')" @click="emit('remove', candidate.id)">
            <Trash2 aria-hidden="true" />{{ installed.length > 1 ? s(`Remove ${candidate.id}`, `移除 ${candidate.id}`) : s('Remove', '移除') }}
          </button>
        </template>
      </RowActionMenu>
    </div>
  </section>
</template>
