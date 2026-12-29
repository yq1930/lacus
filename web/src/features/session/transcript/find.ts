/**
 * Find in a transcript (⌘F). The rows are virtual, so most of them are not in the page: matches
 * are counted from the rows' text, in the order the rows show it, and only the rows on screen are
 * searched in the page to paint them. A match keeps the step it falls in, so the find bar can open
 * a folded work group or step to show it.
 */
import type { TimelineRow } from "../../../projection"
import { withoutLoadedReferences } from "../../../skill-references"
import { formatTokens, type Translate } from "../composer/usage-format"
import { stripAnsi } from "./ansi"
import { sectionText, toolPanel } from "./tool-panel"
import type { DisplayRow } from "./work"

/** A piece of a row's text, in the order the row shows it. */
export type FindPart = {
  /** What holds it: "row" for a message's or a notice's own text, else the id of a step of a work group. */
  scope: string
  /** The step shows it only opened, as its details. */
  opens: boolean
  text: string
}

/** A match: its row, the part of the row it falls in, and which of that scope's matches it is. */
export type FindMatch = { row: number; key: string; scope: string; opens: boolean; ordinal: number }

export type FindContext = {
  /** The text as shown, secrets masked when the view masks them. */
  shown: (text: string) => string
  t: Translate
  /** The plain heading a failure shows instead of its text. */
  failureHeading: (text: string) => string | undefined
  /** Whether a tool panel section is expanded to show its complete text. */
  sectionExpanded?: (itemId: string, sectionId: string) => boolean
}

/** More matches than this are not counted: the bar reads "5000+". */
export const FIND_LIMIT = 5000
export const ROW_SCOPE = "row"

/** Fenced blocks drawn as pictures rather than text. */
const DRAWN_FENCES = new Set(["widget", "mermaid"])

function blockPlain(line: string): string {
  if (/^\s{0,3}([-*_])(\s*\1){2,}\s*$/.test(line)) return ""
  if (/^\s*\|?\s*:?-{3,}:?\s*(\|\s*:?-{3,}:?\s*)*\|?\s*$/.test(line)) return ""
  return line
    .replace(/^\s{0,3}#{1,6}\s+/, "")
    .replace(/^\s{0,3}(>\s?)+/, "")
    .replace(/^\s*(?:[-*+]|\d+[.)])\s+(?:\[[ xX]\]\s+)?/, "")
    .replace(/^\s*\|\s*|\s*\|\s*$/g, "")
    .replace(/\s*\|\s*/g, " ")
}

function inlinePlain(line: string): string {
  return line
    .replace(/!\[[^\]]*\]\([^)]*\)/g, "")
    .replace(/\[([^\]]*)\]\([^)]*\)/g, "$1")
    .replace(/<((?:https?|mailto):[^>\s]+)>/g, "$1")
    .replace(/\*\*|__|~~|`/g, "")
    .replace(/\\([\\`*_{}[\]()#+\-.!|<>])/g, "$1")
}

