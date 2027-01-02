<script lang="ts">
import { ref as vueRef } from "vue"

type DiffMode = "unified" | "split"
const MODE_STORAGE_KEY = "lacus.diff.mode"
const WRAP_STORAGE_KEY = "lacus.diff.wrap"

function readStoredMode(): DiffMode | undefined {
  try {
    if (typeof localStorage === "undefined") return undefined
    const stored = localStorage.getItem(MODE_STORAGE_KEY)
    return stored === "unified" || stored === "split" ? stored : undefined
  } catch {
    return undefined
  }
}

function readStoredWrap(): boolean {
  try {
    if (typeof localStorage === "undefined") return true
    const stored = localStorage.getItem(WRAP_STORAGE_KEY)
    return stored === null ? true : stored !== "0" && stored !== "false"
  } catch {
    return true
  }
}

/** The unified / split choice, shared by every diff in the window and kept across reloads. */
const sharedMode = vueRef<DiffMode>(readStoredMode() ?? "unified")
/** Whether diff lines soft-wrap, shared across diff viewers and kept across reloads. */
const sharedWrap = vueRef<boolean>(readStoredWrap())
if (typeof window !== "undefined") {
  window.addEventListener("storage", (event) => {
    if (event.key === MODE_STORAGE_KEY) {
      if (event.newValue === "unified" || event.newValue === "split") sharedMode.value = event.newValue
    } else if (event.key === WRAP_STORAGE_KEY) {
      sharedWrap.value = event.newValue === null ? true : event.newValue !== "0" && event.newValue !== "false"
    }
  })
}
</script>

<script setup lang="ts">
import { computed, nextTick, onActivated, onBeforeUnmount, onDeactivated, onMounted, ref, shallowRef, watch } from "vue"
import { useI18n } from "vue-i18n"
import { ArrowDown, ArrowUp, Check, Copy, FoldVertical, Minus, Plus, Sparkles, Trash2, WrapText } from "lucide-vue-next"
import { copyText } from "../clipboard"
import { useSecretMask } from "../secret-mask"
import type { DiffLine } from "../features/session/transcript/tool-display"
import { codeToTokens } from "../vendor/shiki-web"

/**
 * A display diff: removed lines on red, added on green, context plain. `numbered` shows each
 * line's number in its file; `pickable` lets a line be picked (a review comment), `marked`
 * flags the picked ones, and the `after` slot renders under a line.
 *
 * `viewSwitch` adds a compact Unified / Split switch; Split pairs removed and added lines
 * side by side, and falls back to Unified when the container is too narrow.
 */

const props = defineProps<{
  lines: readonly DiffLine[]
  numbered?: boolean
  pickable?: boolean
  marked?: ReadonlySet<number>
  jumpable?: boolean
  mode?: DiffMode
  viewSwitch?: boolean
  lang?: string
  hunkActions?: readonly ("stage" | "unstage" | "discard")[]
  hunkBusy?: boolean
  askable?: boolean
}>()
const emit = defineEmits<{
  pick: [index: number]
  jump: [line: number]
  "stage-hunk": [payload: { header: string; patch: string }]
  "unstage-hunk": [payload: { header: string; patch: string }]
  "discard-hunk": [payload: { header: string; patch: string }]
  "ask-hunk": [payload: { header: string; patch: string }]
}>()
const { t } = useI18n()
const mask = useSecretMask()
let unmounted = false
onBeforeUnmount(() => { unmounted = true })

type JumpableDiffLine = DiffLine & { newLine?: number; oldLine?: number }

/** The line this row opens at in the new file, when the diff names one. */
function targetLine(line: DiffLine): number | undefined {
  const extended = line as JumpableDiffLine
  return extended.newLine ?? line.line ?? extended.oldLine
}

function canJump(line: DiffLine): boolean {
  return props.jumpable === true && targetLine(line) !== undefined
}

function jumpLabel(line: DiffLine): string | undefined {
  if (!canJump(line)) return undefined
  return t("diff.openAtLine", { line: targetLine(line) ?? "" })
}

function jump(line: DiffLine): void {
  const target = targetLine(line)
  if (canJump(line) && target !== undefined) emit("jump", target)
}

function clickNumber(event: MouseEvent, line: DiffLine, index: number): void {
  if (canJump(line)) {
    event.stopPropagation()
    jump(line)
    return
  }
  if (!props.pickable || line.omitted !== undefined) return
  event.stopPropagation()
  emit("pick", index)
}

function pickByKey(event: KeyboardEvent, line: DiffLine, index: number): void {
  if (!props.pickable || line.omitted !== undefined) return
  event.preventDefault()
  emit("pick", index)
}

type InlineSegment = { text: string; changed: boolean }
type InlineDiff = { removed: InlineSegment[]; added: InlineSegment[] }

const INLINE_MAX_LINES = 24
const INLINE_MAX_CHARS = 800
const INLINE_MAX_CELLS = 24_000
const PAIR_MIN_SIMILARITY = 0.35

function isWordChar(code: number): boolean {
  return (code >= 48 && code <= 57) || (code >= 65 && code <= 90) || (code >= 97 && code <= 122) || code === 95
}

function isSpaceChar(char: string): boolean {
  return /\s/u.test(char)
}

/** Splits a line by word boundaries: identifiers and numbers stay whole, whitespace runs stay whole, other code points stand alone. */
function tokenize(text: string): string[] {
  const tokens: string[] = []
  let index = 0
  while (index < text.length) {
    const code = text.charCodeAt(index)
    if (isWordChar(code)) {
      let end = index + 1
      while (end < text.length && isWordChar(text.charCodeAt(end))) end++
      tokens.push(text.slice(index, end))
      index = end
      continue
    }
    const char = text[index]!
    if (isSpaceChar(char)) {
      let end = index + 1
      while (end < text.length && isSpaceChar(text[end]!)) end++
      tokens.push(text.slice(index, end))
      index = end
      continue
    }
    const point = text.codePointAt(index) ?? 0
    const codePoint = String.fromCodePoint(point)
    tokens.push(codePoint)
    index += codePoint.length
  }
  return tokens
}

function wordTokens(text: string): string[] {
  return tokenize(text).filter((token) => token.trim() !== "")
}

/** Word-level overlap of two lines, with a little length-ratio weight so unrelated lines stay below the pairing threshold. */
function lineSimilarity(oldText: string, newText: string): number {
  if (oldText === newText) return 1
  const oldTokens = wordTokens(oldText)
  const newTokens = wordTokens(newText)
  if (oldTokens.length === 0 && newTokens.length === 0) return 1
  if (oldTokens.length === 0 || newTokens.length === 0) return 0
  const counts = new Map<string, number>()
  for (const token of oldTokens) counts.set(token, (counts.get(token) ?? 0) + 1)
  let common = 0
  for (const token of newTokens) {
    const left = counts.get(token) ?? 0
    if (left <= 0) continue
    counts.set(token, left - 1)
    common++
  }
  const dice = (2 * common) / (oldTokens.length + newTokens.length)
  const lengthRatio = Math.min(oldTokens.length, newTokens.length) / Math.max(oldTokens.length, newTokens.length)
  return dice * 0.75 + lengthRatio * 0.25
}

/** Order-preserving pairing of removed and added lines that maximizes total word-level similarity. */
function pairLines(removed: readonly string[], added: readonly string[]): Array<{ old: number; new: number }> {
  const rows = removed.length
  const cols = added.length
  if (rows === 0 || cols === 0) return []
  const similarity: number[][] = []
  for (let row = 0; row < rows; row++) {
    const scores: number[] = []
    for (let column = 0; column < cols; column++) scores.push(lineSimilarity(removed[row]!, added[column]!))
    similarity.push(scores)
  }
  const stride = cols + 1
  const scores = new Float64Array((rows + 1) * stride)
  for (let row = 1; row <= rows; row++) {
    for (let column = 1; column <= cols; column++) {
      const value = similarity[row - 1]![column - 1]!
      let best = Math.max(scores[(row - 1) * stride + column]!, scores[row * stride + column - 1]!)
      if (value >= PAIR_MIN_SIMILARITY) best = Math.max(best, scores[(row - 1) * stride + column - 1]! + value)
      scores[row * stride + column] = best
    }
  }
  const pairs: Array<{ old: number; new: number }> = []
  let row = rows
  let column = cols
  while (row > 0 && column > 0) {
    const value = similarity[row - 1]![column - 1]!
    if (value >= PAIR_MIN_SIMILARITY && Math.abs(scores[row * stride + column]! - (scores[(row - 1) * stride + column - 1]! + value)) < 1e-9) {
      pairs.push({ old: row - 1, new: column - 1 })
      row--
      column--
    } else if (scores[(row - 1) * stride + column]! > scores[row * stride + column - 1]!) {
      row--
    } else {
      column--
    }
  }
  return pairs.reverse()
}

