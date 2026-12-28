import type { InjectionKey, Ref } from "vue"

/** The timeline's clock, a tick a second while its Session runs: what a step under way counts its time against. */
export const TIMELINE_NOW: InjectionKey<Readonly<Ref<number>>> = Symbol("timeline-now")

/**
 * Desktop `formatTimelineTimestamp`: the hover times on user messages and turn
 * footers. The date tier depends on distance from `now`:
 *
 * - under 7 local calendar days: weekday + time
 * - same year: month + day + time
 * - otherwise: year + month + day + time
 *
 * Times are 24-hour; date and time are formatted separately and joined by a space.
 */
const DAY_MS = 24 * 60 * 60 * 1000

/** The local calendar day as a day number, which daylight saving does not stretch or shorten. */
function localDayNumber(date: Date): number {
  return Date.UTC(date.getFullYear(), date.getMonth(), date.getDate()) / DAY_MS
}

export function formatTimelineTimestamp(at: Date, locale: string, now = new Date()): string {
  const timePart = new Intl.DateTimeFormat(locale, { hour: "2-digit", minute: "2-digit", hour12: false }).format(at)
  if (localDayNumber(now) - localDayNumber(at) < 7) {
    return `${new Intl.DateTimeFormat(locale, { weekday: "long" }).format(at)} ${timePart}`
  }
  const datePart = new Intl.DateTimeFormat(locale, {
    ...(at.getFullYear() === now.getFullYear() ? {} : { year: "numeric" }),
    month: "short",
    day: "numeric",
  }).format(at)
  return `${datePart} ${timePart}`
}

/** Desktop `formatRelativeTimeShort` (sidebar rows): `now`, `3m`, `4h`, `2d`. */
export function formatRelativeTimeShort(value: Date, nowMs: number = Date.now()): string {
  const diff = Math.max(0, nowMs - value.getTime())
  if (diff < 60_000) return "now"
  if (diff < 3_600_000) return `${Math.floor(diff / 60_000)}m`
  if (diff < 86_400_000) return `${Math.floor(diff / 3_600_000)}h`
  return `${Math.floor(diff / 86_400_000)}d`
}

/** A turn footer's time: now, or minutes or hours ago, in the UI language; past a day, the hover time's form. */
export function formatTurnTime(at: Date, locale: string, nowMs: number = Date.now()): string {
  const diff = Math.max(0, nowMs - at.getTime())
  const relative = new Intl.RelativeTimeFormat(locale, { numeric: "auto" })
  if (diff < 60_000) return relative.format(0, "second")
  if (diff < 3_600_000) return relative.format(-Math.floor(diff / 60_000), "minute")
  if (diff < 86_400_000) return relative.format(-Math.floor(diff / 3_600_000), "hour")
  return formatTimelineTimestamp(at, locale, new Date(nowMs))
}

/**
 * Desktop `formatElapsedSeconds`: `0.4s`, `12s`, `3m`, `3m 5s`, `1h 2m`. In Chinese the units are words
 * (`0.4 秒`, `3 分 5 秒`, `1 小时 2 分`), as the interface's other durations read.
 */
export function formatElapsedSeconds(durationMs: number, locale = "en"): string {
  const unit = locale.toLowerCase().startsWith("zh") ? { s: " 秒", m: " 分", h: " 小时" } : { s: "s", m: "m", h: "h" }
  const safeDurationMs = Math.max(durationMs, 0)
  const totalSeconds = Math.floor(safeDurationMs / 1000)
  if (totalSeconds < 60) {
    return `${totalSeconds === 0 && safeDurationMs > 0 ? Math.round(safeDurationMs / 100) / 10 : totalSeconds}${unit.s}`
  }
  if (totalSeconds < 3600) {
    const minutes = Math.floor(totalSeconds / 60)
    const seconds = totalSeconds % 60
    return seconds > 0 ? `${minutes}${unit.m} ${seconds}${unit.s}` : `${minutes}${unit.m}`
  }
  const hours = Math.floor(totalSeconds / 3600)
  const minutes = Math.floor(totalSeconds % 3600 / 60)
  return minutes > 0 ? `${hours}${unit.h} ${minutes}${unit.m}` : `${hours}${unit.h}`
}

/** A tool call's duration in one compact figure: `0.4s`, `2.3s`, `1m 12s`. */
export function formatToolDuration(durationMs: number, locale = "en"): string {
  const unit = locale.toLowerCase().startsWith("zh") ? { s: " 秒", m: " 分", h: " 小时" } : { s: "s", m: "m", h: "h" }
  const safeDurationMs = Math.max(durationMs, 0)
  if (safeDurationMs < 60_000) return `${Math.round(safeDurationMs / 100) / 10}${unit.s}`
  const totalSeconds = Math.floor(safeDurationMs / 1000)
  const minutes = Math.floor(totalSeconds / 60)
  const seconds = totalSeconds % 60
  if (minutes < 60) return seconds > 0 ? `${minutes}${unit.m} ${seconds}${unit.s}` : `${minutes}${unit.m}`
  const hours = Math.floor(minutes / 60)
  const rest = minutes % 60
  return rest > 0 ? `${hours}${unit.h} ${rest}${unit.m}` : `${hours}${unit.h}`
}
