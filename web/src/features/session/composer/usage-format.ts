import type { UsageTotals } from "../../../rpc/protocol"

/** A token count as the TUI's composer border words it: `1.8K`, `256K`, `1M`. */
export function formatTokens(tokens: number): string {
  if (tokens >= 1_000_000) return `${Math.floor(tokens / 100_000) / 10}M`
  if (tokens >= 1000) return `${Math.floor(tokens / 100) / 10}K`
  return String(Math.floor(tokens))
}

function isCjkCode(code: number): boolean {
  return (code >= 0x3400 && code <= 0x4dbf)
    || (code >= 0x4e00 && code <= 0x9fff)
    || (code >= 0x3040 && code <= 0x30ff)
    || (code >= 0xac00 && code <= 0xd7af)
    || (code >= 0xf900 && code <= 0xfaff)
}

/** A rough token count for mixed CJK and Latin text: CJK ~1.5 chars a token, other text ~4 chars a token. */
export function estimateTextTokens(value: string): number {
  let cjk = 0
  let other = 0
  for (const char of value) {
    const code = char.codePointAt(0) ?? 0
    if (isCjkCode(code)) cjk++
    else other++
  }
  return cjk / 1.5 + other / 4
}

/** US dollars as a short price: `$0.18`, `< $0.01`, or undefined when not a valid cost. */
export function formatUsd(value: number | undefined, locale = "en"): string | undefined {
  if (value === undefined || !Number.isFinite(value) || value < 0) return undefined
  const format = new Intl.NumberFormat(locale, { style: "currency", currency: "USD", currencyDisplay: "narrowSymbol", maximumFractionDigits: 2 })
  if (value > 0 && value < 0.01) return `<${format.format(0.01)}`
  return format.format(value)
}

/** The cache read share of `totals`, over the prompts of the calls that reported cache reads; undefined when none did. */
export function cacheHitRatio(totals: UsageTotals): number | undefined {
  const read = totals.cacheReadTokens
  const base = totals.cachePromptTokens ?? totals.promptTokens
  return read === undefined || base <= 0 || read > base ? undefined : read / base
}

/** Two sets of model calls summed, as the server merges a Session's lines: a count only one reported stays known, and the hit rate's base adds the prompts of the calls that reported cache reads. */
export function addUsage(a: UsageTotals, b: UsageTotals): UsageTotals {
  const either = (x: number | undefined, y: number | undefined) => x === undefined && y === undefined ? undefined : (x ?? 0) + (y ?? 0)
  const cacheBase = (totals: UsageTotals) => totals.cacheReadTokens === undefined ? undefined : totals.cachePromptTokens ?? totals.promptTokens
  const cacheReadTokens = either(a.cacheReadTokens, b.cacheReadTokens)
  const cacheWriteTokens = either(a.cacheWriteTokens, b.cacheWriteTokens)
  const cacheWrite1hTokens = either(a.cacheWrite1hTokens, b.cacheWrite1hTokens)
  const cachePromptTokens = either(cacheBase(a), cacheBase(b))
  const reasoningTokens = either(a.reasoningTokens, b.reasoningTokens)
  return {
    calls: a.calls + b.calls,
    promptTokens: a.promptTokens + b.promptTokens,
    completionTokens: a.completionTokens + b.completionTokens,
    totalTokens: a.totalTokens + b.totalTokens,
    ...(cacheReadTokens === undefined ? {} : { cacheReadTokens }),
    ...(cacheWriteTokens === undefined ? {} : { cacheWriteTokens }),
    ...(cacheWrite1hTokens === undefined ? {} : { cacheWrite1hTokens }),
    ...(cachePromptTokens === undefined ? {} : { cachePromptTokens }),
    ...(reasoningTokens === undefined ? {} : { reasoningTokens }),
  }
}

/** A share as the TUI words a cache hit rate, rounded down so it never flatters: `100%` only when whole, one decimal between 99% and 100%, `<1%` below 1%. */
export function formatShare(ratio: number): string {
  if (ratio >= 1) return "100%"
  if (ratio <= 0) return "0%"
  const tenths = Math.floor(ratio * 1000)
  if (tenths >= 990) return `${Math.floor(tenths / 10)}.${tenths % 10}%`
  return tenths >= 10 ? `${Math.floor(tenths / 10)}%` : "<1%"
}

export type Translate = (key: string, params?: Record<string, unknown>, plural?: number) => string

/** Model calls summed in one line: `6 次请求 · 输入 2.6M，缓存命中 97% · 输出 21.4K，思考 15.3K`. */
export function usageSummary(t: Translate, totals: UsageTotals): string {
  const hit = cacheHitRatio(totals)
  const tokens = formatTokens(totals.promptTokens)
  const output = formatTokens(totals.completionTokens)
  return [
    t("usage.calls", { count: totals.calls }, totals.calls),
    hit === undefined ? t("usage.input", { tokens }) : t("usage.inputCached", { tokens, share: formatShare(hit) }),
    totals.reasoningTokens === undefined ? t("usage.output", { tokens: output }) : t("usage.outputThinking", { tokens: output, thinking: formatTokens(totals.reasoningTokens) }),
  ].join(" · ")
}