function pushSegment(segments: InlineSegment[], text: string, changed: boolean): void {
  if (text === "") return
  const last = segments[segments.length - 1]
  if (last !== undefined && last.changed === changed) last.text += text
  else segments.push({ text, changed })
}

/** Prefix/suffix highlight fallback for paired lines whose token matrix would be too large. */
function prefixSuffixDiff(oldText: string, newText: string): InlineDiff | undefined {
  const oldLength = oldText.length
  const newLength = newText.length
  const minLength = Math.min(oldLength, newLength)
  const isHighSurrogate = (code: number): boolean => code >= 0xd800 && code <= 0xdbff
  const isLowSurrogate = (code: number): boolean => code >= 0xdc00 && code <= 0xdfff
  let prefix = 0
  while (prefix < minLength && oldText.charCodeAt(prefix) === newText.charCodeAt(prefix)) prefix++
  if (prefix > 0 && prefix < minLength && isHighSurrogate(oldText.charCodeAt(prefix - 1))
    && (isLowSurrogate(oldText.charCodeAt(prefix)) || isLowSurrogate(newText.charCodeAt(prefix)))) prefix--
  while (prefix > 0 && prefix < minLength && isWordChar(oldText.charCodeAt(prefix - 1))
    && (isWordChar(oldText.charCodeAt(prefix)) || isWordChar(newText.charCodeAt(prefix)))) prefix--
  let suffix = 0
  while (suffix < minLength - prefix
    && oldText.charCodeAt(oldLength - 1 - suffix) === newText.charCodeAt(newLength - 1 - suffix)) suffix++
  if (suffix > 0 && oldLength - suffix > prefix && newLength - suffix > prefix
    && isLowSurrogate(oldText.charCodeAt(oldLength - suffix))
    && (isHighSurrogate(oldText.charCodeAt(oldLength - suffix - 1)) || isHighSurrogate(newText.charCodeAt(newLength - suffix - 1)))) suffix--
  while (suffix > 0 && oldLength - suffix > prefix && newLength - suffix > prefix) {
    const before = oldLength - suffix - 1
    const next = oldLength - suffix
    if (!isWordChar(oldText.charCodeAt(next))) break
    if (!isWordChar(oldText.charCodeAt(before)) && !isWordChar(newText.charCodeAt(newLength - suffix - 1))) break
    suffix--
  }
  const oldMiddleEnd = oldLength - suffix
  const newMiddleEnd = newLength - suffix
  if (oldMiddleEnd <= prefix && newMiddleEnd <= prefix) return undefined
  const split = (text: string, middleEnd: number): InlineSegment[] => {
    const parts: InlineSegment[] = []
    if (prefix > 0) parts.push({ text: text.slice(0, prefix), changed: false })
    if (middleEnd > prefix) parts.push({ text: text.slice(prefix, middleEnd), changed: true })
    if (middleEnd < text.length) parts.push({ text: text.slice(middleEnd), changed: false })
    return parts
  }
  return { removed: split(oldText, oldMiddleEnd), added: split(newText, newMiddleEnd) }
}

/** Token-level LCS highlight for one paired removed/added line, falling back to its common prefix and suffix. */
function inlineDiff(oldText: string, newText: string): InlineDiff | undefined {
  if (oldText === newText) return undefined
  if (oldText.length > INLINE_MAX_CHARS || newText.length > INLINE_MAX_CHARS) return undefined
  const oldTokens = tokenize(oldText)
  const newTokens = tokenize(newText)
  if (oldTokens.length * newTokens.length > INLINE_MAX_CELLS) return prefixSuffixDiff(oldText, newText)
  const oldCount = oldTokens.length
  const newCount = newTokens.length
  const stride = newCount + 1
  const lengths = new Uint32Array((oldCount + 1) * stride)
  for (let row = oldCount - 1; row >= 0; row--) {
    for (let column = newCount - 1; column >= 0; column--) {
      lengths[row * stride + column] = oldTokens[row] === newTokens[column]
        ? lengths[(row + 1) * stride + column + 1]! + 1
        : Math.max(lengths[(row + 1) * stride + column]!, lengths[row * stride + column + 1]!)
    }
  }
  const removed: InlineSegment[] = []
  const added: InlineSegment[] = []
  let row = 0
  let column = 0
  while (row < oldCount && column < newCount) {
    if (oldTokens[row] === newTokens[column]) {
      pushSegment(removed, oldTokens[row]!, false)
      pushSegment(added, newTokens[column]!, false)
      row++
      column++
    } else if (lengths[(row + 1) * stride + column]! >= lengths[row * stride + column + 1]!) {
      pushSegment(removed, oldTokens[row]!, true)
      row++
    } else {
      pushSegment(added, newTokens[column]!, true)
      column++
    }
  }
  while (row < oldCount) {
    pushSegment(removed, oldTokens[row]!, true)
    row++
  }
  while (column < newCount) {
    pushSegment(added, newTokens[column]!, true)
    column++
  }
  return { removed, added }
}

type SplitSide = { line: DiffLine; index: number; side: "old" | "new"; number?: number }
type SplitRow =
  | { kind: "hunk"; key: string; index: number; line: DiffLine }
  | { kind: "omitted"; key: string; index: number; line: DiffLine }
  | { kind: "context"; key: string; index: number; left: SplitSide; right: SplitSide }
  | { kind: "change"; key: string; left?: SplitSide; right?: SplitSide }

function isChangedLine(line: DiffLine, sign: "-" | "+"): boolean {
  return line.omitted === undefined && line.sign === sign
}

/**
 * Old line numbers of context lines, derived from the surrounding change blocks'
 * old/new line numbers, so Split shows old numbers on the left and new ones on the right.
 */
function computeOldNumbers(source: readonly DiffLine[]): Array<number | undefined> {
  const result = new Array<number | undefined>(source.length)
  let segmentStart = 0
  for (let index = 0; index <= source.length; index++) {
    const boundary = index === source.length || source[index]!.omitted !== undefined || source[index]!.header !== undefined
    if (!boundary) continue
    fillSegmentOldNumbers(source, segmentStart, index, result)
    segmentStart = index + 1
  }
  return result
}

function fillSegmentOldNumbers(source: readonly DiffLine[], start: number, end: number, result: Array<number | undefined>): void {
  if (end <= start) return
  const blocks: Array<{ start: number; end: number; removed: number; added: number; firstOld?: number; firstNew?: number }> = []
  let index = start
  while (index < end) {
    const line = source[index]!
    if (line.sign === " " || line.omitted !== undefined) {
      index++
      continue
    }
    const blockStart = index
    let removed = 0
    let added = 0
    let firstOld: number | undefined
    let firstNew: number | undefined
    while (index < end) {
      const current = source[index]!
      if (current.sign === " " || current.omitted !== undefined) break
      if (current.sign === "-") {
        removed++
        if (firstOld === undefined && current.line !== undefined) firstOld = current.line
      } else if (current.sign === "+") {
        added++
        if (firstNew === undefined && current.line !== undefined) firstNew = current.line
      }
      index++
    }
    blocks.push({ start: blockStart, end: index, removed, added, ...(firstOld === undefined ? {} : { firstOld }), ...(firstNew === undefined ? {} : { firstNew }) })
  }
  if (blocks.length === 0) return
  const deltas = new Array<number | undefined>(blocks.length + 1)
  const anchor = (gap: number, delta: number): void => {
    if (deltas[gap] === undefined) deltas[gap] = delta
  }
  for (let blockIndex = 0; blockIndex < blocks.length; blockIndex++) {
    const block = blocks[blockIndex]!
    if (block.firstOld !== undefined && block.firstNew !== undefined) {
      const before = block.firstOld - block.firstNew
      anchor(blockIndex, before)
      anchor(blockIndex + 1, before + block.removed - block.added)
    }
  }
  for (let blockIndex = 0; blockIndex <= blocks.length; blockIndex++) {
    const gapStart = blockIndex === 0 ? start : blocks[blockIndex - 1]!.end
    const gapEnd = blockIndex === blocks.length ? end : blocks[blockIndex]!.start
    for (let at = gapStart; at < gapEnd; at++) {
      const line = source[at]!
      if (line.sign === " " && line.line !== undefined && line.oldLine !== undefined) anchor(blockIndex, line.oldLine - line.line)
    }
  }
  for (let blockIndex = 0; blockIndex < blocks.length; blockIndex++) {
    const block = blocks[blockIndex]!
    const change = block.removed - block.added
    if (deltas[blockIndex] !== undefined && deltas[blockIndex + 1] === undefined) deltas[blockIndex + 1] = deltas[blockIndex]! + change
  }
  for (let blockIndex = blocks.length - 1; blockIndex >= 0; blockIndex--) {
    const block = blocks[blockIndex]!
    const change = block.removed - block.added
    if (deltas[blockIndex] === undefined && deltas[blockIndex + 1] !== undefined) deltas[blockIndex] = deltas[blockIndex + 1]! - change
  }
  for (let blockIndex = 0; blockIndex <= blocks.length; blockIndex++) {
    const delta = deltas[blockIndex]
    if (delta === undefined) continue
    const gapStart = blockIndex === 0 ? start : blocks[blockIndex - 1]!.end
    const gapEnd = blockIndex === blocks.length ? end : blocks[blockIndex]!.start
    for (let at = gapStart; at < gapEnd; at++) {
      const line = source[at]!
      if (line.sign === " " && line.line !== undefined) result[at] = line.line + delta
    }
  }
}

