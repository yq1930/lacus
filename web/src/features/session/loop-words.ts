import { loopDue, type Loop, type LoopEnd } from "../../repeat"

type Translate = (key: string, named: Record<string, unknown>, plural?: number) => string

/** An interval in its largest whole unit: 90 秒, 5 分钟, 2 小时, 1 天. */
export function loopInterval(seconds: number, t: Translate): string {
  for (const [unit, size] of [["day", 86_400], ["hour", 3_600], ["minute", 60]] as const) {
    if (seconds >= size && seconds % size === 0) return t(`loop.unit.${unit}`, { count: seconds / size }, seconds / size)
  }
  return t("loop.unit.second", { count: seconds }, seconds)
}

/** A time of day, with the date in front when it is not today's. */
export function loopClock(at: number, now: number, locale: string): string {
  const date = new Date(at)
  const time = date.toLocaleTimeString(locale, { hour: "2-digit", minute: "2-digit", hour12: false })
  if (date.toDateString() === new Date(now).toDateString()) return time
  return `${date.toLocaleDateString(locale, { month: "numeric", day: "numeric" })} ${time}`
}

/** How far ahead a time is, roughly: under a minute, minutes, hours, days. */
export function loopRelative(ms: number, t: Translate): string {
  const minutes = Math.round(ms / 60_000)
  if (minutes < 1) return t("loop.inUnderMinute", {})
  if (minutes < 60) return t("loop.inMinutes", { count: minutes }, minutes)
  const hours = Math.round(minutes / 60)
  if (hours < 48) return t("loop.inHours", { count: hours }, hours)
  const days = Math.round(hours / 24)
  return t("loop.inDays", { count: days }, days)
}

/** How a loop is timed: every so long, or by the model. */
export function loopPace(loop: Loop, t: Translate): string {
  return loop.every === undefined ? t("loop.paced", {}) : t("loop.every", { interval: loopInterval(loop.every, t) })
}

/** When the next run comes, as the loop bar and `/loop` say it. */
export function loopNext(loop: Loop, running: boolean, now: number, locale: string, t: Translate): string {
  const due = loopDue(loop)
  if (due === undefined) return t(running ? "loop.thisRun" : "loop.waitingModel", {})
  if (due <= now) return t(running ? "loop.afterTurn" : "loop.soon", {})
  return t("loop.next", { time: loopClock(due, now, locale), relative: loopRelative(due - now, t) })
}

/** Why a loop ended, as the transcript notes it. */
export function loopEndedWords(reason: LoopEnd, note: string | undefined, t: Translate): string {
  switch (reason) {
    case "user": return t("loop.ended.user", {})
    case "model": return note === undefined ? t("loop.ended.model", {}) : t("loop.ended.modelNote", { note })
    case "unscheduled": return t("loop.ended.unscheduled", {})
    case "expired": return t("loop.ended.expired", {})
  }
}
