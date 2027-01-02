import { computed, onScopeDispose, ref, watch } from "vue"
import { defineStore } from "pinia"
import { readAck, readCreate, readRenamedTitle, readSummaries } from "../rpc/read"
import { obj, str } from "../rpc/read-core"
import { translate } from "../i18n"
import type { ModelId, SessionSummary } from "../rpc/protocol"
import { useChatStore } from "./chat"
import { useConnectionStore } from "./connection"
import { useEnvironmentsStore } from "./environments"
import { useGitStore } from "./git"
import { adopt, onStoredElsewhere } from "./storage-sync"
import { useUiStore } from "./ui"

/**
 * Sessions that share a working directory, with those in its linked worktrees: the sidebar's workspace groups.
 * `cwd` is empty for the Sessions started without a folder, each in a scratch directory of its own.
 */
export type Workspace = { cwd: string; name: string; sessions: SessionSummary[]; updatedAt: number }

const RECENT_KEY = "lacus-web.workspaces.v1"
/** The channel the pages of one workspace (windows, the quick entry box, browser tabs) tell each other the directory changed on. */
const PEERS_CHANNEL = "lacus-web.directory"
function readRecentWorkspaces(): string[] {
  try {
    const value: unknown = JSON.parse(localStorage.getItem(RECENT_KEY) ?? "[]")
    return Array.isArray(value) ? [...new Set(value.filter((item): item is string => typeof item === "string"))].slice(0, 20) : []
  } catch { return [] }
}

