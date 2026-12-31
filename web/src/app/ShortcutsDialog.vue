<script setup lang="ts">
import { computed, nextTick, onBeforeUnmount, ref, useId, watch } from "vue"
import { useI18n } from "vue-i18n"
import { Search, X } from "lucide-vue-next"
import { useUiStore } from "../stores/ui"
import { SHORTCUT_GROUPS, SHORTCUT_HELP, keyCaps, keyText, shortcutContext, shortcutKeys, type ShortcutCommand, type ShortcutGroup } from "./shortcuts"
import { useDialogImeGuard } from "../components/dialog-ime"

/** Every keyboard shortcut of the app by group, filtered by what is typed. */
const props = defineProps<{ command?: (command: ShortcutCommand, dry: boolean) => boolean }>()
const { t } = useI18n()
const ui = useUiStore()
const ime = useDialogImeGuard()
const id = useId()
const dialog = ref<HTMLDialogElement>()
const field = ref<HTMLInputElement>()
const query = ref("")
const context = shortcutContext()
type GroupFilter = ShortcutGroup | "all"
const activeGroup = ref<GroupFilter>("all")
const activeKey = ref<string>()
type HighlightPart = { text: string; hit: boolean }
const CAP_ALIASES: Record<string, string> = {
  "⌘": "cmd command ⌘",
  "⇧": "shift ⇧",
  "⌥": "alt option ⌥",
  "⌃": "ctrl control ⌃",
  "↵": "enter return ↵",
  "⌫": "backspace delete ⌫",
  "⎋": "esc escape ⎋",
  "⇥": "tab ⇥",
  "↑": "up ↑",
  "↓": "down ↓",
}

/** Each row with its alternative keys as key caps; a command without keys here is left out. */
const rows = computed(() => SHORTCUT_HELP.flatMap((row, index) => {
  const keys = "command" in row ? shortcutKeys(row.command, context) : row.keys
  if (keys.length === 0) return []
  const alternatives = keys.map((key) => keyCaps(key, context.mac))
  const label = t(row.label)
  const keySearch = keys.map((key) => {
    const words = key.split("+").map((part) => part === "cmd" ? "cmd command ⌘" : part === "ctrl" ? "ctrl control ⌃" : part === "alt" ? "alt option ⌥" : part === "shift" ? "shift ⇧" : part).join(" ")
    return `${key} ${key.replace(/\+/g, " ")} ${keyText(key, context.mac)} ${words}`
  }).join(" ")
  const command = "command" in row ? row.command : undefined
  const executable = command !== undefined && props.command?.(command, true) === true
  return [{
    key: `${row.group}:${row.label}:${index}`,
    group: row.group,
    label,
    alternatives,
    command,
    executable,
    search: `${label} ${alternatives.map((caps) => caps.join(" ")).join(" ")} ${keySearch}`.toLocaleLowerCase(),
  }]
}))

const words = computed(() => query.value.trim().toLocaleLowerCase().split(/\s+/).filter((word) => word !== ""))
const searchMatched = computed(() => rows.value.filter((row) => words.value.every((word) => row.search.includes(word))))
const groupCounts = computed(() => {
  const counts: Record<ShortcutGroup, number> = { general: 0, panes: 0, composer: 0 }
  for (const row of searchMatched.value) counts[row.group] += 1
  return counts
})
const highlightTerms = computed(() => {
  const raw = query.value.trim().toLocaleLowerCase()
  if (raw === "") return { text: [] as string[], cap: [] as string[] }
  const text = raw.split(/\s+/).filter((word) => word !== "")
  const cap = new Set<string>(raw.split(/[\s+]+/).filter((word) => word !== ""))
  for (const term of [...cap]) {
    if (/[⌘⇧⌥⌃]/.test(term)) for (const character of term) cap.add(character)
  }
  return { text, cap: [...cap] }
})

