import { effectScope, getCurrentInstance, reactive, watch, type App } from "vue"
import type { FileMention } from "../../../mentions"
import type { DraftFile, ImageBlock } from "../../../rpc/protocol"

export type ComposerDraft = {
  text: string
  mentions: FileMention[]
  images: Array<{ id: number; url: string; block: ImageBlock }>
  pastes: Array<{ id: number; text: string }>
  files: Array<DraftFile & { id: number }>
  nextId: number
  reading: number
  sending: boolean
  error: string
}
type StoredDraft = {
  text: string
  mentions: FileMention[]
  pastes: Array<{ id: number; text: string }>
  files?: Array<{ id: number; name: string; text: string }>
  updatedAt: number
}
type Store = {
  drafts: Map<string, ComposerDraft>
  kept: Map<string, object>
  stops: Map<string, () => void>
  persisted: Record<string, StoredDraft>
  dirty: Set<string>
  present: Record<string, boolean>
  timer?: ReturnType<typeof setTimeout>
  scope: ReturnType<typeof effectScope>
}
const applications = new WeakMap<App, Store>()
const STORAGE_KEY = "lacus.composer-drafts.v1"
const PERSIST_DEBOUNCE_MS = 300
const MAX_STORED_DRAFTS = 80
const MAX_STORED_PASTE_BYTES = 128 * 1024
const MAX_STORED_FILE_BYTES = 128 * 1024

export function createComposerDraft(): ComposerDraft {
  return reactive({ text: "", mentions: [], images: [], pastes: [], files: [], nextId: 0, reading: 0, sending: false, error: "" })
}

function localStore(): Storage | undefined {
  try {
    const value = globalThis.localStorage as Storage | undefined
    if (value === undefined || value === null) return undefined
    if (typeof value.getItem !== "function" || typeof value.setItem !== "function") return undefined
    return value
  } catch {
    return undefined
  }
}

function isMention(value: unknown): value is FileMention {
  if (typeof value !== "object" || value === null) return false
  const record = value as Record<string, unknown>
  return typeof record.label === "string" && record.label !== "" && typeof record.path === "string" && record.path !== ""
}

function isPaste(value: unknown): value is { id: number; text: string } {
  if (typeof value !== "object" || value === null) return false
  const record = value as Record<string, unknown>
  return typeof record.id === "number" && Number.isInteger(record.id) && record.id >= 0 && typeof record.text === "string"
}

function isStoredFile(value: unknown): value is { id: number; name: string; text: string } {
  if (typeof value !== "object" || value === null) return false
  const record = value as Record<string, unknown>
  return typeof record.id === "number" && Number.isInteger(record.id) && record.id >= 0
    && typeof record.name === "string" && record.name !== ""
    && typeof record.text === "string"
}

function storedDraft(value: unknown): StoredDraft | undefined {
  if (typeof value !== "object" || value === null || Array.isArray(value)) return undefined
  const record = value as Record<string, unknown>
  if (typeof record.text !== "string") return undefined
  if (!Array.isArray(record.mentions) || !record.mentions.every(isMention)) return undefined
  if (!Array.isArray(record.pastes) || !record.pastes.every(isPaste)) return undefined
  if (record.files !== undefined && (!Array.isArray(record.files) || !record.files.every(isStoredFile))) return undefined
  if (typeof record.updatedAt !== "number" || !Number.isFinite(record.updatedAt)) return undefined
  const files = record.files?.map((file) => ({ id: file.id, name: file.name, text: file.text }))
  return {
    text: record.text,
    mentions: record.mentions.map((mention) => ({ label: mention.label, path: mention.path })),
    pastes: record.pastes.map((paste) => ({ id: paste.id, text: paste.text })),
    ...(files !== undefined && files.length > 0 ? { files } : {}),
    updatedAt: record.updatedAt,
  }
}

const encoder = new TextEncoder()
function utf8ByteLength(text: string): number {
  return encoder.encode(text).length
}

function isQuotaExceeded(cause: unknown): boolean {
  if (typeof cause !== "object" || cause === null) return false
  const error = cause as { name?: unknown; code?: unknown }
  return error.name === "QuotaExceededError" || error.name === "NS_ERROR_DOM_QUOTA_REACHED" || error.code === 22 || error.code === 1014
}

