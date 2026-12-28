/**
 * A branch's `/loop`, folded from its own events, and the `/loop` forms. The
 * same blocks the Repeat plugin folds (Repeat §4): the web client reads no loop
 * state from the App Server.
 */
import type { RawBlock, SessionEvent } from "./rpc/protocol"

const MARKER = "<lacus-repeat "

/** The interval a timed loop takes, in seconds: one minute to one day (Repeat §2). */
export const LOOP_EVERY_MIN = 60
export const LOOP_EVERY_MAX = 86_400
/** The longest prompt a loop runs, in characters. */
export const LOOP_PROMPT_LIMIT = 4000

/** Why a loop ended, as its clear block names it. */
export type LoopEnd = "user" | "model" | "unscheduled" | "expired"

/** The loop in force on one branch. */
export type Loop = {
  prompt: string
  /** The interval in seconds; undefined when the model paces the loop. */
  every?: number
  setAt: number
  /** Runs so far; the message that set the loop is the first. */
  runs: number
  lastRunAt: number
  /** The next run the model scheduled since the latest run, and why. */
  wake?: { at: number; reason?: string }
  /** The loop ends by itself seven days after it was set. */
  expiresAt: number
}

/** What `/loop` does with the words after it. */
export type LoopRequest =
  | { form: "show" }
  | { form: "stop" }
  | { form: "set"; prompt: string; every?: number }

const LIFETIME_MS = 7 * 24 * 3_600 * 1_000

/** A Repeat block's marker attributes and its body, when `text` is one. */
function block(text: string): { attrs: Map<string, string>; body: string } | undefined {
  if (!text.startsWith(MARKER)) return undefined
  const close = text.indexOf(">")
  if (close === -1) return undefined
  const attrs = new Map<string, string>()
  for (const match of text.slice(MARKER.length, close).matchAll(/([A-Za-z_]+)="([^"]*)"/g)) attrs.set(match[1]!, unescape(match[2]!))
  const end = text.lastIndexOf("\n</lacus-repeat>")
  const body = text.slice(close + 2, end === -1 ? undefined : end)
  return { attrs, body }
}

function unescape(text: string): string {
  return text.replaceAll("&quot;", "\"").replaceAll("&gt;", ">").replaceAll("&lt;", "<").replaceAll("&amp;", "&")
}

/** The number of the loop run an input carries, when it is one. */
export function loopRun(blocks: readonly RawBlock[]): number | undefined {
  for (const raw of blocks) {
    const found = block(raw.text)
    if (found?.attrs.get("kind") !== "run") continue
    const run = Number(found.attrs.get("run"))
    return Number.isSafeInteger(run) && run > 0 ? run : undefined
  }
  return undefined
}

/**
 * How a loop ended, when an input's blocks end one; `note` is the reason the
 * model gave. The end a forked Session writes for the loop it copied shows
 * nothing: no loop ran there.
 */
export function loopEnded(blocks: readonly RawBlock[]): { reason: LoopEnd; note?: string } | undefined {
  for (const raw of blocks) {
    const found = block(raw.text)
    if (found?.attrs.get("kind") !== "loop" || found.attrs.get("op") !== "clear") continue
    const reason = found.attrs.get("reason")
    if (reason === "forked") return undefined
    const known: LoopEnd = reason === "model" || reason === "unscheduled" || reason === "expired" ? reason : "user"
    const note = found.attrs.get("note")
    return note === undefined || note === "" ? { reason: known } : { reason: known, note }
  }
  return undefined
}

/**
 * The loop of one branch: the latest set decides, a clear ends it, each run
 * moves its count and time on, a wake records the next run the model chose,
 * a set removed from the queue never started, and a branch start or a fork
 * starts over.
 */
export class RepeatFold {
  private current: Loop | undefined
  private lastRunId: string | undefined

  apply(event: SessionEvent): void {
    const content = event.content
    switch (content.kind) {
      case "branch-start":
      case "session-forked":
        this.current = undefined
        break
      case "input":
      case "source-input":
        for (const raw of content.blocks) this.add(event, raw)
        break
      case "input-deleted":
        // A withdrawn set never started its loop; a withdrawn later run is skipped, and a timed
        // loop's next one comes a full interval after the withdrawal (Repeat §4).
        if (this.current !== undefined && this.lastRunId === content.inputId) {
          if (this.current.runs === 1) this.current = undefined
          else this.current = { ...this.current, lastRunAt: event.createAt }
        }
        break
    }
  }