function highlighted(text: string, terms: readonly string[]): HighlightPart[] {
  if (terms.length === 0) return [{ text, hit: false }]
  const escaped = terms
    .filter((term) => term !== "")
    .map((term) => term.replace(/[.*+?^${}()|[\]\\]/g, "\\$&"))
    .sort((left, right) => right.length - left.length)
  if (escaped.length === 0) return [{ text, hit: false }]
  const pattern = new RegExp(`(${escaped.join("|")})`, "gi")
  const matched = new Set(terms.map((term) => term.toLocaleLowerCase()))
  return text.split(pattern).filter((part) => part !== "").map((part) => ({ text: part, hit: matched.has(part.toLocaleLowerCase()) }))
}

function capAlias(cap: string): string {
  return `${cap} ${CAP_ALIASES[cap] ?? ""}`.toLocaleLowerCase()
}

function capParts(cap: string, terms: readonly string[]): HighlightPart[] {
  const parts = highlighted(cap, terms)
  if (parts.some((part) => part.hit)) return parts
  const alias = capAlias(cap)
  return terms.some((term) => alias.includes(term)) ? [{ text: cap, hit: true }] : parts
}

const groups = computed(() => {
  const { text, cap } = highlightTerms.value
  return SHORTCUT_GROUPS.flatMap((group) => {
    if (activeGroup.value !== "all" && activeGroup.value !== group) return []
    const items = searchMatched.value.filter((row) => row.group === group).map((row) => ({
      ...row,
      labelParts: highlighted(row.label, text),
      alternativeParts: row.alternatives.map((caps) => caps.map((capText) => capParts(capText, cap))),
    }))
    return items.length > 0 ? [{ group, rows: items }] : []
  })
})
const shownRows = computed(() => groups.value.flatMap((entry) => entry.rows))
const executableRows = computed(() => shownRows.value.filter((row) => row.executable))
watch(() => executableRows.value.map((row) => row.key), (keys) => {
  if (activeKey.value !== undefined && keys.includes(activeKey.value)) return
  activeKey.value = keys[0]
}, { immediate: true })

watch(() => ui.shortcutsOpen, async (open) => {
  await nextTick()
  const element = dialog.value
  if (ui.shortcutsOpen !== open || element === undefined || !element.isConnected) return
  if (open && !element.open) {
    query.value = ""
    activeGroup.value = "all"
    ime.composing.value = false
    element.showModal()
    field.value?.focus()
    void nextTick(() => {
      if (ui.shortcutsOpen && dialog.value?.open) activeKey.value = executableRows.value[0]?.key
    })
  } else if (!open && element.open) element.close()
}, { immediate: true })
onBeforeUnmount(() => {
  if (dialog.value?.open) dialog.value.close()
})

function scrollActive(): void {
  void nextTick(() => {
    const element = dialog.value
    if (element === undefined || typeof element.querySelectorAll !== "function") return
    const rows = [...element.querySelectorAll<HTMLElement>("[data-shortcut-key]")]
    rows.find((row) => row.dataset.shortcutKey === activeKey.value)?.scrollIntoView?.({ block: "nearest" })
  })
}

function moveActive(delta: 1 | -1): void {
  const rows = executableRows.value
  if (rows.length === 0) return
  const current = rows.findIndex((row) => row.key === activeKey.value)
  const next = (current + delta + rows.length) % rows.length
  activeKey.value = rows[next]!.key
  scrollActive()
}

function runRow(row: { executable: boolean; command?: ShortcutCommand }): void {
  if (!row.executable || row.command === undefined) return
  const command = row.command
  dialog.value?.close()
  ui.shortcutsOpen = false
  if (command === "showShortcuts") return
  props.command?.(command, false)
}

