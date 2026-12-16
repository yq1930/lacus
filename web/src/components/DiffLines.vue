<script setup lang="ts">
import { computed } from "vue"
import { useI18n } from "vue-i18n"
import type { DiffLine } from "../features/session/transcript/tool-display"

/**
 * A display diff: removed lines on red, added on green, context plain. `numbered` shows each
 * line's number in its file; `pickable` lets a line be picked (a review comment), `marked`
 * flags the picked ones, and the `after` slot renders under a line.
 */
const props = defineProps<{ lines: readonly DiffLine[]; numbered?: boolean; pickable?: boolean; marked?: ReadonlySet<number>; jumpable?: boolean }>()
const emit = defineEmits<{ pick: [index: number]; jump: [line: number] }>()
const { t } = useI18n()

type JumpableDiffLine = DiffLine & { newLine?: number; oldLine?: number }

/** The line this row opens at in the new file, when the diff names one. */
function targetLine(line: DiffLine): number | undefined {
  const extended = line as JumpableDiffLine
  return extended.newLine ?? extended.oldLine ?? line.line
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

function clickNumber(event: MouseEvent, line: DiffLine): void {
  if (!canJump(line)) return
  event.stopPropagation()
  jump(line)
}

type InlineSegment = { text: string; changed: boolean }
type InlineDiff = { removed: InlineSegment[]; added: InlineSegment[] }

const INLINE_MAX_LINES = 20
const INLINE_MAX_CHARS = 600

function isWordChar(code: number): boolean {
  return (code >= 48 && code <= 57) || (code >= 65 && code <= 90) || (code >= 97 && code <= 122) || code === 95
}

/** Splits a paired removed/added line into unchanged and changed pieces, snapping to word boundaries when clean. */
function inlineDiff(oldText: string, newText: string): InlineDiff | undefined {
  if (oldText.length > INLINE_MAX_CHARS || newText.length > INLINE_MAX_CHARS) return undefined
  const oldLength = oldText.length
  const newLength = newText.length
  const minLength = Math.min(oldLength, newLength)
  let prefix = 0
  while (prefix < minLength && oldText.charCodeAt(prefix) === newText.charCodeAt(prefix)) prefix++
  while (prefix > 0 && prefix < minLength && isWordChar(oldText.charCodeAt(prefix - 1))
    && (isWordChar(oldText.charCodeAt(prefix)) || isWordChar(newText.charCodeAt(prefix)))) prefix--
  let suffix = 0
  while (suffix < minLength - prefix
    && oldText.charCodeAt(oldLength - 1 - suffix) === newText.charCodeAt(newLength - 1 - suffix)) suffix++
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

const inlines = computed(() => {
  const source = props.lines
  const found = new Map<number, InlineSegment[]>()
  for (let index = 0; index < source.length;) {
    const line = source[index]!
    if (line.sign !== "-" || line.omitted !== undefined) {
      index++
      continue
    }
    let removed = 0
    while (index + removed < source.length) {
      const candidate = source[index + removed]!
      if (candidate.sign !== "-" || candidate.omitted !== undefined) break
      removed++
    }
    const addedStart = index + removed
    let added = 0
    while (addedStart + added < source.length) {
      const candidate = source[addedStart + added]!
      if (candidate.sign !== "+" || candidate.omitted !== undefined) break
      added++
    }
    if (removed <= INLINE_MAX_LINES && added === removed) {
      for (let offset = 0; offset < removed; offset++) {
        const pair = inlineDiff(source[index + offset]!.text, source[addedStart + offset]!.text)
        if (pair === undefined) continue
        found.set(index + offset, pair.removed)
        found.set(addedStart + offset, pair.added)
      }
    }
    index += removed + added
  }
  return found
})

function parts(index: number): readonly InlineSegment[] | undefined {
  return inlines.value.get(index)
}
</script>

<template>
  <div class="diff-lines" :data-numbered="numbered ? '' : undefined">
    <template v-for="(line, index) in lines" :key="index">
      <div
        class="diff-line"
        :data-sign="line.sign"
        :data-omitted="line.omitted !== undefined ? '' : undefined"
        :data-marked="marked?.has(index) ? '' : undefined"
        :role="pickable && line.omitted === undefined ? 'button' : undefined"
        :tabindex="pickable && line.omitted === undefined ? 0 : undefined"
        @click="pickable && line.omitted === undefined && emit('pick', index)"
        @keydown.enter.prevent="pickable && line.omitted === undefined && emit('pick', index)"
      >
        <template v-if="line.omitted !== undefined">
          <span class="diff-omitted">{{ t("diff.omitted", { count: line.omitted }, line.omitted) }}</span>
        </template>
        <template v-else>
          <span
            v-if="numbered"
            class="diff-number"
            :data-jumpable="canJump(line) ? '' : undefined"
            :role="canJump(line) ? 'button' : undefined"
            :tabindex="canJump(line) ? 0 : undefined"
            :title="jumpLabel(line)"
            :aria-label="jumpLabel(line)"
            :aria-hidden="canJump(line) ? undefined : true"
            @click="clickNumber($event, line)"
            @keydown.enter.stop.prevent="jump(line)"
            @keydown.space.stop.prevent="jump(line)"
          >{{ line.line ?? "" }}</span>
          <span class="diff-sign" aria-hidden="true">{{ line.sign }}</span>
          <span class="diff-text">
            <template v-if="parts(index)">
              <template v-for="(part, partIndex) in parts(index) ?? []" :key="partIndex">
                <mark v-if="part.changed" class="diff-inline">{{ part.text }}</mark>
                <template v-else>{{ part.text }}</template>
              </template>
            </template>
            <template v-else>{{ line.text }}</template>
          </span>
        </template>
      </div>
      <slot name="after" :index="index" />
    </template>
  </div>
</template>

<style scoped>
.diff-lines { padding: var(--space-2) 0; font: var(--text-sm)/var(--leading-mono) var(--font-mono); }
.diff-line { display: grid; grid-template-columns: 1.8ch minmax(0, 1fr); padding: 0 var(--space-3); white-space: pre-wrap; overflow-wrap: anywhere; }
.diff-lines[data-numbered] .diff-line { grid-template-columns: minmax(4.2ch, max-content) 1.8ch minmax(0, 1fr); }
.diff-line[data-sign="-"] { background: color-mix(in oklab, var(--danger) 8%, transparent); color: color-mix(in oklab, var(--danger) 72%, var(--foreground)); }
.diff-line[data-sign="+"] { background: color-mix(in oklab, var(--success) 10%, transparent); color: color-mix(in oklab, var(--success) 66%, var(--foreground)); }
.diff-line[role="button"] { cursor: pointer; }
.diff-line[role="button"]:hover, .diff-line[role="button"]:focus-visible { box-shadow: inset 2px 0 0 var(--primary); outline: none; }
.diff-line[data-marked] { box-shadow: inset 3px 0 0 var(--warning); }
.diff-number { border-right: 1px solid color-mix(in oklab, var(--border) 60%, transparent); margin-right: 0; padding-right: var(--space-2); color: color-mix(in oklab, var(--muted-foreground) 70%, transparent); text-align: right; user-select: none; }
.diff-number[data-jumpable] { cursor: pointer; border-radius: 2px 0 0 2px; transition: background-color var(--duration-hover) ease, color var(--duration-hover) ease; }
.diff-number[data-jumpable]:is(:hover, :focus-visible) { background: color-mix(in oklab, var(--primary) 12%, transparent); color: var(--primary-ink); outline: none; }
.diff-number[data-jumpable]:focus-visible { box-shadow: inset 0 0 0 1px var(--primary); }
.diff-sign { user-select: none; }
.diff-text { min-width: 0; white-space: pre-wrap; overflow-wrap: anywhere; }
.diff-inline { border-radius: 2px; padding: 0; background: color-mix(in oklab, var(--danger) 24%, transparent); color: inherit; }
.diff-line[data-sign="-"] .diff-inline { color: color-mix(in oklab, var(--danger) 85%, var(--foreground)); }
.diff-line[data-sign="+"] .diff-inline { background: color-mix(in oklab, var(--success) 26%, transparent); color: color-mix(in oklab, var(--success) 78%, var(--foreground)); }
.diff-line[data-sign=" "] { color: var(--muted-foreground); }
.diff-line[data-omitted] { padding-block: 2px; background: color-mix(in oklab, var(--muted) 55%, transparent); color: var(--muted-foreground); font-size: var(--text-xs); }
.diff-omitted { grid-column: 1 / -1; }
</style>
