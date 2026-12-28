import type { InjectionKey, Ref } from "vue"
import type { Translate } from "../composer/usage-format"
import { localizeBackendText } from "../backend-text"
import { diffLines, resolveToolDisplay, type DiffLine } from "./tool-display"
import { readPaths, type WorkItem } from "./work"

export type ToolItem = Extract<WorkItem, { kind: "tool" }>

/** One line of a truncated `lines` section; an omitted marker keeps its place without a line number. */
export type PanelLine = { number?: number; text: string; omitted?: boolean }

/** A section of an opened tool call's code panel, under a label bar with its own copy action. */
export type PanelSection = {
  id: string
  label: string
  copy: string
  body: "command" | "search" | "diff" | "lines" | "qa" | "pre"
  path?: string
  /** The complete untruncated text when `copy` holds a summary. */
  rawCopy?: string
  omittedChars?: number
  omittedLines?: number
  /** Numbered head and tail rows of a clipped `lines` section. */
  displayLines?: PanelLine[]
}
/** Expanded sections, keyed by `sectionStateKey(itemId, sectionId)`, shared by view and find. */
export const EXPANDED_SECTIONS: InjectionKey<Ref<Record<string, boolean>>> = Symbol("timeline-expanded-sections")
export function sectionStateKey(itemId: string, sectionId: string): string {
  return `${itemId}:${sectionId}`
}
/** An `ask_user` question beside what the user chose. */
export type QaPair = { question: string; answer: string }
/** What an opened tool call shows: its sections, and the diff, written file and answers they draw. */
export type ToolPanel = { sections: PanelSection[]; diff: DiffLine[]; written: string; qa: QaPair[] }

// Panels scroll at 240px; the cap only keeps a huge result from flooding the DOM.
export const MAX_PANEL_CHARS = 20_000
const HEAD_PANEL_CHARS = 4_000
const TAIL_PANEL_CHARS = MAX_PANEL_CHARS - HEAD_PANEL_CHARS

type ClippedText = Pick<PanelSection, "copy" | "rawCopy" | "omittedChars" | "omittedLines" | "displayLines">

/**
 * The char spans a clipped `lines` section shows: whole lines at both ends where they fit,
 * else a cut line; `headPartial`/`tailPartial` say whether a cut line is shown only in part.
 */
function lineBounds(text: string): { headEnd: number; tailStart: number; headPartial: boolean; tailPartial: boolean } {
  const headBoundary = text.charAt(HEAD_PANEL_CHARS) === "\n"
    ? HEAD_PANEL_CHARS + 1
    : text.lastIndexOf("\n", HEAD_PANEL_CHARS - 1) + 1
  const headEnd = headBoundary > 0 ? headBoundary - 1 : HEAD_PANEL_CHARS
  const headPartial = headEnd < text.length && text.charAt(headEnd) !== "\n"
  let tailStart = Math.max(headEnd, text.length - TAIL_PANEL_CHARS)
  if (tailStart > 0 && text.charAt(tailStart - 1) !== "\n") {
    const newline = text.indexOf("\n", tailStart)
    tailStart = newline === -1 || newline === text.length - 1 ? tailStart : newline + 1
  }
  return { headEnd, tailStart, headPartial, tailPartial: tailStart > 0 && text.charAt(tailStart - 1) !== "\n" }
}

/** The line number at char `end` of `text`, counted from the start. */
function lineNumberAt(text: string, end: number): number {
  let number = 1
  for (let index = 0; index < end; index++) if (text.charAt(index) === "\n") number++
  return number
}

