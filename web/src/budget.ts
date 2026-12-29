/**
 * A request's token target (`+500k`, Goal §10): the parse the composer hints
 * with, and the run folded from the `<lacus-budget>` blocks Goal's branch part
 * writes and the main line's model usage. A port of
 * `crates/lacus-goal/src/budget.rs`: the App Server decides continuations, the
 * client only shows them.
 */
import type { RawBlock, SessionEvent } from "./rpc/protocol"

const MARKER = "<lacus-budget "
/** The smallest and the largest target a message can set. */
export const MIN_TARGET = 1_000
export const MAX_TARGET = 1_000_000_000
/** A run is not continued once this share of its target is spent. */
export const REACHED_SHARE = 0.9

const UNITS = new Map([["k", 1e3], ["K", 1e3], ["m", 1e6], ["M", 1e6], ["b", 1e9], ["B", 1e9]])
const WIDE_UNITS = new Map([["万", 1e4], ["亿", 1e8]])

/** Why a run ended, as its end block names it. */
export type BudgetEnd = "reached" | "stalled" | "interrupted" | "failed"

/** The open token target of one branch. */
export type TokenTarget = {
  /** The operator message that set it. */
  input: string
  target: number
  /** Output tokens so far. */
  spent: number
  continuations: number
  /** When this client's count began, and what was spent by then: the pace's base. */
  since: number
  base: number
}

/** A timeline row a token-target block makes. */
export type BudgetNotice =
  | { phase: "start"; target: number }
  | { phase: "continuation"; target: number; spent: number; count: number }
  | { phase: "end"; reason: BudgetEnd; target: number; spent: number }

function spaces(text: string): number {
  return text.length - text.replace(/^[ \t]+/, "").length
}

function wordChar(c: string | undefined): boolean {
  return c !== undefined && /^[A-Za-z0-9_]$/.test(c)
}

/** `N` or `N.N`, spaces, a unit: the amount and the characters it took. */
function amount(text: string, wide: boolean): [number, number] | undefined {
  const digits = /^\d+(?:\.\d+)?/.exec(text)?.[0]
  if (digits === undefined) return undefined
  const gap = spaces(text.slice(digits.length))
  const unit = text[digits.length + gap]
  if (unit === undefined) return undefined
  const multiplier = UNITS.get(unit) ?? (wide ? WIDE_UNITS.get(unit) : undefined)
  if (multiplier === undefined) return undefined
  return [Number(digits) * multiplier, digits.length + gap + 1]
}

/** The characters ` tokens` or ` token` takes at the start of `text`, any case. */
function tokensWord(text: string): number | undefined {
  const gap = spaces(text)
  const rest = text.slice(gap)
  for (const word of ["tokens", "token"]) {
    if (rest.slice(0, word.length).replace(/[A-Z]/g, (c) => c.toLowerCase()) === word) return gap + word.length
  }
  return undefined
}

/** `+`, an amount and an optional `tokens` at the start of `text`: the amount and the rest. */
function signed(text: string): [number, string] | undefined {
  if (!text.startsWith("+") && !text.startsWith("＋")) return undefined
  const rest = text.slice(1)
  const found = amount(rest, true)
  if (found === undefined) return undefined
  const after = rest.slice(found[1])
  return [found[0], after.slice(tokensWord(after) ?? 0)]
}

function leading(text: string): number | undefined {
  const found = signed(text.trimStart())
  return found !== undefined && !wordChar(found[1][0]) ? found[0] : undefined
}

function trailing(text: string): number | undefined {
  let rest = text.trimEnd()
  if (/[.!?。！？]$/.test(rest)) rest = rest.slice(0, -1).trimEnd()
  const sign = Math.max(rest.lastIndexOf("+"), rest.lastIndexOf("＋"))
  if (sign === -1 || wordChar(rest[sign - 1])) return undefined
  const found = signed(rest.slice(sign))
  return found !== undefined && found[1].trim() === "" ? found[0] : undefined
}

/**
 * Masks fenced code blocks, inline backtick spans, and quoted string literals
 * with spaces (preserving length) so verbose `use/spend N tokens` checks ignore
 * code snippets and quoted examples, matching `crates/lacus-goal/src/budget.rs`.
 */
function maskCodeAndQuotes(text: string): string {
  const out: string[] = []
  let i = 0
  while (i < text.length) {
    const ch = text[i]!
    if (ch === "`") {
      let ticks = 0
      while (i + ticks < text.length && text[i + ticks] === "`") ticks++
      out.push(" ".repeat(ticks))
      i += ticks
      while (i < text.length) {
        if (text[i] === "`" && text.slice(i, i + ticks) === "`".repeat(ticks)) {
          out.push(" ".repeat(ticks))
          i += ticks
          break
        }
        out.push(text[i] === "\n" ? "\n" : " ")
        i++
      }
      continue
    }
    if (ch === "\"" || (ch === "'" && (i === 0 || !/[A-Za-z0-9]/.test(text[i - 1]!)))) {
      let end = -1
      for (let j = i + 1; j < text.length; j++) {
        if (text[j] === ch || text[j] === "\n") {
          end = j
          break
        }
      }
      if (end !== -1 && text[end] === ch) {
        const span = end - i + 1
        out.push(" ".repeat(span))
        i += span
        continue
      }
    }
    out.push(ch)
    i++
  }
  return out.join("")
}

