import { computed, onBeforeUnmount, ref, watch, type Ref } from "vue"

/** A row of the `/` menu: a built-in command or a Skill. */
export type MenuEntry = { category: string; name: string; description?: string; argument?: string }

/** A built-in command, listed only when `available`. */
export type CommandEntry = { category: string; name: string; available: boolean }

/** The commands whose words follow them; choosing one in the menu fills `/name ` for them. */
export const ARGUMENT_COMMANDS: readonly string[] = ["model", "branch", "goal", "loop", "effort", "tier", "init", "review", "security-review", "deep-review", "rename", "btw"]

/** The words a built-in command takes, shown after its name in the menu. */
export const COMMAND_ARGUMENTS: Readonly<Record<string, string>> = {
  model: "[model]", branch: "<prompt>", compact: "[focus]", goal: "[args]", loop: "[interval] <prompt>", effort: "[args]", tier: "[tier]", init: "[focus]", review: "[focus]",
  "security-review": "[focus]", "deep-review": "[focus]", rename: "[name]", btw: "<question>", copy: "[block]", export: "[file]",
  "output-style": "[style]", retry: "[model]", theme: "[mode]", boost: "[level]", permissions: "[mode]",
}

/**
 * The commands that open a Settings page, as Claude Code's of the same names open their panels: each
 * by the page it opens, `config` the Settings index. `/output-style` with words chooses a style instead.
 */
export const SETTINGS_COMMANDS: Readonly<Record<string, string>> = {
  config: "", boost: "agent", agents: "agents", "output-style": "styles", memory: "memory", mcp: "mcp", hooks: "hooks",
  skills: "skills", plugins: "plugins", doctor: "diagnostics", theme: "appearance",
}

type PromptCommand = { prompt: string; focus: string; skill?: string }

/**
 * The commands that send a prompt of their own as an ordinary message, with the words typed after them
 * as its focus: they work wherever the composer sends, a new Session's included. Each names the
 * message keys of its prompt and of the line that adds the focus, and the Skill its message loads
 * with a `$skill:` reference ahead of the prompt (Skills §9), if any.
 */
const PROMPT_COMMANDS: Readonly<Record<string, PromptCommand>> = {
  init: { prompt: "init.request", focus: "init.focus", skill: "init" },
  review: { prompt: "review.prompt", focus: "review.focus" },
  "security-review": { prompt: "securityReview.request", focus: "review.focus", skill: "security-review" },
  "deep-review": { prompt: "deepReview.request", focus: "review.focus", skill: "deep-review" },
}

/** The Skills a prompt command loads: the menu lists the command in place of the Skill's own row. */
export const COMMAND_SKILLS: ReadonlySet<string> = new Set(Object.values(PROMPT_COMMANDS).flatMap((command) => command.skill === undefined ? [] : [command.skill]))

/** The prompt command `message` runs, with its message keys, its Skill and the words after it, else undefined. */
export function promptCommand(message: string): PromptCommand & { name: string; words: string } | undefined {
  for (const [name, command] of Object.entries(PROMPT_COMMANDS)) {
    const words = commandWords(message, name)
    if (words !== undefined) return { ...command, name, words }
  }
  return undefined
}

/** Splits `value` into matched and unmatched runs for a case-insensitive substring `query`. */
export function highlightParts(value: string, query: string): Array<{ text: string; hit: boolean }> {
  const needle = query.trim().toLocaleLowerCase()
  if (needle === "") return [{ text: value, hit: false }]
  const lower = value.toLocaleLowerCase()
  const parts: Array<{ text: string; hit: boolean }> = []
  let last = 0
  for (let at = lower.indexOf(needle); at !== -1; at = lower.indexOf(needle, last)) {
    if (at > last) parts.push({ text: value.slice(last, at), hit: false })
    parts.push({ text: value.slice(at, at + needle.length), hit: true })
    last = at + needle.length
  }
  if (last < value.length) parts.push({ text: value.slice(last), hit: false })
  return parts.length === 0 ? [{ text: value, hit: false }] : parts
}

const RECENT_COMMANDS_KEY = "lacus-web.recentCommands.v1"
const RECENT_COMMANDS_MAX = 3
let memoryRecent: string[] = []

function normalizeRecent(value: unknown): string[] {
  return Array.isArray(value)
    ? [...new Set(value.filter((item): item is string => typeof item === "string" && item !== ""))].slice(0, RECENT_COMMANDS_MAX)
    : []
}

