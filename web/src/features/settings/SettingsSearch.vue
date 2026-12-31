<script setup lang="ts">
import { computed, nextTick, onActivated, onBeforeUnmount, onDeactivated, onMounted, ref, useId, watch } from "vue"
import { useRouter } from "vue-router"
import { useI18n } from "vue-i18n"
import { Search, X } from "lucide-vue-next"
import { settingsMessages } from "../../i18n/settings"
import { useSettingsText } from "../../i18n/settings-general"
import { shortcutContext } from "../../app/shortcuts"
import { recentlyComposing } from "../../components/dialog-ime"
import { searchSettings, type SettingsHit } from "./registry"

/** The settings search: pages and preference rows, opened at the row. */
const query = defineModel<string>({ required: true })
const { t } = useI18n({ messages: settingsMessages })
const s = useSettingsText()
const router = useRouter()
const id = useId()
const field = ref<HTMLInputElement>()
const active = ref(0)
const mac = shortcutContext().mac
const findKey = mac ? "⌘F" : "Ctrl+F"

const hits = computed(() => searchSettings(query.value, (page) => `${t(page)} ${settingsMessages.en[page]} ${settingsMessages["zh-CN"][page]}`))
watch(query, () => { active.value = 0 })

function label(hit: SettingsHit): string {
  return hit.setting === undefined ? t(hit.page) : s(hit.setting.label[0], hit.setting.label[1])
}

function description(hit: SettingsHit): string {
  const value = hit.setting?.description
  return value === undefined ? "" : s(value[0], value[1])
}

function matchParts(value: string): Array<{ text: string; hit: boolean }> {
  const needle = query.value.trim()
  if (needle === "") return [{ text: value, hit: false }]
  const terms = [...new Set(needle.split(/\s+/).filter(Boolean))]
    .sort((left, right) => right.length - left.length)
    .map((term) => term.replace(/[.*+?^${}()|[\]\\]/g, "\\$&"))
  if (terms.length === 0) return [{ text: value, hit: false }]
  const pattern = new RegExp(`(${terms.join("|")})`, "gi")
  const parts: Array<{ text: string; hit: boolean }> = []
  let last = 0
  for (const match of value.matchAll(pattern)) {
    const index = match.index ?? 0
    if (index > last) parts.push({ text: value.slice(last, index), hit: false })
    parts.push({ text: match[0], hit: true })
    last = index + match[0].length
  }
  if (last < value.length) parts.push({ text: value.slice(last), hit: false })
  return parts.length === 0 ? [{ text: value, hit: false }] : parts
}

function clearQuery(): void {
  query.value = ""
  field.value?.focus()
}

let opening = false
async function open(hit: SettingsHit): Promise<void> {
  if (opening) return
  const target = { path: `/settings/${hit.page}`, hash: hit.setting === undefined ? "" : `#setting-${hit.setting.id}` }
  const destination = router.resolve(target)
  opening = true
  try {
    await router.push(target)
    // A blocked leave guard keeps the route (and the search) where it was.
    if (router.currentRoute.value.fullPath === destination.fullPath) query.value = ""
  } finally {
    opening = false
  }
}

function onKey(event: KeyboardEvent): void {
  if (event.isComposing || event.keyCode === 229 || recentlyComposing()) {
    if (event.key === "Escape") event.stopPropagation()
    return
  }
  const count = hits.value.length
  if (event.key === "ArrowDown" || event.key === "ArrowUp") {
    event.preventDefault()
    if (count > 0) {
      active.value = (active.value + (event.key === "ArrowDown" ? 1 : -1) + count) % count
      const index = active.value
      void nextTick(() => {
        if (typeof document === "undefined" || typeof document.getElementById !== "function") return
        document.getElementById(`${id}-${index}`)?.scrollIntoView?.({ block: "nearest" })
      })
    }
  } else if (event.key === "Enter") {
    event.preventDefault()
    const hit = hits.value[active.value]
    if (hit !== undefined) void open(hit)
  } else if (event.key === "Escape" && query.value !== "") {
    event.preventDefault()
    event.stopPropagation()
    query.value = ""
  }
}

