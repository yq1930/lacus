<script setup lang="ts">
import { computed, nextTick, onBeforeUnmount, ref, useId, watch } from "vue"
import { useI18n } from "vue-i18n"
import { FileText, Folder, Search } from "lucide-vue-next"
import type { TextMatch, TextSearch } from "../rpc/files"
import type { FileCandidate } from "../rpc/protocol"

/**
 * Finds a file of the workspace by name. With `grep`, a query that starts with
 * `?` searches the files' contents instead and offers the lines it finds.
 */
const props = defineProps<{ search: (query: string) => Promise<FileCandidate[]>; grep?: (query: string) => Promise<TextSearch>; title?: string }>()
const emit = defineEmits<{ select: [file: FileCandidate]; match: [found: TextMatch] }>()
const { t } = useI18n()
const id = useId()
const dialog = ref<HTMLDialogElement>()
const field = ref<HTMLInputElement>()
const query = ref("")
const mode = ref<"name" | "content">("name")
const candidates = ref<FileCandidate[]>([])
const found = ref<TextSearch>()
const activeIndex = ref(0)
const loading = ref(false)
const error = ref("")
let sequence = 0
let timer: ReturnType<typeof setTimeout> | undefined
let resetting = false

/** Whether the dialog searches file names or file contents. */
const searchMode = computed<"name" | "content">(() => props.grep !== undefined && mode.value === "content" ? "content" : "name")
/** The text to search the contents for, when the contents tab is active. */
const contents = computed(() => searchMode.value === "content" ? query.value.trim() : undefined)
/** The content matches by file, in the order found, each line split around its match. */
const groups = computed(() => {
  const byFile = new Map<string, Array<TextMatch & { parts: ReturnType<typeof parts>; index: number }>>()
  let index = 0
  for (const match of found.value?.matches ?? []) {
    const entry = { ...match, parts: parts(match.text), index: index++ }
    byFile.set(match.path, [...(byFile.get(match.path) ?? []), entry])
  }
  return [...byFile].map(([path, matches]) => ({ path, matches }))
})
const flatMatches = computed(() => groups.value.flatMap((group) => group.matches))
const activeCount = computed(() => contents.value !== undefined ? flatMatches.value.length : candidates.value.length)
const activeDescendant = computed(() => activeIndex.value >= 0 && activeIndex.value < activeCount.value ? optionId(activeIndex.value) : undefined)

function optionId(index: number): string {
  return `${id}-result-${index}`
}

watch([candidates, found], () => { activeIndex.value = 0 })

function resetResults(): void {
  candidates.value = []
  found.value = undefined
  activeIndex.value = 0
}

async function load(): Promise<void> {
  const request = ++sequence
  const text = contents.value
  loading.value = true
  error.value = ""
  try {
    if (text !== undefined) {
      const result = text === "" ? undefined : await props.grep!(text)
      if (request === sequence) found.value = result
    } else {
      const result = await props.search(query.value)
      if (request === sequence) candidates.value = result
    }
  } catch (cause) {
    if (request === sequence) error.value = cause instanceof Error ? cause.message : String(cause)
  } finally {
    if (request === sequence) loading.value = false
  }
}
function scrollActive(): void {
  void nextTick(() => {
    if (typeof document === "undefined" || typeof document.getElementById !== "function") return
    document.getElementById(optionId(activeIndex.value))?.scrollIntoView?.({ block: "nearest" })
  })
}
function onKeydown(event: KeyboardEvent): void {
  if (event.isComposing || event.keyCode === 229) return
  const count = activeCount.value
  if (event.key === "ArrowDown" || event.key === "ArrowUp") {
    if (count === 0) return
    event.preventDefault()
    activeIndex.value = (activeIndex.value + (event.key === "ArrowDown" ? 1 : -1) + count) % count
    scrollActive()
    return
  }
  if (event.key === "Enter") {
    event.preventDefault()
    if (contents.value !== undefined) {
      const match = flatMatches.value[activeIndex.value]
      if (match !== undefined) choose(match)
    } else {
      const candidate = candidates.value[activeIndex.value]
      if (candidate !== undefined) select(candidate)
    }
  }
}
watch(query, () => {
  if (resetting) return
  if (props.grep !== undefined && mode.value === "name" && query.value.startsWith("?")) {
    mode.value = "content"
    query.value = query.value.slice(1)
    return
  }
  scheduleLoad()
})
function scheduleLoad(delay = contents.value === undefined ? 150 : 300): void {
  ++sequence
  clearTimeout(timer)
  if (contents.value === "") {
    loading.value = false
    error.value = ""
    resetResults()
    return
  }
  loading.value = true
  resetResults()
  timer = setTimeout(() => void load(), delay)
}
function setMode(next: "name" | "content"): void {
  if (props.grep === undefined) return
  if (mode.value !== next) {
    mode.value = next
    scheduleLoad(0)
  }
  void nextTick(() => field.value?.focus())
}
async function open(): Promise<void> {
  resetting = true
  mode.value = "name"
  query.value = ""
  resetResults()
  dialog.value?.showModal()
  await nextTick()
  resetting = false
  clearTimeout(timer)
  field.value?.focus()
  void load()
}
function close(): void { ++sequence; clearTimeout(timer); loading.value = false; dialog.value?.close() }
function select(candidate: FileCandidate): void {
  if (candidate.dir) { query.value = `${candidate.relativePath}/`; return }
  emit("select", candidate)
  close()
}
function choose(match: TextMatch): void {
  emit("match", match)
  close()
}

