import type { TimelineRow } from "../../projection"
import { estimateTextTokens } from "../session/composer/usage-format"

export type HeavyContextItem = {
  key: string
  sequence?: number
  label: string
  tokens: number
}

export type ContextComposition = {
  conversation: number
  tools: number
  thinking: number
  total: number
  heavy: HeavyContextItem[]
}

function clipInline(text: string, max = 72): string {
  const line = text.replace(/\s+/g, " ").trim()
  if (line.length <= max) return line
  return `${line.slice(0, max - 1).trimEnd()}…`
}

function toolLabel(name: string, input: Record<string, unknown>): string {
  for (const key of ["command", "cmd", "path", "file_path", "filePath", "pattern", "query", "url", "prompt", "description"]) {
    const value = input[key]
    if (typeof value === "string" && value.trim() !== "") return `${name}: ${clipInline(value, 56)}`
  }
  return name
}

function toolResultText(result: Extract<TimelineRow, { kind: "tool" }>["result"]): string {
  return result?.text ?? ""
}

type RowEstimate = {
  bucket: "conversation" | "tools" | "thinking"
  tokens: number
  heavyBase?: { key: string; sequence?: number; label?: string; fallback: "user" | "assistant" | "thinking" }
}

const rowEstimateCache = new WeakMap<TimelineRow, RowEstimate | null>()

function estimateRow(row: TimelineRow): RowEstimate | null {
  const cached = rowEstimateCache.get(row)
  if (cached !== undefined) return cached
  let result: RowEstimate | null = null
  if (row.kind === "tool") {
    let inputText = ""
    try { inputText = JSON.stringify(row.input) } catch { inputText = "" }
    const tokens = Math.ceil(estimateTextTokens(inputText) + estimateTextTokens(toolResultText(row.result)))
    result = {
      bucket: "tools",
      tokens,
      ...(tokens >= 500 ? { heavyBase: { key: row.key, ...(row.sequence === undefined ? {} : { sequence: row.sequence }), label: toolLabel(row.name, row.input), fallback: "assistant" as const } } : {}),
    }
  } else if (row.kind === "thinking") {
    const tokens = Math.ceil(estimateTextTokens(row.text))
    result = {
      bucket: "thinking",
      tokens,
      ...(tokens >= 500 ? { heavyBase: { key: row.key, fallback: "thinking" as const } } : {}),
    }
  } else if (row.kind === "user") {
    const tokens = Math.ceil(estimateTextTokens(row.text))
    const preview = tokens >= 500 ? clipInline(row.text) : ""
    result = {
      bucket: "conversation",
      tokens,
      ...(tokens >= 500 ? { heavyBase: { key: row.key, sequence: row.sequence, ...(preview === "" ? {} : { label: preview }), fallback: "user" as const } } : {}),
    }
  } else if (row.kind === "assistant") {
    const tokens = Math.ceil(estimateTextTokens(row.text))
    const preview = tokens >= 500 ? clipInline(row.text) : ""
    result = {
      bucket: "conversation",
      tokens,
      ...(tokens >= 500 ? { heavyBase: { key: row.key, ...(row.sequence === undefined ? {} : { sequence: row.sequence }), ...(preview === "" ? {} : { label: preview }), fallback: "assistant" as const } } : {}),
    }
  }
  rowEstimateCache.set(row, result)
  return result
}

/**
 * Estimates how loaded transcript rows divide across conversation, tools and
 * thinking, and ranks the heaviest items for one-click jump-to-row inspection.
 */
export function computeContextBreakdown(
  rows: readonly TimelineRow[],
  labels: { user: string; assistant: string; thinking: string },
  limit = 5,
): ContextComposition {
  let conversation = 0
  let tools = 0
  let thinking = 0
  const heavy: HeavyContextItem[] = []
  for (const row of rows) {
    const entry = estimateRow(row)
    if (entry === null) continue
    if (entry.bucket === "tools") tools += entry.tokens
    else if (entry.bucket === "thinking") thinking += entry.tokens
    else conversation += entry.tokens
    if (entry.heavyBase !== undefined) {
      const { key, sequence, label, fallback } = entry.heavyBase
      heavy.push({
        key,
        ...(sequence === undefined ? {} : { sequence }),
        label: label ?? labels[fallback],
        tokens: entry.tokens,
      })
    }
  }
  heavy.sort((left, right) => right.tokens - left.tokens)
  return {
    conversation,
    tools,
    thinking,
    total: conversation + tools + thinking,
    heavy: heavy.slice(0, limit),
  }
}