/** The most recently run slash commands, newest first, as kept in this browser. */
export function readRecentCommands(): string[] {
  try {
    if (typeof localStorage !== "undefined") {
      const raw = localStorage.getItem(RECENT_COMMANDS_KEY)
      if (raw !== null) {
        const stored: unknown = JSON.parse(raw)
        const normalized = normalizeRecent(stored)
        if (normalized.length > 0 || Array.isArray(stored)) memoryRecent = normalized
        return normalized
      }
    }
  } catch {
    // A disabled or full store still keeps this page's order in memory.
  }
  return [...memoryRecent]
}

/** Records `name` as the latest slash command run, keeping the three most recent. */
export function rememberRecentCommand(name: string): string[] {
  const trimmed = name.trim()
  if (trimmed === "") return readRecentCommands()
  const next = [trimmed, ...readRecentCommands().filter((item) => item !== trimmed)].slice(0, RECENT_COMMANDS_MAX)
  memoryRecent = next
  try {
    if (typeof localStorage !== "undefined") localStorage.setItem(RECENT_COMMANDS_KEY, JSON.stringify(next))
  } catch {
    // Private browsing or a full store still keeps the order in memory.
  }
  return next
}

/** An inline argument completion option shown after typing `/<command> `. */
export type CommandArgOption = {
  value: string
  label: string
  description?: string
  active?: boolean
  /** When true, Enter immediately submits `/<command> <value>`; otherwise inserts with a trailing space. */
  immediate?: boolean
}

const ARG_MENU_COMMANDS: ReadonlySet<string> = new Set(["model", "copy", "effort", "tier", "goal", "loop", "output-style", "retry", "theme", "boost", "permissions"])

/** Parses `/<command> <partialArg>` when the command supports inline argument completion (single argument token only). */
export function parseCommandArgument(text: string): { command: string; query: string } | undefined {
  const match = /^\/([a-z-]+)\s+([^\s]*)$/i.exec(text)
  if (match === null) return undefined
  const command = match[1]!.toLowerCase()
  if (!ARG_MENU_COMMANDS.has(command)) return undefined
  return { command, query: (match[2] ?? "").toLowerCase() }
}