function buildModel(source: readonly DiffLine[]): { inlines: Map<number, InlineSegment[]>; splitRows: SplitRow[] } {
  const inlines = new Map<number, InlineSegment[]>()
  const splitRows: SplitRow[] = []
  const pushChangeRow = (leftIndex: number | undefined, rightIndex: number | undefined): void => {
    const row: { kind: "change"; key: string; left?: SplitSide; right?: SplitSide } = {
      kind: "change",
      key: `change-${leftIndex ?? "x"}-${rightIndex ?? "x"}`,
    }
    if (leftIndex !== undefined) {
      const leftLine = source[leftIndex]!
      row.left = {
        line: leftLine,
        index: leftIndex,
        side: "old",
        ...(leftLine.line === undefined ? {} : { number: leftLine.line }),
      }
    }
    if (rightIndex !== undefined) {
      const rightLine = source[rightIndex]!
      row.right = {
        line: rightLine,
        index: rightIndex,
        side: "new",
        ...(rightLine.line === undefined ? {} : { number: rightLine.line }),
      }
    }
    splitRows.push(row)
  }
  const oldNumbers = computeOldNumbers(source)
  let index = 0
  while (index < source.length) {
    const line = source[index]!
    if (line.header !== undefined) {
      splitRows.push({ kind: "hunk", key: `hunk-${index}`, index, line })
      index++
      continue
    }
    if (line.omitted !== undefined) {
      splitRows.push({ kind: "omitted", key: `omitted-${index}`, index, line })
      index++
      continue
    }
    if (line.sign === " ") {
      const oldNumber = line.oldLine ?? oldNumbers[index] ?? line.line
      splitRows.push({
        kind: "context",
        key: `context-${index}`,
        index,
        left: { line, index, side: "old", ...(oldNumber === undefined ? {} : { number: oldNumber }) },
        right: { line, index, side: "new", ...(line.line === undefined ? {} : { number: line.line }) },
      })
      index++
      continue
    }
    if (line.sign === "-") {
      const removedStart = index
      let removed = 0
      while (removedStart + removed < source.length && isChangedLine(source[removedStart + removed]!, "-")) removed++
      const addedStart = removedStart + removed
      let added = 0
      while (addedStart + added < source.length && isChangedLine(source[addedStart + added]!, "+")) added++
      let pairs: Array<{ old: number; new: number }> = []
      if (removed > 0 && added > 0 && removed <= INLINE_MAX_LINES && added <= INLINE_MAX_LINES) {
        pairs = pairLines(
          source.slice(removedStart, removedStart + removed).map((item) => item.text),
          source.slice(addedStart, addedStart + added).map((item) => item.text),
        )
        for (const pair of pairs) {
          const diff = inlineDiff(source[removedStart + pair.old]!.text, source[addedStart + pair.new]!.text)
          if (diff === undefined) continue
          inlines.set(removedStart + pair.old, diff.removed)
          inlines.set(addedStart + pair.new, diff.added)
        }
      }
      if (pairs.length > 0) {
        let oldOffset = 0
        let newOffset = 0
        for (const pair of pairs) {
          while (oldOffset < pair.old) {
            pushChangeRow(removedStart + oldOffset, undefined)
            oldOffset++
          }
          while (newOffset < pair.new) {
            pushChangeRow(undefined, addedStart + newOffset)
            newOffset++
          }
          pushChangeRow(removedStart + pair.old, addedStart + pair.new)
          oldOffset = pair.old + 1
          newOffset = pair.new + 1
        }
        while (oldOffset < removed) {
          pushChangeRow(removedStart + oldOffset, undefined)
          oldOffset++
        }
        while (newOffset < added) {
          pushChangeRow(undefined, addedStart + newOffset)
          newOffset++
        }
      } else {
        const count = Math.max(removed, added)
        for (let offset = 0; offset < count; offset++) {
          pushChangeRow(offset < removed ? removedStart + offset : undefined, offset < added ? addedStart + offset : undefined)
        }
      }
      index = addedStart + added
      continue
    }
    const addedStart = index
    let added = 0
    while (addedStart + added < source.length && isChangedLine(source[addedStart + added]!, "+")) added++
    for (let offset = 0; offset < added; offset++) {
      const rightLine = source[addedStart + offset]!
      splitRows.push({
        kind: "change",
        key: `change-add-${addedStart + offset}`,
        right: {
          line: rightLine,
          index: addedStart + offset,
          side: "new",
          ...(rightLine.line === undefined ? {} : { number: rightLine.line }),
        },
      })
    }
    index = addedStart + added
  }
  return { inlines, splitRows }
}

const model = computed(() => buildModel(props.lines))
const splitRows = computed(() => model.value.splitRows)
const changesOnly = ref(false)
const contextLineCount = computed(() => props.lines.reduce((count, line) => count + (line.omitted === undefined && line.header === undefined && line.sign === " " ? 1 : 0), 0))
const canFilterContext = computed(() => props.viewSwitch === true && hasChanges.value && contextLineCount.value >= 4)
function toggleWrap(): void {
  const next = !sharedWrap.value
  sharedWrap.value = next
  try {
    if (typeof localStorage !== "undefined") localStorage.setItem(WRAP_STORAGE_KEY, next ? "1" : "0")
  } catch {
    // Keeps choice for this page load.
  }
}
type UnifiedEntry =
  | { kind: "line"; line: DiffLine; index: number; key: string }
  | { kind: "collapsed-context"; count: number; key: string }
type DisplaySplitRow = SplitRow | { kind: "collapsed-context"; count: number; key: string }
const unifiedEntries = computed<UnifiedEntry[]>(() => {
  if (!changesOnly.value || !canFilterContext.value) {
    return props.lines.map((line, index) => ({ kind: "line", line, index, key: `l-${index}` }))
  }
  const entries: UnifiedEntry[] = []
  let hidden = 0
  let hiddenStart = 0
  const flushHidden = () => {
    if (hidden > 0) {
      entries.push({ kind: "collapsed-context", count: hidden, key: `ctx-${hiddenStart}-${hidden}` })
      hidden = 0
    }
  }
  props.lines.forEach((line, index) => {
    if (line.header === undefined && line.omitted === undefined && line.sign === " " && props.marked?.has(index) !== true) {
      if (hidden === 0) hiddenStart = index
      hidden++
      return
    }
    flushHidden()
    entries.push({ kind: "line", line, index, key: `l-${index}` })
  })
  flushHidden()
  return entries
})
const displaySplitRows = computed<DisplaySplitRow[]>(() => {
  if (!changesOnly.value || !canFilterContext.value) return splitRows.value
  const rows: DisplaySplitRow[] = []
  let hidden = 0
  let hiddenStart = 0
  const flushHidden = () => {
    if (hidden > 0) {
      rows.push({ kind: "collapsed-context", count: hidden, key: `sctx-${hiddenStart}-${hidden}` })
      hidden = 0
    }
  }
  splitRows.value.forEach((row, idx) => {
    if (row.kind === "context" && props.marked?.has(row.index) !== true) {
      if (hidden === 0) hiddenStart = idx
      hidden++
      return
    }
    flushHidden()
    rows.push(row)
  })
  flushHidden()
  return rows
})
const INITIAL_RENDER_LINES = 300
const RENDER_LINE_STEP = 400
const renderLimit = ref(INITIAL_RENDER_LINES)
const visibleLines = computed(() => unifiedEntries.value.length <= renderLimit.value ? unifiedEntries.value : unifiedEntries.value.slice(0, renderLimit.value))
const visibleSplitRows = computed(() => displaySplitRows.value.length <= renderLimit.value ? displaySplitRows.value : displaySplitRows.value.slice(0, renderLimit.value))

