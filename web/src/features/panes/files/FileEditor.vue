<script setup lang="ts">
import { computed, onActivated, onBeforeUnmount, onDeactivated, onMounted, ref, shallowRef, watch } from "vue"
import { useI18n } from "vue-i18n"
import { useDialogImeGuard } from "../../../components/dialog-ime"
import { codeToTokens } from "../../../vendor/shiki-web"

/**
 * A text file being edited: a text field laid exactly over the file view's
 * numbered, highlighted lines. The field's own text is transparent, so the lines
 * underneath show it; they follow each keystroke as plain text and are
 * highlighted again once typing pauses.
 */
type CaretInfo = { line: number; column: number; selectedChars: number; selectedLines: number; indent: string }
const props = defineProps<{ text: string; lang?: string; wrap: boolean; label?: string; findMatches?: readonly number[]; currentFindLine?: number }>()
const emit = defineEmits<{ "update:text": [text: string]; save: []; select: []; cancel: []; caret: [caret: CaretInfo] }>()
const { t } = useI18n()
const ime = useDialogImeGuard()
const layer = ref<HTMLElement>()
const field = ref<HTMLTextAreaElement>()
/** The last highlighting: each line's HTML by its index, and by its text where the text is unique. */
type Highlighted = { lines: readonly string[]; html: readonly string[]; unique: ReadonlyMap<string, string> }
const EMPTY_HIGHLIGHT: Highlighted = { lines: [], html: [], unique: new Map() }
const highlighted = shallowRef<Highlighted>(EMPTY_HIGHLIGHT)
const HIGHLIGHT_MAX_CHARS = 256 * 1024
const HIGHLIGHT_DELAY_MS = 250
let timer: ReturnType<typeof setTimeout> | undefined
let job = 0
let highlightedKey: string | undefined
let active = true

const lines = computed(() => props.text.split("\n"))
const matchSet = computed(() => props.findMatches !== undefined && props.findMatches.length > 0 ? new Set(props.findMatches) : undefined)
const html = computed(() => {
  const known = highlighted.value
  const matched = matchSet.value
  const current = props.currentFindLine
  return lines.value.map((line, index) => {
    const n = index + 1
    const classes = n === current
      ? (matched?.has(n) ? "file-line is-find-match is-find-current" : "file-line is-find-current")
      : (matched?.has(n) ? "file-line is-find-match" : "file-line")
    const colored = known.lines[index] === line ? known.html[index] : known.unique.get(line)
    return `<div class="${classes}" data-n="${n}"><span class="file-text">${colored ?? escapeHtml(line)}</span></div>`
  }).join("")
})
/** One indent: a tab where the file indents with tabs, else its narrowest indent of spaces. */
const indent = computed(() => {
  let narrowest = 0
  for (const line of lines.value) {
    if (line.startsWith("\t")) return "\t"
    const spaces = /^( +)\S/.exec(line)?.[1]?.length ?? 0
    if (spaces > 0 && (narrowest === 0 || spaces < narrowest)) narrowest = spaces
  }
  return " ".repeat(narrowest === 0 || narrowest > 8 ? 2 : narrowest)
})

