import type { ModelId, RequestUsage, UsageDay, UsageModel, UsagePrice, UsageReport } from "../../rpc/protocol"

const DAY_MS = 86_400_000
/** The daily view covers a year in whole weeks, as a contribution calendar does. */
export const CALENDAR_WEEKS = 53
const MIN_WEEKS = 12

/** Local dates (`YYYY-MM-DD`) as day numbers, so they subtract without time zones. */
export function dayNumber(date: string): number {
  const [year = 0, month = 1, day = 1] = date.split("-").map(Number)
  return Date.UTC(year, month - 1, day) / DAY_MS
}

export function dateOf(day: number): string {
  return new Date(day * DAY_MS).toISOString().slice(0, 10)
}

/** A day number as a UTC `Date`, for `Intl` formats given `timeZone: "UTC"`. */
export function calendarDate(day: number): Date {
  return new Date(day * DAY_MS)
}

export type Summary = { total: number; peak: number; longestStreak: number; currentStreak: number }

/** A streak is a run of days with usage; today's has not ended while yesterday had usage. */
export function summarize(days: UsageDay[], today: string): Summary {
  let total = 0
  let peak = 0
  let longestStreak = 0
  let run = 0
  let last: number | undefined
  for (const { date, tokens } of days) {
    const day = dayNumber(date)
    total += tokens
    peak = Math.max(peak, tokens)
    run = last !== undefined && day === last + 1 ? run + 1 : 1
    longestStreak = Math.max(longestStreak, run)
    last = day
  }
  const end = dayNumber(today)
  const currentStreak = last !== undefined && end - last <= 1 ? run : 0
  return { total, peak, longestStreak, currentStreak }
}

/** The first day of `day`'s week, weeks starting on `weekStart` (0 Sunday, 1 Monday). */
export function weekOf(day: number, weekStart: number): number {
  const weekday = calendarDate(day).getUTCDay()
  return day - (weekday - weekStart + 7) % 7
}

export type CalendarCell = { day: number; tokens: number; level: number }

/** A year of days in week columns ending with today's week; a day after today has no cell. Shades are quartiles of the days with usage. */
export function calendar(days: UsageDay[], today: string, weekStart: number): (CalendarCell | undefined)[][] {
  const end = dayNumber(today)
  const start = weekOf(end, weekStart) - (CALENDAR_WEEKS - 1) * 7
  const tokens = new Map(days.map((item) => [dayNumber(item.date), item.tokens]))
  const used = [...tokens].filter(([day]) => day >= start && day <= end).map(([, value]) => value).sort((a, b) => a - b)
  const quartiles = [0.25, 0.5, 0.75].map((share) => used[Math.floor(share * (used.length - 1))] ?? 0)
  return Array.from({ length: CALENDAR_WEEKS }, (_, week) => Array.from({ length: 7 }, (_, row) => {
    const day = start + week * 7 + row
    if (day > end) return undefined
    const value = tokens.get(day) ?? 0
    return { day, tokens: value, level: value === 0 ? 0 : 1 + quartiles.filter((edge) => value > edge).length }
  }))
}

/** Where the window of the weekly and cumulative views starts: the week of the first usage within a year, at least twelve weeks back. */
function windowStart(days: UsageDay[], end: number, weekStart: number): number {
  const last = weekOf(end, weekStart)
  const first = days[0] === undefined ? last : weekOf(dayNumber(days[0].date), weekStart)
  return Math.min(Math.max(first, last - (CALENDAR_WEEKS - 2) * 7), last - (MIN_WEEKS - 1) * 7)
}

export type Point = { day: number; tokens: number }

export function weekly(days: UsageDay[], today: string, weekStart: number): Point[] {
  const end = dayNumber(today)
  const start = windowStart(days, end, weekStart)
  const weeks: Point[] = []
  for (let day = start; day <= end; day += 7) weeks.push({ day, tokens: 0 })
  for (const item of days) {
    const index = Math.floor((dayNumber(item.date) - start) / 7)
    const week = weeks[index]
    if (week !== undefined) week.tokens += item.tokens
  }
  return weeks
}

