export type FuzzyMatch = {
  score: number
  /** Inclusive-start, exclusive-end highlight ranges on `text`. */
  ranges: Array<[number, number]>
}

export type HighlightSegment = {
  text: string
  hit: boolean
}

function isSeparator(char: string): boolean {
  return char === "/" || char === "\\" || char === "." || char === "-" || char === "_" || char === " " || char === ":"
}

function isCamelBoundary(prev: string, curr: string): boolean {
  return prev >= "a" && prev <= "z" && curr >= "A" && curr <= "Z"
}

function matchSingleToken(token: string, text: string, lowerText: string): FuzzyMatch | null {
  if (token === "") return { score: 0, ranges: [] }
  // Fast exact substring check gets priority bonus + clean contiguous range.
  const exactIndex = lowerText.indexOf(token)
  if (exactIndex !== -1) {
    let bonus = 40
    if (exactIndex === 0) bonus += 35
    else if (isSeparator(text[exactIndex - 1]!)) bonus += 25
    else if (isCamelBoundary(text[exactIndex - 1]!, text[exactIndex]!)) bonus += 18
    const tailSlash = text.lastIndexOf("/")
    if (tailSlash !== -1 && exactIndex > tailSlash) bonus += 20
    bonus -= Math.min(25, Math.floor(text.length / 8))
    return {
      score: token.length * 12 + bonus,
      ranges: [[exactIndex, exactIndex + token.length]],
    }
  }
  const indices: number[] = []
  let cursor = 0
  for (let i = 0; i < token.length; i++) {
    const ch = token[i]!
    const found = lowerText.indexOf(ch, cursor)
    if (found === -1) return null
    indices.push(found)
    cursor = found + 1
  }
  let score = token.length * 4
  let consecutive = 0
  const tailSlash = text.lastIndexOf("/")
  for (let i = 0; i < indices.length; i++) {
    const at = indices[i]!
    const prev = i > 0 ? indices[i - 1]! : -2
    if (at === prev + 1) {
      consecutive += 1
      score += 8 + consecutive * 3
    } else {
      consecutive = 0
      if (i > 0) score -= Math.min(8, at - prev - 1)
    }
    if (at === 0) score += 24
    else if (isSeparator(text[at - 1]!)) score += 16
    else if (isCamelBoundary(text[at - 1]!, text[at]!)) score += 12
    if (tailSlash !== -1 && at > tailSlash) score += 6
  }
  score -= Math.min(25, Math.floor(text.length / 8))
  return { score, ranges: mergeIndices(indices) }
}

function mergeIndices(indices: readonly number[]): Array<[number, number]> {
  const ranges: Array<[number, number]> = []
  for (const at of indices) {
    const last = ranges[ranges.length - 1]
    if (last !== undefined && last[1] === at) last[1] = at + 1
    else ranges.push([at, at + 1])
  }
  return ranges
}

function mergeRanges(ranges: Array<[number, number]>): Array<[number, number]> {
  if (ranges.length <= 1) return ranges
  ranges.sort((a, b) => a[0] - b[0] || a[1] - b[1])
  const merged: Array<[number, number]> = []
  for (const [start, end] of ranges) {
    const last = merged[merged.length - 1]
    if (last !== undefined && start <= last[1]) last[1] = Math.max(last[1], end)
    else merged.push([start, end])
  }
  return merged
}

/**
 * Zero-dependency subsequence fuzzy matcher supporting whitespace-separated tokens,
 * path-separator / camelCase boundary bonuses, and highlight ranges.
 */
export function fuzzyMatch(query: string, text: string): FuzzyMatch | null {
  const tokens = query.trim().toLocaleLowerCase().split(/\s+/).filter(Boolean)
  if (tokens.length === 0) return { score: 0, ranges: [] }
  const lowerText = text.toLocaleLowerCase()
  let totalScore = 0
  const allRanges: Array<[number, number]> = []
  for (const token of tokens) {
    const hit = matchSingleToken(token, text, lowerText)
    if (hit === null) return null
    totalScore += hit.score
    allRanges.push(...hit.ranges)
  }
  return { score: totalScore, ranges: mergeRanges(allRanges) }
}

/** Splits `text` into plain and matched runs based on `ranges` without injecting HTML. */
export function fuzzySegments(text: string, ranges: ReadonlyArray<[number, number]>): HighlightSegment[] {
  if (text === "") return []
  if (ranges.length === 0) return [{ text, hit: false }]
  const segments: HighlightSegment[] = []
  let cursor = 0
  for (const [start, end] of ranges) {
    const s = Math.max(cursor, Math.min(start, text.length))
    const e = Math.max(s, Math.min(end, text.length))
    if (s > cursor) segments.push({ text: text.slice(cursor, s), hit: false })
    if (e > s) segments.push({ text: text.slice(s, e), hit: true })
    cursor = e
  }
  if (cursor < text.length) segments.push({ text: text.slice(cursor), hit: false })
  return segments
}