/** The session directory (`session.summaries`) and session creation. */
export const useSessionsStore = defineStore("sessions", () => {
  const summaries = ref<SessionSummary[]>([])
  /** Collaboration members: the Sessions Lacus started for its own work, each under a leader. */
  const members = ref<SessionSummary[]>([])
  const recentWorkspaces = ref(readRecentWorkspaces())
  watch(recentWorkspaces, (value) => { try { localStorage.setItem(RECENT_KEY, JSON.stringify(value)) } catch {} })
  onStoredElsewhere(RECENT_KEY, () => adopt(recentWorkspaces, readRecentWorkspaces()))
  /** False until the first directory reply. */
  const loaded = ref(false)
  const error = ref("")
  let refreshing: Promise<void> | undefined
  /** A mutation asked for a fresh directory while a read was in flight; that read repeats once more when it ends. */
  let refreshDirty = false
  /** `<product home>/scratch` (web-workspace.md §4.11); undefined until known, and where the service has none. */
  const scratchRoot = ref<string>()
  /**
   * The directory sends no change notification: a page that changes it tells the other pages, which read
   * it again at once instead of at their next minute's read. A read tells no one, so pages never set each
   * other off.
   */
  let peers = typeof BroadcastChannel === "function" ? new BroadcastChannel(PEERS_CHANNEL) : undefined
  let peerRead: ReturnType<typeof setTimeout> | undefined
  peers?.addEventListener("message", () => {
    clearTimeout(peerRead)
    peerRead = setTimeout(() => { if (useConnectionStore().phase === "connected") void refresh(true) }, 150)
  })
  onScopeDispose(() => {
    clearTimeout(peerRead)
    peerRead = undefined
    peers?.close()
    peers = undefined
  })
  /** Tells the other pages that the directory changed here. */
  function announce(): void {
    peers?.postMessage("changed")
  }

  /** Whether `cwd` is the scratch directory of a Session started without a folder. */
  function isScratch(cwd: string): boolean {
    const root = scratchRoot.value
    return root !== undefined && cwd.length > root.length + 1 && cwd.startsWith(root) && /[\\/]/.test(cwd[root.length]!)
  }

  const byId = computed(() => new Map([...summaries.value, ...members.value].map((session) => [session.sessionId, session])))
  watch([loaded, byId], ([isLoaded, map]) => {
    if (!isLoaded) return
    const ui = useUiStore()
    if (ui.splitSessionId !== undefined && !map.has(ui.splitSessionId)) ui.closeSplit()
    if (ui.previousSessionId !== undefined && !map.has(ui.previousSessionId)) ui.previousSessionId = undefined
  })
  /** The Sessions the sidebar and the switcher list: the operator's own, and the members where the sidebar shows them. */
  const listed = computed(() => useUiStore().sidebarShowMembers ? [...summaries.value, ...members.value] : summaries.value)

  /**
   * The recent folders, then the other workspaces by latest activity; sessions in each by latest activity.
   * A folder that only has an environment is not one: removing it from the recent folders takes it off the sidebar.
   */
  const workspaces = computed<Workspace[]>(() => {
    const git = useGitStore()
    const workspaceOf = (cwd: string) => isScratch(cwd) ? "" : git.linkedMain(cwd) ?? cwd
    const groups = new Map<string, SessionSummary[]>()
    for (const session of listed.value) {
      const cwd = workspaceOf(session.cwd)
      const group = groups.get(cwd)
      if (group === undefined) groups.set(cwd, [session])
      else group.push(session)
    }
    const saved = [...groups].map(([cwd, sessions]) => {
      sessions.sort((left, right) => right.updatedAt - left.updatedAt)
      return { cwd, name: workspaceName(cwd), sessions, updatedAt: sessions[0]!.updatedAt }
    }).sort((left, right) => right.updatedAt - left.updatedAt)
    const recentPaths = [...new Set(recentWorkspaces.value.map(workspaceOf))]
    const recent = recentPaths.map((cwd) => saved.find((workspace) => workspace.cwd === cwd) ?? { cwd, name: workspaceName(cwd), sessions: [], updatedAt: 0 })
    return [...recent, ...saved.filter((workspace) => !recentPaths.includes(workspace.cwd))]
  })

  /** The workspaces, then the folders kept only by an environment, by name: the folders a folder picker offers. */
  const folders = computed<Workspace[]>(() => {
    const known = new Set(workspaces.value.map((workspace) => workspace.cwd))
    const kept = useEnvironmentsStore().list.filter((environment) => !known.has(environment.folder))
      .map((environment) => ({ cwd: environment.folder, name: environment.name, sessions: [], updatedAt: 0 }))
      .sort((left, right) => left.name.localeCompare(right.name))
    return [...workspaces.value, ...kept]
  })

  /** Asks for the scratch root until the service names one. */
  async function findScratchRoot(): Promise<void> {
    const connection = useConnectionStore()
    if (scratchRoot.value !== undefined || !connection.supports("scratch.root")) return
    try {
      scratchRoot.value = await connection.client.call("scratch.root", {}, (value) => str(obj(value, "scratch.root"), "root", "scratch.root"))
      // A scratch directory remembered before the root was known stands for no folder.
      if (recentWorkspaces.value.some(isScratch)) recentWorkspaces.value = [...new Set(recentWorkspaces.value.map((path) => isScratch(path) ? "" : path))]
    } catch { /* without a product home there are no scratch directories */ }
  }

  /** Reloads the directory; concurrent callers share one request. */
  function refresh(force = false): Promise<void> {
    const connection = useConnectionStore()
    if (refreshing !== undefined) {
      if (force) refreshDirty = true
      return refreshing
    }
    const runningOverrides = new Map<string, boolean>()
    // The scratch root comes with the first directory, so no scratch Session is listed as a workspace.
    const load = async (): Promise<void> => {
      try {
        do {
          refreshDirty = false
          runningOverrides.clear()
          activeRunningOverrides = runningOverrides
          await Promise.all([connection.client.call("session.summaries", connection.supports("session.archive") ? { archived: false } : {}, readSummaries), findScratchRoot()])
            .then(([list]) => {
              const kept = list.map((session) => {
                const current = byId.value.get(session.sessionId)
                const withTitle = current && (current.titleRevision ?? -1) > (session.titleRevision ?? -1)
                  ? { ...session, title: current.title, titleRevision: current.titleRevision } : session
                const override = runningOverrides.get(session.sessionId)
                return override !== undefined && override !== withTitle.running
                  ? { ...withTitle, running: override } : withTitle
              })
              // A team member is listed under its leader's Members view, and among the Sessions only where the operator asks.
              summaries.value = kept.filter((session) => session.parentSessionId === undefined)
              members.value = kept.filter((session) => session.parentSessionId !== undefined)
              loaded.value = true
              error.value = ""
              void useGitStore().inspect([...list.map((session) => session.cwd), ...recentWorkspaces.value.filter((cwd) => cwd !== "")])
            })
            .catch((cause: unknown) => {
              error.value = cause instanceof Error ? cause.message : String(cause)
            })
        } while (refreshDirty)
      } finally {
        activeRunningOverrides = undefined
        refreshing = undefined
      }
    }
    refreshing = load()
    return refreshing
  }

  /**
   * Creates a session in `cwd` (an absolute directory), or with an empty `cwd` in a new scratch directory;
   * `model` overrides the directory's default. It starts in the environment of `environment`, by default
   * `cwd`'s: with that environment's variables and additional directories.
   */
  async function create(cwd: string, model: ModelId | undefined, reasoningEffort?: string, environment = cwd, serviceTier?: string): Promise<string> {
    const connection = useConnectionStore()
    const params: Record<string, unknown> = { cwd: cwd !== "" ? cwd : await connection.client.call("scratch.create", { name: datedName() }, (value) => str(obj(value, "scratch.create"), "path", "scratch.create")) }
    if (model !== undefined) params.model = { provider: model.providerId, modelId: model.modelId }
    const modelPreferences: Record<string, string> = {}
    if (reasoningEffort !== undefined) modelPreferences.reasoningEffort = reasoningEffort
    if (serviceTier !== undefined && serviceTier !== "") modelPreferences.serviceTier = serviceTier
    if (Object.keys(modelPreferences).length > 0) params.modelPreferences = modelPreferences
    const chosen = useEnvironmentsStore().forWorkspace(environment)
    if (chosen !== undefined && Object.keys(chosen.env).length > 0 && connection.supports("session.create.env")) params.env = chosen.env
    if (chosen !== undefined && chosen.additionalDirectories.length > 0 && connection.supports("session.create.additionalDirectories")) params.additionalDirectories = chosen.additionalDirectories
    const created = await connection.client.call("session.create", params, readCreate)
    announce()
    void refresh(true).then(() => rememberWorkspace(byId.value.get(created.sessionId)?.cwd ?? cwd, cwd))
    return created.sessionId
  }

  let activeRunningOverrides: Map<string, boolean> | undefined

  /** Mirrors a live session's running state between directory refreshes. */
  function setRunning(sessionId: string, running: boolean): void {
    activeRunningOverrides?.set(sessionId, running)
    const session = byId.value.get(sessionId)
    if (session !== undefined && session.running !== running) session.running = running
  }

  function forget(sessionId: string): void {
    summaries.value = summaries.value.filter((session) => session.sessionId !== sessionId)
    members.value = members.value.filter((session) => session.sessionId !== sessionId)
  }

  /** Puts the workspace first among the recent ones; an empty `cwd` or a scratch directory stands for no folder. */
  function rememberWorkspace(cwd: string, previous?: string): void {
    const folder = isScratch(cwd) ? "" : cwd
    recentWorkspaces.value = [folder, ...recentWorkspaces.value.filter((path) => path !== folder && path !== previous)].slice(0, 20)
  }

  function forgetWorkspace(cwd: string): void {
    // A linked worktree is listed under its main repository's folder, so
    // forgetting that folder forgets the worktrees listed under it too.
    const git = useGitStore()
    recentWorkspaces.value = recentWorkspaces.value.filter((path) => path !== cwd && git.linkedMain(path) !== cwd)
  }

  function applyTitle(sessionId: string, change: { title: string | undefined; titleRevision: number }): void {
    const session = byId.value.get(sessionId)
    if (session && change.titleRevision > (session.titleRevision ?? -1)) {
      session.title = change.title
      session.titleRevision = change.titleRevision
    }
  }

  async function rename(sessionId: string, title: string): Promise<void> {
    const changed = await useConnectionStore().client.call("session.rename", { sessionId, title }, readRenamedTitle)
    applyTitle(sessionId, changed)
    announce()
  }

  function cleanupDeletedUi(sessionId: string): void {
    const ui = useUiStore()
    ui.unpin(sessionId)
    ui.moveToSessionGroup(sessionId, undefined)
    ui.markRead(sessionId)
    if (ui.splitSessionId === sessionId) ui.closeSplit()
    if (ui.lastSessionId === sessionId) ui.lastSessionId = undefined
    if (ui.previousSessionId === sessionId) ui.previousSessionId = undefined
    ui.resetSessionTabs(sessionId)
    useChatStore().forget(sessionId)
  }

  async function remove(sessionId: string): Promise<void> {
    await refreshing
    await useConnectionStore().client.call("session.delete", { sessionId }, readAck)
    announce()
    await refreshing
    forget(sessionId)
    cleanupDeletedUi(sessionId)
  }

  function cleanupArchivedUi(sessionId: string): void {
    const ui = useUiStore()
    ui.markRead(sessionId)
    if (ui.splitSessionId === sessionId) ui.closeSplit()
    if (ui.lastSessionId === sessionId) ui.lastSessionId = undefined
    if (ui.previousSessionId === sessionId) ui.previousSessionId = undefined
    ui.resetSessionTabs(sessionId)
    useChatStore().forget(sessionId)
  }

  async function setArchived(sessionId: string, archived: boolean): Promise<void> {
    await refreshing
    await useConnectionStore().client.call("session.archive", { sessionId, archived }, readAck)
    announce()
    if (archived) {
      forget(sessionId)
      cleanupArchivedUi(sessionId)
    }
    await refresh(true)
  }

  /** What a change to several Sessions came to: the ids it changed, and the first failure. */
  type EachResult = { done: string[]; error?: string }
  const BATCH_CONCURRENCY = 5

  async function runBatched<T>(items: readonly T[], worker: (item: T) => Promise<void>): Promise<void> {
    let cursor = 0
    const count = Math.min(BATCH_CONCURRENCY, items.length)
    await Promise.all(Array.from({ length: count }, async () => {
      while (cursor < items.length) {
        const index = cursor++
        await worker(items[index]!)
      }
    }))
  }

  /** Archives or restores Sessions with bounded concurrency, then reloads the directory once. */
  async function setArchivedEach(sessionIds: readonly string[], archived: boolean): Promise<EachResult> {
    await refreshing
    const result: EachResult = { done: [] }
    await runBatched(sessionIds, async (sessionId) => {
      try {
        await useConnectionStore().client.call("session.archive", { sessionId, archived }, readAck)
        if (archived) {
          forget(sessionId)
          cleanupArchivedUi(sessionId)
        }
        result.done.push(sessionId)
      } catch (cause) { result.error ??= cause instanceof Error ? cause.message : String(cause) }
    })
    if (result.done.length > 0) announce()
    await refresh(true)
    return result
  }

  /** Deletes Sessions with bounded concurrency; a directory reload under way when they go does not bring them back. */
  async function removeEach(sessionIds: readonly string[]): Promise<EachResult> {
    await refreshing
    const result: EachResult = { done: [] }
    await runBatched(sessionIds, async (sessionId) => {
      try {
        await useConnectionStore().client.call("session.delete", { sessionId }, readAck)
        result.done.push(sessionId)
      } catch (cause) { result.error ??= cause instanceof Error ? cause.message : String(cause) }
    })
    if (result.done.length > 0) announce()
    await refreshing
    for (const sessionId of result.done) {
      forget(sessionId)
      cleanupDeletedUi(sessionId)
    }
    return result
  }

  return { summaries, members, listed, loaded, error, byId, workspaces, folders, scratchRoot, isScratch, refresh, announce, create, setRunning, forget, setArchived, setArchivedEach, removeEach, rememberWorkspace, forgetWorkspace, applyTitle, rename, remove }
})

