<script setup lang="ts">
import { computed, nextTick, watch } from "vue"
import { useRoute } from "vue-router"
import { useI18n } from "vue-i18n"
import { settingsMessages } from "../../i18n/settings"
import { useSettingsText } from "../../i18n/settings-general"
import { useAppearanceStore } from "../../stores/appearance"
import { useConnectionStore } from "../../stores/connection"
import { usePromptSuggestionStore } from "../../stores/prompt-suggestion"
import UiSelect, { type UiSelectOption } from "../../components/UiSelect.vue"
import { reloadSettingsOnReconnect } from "./context"
import ShortcutField from "./ShortcutField.vue"
import { SETTINGS, type Bilingual, type Setting, type SettingOption } from "./registry"

/** A page of the browser's preferences, its rows drawn from the settings registry. */
const props = defineProps<{ page: "appearance" | "general" }>()
const s = useSettingsText()
const { t } = useI18n()
const { t: pageText } = useI18n({ messages: settingsMessages })
const appearance = useAppearanceStore()
const route = useRoute()
const rows = computed(() => SETTINGS.filter((setting) => setting.page === props.page && (setting.available?.() ?? true)))
const promptSuggestion = usePromptSuggestionStore()
/** The general page's daemon switch is read whenever the page shows and after a reconnect. */
async function loadDaemonRows(): Promise<void> {
  if (props.page === "general") await promptSuggestion.load()
}
watch(() => props.page, () => void loadDaemonRows(), { immediate: true })
reloadSettingsOnReconnect(useConnectionStore(), loadDaemonRows)

function text(value: Bilingual): string {
  return s(value[0], value[1])
}

function optionLabel(option: SettingOption): string {
  return typeof option.label === "string" ? t(option.label) : text(option.label)
}

type SelectSetting = Extract<Setting, { control: "buttons" | "select" }>

function selectOptions(row: SelectSetting): UiSelectOption[] {
  const options = row.options.map((option) => ({ value: String(option.value), label: optionLabel(option) }))
  if (row.id === "auto-compact") {
    const current = Number(row.get())
    if (current > 0 && !options.some((option) => option.value === String(current))) {
      options.push({ value: String(current), label: `${Math.round(current / 1000)}K` })
    }
  }
  return options
}

function setSelect(row: SelectSetting, value: string): void {
  const option = row.options.find((item) => String(item.value) === value)
  if (option) row.set(option.value)
}

/** A row the settings search opened scrolls into view and flashes. */
watch(() => route.hash, async (hash) => {
  if (!hash.startsWith("#setting-")) return
  await nextTick()
  const row = document.getElementById(hash.slice(1))
  if (row === null) return
  row.scrollIntoView({ block: "center" })
  row.removeAttribute("data-highlighted")
  void row.offsetWidth
  row.setAttribute("data-highlighted", "")
}, { immediate: true })
</script>

<template>
  <article class="settings-page">
    <header>
      <h2 data-route-heading tabindex="-1">{{ pageText(page) }}</h2>
      <p>{{ s('Changes apply immediately on this device.', '更改立即在此设备上生效。') }}</p>
    </header>
    <p v-if="appearance.error" class="ui-banner settings-banner" data-tone="danger" role="alert">{{ appearance.error }}</p>
    <p v-if="page === 'general' && promptSuggestion.error" class="ui-banner settings-banner" data-tone="danger" role="alert">{{ promptSuggestion.error }}</p>
    <div v-if="rows.length" class="settings-panel">
      <section v-for="row in rows" :id="`setting-${row.id}`" :key="row.id" class="settings-control-line setting-row" :data-control="row.control" @animationend="($event.currentTarget as HTMLElement).removeAttribute('data-highlighted')">
        <div class="settings-control-label">
          <h3 :id="`setting-${row.id}-label`">{{ text(row.label) }}</h3>
          <p v-if="row.description" :id="`setting-${row.id}-description`">{{ text(row.description) }}</p>
        </div>
        <button v-if="row.control === 'switch'" type="button" role="switch" class="ui-switch" :aria-checked="row.get()" :aria-labelledby="`setting-${row.id}-label`" :aria-describedby="row.description ? `setting-${row.id}-description` : undefined" :disabled="row.id === 'prompt-suggestion' && promptSuggestion.saving" @click="row.set(!row.get())" />
        <ShortcutField v-else-if="row.control === 'shortcut'" :value="row.get()" :fallback="row.fallback" :failed="row.failed()" :labelledby="`setting-${row.id}-label`" :describedby="row.description ? `setting-${row.id}-description` : undefined" @change="row.set" />
        <UiSelect v-else-if="row.control === 'select'" :model-value="String(row.get())" :options="selectOptions(row)" size="md" :aria-labelledby="`setting-${row.id}-label`" :aria-describedby="row.description ? `setting-${row.id}-description` : undefined" @change="setSelect(row, $event)" />
        <div v-else class="ui-segmented setting-options" role="group" :aria-labelledby="`setting-${row.id}-label`" :aria-describedby="row.description ? `setting-${row.id}-description` : undefined">
          <button v-for="option in row.options" :key="option.value" type="button" :aria-pressed="row.get() === option.value" @click="row.set(option.value)">
            <component :is="option.icon" v-if="option.icon" :size="14" aria-hidden="true" />
            <span>{{ optionLabel(option) }}</span>
          </button>
        </div>
      </section>
    </div>
    <p v-else class="settings-panel settings-empty" role="status">{{ s('No general preferences are available on this device.', '此设备暂无可配置的通用选项。') }}</p>
  </article>
</template>

<style scoped>
.setting-row { scroll-margin: var(--space-6); }
.setting-row[data-highlighted] { animation: setting-flash 1.6s var(--ease-out); }
@keyframes setting-flash {
  0%, 40% { background: var(--primary-soft); box-shadow: inset 3px 0 var(--primary); }
  100% { background: transparent; box-shadow: none; }
}
.setting-options { min-height: var(--control-md); height: auto; max-width: 100%; flex-wrap: wrap; gap: 3px; }
.setting-options > button { display: inline-flex; min-height: 28px; align-items: center; justify-content: center; gap: var(--space-1); line-height: 1.2; }
.setting-options > button[aria-pressed="true"] { color: var(--primary-ink); }
</style>
