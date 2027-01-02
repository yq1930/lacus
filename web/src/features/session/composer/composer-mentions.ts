import { computed, nextTick, onBeforeUnmount, onDeactivated, ref, watch, type ComputedRef, type Ref } from "vue"
import { mentionTrigger, type FileMention, type MentionTrigger } from "../../../mentions"
import type { FileCandidate } from "../../../rpc/protocol"
import type { FileSymbol, FileSymbolKind } from "../../panes/files/file-symbols"
import type { ComposerDraft } from "./composer-drafts"

/** Typing pauses this long before the workspace is searched. */
const SEARCH_DELAY_MS = 80

export type MentionBadge = "open" | "changed" | "context" | "symbol"
export type MentionSymbolInfo = { name: string; kind: FileSymbolKind; startLine: number; endLine: number }
export type MentionCandidate = FileCandidate & { badge?: MentionBadge; symbol?: MentionSymbolInfo }
export type MentionLineRange = { start: number; end: number }
export type ParsedMentionQuery = { path: string; range?: MentionLineRange }
export type ParsedMentionSymbolQuery = { path: string; symbolQuery: string }

const MENTION_CONTINUATION = /[\p{L}\p{N}_./~\\:#-]/u

/** Whole-word spans of an inserted mention label in the composer text. */
export function mentionSpans(value: string, label: string): Array<{ start: number; end: number }> {
  const spans: Array<{ start: number; end: number }> = []
  if (label === "") return spans
  let from = 0
  while (from < value.length) {
    const start = value.indexOf(label, from)
    if (start === -1) break
    const end = start + label.length
    const before = start === 0 ? undefined : value[start - 1]
    const after = value[end]
    if ((before === undefined || !MENTION_CONTINUATION.test(before)) && (after === undefined || !MENTION_CONTINUATION.test(after))) {
      spans.push({ start, end })
    }
    from = end
  }
  return spans
}

/** Removes each mention's whole-word label from the composer text, as removing its chip does. */
export function stripMentionsFromText(text: string, mentions: readonly FileMention[]): string {
  let next = text
  for (const mention of mentions) {
    const spans = mentionSpans(next, mention.label)
    if (spans.length === 0) continue
    let result = ""
    let cursor = 0
    for (const span of spans) {
      result += next.slice(cursor, span.start)
      cursor = span.end
      if (next[cursor] === " ") cursor++
    }
    result += next.slice(cursor)
    next = result.replace(/[ \t]+$/, "")
  }
  return next
}

/** Splits `path#symbolQuery` when the user asks to narrow a file mention to a specific symbol. */
export function parseMentionSymbolQuery(query: string): ParsedMentionSymbolQuery | undefined {
  const hash = query.lastIndexOf("#")
  if (hash <= 0) return undefined
  const path = query.slice(0, hash)
  if (path.endsWith("/")) return undefined
  const symbolQuery = query.slice(hash + 1)
  if (/^L\d+(?:-L?\d+)?$/i.test(symbolQuery)) return undefined
  return { path, symbolQuery }
}

/** Splits a trailing `:start` or `:start-end` line range off an `@` query, leaving other colons in the path. */
export function parseMentionQuery(query: string): ParsedMentionQuery {
  const match = /^(.*):L?(\d+)(?:-L?(\d+))?$/.exec(query)
  if (match === null) return { path: query }
  const path = match[1] ?? ""
  if (path === "" || path.endsWith("/")) return { path: query }
  const first = Number(match[2])
  const second = match[3] === undefined ? first : Number(match[3])
  if (!Number.isSafeInteger(first) || first < 1 || !Number.isSafeInteger(second) || second < 1) return { path: query }
  return { path, range: { start: Math.min(first, second), end: Math.max(first, second) } }
}

/** Lightweight token estimate for an active `@` file mention using in-memory text or an explicit line range. */
export function estimateMentionTokens(
  mention: FileMention,
  cachedText: string | undefined,
  estimateText: (text: string) => number,
): { tokens: number; ranged: boolean } | undefined {
  let range = parseMentionQuery(mention.label.replace(/^@/, "")).range
  if (range === undefined) {
    const hash = /#L(\d+)(?:-L(\d+))?$/.exec(mention.path)
    if (hash !== null) {
      const start = Number(hash[1])
      const end = hash[2] === undefined ? start : Number(hash[2])
      if (Number.isSafeInteger(start) && start >= 1 && Number.isSafeInteger(end) && end >= 1) {
        range = { start: Math.min(start, end), end: Math.max(start, end) }
      }
    }
  }
  if (cachedText !== undefined && cachedText !== "") {
    const slice = range === undefined
      ? cachedText
      : cachedText.split(/\r\n|\r|\n/).slice(Math.max(0, range.start - 1), range.end).join("\n")
    const tokens = Math.ceil(estimateText(slice))
    return tokens > 0 ? { tokens, ranged: range !== undefined } : undefined
  }
  if (range !== undefined) {
    const lineSpan = Math.max(1, range.end - range.start + 1)
    return { tokens: lineSpan * 14, ranged: true }
  }
  return undefined
}

function rangeLabel(range: MentionLineRange | undefined): string {
  if (range === undefined) return ""
  return range.end > range.start ? `:${range.start}-${range.end}` : `:${range.start}`
}

function rangePath(path: string, range: MentionLineRange | undefined): string {
  if (range === undefined) return path
  return range.end > range.start ? `${path}#L${range.start}-L${range.end}` : `${path}#L${range.start}`
}

function mergeCandidates(primary: readonly FileCandidate[], secondary: readonly FileCandidate[]): FileCandidate[] {
  const seen = new Set<string>()
  const merged: FileCandidate[] = []
  for (const candidate of [...primary, ...secondary]) {
    const key = candidate.absolutePath || candidate.relativePath
    if (seen.has(key)) continue
    seen.add(key)
    merged.push(candidate)
  }
  return merged
}

/**
 * The `@` file picker: the mention the caret is in (read from the field, the
 * source of truth for the caret), the workspace files that match it, searched
 * once typing pauses with a late answer to an earlier query dropped, and the
 * chosen file inserted as `@path`, as the TUI picker does. `search` is absent
 * where the Session serves no file search; `mark` ranks the workspace's open and
 * changed files first using what the caller already holds, with no request.
 */
export function useMentionPicker(options: {
  field: Ref<HTMLTextAreaElement | undefined>
  draft: ComputedRef<ComposerDraft>
  focused: Ref<boolean>
  search: () => ((query: string) => Promise<FileCandidate[]>) | undefined
  resize: () => void
  /** Files already in memory, offered at once while the workspace search is still on its way. */
  local?: (query: string) => FileCandidate[]
  mark?: (candidate: FileCandidate) => { rank: number; badge?: MentionBadge } | undefined
  /** Handles virtual smart-context candidates (`@diff`, `@staged`, `@terminal`, `@errors`). */
  onAcceptSpecial?: (candidate: FileCandidate, replace: (inserted: string) => void) => boolean
  /** Resolves symbols for `@file#symbol` precision references. */
  readSymbols?: (pathQuery: string) => Promise<{ absolutePath: string; relativePath: string; symbols: FileSymbol[]; lineCount: number } | undefined>
}) {
  const { field, draft, focused, search, resize, local, mark, onAcceptSpecial, readSymbols } = options
  const mention = ref<MentionTrigger>()
  const dismissedKey = ref<string>()
  const candidates = ref<MentionCandidate[]>([])
  const searching = ref(false)
  const active = ref(0)
  let searchSeq = 0
  let searchTimer: ReturnType<typeof setTimeout> | undefined
  const key = computed(() => mention.value === undefined ? undefined : `${mention.value.start}:${mention.value.query}`)
  const query = computed(() => mention.value?.query ?? "")
  const parsedQuery = computed<ParsedMentionQuery | undefined>(() => mention.value === undefined ? undefined : parseMentionQuery(mention.value.query))
  const parsedSymbolQuery = computed<ParsedMentionSymbolQuery | undefined>(() => mention.value === undefined ? undefined : parseMentionSymbolQuery(mention.value.query))
  const open = computed(() => focused.value && search() !== undefined && mention.value !== undefined && key.value !== dismissedKey.value)
  const shown = computed(() => open.value)

  function update(): void {
    const element = field.value
    mention.value = element === undefined ? undefined : mentionTrigger(element.value, element.selectionStart)
    if (dismissedKey.value !== undefined && dismissedKey.value !== key.value) dismissedKey.value = undefined
  }

  function decorate(found: FileCandidate[]): MentionCandidate[] {
    if (mark === undefined) return found
    return found
      .map((candidate, index) => ({ candidate, index, ...(mark(candidate) ?? {}) }))
      .sort((left, right) => (left.rank ?? Number.MAX_SAFE_INTEGER) - (right.rank ?? Number.MAX_SAFE_INTEGER) || left.index - right.index)
      .map(({ candidate, badge }) => badge === undefined ? candidate : { ...candidate, badge })
  }

  watch([() => mention.value?.query, () => search()] as const, ([query, find]) => {
    const seq = ++searchSeq
    clearTimeout(searchTimer)
    active.value = 0
    if (query === undefined || find === undefined) {
      searching.value = false
      candidates.value = []
      return
    }
    const symbolReq = parseMentionSymbolQuery(query)
    if (symbolReq !== undefined && readSymbols !== undefined) {
      candidates.value = []
      searching.value = true
      searchTimer = setTimeout(() => {
        readSymbols(symbolReq.path).then((resolved) => {
          if (seq !== searchSeq) return
          searching.value = false
          if (resolved === undefined || resolved.symbols.length === 0) {
            candidates.value = []
            return
          }
          const needle = symbolReq.symbolQuery.trim().toLowerCase()
          const built: MentionCandidate[] = []
          for (let index = 0; index < resolved.symbols.length; index++) {
            const sym = resolved.symbols[index]!
            if (needle !== "") {
              const lower = sym.name.toLowerCase()
              if (!lower.includes(needle)) {
                let at = 0
                let ok = true
                for (const ch of needle) {
                  at = lower.indexOf(ch, at)
                  if (at === -1) { ok = false; break }
                  at++
                }
                if (!ok) continue
              }
            }
            let endLine = resolved.lineCount
            for (let next = index + 1; next < resolved.symbols.length; next++) {
              const sibling = resolved.symbols[next]!
              if (sibling.depth <= sym.depth && sibling.line > sym.line) {
                endLine = sibling.line - 1
                break
              }
            }
            const clampedEnd = Math.max(sym.line, Math.min(endLine, resolved.lineCount))
            built.push({
              relativePath: resolved.relativePath,
              absolutePath: `${resolved.absolutePath}#sym:${index}:${sym.line}`,
              dir: false,
              badge: "symbol",
              symbol: { name: sym.name, kind: sym.kind, startLine: sym.line, endLine: clampedEnd },
            })
            if (built.length >= 40) break
          }
          candidates.value = built
        }, () => {
          if (seq !== searchSeq) return
          searching.value = false
          candidates.value = []
        })
      }, SEARCH_DELAY_MS)
      return
    }
    const parsed = parseMentionQuery(query)
    const preview = local === undefined ? [] : local(parsed.path)
    if (local !== undefined) candidates.value = decorate(preview)
    searching.value = true
    const target = draft.value
    searchTimer = setTimeout(() => {
      find(parsed.path).then((found) => {
        if (seq !== searchSeq) return
        searching.value = false
        candidates.value = decorate(local === undefined ? found : mergeCandidates(preview, found))
      }, (cause: unknown) => {
        if (seq !== searchSeq) return
        searching.value = false
        if (local === undefined) candidates.value = []
        target.error = cause instanceof Error ? cause.message : String(cause)
      })
    }, SEARCH_DELAY_MS)
  })

  /** Inserts the chosen file as `@path` (a space after it) or steps into a directory as `@dir/`. */
  function accept(candidate: MentionCandidate): void {
    const element = field.value
    const trigger = mention.value
    if (element === undefined || trigger === undefined) return
    const target = draft.value
    const cursor = element.selectionStart
    if (onAcceptSpecial !== undefined) {
      let replaced = false
      const replace = (inserted: string): void => {
        if (replaced) return
        replaced = true
        const before = target.text.slice(0, trigger.start)
        const after = target.text.slice(cursor)
        target.text = `${before}${inserted}${after}`
        const caret = trigger.start + inserted.length
        void nextTick(() => {
          element.focus()
          element.setSelectionRange(caret, caret)
          resize()
          update()
        })
      }
      if (onAcceptSpecial(candidate, replace)) return
    }
    const baseAbsolute = candidate.symbol !== undefined
      ? candidate.absolutePath.replace(/#sym:\d+:\d+$/, "")
      : candidate.absolutePath
    const range = candidate.dir
      ? undefined
      : candidate.symbol !== undefined
        ? { start: candidate.symbol.startLine, end: candidate.symbol.endLine }
        : parseMentionQuery(trigger.query).range
    const label = `@${candidate.relativePath}${candidate.dir ? "/" : rangeLabel(range)}`
    const separator = candidate.dir ? "" : " "
    target.text = `${target.text.slice(0, trigger.start)}${label}${separator}${target.text.slice(cursor)}`
    if (!candidate.dir) target.mentions = [...target.mentions, { label, path: rangePath(baseAbsolute, range) }]
    const caret = trigger.start + label.length + separator.length
    void nextTick(() => {
      element.setSelectionRange(caret, caret)
      resize()
      update()
    })
  }

  /** Inserts a file picked in the project-file dialog at the caret, as the picker would. */
  function insert(candidate: FileCandidate, line?: number): void {
    const element = field.value
    if (!element) return
    const target = draft.value
    const start = element.selectionStart
    const end = element.selectionEnd
    const label = line === undefined ? `@${candidate.relativePath}` : `@${candidate.relativePath}:${line}`
    const linkPath = line === undefined ? candidate.absolutePath : `${candidate.absolutePath}#L${line}`
    const prefix = start > 0 && !/\s/.test(target.text[start - 1]!) ? " " : ""
    target.text = `${target.text.slice(0, start)}${prefix}${label} ${target.text.slice(end)}`
    target.mentions = [...target.mentions, { label, path: linkPath }]
    const caret = start + prefix.length + label.length + 1
    void nextTick(() => { element.focus(); element.setSelectionRange(caret, caret); resize() })
  }

  function cancelSearch(): void {
    ++searchSeq
    clearTimeout(searchTimer)
    searchTimer = undefined
    searching.value = false
    mention.value = undefined
  }
  onBeforeUnmount(cancelSearch)
  onDeactivated(cancelSearch)

  return {
    candidates, active, open, shown, searching, update, accept, insert, query, parsedQuery, parsedSymbolQuery,
    move: (step: 1 | -1) => { if (candidates.value.length > 0) active.value = (active.value + step + candidates.value.length) % candidates.value.length },
    /** Escape closes the picker for this mention until the caret moves to another. */
    dismiss: () => { dismissedKey.value = key.value },
    reset: () => { ++searchSeq; clearTimeout(searchTimer); searching.value = false; mention.value = undefined; candidates.value = []; dismissedKey.value = undefined },
  }
}
