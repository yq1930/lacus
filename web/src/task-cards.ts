/**
 * Suggested tasks: a reply's fenced code block whose info string is `task`,
 * holding the title and the brief of separate work the model suggests for later
 * (web-workspace §4.14). The workspace draws it as a card that starts the task
 * in a new Session of the same folder; this module reads the block, keeps what
 * became of each card and starts the task.
 */
import { shallowReactive } from "vue"
import { newSessionPreset } from "./features/session/new-session-preset"
import { MAIN_BRANCH } from "./rpc/protocol"
import { useChatStore } from "./stores/chat"
import { useConnectionStore } from "./stores/connection"
import { useGitStore } from "./stores/git"
import { usePreferencesStore } from "./stores/preferences"
import { useSessionsStore } from "./stores/sessions"

/** The fence's info string that makes a code block a suggested task. */
export const TASK_LANGUAGE = "task"

export type SuggestedTask = { title: string; prompt: string }

/** The task a block holds: one JSON object with a title and a brief, both non-empty. */
export function parseTask(code: string): SuggestedTask | undefined {
  let value: unknown
  try {
    value = JSON.parse(code)
  } catch {
    return undefined
  }
  if (typeof value !== "object" || value === null || Array.isArray(value)) return undefined
  const { title, prompt } = value as { title?: unknown; prompt?: unknown }
  if (typeof title !== "string" || typeof prompt !== "string") return undefined
  const task = { title: title.replace(/\s+/g, " ").trim(), prompt: prompt.trim() }
  return task.title === "" || task.prompt === "" ? undefined : task
}

/** A card by the Session it was suggested in and its text (FNV-1a): the same task suggested again shares it. */
export function taskKey(sessionId: string, task: SuggestedTask): string {
  let hash = 0x811c9dc5
  for (const character of `${task.title}\n${task.prompt}`) {
    hash ^= character.codePointAt(0)!
    hash = Math.imul(hash, 0x01000193) >>> 0
  }
  return `${sessionId}:${hash.toString(16).padStart(8, "0")}`
}

/** What became of a card: started as the Session `session`, or, without one, set aside. */
export type TaskCardState = { at: number; session?: string }

/** Where the cards' states are kept, the latest `KEEP`, so a reply read again shows what was done with them. */
const STORAGE_KEY = "lacus.taskCards.v1"
const KEEP = 300

let cards: Map<string, TaskCardState> | undefined

function read(): Array<[string, TaskCardState]> {
  try {
    const value: unknown = JSON.parse(localStorage.getItem(STORAGE_KEY) ?? "{}")
    if (typeof value !== "object" || value === null || Array.isArray(value)) return []
    return Object.entries(value as Record<string, unknown>).flatMap(([key, entry]): Array<[string, TaskCardState]> => {
      if (typeof entry !== "object" || entry === null) return []
      const { at, session } = entry as { at?: unknown; session?: unknown }
      if (typeof at !== "number") return []
      return [[key, typeof session === "string" ? { at, session } : { at }]]
    })
  } catch {
    return []
  }
}

/** The cards' states, read once; another window's changes arrive by the storage event. */
function states(): Map<string, TaskCardState> {
  if (cards !== undefined) return cards
  const map = shallowReactive(new Map<string, TaskCardState>(read()))
  cards = map
  window.addEventListener("storage", (event) => {
    if (event.key !== STORAGE_KEY) return
    map.clear()
    for (const [key, state] of read()) map.set(key, state)
  })
  return map
}

export function taskCard(key: string): TaskCardState | undefined {
  return states().get(key)
}

/** Records what became of a card; `undefined` puts it back as suggested. */
export function setTaskCard(key: string, state: Omit<TaskCardState, "at"> | undefined): void {
  const map = states()
  if (state === undefined) map.delete(key)
  else map.set(key, { ...state, at: Date.now() })
  const kept = [...map.entries()].sort(([, left], [, right]) => right.at - left.at).slice(0, KEEP)
  try {
    localStorage.setItem(STORAGE_KEY, JSON.stringify(Object.fromEntries(kept)))
  } catch {
    // Storage full or off: the card still shows its state until the page reloads.
  }
}

/**
 * Starts a suggested task in a new Session, without leaving the page: in the
 * suggesting Session's folder (a new scratch directory for one without a
 * folder) and environment, with its model and effort, in the mode a new Session
 * starts in, titled as the card. Resolves to the new Session's id once its
 * first message is sent.
 */
export function useStartTask(): (sourceId: string, task: SuggestedTask) => Promise<string> {
  const sessions = useSessionsStore()
  const chat = useChatStore()
  const connection = useConnectionStore()
  const git = useGitStore()
  const preferences = usePreferencesStore()
  return async (sourceId, task) => {
    const source = sessions.byId.get(sourceId)
    const view = chat.views[sourceId]
    const cwd = source === undefined || sessions.isScratch(source.cwd) ? "" : source.cwd
    const environment = cwd === "" ? cwd : git.linkedMain(cwd) ?? cwd
    const model = view?.model ?? source?.model
    const sessionId = await sessions.create(cwd, model, view?.reasoningEffort, environment)
      // A model gone since the Session started: the folder's default instead.
      .catch(() => sessions.create(cwd, undefined, undefined, environment))
    await sessions.rename(sessionId, task.title).catch(() => undefined)
    if (preferences.autoCompactWindow > 0) await chat.setAutoCompact(sessionId, preferences.autoCompactWindow).catch(() => undefined)
    // Without its mode the Session still runs, in the daemon's default.
    if (connection.supports("session.permission.get") && connection.supports("session.permission.update")) await chat.setPermission(sessionId, newSessionPreset()).catch(() => undefined)
    await chat.submit(sessionId, MAIN_BRANCH, task.prompt, { images: [], pastes: [], files: [] })
    void sessions.refresh()
    return sessionId
  }
}