/** A clipped `lines` section: numbered head and tail lines, and the omitted span between them counted as shown. */
function lineClip(text: string, t?: Translate): ClippedText {
  const { headEnd, tailStart, headPartial, tailPartial } = lineBounds(text)
  const omittedChars = tailStart - headEnd
  const lastHeadLine = lineNumberAt(text, headEnd)
  const firstTailLine = lineNumberAt(text, tailStart)
  const omittedLines = firstTailLine === lastHeadLine
    ? 1
    : firstTailLine - lastHeadLine - 1 + (headPartial ? 1 : 0) + (tailPartial ? 1 : 0)
  const marker = t === undefined ? `… ${omittedChars} …` : t("work.outputOmitted", { count: omittedChars })
  const displayLines: PanelLine[] = []
  if (headPartial) {
    displayLines.push({ number: 1, text: text.slice(0, HEAD_PANEL_CHARS) })
  } else {
    for (const [index, line] of text.slice(0, headEnd).split("\n").entries()) {
      displayLines.push({ number: index + 1, text: line })
    }
  }
  displayLines.push({ text: marker, omitted: true })
  const tailLines = text.slice(tailStart).split("\n")
  if (tailLines.length > 0 && tailLines[tailLines.length - 1] === "") tailLines.pop()
  for (const [index, line] of tailLines.entries()) {
    displayLines.push({ number: firstTailLine + index, text: line })
  }
  return {
    copy: `${text.slice(0, headEnd)}\n${marker}\n${text.slice(tailStart)}`,
    rawCopy: text,
    omittedChars,
    omittedLines,
    displayLines,
  }
}

function clipDetails(text: string, t?: Translate, lines = false): ClippedText {
  if (text.length <= MAX_PANEL_CHARS) return { copy: text }
  if (lines) return lineClip(text, t)
  const head = text.slice(0, HEAD_PANEL_CHARS)
  const tail = text.slice(text.length - TAIL_PANEL_CHARS)
  const omitted = text.slice(HEAD_PANEL_CHARS, text.length - TAIL_PANEL_CHARS)
  const omittedChars = omitted.length
  const omittedLines = omitted.length === 0 ? 0 : omitted.split("\n").length
  const marker = t === undefined ? `… ${omittedChars} …` : t("work.outputOmitted", { count: omittedChars })
  return { copy: `${head}\n${marker}\n${tail}`, rawCopy: text, omittedChars, omittedLines }
}

/** A batched `read` output split at its `==> path <==` headers, one section per file. */
function readSections(output: string, t?: Translate): PanelSection[] {
  const sections: PanelSection[] = []
  let path: string | undefined
  let lines: string[] = []
  const flush = (): void => {
    if (path !== undefined) {
      const text = lines.join("\n").replace(/\n+$/, "")
      sections.push({ id: `read-${sections.length}`, label: path, ...clipDetails(text, t), body: "pre", path })
    }
  }
  for (const line of output.split(/\r?\n/)) {
    const header = /^==> (.+) <==$/.exec(line)
    if (header !== null) {
      flush()
      path = header[1]!
      lines = []
    } else if (path !== undefined) lines.push(line)
  }
  flush()
  return sections
}

/** A long command output keeps its beginning and its end, so a failing build's summary stays visible. */
export function clipHeadTail(text: string, t?: Translate): string {
  return clipDetails(text, t).copy
}

/** A string input of the call, when it is set. */
export function inputString(item: ToolItem, key: string): string | undefined {
  const value = item.input[key]
  return typeof value === "string" && value !== "" ? value : undefined
}

/** The allowed-domain list of a web call's input, whichever naming the tool uses. */
function webDomains(input: Record<string, unknown>): string[] {
  const value = Array.isArray(input.allowedDomains) ? input.allowedDomains : Array.isArray(input.allowed_domains) ? input.allowed_domains : []
  return value.filter((domain): domain is string => typeof domain === "string" && domain.trim() !== "")
}

