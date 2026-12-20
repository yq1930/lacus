/**
 * Client-side analysis of a thought: its headline, outline, live stage and
 * size. Everything is derived from the text alone, so no model tokens are
 * spent on it.
 */
import { thoughtPlain } from "./work"

export type ThinkingSection = {
  id: string
  title: string
  /** 0-based line index in the original markdown text */
  lineIndex: number
  /** Matching plain heading text used to locate the element in rendered Markdown */
  matchText: string
}

export type ThinkingStats = {
  chars: number
  lines: number
  approxTokens: number
}

export type ThinkingAnalysis = {
  /** High-signal semantic headline skipping boilerplate openers (<= 140 chars) */
  headline: string
  /** Up to 6 extracted structural outline sections (Markdown headings, bold lead-ins, numbered steps) */
  sections: ThinkingSection[]
  /** Up to 3 concise stage chips for quick scanning */
  highlights: string[]
  /** Up to 3 workspace file paths written as inline code (e.g. `src/foo.ts`) */
  files: string[]
  /** One-line concluding takeaway sentence (empty when none) */
  takeaway: string
  /** Live active phase label detected from the trailing context (empty if none detected) */
  activePhase: string
  stats: ThinkingStats
}

const HEADLINE_MAX = 140
const SECTION_MAX = 6
const HIGHLIGHT_MAX = 3
const HIGHLIGHT_CHARS = 28
const PHASE_CHARS = 36
const FILES_MAX = 3
const TAKEAWAY_MAX = 160