/** The running total at the end of each day in the window, counting usage from before it. */
export function cumulative(days: UsageDay[], today: string, weekStart: number): Point[] {
  const end = dayNumber(today)
  const start = windowStart(days, end, weekStart)
  const tokens = new Map(days.map((item) => [dayNumber(item.date), item.tokens]))
  let total = days.filter((item) => dayNumber(item.date) < start).reduce((sum, item) => sum + item.tokens, 0)
  const points: Point[] = []
  for (let day = start; day <= end; day++) {
    total += tokens.get(day) ?? 0
    points.push({ day, tokens: total })
  }
  return points
}

/** Axis ticks from zero past `max`, on steps of 1, 2, 2.5 or 5 times a power of ten. */
export function ticks(max: number, count = 4): number[] {
  if (max <= 0) return [0]
  const raw = max / count
  const power = 10 ** Math.floor(Math.log10(raw))
  const step = [1, 2, 2.5, 5, 10].map((factor) => factor * power).find((candidate) => candidate >= raw) ?? raw
  return Array.from({ length: Math.ceil(max / step) + 1 }, (_, index) => index * step)
}

const compactFormats = new Map<string, Intl.NumberFormat>()

/** 1.7亿, 5624万; 171M, 56M. */
export function compactNumber(value: number, locale: string): string {
  let format = compactFormats.get(locale)
  if (format === undefined) {
    format = new Intl.NumberFormat(locale, { notation: "compact" })
    compactFormats.set(locale, format)
  }
  return format.format(value)
}

export type Range = "today" | "week" | "month" | "all"
export const RANGES: Range[] = ["today", "week", "month", "all"]
const RANGE_DAYS = { today: 1, week: 7, month: 30 }
/** All time shows a column a day up to this many days, and a column a week past it. */
const DAILY_MAX = 92

/** The first day of `range`, which ends today; all time starts at the first request. */
export function rangeStart(range: Range, requests: RequestUsage[], today: string): number {
  const end = dayNumber(today)
  if (range !== "all") return end - RANGE_DAYS[range] + 1
  return Math.min(requests[0] === undefined ? end : dayNumber(requests[0].date), end)
}

export function modelKey(row: { providerId: string; modelId: string }): string {
  return `${row.providerId}\u0001${row.modelId}`
}

const SUMS = ["requests", "completed", "failed", "tokens", "promptTokens", "completionTokens", "cacheReadTokens", "cacheWriteTokens", "reasoningTokens", "cachePromptTokens", "outputTokens", "outputMs"] as const
export type Sums = Record<(typeof SUMS)[number], number>
/** `cost` sums the rows with a list price, and is absent when none has one. */
export type Totals = Sums & { cost?: number }

/** Tokens a price applies to; absent cache counts are zero. */
export type PricedTokens = {
  promptTokens: number
  completionTokens: number
  cacheReadTokens?: number
  cacheWriteTokens?: number
  cacheWrite1hTokens?: number
}

/** List price of a call's tokens; cache reads and writes without their own price count as prompt. */
export function costOf(usage: PricedTokens, price: UsagePrice): number {
  const cacheRead = usage.cacheReadTokens ?? 0
  const cacheWrite = usage.cacheWriteTokens ?? 0
  const cacheWrite1h = Math.min(cacheWrite, usage.cacheWrite1hTokens ?? 0)
  const cacheWrite5m = Math.max(0, cacheWrite - cacheWrite1h)
  const uncached = Math.max(0, usage.promptTokens - cacheRead - cacheWrite)
  const write5mPrice = price.cacheWrite ?? price.input
  const write1hPrice = price.cacheWrite1h ?? (price.input * 2)
  return (uncached * price.input + cacheRead * (price.cacheRead ?? price.input)
    + cacheWrite5m * write5mPrice + cacheWrite1h * write1hPrice + usage.completionTokens * price.output) / 1e6
}

