/** Readers of the `git.*` management replies (docs/design/web-workspace.md §4.5). */
import { arr, bool, fail, num, obj, optStr, str, type Json } from "./read-core"
import type { DiffLine } from "../features/session/transcript/tool-display"

/** Where a directory lies in Git; `root` is absent outside a repository. */
export type GitPlace = { path: string; root?: string; main?: string; branch?: string }

export type GitStatus = { root: string; main: string; branch?: string; upstream?: string; ahead: number; behind: number; changed: number; managed: boolean }

export type GitCheckState = "success" | "failure" | "pending" | "skipped" | "neutral"
export type GitCheck = { name: string; state: GitCheckState; url?: string }
/** Who hosts the branch: GitHub through `gh`, or the GitLab instance in Settings, whose merge requests take this shape. */
export type GitProvider = "github" | "gitlab"
export type GitPullRequest = { provider: GitProvider; number: number; title: string; state: string; draft: boolean; url: string; base: string; head: string; review?: string; checks: GitCheck[] }
/** The branch's pull request; `null` when it has none, absent when the host cannot tell. */
export type GitPullRequestView = { provider: GitProvider } & ({ available: true; pullRequest: GitPullRequest | null } | { available: false; reason: string; message: string })
/** The end of a failed GitLab job's log, read by the service with its token. */
export type GitJobLog = { name: string; url?: string; log: string; error?: string }

export type CreatedWorktree = { path: string; branch: string }

export type GitChangedFile = { path: string; oldPath?: string; status: string; added?: number; removed?: number; binary: boolean }
export type GitChanges = { root: string; branch?: string; staged: GitChangedFile[]; unstaged: GitChangedFile[]; untracked: GitChangedFile[]; truncated: boolean }
export type GitDiff = { path: string; diff: string; truncated: boolean; binary: boolean }
export type GitCommitResult = { commit: string; summary: string }
export type GitCommitEntry = { hash: string; shortHash: string; subject: string; author: string; date: string }
export type GitCommitShow = { commit: string; diff: string; truncated: boolean }
export type GitCommitFileDiff = { path: string; binary: boolean; added: number; removed: number; lines: DiffLine[] }

const CHECK_STATES: readonly GitCheckState[] = ["success", "failure", "pending", "skipped", "neutral"]

function place(value: unknown, at: string): GitPlace {
  const source = obj(value, at)
  const found: GitPlace = { path: str(source, "path", at) }
  const root = optStr(source, "root", at)
  const main = optStr(source, "main", at)
  const branch = optStr(source, "branch", at)
  if (root !== undefined) found.root = root
  if (main !== undefined) found.main = main
  if (branch !== undefined) found.branch = branch
  return found
}

export function readPlaces(value: unknown): GitPlace[] {
  return arr(obj(value, "git.inspect").places, "git.inspect.places").map((item, index) => place(item, `git.inspect.places[${index}]`))
}

export function readGitStatus(value: unknown): GitStatus {
  const at = "git.status"
  const source = obj(value, at)
  const status: GitStatus = { root: str(source, "root", at), main: str(source, "main", at), ahead: num(source, "ahead", at), behind: num(source, "behind", at), changed: num(source, "changed", at), managed: bool(source, "managed", at) }
  const branch = optStr(source, "branch", at)
  const upstream = optStr(source, "upstream", at)
  if (branch !== undefined) status.branch = branch
  if (upstream !== undefined) status.upstream = upstream
  return status
}

function safeHttpUrl(raw: string | undefined): string | undefined {
  if (raw === undefined || raw.trim() === "") return undefined
  try {
    const parsed = new URL(raw)
    if (parsed.protocol !== "http:" && parsed.protocol !== "https:") return undefined
    if (parsed.username !== "" || parsed.password !== "") return undefined
    return parsed.href
  } catch {
    return undefined
  }
}

function check(value: unknown, at: string): GitCheck {
  const source = obj(value, at)
  const state = str(source, "state", at)
  const known = CHECK_STATES.find((item) => item === state) ?? fail(`${at}.state`, "a check state")
  const found: GitCheck = { name: str(source, "name", at), state: known }
  const url = safeHttpUrl(optStr(source, "url", at))
  if (url !== undefined) found.url = url
  return found
}

function pullRequest(source: Json, at: string, provider: GitProvider): GitPullRequest {
  const found: GitPullRequest = {
    provider,
    number: num(source, "number", at),
    title: str(source, "title", at),
    state: str(source, "state", at),
    draft: bool(source, "draft", at),
    url: safeHttpUrl(str(source, "url", at)) ?? "",
    base: str(source, "base", at),
    head: str(source, "head", at),
    checks: arr(source.checks, `${at}.checks`).map((item, index) => check(item, `${at}.checks[${index}]`)),
  }
  const review = optStr(source, "review", at)
  if (review !== undefined) found.review = review
  return found
}