function storablePastes(pastes: ReadonlyArray<{ id: number; text: string }>): Array<{ id: number; text: string }> {
  const stored: Array<{ id: number; text: string }> = []
  let bytes = 0
  for (const paste of pastes) {
    const size = utf8ByteLength(paste.text)
    if (bytes + size > MAX_STORED_PASTE_BYTES) continue
    stored.push({ id: paste.id, text: paste.text })
    bytes += size
  }
  return stored
}

function storableFiles(files: ReadonlyArray<DraftFile & { id: number }>): Array<{ id: number; name: string; text: string }> {
  const stored: Array<{ id: number; name: string; text: string }> = []
  let bytes = 0
  for (const file of files) {
    if (file.pdfBase64 !== undefined || file.officeBase64 !== undefined) continue
    const size = utf8ByteLength(file.name) + utf8ByteLength(file.text)
    if (bytes + size > MAX_STORED_FILE_BYTES) continue
    stored.push({ id: file.id, name: file.name, text: file.text })
    bytes += size
  }
  return stored
}

function pruneStored(record: Record<string, StoredDraft>, present?: Record<string, boolean>): void {
  const entries = Object.entries(record)
  if (entries.length <= MAX_STORED_DRAFTS) return
  entries.sort((left, right) => right[1].updatedAt - left[1].updatedAt || left[0].localeCompare(right[0]))
  for (const [key] of entries.slice(MAX_STORED_DRAFTS)) {
    delete record[key]
    if (present !== undefined) delete present[key]
  }
}

function readStored(): Record<string, StoredDraft> {
  const storage = localStore()
  if (storage === undefined) return {}
  try {
    const raw = storage.getItem(STORAGE_KEY)
    if (raw === null || raw === "") return {}
    const parsed: unknown = JSON.parse(raw)
    if (typeof parsed !== "object" || parsed === null || Array.isArray(parsed)) return {}
    const result: Record<string, StoredDraft> = {}
    for (const [key, value] of Object.entries(parsed as Record<string, unknown>)) {
      if (key === "") continue
      const draft = storedDraft(value)
      if (draft === undefined) continue
      if (draft.text.trim() === "" && draft.mentions.length === 0 && draft.pastes.length === 0 && (draft.files?.length ?? 0) === 0) continue
      result[key] = draft
    }
    pruneStored(result)
    return result
  } catch {
    return {}
  }
}

function materializeDirty(store: Store): void {
  if (store.dirty.size === 0) return
  const now = Date.now()
  for (const key of store.dirty) {
    const draft = store.drafts.get(key)
    if (draft === undefined) continue
    const files = storableFiles(draft.files)
    const empty = draft.text.trim() === "" && draft.mentions.length === 0 && draft.pastes.length === 0 && files.length === 0
    if (empty) {
      delete store.persisted[key]
      delete store.present[key]
      continue
    }
    store.persisted[key] = {
      text: draft.text,
      mentions: draft.mentions.map((mention) => ({ label: mention.label, path: mention.path })),
      pastes: storablePastes(draft.pastes),
      ...(files.length > 0 ? { files } : {}),
      updatedAt: now,
    }
  }
  store.dirty.clear()
  pruneStored(store.persisted, store.present)
}

function writeStored(store: Store): void {
  clearTimeout(store.timer)
  store.timer = undefined
  materializeDirty(store)
  const storage = localStore()
  if (storage === undefined) return
  try {
    if (Object.keys(store.persisted).length === 0 && typeof storage.removeItem === "function") {
      storage.removeItem(STORAGE_KEY)
      return
    }
    storage.setItem(STORAGE_KEY, JSON.stringify(store.persisted))
    return
  } catch (cause) {
    if (!isQuotaExceeded(cause)) return
  }
  const entries = Object.entries(store.persisted)
    .map(([key, draft]) => ({ key, bytes: utf8ByteLength(JSON.stringify({ [key]: draft })) }))
    .sort((left, right) => right.bytes - left.bytes)
  for (const entry of entries) {
    delete store.persisted[entry.key]
    delete store.present[entry.key]
    try {
      if (Object.keys(store.persisted).length === 0 && typeof storage.removeItem === "function") {
        storage.removeItem(STORAGE_KEY)
        return
      }
      storage.setItem(STORAGE_KEY, JSON.stringify(store.persisted))
      return
    } catch (cause) {
      if (!isQuotaExceeded(cause)) return
    }
  }
}