type HighlightRun = { text: string; style?: Record<string, string> }
type RenderPart = { text: string; changed: boolean; style?: Record<string, string> }
const HIGHLIGHT_MAX_CHARS = 64 * 1024
const HIGHLIGHT_CACHE_MAX = 256
const LONG_DIFF_LINE_THRESHOLD = 200
const highlightCache = new Map<string, HighlightRun[][]>()
const highlighted = shallowRef<Map<number, HighlightRun[]>>()
let highlightJob = 0
let lastHighlightKey = ""

function stripTrailingCr(text: string): string {
  return text.endsWith("\r") ? text.slice(0, -1) : text
}

function cachedTokens(key: string): HighlightRun[][] | undefined {
  const hit = highlightCache.get(key)
  if (hit === undefined) return undefined
  highlightCache.delete(key)
  highlightCache.set(key, hit)
  return hit
}

function storeTokens(key: string, value: HighlightRun[][]): void {
  if (highlightCache.has(key)) highlightCache.delete(key)
  highlightCache.set(key, value)
  if (highlightCache.size > HIGHLIGHT_CACHE_MAX) {
    const oldest = highlightCache.keys().next().value
    if (oldest !== undefined) highlightCache.delete(oldest)
  }
}

async function highlightSide(
  entries: ReadonlyArray<{ index: number; text: string }>,
  lang: string,
  target: Map<number, HighlightRun[]>,
  overwrite: boolean,
): Promise<boolean> {
  if (entries.length === 0) return true
  const code = entries.map((entry) => entry.text).join("\n")
  const cacheKey = `${lang}\0${code}`
  let tokenized = cachedTokens(cacheKey)
  if (tokenized === undefined) {
    const { tokens } = await codeToTokens(code, {
      lang,
      themes: { light: "vitesse-light", dark: "vitesse-dark" },
      defaultColor: false,
    })
    if (tokens.length !== entries.length) return false
    tokenized = tokens.map((lineTokens) => {
      const runs: HighlightRun[] = []
      for (const token of lineTokens) {
        if (token.content === "") continue
        const style = token.htmlStyle === undefined || Object.keys(token.htmlStyle).length === 0 ? undefined : token.htmlStyle as Record<string, string>
        runs.push({ text: token.content, ...(style === undefined ? {} : { style }) })
      }
      return runs
    })
    storeTokens(cacheKey, tokenized)
  }
  if (tokenized.length !== entries.length) return false
  entries.forEach((entry, at) => {
    if (!overwrite && target.has(entry.index)) return
    const runs = tokenized![at] ?? []
    if (runs.map((run) => run.text).join("") !== entry.text) return
    target.set(entry.index, runs)
  })
  return true
}

function diffContentKey(source: readonly DiffLine[], lang: string | undefined): string {
  if (lang === undefined || source.length === 0) return ""
  let key = `${lang}\0${source.length}`
  for (let i = 0; i < source.length; i++) {
    const line = source[i]!
    if (line.omitted !== undefined || line.header !== undefined) continue
    key += `\n${line.sign}${line.text}`
  }
  return key
}

async function highlight(): Promise<void> {
  const lang = props.lang
  const source = props.lines
  if (lang === undefined || source.length === 0) {
    lastHighlightKey = ""
    highlighted.value = undefined
    return
  }
  const contentKey = diffContentKey(source, lang)
  if (contentKey === lastHighlightKey && highlighted.value !== undefined) return
  const request = ++highlightJob
  const oldEntries: Array<{ index: number; text: string }> = []
  const newEntries: Array<{ index: number; text: string }> = []
  let hasRemoved = false
  let hasAdded = false
  let total = 0
  for (let index = 0; index < source.length; index++) {
    const line = source[index]!
    if (line.omitted !== undefined || line.header !== undefined) continue
    const clean = stripTrailingCr(line.text)
    total += clean.length
    if (total > HIGHLIGHT_MAX_CHARS) {
      highlighted.value = undefined
      return
    }
    if (line.sign === "-") {
      hasRemoved = true
      oldEntries.push({ index, text: clean })
    } else if (line.sign === "+") {
      hasAdded = true
      newEntries.push({ index, text: clean })
    } else {
      oldEntries.push({ index, text: clean })
      newEntries.push({ index, text: clean })
    }
  }
  if (oldEntries.length === 0 && newEntries.length === 0) {
    highlighted.value = undefined
    return
  }
  try {
    const next = new Map<number, HighlightRun[]>()
    if (hasRemoved && hasAdded) {
      const [oldOk, newOk] = await Promise.all([
        highlightSide(oldEntries, lang, next, false),
        highlightSide(newEntries, lang, next, true),
      ])
      if (request !== highlightJob) return
      if (!oldOk && !newOk) {
        highlighted.value = undefined
        return
      }
    } else {
      const ok = await highlightSide(hasRemoved ? oldEntries : newEntries, lang, next, true)
      if (request !== highlightJob) return
      if (!ok) {
        highlighted.value = undefined
        return
      }
    }
    lastHighlightKey = contentKey
    highlighted.value = next
  } catch {
    if (request === highlightJob) {
      lastHighlightKey = ""
      highlighted.value = undefined
    }
  }
}

watch(() => [props.lines, props.lang] as const, () => { void highlight() }, { immediate: true })

function segments(index: number): RenderPart[] | undefined {
  const line = props.lines[index]
  if (line === undefined || line.omitted !== undefined || line.header !== undefined) return undefined
  const inline = model.value.inlines.get(index)
  const runs = highlighted.value?.get(index)
  const cleanText = stripTrailingCr(line.text)
  const tokens = runs !== undefined && runs.length > 0 && runs.map((run) => run.text).join("") === cleanText
    ? (cleanText.length === line.text.length ? runs : [...runs, { text: "\r" }])
    : undefined
  if (tokens === undefined && inline === undefined) return undefined
  const sourceParts: InlineSegment[] = inline ?? [{ text: line.text, changed: false }]
  const sourceRuns: Array<{ text: string; style?: Record<string, string> }> = tokens ?? [{ text: line.text }]
  const merged: RenderPart[] = []
  let runIndex = 0
  let runOffset = 0
  let partIndex = 0
  let partOffset = 0
  while (runIndex < sourceRuns.length && partIndex < sourceParts.length) {
    const run = sourceRuns[runIndex]!
    const part = sourceParts[partIndex]!
    const restRun = run.text.slice(runOffset)
    const restPart = part.text.slice(partOffset)
    if (restRun.length === 0) { runIndex++; runOffset = 0; continue }
    if (restPart.length === 0) { partIndex++; partOffset = 0; continue }
    const length = Math.min(restRun.length, restPart.length)
    const style = part.changed ? undefined : run.style
    merged.push({ text: restPart.slice(0, length), changed: part.changed, ...(style === undefined ? {} : { style }) })
    runOffset += length
    partOffset += length
    if (runOffset >= run.text.length) { runIndex++; runOffset = 0 }
    if (partOffset >= part.text.length) { partIndex++; partOffset = 0 }
  }
  while (partIndex < sourceParts.length) {
    const part = sourceParts[partIndex]!
    const rest = part.text.slice(partOffset)
    if (rest !== "") merged.push({ text: rest, changed: part.changed })
    partIndex++
    partOffset = 0
  }
  while (runIndex < sourceRuns.length) {
    const run = sourceRuns[runIndex]!
    const rest = run.text.slice(runOffset)
    if (rest !== "") merged.push({ text: rest, changed: false, ...(run.style === undefined ? {} : { style: run.style }) })
    runIndex++
    runOffset = 0
  }
  return merged
}
const rendered = computed(() => props.lines.map((_, index) => segments(index)))

type DiffHunk = { index: number; lineIndex: number; header: string; context?: string; patch?: string }
const hunks = computed<DiffHunk[]>(() => {
  const found: DiffHunk[] = []
  props.lines.forEach((line, lineIndex) => {
    if (line.header === undefined) return
    found.push({
      index: found.length,
      lineIndex,
      header: line.header,
      ...(line.context === undefined ? {} : { context: line.context }),
      ...(line.patch === undefined ? {} : { patch: line.patch }),
    })
  })
  return found
})
const lineHunks = computed(() => {
  const map: number[] = []
  let current = -1
  props.lines.forEach((line, index) => {
    if (line.header !== undefined) current += 1
    map[index] = current
  })
  return map
})
const hunkPosition = ref(-1)
const activeHunk = ref<number>()
let hunkFlashTimer: ReturnType<typeof setTimeout> | undefined
let hunkScrollLockUntil = 0
let hunkObserver: IntersectionObserver | undefined
const copiedHunk = ref<number>()
let copiedHunkTimer: ReturnType<typeof setTimeout> | undefined

