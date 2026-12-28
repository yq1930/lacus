/**
 * Review findings: a reply's fenced code block whose info string is `findings`,
 * holding what a code review found (web-workspace §4.19). The workspace draws
 * them as cards, each with its location as a link to the line; on the
 * Session's latest reply the user ticks the ones to fix and one button asks
 * the model to fix them. Copied, exported or previewed, the block reads as a
 * numbered list.
 */

/** The fence's info string that makes a code block review findings. */
export const FINDINGS_LANGUAGE = "findings"

export type Severity = "critical" | "high" | "medium" | "low"

export type Finding = {
  title: string
  severity?: Severity
  /** The path the model gave, relative to the working directory or absolute. */
  file?: string
  line?: number
  endLine?: number
  /** The concrete input or state and the wrong result it leads to. */
  failure?: string
  /** The change that closes it. */
  fix?: string
  /** Needs a human check before anyone acts on it. */
  unsure: boolean
}

/** The most findings a block may hold. */
const MOST = 60
/** Longer than this, a field is not a finding's words. */
const LONGEST = 4000

/** The words models use for a severity, its own name among them. */
const SEVERITIES: Readonly<Record<string, Severity>> = {
  critical: "critical", blocker: "critical", severe: "critical", 严重: "critical",
  high: "high", important: "high", major: "high", serious: "high", 高: "high",
  medium: "medium", moderate: "medium", normal: "medium", warning: "medium", 中: "medium",
  low: "low", minor: "low", nit: "low", trivial: "low", info: "low", 低: "low",
}

function words(value: unknown): string | undefined {
  if (typeof value !== "string") return undefined
  const trimmed = value.trim()
  return trimmed === "" || trimmed.length > LONGEST ? undefined : trimmed
}

type Lines = { line: number; endLine?: number }

function range(line: number, end: number | undefined): Lines | undefined {
  if (!Number.isSafeInteger(line) || line < 1) return undefined
  return end !== undefined && Number.isSafeInteger(end) && end > line ? { line, endLine: end } : { line }
}

/** A line as `42`, `"42"`, `"L42"` or `"42-50"`. */
function lines(value: unknown): Lines | undefined {
  if (typeof value === "number") return range(value, undefined)
  if (typeof value !== "string") return undefined
  const match = /^L?(\d+)(?:\s*[-–]\s*L?(\d+))?$/i.exec(value.trim())
  return match === null ? undefined : range(Number(match[1]), match[2] === undefined ? undefined : Number(match[2]))
}

/** A file the model wrote with its line, as `src/a.ts:42`, `src/a.ts:42-50` or `src/a.ts#L42`. */
function located(file: string): { file: string; at?: Lines } {
  const match = /^(.+?)(?::|#L)(\d+)(?:-L?(\d+))?$/.exec(file)
  const at = match === null ? undefined : range(Number(match[2]), match[3] === undefined ? undefined : Number(match[3]))
  return match === null || at === undefined ? { file } : { file: match[1]!, at }
}

/**
 * The findings a block holds: a JSON array of objects (or `{"findings": [...]}`), each with a
 * title. A field a finding cannot use is left out; a block with no findings, or one that is not
 * findings, is undefined and shows as code.
 */
export function parseFindings(code: string): Finding[] | undefined {
  let value: unknown
  try {
    value = JSON.parse(code)
  } catch {
    return undefined
  }
  if (value !== null && typeof value === "object" && !Array.isArray(value) && Array.isArray((value as { findings?: unknown }).findings)) value = (value as { findings: unknown[] }).findings
  if (!Array.isArray(value) || value.length === 0 || value.length > MOST) return undefined
  const findings: Finding[] = []
  for (const item of value) {
    if (item === null || typeof item !== "object" || Array.isArray(item)) return undefined
    const entry = item as Record<string, unknown>
    const title = words(entry.title) ?? words(entry.summary) ?? words(entry.what)
    if (title === undefined) return undefined
    const severityKey = typeof entry.severity === "string" ? entry.severity.trim().toLowerCase() : ""
    const severity = Object.hasOwn(SEVERITIES, severityKey) ? SEVERITIES[severityKey] : undefined
    const path = words(entry.file) ?? words(entry.path)
    const where = path === undefined ? undefined : located(path)
    const at = lines(entry.line) ?? where?.at
    const failure = words(entry.failure) ?? words(entry.scenario)
    const fix = words(entry.fix)
    findings.push({
      title,
      ...(severity === undefined ? {} : { severity }),
      ...(where === undefined ? {} : { file: where.file }),
      ...(where === undefined || at === undefined ? {} : at),
      ...(failure === undefined ? {} : { failure }),
      ...(fix === undefined ? {} : { fix }),
      unsure: entry.unsure === true,
    })
  }
  return findings
}

/** Where a finding is, as it reads: `src/a.ts:42`, `src/a.ts:42-50` or the file alone. */
export function findingWhere(finding: Finding): string | undefined {
  if (finding.file === undefined) return undefined
  if (finding.line === undefined) return finding.file
  return `${finding.file}:${finding.line}${finding.endLine === undefined ? "" : `-${finding.endLine}`}`
}

/** `C:/…` and `C:\…` are Windows paths, not a one-letter URL scheme. */
const WINDOWS_DRIVE = /^[a-z]:[\\/]/i

/** The link that opens a finding's file at its lines, as a reply's `path#L12-L20` link does; none for an address. */
export function findingHref(finding: Finding): string | undefined {
  const file = finding.file
  if (file === undefined || (!WINDOWS_DRIVE.test(file) && /^[a-z][a-z\d+.-]*:/i.test(file))) return undefined
  const path = file.split("/").map((part) => encodeURIComponent(part)).join("/")
  if (finding.line === undefined) return path
  return `${path}#L${finding.line}${finding.endLine === undefined ? "" : `-L${finding.endLine}`}`
}

/** The words a list of findings is written with, in the reader's language; `failure` and `fix` lead their lines. */
export type FindingLabels = { severity: Readonly<Record<Severity, string>>; unsure: string; failure: string; fix: string }

/** Findings as a numbered Markdown list, as they are copied and exported. */
export function findingsList(findings: readonly Finding[], labels: FindingLabels): string {
  return findings.map((finding, index) => {
    const marks = [finding.severity === undefined ? undefined : `**${labels.severity[finding.severity]}**`, finding.unsure ? `*${labels.unsure}*` : undefined].filter((mark) => mark !== undefined)
    const where = findingWhere(finding)
    const head = `${index + 1}. ${marks.length === 0 ? "" : `${marks.join(" ")} `}${finding.title}${where === undefined ? "" : ` — \`${where}\``}`
    const notes = [finding.failure === undefined ? undefined : `${labels.failure}${finding.failure}`, finding.fix === undefined ? undefined : `${labels.fix}${finding.fix}`]
      .filter((note) => note !== undefined)
      .map((note) => `   ${note.replace(/\n+/g, "\n   ")}`)
    return [head, ...notes].join("\n")
  }).join("\n")
}

/** A fenced block whose info string is `findings`, alone on its lines. */
const BLOCK = /(^|\n)[ \t]*```findings[ \t]*\n([\s\S]*?)\n[ \t]*```[ \t]*(?=\n|$)/g

/** A reply's text with each findings block written out as a list; a block that holds no findings, which shows as code, stays. */
export function withFindingsListed(text: string, labels: FindingLabels): string {
  if (!text.includes("```findings")) return text
  return text.replace(BLOCK, (block: string, lead: string, code: string) => {
    const findings = parseFindings(code.trim())
    return findings === undefined ? block : `${lead}${findingsList(findings, labels)}`
  })
}