/** A matched line around its first match of the searched text, as the search's smart case finds it. */
function parts(text: string): { before: string; hit: string; after: string } {
  const wanted = contents.value ?? ""
  const caseless = wanted === wanted.toLowerCase()
  const at = caseless ? text.toLowerCase().indexOf(wanted) : text.indexOf(wanted)
  const line = text.trimEnd()
  if (at < 0 || wanted === "") return { before: line, hit: "", after: "" }
  const start = Math.max(0, at - 40)
  return { before: `${start > 0 ? "…" : ""}${line.slice(start, at).trimStart()}`, hit: line.slice(at, at + wanted.length), after: line.slice(at + wanted.length) }
}
onBeforeUnmount(close)
defineExpose({ open, close })
</script>

<template>
  <dialog ref="dialog" class="ui-dialog file-dialog" data-size="lg" :aria-labelledby="id" @cancel.prevent="close" @close="close">
    <header class="ui-dialog-header"><h2 :id="id" class="ui-dialog-title">{{ title ?? t("composer.workspaceFiles") }}</h2></header>
    <div v-if="grep" class="ui-segmented file-search-tabs" role="tablist" :aria-label="t('files.searchMode')">
      <button type="button" role="tab" :aria-selected="searchMode === 'name'" :aria-controls="`${id}-results`" @click="setMode('name')">{{ t("files.tabNames") }}</button>
      <button type="button" role="tab" :aria-selected="searchMode === 'content'" :aria-controls="`${id}-results`" @click="setMode('content')">{{ t("files.tabContents") }}</button>
    </div>
    <div class="file-search ui-field-wrap"><Search aria-hidden="true" /><input ref="field" v-model="query" class="ui-field" :placeholder="searchMode === 'content' ? t('files.searchContentsPlaceholder') : grep ? t('files.findPlaceholder') : t('composer.searchFiles')" :aria-label="searchMode === 'content' ? t('files.searchContentsPlaceholder') : t('composer.searchFiles')" :aria-activedescendant="activeDescendant" @keydown="onKeydown" /></div>
    <div :id="`${id}-results`" class="file-results" role="tabpanel">
      <p v-if="loading" role="status">{{ t("common.loading") }}</p>
      <p v-else-if="error" class="ui-banner" data-tone="danger" role="alert">{{ error }}</p>
      <template v-else-if="contents !== undefined">
        <p v-if="contents === ''" role="status">{{ t("files.grepHintTyped") }}</p>
        <p v-else-if="!groups.length" role="status">{{ t("files.noMatches") }}</p>
        <section v-for="group in groups" :key="group.path" class="match-group">
          <h3 class="match-file" :title="group.path">{{ group.path }}</h3>
          <button v-for="match in group.matches" :id="optionId(match.index)" :key="`${match.line}:${match.column}`" type="button" class="ui-menu-item match-row" :aria-selected="match.index === activeIndex" :data-highlighted="match.index === activeIndex ? '' : undefined" @mouseenter="activeIndex = match.index" @click="choose(match)">
            <span class="match-line">{{ match.line }}</span>
            <span class="match-text">{{ match.parts.before }}<mark>{{ match.parts.hit }}</mark>{{ match.parts.after }}</span>
          </button>
        </section>
        <p v-if="found?.truncated" class="match-more">{{ t("files.moreMatches") }}</p>
      </template>
      <template v-else>
        <p v-if="!candidates.length" role="status">{{ t("composer.noFiles") }}</p>
        <button v-for="(candidate, index) in candidates" :id="optionId(index)" :key="candidate.absolutePath" type="button" class="ui-menu-item" :aria-selected="index === activeIndex" :data-highlighted="index === activeIndex ? '' : undefined" @mouseenter="activeIndex = index" @click="select(candidate)"><Folder v-if="candidate.dir" aria-hidden="true" /><FileText v-else aria-hidden="true" /><span>{{ candidate.relativePath }}</span></button>
      </template>
    </div>
    <footer class="ui-dialog-footer"><button type="button" class="ui-button" data-variant="secondary" @click="close">{{ t("common.close") }}</button></footer>
  </dialog>
</template>

<style scoped>
.file-search { margin: var(--space-3) var(--space-4); }
.file-search-tabs { margin: var(--space-3) var(--space-4) 0; }
.file-search-tabs > button[aria-selected="true"] { background: var(--primary-soft); color: var(--primary-ink); box-shadow: none; }
.file-results { min-height: 120px; max-height: 50dvh; overflow: auto; padding: 0 var(--space-4); }
.file-results p { padding: var(--space-2); color: var(--muted-foreground); }
.file-results .ui-menu-item span { overflow: hidden; text-overflow: ellipsis; white-space: nowrap; font-family: var(--font-mono); }
.match-group + .match-group { margin-top: var(--space-2); }
.match-file { margin: 0; padding: var(--space-1) var(--space-2); overflow: hidden; color: var(--muted-foreground); font: var(--weight-medium) var(--text-xs)/1.5 var(--font-mono); text-overflow: ellipsis; white-space: nowrap; }
.match-row { gap: var(--space-3); }
.file-results .match-line { flex: none; min-width: 3ch; color: var(--muted-foreground); font-size: var(--text-xs); text-align: right; }
.file-results .match-text { min-width: 0; flex: 1; }
.match-text mark { border-radius: 2px; background: var(--highlight); color: inherit; }
.file-results .match-more { font-size: var(--text-xs); }
</style>