function hunkRange(header: string): string {
  const match = /^(@{2,}) .+? \1/.exec(header)
  return match !== null ? match[0] : header
}

function hunkOfLine(index: number): DiffHunk | undefined {
  const at = lineHunks.value[index]
  return at === undefined ? undefined : hunks.value[at]
}

function hunkAtLine(index: number): DiffHunk | undefined {
  return hunkOfLine(index)
}

function hunkPayload(hunk: DiffHunk): { header: string; patch: string } {
  return { header: hunk.header, patch: hunkPatch(hunk) }
}

function emitHunk(action: "stage" | "unstage" | "discard" | "ask", hunk: DiffHunk | undefined): void {
  if (hunk === undefined) return
  const payload = hunkPayload(hunk)
  if (action === "stage") emit("stage-hunk", payload)
  else if (action === "unstage") emit("unstage-hunk", payload)
  else if (action === "discard") emit("discard-hunk", payload)
  else emit("ask-hunk", payload)
}

function goToHunk(step: 1 | -1, options?: { wrap?: boolean }): boolean {
  const count = hunks.value.length
  if (count === 0) return false
  const current = hunkPosition.value
  let next: number
  if (current < 0) {
    next = step === 1 ? 0 : count - 1
  } else if (options?.wrap === false) {
    next = current + step
    if (next < 0 || next >= count) return false
  } else {
    next = ((current + step) % count + count) % count
  }
  hunkPosition.value = next
  hunkScrollLockUntil = performance.now() + 450
  let expandedRender = false
  const targetHunk = hunks.value[next]
  if (targetHunk !== undefined) {
    let needed = targetHunk.lineIndex + 1
    if (layout.value === "split") {
      const rowAt = displaySplitRows.value.findIndex((row) => row.kind === "hunk" && row.index === targetHunk.lineIndex)
      if (rowAt !== -1) needed = rowAt + 1
    } else {
      const entryAt = unifiedEntries.value.findIndex((entry) => entry.kind === "line" && entry.index === targetHunk.lineIndex)
      if (entryAt !== -1) needed = entryAt + 1
    }
    if (needed > renderLimit.value) {
      renderLimit.value = Math.max(needed + 60, renderLimit.value + RENDER_LINE_STEP)
      expandedRender = true
    }
  }
  const scrollToTarget = (): void => {
    const element = root.value?.querySelector?.<HTMLElement>(`[data-hunk-index="${next}"]`)
    const reduce = typeof window !== "undefined" && typeof window.matchMedia === "function" && window.matchMedia("(prefers-reduced-motion: reduce)").matches
    element?.scrollIntoView?.({ behavior: reduce ? "auto" : "smooth", block: "start" })
  }
  if (expandedRender) void nextTick(scrollToTarget)
  else scrollToTarget()
  activeHunk.value = next
  clearTimeout(hunkFlashTimer)
  hunkFlashTimer = setTimeout(() => { activeHunk.value = undefined }, 1200)
  return true
}

function resetHunk(): void {
  hunkPosition.value = -1
}

function scrollToSelf(): void {
  const reduce = typeof window !== "undefined" && typeof window.matchMedia === "function" && window.matchMedia("(prefers-reduced-motion: reduce)").matches
  root.value?.scrollIntoView?.({ behavior: reduce ? "auto" : "smooth", block: "start" })
}

function toggleMode(): void {
  if (props.viewSwitch !== true) return
  setMode(selectedMode.value === "split" ? "unified" : "split")
}

function activeHunkPayload(): { header: string; patch: string } | undefined {
  const list = hunks.value
  if (list.length === 0) return undefined
  const index = Math.min(list.length - 1, Math.max(0, hunkPosition.value))
  const target = list[index]
  return target === undefined ? undefined : hunkPayload(target)
}

function hunkPatch(hunk: DiffHunk): string {
  if (hunk.patch !== undefined && hunk.patch !== "") return hunk.patch
  const body: string[] = []
  for (let index = hunk.lineIndex + 1; index < props.lines.length; index++) {
    const line = props.lines[index]!
    if (line.header !== undefined) break
    if (line.omitted !== undefined) continue
    body.push(`${line.sign}${line.text}`)
  }
  return `${hunk.header}\n${body.join("\n")}\n`
}

async function copyHunk(hunk: DiffHunk): Promise<void> {
  try {
    await copyText(mask.value(hunkPatch(hunk)))
    if (unmounted) return
    copiedHunk.value = hunk.index
    clearTimeout(copiedHunkTimer)
    copiedHunkTimer = setTimeout(() => { copiedHunk.value = undefined }, 1500)
  } catch {
    // Copying can fail on a page without clipboard access; the button stays on Copy.
  }
}

function copyLineHunk(index: number): void {
  const hunk = hunkOfLine(index)
  if (hunk !== undefined) void copyHunk(hunk)
}

watch(() => props.lines, () => {
  renderLimit.value = INITIAL_RENDER_LINES
  hunkPosition.value = -1
  activeHunk.value = undefined
  copiedHunk.value = undefined
  clearTimeout(hunkFlashTimer)
  clearTimeout(copiedHunkTimer)
})

const SPLIT_MIN_WIDTH = 560

const selectedMode = ref<DiffMode>(props.mode ?? (props.viewSwitch === true ? sharedMode.value : "unified"))
watch(() => props.mode, (mode) => {
  if (mode !== undefined) selectedMode.value = mode
})
watch(() => props.viewSwitch, (enabled) => {
  if (enabled && props.mode === undefined) selectedMode.value = sharedMode.value
})
watch(sharedMode, (mode) => {
  if (props.mode === undefined && props.viewSwitch === true) selectedMode.value = mode
})

function setMode(mode: DiffMode): void {
  selectedMode.value = mode
  sharedMode.value = mode
  try {
    if (typeof localStorage !== "undefined") localStorage.setItem(MODE_STORAGE_KEY, mode)
  } catch {
    // The choice stays for this page load.
  }
}

const root = ref<HTMLElement>()
const width = ref<number>()
let observer: ResizeObserver | undefined
let measuringWindow = false
let active = false

function measureWidth(): void {
  const element = root.value
  if (element === undefined || element.clientWidth <= 0) return
  width.value = element.clientWidth
}

function observeHunks(): void {
  hunkObserver?.disconnect()
  hunkObserver = undefined
  if (!active || typeof IntersectionObserver === "undefined" || root.value === undefined || !root.value.isConnected || hunks.value.length < 2) return
  const headers = [...root.value.querySelectorAll<HTMLElement>("[data-hunk-index]")]
  if (headers.length < 2) return
  const visible = new Set<number>()
  hunkObserver = new IntersectionObserver((entries) => {
    for (const entry of entries) {
      const idx = Number((entry.target as HTMLElement).dataset.hunkIndex)
      if (!Number.isInteger(idx)) continue
      if (entry.isIntersecting) visible.add(idx)
      else visible.delete(idx)
    }
    if (performance.now() < hunkScrollLockUntil || visible.size === 0) return
    let topmost = Number.POSITIVE_INFINITY
    for (const idx of visible) if (idx < topmost) topmost = idx
    if (Number.isFinite(topmost)) hunkPosition.value = topmost
  }, { threshold: 0.1 })
  for (const el of headers) hunkObserver.observe(el)
}

function attachMeasure(): void {
  active = true
  measureWidth()
  observeHunks()
  if (observer !== undefined || measuringWindow) return
  if (typeof ResizeObserver !== "undefined" && root.value !== undefined) {
    observer = new ResizeObserver(measureWidth)
    observer.observe(root.value)
  } else if (typeof window !== "undefined") {
    measuringWindow = true
    window.addEventListener("resize", measureWidth)
  }
}
function detachMeasure(): void {
  active = false
  observer?.disconnect()
  observer = undefined
  hunkObserver?.disconnect()
  hunkObserver = undefined
  if (measuringWindow && typeof window !== "undefined") window.removeEventListener("resize", measureWidth)
  measuringWindow = false
}
function clearTimers(): void {
  clearTimeout(hunkFlashTimer)
  hunkFlashTimer = undefined
  clearTimeout(copiedHunkTimer)
  copiedHunkTimer = undefined
  activeHunk.value = undefined
  copiedHunk.value = undefined
}
onMounted(attachMeasure)
onActivated(attachMeasure)
onDeactivated(() => {
  detachMeasure()
  clearTimers()
})
onBeforeUnmount(() => {
  ++highlightJob
  detachMeasure()
  clearTimers()
})

