/**
 * The chat page's grouping of timeline rows: consecutive reasoning and tool
 * rows read as one unified work sequence ("Thought for 12s · 3 reads, 1 command")
 * that streams live while active and folds cleanly once finished; messages
 * stand on their own. The thinking view keeps each thought at top level so
 * thoughts read in full while tools fold; the verbose view gives every item a
 * row of its own. A `mark_chapter` call is no work item: it ends the group and
 * stands as the chapter it marks.
 */
import type { ReviewMark, TimelineRow } from "../../../projection"
import type { ToolResult } from "../../../rpc/protocol"
import type { TranscriptView } from "../../../stores/preferences"
import type { InjectionKey, Ref } from "vue"
import { diffLines, isPaneLabel, isSessionsLabel, resolveToolDisplay } from "./tool-display"

/** The transcript view the timeline shows, for controls that depend on it. */
export const TRANSCRIPT_VIEW: InjectionKey<Readonly<Ref<TranscriptView>>> = Symbol("transcript-view")

/** What a work group's summary counts a tool call as. */
export type ToolCategory = "read" | "edit" | "command" | "search" | "web_search" | "web_fetch" | "terminal" | "history" | "pane" | "loop" | "delegate" | "question" | "unknown"

export type WorkItem =
  /** `startedAt` is when the request began; `durationMs` is how long the written thought took from it. */
  | { id: string; kind: "thinking"; content: string; running: boolean; startedAt?: number; durationMs?: number }
  | {
    id: string
    kind: "tool"
    callId: string
    name: string
    category: ToolCategory
    /** The collapsed row's inline summary: command, pattern, URL or file name. */
    primary?: string
    status: "running" | "complete" | "error"
    input: Record<string, unknown>
    result?: ToolResult
    review?: ReviewMark
    /** When the call opened, and how long it took once its result came. */
    startedAt?: number
    durationMs?: number
  }

/** A chapter a `mark_chapter` call marked, drawn as a divider; `sequence` is the call's `step/tool-use`. */
export type ChapterRow = { key: string; kind: "chapter"; title: string; summary?: string; sequence?: number }

export type DisplayRow =
  | { key: string; kind: "work"; items: WorkItem[] }
  | ChapterRow
  | { key: string; kind: "row"; row: Exclude<TimelineRow, { kind: "thinking" | "tool" }> }

/** The tool whose calls mark chapters. */
export const CHAPTER_TOOL = "mark_chapter"

/** The chapter a tool call marks: none for another tool, for a call the tool refused, or for one without a title. */
export function chapterOf(row: Extract<TimelineRow, { kind: "tool" }>): ChapterRow | undefined {
  if (row.name !== CHAPTER_TOOL || row.result?.isError === true) return undefined
  const title = oneLine(row.input.title)
  if (title === "") return undefined
  const summary = oneLine(row.input.summary)
  return { key: row.key, kind: "chapter", title, ...(summary === "" ? {} : { summary }), ...(row.sequence === undefined ? {} : { sequence: row.sequence }) }
}

function oneLine(value: unknown): string {
  return typeof value === "string" ? value.replace(/\s+/g, " ").trim() : ""
}

const workItemCache = new WeakMap<TimelineRow, WorkItem>()
const editStatsCache = new WeakMap<WorkItem, { added: number; removed: number } | null>()

function toThinkingItem(row: Extract<TimelineRow, { kind: "thinking" }>): WorkItem {
  const cached = workItemCache.get(row)
  if (cached !== undefined) return cached
  const item: WorkItem = {
    id: row.key,
    kind: "thinking",
    content: row.text,
    running: row.streaming,
    ...(row.startedAt === undefined ? {} : { startedAt: row.startedAt }),
    ...(row.elapsedMs === undefined ? {} : { durationMs: row.elapsedMs }),
  }
  workItemCache.set(row, item)
  return item
}