export function readPullRequest(value: unknown): GitPullRequestView {
  const at = "git.pr"
  const source = obj(value, at)
  const provider: GitProvider = optStr(source, "provider", at) === "gitlab" ? "gitlab" : "github"
  if (!bool(source, "available", at)) return { provider, available: false, reason: str(source, "reason", at), message: str(source, "message", at) }
  return { provider, available: true, pullRequest: source.pullRequest === null ? null : pullRequest(obj(source.pullRequest, `${at}.pullRequest`), `${at}.pullRequest`, provider) }
}

export function readJobLogs(value: unknown): GitJobLog[] {
  const at = "git.pr.logs"
  return arr(obj(value, at).logs, `${at}.logs`).map((item, index) => {
    const where = `${at}.logs[${index}]`
    const source = obj(item, where)
    const found: GitJobLog = { name: str(source, "name", where), log: str(source, "log", where) }
    const url = safeHttpUrl(optStr(source, "url", where))
    const error = optStr(source, "error", where)
    if (url !== undefined) found.url = url
    if (error !== undefined) found.error = error
    return found
  })
}

export function readCreatedWorktree(value: unknown): CreatedWorktree {
  const source = obj(value, "git.worktree.create")
  return { path: str(source, "path", "git.worktree.create"), branch: str(source, "branch", "git.worktree.create") }
}

function changedFile(value: unknown, at: string): GitChangedFile {
  const source = obj(value, at)
  const found: GitChangedFile = { path: str(source, "path", at), status: str(source, "status", at), binary: bool(source, "binary", at) }
  const oldPath = optStr(source, "oldPath", at)
  if (oldPath !== undefined) found.oldPath = oldPath
  if (source.added !== undefined && source.added !== null) found.added = num(source, "added", at)
  if (source.removed !== undefined && source.removed !== null) found.removed = num(source, "removed", at)
  return found
}

function changedFiles(value: unknown, at: string): GitChangedFile[] {
  return arr(value, at).map((item, index) => changedFile(item, `${at}[${index}]`))
}

export function readGitChanges(value: unknown): GitChanges {
  const at = "git.changes"
  const source = obj(value, at)
  const changes: GitChanges = {
    root: str(source, "root", at),
    staged: changedFiles(source.staged, `${at}.staged`),
    unstaged: changedFiles(source.unstaged, `${at}.unstaged`),
    untracked: changedFiles(source.untracked, `${at}.untracked`),
    truncated: bool(source, "truncated", at),
  }
  const branch = optStr(source, "branch", at)
  if (branch !== undefined) changes.branch = branch
  return changes
}

export function readGitDiff(value: unknown): GitDiff {
  const at = "git.diff"
  const source = obj(value, at)
  return { path: str(source, "path", at), diff: str(source, "diff", at), truncated: bool(source, "truncated", at), binary: bool(source, "binary", at) }
}

export function readGitCommit(value: unknown): GitCommitResult {
  const at = "git.commit"
  const source = obj(value, at)
  return { commit: str(source, "commit", at), summary: str(source, "summary", at) }
}

export function readGitLog(value: unknown): GitCommitEntry[] {
  const at = "git.log"
  return arr(obj(value, at).commits, `${at}.commits`).map((item, index) => {
    const where = `${at}.commits[${index}]`
    const source = obj(item, where)
    return {
      hash: str(source, "hash", where),
      shortHash: str(source, "shortHash", where),
      subject: str(source, "subject", where),
      author: str(source, "author", where),
      date: str(source, "date", where),
    }
  })
}

export function readGitShow(value: unknown): GitCommitShow {
  const at = "git.show"
  const source = obj(value, at)
  return { commit: str(source, "commit", at), diff: str(source, "diff", at), truncated: bool(source, "truncated", at) }
}

export function readGitEmpty(value: unknown): void {
  obj(value, "reply")
}

function isDiffHeader(line: string): boolean {
  return line.startsWith("diff --git ") || line.startsWith("diff --cc ") || line.startsWith("diff --combined ")
}

/**
 * Display lines of a `git diff` unified or combined (`diff --cc`) diff: file
 * headers and hunk metadata are skipped, hunk ranges become line numbers, and a
 * gap between hunks is an omitted row counting the unchanged lines between them.
 */
