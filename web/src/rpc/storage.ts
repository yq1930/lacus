/** Readers of the `storage.*` management replies (docs/design/web-workspace.md §4.22). */
import { arr, bool, num, obj, optStr, str, type Json } from "./read-core"

/** What the product home holds, by what it is for. */
export const STORAGE_PARTS = ["history", "files", "output", "worktrees", "scratch", "logs", "program", "other"] as const
export type StoragePart = typeof STORAGE_PARTS[number]

export type StorageSession = { sessionId: string; title?: string; archived: boolean; updatedAt: number }
/** A worktree the Web workspace created; `repository` is absent once the folder is no longer a worktree, `changed` when Git could not say. */
export type StorageWorktree = { path: string; repository?: string; branch?: string; bytes: number; changed?: number; modifiedAt?: number; sessions: StorageSession[] }
/** The folder of a Session started without one. */
export type StorageFolder = { path: string; bytes: number; modifiedAt?: number; sessions: StorageSession[] }
export type LargeSession = StorageSession & { cwd: string; bytes: number }
export type StorageUsage = {
  home: string
  /** The walk ran out of time or was stopped: the sizes are at least these. */
  partial: boolean
  disk?: { available: number; total: number }
  parts: Record<StoragePart, number>
  worktrees: StorageWorktree[]
  scratch: StorageFolder[]
  sessions: { count: number; archived: number; largest: LargeSession[] }
}

function optNum(source: Json, key: string, at: string): number | undefined {
  return source[key] === undefined || source[key] === null ? undefined : num(source, key, at)
}

function session(value: unknown, at: string): StorageSession {
  const source = obj(value, at)
  const title = optStr(source, "title", at)
  return { sessionId: str(source, "sessionId", at), ...(title === undefined ? {} : { title }), archived: bool(source, "archived", at), updatedAt: num(source, "updatedAt", at) }
}

function sessions(source: Json, at: string): StorageSession[] {
  return arr(source.sessions, `${at}.sessions`).map((item, index) => session(item, `${at}.sessions[${index}]`))
}

function worktree(value: unknown, at: string): StorageWorktree {
  const source = obj(value, at)
  const found: StorageWorktree = { path: str(source, "path", at), bytes: num(source, "bytes", at), sessions: sessions(source, at) }
  const repository = optStr(source, "repository", at)
  const branch = optStr(source, "branch", at)
  const changed = optNum(source, "changed", at)
  const modifiedAt = optNum(source, "modifiedAt", at)
  if (repository !== undefined) found.repository = repository
  if (branch !== undefined) found.branch = branch
  if (changed !== undefined) found.changed = changed
  if (modifiedAt !== undefined) found.modifiedAt = modifiedAt
  return found
}

function folder(value: unknown, at: string): StorageFolder {
  const source = obj(value, at)
  const modifiedAt = optNum(source, "modifiedAt", at)
  return { path: str(source, "path", at), bytes: num(source, "bytes", at), ...(modifiedAt === undefined ? {} : { modifiedAt }), sessions: sessions(source, at) }
}

export function readStorageUsage(value: unknown): StorageUsage {
  const at = "storage.usage"
  const source = obj(value, at)
  const parts = obj(source.parts, `${at}.parts`)
  const disk = source.disk === undefined || source.disk === null ? undefined : obj(source.disk, `${at}.disk`)
  const summary = obj(source.sessions, `${at}.sessions`)
  return {
    home: str(source, "home", at),
    partial: bool(source, "partial", at),
    ...(disk === undefined ? {} : { disk: { available: num(disk, "available", `${at}.disk`), total: num(disk, "total", `${at}.disk`) } }),
    parts: Object.fromEntries(STORAGE_PARTS.map((part) => [part, num(parts, part, `${at}.parts`)])) as Record<StoragePart, number>,
    worktrees: arr(source.worktrees, `${at}.worktrees`).map((item, index) => worktree(item, `${at}.worktrees[${index}]`)),
    scratch: arr(source.scratch, `${at}.scratch`).map((item, index) => folder(item, `${at}.scratch[${index}]`)),
    sessions: {
      count: num(summary, "count", `${at}.sessions`),
      archived: num(summary, "archived", `${at}.sessions`),
      largest: arr(summary.largest, `${at}.sessions.largest`).map((item, index) => {
        const where = `${at}.sessions.largest[${index}]`
        const entry = obj(item, where)
        return { ...session(item, where), cwd: str(entry, "cwd", where), bytes: num(entry, "bytes", where) }
      }),
    },
  }
}

/** Bytes as the system counts them (1 KB = 1000 bytes), one decimal below ten. */
export function formatBytes(bytes: number): string {
  if (bytes < 1000) return `${bytes} B`
  const units = ["KB", "MB", "GB", "TB"]
  let value = bytes / 1000
  let unit = 0
  while (value >= 1000 && unit < units.length - 1) {
    value /= 1000
    unit += 1
  }
  return `${value < 10 ? Math.round(value * 10) / 10 : Math.round(value)} ${units[unit]}`
}