/** Markdown as the words it renders: what the find bar counts in a reply or an opened thought. */
export function markdownPlain(text: string): string {
  const lines: string[] = []
  let fence: { marker: string; drop: boolean } | undefined
  for (const line of text.split("\n")) {
    if (fence !== undefined) {
      const close = /^\s{0,3}(`{3,}|~{3,})\s*$/.exec(line)?.[1]
      if (close !== undefined && close[0] === fence.marker[0] && close.length >= fence.marker.length) fence = undefined
      else if (!fence.drop) lines.push(line)
      continue
    }
    const open = /^\s{0,3}(`{3,}|~{3,})\s*([^\s`]*)/.exec(line)
    if (open !== null) {
      fence = { marker: open[1]!, drop: DRAWN_FENCES.has(open[2]!.toLowerCase()) }
      continue
    }
    lines.push(inlinePlain(blockPlain(line)))
  }
  return lines.join("\n")
}

/** The text of a display row the find bar searches, part by part. */
export function rowParts(entry: DisplayRow, context: FindContext): FindPart[] {
  const { shown } = context
  if (entry.kind === "chapter") {
    const text = shown([entry.title, entry.summary ?? ""].join("\n").trim())
    return [{ scope: ROW_SCOPE, opens: false, text }]
  }
  if (entry.kind === "work") {
    return entry.items.flatMap((item): FindPart[] => {
      if (item.kind === "thinking") return item.content.trim() === "" ? [] : [{ scope: item.id, opens: true, text: markdownPlain(shown(item.content.trim())) }]
      const panel = toolPanel(item, context.t)
      return [
        ...(item.primary === undefined ? [] : [{ scope: item.id, opens: false, text: shown(item.primary) }]),
        ...panel.sections.map((section) => ({
          scope: item.id,
          opens: true,
          text: shown(sectionText(section, panel, context.sectionExpanded?.(item.id, section.id) === true)),
        })),
      ]
    })
  }
  const row = entry.row
  const part = (text: string): FindPart[] => text.trim() === "" ? [] : [{ scope: ROW_SCOPE, opens: false, text }]
  switch (row.kind) {
    case "user": return part(shown(withoutLoadedReferences(row.text, row.skills ?? [])))
    case "assistant": return part(markdownPlain(shown(row.text)))
    case "error": return part(context.failureHeading(row.text) ?? shown(row.text))
    case "interrupted": return part(context.t(row.cause === "quit" ? "timeline.interruptedQuit" : "timeline.interruptedRestart"))
    case "shell": {
      const output = stripAnsi(shown(row.output))
      return [
        ...part(shown(row.command)),
        ...(output.trim() === "" ? [] : [{ scope: ROW_SCOPE, opens: true, text: output }]),
      ]
    }
    case "member-result": return [
      ...part(shown(row.task)),
      ...(row.summary === undefined ? [] : part(shown(row.summary))),
    ]
    case "source-message": return part(shown(row.body))
    case "compaction": return part(shown(compactionLabel(row, context.t)))
    case "intelligence-audit": {
      const details: FindPart[] = row.items.length > 0
        ? row.items.flatMap((item) => {
            const text = shown(item)
            return text.trim() === "" ? [] : [{ scope: ROW_SCOPE, opens: true, text }]
          })
        : (() => {
            const text = shown(row.body)
            return text.trim() === "" ? [] : [{ scope: ROW_SCOPE, opens: true, text }]
          })()
      return [
        ...part(intelligenceAuditLabel(row, context.t)),
        ...details,
      ]
    }
    default: return []
  }
}

/** Tokens a compaction changed; a single reported side stays visible rather than being dropped. */
export function compactionTokenText(row: Extract<TimelineRow, { kind: "compaction" }>): string | undefined {
  const before = row.beforeTokens === undefined ? undefined : formatTokens(row.beforeTokens)
  const after = row.afterTokens === undefined ? undefined : formatTokens(row.afterTokens)
  if (before !== undefined && after !== undefined) return `${before} → ${after}`
  return before ?? (after === undefined ? undefined : `→ ${after}`)
}

/** The compaction divider's label, matching the text its `data-find` span shows. */
export function compactionLabel(row: Extract<TimelineRow, { kind: "compaction" }>, t: Translate): string {
  if (row.state === "running") return t("timeline.compaction.running")
  if (row.state === "completed") {
    return row.beforeTokens !== undefined && row.afterTokens !== undefined
      ? t("timeline.compaction.completedTokens", { before: formatTokens(row.beforeTokens), after: formatTokens(row.afterTokens) })
      : t("timeline.compaction.completed")
  }
  if (row.state === "skipped") return t("timeline.compaction.skipped", { reason: row.reason ?? "" })
  if (row.state === "failed") return row.error === undefined || row.error === "" ? t("timeline.compaction.failed") : t("timeline.compaction.failedReason", { error: row.error })
  return t("timeline.compaction.cancelled")
}

/** The Intelligence Boost audit divider's label, matching the text its `data-find` span shows. */
export function intelligenceAuditLabel(row: Extract<TimelineRow, { kind: "intelligence-audit" }>, t: Translate): string {
  const count = row.items.length
  if (row.stage === "verification-gate") {
    return count > 0
      ? t("timeline.audit.gateCount", { count })
      : t("timeline.audit.gate")
  }
  if (row.stage === "escalation-rescue") {
    return t("timeline.audit.escalation")
  }
  return count > 0
    ? t("timeline.audit.criticCount", { count })
    : t("timeline.audit.critic")
}

/**
 * Text folded for a search that ignores case, one character for one, so an offset in it is an
 * offset in the text: a letter whose lower case is longer stays as it is.
 */
export function foldCase(text: string): string {
  const lower = text.toLowerCase()
  if (lower.length === text.length) return lower
  let folded = ""
  for (const character of text) {
    const small = character.toLowerCase()
    folded += small.length === character.length ? small : character
  }
  return folded
}

/** Where `needle` occurs in `haystack`, without overlaps. */
function compileFindRegex(query: string, matchCase: boolean): RegExp | null {
  try {
    return new RegExp(query, matchCase ? "g" : "gi")
  } catch {
    return null
  }
}

function forEachMatchSpan(
  text: string,
  query: string,
  matchCase: boolean,
  useRegex: boolean,
  visit: (span: { start: number; end: number }) => boolean,
): void {
  if (!useRegex) {
    const needle = matchCase ? query : foldCase(query)
    if (needle === "") return
    const haystack = matchCase ? text : foldCase(text)
    for (let at = haystack.indexOf(needle); at !== -1; at = haystack.indexOf(needle, at + needle.length)) {
      if (!visit({ start: at, end: at + needle.length })) return
    }
    return
  }
  const regex = compileFindRegex(query, matchCase)
  if (regex === null) return
  for (;;) {
    const match = regex.exec(text)
    if (match === null) break
    if (match[0].length === 0) {
      regex.lastIndex += 1
      if (regex.lastIndex > text.length) break
      continue
    }
    if (!visit({ start: match.index, end: match.index + match[0].length })) return
  }
}

/** The matches of `query` in the rows' parts, top to bottom; past `limit`, `capped`. */
export function findMatches(
  rows: readonly (readonly FindPart[])[],
  keys: readonly string[],
  query: string,
  matchCase: boolean,
  limit = FIND_LIMIT,
  useRegex = false,
): { matches: FindMatch[]; capped: boolean; invalid: boolean } {
  const matches: FindMatch[] = []
  if (query.trim() === "") return { matches, capped: false, invalid: false }
  if (useRegex && compileFindRegex(query, matchCase) === null) return { matches, capped: false, invalid: true }
  let capped = false
  for (let row = 0; row < rows.length && !capped; row++) {
    const ordinals = new Map<string, number>()
    for (const part of rows[row]!) {
      forEachMatchSpan(part.text, query, matchCase, useRegex, () => {
        const ordinal = ordinals.get(part.scope) ?? 0
        ordinals.set(part.scope, ordinal + 1)
        if (matches.length === limit) {
          capped = true
          return false
        }
        matches.push({ row, key: keys[row] ?? String(row), scope: part.scope, opens: part.opens, ordinal })
        return true
      })
      if (capped) break
    }
  }
  return { matches, capped, invalid: false }
}

/** Elements whose text is not read as the row's words: icons' text, controls and screen-reader labels. */
const SKIPPED = "[aria-hidden='true'], button, .sr-only, svg, style, script"
/** Elements that set their text apart from what comes before, as the page reads it. */
const BLOCKS = "p, div, li, pre, td, th, h1, h2, h3, h4, h5, h6, blockquote, dt, dd, tr, summary, figcaption"

/** The text nodes of `root` the find reads, each with where it starts in their joined text. */
function readText(root: Element): { text: string; nodes: { node: Text; start: number }[] } {
  const nodes: { node: Text; start: number }[] = []
  let text = ""
  let lastBlock: Element | null | undefined
  const walker = root.ownerDocument.createTreeWalker(root, NodeFilter.SHOW_TEXT, {
    acceptNode(node) {
      for (let element = node.parentElement; element !== null && element !== root; element = element.parentElement) {
        if (element.matches(SKIPPED)) return NodeFilter.FILTER_REJECT
      }
      return (node as Text).data === "" ? NodeFilter.FILTER_SKIP : NodeFilter.FILTER_ACCEPT
    },
  })
  for (let node = walker.nextNode(); node !== null; node = walker.nextNode()) {
    const textNode = node as Text
    const block = textNode.parentElement?.closest(BLOCKS) ?? null
    if (lastBlock !== undefined && block !== lastBlock) text += "\n"
    lastBlock = block
    nodes.push({ node: textNode, start: text.length })
    text += textNode.data
  }
  return { text, nodes }
}

/** The node holding offset `at` of the joined text; `end` takes a node that ends there over the next one. */
function locate(nodes: readonly { node: Text; start: number }[], at: number, end: boolean): { node: Text; offset: number } | undefined {
  let low = 0
  let high = nodes.length - 1
  while (low < high) {
    const middle = (low + high + 1) >> 1
    if (end ? nodes[middle]!.start < at : nodes[middle]!.start <= at) low = middle
    else high = middle - 1
  }
  const found = nodes[low]
  if (found === undefined) return undefined
  const offset = at - found.start
  // A match ending on the synthetic newline between blocks ends where the next node begins.
  if (end && offset === found.node.data.length + 1) {
    const next = nodes[low + 1]
    if (next !== undefined && next.start === at) return { node: next.node, offset: 0 }
  }
  return offset < 0 || offset > found.node.data.length ? undefined : { node: found.node, offset }
}

/** Ranges over each match of `query` in the text of `roots`, in page order. */
export function findTextRanges(roots: Iterable<Element>, query: string, matchCase: boolean, useRegex = false, limit = FIND_LIMIT): Range[] {
  const ranges: Range[] = []
  if (limit <= 0 || query.trim() === "") return ranges
  if (useRegex && compileFindRegex(query, matchCase) === null) return ranges
  const maxInspected = Number.isFinite(limit) ? Math.max(limit * 16, 100_000) : Number.POSITIVE_INFINITY
  let inspected = 0
  for (const root of roots) {
    if (ranges.length >= limit || inspected >= maxInspected) break
    const { text, nodes } = readText(root)
    forEachMatchSpan(text, query, matchCase, useRegex, (span) => {
      if (++inspected > maxInspected) return false
      const start = locate(nodes, span.start, false)
      const end = locate(nodes, span.end, true)
      if (start === undefined || end === undefined) return true
      const range = root.ownerDocument.createRange()
      range.setStart(start.node, start.offset)
      range.setEnd(end.node, end.offset)
      ranges.push(range)
      return ranges.length < limit
    })
  }
  return ranges
}

/** The elements of `scope` the find reads: those marked `data-find`, the scope itself included. */
export function findRoots(scope: Element): Element[] {
  return [...(scope.matches("[data-find]") ? [scope] : []), ...scope.querySelectorAll("[data-find]")]
}

function scrollable(element: Element, axis: "x" | "y"): boolean {
  const style = getComputedStyle(element)
  const overflow = axis === "y" ? style.overflowY : style.overflowX
  if (overflow !== "auto" && overflow !== "scroll") return false
  return axis === "y" ? element.scrollHeight > element.clientHeight + 1 : element.scrollWidth > element.clientWidth + 1
}

/**
 * Brings a match into view: the panels it scrolls inside first, then the transcript, which moves
 * only when the match lies outside its middle, past `topInset` (the find bar) and a margin.
 */
export function revealRange(range: Range, viewport: HTMLElement, topInset: number): void {
  for (let element = range.startContainer.parentElement; element !== null && element !== viewport; element = element.parentElement) {
    if (!viewport.contains(element)) return
    const rect = range.getBoundingClientRect()
    const box = element.getBoundingClientRect()
    if (scrollable(element, "y") && (rect.top < box.top || rect.bottom > box.bottom)) element.scrollTop += rect.top + rect.height / 2 - (box.top + element.clientHeight / 2)
    if (scrollable(element, "x") && (rect.left < box.left || rect.right > box.right)) element.scrollLeft += rect.left - box.left - element.clientWidth / 3
  }
  const rect = range.getBoundingClientRect()
  const box = viewport.getBoundingClientRect()
  const margin = 48
  if (rect.top >= box.top + topInset + margin && rect.bottom <= box.bottom - margin) return
  viewport.scrollTop += rect.top + rect.height / 2 - (box.top + box.height / 2)
}

const ALL = "lacus-find"
const CURRENT = "lacus-find-current"
/** Each transcript's painted matches: a split view finds in two at once, and the page has one registry. */
const painted = new Map<symbol, { all: Range[]; current?: Range }>()

function supported(): boolean {
  return typeof CSS !== "undefined" && "highlights" in CSS && typeof Highlight === "function"
}

function flush(): void {
  if (!supported()) return
  const all = [...painted.values()].flatMap((entry) => entry.all)
  const current = [...painted.values()].flatMap((entry) => entry.current === undefined ? [] : [entry.current])
  if (all.length > 0) CSS.highlights.set(ALL, new Highlight(...all))
  else CSS.highlights.delete(ALL)
  if (current.length > 0) {
    const highlight = new Highlight(...current)
    highlight.priority = 1
    CSS.highlights.set(CURRENT, highlight)
  } else {
    CSS.highlights.delete(CURRENT)
  }
}

/** Paints one transcript's matches, the current one apart. */
export function paintMatches(owner: symbol, all: Range[], current: Range | undefined): void {
  painted.set(owner, current === undefined ? { all } : { all, current })
  flush()
}

export function clearMatches(owner: symbol): void {
  if (painted.delete(owner)) flush()
}