function onSearchKeydown(event: KeyboardEvent): void {
  if (ime.active(event)) {
    if (event.key === "Enter" || event.key === "Escape") {
      event.preventDefault()
      event.stopPropagation()
    }
    return
  }
  if (event.key === "ArrowDown" || event.key === "ArrowUp") {
    if (executableRows.value.length === 0) return
    event.preventDefault()
    moveActive(event.key === "ArrowDown" ? 1 : -1)
    return
  }
  if (event.key === "Enter" && !event.altKey && !event.ctrlKey && !event.metaKey && !event.shiftKey) {
    const row = executableRows.value.find((entry) => entry.key === activeKey.value)
    if (row === undefined) return
    event.preventDefault()
    runRow(row)
    return
  }
  if (event.key === "Escape" && query.value !== "") {
    event.preventDefault()
    event.stopPropagation()
    query.value = ""
  }
}

/** Esc while composing belongs to the input method; a query clears before the dialog closes. */
function onCancel(event: Event): void {
  if (!ime.composing.value && !ime.recentlyComposing() && query.value !== "" && (event as Event & { isComposing?: boolean }).isComposing !== true) {
    event.preventDefault()
    query.value = ""
    field.value?.focus()
    return
  }
  ime.cancel(event, () => dialog.value?.close())
}

/** A press on the backdrop, outside the dialog's box, closes it. */
function onClick(event: MouseEvent): void {
  const element = dialog.value
  if (element === undefined || event.target !== element) return
  const box = element.getBoundingClientRect()
  if (event.clientX < box.left || event.clientX > box.right || event.clientY < box.top || event.clientY > box.bottom) element.close()
}
</script>

<template>
  <dialog ref="dialog" class="ui-dialog shortcuts-dialog" data-size="md" :aria-labelledby="id" @cancel="onCancel" @compositionstart="ime.onCompositionStart" @compositionend="ime.onCompositionEnd" @close="ui.shortcutsOpen = false" @click="onClick">
    <header class="ui-dialog-header">
      <h2 :id="id" class="ui-dialog-title">{{ t("shortcuts.title") }}</h2>
      <button type="button" class="ui-icon-button ui-dialog-close" data-variant="ghost" data-size="sm" :aria-label="t('common.close')" @click="dialog?.close()"><X aria-hidden="true" /></button>
    </header>
    <div class="ui-field-wrap shortcuts-search">
      <Search aria-hidden="true" />
      <input ref="field" v-model="query" class="ui-field" data-size="md" type="search" :placeholder="t('shortcuts.search')" :aria-label="t('shortcuts.search')" @blur="ime.composing.value = false" @keydown="onSearchKeydown">
      <span class="ui-badge shortcuts-count" data-mono>{{ shownRows.length }}</span>
    </div>
    <div class="shortcuts-filters" role="group" :aria-label="t('shortcuts.filter')">
      <button type="button" class="ui-chip" :aria-pressed="activeGroup === 'all'" @click="activeGroup = 'all'">{{ t("shortcuts.all") }}<span class="ui-badge" data-size="sm" data-mono>{{ searchMatched.length }}</span></button>
      <button v-for="group in SHORTCUT_GROUPS" :key="group" type="button" class="ui-chip" :aria-pressed="activeGroup === group" @click="activeGroup = group">{{ t(`shortcuts.group.${group}`) }}<span class="ui-badge" data-size="sm" data-mono>{{ groupCounts[group] }}</span></button>
    </div>
    <div class="shortcuts-body">
      <section v-for="entry in groups" :key="entry.group" class="shortcuts-group" :aria-labelledby="`${id}-${entry.group}`">
        <h3 :id="`${id}-${entry.group}`">{{ t(`shortcuts.group.${entry.group}`) }}</h3>
        <dl>
          <div
            v-for="row in entry.rows"
            :key="row.key"
            class="shortcuts-row"
            :class="{ 'is-executable': row.executable, 'is-active': row.executable && row.key === activeKey }"
            :data-shortcut-key="row.key"
            @mouseenter="row.executable && (activeKey = row.key)"
            @click="runRow(row)"
          >
            <dt>
              <span class="shortcuts-label"><template v-for="(part, at) in row.labelParts" :key="at"><mark v-if="part.hit" class="shortcuts-hit">{{ part.text }}</mark><template v-else>{{ part.text }}</template></template></span>
            </dt>
            <span v-if="row.executable" class="ui-badge shortcuts-run-hint" data-tone="primary" data-size="sm">{{ t("shortcuts.runHint") }}</span>
            <dd>
              <template v-for="(caps, index) in row.alternativeParts" :key="index">
                <span v-if="index > 0" class="shortcuts-or">/</span>
                <kbd v-for="(cap, at) in caps" :key="at" class="ui-kbd"><template v-for="(part, partIndex) in cap" :key="partIndex"><mark v-if="part.hit" class="shortcuts-hit">{{ part.text }}</mark><template v-else>{{ part.text }}</template></template></kbd>
              </template>
            </dd>
          </div>
        </dl>
      </section>
      <p v-if="groups.length === 0" class="shortcuts-empty" role="status">{{ t("shortcuts.none") }}</p>
    </div>
  </dialog>
