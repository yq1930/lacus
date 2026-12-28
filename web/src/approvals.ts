/**
 * Which extra answers a tool approval offers, following the TUI's
 * `crates/lacus-cli/src/permission.rs` (`always_command`) and `ui/prompts.rs`
 * (`grant_for`). The App Server enforces every rule and grant; these checks
 * only decide what the prompt shows.
 */
import type { ApprovalRequest } from "./rpc/protocol"
import type { CommandRule } from "./rpc/general-settings"
import type { TranslationKey } from "./i18n"

/** Characters that make a command more than one simple command. */
const COMMAND_SEPARATORS = /[;&|`()<>$\r\n]/

/** The simple command an "always allow" answer may save, or `undefined`. */
export function alwaysCommand(request: ApprovalRequest): string | undefined {
  const name = request.call.name
  if (name !== "exec" && name !== "execute" && !(name === "terminal_run" && request.call.input.action === "run")) return undefined
  const command = request.call.input.command
  if (typeof command !== "string" || COMMAND_SEPARATORS.test(command) || command.trim() === "") return undefined
  return command
}

/** The exact allow rule for a simple command: its words, one space apart. */
export function alwaysRule(command: string): CommandRule {
  return { command: command.split(/\s+/).filter((word) => word !== "").join(" "), match: "exact", decision: "allow" }
}

/** Whether `existing` already allows exactly what `rule` allows. */
export function sameRule(existing: CommandRule, rule: CommandRule): boolean {
  return existing.decision === rule.decision && existing.match === rule.match && existing.command.split(/\s+/).filter((word) => word !== "").join(" ") === rule.command
}

/**
 * The allow rules an "always allow" answer saves, or `undefined` when it saves none: the rules the
 * server proposed (ADR 026), else, from a server that proposes none, the exact rule for a simple
 * command.
 */
export function alwaysRules(request: ApprovalRequest): CommandRule[] | undefined {
  if (request.alwaysRules !== undefined) return request.alwaysRules.length > 0 ? request.alwaysRules : undefined
  const command = alwaysCommand(request)
  return command === undefined ? undefined : [alwaysRule(command)]
}

/** Whether `rules` save something other than the command as written, so the prompt names them. */
export function namesRules(request: ApprovalRequest, rules: CommandRule[]): boolean {
  const command = request.call.input.command
  const written = typeof command === "string" ? command.split(/\s+/).filter((word) => word !== "").join(" ") : ""
  return rules.length !== 1 || rules[0]!.command !== written
}

export type FileGrantRule = { path: string; kind: "file"; mode: "read" | "write" }
export type DirGrantRule = { path: string; kind: "dir"; mode: "read" | "write" }

/** The session grant a file tool's approval may add: its path, read or write. */
export function fileGrant(request: ApprovalRequest): FileGrantRule | undefined {
  const tool = request.call.name
  if (tool !== "read" && tool !== "write" && tool !== "edit") return undefined
  const path = request.call.input.path
  if (typeof path !== "string") return undefined
  return { path, kind: "file", mode: tool === "read" ? "read" : "write" }
}

/**
 * The directory grant a file tool's approval may add: the file's parent directory, when the
 * path names one (a bare file name or a path directly under a root has none). `/` and `\` both
 * separate components.
 */
export function dirGrant(request: ApprovalRequest): DirGrantRule | undefined {
  const grant = fileGrant(request)
  if (grant === undefined) return undefined
  const filePath = grant.path.replace(/[\\/]+$/u, "")
  const index = Math.max(filePath.lastIndexOf("/"), filePath.lastIndexOf("\\"))
  if (index <= 0) return undefined
  const parent = filePath.slice(0, index)
  if (parent === "" || parent === "/" || parent === "." || /^[A-Za-z]:[\\/]?$/.test(parent)) return undefined
  return { path: parent, kind: "dir", mode: grant.mode }
}

/** A compact display name for a directory grant: its last one or two directory names and a trailing slash. */
export function dirGrantLabel(grant: { path: string }): string {
  const parts = grant.path.replaceAll("\\", "/").split("/").filter((part) => part !== "" && !/^[A-Za-z]:$/.test(part))
  const tail = parts.slice(-2).join("/")
  return tail === "" ? `${grant.path.replaceAll("\\", "/")}/` : `${tail}/`
}

export type ApprovalRiskLevel = "danger" | "warning"
export type ApprovalRisk = { level: ApprovalRiskLevel; reason: TranslationKey }

type RiskRule = { reason: TranslationKey; pattern: RegExp }

const DANGER_COMMANDS: readonly RiskRule[] = [
  {
    reason: "prompt.risk.rm",
    pattern: /(?:^|[\s;&|(])rm\s+(?:-[A-Za-z]*(?:[Rr][A-Za-z]*[Ff]|[Ff][A-Za-z]*[Rr])[A-Za-z]*|-[A-Za-z]*[Rr]\s+(?:-[A-Za-z]*[Ff]|--force)|-[A-Za-z]*[Ff]\s+(?:-[A-Za-z]*[Rr]|--recursive)|--recursive\s+(?:-[A-Za-z]*[Ff]|--force)|--force\s+(?:-[A-Za-z]*[Rr]|--recursive))(?=\s|$|[;&|)])/,
  },
  {
    reason: "prompt.risk.forcePush",
    pattern: /\bgit\s+push\b[^\n;&|]*(?:\s--force(?:-with-lease)?\b|\s-[A-Za-z]*f[A-Za-z]*(?=\s|$|[;&|)]))/,
  },
  { reason: "prompt.risk.resetHard", pattern: /\bgit\s+reset\b[^\n;&|]*\s--hard\b/ },
  { reason: "prompt.risk.pipeShell", pattern: /\b(?:curl|wget)\b[^|\n]*\|\s*(?:sudo\s+)?(?:sh|bash)\b/i },
  { reason: "prompt.risk.sudo", pattern: /\bsudo\b/ },
  { reason: "prompt.risk.chmod777", pattern: /\bchmod\b[^\n;&|]*\b0?777\b/ },
  { reason: "prompt.risk.dd", pattern: /\bdd\b[^\n;&|]*\bif=/ },
  { reason: "prompt.risk.mkfs", pattern: /\bmkfs(?:\.[A-Za-z0-9_-]+)?\b/ },
]

const WARNING_COMMANDS: readonly RiskRule[] = [
  {
    reason: "prompt.risk.gitClean",
    pattern: /\bgit\s+clean\b[^\n;&|]*(?:\s-[A-Za-z]*f[A-Za-z]*(?=\s|$|[;&|)])|\s--force\b)/,
  },
  { reason: "prompt.risk.gitRestore", pattern: /\bgit\s+(?:checkout\s+--|restore\b)/ },
  {
    reason: "prompt.risk.envConfig",
    pattern: /\b(?:export|unset)\s+[A-Za-z_][A-Za-z0-9_]*\b|\bgit\s+config\b|\b(?:npm|yarn|pnpm|pip3?)\s+config\s+set\b|\bdefaults\s+write\b|\blaunchctl\s+setenv\b|\bsetx\s+[A-Za-z_]/i,
  },
]

const SENSITIVE_SYSTEM_PATH = /^(?:\/(?:etc|usr|bin|sbin|var|opt|boot|proc|sys|dev|root|library|system|applications|private\/etc|private\/var)(?:\/|$)|[a-z]:\/(?:windows|program files|programdata)(?:\/|$))/i
const SENSITIVE_HOME_PATH = /(?:^|\/)(?:\.ssh|\.aws|\.gnupg|\.kube|\.docker)(?:\/|$)|^(?:~|\$home|\/users\/[^/]+|\/home\/[^/]+)\/\.(?:config|netrc|npmrc|pypirc|gitconfig|git-credentials|bashrc|bash_profile|zshrc|zprofile|profile|env)(?:\/|$)/i
const CONFIG_FILE = /^(?:\.env(?:\..+)?|\.bashrc|\.bash_profile|\.zshrc|\.zprofile|\.profile|\.gitconfig|\.npmrc|\.pypirc|\.netrc)$/i
const WRITE_TOOLS = new Set(["write", "write_file", "edit", "edit_file", "apply_patch"])

function normalizePath(path: string): string {
  return path.trim().replaceAll("\\", "/")
}

function isSensitiveWritePath(path: string): boolean {
  const value = normalizePath(path)
  if (value === "" || /^\/dev\/(?:null|stdout|stderr|stdin)$/i.test(value)) return false
  return SENSITIVE_SYSTEM_PATH.test(value) || SENSITIVE_HOME_PATH.test(value)
}

function isConfigWritePath(path: string): boolean {
  const value = normalizePath(path)
  return CONFIG_FILE.test(value.slice(value.lastIndexOf("/") + 1))
}

function writeTargets(action: ApprovalRequest["call"]): string[] {
  const raw = action.name.trim().toLowerCase()
  const name = raw.split(/(?:__|[./\s:-])+/).filter(Boolean).at(-1) ?? raw
  if (!WRITE_TOOLS.has(name)) return []
  const paths: string[] = []
  for (const key of ["path", "file_path", "filePath"]) {
    const value = action.input[key]
    if (typeof value === "string" && value.trim() !== "") paths.push(value)
  }
  const patch = action.input.patch ?? action.input.input
  if (name === "apply_patch" && typeof patch === "string") {
    for (const match of patch.matchAll(/^\*\*\* (?:Add|Update|Delete) File:\s*(.+?)\s*$/gm)) {
      if (match[1] !== undefined && match[1] !== "") paths.push(match[1])
    }
  }
  return paths
}

function commandWriteTargets(command: string): string[] {
  const paths: string[] = []
  const pattern = /(?:^|[\s;&|])(?:\d?>>?|\btee\b(?:\s+-[A-Za-z]+)*)\s*["']?([^\s"';&|)]+)/g
  for (const match of command.matchAll(pattern)) {
    if (match[1] !== undefined) paths.push(match[1])
  }
  return paths
}

/**
 * Static, best-effort risk of an action the operator is asked to approve: high-risk
 * commands that can destroy data or take over the machine, and cautious warnings for
 * destructive Git operations, writes outside the workspace to sensitive paths, and
 * environment or configuration changes.
 */
export function approvalRisk(action: ApprovalRequest["call"]): ApprovalRisk | undefined {
  const command = typeof action.input.command === "string" ? action.input.command : ""
  if (command !== "") {
    for (const rule of DANGER_COMMANDS) {
      if (rule.pattern.test(command)) return { level: "danger", reason: rule.reason }
    }
  }
  for (const path of writeTargets(action)) {
    if (isSensitiveWritePath(path)) return { level: "warning", reason: "prompt.risk.sensitivePath" }
    if (isConfigWritePath(path)) return { level: "warning", reason: "prompt.risk.envConfig" }
  }
  if (command !== "") {
    for (const rule of WARNING_COMMANDS) {
      if (rule.pattern.test(command)) return { level: "warning", reason: rule.reason }
    }
    for (const path of commandWriteTargets(command)) {
      if (isSensitiveWritePath(path)) return { level: "warning", reason: "prompt.risk.sensitivePath" }
      if (isConfigWritePath(path)) return { level: "warning", reason: "prompt.risk.envConfig" }
    }
  }
  return undefined
}