/** Wraps `body` in a Markdown fenced code block whose backtick run never collides with `body`. */
export function fencedBlock(body: string, language: string): string {
  let maxRun = 0
  for (const match of body.matchAll(/`+/g)) {
    if (match[0].length > maxRun) maxRun = match[0].length
  }
  const fence = "`".repeat(Math.max(3, maxRun + 1))
  return `${fence}${language}\n${body}\n${fence}`
}

/** `/name words` when `message` is that command, else undefined. */
export function commandWords(message: string, name: string): string | undefined {
  const match = new RegExp(`^/${name}(?:\\s+([\\s\\S]*))?$`, "i").exec(message)
  return match === null ? undefined : match[1]?.trim() ?? ""
}

/**
 * The message a typed `/name words` stands for when `name` names one of `skills`: its `$skill:`
 * reference and the words, so the Skill loads with them as its arguments; else undefined. A Skill
 * is named by its full name, or, when only one Skill's name ends with `:name`, by that last part.
 */
export function skillMessage(message: string, skills: readonly { name: string }[]): string | undefined {
  const match = /^\/([^\s/]+)(?:\s+([\s\S]*))?$/.exec(message)
  if (match === null) return undefined
  const name = match[1]!
  const exact = skills.find((skill) => skill.name === name)
  const skill = exact ?? (() => {
    const suffix = `:${name}`
    const ending = skills.filter((candidate) => candidate.name.endsWith(suffix))
    return ending.length === 1 ? ending[0] : undefined
  })()
  if (skill === undefined) return undefined
  const words = match[2]?.trim()
  return `$skill: ${skill.name}${words ? ` ${words}` : ""}`
}

/** 0: name starts with the query, 1: name includes it, 2: description includes it. */
function matchRank(name: string, description: string, query: string): number | undefined {
  const lower = name.toLowerCase()
  if (lower.startsWith(query)) return 0
  for (let at = lower.indexOf(":"); at !== -1; at = lower.indexOf(":", at + 1)) {
    if (lower.slice(at + 1).startsWith(query)) return 0
  }
  if (lower.includes(query)) return 1
  if (description.toLowerCase().includes(query)) return 2
  return undefined
}

/**
 * The `/` menu of a composer: open for a leading `/` and a command-name prefix,
 * listing the available built-in commands and then the Skills `listSkills`
 * returns, filtered by the prefix. It stays closed while an IME composes and
 * after Escape marks the draft literal (`dismissed`). Arrow keys move the
 * highlighted row, which a new prefix resets to the first.
 */
export function useCommandMenu(options: {
  text: Ref<string>
  focused: Ref<boolean>
  composing: Ref<boolean>
  dismissed: Ref<boolean>
  commands: () => readonly CommandEntry[]
  /** The description a built-in command matches by, already translated. */
  describe?: (entry: MenuEntry) => string
  listSkills: () => (() => Promise<Array<{ name: string; description: string; argumentHint?: string }>>) | undefined
  /** The three most recently run slash commands, offered first for a bare `/`. */
  recent?: () => readonly string[]
}) {
  const { text, focused, composing, dismissed } = options
  const prefix = computed(() => /^\/[^\s/]*$/.test(text.value) ? text.value.slice(1).toLowerCase() : undefined)
  const skills = ref<Array<{ name: string; description: string; argumentHint?: string }>>([])
  let skillsSeq = 0
  let unmounted = false
  onBeforeUnmount(() => {
    unmounted = true
    ++skillsSeq
  })
  watch([() => prefix.value !== undefined, () => options.listSkills()] as const, async ([typing, list]) => {
    const seq = ++skillsSeq
    if (!typing || list === undefined) {
      skills.value = []
      return
    }
    try {
      const found = await list()
      if (unmounted || seq !== skillsSeq) return
      skills.value = found
    } catch {
      if (unmounted || seq !== skillsSeq) return
      skills.value = []
    }
  }, { immediate: true })
  const matches = computed<MenuEntry[]>(() => {
    const typed = prefix.value
    if (typed === undefined) return []
    const commands = options.commands().filter((command) => command.available)
    // Each category's commands together, in the order the categories first appear, so a heading shows once.
    const categories = [...new Set(commands.map((command) => command.category))]
    commands.sort((left, right) => categories.indexOf(left.category) - categories.indexOf(right.category))
    const skillEntries = skills.value.filter((skill) => !COMMAND_SKILLS.has(skill.name)).map((skill) => ({ category: "skill", name: skill.name, description: skill.description, argument: skill.argumentHint }))
    const entries: MenuEntry[] = [...commands, ...skillEntries]
    const ranked: Array<{ entry: MenuEntry; rank: number; order: number }> = []
    entries.forEach((entry, order) => {
      const description = entry.category === "skill" ? entry.description ?? "" : options.describe?.(entry) ?? entry.description ?? ""
      const rank = matchRank(entry.name, description, typed)
      if (rank !== undefined) ranked.push({ entry: { ...entry, description }, rank, order })
    })
    const ordered = ranked.sort((left, right) => left.rank - right.rank || left.order - right.order).map((match) => match.entry)
    if (typed !== "" || options.recent === undefined) return ordered
    const recentNames = options.recent()
    if (recentNames.length === 0) return ordered
    const byName = new Map(ordered.filter((entry) => entry.category !== "skill").map((entry) => [entry.name, entry]))
    const recentEntries: MenuEntry[] = []
    for (const name of recentNames) {
      const entry = byName.get(name)
      if (entry === undefined || recentEntries.some((item) => item.name === entry.name)) continue
      recentEntries.push({ ...entry, category: "recent" })
    }
    if (recentEntries.length === 0) return ordered
    const names = new Set(recentEntries.map((entry) => entry.name))
    return [...recentEntries, ...ordered.filter((entry) => !names.has(entry.name))]
  })
  const commandMode = computed(() => !composing.value && !dismissed.value && matches.value.length > 0)
  const open = computed(() => focused.value && commandMode.value)
  const active = ref(0)

  watch(text, () => {
    if (!text.value.startsWith("/")) dismissed.value = false
  }, { flush: "sync" })
  watch(matches, () => { active.value = 0 }, { flush: "sync" })

  return {
    matches, commandMode, open, active,
    query: prefix,
    move: (step: 1 | -1) => {
      if (matches.value.length === 0) return
      active.value = (active.value + step + matches.value.length) % matches.value.length
    },
  }
}