/** O(1) check for whether `toolPanel(item, t)` would yield at least one section, avoiding diff/JSON work while collapsed. */
export function hasToolDetails(item: ToolItem): boolean {
  const display = resolveToolDisplay(item.name, item.input)
  const hasOutput = (item.result?.text ?? "").trim() !== ""
  const isError = item.status === "error"
  const name = item.name.trim().toLowerCase()
  switch (display.renderer) {
    case "command":
      return inputString(item, "command") !== undefined || hasOutput
    case "search":
      return inputString(item, "pattern") !== undefined
        || inputString(item, "path") !== undefined
        || (name === "lsp" && inputString(item, "query") !== undefined)
        || hasOutput
    case "web":
      return inputString(item, "query") !== undefined
        || inputString(item, "url") !== undefined
        || inputString(item, "question") !== undefined
        || inputString(item, "prompt") !== undefined
        || webDomains(item.input).length > 0
        || hasOutput
    case "question":
      return (Array.isArray(item.input.questions) && item.input.questions.some((entry) => typeof entry === "object" && entry !== null && typeof (entry as Record<string, unknown>).question === "string")) || (isError && hasOutput)
    case "file": {
      const isEdit = display.labelKey === "tool.edit"
      const isWrite = display.labelKey === "tool.write"
      if (isEdit) {
        if (item.result?.diff !== undefined && item.result.diff !== "") return true
        if ((typeof item.input.oldText === "string" && typeof item.input.newText === "string")
          || (Array.isArray(item.input.edits) && item.input.edits.length > 0)
          || inputString(item, "patch") !== undefined
          || inputString(item, "input") !== undefined) return true
      }
      if (isWrite && ((item.result?.diff !== undefined && item.result.diff !== "") || inputString(item, "content") !== undefined)) return true
      if (display.labelKey === "tool.read" && hasOutput) return true
      return isError && hasOutput
    }
    default:
      return Object.keys(item.input).length > 0 || hasOutput
  }
}

/**
 * The panel an opened tool call shows, as the step's details and the transcript's find both read it.
 * A denial or a blocked call reads in the interface's language; other output stays as the tool wrote it.
 */
