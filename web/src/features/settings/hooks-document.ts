/** The user's hook document (Hooks A.1) as the Hooks page reads and edits it. */
import type { HookEntry, HookState } from "../../rpc/general-settings"

type Json = Record<string, unknown>
type Group = { matcher?: string | null; hooks: Json[] }

/** Where a handler sits in the user's document. */
export type HookPlace = { event: string; group: number; index: number }
/** One handler of the user's document, with its group's matcher and the state the catalog lists for it. */
export type HookRow = HookPlace & {
  matcher: string | undefined
  type: string | undefined
  command: string | undefined
  timeout: number | undefined
  onFailure: "continue" | "block"
  async: boolean
  state: HookState
}
/** `timeout` is a number once typed into the number field, and "" when empty. */
export type HookDraft = { event: string; matcher: string; command: string; timeout: string | number; onFailure: "continue" | "block"; async: boolean }

function isObject(value: unknown): value is Json {
  return value !== null && typeof value === "object" && !Array.isArray(value)
}
function events(document: Json): Record<string, Group[]> {
  return (isObject(document.hooks) ? document.hooks : {}) as Record<string, Group[]>
}
function clone(document: Json): Json {
  return JSON.parse(JSON.stringify(document)) as Json
}
function matcherOf(group: Group): string | undefined {
  return typeof group.matcher === "string" && group.matcher !== "" ? group.matcher : undefined
}

/** Whether an event's matcher picks tools; the others take a single value or none, so the page leaves them empty. */
export function toolEvent(event: string): boolean {
  return event === "PreToolUse" || event === "PermissionRequest" || event === "PostToolUse" || event === "PostToolUseFailure"
}
/** The timeout a handler without one gets, in seconds. */
export function defaultTimeout(event: string): number {
  return event === "UserPromptSubmit" ? 30 : 600
}

/**
 * The handlers of the user's document in document order. `hooks.catalog`
 * lists the user source's handlers in the same order, so each takes the state
 * of the entry at its position when that entry is the same handler.
 */
export function userRows(document: Json, entries: readonly HookEntry[]): HookRow[] {
  const listed = entries.filter((entry) => entry.source === "user")
  const rows: HookRow[] = []
  for (const [event, groups] of Object.entries(events(document))) {
    if (!Array.isArray(groups)) continue
    groups.forEach((group, groupIndex) => {
      const handlers = Array.isArray(group.hooks) ? group.hooks : []
      handlers.forEach((handler, index) => {
        const entry = listed[rows.length]
        const command = typeof handler.command === "string" ? handler.command : undefined
        rows.push({
          event, group: groupIndex, index,
          matcher: matcherOf(group),
          type: typeof handler.type === "string" ? handler.type : undefined,
          command,
          timeout: typeof handler.timeout === "number" ? handler.timeout : undefined,
          onFailure: handler.onFailure === "block" ? "block" : "continue",
          async: handler.async === true,
          state: entry !== undefined && entry.event === event && entry.command === command ? entry.state : "ok",
        })
      })
    })
  }
  return rows
}

/** The handler a draft describes, keeping the fields of the one it replaces that the page does not edit. */
function handlerOf(draft: HookDraft, previous: Json): Json {
  const timeout = String(draft.timeout).trim()
  return { ...previous, type: "command", command: draft.command.trim(), timeout: timeout === "" ? null : Number(timeout), onFailure: draft.onFailure === "block" ? "block" : null, async: draft.async }
}
/** Adds a handler to the event's group with the same matcher, or to a new group after the others. */
function append(byEvent: Record<string, Group[]>, event: string, matcher: string | undefined, handler: Json): void {
  const groups = byEvent[event] ??= []
  const group = groups.find((existing) => matcherOf(existing) === matcher)
  if (group) group.hooks.push(handler)
  else groups.push(matcher === undefined ? { hooks: [handler] } : { matcher, hooks: [handler] })
}
/** Drops a group left without handlers, and the event when it has no group left. */
function prune(byEvent: Record<string, Group[]>, event: string, groupIndex: number): void {
  const groups = byEvent[event]
  if (!groups) return
  if (groups[groupIndex]?.hooks.length === 0) groups.splice(groupIndex, 1)
  if (groups.length === 0) delete byEvent[event]
}
function placed(byEvent: Record<string, Group[]>, place: HookPlace): Group {
  const group = byEvent[place.event]?.[place.group]
  if (!group || !isObject(group.hooks[place.index])) throw new Error("The hook is no longer where the page read it; reload and try again.")
  return group
}

