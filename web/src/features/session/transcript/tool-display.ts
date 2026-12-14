import type { TranslationKey } from "../../../i18n"

/**
 * Which input panel a tool call shows (in an approval prompt or an expanded
 * timeline row) and the action label it reads. The first match wins.
 */
export type ToolRenderer = "command" | "search" | "file" | "web" | "question" | "generic"

const NAME_LABELS: Record<string, TranslationKey> = {
  read: "tool.read",
  read_file: "tool.read",
  write: "tool.write",
  write_file: "tool.write",
  edit: "tool.edit",
  edit_file: "tool.edit",
  apply_patch: "tool.edit",
  grep: "tool.grep",
  rg: "tool.grep",
  glob: "tool.glob",
}

/** The `sessions` tool's actions, which look through the operator's other Sessions. */
const SESSIONS_LABELS: Record<string, TranslationKey> = {
  list: "tool.sessionsList",
  search: "tool.sessionsSearch",
  read: "tool.sessionsRead",
}

/** Whether a label is one of the `sessions` tool's. */
export function isSessionsLabel(labelKey: TranslationKey): boolean {
  return Object.values(SESSIONS_LABELS).includes(labelKey)
}

/** The `show_pane` tool's panes, which it opens beside the conversation. */
const PANE_LABELS: Record<string, TranslationKey> = {
  changes: "tool.paneChanges",
  file: "tool.paneFile",
  terminal: "tool.paneTerminal",
  preview: "tool.panePreview",
  plan: "tool.panePlan",
  tasks: "tool.paneTasks",
  members: "tool.paneMembers",
  git: "tool.paneGit",
  details: "tool.paneDetails",
}

/** Whether a label is one of the `show_pane` tool's. */
export function isPaneLabel(labelKey: TranslationKey): boolean {
  return labelKey === "tool.showPane" || Object.values(PANE_LABELS).includes(labelKey)
}

function normalize(toolName: string): string {
  const raw = toolName.trim().toLowerCase()
  return raw.split(/(?:__|[./\s:-])+/).filter(Boolean).at(-1) ?? raw
}

export function resolveToolDisplay(toolName: string, input: Record<string, unknown>): { renderer: ToolRenderer; labelKey: TranslationKey } {
  const raw = toolName.trim().toLowerCase()
  if (raw.startsWith("mcp__")) return { renderer: "generic", labelKey: "prompt.useTool" }
  const name = normalize(toolName)
  if (["exec", "bash", "shell", "run_command", "exec_command"].includes(name)) {
    return { renderer: "command", labelKey: input.runInBackground === true ? "tool.runBackground" : "tool.run" }
  }
  if (["grep", "rg", "glob", "find", "ls", "list_files"].includes(name)) {
    const pattern = typeof input.pattern === "string" ? input.pattern : undefined
    return { renderer: "search", labelKey: name === "glob" && (!pattern || pattern === "*") ? "tool.listFiles" : NAME_LABELS[name] ?? "tool.grep" }
  }
  if (["read", "read_file", "write", "write_file", "edit", "edit_file", "apply_patch"].includes(name)) {
    return { renderer: "file", labelKey: NAME_LABELS[name] ?? "tool.edit" }
  }
  if (name === "todo_write") return { renderer: "generic", labelKey: "tool.todo" }
  if (name === "exit_plan_mode") return { renderer: "generic", labelKey: "tool.plan" }
  if (name === "mark_chapter") return { renderer: "generic", labelKey: "tool.chapter" }
  if (name === "ask_user") return { renderer: "question", labelKey: "tool.askUser" }
  if (raw.includes("web_search") || name === "websearch") return { renderer: "web", labelKey: "tool.webSearch" }
  if (raw.includes("web_fetch") || name === "webfetch") return { renderer: "web", labelKey: "tool.webFetch" }
  if (name === "browser") return { renderer: "web", labelKey: "tool.browser" }
  if (name === "computer") return { renderer: "generic", labelKey: "tool.computer" }
  if (name === "terminal") return { renderer: "generic", labelKey: input.action === "list" ? "tool.terminalList" : "tool.terminalRead" }
  if (name === "terminal_run") {
    return input.action === "run" ? { renderer: "command", labelKey: "tool.terminalRun" }
      : { renderer: "generic", labelKey: input.action === "close" ? "tool.terminalClose" : "tool.terminalStop" }
  }
  if (name === "sessions") return { renderer: "generic", labelKey: SESSIONS_LABELS[String(input.action)] ?? "tool.sessionsList" }
  if (name === "show_pane") return { renderer: "generic", labelKey: PANE_LABELS[String(input.pane)] ?? "tool.showPane" }
  if (name === "schedule_wakeup") return { renderer: "generic", labelKey: input.stop === true ? "tool.loopStop" : "tool.loopWake" }
  return { renderer: "generic", labelKey: "prompt.useTool" }
}

/**
 * One line of a display diff: removed, added or unchanged context. `line` is its number in
 * the file — the old file for a removed line, the new one otherwise — when the diff says.
 */
export type DiffLine = { sign: "-" | "+" | " "; text: string; line?: number }

/** Display lines of an edit or a write: the tool's unified diff when it reported one, else old then new text. */
export function diffLines(input: Record<string, unknown>, diff: string | undefined): DiffLine[] {
  if (diff !== undefined) {
    const lines: DiffLine[] = []
    let oldLine: number | undefined
    let newLine: number | undefined
    for (const raw of diff.split("\n")) {
      if (raw.startsWith("---") || raw.startsWith("+++")) continue
      if (raw.startsWith("@@")) {
        const hunk = /^@@ -(\d+)(?:,\d+)? \+(\d+)(?:,\d+)? @@/.exec(raw)
        oldLine = hunk ? Number(hunk[1]) : undefined
        newLine = hunk ? Number(hunk[2]) : undefined
        continue
      }
      const sign = raw.startsWith("+") ? "+" : raw.startsWith("-") ? "-" : " "
      const line = sign === "-" ? oldLine : newLine
      lines.push({ sign, text: sign === " " ? raw.replace(/^ /, "") : raw.slice(1), ...(line === undefined ? {} : { line }) })
      if (sign !== "+" && oldLine !== undefined) oldLine++
      if (sign !== "-" && newLine !== undefined) newLine++
    }
    return lines
  }
  const oldText = typeof input.oldText === "string" ? input.oldText : undefined
  const newText = typeof input.newText === "string" ? input.newText : undefined
  if (oldText === undefined || newText === undefined) return []
  return [
    ...oldText.split("\n").map((text) => ({ sign: "-" as const, text })),
    ...newText.split("\n").map((text) => ({ sign: "+" as const, text })),
  ]
}