const narrow = computed(() => width.value !== undefined && width.value < SPLIT_MIN_WIDTH)
const hasChanges = computed(() => props.lines.some((line) => line.omitted === undefined && (line.sign === "-" || line.sign === "+")))
const layout = computed<DiffMode>(() => (
  selectedMode.value === "split" && !narrow.value && (props.viewSwitch !== true || hasChanges.value) ? "split" : "unified"
))
const totalVisibleUnits = computed(() => layout.value === "split" ? displaySplitRows.value.length : unifiedEntries.value.length)
const showToolbar = computed(() => (props.viewSwitch === true && hasChanges.value) || hunks.value.length >= 2)
const hiddenLinesCount = computed(() => Math.max(0, totalVisibleUnits.value - renderLimit.value))
function showMoreLines(): void {
  renderLimit.value += RENDER_LINE_STEP
}
function showAllLines(): void {
  renderLimit.value = totalVisibleUnits.value
}
function toggleChangesOnly(): void {
  if (canFilterContext.value) changesOnly.value = !changesOnly.value
}
watch([() => props.lines, layout, renderLimit, changesOnly], observeHunks, { flush: "post" })
defineExpose({ goToHunk, resetHunk, scrollToSelf, toggleMode, toggleWrap, toggleChangesOnly, activeHunkPayload })
</script>