export function parseGitDiff(unified: string): DiffLine[] {
  const lines: DiffLine[] = []
  const raw = unified.split("\n")
  if (raw.length > 0 && raw[raw.length - 1] === "") raw.pop()
  let oldLine = 0
  let newLine = 0
  let inHunk = false
  let combinedCols = 1
  let hunkSeen = false
  let hunkHeader: DiffLine | undefined
  let hunkPatch: string[] | undefined
  const flushHunk = (): void => {
    if (hunkHeader === undefined || hunkPatch === undefined) return
    hunkHeader.patch = hunkPatch.join("")
    hunkHeader = undefined
    hunkPatch = undefined
  }
  for (const text of raw) {
    if (isDiffHeader(text)) {
      flushHunk()
      inHunk = false
      combinedCols = 1
      continue
    }
    const hunk = /^(@{2,}) (.+?) \1(.*)$/.exec(text)
    if (hunk !== null) {
      const cols = hunk[1]!.length - 1
      const ranges = hunk[2]!
      const newMatch = cols === 1
        ? /\+(\d+)(?:,\d+)?$/.exec(ranges)
        : new RegExp(`^(?:-\\d+(?:,\\d+)? ){${cols}}\\+(\\d+)(?:,\\d+)?$`).exec(ranges)
      const oldMatch = cols === 1 ? /^-(\d+)(?:,\d+)?/.exec(ranges) : null
      if (newMatch !== null && (cols > 1 || oldMatch !== null)) {
        flushHunk()
        const nextOld = oldMatch !== null ? Number(oldMatch[1]) : 0
        const nextNew = Number(newMatch[1])
        if (hunkSeen && nextNew > newLine) lines.push({ sign: " ", text: "", omitted: nextNew - newLine })
        oldLine = nextOld
        newLine = nextNew
        inHunk = true
        combinedCols = cols
        hunkSeen = true
        const context = (hunk[3] ?? "").trim()
        const header: DiffLine = { sign: " ", text: "", header: text.trim(), ...(context === "" ? {} : { context }), patch: "" }
        lines.push(header)
        hunkHeader = header
        hunkPatch = [`${text}\n`]
        continue
      }
    }
    if (!inHunk) continue
    if (text.startsWith("\\") || text.startsWith("Binary files ")) {
      if (hunkPatch !== undefined) hunkPatch.push(`${text}\n`)
      continue
    }
    if (combinedCols > 1) {
      if (text.length < combinedCols) continue
      const prefix = text.slice(0, combinedCols)
      if (!/^[ +-]+$/.test(prefix)) continue
      if (hunkPatch !== undefined) hunkPatch.push(`${text}\n`)
      const body = text.slice(combinedCols)
      if (prefix.includes("-")) {
        lines.push({ sign: "-", text: body })
      } else if (prefix.includes("+")) {
        lines.push({ sign: "+", text: body, line: newLine })
        newLine++
      } else {
        lines.push({ sign: " ", text: body, line: newLine })
        newLine++
      }
      continue
    }
    if (hunkPatch !== undefined) hunkPatch.push(`${text}\n`)
    if (text.startsWith("+")) {
      lines.push({ sign: "+", text: text.slice(1), line: newLine })
      newLine++
    } else if (text.startsWith("-")) {
      lines.push({ sign: "-", text: text.slice(1), line: oldLine })
      oldLine++
    } else if (text.startsWith(" ")) {
      lines.push({ sign: " ", text: text.slice(1), line: newLine, oldLine })
      oldLine++
      newLine++
    }
  }
  flushHunk()
  return lines
}

function diffPath(raw: string, prefix: string): string | undefined {
  const value = raw.split("\t")[0] ?? ""
  return value !== "/dev/null" && value.startsWith(prefix) ? value.slice(prefix.length) : undefined
}

function headerDiffPath(line: string): string {
  if (line.startsWith("diff --cc ")) return line.slice("diff --cc ".length)
  if (line.startsWith("diff --combined ")) return line.slice("diff --combined ".length)
  const rest = line.startsWith("diff --git ") ? line.slice("diff --git ".length) : ""
  for (let at = 2; at < rest.length; at++) {
    if (!rest.startsWith(" b/", at)) continue
    const path = rest.slice(2, at)
    if (path === rest.slice(at + 3)) return path
  }
  const split = rest.lastIndexOf(" b/")
  return rest.startsWith("a/") && split > 2 ? rest.slice(split + 3) : rest
}

function commitFilePath(section: string): string {
  let oldPath: string | undefined
  let newPath: string | undefined
  let header = ""
  for (const line of section.split("\n")) {
    if (isDiffHeader(line)) {
      header = line
      continue
    }
    if (line.startsWith("@@") || line.startsWith("Binary files ") || line.startsWith("GIT binary patch")) break
    if (line.startsWith("+++ ")) newPath ??= diffPath(line.slice(4), "b/")
    else if (line.startsWith("--- ")) oldPath ??= diffPath(line.slice(4), "a/")
  }
  return newPath ?? oldPath ?? headerDiffPath(header)
}

function isBinaryCommitSection(section: string): boolean {
  for (const line of section.split("\n")) {
    if (line.startsWith("@@")) return false
    if (line.startsWith("Binary files ") || line.startsWith("GIT binary patch")) return true
  }
  return false
}

export function parseMultiFileGitDiff(unified: string): GitCommitFileDiff[] {
  const files: GitCommitFileDiff[] = []
  let current: string[] | undefined
  const flush = (): void => {
    if (current === undefined) return
    const section = current.join("\n")
    const lines = parseGitDiff(section)
    let added = 0
    let removed = 0
    for (const line of lines) {
      if (line.sign === "+") added++
      else if (line.sign === "-") removed++
    }
    files.push({
      path: commitFilePath(section),
      binary: isBinaryCommitSection(section),
      added,
      removed,
      lines,
    })
  }
  for (const line of unified.split("\n")) {
    if (isDiffHeader(line)) {
      flush()
      current = [line]
    } else if (current !== undefined) {
      current.push(line)
    }
  }
  flush()
  return files
}
