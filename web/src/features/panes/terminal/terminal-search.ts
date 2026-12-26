/**
 * Zero-dependency search over xterm's buffer for the terminal panel: scans every
 * line of the active buffer, maps each match to its cell column and width (so
 * wide CJK characters select correctly), and reports an invalid regular
 * expression instead of throwing.
 */
export type TerminalSearchCell = {
  getWidth(): number
  getChars(): string
}

export type TerminalSearchLine = {
  readonly length: number
  getCell(col: number): TerminalSearchCell | undefined
}

export type TerminalSearchBuffer = {
  readonly length: number
  getLine(row: number): TerminalSearchLine | undefined
}

export type TerminalSearchOptions = {
  matchCase?: boolean
  regex?: boolean
}

export type TerminalSearchMatch = {
  /** The 0-based buffer row. */
  row: number
  /** The 0-based cell column the match starts at. */
  col: number
  /** The match width in terminal cells. */
  width: number
}

export type TerminalSearchResult = {
  matches: TerminalSearchMatch[]
  /** Set when a regular expression query could not be compiled. */
  error?: "invalid-regex"
}

/** Matches beyond this are not collected, so a broad query cannot stall the page. */
export const TERMINAL_SEARCH_LIMIT = 5000

function escapeRegExp(text: string): string {
  return text.replace(/[.*+?^${}()|[\]\\]/g, "\\$&")
}

type RowText = { text: string; columns: number[]; widths: number[] }

/** The line's text and, for every UTF-16 code unit, the cell column and width it came from. */
function rowText(line: TerminalSearchLine): RowText {
  let text = ""
  const columns: number[] = []
  const widths: number[] = []
  for (let col = 0; col < line.length; col++) {
    const cell = line.getCell(col)
    if (cell === undefined) break
    const width = cell.getWidth()
    if (width === 0) continue
    const raw = cell.getChars()
    const chars = raw === "" ? " " : raw
    text += chars
    for (let index = 0; index < chars.length; index++) {
      columns.push(col)
      widths.push(width)
    }
  }
  let end = text.length
  while (end > 0 && text.charCodeAt(end - 1) === 32) end--
  if (end !== text.length) {
    text = text.slice(0, end)
    columns.length = end
    widths.length = end
  }
  return { text, columns, widths }
}

/** All matches of `query` in the buffer, top to bottom, with their cell columns and widths. */
export function searchTerminalBuffer(buffer: TerminalSearchBuffer, query: string, options: TerminalSearchOptions = {}): TerminalSearchResult {
  if (query === "") return { matches: [] }
  let pattern: RegExp
  try {
    pattern = new RegExp(options.regex === true ? query : escapeRegExp(query), options.matchCase === true ? "gu" : "giu")
  } catch {
    return { matches: [], error: "invalid-regex" }
  }
  const matches: TerminalSearchMatch[] = []
  for (let row = 0; row < buffer.length; row++) {
    const line = buffer.getLine(row)
    if (line === undefined) continue
    const { text, columns, widths } = rowText(line)
    if (text === "") continue
    pattern.lastIndex = 0
    let match: RegExpExecArray | null
    while ((match = pattern.exec(text)) !== null) {
      if (match[0].length === 0) {
        if (pattern.lastIndex >= text.length) break
        const codePoint = text.codePointAt(pattern.lastIndex)
        pattern.lastIndex += codePoint !== undefined && codePoint > 0xffff ? 2 : 1
        continue
      }
      const start = match.index
      const end = start + match[0].length - 1
      const col = columns[start]
      const lastCol = columns[end]
      const lastWidth = widths[end]
      if (col === undefined || lastCol === undefined || lastWidth === undefined) break
      matches.push({ row, col, width: Math.max(1, lastCol + lastWidth - col) })
      if (matches.length >= TERMINAL_SEARCH_LIMIT) return { matches }
      if (pattern.lastIndex <= start) pattern.lastIndex = start + 1
    }
  }
  return { matches }
}