function toToolItem(row: Extract<TimelineRow, { kind: "tool" }>): WorkItem {
  const cached = workItemCache.get(row)
  if (cached !== undefined) return cached
  const category = toolCategory(row.name, row.input)
  const primary = toolPrimary(category, row.input, row.result)
  const item: WorkItem = {
    id: row.key,
    kind: "tool",
    callId: row.callId,
    name: row.name,
    category,
    ...(primary === undefined ? {} : { primary }),
    status: row.pending ? "running" : row.result?.isError === true ? "error" : "complete",
    input: row.input,
    ...(row.result === undefined ? {} : { result: row.result }),
    ...(row.review === undefined ? {} : { review: row.review }),
    ...(row.startedAt === undefined ? {} : { startedAt: row.startedAt }),
    ...(row.durationMs === undefined ? {} : { durationMs: row.durationMs }),
  }
  workItemCache.set(row, item)
  return item
}

export function groupRows(rows: readonly TimelineRow[], view: TranscriptView = "normal"): DisplayRow[] {
  const display: DisplayRow[] = []
  let work: WorkItem[] = []
  const flush = (): void => {
    if (work.length > 0) display.push({ key: `work-${work[0]!.id}`, kind: "work", items: work })
    work = []
  }
  for (const row of rows) {
    if (view === "verbose") flush()
    if (row.kind === "thinking") {
      if (row.text === "" && !row.streaming) continue
      if (view === "thinking") flush()
      work.push(toThinkingItem(row))
      if (view === "thinking") flush()
    } else if (row.kind === "tool") {
      const chapter = chapterOf(row)
      if (chapter !== undefined) {
        flush()
        display.push(chapter)
        continue
      }
      work.push(toToolItem(row))
    } else if (row.kind === "assistant" && row.text === "" && !row.streaming) {
      continue
    } else {
      flush()
      display.push({ key: row.key, kind: "row", row })
    }
  }
  flush()
  return display
}

const PREVIEW_CHARS = 160
const SUMMARY_CHARS = 110
/** What a thought under way keeps of its end on screen: a few lines' worth. */
const TAIL_CHARS = 600
/** Bounded scan slice for streaming thought headings/summaries so 60Hz updates stay O(1). */
const THOUGHT_SCAN_WINDOW = 4096
const TERMINAL_ID = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i

/** A thought's Markdown as plain words, for the folded views of it; opened, it renders as Markdown. */
export function thoughtPlain(content: string): string {
  return content
    .replace(/^\s*(```|~~~)[^\n]*$/gm, "")
    .replace(/^\s{0,3}#{1,6}\s+/gm, "")
    .replace(/^\s{0,3}>\s?/gm, "")
    .replace(/^(\s*)[-*+]\s+/gm, "$1· ")
    .replace(/!?\[([^\]]*)\]\([^)]*\)/g, "$1")
    .replace(/\*\*|`/g, "")
    .replace(/\n{3,}/g, "\n\n")
    .trim()
}

/** The first thing a thought says, as one line: its folded row's preview. */
export function thoughtLine(content: string): string {
  const sample = content.length > THOUGHT_SCAN_WINDOW ? content.slice(0, THOUGHT_SCAN_WINDOW) : content
  const line = thoughtPlain(sample).split("\n").map((part) => part.trim()).find((part) => part !== "")
    ?? (sample === content ? "" : thoughtPlain(content).split("\n").map((part) => part.trim()).find((part) => part !== "") ?? "")
  return line.length <= PREVIEW_CHARS ? line : `${line.slice(0, PREVIEW_CHARS - 1)}…`
}

function extractHeadingFromLine(rawLine: string): string | undefined {
  const trimmed = rawLine.trim()
  if (trimmed === "") return undefined
  const headingMatch = /^#{1,6}\s+(.+)$/.exec(trimmed)
  const boldMatch = headingMatch === null ? /^\*\*([^*\n]{2,90})\*\*[:：]?$/.exec(trimmed) : null
  const raw = headingMatch?.[1] ?? boldMatch?.[1]
  if (raw === undefined) return undefined
  const clean = raw
    .replace(/!?\[([^\]]*)\]\([^)]*\)/g, "$1")
    .replace(/[*_`~]/g, "")
    .replace(/\s+/g, " ")
    .trim()
  return clean === "" ? undefined : clean
}

function scanThoughtHeadingFirst(text: string): string {
  let inFence = false
  let pos = 0
  while (pos <= text.length) {
    const nl = text.indexOf("\n", pos)
    const end = nl === -1 ? text.length : nl
    const line = text.slice(pos, end)
    const trimmed = line.trim()
    if (/^(```|~~~)/.test(trimmed)) {
      inFence = !inFence
    } else if (!inFence) {
      const hit = extractHeadingFromLine(trimmed)
      if (hit !== undefined) return clipSummary(hit)
    }
    if (nl === -1) break
    pos = nl + 1
  }
  return ""
}