/** What cache reads saved against paying the full input price. */
export function cacheSavings(usage: { cacheReadTokens?: number }, price: UsagePrice): number {
  const read = usage.cacheReadTokens ?? 0
  return read * Math.max(0, price.input - (price.cacheRead ?? price.input)) / 1e6
}

export type PricingLookup = (model: ModelId) => UsagePrice | undefined

/**
 * A report's estimated cost: each `byModel` slice at its own model's price,
 * or the fallback model's price when an older server lists no slices.
 */
export function reportCost(report: UsageReport, priceOf: PricingLookup, fallback?: ModelId): number | undefined {
  const slices = report.byModel ?? []
  if (slices.length > 0) {
    let priced = false
    let total = 0
    for (const slice of slices) {
      const price = priceOf(slice)
      if (price === undefined) continue
      priced = true
      total += costOf(slice, price)
    }
    return priced ? total : undefined
  }
  if (fallback === undefined) return undefined
  const price = priceOf(fallback)
  return price === undefined ? undefined : costOf(report, price)
}

/** What cache reads saved across a report, per model price when `byModel` lists them. */
export function reportCacheSavings(report: UsageReport, priceOf: PricingLookup, fallback?: ModelId): number | undefined {
  const slices = report.byModel ?? []
  if (slices.length > 0) {
    let priced = false
    let total = 0
    for (const slice of slices) {
      const price = priceOf(slice)
      if (price === undefined) continue
      priced = true
      total += cacheSavings(slice, price)
    }
    return priced ? total : undefined
  }
  if (fallback === undefined) return undefined
  const price = priceOf(fallback)
  return price === undefined ? undefined : cacheSavings(report, price)
}

function cost(row: PricedTokens, price: UsagePrice): number {
  return costOf(row, price)
}

export function totals(rows: RequestUsage[], prices: Map<string, UsagePrice>): Totals {
  const sum = Object.fromEntries(SUMS.map((key) => [key, 0])) as Totals
  for (const row of rows) {
    for (const key of SUMS) sum[key] += row[key]
    const price = prices.get(modelKey(row))
    if (price !== undefined) sum.cost = (sum.cost ?? 0) + cost(row, price)
  }
  return sum
}

export function hitRate(sums: Sums): number | undefined {
  return sums.cachePromptTokens > 0 ? sums.cacheReadTokens / sums.cachePromptTokens : undefined
}

export function successRate(sums: Sums): number | undefined {
  const ended = sums.completed + sums.failed
  return ended > 0 ? sums.completed / ended : undefined
}

/** Output tokens a second, from each request's call to its output's end. */
export function speed(sums: Sums): number | undefined {
  return sums.outputMs > 0 ? sums.outputTokens / sums.outputMs * 1000 : undefined
}

/** The categorical slots a chart colors; the rest share "Other". */
export const SERIES_SLOTS = 7
export type Dimension = "model" | "provider"

export function groupKey(row: RequestUsage, by: Dimension): string {
  return by === "model" ? modelKey(row) : row.providerId
}

/** Color slots by all-time tokens, so a range or filter never repaints a series. */
export function slots(requests: RequestUsage[], by: Dimension): Map<string, number> {
  const tokens = new Map<string, number>()
  for (const row of requests) tokens.set(groupKey(row, by), (tokens.get(groupKey(row, by)) ?? 0) + row.tokens)
  return new Map([...tokens].sort((a, b) => b[1] - a[1] || a[0].localeCompare(b[0])).slice(0, SERIES_SLOTS).map(([key], index) => [key, index + 1]))
}

export type Names = { model: Map<string, UsageModel>; provider: Map<string, string> }

