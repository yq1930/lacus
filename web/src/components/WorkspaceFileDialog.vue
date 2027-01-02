<script setup lang="ts">
import { computed, nextTick, onBeforeUnmount, onDeactivated, ref, useId, watch } from "vue"
import { useI18n } from "vue-i18n"
import { FileText, Folder, Search } from "lucide-vue-next"
import type { TextMatch, TextSearch } from "../rpc/files"
import type { FileCandidate } from "../rpc/protocol"
import { useDialogImeGuard } from "./dialog-ime"
import { useFilesStore } from "../stores/files"
import { useGitStore } from "../stores/git"
import { shortcutContext } from "../app/shortcuts"
import { fuzzyMatch, fuzzySegments } from "../fuzzy-match"
import { useSecretMask } from "../secret-mask"

/**
 * Finds a file of the workspace by name. With `grep`, a query that starts with
 * `?` searches the files' contents instead and offers the lines it finds. A
 * trailing `:line` in the name query opens the chosen file there; Tab switches
 * between names and contents, and ⌥Enter references the chosen file instead.
 */
const props = withDefaults(defineProps<{
  search: (query: string) => Promise<FileCandidate[]>
  grep?: (query: string) => Promise<TextSearch>
  title?: string
  root?: string
  showReferenceHint?: boolean
  sessionId?: string
}>(), { showReferenceHint: true })
const emit = defineEmits<{
  select: [file: FileCandidate, line?: number]
  match: [found: TextMatch]
  reference: [file: { relativePath: string; absolutePath?: string; line?: number }]
}>()
const { t } = useI18n()
const shown = useSecretMask()
const ime = useDialogImeGuard()
const files = useFilesStore()
const git = useGitStore()
const mac = shortcutContext().mac
const referenceKeycap = mac ? "⌥↵" : "Alt+↵"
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
let lastSearchKey: string | undefined

/** Whether the dialog searches file names or file contents. */
const searchMode = computed<"name" | "content">(() => props.grep !== undefined && mode.value === "content" ? "content" : "name")
/** The text to search the contents for, when the contents tab is active. */
const contents = computed(() => searchMode.value === "content" ? query.value.trim() : undefined)
/** A trailing `:line` (or bare trailing `:`) in the name query, with the name query without it. */
const lineQuery = computed(() => {
  if (searchMode.value !== "name") return undefined
  const match = /:(\d*)?(?::\d*)?$/.exec(query.value)
  if (match === null) return undefined
  const parsed = match[1] === undefined || match[1] === "" ? undefined : Number(match[1])
  const line = parsed !== undefined && Number.isSafeInteger(parsed) && parsed >= 1 ? parsed : undefined
  return { line, query: query.value.slice(0, match.index) }
})
const lineNumber = computed(() => lineQuery.value?.line)
const nameQuery = computed(() => lineQuery.value?.query ?? query.value)
const effectiveSearchKey = computed(() => searchMode.value === "content" ? `content:${contents.value ?? ""}` : `name:${nameQuery.value}`)
/** Git status cached for the workspace, by relative path; no request is made here. */
const changes = computed(() => {
  const root = props.root
  return root === undefined || root === "" ? undefined : git.changesFor(root)
})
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
/** Open files of the Session, the active one first then the most recently opened. */
const recentFiles = computed<FileCandidate[]>(() => {
  const sessionId = props.sessionId
  if (sessionId === undefined) return []
  const list = files.bySession[sessionId] ?? []
  if (list.length === 0) return []
  const active = files.active[sessionId]
  const ordered = [...list].reverse()
  const activeIndex = ordered.findIndex((file) => file.path === active)
  if (activeIndex > 0) ordered.unshift(...ordered.splice(activeIndex, 1))
  const root = (props.root ?? "").replace(/\/+$/, "")
  return ordered.map((file) => ({
    absolutePath: file.path,
    relativePath: file.view?.relativePath ?? (root !== "" && file.path.startsWith(`${root}/`) ? file.path.slice(root.length + 1) : file.path),
    dir: false,
  }))
})
const showRecent = computed(() => searchMode.value === "name" && query.value.trim() === "")
const recentCount = computed(() => showRecent.value ? recentFiles.value.length : 0)
const rankedCandidates = computed<FileCandidate[]>(() => {
  const q = searchMode.value === "name" ? nameQuery.value.trim() : ""
  if (q === "" || candidates.value.length <= 1) return candidates.value
  return candidates.value
    .map((candidate, index) => ({ candidate, index, score: fuzzyMatch(q, candidate.relativePath)?.score ?? -1000 }))
    .sort((left, right) => right.score - left.score || left.index - right.index)
    .map((entry) => entry.candidate)
})
const activeCount = computed(() => contents.value !== undefined ? flatMatches.value.length : recentCount.value + rankedCandidates.value.length)
const activeDescendant = computed(() => activeIndex.value >= 0 && activeIndex.value < activeCount.value ? optionId(activeIndex.value) : undefined)

