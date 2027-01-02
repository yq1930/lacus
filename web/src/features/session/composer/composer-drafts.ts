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
export type StashedDraft = {
  text: string
  mentions: FileMention[]
  images: Array<{ id: number; url: string; block: ImageBlock }>
  pastes: Array<{ id: number; text: string }>
  files: Array<DraftFile & { id: number }>
  at: number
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
  deleted: Set<string>
  hydrating: Set<string>
  present: Record<string, boolean>
  stashed: Record<string, StashedDraft | undefined>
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

function materializeDirty(store: Store): Set<string> {
  const touched = new Set<string>()
  if (store.dirty.size === 0) return touched
  const now = Date.now()
  for (const key of store.dirty) {
    const draft = store.drafts.get(key)
    if (draft === undefined) continue
    touched.add(key)
    const files = storableFiles(draft.files)
    const empty = draft.text.trim() === "" && draft.mentions.length === 0 && draft.pastes.length === 0 && files.length === 0
    if (empty) {
      delete store.persisted[key]
      delete store.present[key]
      store.deleted.add(key)
      continue
    }
    store.deleted.delete(key)
    store.persisted[key] = {
      text: draft.text,
      mentions: draft.mentions.map((mention) => ({ label: mention.label, path: mention.path })),
      pastes: storablePastes(draft.pastes),
      ...(files.length > 0 ? { files } : {}),
      updatedAt: now,
    }
  }
  store.dirty.clear()
  return touched
}

function replaceRecord(target: Record<string, StoredDraft>, next: Record<string, StoredDraft>): void {
  for (const key of Object.keys(target)) {
    if (!(key in next)) delete target[key]
  }
  for (const [key, value] of Object.entries(next)) target[key] = value
}

function syncPresent(store: Store): void {
  for (const key of Object.keys(store.present)) {
    if (!(key in store.persisted) && !store.dirty.has(key)) delete store.present[key]
  }
  for (const key of Object.keys(store.persisted)) store.present[key] = true
  for (const key of store.dirty) store.present[key] = true
}

function persistMerged(storage: Storage, merged: Record<string, StoredDraft>): boolean {
  try {
    if (Object.keys(merged).length === 0 && typeof storage.removeItem === "function") {
      storage.removeItem(STORAGE_KEY)
      return true
    }
    storage.setItem(STORAGE_KEY, JSON.stringify(merged))
    return true
  } catch (cause) {
    if (!isQuotaExceeded(cause)) return false
  }
  const entries = Object.entries(merged)
    .map(([key, draft]) => ({ key, bytes: utf8ByteLength(JSON.stringify({ [key]: draft })) }))
    .sort((left, right) => right.bytes - left.bytes)
  for (const entry of entries) {
    delete merged[entry.key]
    try {
      if (Object.keys(merged).length === 0 && typeof storage.removeItem === "function") {
        storage.removeItem(STORAGE_KEY)
        return true
      }
      storage.setItem(STORAGE_KEY, JSON.stringify(merged))
      return true
    } catch (cause) {
      if (!isQuotaExceeded(cause)) return false
    }
  }
  return false
}

function writeStored(store: Store): void {
  clearTimeout(store.timer)
  store.timer = undefined
  const storage = localStore()
  const touched = materializeDirty(store)
  if (storage === undefined) {
    pruneStored(store.persisted)
    store.deleted.clear()
    syncPresent(store)
    return
  }
  const merged = readStored()
  for (const key of store.deleted) delete merged[key]
  for (const key of touched) {
    const value = store.persisted[key]
    if (value !== undefined) merged[key] = value
    else delete merged[key]
  }
  pruneStored(merged)
  if (persistMerged(storage, merged)) {
    replaceRecord(store.persisted, merged)
  } else {
    pruneStored(store.persisted)
  }
  store.deleted.clear()
  syncPresent(store)
}

function scheduleWrite(store: Store): void {
  clearTimeout(store.timer)
  store.timer = setTimeout(() => writeStored(store), PERSIST_DEBOUNCE_MS)
}

function persistDraft(store: Store, key: string, draft: ComposerDraft): void {
  if (store.hydrating.has(key)) return
  const hasTextFiles = draft.files.some((file) => file.pdfBase64 === undefined && file.officeBase64 === undefined)
  const empty = draft.text.trim() === "" && draft.mentions.length === 0 && draft.pastes.length === 0 && !hasTextFiles
  if (empty) {
    store.dirty.delete(key)
    if (!(key in store.persisted) && !store.present[key]) return
    store.deleted.add(key)
    delete store.persisted[key]
    delete store.present[key]
    // Clearing a draft removes its stored item at once, so a reload cannot bring it back.
    writeStored(store)
    return
  }
  store.deleted.delete(key)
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

function storedEqual(a: StoredDraft | undefined, b: StoredDraft | undefined): boolean {
  if (a === b) return true
  if (a === undefined || b === undefined) return false
  return a.updatedAt === b.updatedAt
    && a.text === b.text
    && JSON.stringify(a.mentions) === JSON.stringify(b.mentions)
    && JSON.stringify(a.pastes) === JSON.stringify(b.pastes)
    && JSON.stringify(a.files ?? []) === JSON.stringify(b.files ?? [])
}

function nonStorablePastes(pastes: ReadonlyArray<{ id: number; text: string }>): Array<{ id: number; text: string }> {
  const retained: Array<{ id: number; text: string }> = []
  let bytes = 0
  for (const paste of pastes) {
    const size = utf8ByteLength(paste.text)
    if (bytes + size > MAX_STORED_PASTE_BYTES) {
      retained.push({ ...paste })
    } else {
      bytes += size
    }
  }
  return retained
}

function nonStorableFiles(files: ReadonlyArray<DraftFile & { id: number }>): Array<DraftFile & { id: number }> {
  const retained: Array<DraftFile & { id: number }> = []
  let bytes = 0
  for (const file of files) {
    if (file.pdfBase64 !== undefined || file.officeBase64 !== undefined) {
      retained.push({ ...file })
      continue
    }
    const size = utf8ByteLength(file.name) + utf8ByteLength(file.text)
    if (bytes + size > MAX_STORED_FILE_BYTES) {
      retained.push({ ...file })
    } else {
      bytes += size
    }
  }
  return retained
}

function syncCachedDraft(store: Store, key: string, draft: ComposerDraft, stored: StoredDraft | undefined): void {
  if (store.dirty.has(key) || store.deleted.has(key) || draft.sending || draft.reading > 0) return
  const retainedPastes = nonStorablePastes(draft.pastes)
  const retainedFiles = nonStorableFiles(draft.files)
  store.hydrating.add(key)
  try {
    if (stored === undefined) {
      draft.text = ""
      draft.mentions = []
      draft.pastes = retainedPastes
      draft.files = retainedFiles
    } else {
      draft.text = stored.text
      draft.mentions = stored.mentions.map((mention) => ({ ...mention }))
      const storedPastes = stored.pastes.map((paste) => ({ ...paste }))
      const storedFiles = (stored.files ?? []).map((file) => ({ ...file }))
      const usedIds = new Set<number>()
      let maxId = draft.nextId
      for (const paste of storedPastes) {
        usedIds.add(paste.id)
        if (paste.id > maxId) maxId = paste.id
      }
      for (const file of storedFiles) {
        usedIds.add(file.id)
        if (file.id > maxId) maxId = file.id
      }
      const dedupedPastes = retainedPastes.map((paste) => {
        if (!usedIds.has(paste.id)) {
          usedIds.add(paste.id)
          if (paste.id > maxId) maxId = paste.id
          return paste
        }
        const id = ++maxId
        usedIds.add(id)
        return { ...paste, id }
      })
      const dedupedFiles = retainedFiles.map((file) => {
        if (!usedIds.has(file.id)) {
          usedIds.add(file.id)
          if (file.id > maxId) maxId = file.id
          return file
        }
        const id = ++maxId
        usedIds.add(id)
        return { ...file, id }
      })
      draft.pastes = [...storedPastes, ...dedupedPastes]
      draft.files = [...storedFiles, ...dedupedFiles]
      draft.nextId = maxId
    }
  } finally {
    store.hydrating.delete(key)
  }
}

function createStore(app: App): Store {
  const persisted = readStored()
  const present = reactive<Record<string, boolean>>({})
  for (const key of Object.keys(persisted)) present[key] = true
  const store: Store = {
    drafts: new Map(),
    kept: new Map(),
    stops: new Map(),
    persisted,
    dirty: new Set(),
    deleted: new Set(),
    hydrating: new Set(),
    present,
    stashed: reactive<Record<string, StashedDraft | undefined>>({}),
    scope: effectScope(true),
  }
  const flushPending = (): void => {
    if (store.timer !== undefined || store.dirty.size > 0 || store.deleted.size > 0) writeStored(store)
  }
  let removeWindowListeners: (() => void) | undefined
  if (typeof window !== "undefined" && typeof window.addEventListener === "function") {
    const onStorage = (event: StorageEvent): void => {
      if (event.key !== null && event.key !== STORAGE_KEY) return
      const previous = { ...store.persisted }
      const latest = readStored()
      for (const key of store.deleted) delete latest[key]
      for (const key of store.dirty) {
        const local = store.persisted[key]
        if (local !== undefined) latest[key] = local
      }
      replaceRecord(store.persisted, latest)
      for (const [key, draft] of store.drafts) {
        if (!storedEqual(previous[key], latest[key])) {
          syncCachedDraft(store, key, draft, latest[key])
        }
      }
      syncPresent(store)
    }
    window.addEventListener("storage", onStorage)
    window.addEventListener("pagehide", flushPending)
    window.addEventListener("beforeunload", flushPending)
    removeWindowListeners = () => {
      window.removeEventListener("storage", onStorage)
      window.removeEventListener("pagehide", flushPending)
      window.removeEventListener("beforeunload", flushPending)
    }
  }
  if (typeof app.onUnmount === "function") {
    app.onUnmount(() => {
      flushPending()
      store.scope.stop()
      store.stops.clear()
      removeWindowListeners?.()
    })
  }
  return store
}

export function useComposerDrafts() {
  const app = getCurrentInstance()!.appContext.app
  let store = applications.get(app)
  if (!store) {
    store = createStore(app)
    applications.set(app, store)
  }
  const { drafts, kept, persisted, present, stashed } = store
  return {
    stashOf(key: string): StashedDraft | undefined {
      return stashed[key]
    },
    setStash(key: string, value: StashedDraft | undefined): void {
      if (value === undefined) {
        delete stashed[key]
        return
      }
      stashed[key] = {
        text: value.text,
        mentions: value.mentions.map((mention) => ({ ...mention })),
        images: value.images.map((image) => ({ ...image })),
        pastes: value.pastes.map((paste) => ({ ...paste })),
        files: value.files.map((file) => ({ ...file })),
        at: value.at,
      }
    },
    get(key: string): ComposerDraft {
      let draft = drafts.get(key)
      if (!draft) {
        draft = createComposerDraft()
        const stored = persisted[key]
        if (stored !== undefined) hydrateDraft(draft, stored)
        drafts.set(key, draft)
        const current = draft
        if (store!.scope.active) {
          const stop = store!.scope.run(() => watch(
            () => [current.text, current.mentions, current.pastes, current.files] as const,
            () => persistDraft(store!, key, current),
            { deep: true, flush: "sync" },
          ))
          if (stop !== undefined) store!.stops.set(key, stop)
        }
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
        store!.deleted.add(key)
        removed = true
      }
      for (const key of Object.keys(present)) {
        if (!key.startsWith(prefix)) continue
        delete present[key]
        store!.deleted.add(key)
        removed = true
      }
      for (const key of Object.keys(stashed)) {
        if (!key.startsWith(prefix)) continue
        delete stashed[key]
      }
      if (removed) writeStored(store!)
    },
  }
}
