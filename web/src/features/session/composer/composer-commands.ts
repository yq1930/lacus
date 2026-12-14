import { computed, ref, watch, type Ref } from "vue"

/** A row of the `/` menu: a built-in command or a Skill. */
export type MenuEntry = { category: string; name: string; description?: string; argument?: string }

/** A built-in command, listed only when `available`. */
export type CommandEntry = { category: string; name: string; available: boolean }

/** The commands whose words follow them; choosing one in the menu fills `/name ` for them. */
export const ARGUMENT_COMMANDS: readonly string[] = ["branch", "goal", "loop", "effort", "init", "review", "security-review", "deep-review", "rename", "btw"]

/** The words a built-in command takes, shown after its name in the menu. */
export const COMMAND_ARGUMENTS: Readonly<Record<string, string>> = {
  branch: "<prompt>", goal: "[args]", loop: "[interval] <prompt>", effort: "[args]", init: "[focus]", review: "[focus]",
  "security-review": "[focus]", "deep-review": "[focus]", rename: "[name]", btw: "<question>", export: "[file]",
  "output-style": "[style]", retry: "[model]",
}

/**
 * The commands that open a Settings page, as Claude Code's of the same names open their panels: each
 * by the page it opens, `config` the Settings index. `/output-style` with words chooses a style instead.
 */
export const SETTINGS_COMMANDS: Readonly<Record<string, string>> = {
  config: "", agents: "agents", "output-style": "styles", memory: "memory", mcp: "mcp", hooks: "hooks",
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
export function promptCommand(message: string): PromptCommand & { words: string } | undefined {
  for (const [name, command] of Object.entries(PROMPT_COMMANDS)) {
    const words = commandWords(message, name)
    if (words !== undefined) return { ...command, words }
  }
  return undefined
}

/** `/name words` when `message` is that command, else undefined. */
export function commandWords(message: string, name: string): string | undefined {
  const match = new RegExp(`^/${name}(?:\\s+([\\s\\S]*))?$`, "i").exec(message)
  return match === null ? undefined : match[1]?.trim() ?? ""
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
  listSkills: () => (() => Promise<Array<{ name: string; description: string; argumentHint?: string }>>) | undefined
}) {
  const { text, focused, composing, dismissed } = options
  const prefix = computed(() => /^\/[\w-]*$/.test(text.value) ? text.value.slice(1).toLowerCase() : undefined)
  const skills = ref<Array<{ name: string; description: string; argumentHint?: string }>>([])
  watch(() => prefix.value !== undefined, async (typing) => {
    const list = options.listSkills()
    if (!typing || list === undefined) return
    try { skills.value = await list() } catch { skills.value = [] }
  })
  const matches = computed<MenuEntry[]>(() => {
    const typed = prefix.value
    if (typed === undefined) return []
    const commands = options.commands().filter((command) => command.available)
    // Each category's commands together, in the order the categories first appear, so a heading shows once.
    const categories = [...new Set(commands.map((command) => command.category))]
    commands.sort((left, right) => categories.indexOf(left.category) - categories.indexOf(right.category))
    const skillEntries = skills.value.filter((skill) => !COMMAND_SKILLS.has(skill.name)).map((skill) => ({ category: "skill", name: skill.name, description: skill.description, argument: skill.argumentHint }))
    return [...commands, ...skillEntries].filter((entry) => entry.name.toLowerCase().startsWith(typed))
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
    move: (step: 1 | -1) => { active.value = (active.value + step + matches.value.length) % matches.value.length },
  }
}