function optionId(index: number): string {
  return `${id}-result-${index}`
}

watch([candidates, found], () => { activeIndex.value = 0 })
watch(activeCount, (count) => { if (activeIndex.value >= count) activeIndex.value = 0 })

/** The candidate under the keyboard cursor, from the recent section or the search results. */
function activeCandidate(): { candidate: FileCandidate; index: number } | undefined {
  const index = activeIndex.value
  if (index < recentCount.value) {
    const candidate = recentFiles.value[index]
    return candidate === undefined ? undefined : { candidate, index }
  }
  const candidate = rankedCandidates.value[index - recentCount.value]
  return candidate === undefined ? undefined : { candidate, index: index - recentCount.value }
}

/** Split `path` around the query's fuzzy or substring matches, for highlighting hits while keeping all characters. */
function pathSegments(path: string): Array<{ text: string; hit: boolean }> {
  const q = searchMode.value === "name" ? nameQuery.value.trim() : ""
  if (q === "") return [{ text: path, hit: false }]
  const hit = fuzzyMatch(q, path)
  return hit === null ? [{ text: path, hit: false }] : fuzzySegments(path, hit.ranges)
}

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
      if (!unmounted && request === sequence) found.value = result
    } else {
      const result = await props.search(nameQuery.value)
      if (!unmounted && request === sequence) candidates.value = result
    }
  } catch (cause) {
    if (!unmounted && request === sequence) error.value = cause instanceof Error ? cause.message : String(cause)
  } finally {
    if (!unmounted && request === sequence) loading.value = false
  }
}
function changeMark(candidate: FileCandidate): string | undefined {
  const status = changes.value?.[candidate.relativePath.replace(/^\.\//, "")]
  if (status === undefined) return undefined
  if (status === "?") return "U"
  if (status === "A") return "A"
  if (status === "M") return "M"
  if (status === "D") return "D"
  if (status === "R" || status === "C") return "R"
  return status
}
function changeTone(candidate: FileCandidate): string {
  const mark = changeMark(candidate)
  if (mark === "A" || mark === "U") return "success"
  if (mark === "M") return "warning"
  if (mark === "D") return "danger"
  return "primary"
}
function scrollActive(): void {
  void nextTick(() => {
    if (typeof document === "undefined" || typeof document.getElementById !== "function") return
    document.getElementById(optionId(activeIndex.value))?.scrollIntoView?.({ block: "nearest" })
  })
}
function onKeydown(event: KeyboardEvent): void {
  if (event.isComposing || event.keyCode === 229 || ime.composing.value || ime.recentlyComposing()) {
    if (event.key === "Escape") event.stopPropagation()
    return
  }
  const count = activeCount.value
  if (event.key === "Tab" && !event.shiftKey && !event.altKey && !event.ctrlKey && !event.metaKey) {
    if (props.grep === undefined) return
    event.preventDefault()
    setMode(searchMode.value === "name" ? "content" : "name")
    return
  }
  if (event.key === "ArrowDown" || event.key === "ArrowUp") {
    if (count === 0) return
    event.preventDefault()
    activeIndex.value = (activeIndex.value + (event.key === "ArrowDown" ? 1 : -1) + count) % count
    scrollActive()
    return
  }
  if (event.key === "Enter" && event.altKey && !event.shiftKey && !event.ctrlKey && !event.metaKey) {
    event.preventDefault()
    referenceActive()
    return
  }
  if (event.key === "Enter" && !event.altKey) {
    event.preventDefault()
    if (contents.value !== undefined) {
      const match = flatMatches.value[activeIndex.value]
      if (match !== undefined) choose(match)
    } else {
      const active = activeCandidate()
      if (active !== undefined) select(active.candidate, lineNumber.value)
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
  if (effectiveSearchKey.value === lastSearchKey) return
  scheduleLoad()
})
function scheduleLoad(delay = contents.value === undefined ? 150 : 300): void {
  ++sequence
  clearTimeout(timer)
  lastSearchKey = effectiveSearchKey.value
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
let openSeq = 0
let unmounted = false
async function open(): Promise<void> {
  const seq = ++openSeq
  resetting = true
  mode.value = "name"
  query.value = ""
  lastSearchKey = effectiveSearchKey.value
  resetResults()
  if (dialog.value?.isConnected !== true) await nextTick()
  if (unmounted || seq !== openSeq) return
  if (dialog.value?.isConnected === true && !dialog.value.open) dialog.value.showModal()
  await nextTick()
  if (unmounted || seq !== openSeq) return
  resetting = false
  clearTimeout(timer)
  field.value?.focus()
  void load()
}
function close(): void {
  ++openSeq
  resetting = false
  ime.composing.value = false
  ++sequence
  clearTimeout(timer)
  loading.value = false
  dialog.value?.close()
}
function onBackdropClick(event: MouseEvent): void {
  const element = dialog.value
  if (element === undefined || event.target !== element) return
  const box = element.getBoundingClientRect()
  if (box.width === 0 && box.height === 0) {
    close()
    return
  }
  if (event.clientX < box.left || event.clientX > box.right || event.clientY < box.top || event.clientY > box.bottom) close()
}
function select(candidate: FileCandidate, line?: number): void {
  if (candidate.dir) {
    query.value = `${candidate.relativePath}/`
    void nextTick(() => field.value?.focus())
    return
  }
  emit("select", candidate, line)
  close()
}
function choose(match: TextMatch): void {
  emit("match", match)
  close()
}
function referenceCandidate(candidate: FileCandidate): void {
  if (candidate.dir) return
  emit("reference", {
    relativePath: candidate.relativePath,
    absolutePath: candidate.absolutePath,
    ...(lineNumber.value === undefined ? {} : { line: lineNumber.value }),
  })
  close()
}
function referenceMatch(match: TextMatch): void {
  emit("reference", { relativePath: match.path, line: match.line })
  close()
}
function referenceActive(): void {
  if (contents.value !== undefined) {
    const match = flatMatches.value[activeIndex.value]
    if (match === undefined) return
    emit("reference", { relativePath: match.path, line: match.line })
    close()
    return
  }
  const active = activeCandidate()
  if (active !== undefined) referenceCandidate(active.candidate)
}

/** A matched line around its first match of the searched text, as the search's smart case finds it. */
function parts(text: string): { before: string; hit: string; after: string } {
  const masked = shown.value(text)
  const wanted = contents.value ?? ""
  const caseless = wanted === wanted.toLowerCase()
  const at = caseless ? masked.toLowerCase().indexOf(wanted) : masked.indexOf(wanted)
  const line = masked.trimEnd()
  if (at < 0 || wanted === "") return { before: line, hit: "", after: "" }
  const start = Math.max(0, at - 40)
  return { before: `${start > 0 ? "…" : ""}${line.slice(start, at).trimStart()}`, hit: line.slice(at, at + wanted.length), after: line.slice(at + wanted.length) }
}
onBeforeUnmount(() => {
  unmounted = true
  close()
})
onDeactivated(close)
defineExpose({ open, close })
</script>

<template>
  <dialog ref="dialog" class="ui-dialog file-dialog" data-size="lg" :aria-labelledby="id" @cancel="ime.cancel($event, close)" @compositionstart="ime.onCompositionStart" @compositionend="ime.onCompositionEnd" @close="close" @click="onBackdropClick">
    <header class="ui-dialog-header"><h2 :id="id" class="ui-dialog-title">{{ title ?? t("composer.workspaceFiles") }}</h2></header>
    <div v-if="grep" class="ui-segmented file-search-tabs" role="tablist" :aria-label="t('files.searchMode')">
      <button type="button" role="tab" :aria-selected="searchMode === 'name'" :aria-controls="`${id}-results`" @click="setMode('name')">{{ t("files.tabNames") }}</button>
      <button type="button" role="tab" :aria-selected="searchMode === 'content'" :aria-controls="`${id}-results`" @click="setMode('content')">{{ t("files.tabContents") }}</button>
    </div>
    <div class="file-search ui-field-wrap"><Search aria-hidden="true" /><input ref="field" v-model="query" class="ui-field" role="combobox" :aria-controls="`${id}-results`" aria-expanded="true" :placeholder="searchMode === 'content' ? t('files.searchContentsPlaceholder') : grep ? t('files.findPlaceholder') : t('composer.searchFiles')" :aria-label="searchMode === 'content' ? t('files.searchContentsPlaceholder') : t('composer.searchFiles')" :aria-activedescendant="activeDescendant" @keydown="onKeydown" @blur="ime.composing.value = false" /></div>
    <div :id="`${id}-results`" class="file-results" role="listbox">
      <section v-if="showRecent && recentFiles.length > 0" class="recent-files" :aria-label="t('files.recentFiles')">
        <h3 class="recent-files-title">{{ t("files.recentFiles") }}</h3>
        <div v-for="(candidate, index) in recentFiles" :key="`recent:${candidate.absolutePath}`" class="file-option" role="presentation">
          <button :id="optionId(index)" type="button" role="option" class="ui-menu-item" :aria-selected="index === activeIndex" :data-highlighted="index === activeIndex ? '' : undefined" @mouseenter="activeIndex = index" @click="select(candidate, lineNumber)">
            <FileText aria-hidden="true" />
            <span class="file-candidate-name"><template v-for="(segment, partIndex) in pathSegments(candidate.relativePath)" :key="partIndex"><mark v-if="segment.hit">{{ segment.text }}</mark><template v-else>{{ segment.text }}</template></template></span>
            <span v-if="changeMark(candidate) !== undefined" class="ui-badge file-change-badge" data-size="sm" :data-tone="changeTone(candidate)" data-mono>{{ changeMark(candidate) }}</span>
          </button>
          <button v-if="showReferenceHint && index === activeIndex" type="button" class="ui-chip file-reference-button" :aria-label="t('files.reference')" v-tooltip="t('files.reference')" @mousedown.prevent @click.stop="referenceCandidate(candidate)">@</button>
        </div>
      </section>
      <p v-if="loading" role="status">{{ t("common.loading") }}</p>
      <p v-else-if="error" class="ui-banner" data-tone="danger" role="alert">{{ error }}</p>
      <template v-else-if="contents !== undefined">
        <p v-if="contents === ''" role="status">{{ t("files.grepHintTyped") }}</p>
        <p v-else-if="!groups.length" role="status">{{ t("files.noMatches") }}</p>
        <section v-for="group in groups" :key="group.path" class="match-group">
          <h3 class="match-file" :title="group.path">{{ group.path }}</h3>
          <div v-for="match in group.matches" :key="`${match.line}:${match.column}`" class="file-option" role="presentation">
            <button :id="optionId(match.index)" type="button" role="option" class="ui-menu-item match-row" :aria-selected="match.index === activeIndex" :data-highlighted="match.index === activeIndex ? '' : undefined" @mouseenter="activeIndex = match.index" @click="choose(match)">
              <span class="match-line">{{ match.line }}</span>
              <span class="match-text">{{ match.parts.before }}<mark>{{ match.parts.hit }}</mark>{{ match.parts.after }}</span>
            </button>
            <button v-if="showReferenceHint && match.index === activeIndex" type="button" class="ui-chip file-reference-button" :aria-label="t('files.reference')" v-tooltip="t('files.reference')" @mousedown.prevent @click.stop="referenceMatch(match)">@</button>
          </div>
        </section>
        <p v-if="found?.truncated" class="match-more">{{ t("files.moreMatches") }}</p>
      </template>
      <template v-else>
        <p v-if="!rankedCandidates.length && !(showRecent && recentFiles.length > 0)" role="status">{{ t("composer.noFiles") }}</p>
        <div v-for="(candidate, index) in rankedCandidates" :key="candidate.absolutePath" class="file-option" role="presentation">
          <button :id="optionId(recentCount + index)" type="button" role="option" class="ui-menu-item" :aria-selected="recentCount + index === activeIndex" :data-highlighted="recentCount + index === activeIndex ? '' : undefined" @mouseenter="activeIndex = recentCount + index" @click="select(candidate, lineNumber)">
            <Folder v-if="candidate.dir" aria-hidden="true" /><FileText v-else aria-hidden="true" />
            <span class="file-candidate-name"><template v-for="(segment, partIndex) in pathSegments(candidate.relativePath)" :key="partIndex"><mark v-if="segment.hit">{{ segment.text }}</mark><template v-else>{{ segment.text }}</template></template></span>
            <span v-if="lineNumber !== undefined && !candidate.dir" class="ui-badge file-line-badge" data-size="sm" data-tone="primary" data-mono>:L{{ lineNumber }}</span>
            <span v-if="changeMark(candidate) !== undefined" class="ui-badge file-change-badge" data-size="sm" :data-tone="changeTone(candidate)" data-mono>{{ changeMark(candidate) }}</span>
          </button>
          <button v-if="showReferenceHint && !candidate.dir && recentCount + index === activeIndex" type="button" class="ui-chip file-reference-button" :aria-label="t('files.reference')" v-tooltip="t('files.reference')" @mousedown.prevent @click.stop="referenceCandidate(candidate)">@</button>
        </div>
      </template>
    </div>
    <footer class="ui-dialog-footer file-dialog-footer">
      <span v-if="showReferenceHint" class="file-dialog-hint">{{ t("files.reference") }} <kbd class="ui-kbd">{{ referenceKeycap }}</kbd></span>
      <button type="button" class="ui-button" data-variant="secondary" @click="close">{{ t("common.close") }}</button>
    </footer>
  </dialog>
</template>

<style scoped>
.file-search { margin: var(--space-3) var(--space-4); }
.file-search-tabs { margin: var(--space-3) var(--space-4) 0; }
.file-search-tabs > button[aria-selected="true"] { background: var(--primary-soft); color: var(--primary-ink); box-shadow: none; }
.file-results { min-height: 120px; max-height: 50dvh; overflow: auto; padding: 0 var(--space-4); }
.file-results p { padding: var(--space-2); color: var(--muted-foreground); }
.file-results .ui-menu-item span { overflow: hidden; text-overflow: ellipsis; white-space: nowrap; font-family: var(--font-mono); }
.file-results .ui-menu-item .file-candidate-name { min-width: 0; flex: 1; }
.file-results .ui-menu-item .ui-badge { flex: none; min-width: 18px; padding: 0 5px; overflow: visible; }
.file-option { display: flex; min-width: 0; align-items: center; gap: 2px; }
.file-option > .ui-menu-item { min-width: 0; flex: 1; }
.file-reference-button { flex: none; height: 22px; min-width: 22px; padding: 0 6px; font-family: var(--font-mono); }
.recent-files { padding-bottom: var(--space-2); margin-bottom: var(--space-1); border-bottom: 1px solid var(--border); }
.recent-files-title { margin: 0; padding: var(--space-1) var(--space-2); color: var(--muted-foreground); font-size: var(--text-xs); font-weight: var(--weight-medium); }
.file-candidate-name mark { border-radius: 3px; background: var(--highlight); color: var(--foreground); }
.file-dialog-footer { align-items: center; }
.file-dialog-hint { display: inline-flex; align-items: center; gap: var(--space-1); margin-right: auto; color: var(--muted-foreground); font-size: var(--text-xs); }
.match-group + .match-group { margin-top: var(--space-2); }
.match-file { margin: 0; padding: var(--space-1) var(--space-2); overflow: hidden; color: var(--muted-foreground); font: var(--weight-medium) var(--text-xs)/1.5 var(--font-mono); text-overflow: ellipsis; white-space: nowrap; }
.match-row { gap: var(--space-3); }
.file-results .match-line { flex: none; min-width: 3ch; color: var(--muted-foreground); font-size: var(--text-xs); text-align: right; }
.file-results .match-text { min-width: 0; flex: 1; }
.match-text mark { border-radius: 3px; background: var(--highlight); color: var(--foreground); }
.file-results .match-more { font-size: var(--text-xs); }
</style>
