/**
 * The markers of the timeline rail: one per user message, with the first reply
 * after it, so the rail can jump to a message and preview it, and one per
 * chapter the model marked, with its summary. The rail lists every message
 * and chapter of the main line: the loaded ones from the transcript, the
 * others from `session.prompts`, which load when the rail jumps to them. It
 * appears from two markers on.
 */
import type { SessionChapter, SessionPrompt, UsageTotals } from "./rpc/protocol"
import type { DisplayRow } from "./features/session/transcript/work"
import { fileChangeKind } from "./features/session/transcript/tool-display"
import { replyWords, type FindingsTranslate } from "./reply-words"
import { messageWords } from "./skill-references"

export const RAIL_MIN_MARKERS = 2
const PREVIEW_CHARS = 180

export type TimelineMarker = {
  key: string
  /** The message's `input/message` sequence, or the chapter's `step/tool-use`. */
  sequence: number
  /** The message's index in the display list the virtualizer scrolls. */
  index: number
  prompt: string
  reply?: string
  /** The turn had a failed tool call or an error notice. */
  hasError?: true
  /** Files the turn's `edit` and `write` calls changed. */
  editedFiles?: number
  /** Estimated cost of the turn's model calls, when its model has a price. */
  cost?: number
  /** How long the turn took, from its summary row. */
  durationMs?: number
  /** Files the turn's summary row reports changed. */
  fileCount?: number
  /** Intelligence Boost gate / critic audit blocks triggered during this turn. */
  auditCount?: number
  /** A chapter the model marked: `prompt` is its title and `reply` its summary. */
  chapter?: true
}

/** A rail marker; one without an index is a message not loaded yet. */
export type RailMarker = Omit<TimelineMarker, "index"> & { index?: number }

export function previewText(text: string): string {
  return text.replace(/\s+/g, " ").trim().slice(0, PREVIEW_CHARS)
}

export function timelineMarkers(
  display: readonly DisplayRow[],
  t: FindingsTranslate,
  turnCost?: (usage: UsageTotals) => number | undefined,
): TimelineMarker[] {
  const markers: TimelineMarker[] = []
  /** The latest message's marker: the first reply after it previews with it, a chapter between them or not. */
  let message: TimelineMarker | undefined
  let edited = new Set<string>()
  display.forEach((entry, index) => {
    if (entry.kind === "chapter") {
      if (entry.sequence !== undefined) markers.push({ key: entry.key, sequence: entry.sequence, index, ...chapterText(entry.title, entry.summary) })
      return
    }
    if (entry.kind === "work") {
      if (message === undefined) return
      for (const item of entry.items) {
        if (item.kind !== "tool") continue
        if (item.status === "error") { message.hasError = true; continue }
        if (item.status !== "complete") continue
        if (fileChangeKind(item.name) === undefined) continue
        for (const path of editedPaths(item.input)) edited.add(path)
      }
      if (edited.size > 0) message.editedFiles = edited.size
      return
    }
    if (entry.kind !== "row") return
    const row = entry.row
    if (row.kind === "user") {
      message = { key: entry.key, sequence: row.sequence, index, prompt: previewText(messageWords(row.text, row.skills)) }
      edited = new Set()
      markers.push(message)
      return
    }
    if (row.kind === "error") {
      if (message !== undefined) message.hasError = true
      return
    }
    if (row.kind === "intelligence-audit") {
      if (message !== undefined) message.auditCount = (message.auditCount ?? 0) + 1
      return
    }
    if (row.kind === "turn-summary") {
      if (message !== undefined) {
        if (row.outcome === "failed") message.hasError = true
        if (row.files > 0) message.fileCount = row.files
        if (row.durationMs !== undefined) message.durationMs = row.durationMs
        if (row.usage !== undefined && turnCost !== undefined) {
          const cost = turnCost(row.usage)
          if (cost !== undefined && Number.isFinite(cost)) message.cost = cost
        }
      }
      return
    }
    if (row.kind === "assistant" && message !== undefined && message.reply === undefined && row.text.trim() !== "") message.reply = previewText(replyWords(row.text, t))
  })
  return markers
}

/** The paths an edit or write call names, including a patch's file headers. */
function editedPaths(input: Record<string, unknown>): string[] {
  const paths: string[] = []
  for (const key of ["path", "file_path", "filePath"]) {
    const value = input[key]
    if (typeof value === "string" && value.trim() !== "") paths.push(value)
  }
  if (Array.isArray(input.paths)) {
    for (const value of input.paths) if (typeof value === "string" && value.trim() !== "") paths.push(value)
  }
  if (paths.length === 0) {
    const patch = typeof input.patch === "string" ? input.patch : typeof input.input === "string" ? input.input : undefined
    if (patch !== undefined) {
      for (const match of patch.matchAll(/^\*\*\* (?:Add|Update|Delete) File:\s*(.+?)\s*$/gm)) {
        const path = match[1]?.trim()
        if (path !== undefined && path !== "") paths.push(path)
      }
    }
  }
  return paths
}

/** What a chapter's marker shows: its title and its summary. */
function chapterText(title: string, summary: string | undefined): Pick<TimelineMarker, "prompt" | "reply" | "chapter"> {
  return { prompt: previewText(title), ...(summary === undefined ? {} : { reply: previewText(summary) }), chapter: true }
}

/** The listed messages and chapters and the loaded markers joined by sequence, oldest first; a loaded marker wins. */
export function railMarkers(loaded: readonly TimelineMarker[], listed: readonly SessionPrompt[], chapters: readonly SessionChapter[] = []): RailMarker[] {
  const markers = new Map<number, RailMarker>()
  for (const prompt of listed) markers.set(prompt.sequence, { key: `user-${prompt.sequence}`, sequence: prompt.sequence, prompt: previewText(prompt.preview) })
  for (const chapter of chapters) markers.set(chapter.sequence, { key: `chapter-${chapter.sequence}`, sequence: chapter.sequence, ...chapterText(chapter.title, chapter.summary) })
  for (const marker of loaded) markers.set(marker.sequence, marker)
  return [...markers.values()].sort((left, right) => left.sequence - right.sequence)
}