/** ⌘F (Ctrl+F) finds a setting, as in Claude Code's settings. */
function onFind(event: KeyboardEvent): void {
  if (event.isComposing || event.keyCode === 229 || recentlyComposing()) return
  if ((mac ? !event.metaKey || event.ctrlKey : !event.ctrlKey || event.metaKey) || event.altKey || event.shiftKey || event.key.toLowerCase() !== "f") return
  if (document.querySelector("dialog[open]") !== null) return
  event.preventDefault()
  field.value?.focus()
  field.value?.select()
}
let findingAttached = false
function attachFind(): void {
  if (findingAttached) return
  findingAttached = true
  document.addEventListener("keydown", onFind)
}
function detachFind(): void {
  if (!findingAttached) return
  findingAttached = false
  document.removeEventListener("keydown", onFind)
}
onMounted(attachFind)
onActivated(attachFind)
onDeactivated(detachFind)
onBeforeUnmount(detachFind)
</script>

<template>
  <div class="settings-search">
    <div class="ui-field-wrap">
      <Search aria-hidden="true" />
      <input
        ref="field"
        v-model="query"
        class="ui-field"
        data-size="md"
        type="search"
        role="combobox"
        aria-autocomplete="list"
        :aria-expanded="query.trim() !== ''"
        :aria-controls="`${id}-results`"
        :aria-activedescendant="query.trim() !== '' && hits.length > 0 ? `${id}-${active}` : undefined"
        :placeholder="t('findSetting')"
        :aria-label="t('findSetting')"
        @keydown="onKey"
      >
      <kbd v-if="query === ''" class="ui-kbd settings-search-hint" aria-hidden="true">{{ findKey }}</kbd>
      <button v-else type="button" class="ui-icon-button settings-search-clear" data-variant="ghost" data-size="xs" :aria-label="t('clearSearch')" v-tooltip="t('clearSearch')" @click="clearQuery">
        <X aria-hidden="true" />
      </button>
    </div>
    <ul v-if="query.trim() !== ''" :id="`${id}-results`" class="settings-results" role="listbox" :aria-label="t('findSetting')">
      <li
        v-for="(hit, index) in hits"
        :id="`${id}-${index}`"
        :key="`${hit.page}:${hit.setting?.id ?? ''}`"
        role="option"
        :aria-selected="index === active"
        @mousemove="active = index"
        @click="open(hit)"
      >
        <span class="settings-result-label">
          <template v-for="(part, partIndex) in matchParts(label(hit))" :key="partIndex">
            <mark v-if="part.hit" class="settings-search-hit">{{ part.text }}</mark>
            <template v-else>{{ part.text }}</template>
          </template>
        </span>
        <p v-if="hit.setting && description(hit) !== ''" class="settings-result-desc">
          <template v-for="(part, partIndex) in matchParts(description(hit))" :key="partIndex">
            <mark v-if="part.hit" class="settings-search-hit">{{ part.text }}</mark>
            <template v-else>{{ part.text }}</template>
          </template>
        </p>
        <small v-if="hit.setting">{{ t(hit.page) }}</small>
      </li>
      <li v-if="hits.length === 0" class="settings-results-empty" role="status">{{ t("noSetting") }}</li>
    </ul>
  </div>
</template>

<style scoped>
.settings-search { margin-bottom: var(--space-3); }
.settings-search-clear { position: absolute; top: 50%; right: var(--space-1); transform: translateY(-50%); color: var(--muted-foreground); }
.settings-search .ui-field-wrap:has(> .settings-search-clear) .ui-field { padding-right: 36px; }
.settings-results { display: grid; gap: 2px; margin: var(--space-2) 0 0; padding: 0; list-style: none; }
.settings-results [role="option"] { display: flex; min-width: 0; flex-direction: column; gap: 2px; padding: 8px 12px; border-radius: var(--radius-lg); color: var(--fg-2); font-size: var(--text-md); cursor: pointer; }
.settings-results [role="option"] > span { overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.settings-result-desc { margin: 0; overflow: hidden; color: var(--muted-foreground); font-size: var(--text-xs); line-height: var(--leading-snug); text-overflow: ellipsis; white-space: nowrap; }
.settings-search-hit { padding: 0 1px; border-radius: 2px; background: var(--primary-soft); color: var(--primary-ink); }
.settings-results [role="option"] > small { color: var(--muted-foreground); font-size: var(--text-xs); }
.settings-results [aria-selected="true"] { background: var(--primary-soft); color: var(--primary-ink); }
.settings-results-empty { padding: var(--space-4) 12px; color: var(--muted-foreground); font-size: var(--text-md); }
</style>
