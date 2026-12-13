/**
 * The markers of the timeline rail: one per user message, with the first reply
 * after it, so the rail can jump to a message and preview it. The rail lists
 * every message the main line took: the loaded ones from the transcript, the
 * others from `session.prompts`, which load when the rail jumps to them. It
 * appears from two messages on.
 */
import type { SessionPrompt } from "./rpc/protocol"
import type { DisplayRow } from "./features/session/transcript/work"
import { withoutChoices } from "./quick-replies"
import { messageWords } from "./skill-references"

export const RAIL_MIN_MARKERS = 2
const PREVIEW_CHARS = 180

export type TimelineMarker = {
  key: string
  /** The message's `input/message` sequence. */
  sequence: number
  /** The message's index in the display list the virtualizer scrolls. */
  index: number
  prompt: string
  reply?: string
}

/** A rail marker; one without an index is a message not loaded yet. */
export type RailMarker = Omit<TimelineMarker, "index"> & { index?: number }

export function previewText(text: string): string {
  return text.replace(/\s+/g, " ").trim().slice(0, PREVIEW_CHARS)
}

export function timelineMarkers(display: readonly DisplayRow[]): TimelineMarker[] {
  const markers: TimelineMarker[] = []
  display.forEach((entry, index) => {
    if (entry.kind !== "row") return
    const row = entry.row
    if (row.kind === "user") {
      markers.push({ key: entry.key, sequence: row.sequence, index, prompt: previewText(messageWords(row.text, row.skills)) })
      return
    }
    const last = markers.at(-1)
    if (row.kind === "assistant" && last !== undefined && last.reply === undefined && row.text.trim() !== "") last.reply = previewText(withoutChoices(row.text))
  })
  return markers
}

/** The listed messages and the loaded markers joined by sequence, oldest first; a loaded marker wins. */
export function railMarkers(loaded: readonly TimelineMarker[], listed: readonly SessionPrompt[]): RailMarker[] {
  const markers = new Map<number, RailMarker>()
  for (const prompt of listed) markers.set(prompt.sequence, { key: `user-${prompt.sequence}`, sequence: prompt.sequence, prompt: previewText(prompt.preview) })
  for (const marker of loaded) markers.set(marker.sequence, marker)
  return [...markers.values()].sort((left, right) => left.sequence - right.sequence)
}
