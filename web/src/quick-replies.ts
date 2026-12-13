/**
 * Quick replies: a reply's fenced code block whose info string is `choices`,
 * holding the replies the user is likely to send to the question the reply ends
 * with (web-workspace §4.16). The workspace draws them as buttons under the
 * Session's latest reply; a click sends one as the user's message.
 */
import type { ComputedRef, InjectionKey } from "vue"

/** The fence's info string that makes a code block quick replies. */
export const CHOICES_LANGUAGE = "choices"

/** The most replies a block may hold; the model is asked for two to four. */
const MOST = 6
/** Longer than this, a string is not a button's words. */
const LONGEST = 200

/** The replies a block holds: a JSON array of strings, each non-empty once its spaces are folded, the repeats dropped. */
export function parseChoices(code: string): string[] | undefined {
  let value: unknown
  try {
    value = JSON.parse(code)
  } catch {
    return undefined
  }
  if (!Array.isArray(value) || value.length === 0 || value.length > MOST) return undefined
  const choices: string[] = []
  for (const item of value) {
    if (typeof item !== "string") return undefined
    const text = item.replace(/\s+/g, " ").trim()
    if (text === "" || text.length > LONGEST) return undefined
    if (!choices.includes(text)) choices.push(text)
  }
  return choices
}

/** A fenced block whose info string is `choices`, alone on its lines. */
const BLOCK = /(^|\n)[ \t]*```choices[ \t]*\n([\s\S]*?)\n[ \t]*```[ \t]*(?=\n|$)/g

/**
 * A reply's text without its quick replies, as it is copied, exported or previewed: the buttons are
 * the workspace's, not the reply's words. A block that holds no replies, which shows as code, stays.
 */
export function withoutChoices(text: string): string {
  if (!text.includes("```choices")) return text
  return text.replace(BLOCK, (block: string, lead: string, code: string) => parseChoices(code.trim()) === undefined ? block : lead).trimEnd()
}

/** How a reply's block sends one of its choices: set on the Session's latest reply while the user may answer it, unset on every other. */
export const QUICK_REPLY: InjectionKey<ComputedRef<((text: string) => Promise<void>) | undefined>> = Symbol("quick-reply")
