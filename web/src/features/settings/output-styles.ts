/** Settings text in English and Chinese, as `useSettingsText` gives it. */
type Text = (english: string, chinese: string) => string

/** A style the choice offers: the value `output-style` stores ("" for the default), its name and what it changes. */
export type StyleOption = { value: string; name: string; note: string }

/** The built-in output styles, as Claude Code's: what each one changes in how the agent writes to you. */
export function builtInStyles(s: Text): StyleOption[] {
  return [
    { value: "", name: s("Default", "默认"), note: s("Gets the task done with short, direct replies.", "专注完成任务，回复简短直接。") },
    { value: "explanatory", name: s("Explanatory", "讲解"), note: s("Also explains the patterns and trade-offs in your code, in tip callouts.", "边做边讲解代码里的模式和取舍，写在“提示”框里。") },
    { value: "learning", name: s("Learning", "学习"), note: s("Explains as it goes and leaves small, instructive pieces of code for you to write, marked TODO(human).", "边做边讲解，并把值得动手的小段代码留给你写，标成 TODO(human)。") },
  ]
}

/** What a Claude Code output style file holds: the name and description of its front matter, and the instructions after it. */
export type StyleFile = { name: string | undefined; description: string | undefined; instructions: string }

/**
 * Reads text pasted from a Claude Code output style file (`~/.claude/output-styles/*.md`):
 * front matter between `---` lines that names the style or describes it, then the instructions.
 * Undefined for any other text, so a Markdown rule at the top of the instructions stays theirs.
 */
export function styleFile(text: string): StyleFile | undefined {
  const match = /^---[ \t]*\r?\n([\s\S]*?)\r?\n---[ \t]*(?:\r?\n|$)/.exec(text)
  if (!match) return undefined
  const [whole, header = ""] = match
  const fields = new Map<string, string>()
  for (const line of header.split(/\r?\n/)) {
    const [, key, value = ""] = /^([A-Za-z][\w-]*)[ \t]*:[ \t]*(.*)$/.exec(line) ?? []
    if (key) fields.set(key.toLowerCase(), unquoted(value.trim()))
  }
  if (!fields.has("name") && !fields.has("description")) return undefined
  return { name: fields.get("name") || undefined, description: fields.get("description") || undefined, instructions: text.slice(whole.length).trim() }
}

function unquoted(value: string): string {
  return /^(["']).*\1$/.test(value) ? value.slice(1, -1) : value
}