<template>
  <div ref="root" class="diff-shell" :data-layout="layout">
    <div v-if="showToolbar" class="diff-toolbar">
      <div v-if="hunks.length >= 2" class="diff-hunk-nav" role="group" :aria-label="t('diff.hunks')">
        <button type="button" class="ui-icon-button" data-variant="ghost" data-size="xs" :aria-label="t('diff.previousHunk')" v-tooltip="t('diff.previousHunk')" @click="goToHunk(-1)"><ArrowUp aria-hidden="true" /></button>
        <span class="ui-badge diff-hunk-count" data-size="sm" data-tone="primary" data-mono>{{ Math.max(0, hunkPosition) + 1 }}/{{ hunks.length }}</span>
        <button type="button" class="ui-icon-button" data-variant="ghost" data-size="xs" :aria-label="t('diff.nextHunk')" v-tooltip="t('diff.nextHunk')" @click="goToHunk(1)"><ArrowDown aria-hidden="true" /></button>
      </div>
      <div v-if="viewSwitch && hasChanges" class="diff-toolbar-end">
        <button
          v-if="canFilterContext"
          type="button"
          class="ui-icon-button"
          data-variant="ghost"
          data-size="xs"
          :aria-pressed="changesOnly"
          :aria-label="t(changesOnly ? 'diff.showContext' : 'diff.changesOnly')"
          v-tooltip="t(changesOnly ? 'diff.showContext' : 'diff.changesOnly')"
          @click="changesOnly = !changesOnly"
        >
          <FoldVertical aria-hidden="true" />
        </button>
        <button
          type="button"
          class="ui-icon-button"
          data-variant="ghost"
          data-size="xs"
          :aria-pressed="sharedWrap"
          :aria-label="t(sharedWrap ? 'diff.unwrapLines' : 'diff.wrapLines')"
          v-tooltip="t(sharedWrap ? 'diff.unwrapLines' : 'diff.wrapLines')"
          @click="toggleWrap"
        >
          <WrapText aria-hidden="true" />
        </button>
        <div v-if="!narrow" class="ui-segmented diff-view-switch" role="group" :aria-label="t('diff.view')">
          <button type="button" :aria-pressed="selectedMode === 'unified'" @click="setMode('unified')">{{ t("diff.unified") }}</button>
          <button type="button" :aria-pressed="selectedMode === 'split'" @click="setMode('split')">{{ t("diff.split") }}</button>
        </div>
      </div>
    </div>
    <div v-if="layout === 'unified'" class="diff-lines" :data-numbered="numbered ? '' : undefined" :data-nowrap="!sharedWrap ? '' : undefined" :data-long="visibleLines.length > LONG_DIFF_LINE_THRESHOLD ? '' : undefined">
      <template v-for="entry in visibleLines" :key="entry.key">
        <button
          v-if="entry.kind === 'collapsed-context'"
          type="button"
          class="diff-line diff-context-collapsed"
          data-omitted
          @click="changesOnly = false"
        >
          <span class="diff-omitted">{{ t("diff.omitted", { count: entry.count }, entry.count) }} · {{ t("diff.showContext") }}</span>
        </button>
        <div
          v-else-if="entry.line.header !== undefined"
          class="diff-hunk"
          :data-hunk-index="lineHunks[entry.index]"
          :data-hunk-active="activeHunk === lineHunks[entry.index] ? '' : undefined"
        >
          <code class="diff-hunk-range">{{ hunkRange(entry.line.header) }}</code>
          <span v-if="entry.line.context" class="ui-badge diff-hunk-context" data-size="sm" data-tone="primary" :title="entry.line.context">{{ entry.line.context }}</span>
          <div class="diff-hunk-actions">
            <button v-if="hunkActions?.includes('stage')" type="button" class="ui-button diff-hunk-action" data-variant="ghost" data-size="xs" :disabled="hunkBusy" :aria-label="t('diff.stageHunk')" v-tooltip="t('diff.stageHunk')" @click="emitHunk('stage', hunkAtLine(entry.index))">
              <Plus aria-hidden="true" /><span>{{ t("diff.stageHunk") }}</span>
            </button>
            <button v-if="hunkActions?.includes('unstage')" type="button" class="ui-button diff-hunk-action" data-variant="ghost" data-size="xs" :disabled="hunkBusy" :aria-label="t('diff.unstageHunk')" v-tooltip="t('diff.unstageHunk')" @click="emitHunk('unstage', hunkAtLine(entry.index))">
              <Minus aria-hidden="true" /><span>{{ t("diff.unstageHunk") }}</span>
            </button>
            <button v-if="hunkActions?.includes('discard')" type="button" class="ui-button diff-hunk-action" data-variant="ghost" data-size="xs" :disabled="hunkBusy" :aria-label="t('diff.discardHunk')" v-tooltip="t('diff.discardHunk')" @click="emitHunk('discard', hunkAtLine(entry.index))">
              <Trash2 aria-hidden="true" /><span>{{ t("diff.discardHunk") }}</span>
            </button>
            <button v-if="askable" type="button" class="ui-button diff-hunk-action" data-variant="ghost" data-size="xs" :aria-label="t('diff.askHunk')" v-tooltip="t('diff.askHunk')" @click="emitHunk('ask', hunkAtLine(entry.index))">
              <Sparkles aria-hidden="true" /><span>{{ t("diff.askHunk") }}</span>
            </button>
            <button type="button" class="ui-icon-button diff-hunk-copy" data-variant="ghost" data-size="xs" :aria-label="t('diff.copyHunk')" v-tooltip="t('diff.copyHunk')" @click="copyLineHunk(entry.index)">
              <Check v-if="copiedHunk === lineHunks[entry.index]" aria-hidden="true" />
              <Copy v-else aria-hidden="true" />
            </button>
          </div>
        </div>
        <template v-else>
          <div
            class="diff-line"
            :data-sign="entry.line.sign"
            :data-omitted="entry.line.omitted !== undefined ? '' : undefined"
            :data-marked="marked?.has(entry.index) ? '' : undefined"
            :data-hunk-active="activeHunk !== undefined && lineHunks[entry.index] === activeHunk ? '' : undefined"
          >
            <template v-if="entry.line.omitted !== undefined">
              <span class="diff-omitted">{{ t("diff.omitted", { count: entry.line.omitted }, entry.line.omitted) }}</span>
            </template>
            <template v-else>
              <span
                v-if="numbered"
                class="diff-number"
                :data-jumpable="canJump(entry.line) ? '' : undefined"
                :role="canJump(entry.line) ? 'button' : undefined"
                :tabindex="canJump(entry.line) ? 0 : undefined"
                :title="jumpLabel(entry.line)"
                :aria-label="jumpLabel(entry.line)"
                :aria-hidden="canJump(entry.line) ? undefined : true"
                @click="clickNumber($event, entry.line, entry.index)"
                @keydown.enter.stop.prevent="jump(entry.line)"
                @keydown.space.stop.prevent="jump(entry.line)"
              >{{ entry.line.line ?? "" }}</span>
              <span
                class="diff-line-body"
                :role="pickable ? 'button' : undefined"
                :tabindex="pickable ? 0 : undefined"
                @click="pickable && emit('pick', entry.index)"
                @keydown.enter="pickByKey($event, entry.line, entry.index)"
                @keydown.space="pickByKey($event, entry.line, entry.index)"
              >
                <span class="diff-sign" aria-hidden="true">{{ entry.line.sign }}</span>
                <span class="diff-text">
                  <template v-if="rendered[entry.index]">
                    <template v-for="(part, partIndex) in rendered[entry.index] ?? []" :key="partIndex">
                      <mark v-if="part.changed" class="diff-inline">{{ part.text }}</mark>
                      <span v-else-if="part.style" class="diff-token" :style="part.style">{{ part.text }}</span>
                      <template v-else>{{ part.text }}</template>
                    </template>
                  </template>
                  <template v-else>{{ entry.line.text }}</template>
                </span>
              </span>
            </template>
          </div>
          <slot name="after" :index="entry.index" />
        </template>
      </template>
    </div>
    <div v-else class="diff-lines diff-split" :data-numbered="numbered ? '' : undefined" :data-nowrap="!sharedWrap ? '' : undefined" :data-long="visibleSplitRows.length > LONG_DIFF_LINE_THRESHOLD ? '' : undefined">
      <template v-for="row in visibleSplitRows" :key="row.key">
        <button
          v-if="row.kind === 'collapsed-context'"
          type="button"
          class="diff-line diff-split-omitted diff-context-collapsed"
          data-omitted
          @click="changesOnly = false"
        >
          <span class="diff-omitted">{{ t("diff.omitted", { count: row.count }, row.count) }} · {{ t("diff.showContext") }}</span>
        </button>
        <div
          v-else-if="row.kind === 'hunk'"
          class="diff-hunk"
          :data-hunk-index="lineHunks[row.index]"
          :data-hunk-active="activeHunk === lineHunks[row.index] ? '' : undefined"
        >
          <code class="diff-hunk-range">{{ hunkRange(row.line.header ?? "") }}</code>
          <span v-if="row.line.context" class="ui-badge diff-hunk-context" data-size="sm" data-tone="primary" :title="row.line.context">{{ row.line.context }}</span>
          <div class="diff-hunk-actions">
            <button v-if="hunkActions?.includes('stage')" type="button" class="ui-button diff-hunk-action" data-variant="ghost" data-size="xs" :disabled="hunkBusy" :aria-label="t('diff.stageHunk')" v-tooltip="t('diff.stageHunk')" @click="emitHunk('stage', hunkAtLine(row.index))">
              <Plus aria-hidden="true" /><span>{{ t("diff.stageHunk") }}</span>
            </button>
            <button v-if="hunkActions?.includes('unstage')" type="button" class="ui-button diff-hunk-action" data-variant="ghost" data-size="xs" :disabled="hunkBusy" :aria-label="t('diff.unstageHunk')" v-tooltip="t('diff.unstageHunk')" @click="emitHunk('unstage', hunkAtLine(row.index))">
              <Minus aria-hidden="true" /><span>{{ t("diff.unstageHunk") }}</span>
            </button>
            <button v-if="hunkActions?.includes('discard')" type="button" class="ui-button diff-hunk-action" data-variant="ghost" data-size="xs" :disabled="hunkBusy" :aria-label="t('diff.discardHunk')" v-tooltip="t('diff.discardHunk')" @click="emitHunk('discard', hunkAtLine(row.index))">
              <Trash2 aria-hidden="true" /><span>{{ t("diff.discardHunk") }}</span>
            </button>
            <button v-if="askable" type="button" class="ui-button diff-hunk-action" data-variant="ghost" data-size="xs" :aria-label="t('diff.askHunk')" v-tooltip="t('diff.askHunk')" @click="emitHunk('ask', hunkAtLine(row.index))">
              <Sparkles aria-hidden="true" /><span>{{ t("diff.askHunk") }}</span>
            </button>
            <button type="button" class="ui-icon-button diff-hunk-copy" data-variant="ghost" data-size="xs" :aria-label="t('diff.copyHunk')" v-tooltip="t('diff.copyHunk')" @click="copyLineHunk(row.index)">
              <Check v-if="copiedHunk === lineHunks[row.index]" aria-hidden="true" />
              <Copy v-else aria-hidden="true" />
            </button>
          </div>
        </div>
        <div v-else class="diff-split-row" :data-kind="row.kind">
          <div v-if="row.kind === 'omitted'" class="diff-line diff-split-omitted" data-omitted>
            <span class="diff-omitted">{{ t("diff.omitted", { count: row.line.omitted ?? 0 }, row.line.omitted ?? 0) }}</span>
          </div>
          <template v-else>
            <div class="diff-split-grid">
              <template v-for="(cell, sideIndex) in [row.left, row.right]" :key="`${row.key}-${sideIndex}`">
                <div
                  v-if="cell"
                  class="diff-line diff-split-cell"
                  :data-side="cell.side"
                  :data-sign="cell.line.sign"
                  :data-marked="marked?.has(cell.index) ? '' : undefined"
                  :data-hunk-active="activeHunk !== undefined && lineHunks[cell.index] === activeHunk ? '' : undefined"
                >
                  <span
                    v-if="numbered"
                    class="diff-number"
                    :data-jumpable="canJump(cell.line) ? '' : undefined"
                    :role="canJump(cell.line) ? 'button' : undefined"
                    :tabindex="canJump(cell.line) ? 0 : undefined"
                    :title="jumpLabel(cell.line)"
                    :aria-label="jumpLabel(cell.line)"
                    :aria-hidden="canJump(cell.line) ? undefined : true"
                    @click="clickNumber($event, cell.line, cell.index)"
                    @keydown.enter.stop.prevent="jump(cell.line)"
                    @keydown.space.stop.prevent="jump(cell.line)"
                  >{{ cell.number ?? "" }}</span>
                  <span
                    class="diff-line-body"
                    :role="pickable && cell.line.omitted === undefined ? 'button' : undefined"
                    :tabindex="pickable && cell.line.omitted === undefined ? 0 : undefined"
                    @click="pickable && cell.line.omitted === undefined && emit('pick', cell.index)"
                    @keydown.enter="pickByKey($event, cell.line, cell.index)"
                    @keydown.space="pickByKey($event, cell.line, cell.index)"
                  >
                    <span class="diff-sign" aria-hidden="true">{{ cell.line.sign }}</span>
                    <span class="diff-text">
                      <template v-if="rendered[cell.index]">
                        <template v-for="(part, partIndex) in rendered[cell.index] ?? []" :key="partIndex">
                          <mark v-if="part.changed" class="diff-inline">{{ part.text }}</mark>
                          <span v-else-if="part.style" class="diff-token" :style="part.style">{{ part.text }}</span>
                          <template v-else>{{ part.text }}</template>
                        </template>
                      </template>
                      <template v-else>{{ cell.line.text }}</template>
                    </span>
                  </span>
                </div>
                <div v-else class="diff-line diff-split-cell diff-placeholder" aria-hidden="true"></div>
              </template>
            </div>
            <div v-if="$slots.after" class="diff-split-after">
              <template v-if="row.kind === 'context'">
                <slot name="after" :index="row.index" />
              </template>
              <template v-else>
                <slot v-if="row.left" name="after" :index="row.left.index" />
                <slot v-if="row.right" name="after" :index="row.right.index" />
              </template>
            </div>
          </template>
        </div>
      </template>
    </div>
    <div v-if="hiddenLinesCount > 0" class="diff-more-bar">
      <span class="diff-more-hint">{{ t("diff.hiddenRenderLines", { count: hiddenLinesCount }, hiddenLinesCount) }}</span>
      <button v-if="hiddenLinesCount > RENDER_LINE_STEP" type="button" class="ui-button" data-variant="ghost" data-size="xs" @click="showMoreLines">
        {{ t("diff.showMoreLines", { count: RENDER_LINE_STEP }) }}
      </button>
      <button type="button" class="ui-button" data-variant="ghost" data-size="xs" @click="showAllLines">
        {{ t("diff.showAllLines", { count: hiddenLinesCount }) }}
      </button>
    </div>
  </div>
</template>