function escapeHtml(value: string): string {
  return value.replace(/[&<>"]/g, (ch) => ch === "&" ? "&amp;" : ch === "<" ? "&lt;" : ch === ">" ? "&gt;" : "&quot;")
}

/** Emits the caret's line, column, selection and the file's indentation for the editor status bar. */
function reportCaret(): void {
  const element = field.value
  if (element === undefined) return
  const value = element.value
  const start = element.selectionStart
  const end = element.selectionEnd
  const before = value.slice(0, start)
  const line = before.split("\n").length
  const column = start - (before.lastIndexOf("\n") + 1) + 1
  const selectedChars = Math.max(0, end - start)
  const selectedLines = selectedChars === 0 ? 0 : value.slice(start, end).split("\n").length
  emit("caret", { line, column, selectedChars, selectedLines, indent: indent.value === "\t" ? "Tabs" : `Spaces: ${indent.value.length}` })
}

function onInput(event: Event): void {
  emit("update:text", (event.target as HTMLTextAreaElement).value)
  reportCaret()
}

function onSelectionEvent(): void {
  emit("select")
  reportCaret()
}

async function highlight(): Promise<void> {
  const request = ++job
  const value = props.text
  const lang = props.lang
  const key = highlightKey()
  if (props.lang === undefined || value.length > HIGHLIGHT_MAX_CHARS) {
    highlighted.value = EMPTY_HIGHLIGHT
    highlightedKey = lang === undefined ? undefined : key
    return
  }
  try {
    const { tokens } = await codeToTokens(value, { lang, themes: { light: "vitesse-light", dark: "vitesse-dark" }, defaultColor: false })
    if (request !== job) return
    const source = value.split("\n")
    const rendered = source.map((_, index) => (tokens[index] ?? []).map((token) => {
      const style = Object.entries(token.htmlStyle ?? {}).map(([key, color]) => `${key}:${color}`).join(";")
      return `<span style="${escapeHtml(style)}">${escapeHtml(token.content)}</span>`
    }).join(""))
    const seen = new Map<string, number>()
    for (const line of source) seen.set(line, (seen.get(line) ?? 0) + 1)
    const unique = new Map<string, string>()
    source.forEach((line, index) => { if (seen.get(line) === 1) unique.set(line, rendered[index]!) })
    highlighted.value = { lines: source, html: rendered, unique }
    highlightedKey = key
  } catch {
    // An unbundled grammar leaves the text plain.
  }
}

function highlightKey(): string {
  return `${props.lang ?? ""}\0${props.text}`
}

function scheduleHighlight(): void {
  clearTimeout(timer)
  timer = setTimeout(() => {
    timer = undefined
    if (active) void highlight()
  }, HIGHLIGHT_DELAY_MS)
}

function cancelHighlight(): void {
  ++job
  clearTimeout(timer)
  timer = undefined
}

watch(() => [props.text, props.lang] as const, () => {
  if (active) scheduleHighlight()
}, { immediate: true })
onActivated(() => {
  active = true
  if (props.lang !== undefined && highlightedKey !== highlightKey()) scheduleHighlight()
})
onDeactivated(() => {
  active = false
  cancelHighlight()
})
onBeforeUnmount(() => {
  active = false
  cancelHighlight()
})

/** Types `text` at the caret as the browser would, so undo still works. */
function insert(text: string): void {
  const element = field.value
  if (typeof document !== "undefined" && typeof document.execCommand === "function") {
    const command = text === "" && element !== undefined && element.selectionStart !== element.selectionEnd
      ? document.execCommand("delete")
      : document.execCommand("insertText", false, text)
    if (command) {
      reportCaret()
      return
    }
  }
  if (element === undefined) return
  element.setRangeText(text, element.selectionStart, element.selectionEnd, "end")
  emit("update:text", element.value)
  reportCaret()
}

function onKey(event: KeyboardEvent): void {
  const composing = ime.composing.value || event.isComposing || event.keyCode === 229
  const mod = event.metaKey || event.ctrlKey
  if (mod && !event.altKey && event.key.toLowerCase() === "s") {
    event.preventDefault()
    if (!composing) emit("save")
    return
  }
  // Guard unmodified Escape/Enter against active IME composition and WebKit's
  // out-of-order post-compositionend keydown events (WebKit bug 165004) without
  // letting the 50ms grace window drop Cmd+S or Tab.
  if (event.key === "Escape" && !mod && !event.altKey && !event.shiftKey) {
    if (ime.active(event)) return
    event.preventDefault()
    event.stopPropagation()
    emit("cancel")
    return
  }
  const element = field.value
  if (element === undefined || mod || event.altKey) return
  if (event.key === "Tab") {
    if (composing) return
    event.preventDefault()
    if (event.shiftKey) outdent()
    else if (element.selectionStart !== element.selectionEnd) indentSelection()
    else insert(indent.value)
  } else if (event.key === "Enter" && !event.shiftKey) {
    if (ime.active(event)) return
    // A new line keeps the indent of the one it breaks.
    const start = element.value.lastIndexOf("\n", element.selectionStart - 1) + 1
    const leading = /^[ \t]*/.exec(element.value.slice(start, element.selectionStart))?.[0] ?? ""
    if (leading === "") return
    event.preventDefault()
    insert(`\n${leading}`)
  }
}

/** Adds one indent to each line covered by a multiline selection, keeping undo and selection intact. */
function indentSelection(): void {
  const element = field.value
  if (element === undefined) return
  const value = element.value
  const start = element.selectionStart
  const end = element.selectionEnd
  const lineStart = value.lastIndexOf("\n", start - 1) + 1
  let lineEnd = value.indexOf("\n", end)
  if (lineEnd === -1) lineEnd = value.length
  if (end > start && value[end - 1] === "\n") lineEnd = end - 1
  if (lineEnd < lineStart) return
  const covered = value.slice(lineStart, lineEnd).split("\n")
  const unit = indent.value
  const added: number[] = []
  const indented = covered.map((line) => {
    if (line === "") {
      added.push(0)
      return line
    }
    added.push(unit.length)
    return `${unit}${line}`
  })
  const starts: number[] = []
  let offset = lineStart
  for (const line of covered) {
    starts.push(offset)
    offset += line.length + 1
  }
  const mapPosition = (at: number): number => {
    let shift = 0
    for (let index = 0; index < covered.length; index++) {
      const lineStartAt = starts[index]!
      const extra = added[index]!
      if (at < lineStartAt) return at + shift
      shift += extra
      if (at <= lineStartAt + covered[index]!.length) return at + shift
    }
    return at + shift
  }
  const replaced = indented.join("\n")
  element.setSelectionRange(lineStart, lineEnd)
  insert(replaced)
  element.setSelectionRange(mapPosition(start), mapPosition(end))
  emit("select")
  reportCaret()
}

/** Replaces `[start, end)` through the browser's edit path so Undo (`⌘Z`) stays intact. */
function replaceRange(start: number, end: number, replacement: string): boolean {
  const element = field.value
  if (element === undefined) return false
  const clampedStart = Math.max(0, Math.min(start, element.value.length))
  const clampedEnd = Math.max(clampedStart, Math.min(end, element.value.length))
  const previousActive = typeof document !== "undefined" ? document.activeElement : null
  element.focus({ preventScroll: true })
  element.setSelectionRange(clampedStart, clampedEnd)
  insert(replacement)
  const after = clampedStart + replacement.length
  element.setSelectionRange(after, after)
  if (previousActive instanceof HTMLElement && previousActive !== element && previousActive.isConnected) {
    previousActive.focus({ preventScroll: true })
  }
  reportCaret()
  return true
}

/** Removes one indent from each covered line, keeping the browser's undo stack and the selection. */
function outdent(): void {
  const element = field.value
  if (element === undefined) return
  const value = element.value
  const start = element.selectionStart
  const end = element.selectionEnd
  const lineStart = value.lastIndexOf("\n", start - 1) + 1
  let lineEnd = value.indexOf("\n", end)
  if (lineEnd === -1) lineEnd = value.length
  if (end > start && value[end - 1] === "\n") lineEnd = end - 1
  if (lineEnd < lineStart) return
  const lines = value.slice(lineStart, lineEnd).split("\n")
  const width = indent.value === "\t" ? 2 : indent.value.length
  const removed: number[] = []
  let changed = false
  const stripped = lines.map((line) => {
    let next = line
    if (next.startsWith("\t")) next = next.slice(1)
    else {
      let count = 0
      while (count < width && next[count] === " ") count++
      next = next.slice(count)
    }
    removed.push(line.length - next.length)
    if (next !== line) changed = true
    return next
  })
  if (!changed) return
  const starts: number[] = []
  let offset = lineStart
  for (const line of lines) {
    starts.push(offset)
    offset += line.length + 1
  }
  const mapPosition = (at: number): number => {
    let before = 0
    for (let index = 0; index < lines.length; index++) {
      const lineStartAt = starts[index]!
      const count = removed[index]!
      if (at <= lineStartAt) return at - before
      if (at <= lineStartAt + count) return lineStartAt - before
      if (at <= lineStartAt + lines[index]!.length) return at - before - count
      before += count
    }
    return at - before
  }
  const replaced = stripped.join("\n")
  element.setSelectionRange(lineStart, lineEnd)
  insert(replaced)
  element.setSelectionRange(mapPosition(start), mapPosition(end))
  emit("select")
  reportCaret()
}

/** The lines the selection covers and its text; none for an empty selection. */
function selection(): { line: number; endLine: number; text: string } | undefined {
  const element = field.value
  if (element === undefined || element.selectionStart === element.selectionEnd) return undefined
  const before = element.value.slice(0, element.selectionStart)
  const text = element.value.slice(element.selectionStart, element.selectionEnd)
  const line = before.split("\n").length
  const endLine = line + text.replace(/\n$/, "").split("\n").length - 1
  return { line, endLine, text }
}

/** Scrolls `line` into view without moving keyboard focus (used while stepping find results). */
function scrollToLine(line: number): void {
  if (!Number.isFinite(line)) return
  const target = Math.min(Math.max(1, Math.round(line)), Math.max(1, lines.value.length))
  layer.value?.querySelector<HTMLElement>(`.file-line[data-n="${target}"]`)?.scrollIntoView?.({ block: "center", inline: "nearest" })
}

/** Puts the caret at the start of `line` and scrolls it into view. */
function focusLine(line: number): void {
  const element = field.value
  if (element === undefined || !Number.isFinite(line)) return
  const target = Math.min(Math.max(1, Math.round(line)), Math.max(1, lines.value.length))
  const offset = lines.value.slice(0, target - 1).reduce((total, text) => total + text.length + 1, 0)
  element.focus({ preventScroll: true })
  element.setSelectionRange(offset, offset)
  layer.value?.querySelector<HTMLElement>(`.file-line[data-n="${target}"]`)?.scrollIntoView?.({ block: "nearest", inline: "nearest" })
  reportCaret()
}

/** Collapses the selection to its end, as after copying it elsewhere. */
function collapse(): void {
  const element = field.value
  if (element !== undefined) element.setSelectionRange(element.selectionEnd, element.selectionEnd)
}

defineExpose({ selection, focusLine, scrollToLine, collapse, replaceRange })

onMounted(() => { reportCaret() })
</script>

<template>
  <div class="file-code file-editor" :data-wrap="wrap" :style="{ '--gutter': `${String(lines.length).length}ch` }">
    <div ref="layer" class="file-editor-layer" aria-hidden="true" v-html="html" />
    <textarea
      ref="field"
      class="file-editor-input"
      :value="text"
      :wrap="wrap ? 'soft' : 'off'"
      spellcheck="false"
      autocapitalize="off"
      autocomplete="off"
      :aria-label="label || t('files.edit')"
      @input="onInput"
      @keydown="onKey"
      @compositionstart="ime.onCompositionStart"
      @compositionend="ime.onCompositionEnd"
      @blur="ime.composing.value = false"
      @select="onSelectionEvent"
      @keyup="onSelectionEvent"
      @mouseup="onSelectionEvent"
    />
  </div>
</template>

<style scoped>
.file-editor { position: relative; min-height: 100%; }
.file-editor-input { position: absolute; inset: var(--space-2) 0 var(--space-2) calc(var(--gutter) + 2 * var(--space-3)); width: auto; height: auto; margin: 0; padding: 0 var(--space-3) 0 0; overflow: hidden; border: 0; outline: none; resize: none; background: transparent; color: transparent; caret-color: var(--foreground); font: inherit; tab-size: inherit; white-space: pre; }
.file-editor[data-wrap="true"] .file-editor-input { white-space: pre-wrap; overflow-wrap: anywhere; }
.file-editor-input::selection { background: color-mix(in oklab, var(--primary) 28%, transparent); color: transparent; }
</style>