type ThoughtHeadingScanCache = {
  /** Exact input string of the most recent query (for O(1) duplicate hits per frame). */
  lastContent: string
  lastResult: string
  /** Committed complete-line prefix (`text.slice(0, committedLen)` ends with `\n` or is empty). */
  committedPrefix: string
  committedLen: number
  committedInFence: boolean
  committedHeading: string
}

const HEADING_CACHE_LIMIT = 8
const headingCache: ThoughtHeadingScanCache[] = []

function scanThoughtHeadingLastIncremental(content: string): string {
  for (let i = headingCache.length - 1; i >= 0; i--) {
    const entry = headingCache[i]!
    if (entry.lastContent === content) {
      if (i !== headingCache.length - 1) {
        headingCache.splice(i, 1)
        headingCache.push(entry)
      }
      return entry.lastResult
    }
  }

  let matchedIndex = -1
  for (let i = headingCache.length - 1; i >= 0; i--) {
    const entry = headingCache[i]!
    if (
      entry.committedLen > 0
      && content.length >= entry.committedLen
      && content.startsWith(entry.committedPrefix)
    ) {
      matchedIndex = i
      break
    }
  }

  let pos = 0
  let inFence = false
  let committedHeading = ""
  if (matchedIndex >= 0) {
    const entry = headingCache[matchedIndex]!
    pos = entry.committedLen
    inFence = entry.committedInFence
    committedHeading = entry.committedHeading
  }

  let committedLen = pos
  let committedInFence = inFence
  let tailHeading = committedHeading

  while (pos <= content.length) {
    const nl = content.indexOf("\n", pos)
    const isCompleteLine = nl !== -1
    const end = isCompleteLine ? nl : content.length
    const line = content.slice(pos, end)
    const trimmed = line.trim()
    if (/^(```|~~~)/.test(trimmed)) {
      inFence = !inFence
    } else if (!inFence) {
      const hit = extractHeadingFromLine(trimmed)
      if (hit !== undefined) tailHeading = hit
    }
    if (isCompleteLine) {
      committedLen = nl + 1
      committedInFence = inFence
      committedHeading = tailHeading
      pos = nl + 1
    } else {
      break
    }
  }

  const lastResult = tailHeading === "" ? "" : clipSummary(tailHeading)
  const nextEntry: ThoughtHeadingScanCache = {
    lastContent: content,
    lastResult,
    committedPrefix: committedLen > 0 ? content.slice(0, committedLen) : "",
    committedLen,
    committedInFence,
    committedHeading,
  }
  if (matchedIndex >= 0) {
    headingCache.splice(matchedIndex, 1)
  } else if (headingCache.length >= HEADING_CACHE_LIMIT) {
    headingCache.shift()
  }
  headingCache.push(nextEntry)
  return lastResult
}

/** A Markdown heading or standalone bold section title inside a thought, first or latest. */
export function thoughtHeading(content: string, position: "first" | "last" = "last"): string {
  if (position === "last") {
    return scanThoughtHeadingLastIncremental(content)
  }
  if (content.length > THOUGHT_SCAN_WINDOW) {
    const end = content.lastIndexOf("\n", THOUGHT_SCAN_WINDOW)
    const head = end > 0 ? content.slice(0, end) : content.slice(0, THOUGHT_SCAN_WINDOW)
    const hit = scanThoughtHeadingFirst(head)
    if (hit !== "") return hit
  }
  return scanThoughtHeadingFirst(content)
}

function summaryLines(text: string): string[] {
  return thoughtPlain(text)
    .split("\n")
    .map((part) => part.replace(/^·\s*/, "").replace(/\s+/g, " ").trim())
    .filter((part) => part !== "")
}

/** A scannable one-line synopsis of a thought: latest topic while streaming, opening summary once finished. */
export function thoughtSummary(content: string, running = false): string {
  const heading = thoughtHeading(content, running ? "last" : "first")
  if (heading !== "") return heading
  const slice = content.length <= THOUGHT_SCAN_WINDOW
    ? content
    : running
      ? content.slice(-THOUGHT_SCAN_WINDOW)
      : content.slice(0, THOUGHT_SCAN_WINDOW)
  let lines = summaryLines(slice)
  if (lines.length === 0 && slice !== content) lines = summaryLines(content)
  if (lines.length === 0) return ""
  if (running) {
    const latest = [...lines].reverse().find((line) => line.length >= 4) ?? lines[lines.length - 1]!
    return clipSummary(latest)
  }
  return clipSummary(lines[0]!)
}

function clipSummary(text: string): string {
  return text.length <= SUMMARY_CHARS ? text : `${text.slice(0, SUMMARY_CHARS - 1).trimEnd()}…`
}

/** The end of a thought under way, as plain words: the lines it has just written, blank lines dropped. */
export function thoughtTail(content: string): string {
  const sample = content.length > TAIL_CHARS * 4 ? content.slice(-(TAIL_CHARS * 4)) : content
  const plain = thoughtPlain(sample).replace(/\n\s*\n/g, "\n")
  if (plain.length <= TAIL_CHARS) return plain
  const tail = plain.slice(-TAIL_CHARS)
  const start = tail.search(/\s/)
  return start < 0 ? tail : tail.slice(start + 1)
}

/** An edit's or a write's `+N −N` line counts, from its diff or, for a new file, its lines. */
export function editStats(item: WorkItem): { added: number; removed: number } | undefined {
  if (item.kind !== "tool") return undefined
  const cached = editStatsCache.get(item)
  if (cached !== undefined) return cached ?? undefined
  const { labelKey } = resolveToolDisplay(item.name, item.input)
  const isEdit = labelKey === "tool.edit"
  const isWrite = labelKey === "tool.write"
  if (!isEdit && !isWrite) {
    editStatsCache.set(item, null)
    return undefined
  }
  const lines = isEdit || item.result?.diff !== undefined ? diffLines(item.input, item.result?.diff) : []
  let result: { added: number; removed: number } | undefined
  if (lines.length > 0) result = { added: lines.filter((line) => line.sign === "+").length, removed: lines.filter((line) => line.sign === "-").length }
  else {
    const content = isWrite && typeof item.input.content === "string" ? item.input.content : ""
    result = content === "" ? undefined : { added: content.replace(/\n$/, "").split("\n").length, removed: 0 }
  }
  editStatsCache.set(item, result ?? null)
  return result
}

/** A group's line counts over its edits and writes that went through. */
export function editTotals(items: readonly WorkItem[]): { added: number; removed: number } | undefined {
  let found = false
  let added = 0
  let removed = 0
  for (const item of items) {
    if (item.kind !== "tool" || item.status === "error") continue
    const stats = editStats(item)
    if (stats === undefined) continue
    found = true
    added += stats.added
    removed += stats.removed
  }
  return found ? { added, removed } : undefined
}

/**
 * How long a group's thoughts took: the written ones, and the one under way up to `now`.
 * `timed` is false where no thought carries a time.
 */
export function thinkingTime(items: readonly WorkItem[], now: number): { count: number; running: boolean; timed: boolean; ms: number } {
  let count = 0
  let running = false
  let timed = false
  let ms = 0
  for (const item of items) {
    if (item.kind !== "thinking") continue
    count++
    const elapsed = item.running ? (item.startedAt === undefined ? undefined : Math.max(0, now - item.startedAt)) : item.durationMs
    running ||= item.running
    if (elapsed === undefined) continue
    timed = true
    ms += elapsed
  }
  return { count, running, timed, ms }
}

function toolCategory(name: string, input: Record<string, unknown>): ToolCategory {
  if (name.trim().toLowerCase() === "agent") return "delegate"
  const { renderer, labelKey } = resolveToolDisplay(name, input)
  switch (renderer) {
    case "command": return "command"
    case "search": return "search"
    case "file": return labelKey === "tool.read" ? "read" : "edit"
    case "web": return labelKey === "tool.webSearch" ? "web_search" : "web_fetch"
    case "question": return "question"
    case "generic": return TERMINAL_LABELS.includes(labelKey) ? "terminal"
      : isSessionsLabel(labelKey) ? "history"
        : isPaneLabel(labelKey) ? "pane"
          : labelKey === "tool.loopWake" || labelKey === "tool.loopStop" ? "loop" : "unknown"
  }
}

/** The labels of the calls that read, stop or close the Session's terminals. */
const TERMINAL_LABELS: readonly string[] = ["tool.terminalRead", "tool.terminalList", "tool.terminalStop", "tool.terminalClose"]

function toolPrimary(category: ToolCategory, input: Record<string, unknown>, result?: ToolResult): string | undefined {
  const paths = readPaths(input)
  if (category === "read" && paths.length > 0) {
    const range = readRange(input)
    return clip(paths.map((path) => `${compactPath(path)}${range}`).join(", "))
  }
  if (category === "question") {
    const first = Array.isArray(input.questions) ? input.questions[0] as Record<string, unknown> | undefined : undefined
    return typeof first?.question === "string" && first.question.trim() !== "" ? clip(first.question.trim()) : undefined
  }
  // A terminal named by its title reads as that title; an id says nothing to the reader, so a
  // terminal `terminal_run` stopped or closed by its id reads as the title its result gives.
  if (category === "terminal" || (category === "pane" && input.pane === "terminal")) {
    const named = typeof input.terminal === "string" ? input.terminal.trim() : ""
    if (named !== "" && !TERMINAL_ID.test(named)) return clip(named)
    const title = result?.terminal?.title.trim() ?? ""
    return title === "" ? undefined : clip(title)
  }
  // A loop's pacing reads as the reason the model gave, else the wait it chose.
  if (category === "loop") {
    const reason = typeof input.reason === "string" ? input.reason.trim() : ""
    if (reason !== "") return clip(reason)
    return typeof input.delaySeconds === "number" && input.stop !== true ? `${Math.round(input.delaySeconds)}s` : undefined
  }
  // A pane reads as what it opens at: a file and its line, or a page.
  if (category === "pane") {
    const path = typeof input.path === "string" ? input.path.trim() : ""
    const url = typeof input.url === "string" ? input.url.trim() : ""
    const line = typeof input.line === "number" ? `:${input.line}` : ""
    return path !== "" ? clip(`${fileName(path)}${line}`) : url !== "" ? clip(url) : undefined
  }
  // Past session lookup: show the search query, target session id (plus message anchor), or folder.
  if (category === "history") {
    const query = typeof input.query === "string" ? input.query.trim() : ""
    if (query !== "") return clip(query)
    const session = typeof input.session === "string" ? input.session.trim() : ""
    if (session !== "") {
      const shortSession = TERMINAL_ID.test(session) ? session.slice(0, 8) : session
      const around = typeof input.around === "number" && Number.isFinite(input.around) ? ` #${Math.floor(input.around)}` : ""
      return clip(`${shortSession}${around}`)
    }
    const folder = typeof input.folder === "string" ? input.folder.trim() : ""
    if (folder !== "") return clip(compactPath(folder))
    return undefined
  }
  // Web fetch / browser: strip scheme boilerplate from URLs so domain + path stay readable.
  if (category === "web_fetch") {
    const url = typeof input.url === "string" ? input.url.trim() : ""
    if (url !== "") return clip(compactUrl(url))
    const fallback = ["target", "selector", "action"]
      .map((key) => input[key])
      .find((candidate): candidate is string => typeof candidate === "string" && candidate.trim() !== "")
    return fallback === undefined ? undefined : clip(fallback.trim())
  }
  // Todo lists, plan tools, multimodal image tools, and other generic tools: surface concrete active target.
  if (category === "unknown") {
    if (Array.isArray(input.todos)) {
      const todos = input.todos.filter((entry): entry is Record<string, unknown> => typeof entry === "object" && entry !== null)
      const activeTodo = todos.find((entry) => entry.status === "in_progress") ?? todos[0]
      const content = typeof activeTodo?.content === "string" ? activeTodo.content.trim() : ""
      if (content !== "") return clip(content)
    }
    if (typeof input.plan === "string" && input.plan.trim() !== "") {
      const heading = input.plan.split("\n").map((line) => line.trim()).find((line) => line !== "")
      if (heading !== undefined) return clip(heading.replace(/^#+\s*/, ""))
    }
    if (Array.isArray(input.image_paths)) {
      const imgs = input.image_paths.filter((entry): entry is string => typeof entry === "string" && entry.trim() !== "")
      if (imgs.length > 0) return clip(imgs.map((img) => compactPath(img.trim())).join(", "))
    }
    if (typeof input.mode === "string" && input.mode.trim() !== "" && typeof input.image_path === "string" && input.image_path.trim() !== "") {
      return clip(`${input.mode.trim()} · ${compactPath(input.image_path.trim())}`)
    }
    if (paths.length > 0) return clip(paths.map((path) => compactPath(path)).join(", "))
    for (const key of ["image_path", "path", "output_path", "reason", "query", "url", "command", "title", "question", "prompt", "action", "mode", "name"] as const) {
      const candidate = input[key]
      if (typeof candidate !== "string" || candidate.trim() === "") continue
      const trimmed = candidate.trim()
      if (key === "path" || key === "image_path" || key === "output_path") return clip(compactPath(trimmed))
      if (key === "url") return clip(compactUrl(trimmed))
      return clip(trimmed.split("\n")[0]!.trim())
    }
    return undefined
  }
  if (category === "search" && typeof input.operation === "string") {
    const query = typeof input.query === "string" ? input.query.trim() : ""
    if (query !== "") return clip(query)
    const path = typeof input.path === "string" ? input.path.trim() : ""
    if (path !== "") {
      const line = typeof input.line === "number" && Number.isFinite(input.line) && input.line >= 1 ? `:${Math.floor(input.line)}` : ""
      return clip(`${compactPath(path)}${line}`)
    }
  }
  const keys = category === "command" ? ["command"]
    : category === "web_search" ? ["query"]
      : category === "search" ? ["pattern", "path"]
        : category === "delegate" ? ["prompt", "content", "action"]
          : ["path"]
  const value = keys.map((key) => input[key]).find((candidate): candidate is string => typeof candidate === "string" && candidate.trim() !== "")
  if (value === undefined) return undefined
  const editCount = category === "edit" && Array.isArray(input.edits) && input.edits.length > 1 ? ` (${input.edits.length})` : ""
  const shown = category === "read" ? `${compactPath(value)}${readRange(input)}`
    : category === "edit" ? `${compactPath(value)}${editCount}`
    : category === "delegate" ? value.split("\n")[0]!.trim()
      : value
  return clip(shown)
}

function compactUrl(url: string): string {
  return url.replace(/^https?:\/\/(?:www\.)?/i, "").replace(/\/$/, "") || url
}

/** The files a `read` call names in `paths`, which reads several at once. */
export function readPaths(input: Record<string, unknown>): string[] {
  return Array.isArray(input.paths) ? input.paths.filter((path): path is string => typeof path === "string" && path !== "") : []
}

function fileName(path: string): string {
  return path.replaceAll("\\", "/").split("/").at(-1) ?? path
}

/** A file's compact display path: its last two path parts when it lies in a directory. */
export function compactPath(path: string): string {
  const parts = path.replaceAll("\\", "/").split("/").filter((part) => part !== "" && part !== ".")
  if (parts.length <= 1) return parts[0] ?? path
  return `${parts[parts.length - 2]}/${parts[parts.length - 1]}`
}

/** Content lines of a `read` result: the tool numbers each line it returns, `N<TAB>text`. */
export function readResultLines(text: string): number {
  return text.split(/\r?\n/).filter((line) => /^\d+\t/.test(line)).length
}

/** Match count a `search` result's heading reports, or undefined when its text has no heading. */
export function searchResultMatches(text: string): number | undefined {
  const heading = text.split(/\r?\n/).map((line) => line.trim()).find((line) => line !== "") ?? ""
  const found = /^Matched (?:at least )?(\d+) (?:records|files)\b/.exec(heading)
  return found === null ? undefined : Number(found[1])
}

/** A read call's line range suffix, when it asked for an offset or limit. */
function readRange(input: Record<string, unknown>): string {
  const offset = typeof input.offset === "number" && Number.isFinite(input.offset) && input.offset >= 1 ? Math.floor(input.offset) : undefined
  const limit = typeof input.limit === "number" && Number.isFinite(input.limit) && input.limit >= 1 ? Math.floor(input.limit) : undefined
  if (offset === undefined && limit === undefined) return ""
  const start = offset ?? 1
  return limit === undefined ? `:${start}` : `:${start}-${start + limit - 1}`
}

function clip(text: string): string {
  return text.length <= 80 ? text : `${text.slice(0, 79)}…`
}
