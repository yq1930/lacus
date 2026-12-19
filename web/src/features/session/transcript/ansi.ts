export type AnsiTone = "danger" | "success" | "warning" | "info" | "primary" | "muted"
export type AnsiSpan = { text: string; tone?: AnsiTone; bold?: boolean; dim?: boolean }

/** One escape sequence: SGR (captured), other CSI, OSC, charset or a two-byte escape. */
const SEQUENCE = /\x1b(?:\[([0-9;]*)m|\[[0-?]*[ -/]*[@-~]|\][^\x07\x1b]*(?:\x07|\x1b\\)|[()#][0-9A-Za-z]|[@-Z\\-_])/g
const BASIC: Readonly<Record<number, AnsiTone | undefined>> = {
  30: "muted", 90: "muted", 31: "danger", 91: "danger", 32: "success", 92: "success",
  33: "warning", 93: "warning", 34: "primary", 94: "primary", 35: "primary", 95: "primary",
  36: "info", 96: "info",
}

type State = { tone?: AnsiTone; bold: boolean; dim: boolean }

function toneOfRgb(r: number, g: number, b: number): AnsiTone | undefined {
  const max = Math.max(r, g, b)
  const min = Math.min(r, g, b)
  if (max < 48) return "muted"
  if (max - min < 24) return undefined
  if (r >= g && r >= b) return g > b * 1.6 ? "warning" : "danger"
  if (g >= r && g >= b) return b > r * 1.6 ? "info" : "success"
  return g > r * 1.5 ? "info" : "primary"
}

function toneOfPalette(index: number): AnsiTone | undefined {
  if (index < 8) return BASIC[30 + index]
  if (index < 16) return BASIC[90 + index - 8]
  if (index >= 232) return "muted"
  const offset = index - 16
  const level = (value: number): number => value === 0 ? 0 : 55 + value * 40
  return toneOfRgb(level(Math.floor(offset / 36)), level(Math.floor(offset / 6) % 6), level(offset % 6))
}

function apply(codes: number[], state: State): void {
  for (let index = 0; index < codes.length; index++) {
    const code = codes[index]!
    if (code === 38 || code === 48) {
      const kind = codes[index + 1]
      if (kind === 5) {
        if (code === 38) state.tone = toneOfPalette(codes[index + 2] ?? 0)
        index += 2
      } else if (kind === 2) {
        if (code === 38) state.tone = toneOfRgb(codes[index + 2] ?? 0, codes[index + 3] ?? 0, codes[index + 4] ?? 0)
        index += 4
      }
      continue
    }
    if (code === 0) {
      state.tone = undefined
      state.bold = false
      state.dim = false
    } else if (code === 1) state.bold = true
    else if (code === 2) state.dim = true
    else if (code === 22) {
      state.bold = false
      state.dim = false
    } else if (code === 39) state.tone = undefined
    else if (code in BASIC) state.tone = BASIC[code]
  }
}

/** Splits terminal output into styled spans, stripping every control sequence except SGR. */
export function parseAnsi(input: string): AnsiSpan[] {
  if (!input.includes("\x1b")) return input === "" ? [] : [{ text: input }]
  const spans: AnsiSpan[] = []
  const state: State = { bold: false, dim: false }
  let cursor = 0
  const push = (text: string): void => {
    if (text === "") return
    const last = spans.at(-1)
    if (last !== undefined && last.tone === state.tone && last.bold === state.bold && last.dim === state.dim) last.text += text
    else spans.push({ text, ...(state.tone === undefined ? {} : { tone: state.tone }), ...(state.bold ? { bold: true } : {}), ...(state.dim ? { dim: true } : {}) })
  }
  for (const match of input.matchAll(SEQUENCE)) {
    const at = match.index ?? 0
    push(input.slice(cursor, at))
    cursor = at + match[0].length
    if (match[1] !== undefined) apply(match[1] === "" ? [0] : match[1].split(";").map(Number), state)
  }
  push(input.slice(cursor))
  return spans
}

/** Removes every control sequence, leaving plain text for copying or prompts. */
export function stripAnsi(input: string): string {
  return input.replace(SEQUENCE, "")
}
