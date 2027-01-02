import { computed, ref } from "vue"
import { unlinkMentions } from "../../../mentions"

export type GlobalPromptEntry = {
  text: string
  workspace?: string
  sessionId?: string
  at: number
  pinned?: boolean
}

const STORAGE_KEY = "lacus.prompt-history.v1"
const MAX_ENTRIES = 300
const MAX_ENTRY_CHARS = 4000

/** Canonical trimmed key matching the stored slice length. */
export function normalizePromptKey(rawText: string): string {
  return rawText.slice(0, MAX_ENTRY_CHARS).trim()
}

/** Plain-text key with `@file` markdown links unwrapped, truncated to the stored cap. */
export function normalizePlainPromptKey(rawText: string): string {
  return unlinkMentions(rawText).text.slice(0, MAX_ENTRY_CHARS).trim()
}

function isEntry(value: unknown): value is GlobalPromptEntry {
  if (typeof value !== "object" || value === null || Array.isArray(value)) return false
  const record = value as Record<string, unknown>
  return typeof record.text === "string" && record.text.trim() !== ""
    && typeof record.at === "number" && Number.isFinite(record.at)
    && (record.workspace === undefined || typeof record.workspace === "string")
    && (record.sessionId === undefined || typeof record.sessionId === "string")
    && (record.pinned === undefined || typeof record.pinned === "boolean")
}

function trimHistory(entries: readonly GlobalPromptEntry[]): GlobalPromptEntry[] {
  if (entries.length <= MAX_ENTRIES) return [...entries]
  const pinnedCount = entries.reduce((sum, entry) => sum + (entry.pinned ? 1 : 0), 0)
  let unpinnedRemaining = Math.max(0, MAX_ENTRIES - pinnedCount)
  const kept: GlobalPromptEntry[] = []
  for (const entry of entries) {
    if (entry.pinned) {
      kept.push(entry)
    } else if (unpinnedRemaining > 0) {
      kept.push(entry)
      unpinnedRemaining -= 1
    }
  }
  return kept
}

function readStored(): GlobalPromptEntry[] {
  try {
    if (typeof localStorage === "undefined") return []
    const parsed: unknown = JSON.parse(localStorage.getItem(STORAGE_KEY) ?? "[]")
    if (!Array.isArray(parsed)) return []
    const seen = new Set<string>()
    const list: GlobalPromptEntry[] = []
    for (const item of parsed) {
      if (!isEntry(item)) continue
      const text = item.text.slice(0, MAX_ENTRY_CHARS)
      const normalized = text.trim()
      if (normalized === "" || seen.has(normalized)) continue
      seen.add(normalized)
      list.push({
        text,
        ...(item.workspace ? { workspace: item.workspace } : {}),
        ...(item.sessionId ? { sessionId: item.sessionId } : {}),
        at: item.at,
        ...(item.pinned ? { pinned: true } : {}),
      })
    }
    return trimHistory(list)
  } catch {
    return []
  }
}

function writeStored(entries: readonly GlobalPromptEntry[]): void {
  try {
    if (typeof localStorage === "undefined") return
    localStorage.setItem(STORAGE_KEY, JSON.stringify(entries))
  } catch {
    // Best effort when storage is full or disabled.
  }
}

export const globalPromptHistory = ref<GlobalPromptEntry[]>(readStored())
export const pinnedPrompts = computed(() => globalPromptHistory.value.filter((item) => item.pinned === true))

if (typeof window !== "undefined" && typeof window.addEventListener === "function") {
  window.addEventListener("storage", (event) => {
    if (event.key === STORAGE_KEY) globalPromptHistory.value = readStored()
  })
}

/** Records a sent prompt into the cross-session history ring buffer (newest first, deduped, preserving pin). */
export function recordPromptHistory(rawText: string, meta?: { workspace?: string; sessionId?: string }): void {
  const clipped = rawText.slice(0, MAX_ENTRY_CHARS)
  const normalized = clipped.trim()
  if (normalized === "") return
  const existing = globalPromptHistory.value.find((item) => item.text.trim() === normalized)
  const entry: GlobalPromptEntry = {
    text: clipped,
    ...(meta?.workspace ? { workspace: meta.workspace } : existing?.workspace ? { workspace: existing.workspace } : {}),
    ...(meta?.sessionId ? { sessionId: meta.sessionId } : existing?.sessionId ? { sessionId: existing.sessionId } : {}),
    at: Date.now(),
    ...(existing?.pinned ? { pinned: true } : {}),
  }
  const rest = globalPromptHistory.value.filter((item) => item.text.trim() !== normalized)
  const next = trimHistory([entry, ...rest])
  globalPromptHistory.value = next
  writeStored(next)
}

/** Pins or unpins a prompt in cross-session history so it stays accessible in Ctrl+R and New Session starters. */
export function togglePinnedPrompt(rawText: string, meta?: { workspace?: string; sessionId?: string }): boolean {
  const clipped = rawText.slice(0, MAX_ENTRY_CHARS)
  const exactKey = clipped.trim()
  if (exactKey === "") return false
  const plainKey = normalizePlainPromptKey(rawText)
  let index = globalPromptHistory.value.findIndex((item) => item.text.trim() === exactKey)
  if (index < 0 && plainKey !== "") {
    index = globalPromptHistory.value.findIndex((item) => item.pinned === true && normalizePlainPromptKey(item.text) === plainKey)
  }
  let pinned: boolean
  let next: GlobalPromptEntry[]
  if (index >= 0) {
    const existing = globalPromptHistory.value[index]!
    pinned = existing.pinned !== true
    next = globalPromptHistory.value.map((item, idx) => {
      const sameEntry = idx === index || (!pinned && plainKey !== "" && item.pinned === true && normalizePlainPromptKey(item.text) === plainKey)
      if (!sameEntry) return item
      return {
        text: item.text,
        ...(item.workspace ? { workspace: item.workspace } : {}),
        ...(item.sessionId ? { sessionId: item.sessionId } : {}),
        at: item.at,
        ...(pinned ? { pinned: true } : {}),
      }
    })
  } else {
    pinned = true
    const created: GlobalPromptEntry = {
      text: clipped,
      ...(meta?.workspace ? { workspace: meta.workspace } : {}),
      ...(meta?.sessionId ? { sessionId: meta.sessionId } : {}),
      at: Date.now(),
      pinned: true,
    }
    next = trimHistory([created, ...globalPromptHistory.value])
  }
  globalPromptHistory.value = next
  writeStored(next)
  return pinned
}