const HEADING = /^\s{0,3}#{1,4}\s+(.+)$/
const BOLD_TITLE = /^\s{0,3}\*\*([^*\n]{2,72})\*\*\s*(?:[:：\-—]|$)/
const STEP_TITLE = /^\s*(?:Step\s+\d+|第[一二三四五六七八九十\d]+[步阶段点])[:：.\s]+(.{2,64})$/i
const NUMBERED_BOLD = /^\s*\d+[.)]\s+\*\*([^*\n]{2,64})\*\*/
const FENCE_OPEN = /^\s{0,3}(`{3,}|~{3,})/
const FENCE_CLOSE = /^\s{0,3}(`{3,}|~{3,})\s*$/
const RULE_LINE = /^\s{0,3}(?:([-*_])(?:\s*\1){2,}|\|?\s*:?-{3,}:?\s*(?:\|\s*:?-{3,}:?\s*)*\|?)\s*$/
const WORD = /[\p{L}\p{N}]/u
const CJK = /[\u3400-\u9FFF\uF900-\uFAFF]/g
const SENTENCE_BREAK = /(?<=[。！？])\s*|(?<=[.!?])\s+/
const INLINE_CODE = /`([^`\n]+)`/g
const WORKSPACE_FILE = /^(?:\.{1,2}\/|\/)?(?:[\w.@+-]+\/)*[\w.@+-]+\.[A-Za-z0-9]{1,10}$/

const EN_DISCOURSE = /^(?:(?:okay|ok|alright|all right|sure|well|so|now|then|first(?:ly)?|second(?:ly)?|third(?:ly)?|next|finally|hmm+|hm+|wait|actually|basically|essentially|anyway)\b[\s,.;:!?—–-]*|(?:great|good|cool|right|interesting)\b[,.;:!?—–-]+\s*|(?:got it|i see)\b[\s,.;:!?—–-]*)/i
const ZH_DISCOURSE = /^(?:(?:好的|好吧|嗯+|哦|噢|那么|首先|其次|然后|接下来|总之|另外|此外|同时)[，,。.!！、：:\s—–-]*|现在(?=[，,。.!！、：:\s—–-]|让|我|我们)[，,。.!！、：:\s—–-]*|(?:好|行|可以|那)(?=[，,。.!！、：:\s—–-]|$)[，,。.!！、：:\s—–-]*)/
const EN_INTENT = /^(?:let(?:'s| us)|let me|i(?:'ll| will| need to| should| have to| must| am going to|'m going to)|we(?:'ll| will| need to| should| have to| must| are going to)|the user (?:is asking|is requesting|asks|asked|wants|wanted|requests|requested|needs|needed|is trying to|would like|expects|expected|says|said))\b/i
const ZH_INTENT = /^(?:让我先?|我先|我们先|我来|来看一下|让我们|用户想要|用户要求|用户希望|用户问|用户说|用户需要|用户想)/
const EN_FILLER = /^(?:inspect|look(?: at| through| into)?|check|read|see|understand|analy[sz]e|figure out|review|examine|explore|search|find|open|start|begin|take a look|have a look|walk through|go through|gather|locate|identify|verify|test|run|try|consider|think about|think through|plan|draft|summarize)\b/i
const ZH_FILLER = /^(?:看看|看一下|查看|检查(?:一下)?|分析(?:一下)?|理解|了解|梳理|研究(?:一下)?|确认|排查|定位|阅读|打开|搜索|查找|寻找)/

type SourceLine = {
  text: string
  lineIndex: number
}

function linesOutsideFences(content: string): SourceLine[] {
  const lines: SourceLine[] = []
  let fence: { char: string; length: number } | undefined
  const source = content.split("\n")
  for (let lineIndex = 0; lineIndex < source.length; lineIndex++) {
    const text = source[lineIndex] ?? ""
    if (fence !== undefined) {
      const close = FENCE_CLOSE.exec(text)
      if (close !== null && close[1]![0] === fence.char && close[1]!.length >= fence.length) fence = undefined
      continue
    }
    const open = FENCE_OPEN.exec(text)
    if (open !== null) {
      fence = { char: open[1]![0]!, length: open[1]!.length }
      continue
    }
    lines.push({ text, lineIndex })
  }
  return lines
}

function clip(text: string, max: number): string {
  return text.length <= max ? text : `${text.slice(0, max - 1)}…`
}

function oneLine(text: string): string {
  return text.replace(/\s+/g, " ").trim()
}

function hasWord(text: string): boolean {
  return WORD.test(text)
}

function plainLine(line: string): string {
  return oneLine(
    thoughtPlain(line)
      .replace(/^·\s+/, "")
      .replace(/^[-*+]\s+/, "")
      .replace(/^\d+[.)]\s+/, ""),
  )
}

function titleText(raw: string): string {
  return oneLine(thoughtPlain(raw)).replace(/[:：\s]+$/u, "")
}

function clauseTail(text: string): string | undefined {
  const colon = text.search(/[:：]/)
  if (colon >= 0) {
    const tail = text.slice(colon + 1).trim()
    if (tail.length >= 4) return tail
  }
  const dash = /\s[—–-]\s+/.exec(text)
  if (dash !== null) {
    const tail = text.slice(dash.index + dash[0].length).trim()
    if (tail.length >= 4) return tail
  }
  return undefined
}

function meaningfulSegment(raw: string, depth = 0): string | undefined {
  let text = raw.trim()
  let stripped = false
  for (let round = 0; round < 4; round++) {
    const next = text.replace(EN_DISCOURSE, "").replace(ZH_DISCOURSE, "").trim()
    if (next === text) break
    text = next
    stripped = true
  }
  if (text === "") return undefined
  if (EN_INTENT.test(text) || ZH_INTENT.test(text) || (stripped && (EN_FILLER.test(text) || ZH_FILLER.test(text)))) {
    if (depth >= 2) return undefined
    const tail = clauseTail(text)
    if (tail === undefined) return undefined
    return meaningfulSegment(tail, depth + 1)
  }
  return text
}

function extractSections(lines: readonly SourceLine[]): ThinkingSection[] {
  const sections: ThinkingSection[] = []
  let previous = ""
  for (const line of lines) {
    const match = HEADING.exec(line.text) ?? BOLD_TITLE.exec(line.text) ?? STEP_TITLE.exec(line.text) ?? NUMBERED_BOLD.exec(line.text)
    if (match === null) continue
    const title = titleText(match[1] ?? "")
    if (title === "" || !hasWord(title)) continue
    const normalized = title.toLowerCase().replace(/[\s\p{P}\p{S}]+/gu, "")
    if (normalized !== "" && normalized === previous) continue
    previous = normalized
    sections.push({ id: `section-${sections.length}`, title, lineIndex: line.lineIndex, matchText: title })
    if (sections.length === SECTION_MAX) break
  }
  return sections
}

function extractHeadline(content: string, lines: readonly SourceLine[]): string {
  let heading: string | undefined
  let bold: string | undefined
  let sentence: string | undefined
  for (const line of lines) {
    if (heading === undefined) {
      const match = HEADING.exec(line.text)
      if (match !== null) {
        const title = titleText(match[1] ?? "")
        const cleaned = title === "" ? undefined : meaningfulSegment(title)
        if (cleaned !== undefined && hasWord(cleaned)) heading = cleaned
      }
    }
    if (bold === undefined) {
      const match = BOLD_TITLE.exec(line.text)
      if (match !== null) {
        const title = titleText(match[1] ?? "")
        const cleaned = title === "" ? undefined : meaningfulSegment(title)
        if (cleaned !== undefined && hasWord(cleaned)) bold = cleaned
      }
    }
    if (sentence === undefined && !RULE_LINE.test(line.text) && !/^\s*\|/.test(line.text)) {
      const clean = plainLine(line.text)
      if (clean !== "" && hasWord(clean)) {
        for (const part of clean.split(SENTENCE_BREAK)) {
          const trimmed = part.trim()
          if (trimmed === "") continue
          const cleaned = meaningfulSegment(trimmed)
          if (cleaned !== undefined && hasWord(cleaned)) {
            sentence = cleaned
            break
          }
        }
      }
    }
    if (heading !== undefined && bold !== undefined && sentence !== undefined) break
  }
  const chosen = heading ?? bold ?? sentence
  if (chosen !== undefined) return clip(oneLine(chosen), HEADLINE_MAX)
  for (const plain of thoughtPlain(content).split("\n")) {
    const line = oneLine(plain)
    if (line !== "") return clip(line, HEADLINE_MAX)
  }
  const raw = content.split("\n").map((line) => line.trim()).find((line) => line !== "") ?? ""
  return clip(oneLine(raw), HEADLINE_MAX)
}

function extractFiles(lines: readonly SourceLine[]): string[] {
  const files: string[] = []
  for (const line of lines) {
    INLINE_CODE.lastIndex = 0
    for (let match = INLINE_CODE.exec(line.text); match !== null; match = INLINE_CODE.exec(line.text)) {
      const candidate = (match[1] ?? "").trim()
      if (candidate === "" || files.includes(candidate) || !WORKSPACE_FILE.test(candidate)) continue
      files.push(candidate)
      if (files.length === FILES_MAX) return files
    }
  }
  return files
}

function extractTakeaway(lines: readonly SourceLine[]): string {
  for (let index = lines.length - 1; index >= 0; index--) {
    const raw = lines[index]!.text
    if (raw.trim() === "" || RULE_LINE.test(raw) || /^\s*\|/.test(raw)) continue
    const clean = plainLine(raw)
    if (clean === "" || !hasWord(clean)) continue
    const sentences = clean.split(SENTENCE_BREAK).map((part) => part.trim()).filter((part) => part !== "")
    for (let at = sentences.length - 1; at >= 0; at--) {
      const sentence = sentences[at] ?? ""
      const cleaned = meaningfulSegment(sentence) ?? sentence
      if (cleaned !== "" && hasWord(cleaned)) return clip(oneLine(cleaned), TAKEAWAY_MAX)
    }
  }
  return ""
}

const EN_PHASES: readonly { verb: RegExp; phase: string }[] = [
  { verb: /^(?:inspect|look(?: at| through| into)?|read|review|examine|explore|trace)\b/i, phase: "Inspecting" },
  { verb: /^(?:check|verify|test)\b/i, phase: "Verifying" },
  { verb: /^(?:search|find)\b/i, phase: "Searching" },
  { verb: /^analy[sz]e\b/i, phase: "Analyzing" },
  { verb: /^run\b/i, phase: "Running" },
  { verb: /^(?:implement|write|edit|fix)\b/i, phase: "Implementing" },
  { verb: /^debug\b/i, phase: "Debugging" },
  { verb: /^summarize\b/i, phase: "Summarizing" },
  { verb: /^plan\b/i, phase: "Planning" },
]

const ZH_PHASES: readonly { verb: RegExp; phase: string }[] = [
  { verb: /^(?:看看|查看)/, phase: "查看" },
  { verb: /^检查/, phase: "检查" },
  { verb: /^(?:验证|测试)/, phase: "验证" },
  { verb: /^运行/, phase: "运行" },
  { verb: /^(?:搜索|查找)/, phase: "搜索" },
  { verb: /^分析/, phase: "分析" },
  { verb: /^梳理/, phase: "梳理" },
  { verb: /^(?:实现|编写)/, phase: "实现" },
  { verb: /^(?:修改|修复)/, phase: "修复" },
  { verb: /^调试/, phase: "调试" },
  { verb: /^总结/, phase: "总结" },
  { verb: /^规划/, phase: "规划" },
]

function detectPhase(content: string): string {
  const tail = content.trim().slice(-400)
  if (tail === "") return ""
  const english = /(?:let me|now i(?:'ll| will)|next,? i(?:'ll| will)|i(?:'ll| will) now|time to)\s+(inspect|look(?: at| through| into)?|check|read|review|examine|explore|trace|search|find|analy[sz]e|verify|test|run|implement|write|edit|fix|debug|summarize|plan)\b[^.!?\n]*[.!?]?\s*$/i.exec(tail)
  if (english !== null) {
    const verb = english[1] ?? ""
    for (const entry of EN_PHASES) if (entry.verb.test(verb)) return entry.phase
  }
  const chinese = /(?:让我|现在|接下来|我需要|我要|我来)(?:先)?(看看|查看|检查|验证|测试|运行|搜索|查找|分析|梳理|实现|编写|修改|修复|调试|总结|规划)[^。！？\n]*[。！？]?\s*$/.exec(tail)
  if (chinese !== null) {
    const verb = chinese[1] ?? ""
    for (const entry of ZH_PHASES) if (entry.verb.test(verb)) return entry.phase
  }
  return ""
}

function measure(content: string): ThinkingStats {
  const chars = content.length
  if (content.trim() === "") return { chars, lines: 0, approxTokens: 0 }
  const lines = content.trim().split("\n").length
  const cjk = (content.match(CJK) ?? []).length
  const rest = content.replace(CJK, "").replace(/\s+/g, "").length
  const approxTokens = Math.max(1, Math.round(cjk / 1.5 + rest / 4))
  return { chars, lines, approxTokens }
}

export function analyzeThinking(content: string): ThinkingAnalysis {
  const lines = linesOutsideFences(content)
  const sections = extractSections(lines)
  const headline = extractHeadline(content, lines)
  const files = extractFiles(lines)
  const takeaway = extractTakeaway(lines)
  const highlights: string[] = []
  for (const section of sections) {
    const chip = clip(section.title, HIGHLIGHT_CHARS)
    if (!highlights.includes(chip)) highlights.push(chip)
    if (highlights.length === HIGHLIGHT_MAX) break
  }
  const latest = sections.at(-1)
  const activePhase = latest !== undefined ? clip(latest.title, PHASE_CHARS) : detectPhase(content)
  return { headline, sections, highlights, files, takeaway, activePhase, stats: measure(content) }
}

export function formatThinkingSize(stats: ThinkingStats, locale: string): string {
  const tokens = Math.max(0, Math.round(stats.approxTokens))
  const prefix = locale.toLowerCase().startsWith("zh") ? "约 " : "~"
  if (tokens >= 1_000_000) return `${prefix}${Math.round(tokens / 100_000) / 10}M tokens`
  if (tokens >= 1000) return `${prefix}${Math.round(tokens / 100) / 10}K tokens`
  return `${prefix}${tokens} tokens`
}