function scheduleWrite(store: Store): void {
  clearTimeout(store.timer)
  store.timer = setTimeout(() => writeStored(store), PERSIST_DEBOUNCE_MS)
}

function persistDraft(store: Store, key: string, draft: ComposerDraft): void {
  const hasTextFiles = draft.files.some((file) => file.pdfBase64 === undefined && file.officeBase64 === undefined)
  const empty = draft.text.trim() === "" && draft.mentions.length === 0 && draft.pastes.length === 0 && !hasTextFiles
  if (empty) {
    store.dirty.delete(key)
    if (!(key in store.persisted) && !store.present[key]) return
    delete store.persisted[key]
    delete store.present[key]
    // Clearing a draft removes its stored item at once, so a reload cannot bring it back.
    writeStored(store)
    return
  }
  store.present[key] = true
  store.dirty.add(key)
  scheduleWrite(store)
}

function hydrateDraft(draft: ComposerDraft, stored: StoredDraft): void {
  draft.text = stored.text
  draft.mentions = stored.mentions.map((mention) => ({ ...mention }))
  draft.pastes = stored.pastes.map((paste) => ({ ...paste }))
  draft.files = (stored.files ?? []).map((file) => ({ ...file }))
  const maxPasteId = draft.pastes.reduce((max, paste) => Math.max(max, paste.id), 0)
  const maxFileId = draft.files.reduce((max, file) => Math.max(max, file.id), 0)
  const maxId = Math.max(maxPasteId, maxFileId)
  if (maxId >= draft.nextId) draft.nextId = maxId
}

function createStore(): Store {
  const persisted = readStored()
  const present = reactive<Record<string, boolean>>({})
  for (const key of Object.keys(persisted)) present[key] = true
  return { drafts: new Map(), kept: new Map(), stops: new Map(), persisted, dirty: new Set(), present, scope: effectScope(true) }
}

export function useComposerDrafts() {
  const app = getCurrentInstance()!.appContext.app
  let store = applications.get(app)
  if (!store) {
    store = createStore()
    applications.set(app, store)
  }
  const { drafts, kept, persisted, present } = store
  return {
    get(key: string): ComposerDraft {
      let draft = drafts.get(key)
      if (!draft) {
        draft = createComposerDraft()
        const stored = persisted[key]
        if (stored !== undefined) hydrateDraft(draft, stored)
        drafts.set(key, draft)
        const current = draft
        const stop = store!.scope.run(() => watch(
          () => [current.text, current.mentions, current.pastes, current.files] as const,
          () => persistDraft(store!, key, current),
          { deep: true, flush: "sync" },
        ))
        if (stop !== undefined) store!.stops.set(key, stop)
      }
      return draft
    },
    /** Whether `key` currently holds a persisted or unsent draft; reactive for sidebar badges. */
    hasDraft(key: string): boolean {
      return present[key] === true
    },
    /**
     * What a Session's prompt cards, queue editor, `/btw` answer and transcript hold while another
     * page shows, under a `session:<id>:` key: made reactive on first use and kept as drafts are.
     */
    keep<T extends object>(key: string, create: () => T): T {
      let value = kept.get(key) as T | undefined
      if (!value) { value = reactive(create()) as T; kept.set(key, value) }
      return value
    },
    forget(key: string): void {
      kept.delete(key)
    },
    discardSession(sessionId: string): void {
      const prefix = `session:${sessionId}:`
      for (const records of [drafts, kept]) for (const key of records.keys()) if (key.startsWith(prefix)) records.delete(key)
      for (const key of store!.dirty) if (key.startsWith(prefix)) store!.dirty.delete(key)
      for (const [key, stop] of store!.stops) {
        if (!key.startsWith(prefix)) continue
        stop()
        store!.stops.delete(key)
      }
      let removed = false
      for (const key of Object.keys(persisted)) {
        if (!key.startsWith(prefix)) continue
        delete persisted[key]
        removed = true
      }
      for (const key of Object.keys(present)) {
        if (!key.startsWith(prefix)) continue
        delete present[key]
        removed = true
      }
      if (removed) writeStored(store!)
    },
  }
}
