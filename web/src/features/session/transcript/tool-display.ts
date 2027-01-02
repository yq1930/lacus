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
  if (name === "lsp") {
    const op = typeof input.operation === "string" ? input.operation : ""
    const LSP_LABELS: Record<string, TranslationKey> = {
      goToDefinition: "tool.lspDefinition",
      findReferences: "tool.lspReferences",
      goToImplementation: "tool.lspImplementation",
      hover: "tool.lspHover",
      documentSymbol: "tool.lspSymbols",
      diagnostics: "tool.lspDiagnostics",
      workspaceSymbol: "tool.lspWorkspaceSymbol",
      incomingCalls: "tool.lspIncomingCalls",
      outgoingCalls: "tool.lspOutgoingCalls",
    }
    return { renderer: "search", labelKey: LSP_LABELS[op] ?? "tool.lsp" }
  }
  if (["read", "read_file", "write", "write_file", "edit", "edit_file", "apply_patch"].includes(name)) {
    return { renderer: "file", labelKey: NAME_LABELS[name] ?? "tool.edit" }
  }
  if (name === "todo_write") return { renderer: "generic", labelKey: "tool.todo" }
  if (name === "enter_plan_mode") return { renderer: "generic", labelKey: "tool.enterPlan" }
  if (name === "exit_plan_mode") return { renderer: "generic", labelKey: "tool.plan" }
  if (name === "mark_chapter") return { renderer: "generic", labelKey: "tool.chapter" }
  if (name === "ask_user") return { renderer: "question", labelKey: "tool.askUser" }
  if (raw.includes("web_search") || name === "websearch") return { renderer: "web", labelKey: "tool.webSearch" }
  if (raw.includes("web_fetch") || name === "webfetch") return { renderer: "web", labelKey: "tool.webFetch" }
  if (name === "browser") return { renderer: "web", labelKey: "tool.browser" }
  if (name === "computer") return { renderer: "generic", labelKey: "tool.computer" }
  if (name === "image_generate") return { renderer: "generic", labelKey: "tool.imageGenerate" }
  if (name === "image_edit") return { renderer: "generic", labelKey: "tool.imageEdit" }
  if (name === "image_enhance") return { renderer: "generic", labelKey: "tool.imageEnhance" }
  if (name === "image_understand") return { renderer: "generic", labelKey: "tool.imageUnderstand" }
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

/** Whether a tool call edits or writes a file, under its Lacus name or an alias the display names as one. */
export function fileChangeKind(toolName: string): "edit" | "write" | undefined {
  const { labelKey } = resolveToolDisplay(toolName, {})
  return labelKey === "tool.edit" ? "edit" : labelKey === "tool.write" ? "write" : undefined
}

/** The path a file tool call names, under whichever argument name its tool uses. */
export function fileChangePath(input: Record<string, unknown>): string | undefined {
  for (const key of ["path", "file_path", "filePath"]) {
    const value = input[key]
    if (typeof value === "string" && value.trim() !== "") return value
  }
  return undefined
}

/**
 * One line of a display diff: removed, added or unchanged context. `line` is its number in
 * the file — the old file for a removed line, the new one otherwise — when the diff says.
 */
export type DiffLine = {
  sign: "-" | "+" | " ";
  text: string;
  line?: number;
  oldLine?: number;
  omitted?: number;
  /** A `git diff` hunk separator row: its raw `@@ … @@` header, optional trailing symbol context, and the hunk patch. */
  header?: string;
  context?: string;
  patch?: string;
}

const DIFF_LCS_MAX_CELLS = 40_000
const DIFF_CONTEXT_LINES = 3

