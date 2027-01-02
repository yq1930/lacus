import type { TimelineRow } from "../../projection"
import { withoutChoices } from "../../quick-replies"
import { withFindingsListed, type FindingLabels } from "../../review-findings"
import { chapterOf } from "./transcript/work"

/** The words the export writes around the transcript, in the reader's language. */
export type ExportLabels = { user: string; assistant: string; tool: string; error: string; findings: FindingLabels; thinking?: string; auditGate?: string; auditCritic?: string }
export type TranscriptFormat = "markdown" | "dialogue" | "json"
export type TranscriptMarkdownOptions = { includeTools?: boolean; includeThinking?: boolean; includeTimestamps?: boolean; format?: TranscriptFormat; mask?: (text: string) => string }

function maskStringWithKey(key: string | undefined, value: string, clean: (text: string) => string): string {
  const direct = clean(value)
  if (direct !== value || key === undefined || value === "" || /[\r\n"]/.test(value)) return direct
  const prefix = `${key}="`
  const probe = `${prefix}${value}"`
  const masked = clean(probe)
  if (masked !== probe && masked.startsWith(prefix) && masked.endsWith('"')) {
    return masked.slice(prefix.length, -1)
  }
  return direct
}

function maskValue(value: unknown, clean: (text: string) => string, seen = new WeakSet<object>(), key?: string): unknown {
  if (typeof value === "string") return maskStringWithKey(key, value, clean)
  if (value === null || typeof value !== "object") return value
  if (seen.has(value)) return "[Circular]"
  seen.add(value)
  try {
    if (Array.isArray(value)) return value.map((item) => maskValue(item, clean, seen))
    const out: Record<string, unknown> = {}
    for (const [entryKey, item] of Object.entries(value as Record<string, unknown>)) {
      out[entryKey] = maskValue(item, clean, seen, entryKey)
    }
    return out
  } finally {
    seen.delete(value)
  }
}

type ExportEntry =
  | { role: "user"; text: string; at?: number }
  | { role: "assistant"; text: string; at?: number }
  | { role: "thinking"; text: string; at?: number }
  | { role: "tool"; name: string; input: Record<string, unknown>; text: string; at?: number }
  | { role: "audit"; stage: "verification-gate" | "critic-review" | "escalation-rescue"; title: string; items: readonly string[]; text: string; at?: number }
  | { role: "error"; text: string; at?: number }
  | { role: "chapter"; text: string; summary?: string }

function collectEntries(rows: readonly TimelineRow[], labels: ExportLabels, options: TranscriptMarkdownOptions, dialogueOnly: boolean): ExportEntry[] {
  const includeTools = !dialogueOnly && options.includeTools !== false
  const includeThinking = !dialogueOnly && options.includeThinking === true
  const includeTimestamps = options.includeTimestamps === true
  const clean = options.mask ?? ((s: string) => s)
  const entries: ExportEntry[] = []
  let clock: number | undefined
  for (const row of rows) {
    if (row.kind === "user") {
      clock = row.at
      entries.push({ role: "user", text: clean(row.text.trim()), ...(includeTimestamps ? { at: row.at } : {}) })
    } else if (row.kind === "assistant" && withoutChoices(row.text).trim() !== "") {
      entries.push({ role: "assistant", text: clean(withFindingsListed(withoutChoices(row.text), labels.findings).trim()), ...(includeTimestamps && clock !== undefined ? { at: clock } : {}) })
    } else if (includeThinking && row.kind === "thinking" && row.text.trim() !== "") {
      if (row.startedAt !== undefined) clock = row.startedAt
      entries.push({ role: "thinking", text: clean(row.text.trim()), ...(includeTimestamps && clock !== undefined ? { at: clock } : {}) })
    } else if (includeTools && row.kind === "tool" && chapterOf(row) !== undefined) {
      const chapter = chapterOf(row)!
      entries.push({ role: "chapter", text: clean(chapter.title), ...(chapter.summary === undefined ? {} : { summary: clean(chapter.summary) }) })
    } else if (includeTools && row.kind === "tool") {
      if (row.startedAt !== undefined) clock = row.startedAt
      const maskedInput = options.mask === undefined ? row.input : maskValue(row.input, clean) as Record<string, unknown>
      entries.push({ role: "tool", name: row.name, input: maskedInput, text: clean(brief(maskedInput)), ...(includeTimestamps && clock !== undefined ? { at: clock } : {}) })
    } else if (includeTools && row.kind === "intelligence-audit") {
      const title = row.stage === "verification-gate"
        ? (labels.auditGate ?? "Pre-completion verification gate")
        : row.stage === "escalation-rescue"
          ? "Auto-escalation root-cause rescue"
          : (labels.auditCritic ?? "Independent Critic review")
      entries.push({
        role: "audit",
        stage: row.stage,
        title,
        items: row.items.map((item) => clean(item)),
        text: clean(row.body.trim()),
        ...(includeTimestamps && clock !== undefined ? { at: clock } : {}),
      })
    } else if (includeTools && row.kind === "error") {
      entries.push({ role: "error", text: clean(row.text.trim()), ...(includeTimestamps && clock !== undefined ? { at: clock } : {}) })
    }
  }
  return entries
}

function stamp(at: number | undefined): string {
  return at === undefined ? "" : `_[${new Date(at).toISOString()}]_\n\n`
}

function markdownText(title: string, rows: readonly TimelineRow[], labels: ExportLabels, options: TranscriptMarkdownOptions): string {
  const entries = collectEntries(rows, labels, options, false)
  const parts = [`# ${title}`]
  let speaker: "user" | "assistant" | undefined
  const say = (who: "user" | "assistant") => {
    if (speaker !== who) parts.push(`## ${who === "user" ? labels.user : labels.assistant}`)
    speaker = who
  }
  for (const entry of entries) {
    switch (entry.role) {
      case "user":
        speaker = undefined
        say("user")
        parts.push(`${stamp(entry.at)}${entry.text}`)
        break
      case "assistant":
        say("assistant")
        parts.push(`${stamp(entry.at)}${entry.text}`)
        break
      case "thinking":
        say("assistant")
        parts.push(`${stamp(entry.at)}> ${labels.thinking ?? "Thinking"}\n>\n> ${entry.text.replace(/\n/g, "\n> ")}`)
        break
      case "chapter":
        speaker = undefined
        parts.push("---", `## ${entry.text}`, ...(entry.summary === undefined ? [] : [`*${entry.summary}*`]))
        break
      case "tool":
        say("assistant")
        parts.push(`${stamp(entry.at)}> ${labels.tool} \`${entry.name}\`${entry.text}`)
        break
      case "audit": {
        const lines = entry.items.length > 0
          ? entry.items.map((item, idx) => `> ${idx + 1}. ${item.replace(/\n/g, "\n>    ")}`).join("\n")
          : `> ${entry.text.replace(/\n/g, "\n> ")}`
        parts.push(`${stamp(entry.at)}> **${entry.title}**\n>\n${lines}`)
        break
      }
      case "error":
        parts.push(`${stamp(entry.at)}> ${labels.error}${entry.text}`)
        break
    }
  }
  return `${parts.join("\n\n")}\n`
}

function dialogueText(title: string, rows: readonly TimelineRow[], labels: ExportLabels, options: TranscriptMarkdownOptions): string {
  const entries = collectEntries(rows, labels, options, true)
  const blocks = [title]
  for (const entry of entries) {
    if (entry.role !== "user" && entry.role !== "assistant") continue
    const who = entry.role === "user" ? labels.user : labels.assistant
    const when = entry.at === undefined ? "" : ` [${new Date(entry.at).toISOString()}]`
    blocks.push(`${who}${when}:\n${entry.text}`)
  }
  return `${blocks.join("\n\n")}\n`
}

function jsonText(rows: readonly TimelineRow[], labels: ExportLabels, options: TranscriptMarkdownOptions): string {
  const entries = collectEntries(rows, labels, options, false)
  const turns = entries.map((entry) => {
    const when = entry.role === "chapter" || entry.at === undefined ? {} : { timestamp: new Date(entry.at).toISOString() }
    if (entry.role === "tool") return { role: "tool", name: entry.name, input: entry.input, ...when }
    if (entry.role === "audit") return { role: "audit", stage: entry.stage, title: entry.title, ...(entry.items.length > 0 ? { items: entry.items } : {}), text: entry.text, ...when }
    if (entry.role === "chapter") return { role: "chapter", title: entry.text, ...(entry.summary === undefined ? {} : { summary: entry.summary }) }
    return { role: entry.role, text: entry.text, ...when }
  })
  return `${JSON.stringify(turns, null, 2)}\n`
}

/**
 * A Session's main line for `/export`: Markdown (the default), a plain dialogue of
 * the user and assistant replies, or a JSON array of structured turns. Tool calls,
 * thinking and timestamps are independent options.
 */
export function transcriptMarkdown(title: string, rows: readonly TimelineRow[], labels: ExportLabels, options: TranscriptMarkdownOptions = {}): string {
  const safeTitle = options.mask ? options.mask(title) : title
  const format = options.format ?? "markdown"
  if (format === "dialogue") return dialogueText(safeTitle, rows, labels, options)
  if (format === "json") return jsonText(rows, labels, options)
  return markdownText(safeTitle, rows, labels, options)
}

/** How many entries the export writes, for the telemetry bar. */
export function transcriptTurnCount(rows: readonly TimelineRow[], labels: ExportLabels, options: TranscriptMarkdownOptions = {}): number {
  return collectEntries(rows, labels, options, (options.format ?? "markdown") === "dialogue").length
}

/** The input that says what a tool call worked on: its command, path, pattern or address, on one line. */
function brief(input: Record<string, unknown>): string {
  for (const key of ["command", "cmd", "path", "file_path", "pattern", "query", "url"]) {
    const value = input[key]
    if (typeof value !== "string" || value.trim() === "") continue
    const line = value.trim().split("\n")[0]!
    return ` ${line.length > 160 ? `${line.slice(0, 160)}…` : line}`
  }
  return ""
}

/** A file name from a title or the name the operator gave: what the file system takes, ending in the format's extension. */
export function exportFileName(name: string, format: TranscriptFormat = "markdown"): string {
  const extension = format === "dialogue" ? ".txt" : format === "json" ? ".json" : ".md"
  const clean = name.replace(/[\\/:*?"<>|\u0000-\u001f]/g, " ").replace(/\s+/g, " ").trim().slice(0, 80)
  if (clean === "") return `session${extension}`
  if (format === "markdown" && /\.(md|markdown|txt)$/i.test(clean)) return clean
  const base = clean.replace(/\.(md|markdown|txt|json)$/i, "")
  return base === "" ? `session${extension}` : `${base}${extension}`
}