  loop(): Loop | undefined {
    return this.current
  }

  private add(event: SessionEvent, raw: RawBlock): void {
    const found = block(raw.text)
    if (found === undefined) return
    const { attrs, body } = found
    const kind = attrs.get("kind")
    if (kind === "loop" && attrs.get("op") === "set") {
      const at = body.indexOf("\nPrompt:\n")
      if (at === -1) return
      const every = attrs.get("every")
      const seconds = every === undefined || every === "model" ? undefined : Number(every)
      if (seconds !== undefined && !Number.isSafeInteger(seconds)) return
      this.current = {
        prompt: unescape(body.slice(at + "\nPrompt:\n".length)),
        ...(seconds === undefined ? {} : { every: seconds }),
        setAt: event.createAt,
        runs: 1,
        lastRunAt: event.createAt,
        expiresAt: event.createAt + LIFETIME_MS,
      }
      this.lastRunId = event.id
      return
    }
    if (kind === "loop" && attrs.get("op") === "clear") {
      this.current = undefined
      return
    }
    const current = this.current
    if (current === undefined) return
    if (kind === "run" && this.lastRunId !== event.id) {
      const run = Number(attrs.get("run"))
      this.current = { ...current, runs: Number.isSafeInteger(run) && run > 0 ? run : current.runs + 1, lastRunAt: event.createAt, wake: undefined }
      this.lastRunId = event.id
      return
    }
    if (kind === "wake" && current.every === undefined) {
      const at = Number(attrs.get("at"))
      if (!Number.isSafeInteger(at)) return
      const reason = /Reason: ([\s\S]*)$/.exec(body)?.[1]
      this.current = { ...current, wake: { at, ...(reason === undefined ? {} : { reason: unescape(reason) }) } }
    }
  }
}

/** When the next run is due, if it is known. */
export function loopDue(loop: Loop): number | undefined {
  if (loop.every !== undefined) return loop.lastRunAt + loop.every * 1000
  return loop.wake?.at
}

const UNITS: Record<string, number> = {
  s: 1, sec: 1, secs: 1, second: 1, seconds: 1, 秒: 1,
  m: 60, min: 60, mins: 60, minute: 60, minutes: 60, 分: 60, 分钟: 60,
  h: 3_600, hr: 3_600, hrs: 3_600, hour: 3_600, hours: 3_600, 时: 3_600, 小时: 3_600, 个小时: 3_600,
  d: 86_400, day: 86_400, days: 86_400, 天: 86_400,
}

/** Unicode scalar values, the unit the App Server's prompt limit counts. */
function charCount(text: string): number {
  return [...text].length
}

/**
 * Reads `/loop`'s words: nothing shows the loop; `stop` (or `off`, `clear`,
 * 停止) ends it; an interval such as `5m`, `2h` or `10分钟` first runs the rest
 * at that interval, and words without one run with the model choosing when.
 * An interval under a minute counts as a minute; `undefined` is a usage error
 * (no prompt after an interval, or an interval over a day).
 */
export function parseLoopRequest(words: string): LoopRequest | undefined {
  const trimmed = words.trim()
  if (trimmed === "") return { form: "show" }
  if (/^(stop|off|clear|cancel|停止|停|结束)$/i.test(trimmed)) return { form: "stop" }
  const timed = /^(\d+)\s*([a-z]+|秒|分钟|分|个小时|小时|时|天)(?=\s|$)\s*([\s\S]*)$/i.exec(trimmed)
  if (timed !== null) {
    const unit = UNITS[timed[2]!.toLowerCase()]
    if (unit !== undefined) {
      const prompt = timed[3]!.trim()
      const every = Math.max(LOOP_EVERY_MIN, Number(timed[1]) * unit)
      if (prompt === "" || every > LOOP_EVERY_MAX || charCount(prompt) > LOOP_PROMPT_LIMIT) return undefined
      return { form: "set", prompt, every }
    }
  }
  if (charCount(trimmed) > LOOP_PROMPT_LIMIT) return undefined
  return { form: "set", prompt: trimmed }
}