export function toolPanel(item: ToolItem, t: Translate): ToolPanel {
  const display = resolveToolDisplay(item.name, item.input)
  const isError = item.status === "error"
  const raw = (item.result?.text ?? "").replace(/\s+$/u, "")
  const outputText = isError ? localizeBackendText(t, raw) : raw
  const outputClip = clipDetails(outputText, t)
  const output = outputClip.copy
  const name = item.name.trim().toLowerCase()
  const isEdit = display.labelKey === "tool.edit"
  const isWrite = display.labelKey === "tool.write"
  // An edit's diff, or a write's when it replaced a file and reported one.
  const diff = isEdit || (isWrite && item.result?.diff !== undefined) ? diffLines(item.input, item.result?.diff) : []
  const writtenRaw = isWrite && diff.length === 0 ? inputString(item, "content") ?? "" : ""
  const writtenClip = clipDetails(writtenRaw, t, true)
  const written = writtenClip.copy
  const patchRaw = isEdit && diff.length === 0 ? (inputString(item, "patch") ?? inputString(item, "input") ?? "") : ""
  const patchClip = clipDetails(patchRaw, t)
  const qa = display.renderer !== "question" || !Array.isArray(item.input.questions) ? [] : item.input.questions.flatMap((entry, index) => {
    const question = typeof entry === "object" && entry !== null ? (entry as Record<string, unknown>).question : undefined
    if (typeof question !== "string") return []
    const answer = item.result?.answers?.[index]
    const chosen = answer === undefined ? [] : [...answer.selected, ...(answer.custom === undefined || answer.custom === "" ? [] : [answer.custom])]
    return [{ question, answer: item.result?.declined === true ? t("work.declined") : chosen.join(t("work.answerSeparator")) }]
  })
  const outputSection: PanelSection[] = outputText ? [{ id: "output", label: t("detail.output"), ...outputClip, body: "pre" }] : []
  const sections = ((): PanelSection[] => {
    switch (display.renderer) {
      case "command": {
        const command = inputString(item, "command")
        return [...(command === undefined ? [] : [{ id: "input", label: t("prompt.input"), copy: command, body: "command" as const }]), ...outputSection]
      }
      case "search": {
        if (name === "lsp") {
          const path = inputString(item, "path")
          const query = inputString(item, "query")
          const line = typeof item.input.line === "number" && Number.isFinite(item.input.line) && item.input.line >= 1 ? `:${Math.floor(item.input.line)}` : ""
          const character = typeof item.input.character === "number" && Number.isFinite(item.input.character) && item.input.character >= 1 ? `:${Math.floor(item.input.character)}` : ""
          const target = query ?? (path === undefined ? undefined : `${path}${line}${character}`)
          return [...(target === undefined ? [] : [{ id: "input", label: t("prompt.input"), copy: target, body: "search" as const }]), ...outputSection]
        }
        const pattern = inputString(item, "pattern") ?? inputString(item, "path")
        return [...(pattern === undefined ? [] : [{ id: "input", label: t("prompt.input"), copy: pattern, body: "search" as const }]), ...outputSection]
      }
      case "web": {
        const lines: string[] = []
        const query = inputString(item, "query")
        const url = inputString(item, "url")
        const question = inputString(item, "question") ?? inputString(item, "prompt")
        if (query !== undefined) lines.push(query)
        if (url !== undefined) lines.push(url)
        if (question !== undefined) lines.push(question)
        const domains = webDomains(item.input)
        if (domains.length > 0) lines.push(`domains: ${domains.join(", ")}`)
        const summary = lines.join("\n")
        return [...(summary === "" ? [] : [{ id: "input", label: t("prompt.input"), copy: summary, body: "pre" as const }]), ...outputSection]
      }
      case "question": {
        const copy = qa.map((pair) => pair.answer === "" ? pair.question : `${pair.question}\n→ ${pair.answer}`).join("\n\n")
        return [...(qa.length === 0 ? [] : [{ id: "answers", label: t("work.answers"), copy, body: "qa" as const }]), ...(isError ? outputSection : [])]
      }
      case "file": {
        const path = inputString(item, "path") ?? item.name
        if (diff.length > 0) return [{ id: "file", label: path, copy: diff.map((line) => `${line.sign}${line.text}`).join("\n"), body: "diff" }, ...(isError ? outputSection : [])]
        if (written !== "") return [{ id: "file", label: path, ...writtenClip, body: "lines" }, ...(isError ? outputSection : [])]
        if (patchRaw !== "") return [{ id: "file", label: path, ...patchClip, body: "pre" }, ...(isError ? outputSection : [])]
        if (display.labelKey === "tool.read" && readPaths(item.input).length > 1) {
          const sections = readSections(outputText, t)
          if (sections.length > 0) return sections
        }
        if (display.labelKey === "tool.read" && output !== "") return [{ id: "output", label: path, ...outputClip, body: "pre" }]
        return isError ? outputSection : []
      }
      default: {
        const inputRaw = Object.keys(item.input).length === 0 ? "" : JSON.stringify(item.input, null, 2)
        const inputClip = clipDetails(inputRaw, t)
        return [...(inputRaw ? [{ id: "input", label: t("prompt.input"), ...inputClip, body: "pre" as const }] : []), ...outputSection]
      }
    }
  })()
  return { sections, diff, written, qa }
}

/** The words a panel section shows, as the transcript's find reads them: a diff's lines without their signs. */
export function sectionText(section: PanelSection, panel: ToolPanel, expanded = false): string {
  if (section.body === "diff") return panel.diff.map((line) => line.text).join("\n")
  if (section.body === "qa") return panel.qa.map((pair) => pair.answer === "" ? pair.question : `${pair.question}\n${pair.answer}`).join("\n")
  if (expanded && section.rawCopy !== undefined) return section.rawCopy
  if (section.body === "lines" && section.displayLines !== undefined) return section.displayLines.map((line) => line.text).join("\n")
  return section.copy
}