/** An exact line-level LCS diff with O(N) common prefix/suffix trimming and three lines of context around each change. */
export function lcsDiff(oldLines: readonly string[], newLines: readonly string[]): DiffLine[] {
  const oldTotal = oldLines.length
  const newTotal = newLines.length
  let prefix = 0
  const minTotal = Math.min(oldTotal, newTotal)
  while (prefix < minTotal && oldLines[prefix] === newLines[prefix]) prefix++
  let suffix = 0
  while (
    suffix < minTotal - prefix
    && oldLines[oldTotal - 1 - suffix] === newLines[newTotal - 1 - suffix]
  ) suffix++
  const midOldCount = oldTotal - prefix - suffix
  const midNewCount = newTotal - prefix - suffix
  if (midOldCount === 0 && midNewCount === 0) return []

  const ops: DiffLine[] = []
  const prefixContextStart = Math.max(0, prefix - DIFF_CONTEXT_LINES)
  if (prefixContextStart > 0) ops.push({ sign: " ", text: "…", omitted: prefixContextStart })
  for (let idx = prefixContextStart; idx < prefix; idx++) {
    ops.push({ sign: " ", text: oldLines[idx]!, line: idx + 1, oldLine: idx + 1 })
  }

  if (midOldCount * midNewCount <= DIFF_LCS_MAX_CELLS) {
    const stride = midNewCount + 1
    const lengths = new Uint32Array((midOldCount + 1) * stride)
    for (let i = midOldCount - 1; i >= 0; i--) {
      for (let j = midNewCount - 1; j >= 0; j--) {
        lengths[i * stride + j] = oldLines[prefix + i] === newLines[prefix + j]
          ? lengths[(i + 1) * stride + j + 1]! + 1
          : Math.max(lengths[(i + 1) * stride + j]!, lengths[i * stride + j + 1]!)
      }
    }
    const midOps: DiffLine[] = []
    let i = 0
    let j = 0
    while (i < midOldCount && j < midNewCount) {
      if (oldLines[prefix + i] === newLines[prefix + j]) {
        midOps.push({ sign: " ", text: oldLines[prefix + i]!, line: prefix + j + 1, oldLine: prefix + i + 1 })
        i++; j++
      } else if (lengths[(i + 1) * stride + j]! >= lengths[i * stride + j + 1]!) {
        midOps.push({ sign: "-", text: oldLines[prefix + i]!, line: prefix + i + 1 })
        i++
      } else {
        midOps.push({ sign: "+", text: newLines[prefix + j]!, line: prefix + j + 1 })
        j++
      }
    }
    while (i < midOldCount) { midOps.push({ sign: "-", text: oldLines[prefix + i]!, line: prefix + i + 1 }); i++ }
    while (j < midNewCount) { midOps.push({ sign: "+", text: newLines[prefix + j]!, line: prefix + j + 1 }); j++ }
    const keep = new Array<boolean>(midOps.length).fill(false)
    for (let index = 0; index < midOps.length; index++) {
      if (midOps[index]!.sign === " ") continue
      const from = Math.max(0, index - DIFF_CONTEXT_LINES)
      const to = Math.min(midOps.length - 1, index + DIFF_CONTEXT_LINES)
      for (let around = from; around <= to; around++) keep[around] = true
    }
    for (let index = 0; index < midOps.length;) {
      if (keep[index] === true) {
        ops.push(midOps[index]!)
        index++
        continue
      }
      let end = index
      while (end < midOps.length && keep[end] !== true) end++
      ops.push({ sign: " ", text: "…", omitted: end - index })
      index = end
    }
  } else {
    // Only mark the trimmed middle window when it exceeds the DP budget, never the unchanged whole file.
    for (let i = 0; i < midOldCount; i++) ops.push({ sign: "-", text: oldLines[prefix + i]!, line: prefix + i + 1 })
    for (let j = 0; j < midNewCount; j++) ops.push({ sign: "+", text: newLines[prefix + j]!, line: prefix + j + 1 })
  }

  const suffixContextCount = Math.min(suffix, DIFF_CONTEXT_LINES)
  const suffixOldStart = oldTotal - suffix
  const suffixNewStart = newTotal - suffix
  for (let offset = 0; offset < suffixContextCount; offset++) {
    ops.push({ sign: " ", text: oldLines[suffixOldStart + offset]!, line: suffixNewStart + offset + 1, oldLine: suffixOldStart + offset + 1 })
  }
  const trailingOmitted = suffix - suffixContextCount
  if (trailingOmitted > 0) ops.push({ sign: " ", text: "…", omitted: trailingOmitted })
  return ops
}

/** Display lines of an edit or a write: the tool's unified diff when it reported one, else a line-level LCS diff. */
export function diffLines(input: Record<string, unknown>, diff: string | undefined): DiffLine[] {
  if (diff !== undefined && diff !== "") {
    const lines: DiffLine[] = []
    const rawLines = diff.split("\n")
    if (rawLines.length > 0 && rawLines[rawLines.length - 1] === "") rawLines.pop()
    let oldLine: number | undefined
    let newLine: number | undefined
    let inHunk = false
    for (const raw of rawLines) {
      if (!inHunk && (raw.startsWith("---") || raw.startsWith("+++"))) continue
      if (raw.startsWith("@@")) {
        const hunk = /^@@ -(\d+)(?:,\d+)? \+(\d+)(?:,\d+)? @@/.exec(raw)
        oldLine = hunk ? Number(hunk[1]) : undefined
        newLine = hunk ? Number(hunk[2]) : undefined
        inHunk = true
        continue
      }
      if (raw.startsWith("\\")) continue
      const sign = raw.startsWith("+") ? "+" : raw.startsWith("-") ? "-" : " "
      const line = sign === "-" ? oldLine : newLine
      const previousOld = sign === "+" ? undefined : oldLine
      lines.push({ sign, text: sign === " " ? raw.replace(/^ /, "") : raw.slice(1), ...(line === undefined ? {} : { line }), ...(sign === " " && previousOld !== undefined ? { oldLine: previousOld } : {}) })
      if (sign !== "+" && oldLine !== undefined) oldLine++
      if (sign !== "-" && newLine !== undefined) newLine++
    }
    return lines
  }
  const oldText = typeof input.oldText === "string" ? input.oldText : undefined
  const newText = typeof input.newText === "string" ? input.newText : undefined
  if (oldText !== undefined && newText !== undefined) {
    return lcsDiff(oldText.split("\n"), newText.split("\n"))
  }
  if (Array.isArray(input.edits) && input.edits.length > 0) {
    const combined: DiffLine[] = []
    for (const entry of input.edits) {
      if (typeof entry !== "object" || entry === null) continue
      const hunk = entry as Record<string, unknown>
      const hunkOld = typeof hunk.oldText === "string" ? hunk.oldText : undefined
      const hunkNew = typeof hunk.newText === "string" ? hunk.newText : undefined
      if (hunkOld === undefined || hunkNew === undefined) continue
      if (combined.length > 0) combined.push({ sign: " ", text: "…", omitted: 1 })
      combined.push(...lcsDiff(hunkOld.split("\n"), hunkNew.split("\n")))
    }
    return combined
  }
  return []
}