/**
 * What a working directory is shown as: the name given to its environment, else its last segment;
 * "No folder" for none and for a scratch directory.
 */
export function workspaceName(cwd: string): string {
  const sessions = useSessionsStore()
  if (cwd === "" || sessions.isScratch(cwd)) return translate("workspace.none")
  return useEnvironmentsStore().byFolder.get(cwd)?.name ?? folderName(cwd)
}

/**
 * What a Session is called: its title, else its first message. A Collaboration member has neither
 * at first, so it is named after its leader; anything else is "New session".
 */
export function sessionName(session: SessionSummary): string {
  const named = session.title ?? session.preview
  if (named !== undefined) return named
  const leader = session.parentSessionId === undefined ? undefined : useSessionsStore().byId.get(session.parentSessionId)
  const leaderName = leader?.title ?? leader?.preview
  return translate(leaderName === undefined ? "sidebar.untitled" : "sidebar.memberOf", leaderName === undefined ? undefined : { name: leaderName })
}

/** A folder's last segment, the name its environment has until it is given another. */
export function folderName(cwd: string): string {
  const trimmed = cwd.replace(/[\\/]+$/, "")
  return trimmed.split(/[\\/]/).at(-1) || cwd
}

/** Whether `path` is absolute on POSIX or Windows, as a Session's directory must be. */
export function isAbsolutePath(path: string): boolean {
  return path.startsWith("/") || /^[a-z]:[\\/]/i.test(path) || path.startsWith("\\\\")
}

/** Today's date and four hex digits: a name unlikely to be taken, for a new branch or scratch directory. */
export function datedName(): string {
  const now = new Date()
  const date = `${now.getFullYear()}${String(now.getMonth() + 1).padStart(2, "0")}${String(now.getDate()).padStart(2, "0")}`
  return `${date}-${Math.random().toString(16).slice(2, 6)}`
}
