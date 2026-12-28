import { ref } from "vue"

export type GlobalPromptEntry = {
  text: string
  workspace?: string
  sessionId?: string
  at: number
}

const STORAGE_KEY = "lacus.prompt-history.v1"
const MAX_ENTRIES = 300
const MAX_ENTRY_CHARS = 4000

function isEntry(value: unknown): value is GlobalPromptEntry {
  if (typeof value !== "object" || value === null || Array.isArray(value)) return false
  const record = value as Record<string, unknown>
  return typeof record.text === "string" && record.text.trim() !== ""
    && typeof record.at === "number" && Number.isFinite(record.at)
    && (record.workspace === undefined || typeof record.workspace === "string")
    && (record.sessionId === undefined || typeof record.sessionId === "string")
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
      })
      if (list.length >= MAX_ENTRIES) break
    }
    return list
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

if (typeof window !== "undefined" && typeof window.addEventListener === "function") {
  window.addEventListener("storage", (event) => {
    if (event.key === STORAGE_KEY) globalPromptHistory.value = readStored()
  })
}

/** Records a sent prompt into the cross-session history ring buffer (newest first, deduped). */
export function recordPromptHistory(rawText: string, meta?: { workspace?: string; sessionId?: string }): void {
  const clipped = rawText.slice(0, MAX_ENTRY_CHARS)
  const normalized = clipped.trim()
  if (normalized === "") return
  const entry: GlobalPromptEntry = {
    text: clipped,
    ...(meta?.workspace ? { workspace: meta.workspace } : {}),
    ...(meta?.sessionId ? { sessionId: meta.sessionId } : {}),
    at: Date.now(),
  }
  const rest = globalPromptHistory.value.filter((item) => item.text.trim() !== normalized)
  const next = [entry, ...rest].slice(0, MAX_ENTRIES)
  globalPromptHistory.value = next
  writeStored(next)
}
