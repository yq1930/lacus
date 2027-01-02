import { computed, inject, type ComputedRef, type InjectionKey, type Ref } from "vue"
import { getActivePinia } from "pinia"
import { usePreferencesStore } from "./stores/preferences"

/** Characters a masked secret keeps when it has at least twice as many. */
const SHOWN = 8

type Rule = { pattern: RegExp; group: number; assignment?: true }

/** The App Server masks by the same rules (`crates/lacus-app-server/src/secret_mask.rs`). */
const RULES: readonly Rule[] = [
  { pattern: /-----BEGIN [A-Z0-9 ]*PRIVATE KEY-----([\s\S]*?)(?:-----END [A-Z0-9 ]*PRIVATE KEY-----|$)/dg, group: 1 },
  { pattern: /\bsk-[A-Za-z0-9_-]{16,}/dg, group: 0 },
  { pattern: /\b[sr]k_(?:live|test)_[A-Za-z0-9]{16,}/dg, group: 0 },
  { pattern: /\bgh[pousr]_[A-Za-z0-9]{20,}/dg, group: 0 },
  { pattern: /\bgithub_pat_[A-Za-z0-9_]{20,}/dg, group: 0 },
  { pattern: /\bglpat-[A-Za-z0-9_-]{20,}/dg, group: 0 },
  { pattern: /\b(?:hf|npm|gsk)_[A-Za-z0-9]{20,}/dg, group: 0 },
  { pattern: /\b(?:pypi|pplx|tvly)-[A-Za-z0-9_-]{20,}/dg, group: 0 },
  { pattern: /\b(?:AKIA|ASIA)[A-Z0-9]{16}\b/dg, group: 0 },
  { pattern: /\bxox[abposr]-[A-Za-z0-9-]{10,}/dg, group: 0 },
  { pattern: /\bAIza[A-Za-z0-9_-]{35}/dg, group: 0 },
  { pattern: /\beyJ[A-Za-z0-9_-]{8,}\.eyJ[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{8,}/dg, group: 0 },
  { pattern: /\bbearer\s+([A-Za-z0-9._~+/-]{16,}=*)/dgi, group: 1 },
  { pattern: /\b[A-Za-z][A-Za-z0-9+.-]*:\/\/[^\s:/@]+:([^\s@/]+)@/dg, group: 1 },
  { pattern: /\b[A-Za-z0-9_.-]*?(?:password|passwd|secret|token|api[_-]?key|access[_-]?key|private[_-]?key|credentials?)[A-Za-z0-9_-]*["']?\s*(?::=|[:=])\s*(["'`]?)([^\s"'`,;&<>(){}[\]]+)/dgi, group: 2, assignment: true },
]

/** Fast pre-check covering all secret patterns so normal prose/code skips running all rules. */
const LIKELY_SECRET = /-----BEGIN |sk-|[sr]k_(?:live|test)_|gh[pousr]_|github_pat_|glpat-|(?:hf|npm|gsk)_|(?:pypi|pplx|tvly)-|AKIA|ASIA|xox[abposr]-|AIza|eyJ|bearer\s|:\/\/[^\s:/@]+:|password|passwd|secret|token|api[_-]?key|access[_-]?key|private[_-]?key|credentials?/i

/**
 * `text` with each secret masked: keys and tokens of known formats, values
 * assigned to names such as `password`, `token` or `api_key`, passwords in
 * URLs and private key blocks. A secret of at least 16 characters keeps its
 * first 8; every other character but whitespace becomes `fill`.
 */
export function maskSecrets(text: string, fill = "*"): string {
  if (text === "" || !LIKELY_SECRET.test(text)) return text
  const found: [number, number][] = []
  for (const rule of RULES) {
    for (const match of text.matchAll(rule.pattern)) {
      const span = match.indices?.[rule.group]
      if (!span || span[0] === span[1] || (rule.assignment && !assigned(text, match))) continue
      found.push([span[0], span[1]])
    }
  }
  if (found.length === 0) return text
  found.sort((a, b) => a[0] - b[0] || a[1] - b[1])
  const merged: [number, number][] = []
  for (const [start, end] of found) {
    const last = merged.at(-1)
    if (last && start <= last[1]) last[1] = Math.max(last[1], end)
    else merged.push([start, end])
  }
  let masked = ""
  let at = 0
  for (const [start, end] of merged) {
    masked += text.slice(at, start) + mask(text.slice(start, end), fill)
    at = end
  }
  return masked + text.slice(at)
}

/** Whether an assignment's value looks like a secret rather than code, as the App Server decides. */
function assigned(text: string, match: RegExpMatchArray): boolean {
  const quote = match[1] ?? ""
  const value = match[2] ?? ""
  if (/^[$%/~.@]/.test(value)) return false
  const length = [...value].length
  const digit = /[0-9]/.test(value)
  if (quote === "") return length >= 6 && digit && /[A-Za-z]/.test(value) && !value.includes(".")
  const end = (match.index ?? 0) + match[0].length
  return text.startsWith(quote, end) && ((digit && length >= 6) || length >= 12)
}

function mask(secret: string, fill: string): string {
  const characters = [...secret]
  const shown = characters.filter((character) => !/\s/.test(character)).length >= SHOWN * 2 ? SHOWN : 0
  let kept = 0
  return characters.map((character) => {
    if (/\s/.test(character)) return character
    if (kept < shown) { kept += 1; return character }
    return fill
  }).join("")
}

/** Whether the transcript masks secrets; TimelineView provides it from the reader's preference. */
export const SECRET_MASK: InjectionKey<Readonly<Ref<boolean>>> = Symbol("secret-mask")

/** Text as the transcript or detail panes show it: respects any ancestor `SECRET_MASK` override, falling back to the user's `preferences.maskSecrets` setting. */
export function useSecretMask(): ComputedRef<(text: string, fill?: string) => string> {
  const on = inject(SECRET_MASK, undefined)
  const pinia = on === undefined ? getActivePinia() : undefined
  const preferences = pinia ? usePreferencesStore(pinia) : undefined
  return computed(() => {
    const enabled = on !== undefined ? on.value : preferences?.maskSecrets === true
    return enabled ? maskSecrets : (text: string) => text
  })
}
