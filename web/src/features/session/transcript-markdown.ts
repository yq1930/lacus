import type { TimelineRow } from "../../projection"
import { withoutChoices } from "../../quick-replies"
import { withFindingsListed, type FindingLabels } from "../../review-findings"
import { chapterOf } from "./transcript/work"

/** The words the export writes around the transcript, in the reader's language. */
export type ExportLabels = { user: string; assistant: string; tool: string; error: string; findings: FindingLabels }
export type TranscriptMarkdownOptions = { includeTools?: boolean }

/**
 * A Session's main line as Markdown, for `/export`: the user's messages and
 * the replies under headings, each tool call on one quoted line, and each
 * chapter the model marked as a rule and a heading of its own, its summary
 * under it. Thinking, the bookkeeping rows (lines, turn summaries) and quick
 * replies are left out; review findings read as a numbered list. With
 * `includeTools: false`, only the user and assistant messages are written.
 */
export function transcriptMarkdown(title: string, rows: readonly TimelineRow[], labels: ExportLabels, options: TranscriptMarkdownOptions = {}): string {
  const includeTools = options.includeTools !== false
  const parts = [`# ${title}`]
  let speaker: "user" | "assistant" | undefined
  const say = (who: "user" | "assistant") => {
    if (speaker !== who) parts.push(`## ${who === "user" ? labels.user : labels.assistant}`)
    speaker = who
  }
  for (const row of rows) {
    if (row.kind === "user") {
      speaker = undefined
      say("user")
      parts.push(row.text.trim())
    } else if (row.kind === "assistant" && withoutChoices(row.text).trim() !== "") {
      say("assistant")
      parts.push(withFindingsListed(withoutChoices(row.text), labels.findings).trim())
    } else if (includeTools && row.kind === "tool" && chapterOf(row) !== undefined) {
      const chapter = chapterOf(row)!
      speaker = undefined
      parts.push("---", `## ${chapter.title}`, ...(chapter.summary === undefined ? [] : [`*${chapter.summary}*`]))
    } else if (includeTools && row.kind === "tool") {
      say("assistant")
      parts.push(`> ${labels.tool} \`${row.name}\`${brief(row.input)}`)
    } else if (includeTools && row.kind === "error") {
      parts.push(`> ${labels.error}${row.text.trim()}`)
    }
  }
  return `${parts.join("\n\n")}\n`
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

/** A file name from a title or the name the operator gave: what the file system takes, ending in `.md` unless it names a text file already. */
export function exportFileName(name: string): string {
  const clean = name.replace(/[\\/:*?"<>|\u0000-\u001f]/g, " ").replace(/\s+/g, " ").trim().slice(0, 80)
  if (clean === "") return "session.md"
  return /\.(md|markdown|txt)$/i.test(clean) ? clean : `${clean}.md`
}