<style scoped>
.diff-shell { min-width: 0; container-type: inline-size; }
.diff-toolbar { display: flex; min-width: 0; align-items: center; justify-content: space-between; gap: var(--space-2); padding: var(--space-1) var(--space-2) 0; }
.diff-hunk-nav { display: inline-flex; min-width: 0; align-items: center; gap: 2px; padding: 1px; border: 1px solid color-mix(in oklab, var(--primary) 26%, var(--border)); border-radius: var(--radius-pill); background: var(--primary-soft); }
.diff-hunk-count { font-family: var(--font-mono); font-variant-numeric: tabular-nums; }
.diff-toolbar-end { display: inline-flex; flex: none; align-items: center; gap: 4px; margin-left: auto; }
.diff-toolbar-end > .ui-icon-button[aria-pressed="true"] { background: var(--primary-soft); color: var(--primary-ink); }
.diff-view-switch { margin-left: 2px; }
.diff-hunk { display: flex; min-width: 0; flex-wrap: wrap; align-items: center; gap: 2px var(--space-2); padding: 3px var(--space-3); border-block: 1px solid var(--border); background: color-mix(in oklab, var(--muted) 72%, transparent); color: var(--muted-foreground); font: var(--text-xs)/var(--leading-normal) var(--font-mono); }
.diff-hunk-range { min-width: 0; flex: none; color: var(--primary-ink); font: inherit; white-space: nowrap; }
.diff-hunk-context { min-width: 0; max-width: 48%; overflow: hidden; text-overflow: ellipsis; }
.diff-hunk-actions { display: inline-flex; flex: none; align-items: center; gap: 2px; margin-left: auto; }
.diff-hunk-action { height: 20px; gap: 3px; padding: 0 6px; color: var(--primary-ink); font-family: var(--font-sans); font-size: var(--text-2xs); font-weight: var(--weight-medium); }
.diff-hunk-action:hover:not(:disabled) { background: var(--primary-soft); color: var(--primary-ink); }
.diff-hunk-action > svg { width: 11px; height: 11px; flex: none; }
.diff-hunk-copy { flex: none; margin-left: 0; opacity: 0; transition: opacity var(--duration-hover) ease; }
.diff-hunk:is(:hover, :focus-within) .diff-hunk-copy, .diff-hunk-copy:focus-visible { opacity: 1; }
.diff-hunk[data-hunk-active] { background: var(--primary-soft); box-shadow: inset 3px 0 0 var(--primary); }
.diff-line[data-hunk-active] { background-color: color-mix(in oklab, var(--primary) 12%, transparent); }
@media (hover: none) { .diff-hunk-copy { opacity: 1; } }
.diff-toolbar .ui-segmented { height: var(--control-sm); padding: 2px; border-radius: var(--control-sm-radius); }
.diff-toolbar .ui-segmented > button { height: 22px; padding: 0 var(--space-2); border-radius: var(--control-xs-radius); font-size: var(--text-xs); }
.diff-toolbar .ui-segmented > button[aria-pressed="true"] { color: var(--primary-ink); }
.diff-lines { padding: var(--space-2) 0; font: var(--text-sm)/var(--leading-mono) var(--font-mono); }
.diff-lines[data-nowrap] { overflow-x: auto; }
.diff-lines[data-nowrap]:not(.diff-split) { display: grid; grid-template-columns: minmax(100%, max-content); }
.diff-lines[data-long][data-nowrap]:not(.diff-split) > .diff-line,
.diff-lines[data-long][data-nowrap]:not(.diff-split) > .diff-hunk { content-visibility: visible; }
.diff-lines[data-nowrap] .diff-line,
.diff-lines[data-nowrap] .diff-line-body,
.diff-lines[data-nowrap] .diff-text { white-space: pre; overflow-wrap: normal; }
.diff-lines.diff-split[data-nowrap] .diff-split-cell { overflow-x: auto; }
.diff-lines[data-long] > .diff-line,
.diff-lines[data-long] > .diff-hunk,
.diff-lines[data-long] > .diff-split-row { content-visibility: auto; contain-intrinsic-size: auto none auto 20px; }
.diff-line { display: grid; grid-template-columns: minmax(0, 1fr); padding: 0 var(--space-3); white-space: pre-wrap; overflow-wrap: anywhere; }
.diff-lines[data-numbered] .diff-line { grid-template-columns: minmax(4.2ch, max-content) minmax(0, 1fr); }
.diff-line-body { display: grid; min-width: 0; grid-template-columns: 1.8ch minmax(0, 1fr); white-space: pre-wrap; overflow-wrap: anywhere; }
.diff-line[data-sign="-"] { background: color-mix(in oklab, var(--danger) 8%, transparent); color: color-mix(in oklab, var(--danger) 72%, var(--foreground)); }
.diff-line[data-sign="+"] { background: color-mix(in oklab, var(--success) 10%, transparent); color: color-mix(in oklab, var(--success) 66%, var(--foreground)); }
.diff-line-body[role="button"] { cursor: pointer; }
.diff-line-body[role="button"]:hover, .diff-line-body[role="button"]:focus-visible { box-shadow: inset 2px 0 0 var(--primary); outline: none; }
.diff-line[data-marked] { box-shadow: inset 3px 0 0 var(--warning); }
.diff-number { border-right: 1px solid color-mix(in oklab, var(--border) 60%, transparent); margin-right: 0; padding-right: var(--space-2); color: color-mix(in oklab, var(--muted-foreground) 70%, transparent); text-align: right; user-select: none; }
.diff-number[data-jumpable] { cursor: pointer; border-radius: 2px 0 0 2px; transition: background-color var(--duration-hover) ease, color var(--duration-hover) ease; }
.diff-number[data-jumpable]:is(:hover, :focus-visible) { background: color-mix(in oklab, var(--primary) 12%, transparent); color: var(--primary-ink); outline: none; }
.diff-number[data-jumpable]:focus-visible { box-shadow: inset 0 0 0 1px var(--primary); }
.diff-sign { user-select: none; }
.diff-text { min-width: 0; white-space: pre-wrap; overflow-wrap: anywhere; }
.diff-token { color: var(--shiki-light); font-style: var(--shiki-light-font-style); }
:global(.dark .diff-token) { color: var(--shiki-dark); font-style: var(--shiki-dark-font-style); }
.diff-inline { border-radius: 2px; padding: 0; background: color-mix(in oklab, var(--danger) 24%, transparent); color: inherit; }
.diff-line[data-sign="-"] .diff-inline { color: color-mix(in oklab, var(--danger) 85%, var(--foreground)); }
.diff-line[data-sign="+"] .diff-inline { background: color-mix(in oklab, var(--success) 26%, transparent); color: color-mix(in oklab, var(--success) 78%, var(--foreground)); }
.diff-line[data-sign=" "] { color: var(--muted-foreground); }
.diff-line[data-omitted] { padding-block: 2px; background: color-mix(in oklab, var(--muted) 55%, transparent); color: var(--muted-foreground); font-size: var(--text-xs); }
.diff-line[data-omitted].diff-context-collapsed { width: 100%; border: 0; font-family: inherit; text-align: left; cursor: pointer; transition: background-color var(--duration-hover) ease, color var(--duration-hover) ease; }
.diff-line[data-omitted].diff-context-collapsed:hover { background: var(--primary-soft); color: var(--primary-ink); }
.diff-line[data-omitted].diff-context-collapsed:focus-visible { outline: none; box-shadow: inset 0 0 0 1px var(--primary); }
.diff-omitted { grid-column: 1 / -1; }
.diff-split .diff-line { padding: 0 var(--space-2); }
.diff-lines.diff-split[data-numbered] .diff-line { grid-template-columns: minmax(3.4ch, max-content) minmax(0, 1fr); }
.diff-split .diff-line-body { grid-template-columns: 1.4ch minmax(0, 1fr); }
.diff-split .diff-number { padding-right: var(--space-1); }
.diff-split-row { min-width: 0; }
.diff-split-grid { display: grid; grid-template-columns: minmax(0, 1fr) minmax(0, 1fr); min-width: 0; }
.diff-split-cell { min-width: 0; }
.diff-split-cell[data-side="old"] { border-right: 1px solid color-mix(in oklab, var(--border) 55%, transparent); }
.diff-placeholder { background: color-mix(in oklab, var(--muted) 42%, transparent); }
.diff-split-after { min-width: 0; }
.diff-split-omitted { display: grid; }
.diff-more-bar { display: flex; flex-wrap: wrap; align-items: center; gap: var(--space-1) var(--space-2); padding: var(--space-2) var(--space-3); border-top: 1px dashed var(--border); background: color-mix(in oklab, var(--muted) 45%, transparent); font-size: var(--text-xs); }
.diff-more-hint { margin-right: auto; color: var(--muted-foreground); font-variant-numeric: tabular-nums; }
@container (max-width: 559px) {
  .diff-split-grid { grid-template-columns: minmax(0, 1fr); }
  .diff-split-cell[data-side="old"] { border-right: 0; }
  .diff-placeholder { display: none; }
}
</style>