function verbose(text: string): number | undefined {
  const masked = maskCodeAndQuotes(text)
  // ASCII lowercasing keeps every offset.
  const lower = masked.replace(/[A-Z]/g, (c) => c.toLowerCase())
  for (const verb of ["use", "spend"]) {
    for (let at = lower.indexOf(verb); at !== -1; at = lower.indexOf(verb, at + verb.length)) {
      if (wordChar(lower[at - 1])) continue
      const rest = masked.slice(at + verb.length)
      const gap = spaces(rest)
      if (gap === 0) continue
      const found = amount(rest.slice(gap), false)
      if (found === undefined) continue
      const after = rest.slice(gap + found[1])
      const word = tokensWord(after)
      if (word !== undefined && !wordChar(after[word])) return found[0]
    }
  }
  return undefined
}

/**
 * The output-token target a message sets: `+500k` at its start or end (`k`, `m`,
 * `b`, `万` or `亿`, optionally followed by `tokens`), or `use` or `spend` N `k`,
 * `m` or `b` `tokens` anywhere in it. A target outside 1,000 to 1,000,000,000
 * sets none. The same parse as the App Server's.
 */
export function parseTokenTarget(text: string): number | undefined {
  const value = leading(text) ?? trailing(text) ?? verbose(text)
  if (value === undefined) return undefined
  const whole = Math.floor(value)
  return whole >= MIN_TARGET && whole <= MAX_TARGET ? whole : undefined
}

function unescape(text: string): string {
  return text.replaceAll("&quot;", "\"").replaceAll("&gt;", ">").replaceAll("&lt;", "<").replaceAll("&amp;", "&")
}

/** A token-target block's marker attributes, when `text` is one. */
function attributes(text: string): Map<string, string> | undefined {
  if (!text.startsWith(MARKER)) return undefined
  const close = text.indexOf(">")
  if (close === -1) return undefined
  const attrs = new Map<string, string>()
  for (const match of text.slice(MARKER.length, close).matchAll(/([A-Za-z_]+)="([^"]*)"/g)) attrs.set(match[1]!, unescape(match[2]!))
  return attrs
}

function whole(value: string | undefined): number | undefined {
  const number = Number(value)
  return value !== undefined && value !== "" && Number.isSafeInteger(number) && number >= 0 ? number : undefined
}

function endReason(value: string | undefined): BudgetEnd {
  return value === "reached" || value === "stalled" || value === "interrupted" ? value : "failed"
}

/** The row a token-target block shows in the timeline, when `blocks` carry one. */
export function budgetNotice(blocks: readonly RawBlock[]): BudgetNotice | undefined {
  for (const raw of blocks) {
    const attrs = attributes(raw.text)
    const target = whole(attrs?.get("target"))
    if (attrs === undefined || target === undefined) continue
    const spent = whole(attrs.get("spent")) ?? 0
    switch (attrs.get("kind")) {
      case "start": return { phase: "start", target }
      case "continuation": return { phase: "continuation", target, spent, count: whole(attrs.get("count")) ?? 1 }
      case "end": return { phase: "end", reason: endReason(attrs.get("reason")), target, spent }
    }
  }
  return undefined
}

/**
 * The token target of one branch: a start block opens a run, a continuation
 * restates what it spent, the line's model usage adds to it, an end block or an
 * operator message that is not a steer closes it, and a branch start or a fork
 * starts over. Usage before a run's start block counts once the block names the
 * message it follows.
 */
export class BudgetFold {
  private run: TokenTarget | undefined
  /** Operator messages not taken yet. */
  private readonly operators = new Set<string>()
  /** Output since the latest operator message was taken. */
  private counting: { input: string; spent: number } | undefined

  apply(event: SessionEvent): void {
    const content = event.content
    switch (content.kind) {
      case "branch-start":
      case "session-forked":
        this.run = undefined
        this.operators.clear()
        this.counting = undefined
        break
      case "input":
        if (content.user !== undefined && content.blocks[0]?.text.startsWith("<lacus-") !== true) this.operators.add(event.id)
        break
      case "input-applied":
        if (!this.operators.delete(content.inputId)) break
        this.counting = { input: content.inputId, spent: 0 }
        if (content.mode !== "steer") this.run = undefined
        break
      case "input-deleted":
        this.operators.delete(content.inputId)
        break
      case "usage": {
        const tokens = Math.max(0, Math.round(content.usage.completionTokens))
        if (this.counting !== undefined) this.counting.spent += tokens
        if (this.run !== undefined) this.run.spent += tokens
        break
      }
      case "source-input":
        for (const raw of content.blocks) this.block(raw.text, event.createAt)
        break
    }
  }

  private block(text: string, at: number): void {
    const attrs = attributes(text)
    const target = whole(attrs?.get("target"))
    if (attrs === undefined || target === undefined) return
    const input = attrs.get("input") ?? ""
    switch (attrs.get("kind")) {
      case "start": {
        const spent = this.counting?.input === input ? this.counting.spent : 0
        this.run = { input, target, spent, continuations: 0, since: at, base: spent }
        break
      }
      case "continuation": {
        const spent = whole(attrs.get("spent")) ?? 0
        const continuations = whole(attrs.get("count")) ?? 1
        if (this.run?.input === input) Object.assign(this.run, { spent, continuations })
        else this.run = { input, target, spent, continuations, since: at, base: spent }
        break
      }
      case "end":
        if (this.run?.input === input) this.run = undefined
        break
    }
  }

  /** The open run, if the branch has one. */
  target(): TokenTarget | undefined {
    return this.run === undefined ? undefined : { ...this.run }
  }
}