/** The document with the draft added, or written over the handler at `place`. */
export function withHandler(document: Json, draft: HookDraft, place?: HookPlace): Json {
  const next = clone(document)
  if (!isObject(next.hooks)) next.hooks = {}
  const byEvent = events(next)
  const matcher = toolEvent(draft.event) ? draft.matcher.trim() || undefined : undefined
  if (place === undefined) {
    append(byEvent, draft.event, matcher, handlerOf(draft, {}))
    return next
  }
  const group = placed(byEvent, place)
  const previous = group.hooks[place.index]!
  // A handler that keeps its event and matcher stays where it is.
  if (place.event === draft.event && (!toolEvent(draft.event) || matcherOf(group) === matcher)) {
    group.hooks[place.index] = handlerOf(draft, previous)
    return next
  }
  group.hooks.splice(place.index, 1)
  prune(byEvent, place.event, place.group)
  append(byEvent, draft.event, matcher, handlerOf(draft, previous))
  return next
}

/** The document without the handler at `place`. */
export function withoutHandler(document: Json, place: HookPlace): Json {
  const next = clone(document)
  const byEvent = events(next)
  placed(byEvent, place).hooks.splice(place.index, 1)
  prune(byEvent, place.event, place.group)
  return next
}

export function withAllDisabled(document: Json, disabled: boolean): Json {
  return { ...clone(document), disableAllHooks: disabled }
}

/** The document as a person writes it: without the empty and default fields the stored form spells out. */
export function readableDocument(document: Json): string {
  return JSON.stringify(document, (key, value: unknown) => value === null || (value === false && (key === "async" || key === "disableAllHooks")) ? undefined : value, 2)
}

/**
 * What keeps a document from being stored, at the first place it goes wrong,
 * as the fields' types in the stored form (Hooks A.1) require; none when it
 * can be stored. The service would refuse it without saying where.
 */
export function shapeProblem(document: Json): string | undefined {
  if (document.disableAllHooks !== undefined && document.disableAllHooks !== null && typeof document.disableAllHooks !== "boolean") return "disableAllHooks must be true or false"
  if (document.hooks === undefined || document.hooks === null) return undefined
  if (!isObject(document.hooks)) return "hooks must be an object keyed by event"
  for (const [event, groups] of Object.entries(document.hooks)) {
    if (!Array.isArray(groups)) return `hooks.${event} must be a list of matcher groups`
    for (const [groupIndex, group] of groups.entries()) {
      const at = `hooks.${event}[${groupIndex}]`
      if (!isObject(group)) return `${at} must be an object`
      if (group.matcher !== undefined && group.matcher !== null && typeof group.matcher !== "string") return `${at}.matcher must be text`
      if (group.hooks === undefined || group.hooks === null) continue
      if (!Array.isArray(group.hooks)) return `${at}.hooks must be a list`
      for (const [index, handler] of group.hooks.entries()) {
        const field = `${at}.hooks[${index}]`
        if (!isObject(handler)) return `${field} must be an object`
        for (const name of ["type", "command", "commandWindows"]) {
          const value = handler[name]
          if (value !== undefined && value !== null && typeof value !== "string") return `${field}.${name} must be text`
        }
        const timeout = handler.timeout
        if (timeout !== undefined && timeout !== null && !(typeof timeout === "number" && Number.isSafeInteger(timeout) && timeout >= 0)) return `${field}.timeout must be a whole number of seconds`
        if (handler.onFailure !== undefined && handler.onFailure !== null && handler.onFailure !== "continue" && handler.onFailure !== "block") return `${field}.onFailure must be "continue" or "block"`
        if (handler.async !== undefined && handler.async !== null && typeof handler.async !== "boolean") return `${field}.async must be true or false`
      }
    }
  }
  return undefined
}

/**
 * The document the user typed or pasted: a whole document, or only the
 * `hooks` object as Claude Code's settings hold it. Claude Code's
 * `$CLAUDE_PROJECT_DIR` is Lacus's `$LACUS_PROJECT_DIR` (Hooks G.3).
 */
export function pastedDocument(text: string): Json {
  const value: unknown = JSON.parse(text)
  if (!isObject(value)) throw new SyntaxError("expected a JSON object")
  const document = "hooks" in value || "disableAllHooks" in value ? value : { hooks: value }
  return JSON.parse(JSON.stringify(document).replaceAll("CLAUDE_PROJECT_DIR", "LACUS_PROJECT_DIR")) as Json
}