export function names(models: UsageModel[]): Names {
  const provider = new Map<string, string>()
  for (const model of models) if (model.providerName !== undefined) provider.set(model.providerId, model.providerName)
  return { model: new Map(models.map((model) => [modelKey(model), model])), provider }
}

export type Group = { key: string; providerId: string; modelId?: string; slot?: number; totals: Totals }

/** Rows summed per model or provider, most tokens first. */
export function groups(rows: RequestUsage[], by: Dimension, prices: Map<string, UsagePrice>, colors: Map<string, number>): Group[] {
  const rowsOf = new Map<string, RequestUsage[]>()
  for (const row of rows) {
    const members = rowsOf.get(groupKey(row, by))
    if (members === undefined) rowsOf.set(groupKey(row, by), [row])
    else members.push(row)
  }
  return [...rowsOf].map(([key, members]) => ({
    key,
    providerId: members[0]?.providerId ?? "",
    ...(by === "model" ? { modelId: members[0]?.modelId ?? "" } : {}),
    slot: colors.get(key),
    totals: totals(members, prices),
  })).sort((a, b) => b.totals.tokens - a.totals.tokens || a.key.localeCompare(b.key))
}

/** A table row of the breakdown, its figures formatted by column. */
export type BreakdownRow = {
  key: string
  slot?: number
  name: string
  detail?: string
  savings?: string
  share: number
  values: Record<string, string>
  /** Raw figures for sorting, matching `values` by column key. */
  sortValues?: Record<string, number | undefined>
}

export type Unit = "hour" | "day" | "week"
/** One column's tokens by color slot; slot 0 is "Other". */
export type TrendMetric = "tokens" | "cost" | "hitRate"
/** One trend column: tokens and USD cost stacked by color slot, and its cache hit rate in percent. */
export type Column = {
  start: number
  tokens: number
  slots: Map<number, number>
  cost: number
  costSlots: Map<number, number>
  cacheReadTokens: number
  cachePromptTokens: number
  hitRate?: number
}

/** Columns ending now: today's hours, the range's days, or for a long all-time range its weeks. */
export function columns(range: Range, rows: RequestUsage[], hours: RequestUsage[], today: string, start: number, weekStart: number, by: Dimension, colors: Map<string, number>, prices?: Map<string, UsagePrice>): { unit: Unit; columns: Column[] } {
  const end = dayNumber(today)
  const unit: Unit = range === "today" ? "hour" : end - start + 1 > DAILY_MAX ? "week" : "day"
  const first = unit === "week" ? weekOf(start, weekStart) : unit === "hour" ? 0 : start
  const last = unit === "hour" ? 23 : end
  const step = unit === "week" ? 7 : 1
  const list: Column[] = []
  for (let at = first; at <= last; at += step) list.push({ start: at, tokens: 0, slots: new Map(), cost: 0, costSlots: new Map(), cacheReadTokens: 0, cachePromptTokens: 0 })
  for (const row of unit === "hour" ? hours : rows) {
    const index = unit === "hour" ? row.hour ?? 0 : Math.floor((dayNumber(row.date) - first) / step)
    const column = list[index]
    if (column === undefined) continue
    const slot = colors.get(groupKey(row, by)) ?? 0
    column.tokens += row.tokens
    if (row.tokens > 0) column.slots.set(slot, (column.slots.get(slot) ?? 0) + row.tokens)
    const price = prices?.get(modelKey(row))
    if (price !== undefined) {
      const cost = costOf(row, price)
      column.cost += cost
      if (cost > 0) column.costSlots.set(slot, (column.costSlots.get(slot) ?? 0) + cost)
    }
    column.cacheReadTokens += row.cacheReadTokens
    column.cachePromptTokens += row.cachePromptTokens
  }
  for (const column of list) {
    if (column.cachePromptTokens > 0) {
      column.hitRate = Math.min(100, Math.max(0, column.cacheReadTokens / column.cachePromptTokens * 100))
    }
  }
  return { unit, columns: list }
}