</template>

<style scoped>
/* A fixed height keeps the dialog in place while filtering and during exit transition. */
.shortcuts-dialog { height: min(640px, calc(100dvh - var(--space-8))); flex-direction: column; }
.shortcuts-dialog[open] { display: flex; }
.shortcuts-search { margin-top: var(--space-4); }
.shortcuts-search .ui-field { padding-right: 44px; }
.shortcuts-count { position: absolute; right: var(--space-2); pointer-events: none; font-variant-numeric: tabular-nums; }
.shortcuts-filters { display: flex; gap: var(--space-1); margin-top: var(--space-2); overflow-x: auto; scrollbar-width: none; }
.shortcuts-filters::-webkit-scrollbar { display: none; }
.shortcuts-filters .ui-chip:has(> .ui-badge) { gap: 5px; padding-right: 4px; }
.shortcuts-filters .ui-badge { min-width: 18px; height: 18px; padding: 0 5px; font-size: var(--text-2xs); }
.shortcuts-body { min-height: 0; flex: 1; overflow-y: auto; margin: var(--space-3) calc(-1 * var(--space-5)) calc(-1 * var(--space-5)); padding: 0 var(--space-5) var(--space-5); }
.shortcuts-group + .shortcuts-group { margin-top: var(--space-4); }
.shortcuts-group h3 { margin: 0 0 var(--space-1); color: var(--muted-foreground); font-size: var(--text-xs); font-weight: var(--weight-medium); }
.shortcuts-group dl { margin: 0; }
.shortcuts-row { display: flex; min-height: 32px; align-items: center; justify-content: space-between; gap: var(--space-3); border-bottom: 1px solid var(--border); }
.shortcuts-row:last-child { border-bottom: 0; }
.shortcuts-row.is-executable { cursor: pointer; }
.shortcuts-row.is-executable:hover { background: var(--hover); }
.shortcuts-row.is-active { background: var(--primary-soft); box-shadow: inset 2px 0 0 var(--primary); }
.shortcuts-row dt { display: flex; min-width: 0; flex: 1; align-items: center; color: var(--foreground); font-size: var(--text-md); }
.shortcuts-label { min-width: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.shortcuts-run-hint { flex: none; opacity: 0; white-space: nowrap; transition: opacity var(--duration-hover) ease; }
.shortcuts-row.is-executable:hover .shortcuts-run-hint, .shortcuts-row.is-active .shortcuts-run-hint { opacity: 1; }
.shortcuts-row dd { display: flex; flex: none; align-items: center; gap: var(--space-1); margin: 0; }
.shortcuts-row .ui-kbd { min-width: 22px; height: 22px; padding: 0 var(--space-1); font-family: var(--font-sans); font-size: var(--text-sm); }
.shortcuts-hit { border-radius: 2px; background: var(--highlight); color: var(--foreground); box-shadow: inset 0 -1px 0 var(--primary-ink); }
.ui-kbd .shortcuts-hit { box-shadow: none; color: var(--foreground); }
.shortcuts-or { color: var(--muted-foreground); font-size: var(--text-xs); }
.shortcuts-empty { margin: 0; padding: var(--space-6) 0 var(--space-2); color: var(--muted-foreground); text-align: center; }
</style>
