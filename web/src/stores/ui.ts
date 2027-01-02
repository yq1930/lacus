import { computed, ref, shallowRef, watch } from "vue"
import { defineStore } from "pinia"
import { approvalKeyboardBranch } from "../features/panes/lines/line-state"
import { useAppearanceStore } from "./appearance"
import { useFilesStore } from "./files"
import { usePanesStore } from "./panes"
import { usePreviewsStore } from "./previews"
import { useTerminalsStore } from "./terminals"
import { adopt, onStoredElsewhere } from "./storage-sync"

export type ShellMode = "compact" | "regular" | "wide"

/** How the sidebar lists Sessions, as Claude Code's sidebar filter: grouped by project (workspace), day, state or not at all. */
export type SidebarGroupBy = "project" | "date" | "state" | "none"
export type SidebarSortBy = "recency" | "alpha" | "created"
const GROUP_BY: readonly SidebarGroupBy[] = ["project", "date", "state", "none"]
const SORT_BY: readonly SidebarSortBy[] = ["recency", "alpha", "created"]
/** A sidebar shortcut that can sit at the top of the sidebar or under its More menu, as Claude Code's "Edit sidebar". */
export type SidebarItem = "search" | "plugins" | "schedules"
export const SIDEBAR_ITEMS: readonly SidebarItem[] = ["search", "plugins", "schedules"]
/** The shortcuts shown at the top until the operator chooses: the rest wait under More. */
export const DEFAULT_SIDEBAR_ITEMS: readonly SidebarItem[] = ["search", "plugins", "schedules"]

/** The pane a Session shows in: the routed one, or the one beside it in split view. */
export type Pane = "main" | "split"

/** A review comment on one line of a change, kept until it is put into the composer. */
export type ReviewNote = {
  /** The change and line it is on, unique within the Session. */
  key: string
  /** The file as the panel shows it, under the workspace when it lies there. */
  file: string
  line?: number
  removed: boolean
  code: string
  note: string
}

/** Text a panel asks the Session's main composer to take. */
export type ComposerInsert = { sessionId: string; text: string; id: number }

/** An image file a panel asks the Session's main composer to attach (e.g. live browser screenshot). */
export type ComposerImageRequest = { sessionId: string; file: File; id: number }

/** A menu of a pane's composer, or its file chooser, that the keyboard asked to open. */
export type ComposerMenuRequest = { pane: Pane; menu: "mode" | "model" | "attach" | "cycleEffort"; id: number }

/** Escape pressed in a pane outside its text fields, which stops that pane's run. */
export type InterruptRequest = { pane: Pane; id: number }

/** The transcript command for a pane: jump to the previous or next turn. */
export type TurnNavRequest = { pane: Pane; direction: -1 | 1; id: number }

/** Scroll the transcript of `sessionId` to one row, by its row key or event sequence. */
export type TranscriptJumpRequest = { sessionId: string; key?: string; sequence?: number; id: number }

/** A pane's composer as the command palette sees it: the built-in commands it offers now, and running one there. */
export type PaneComposer = { commands: () => readonly { category: string; name: string }[]; run: (name: string) => void }

/** Words the command palette starts a new Session with, which the new Session page takes once. */
export type NewSessionText = { text: string; id: number }

export type NewLineRequest = {
  sessionId: string
  parentBranchId: string
  at: number
  text: string
  before?: string
}

export type EndLineRequest = {
  sessionId: string
  branchId: string
  purpose: string
}

const STORAGE_KEY = "lacus-web.ui.v1"
const DETAIL_MIN = 320
const DETAIL_MAX = 720
/** Split view needs room for two transcripts beside the sidebar. */
const SPLIT_MIN_WIDTH = 1100

/** A sidebar group the operator made: its name and its Sessions, in the order they joined. */
export type SessionGroupEntry = { id: string; name: string; sessionIds: string[] }

/** The collapse key of a sidebar group, beside the workspace paths it shares the list with. */
export function groupKey(groupId: string): string {
  return `group:${groupId}`
}

/** Layout state remembered in this browser. */
type Persisted = {
  sidebarCollapsed: boolean
  collapsedWorkspaces: string[]
  lastSessionId: string | undefined
  detailWidth: number
  splitRatio: number
  /** Sessions shown first in the sidebar, in the order they were pinned. */
  pinnedSessions: string[]
  splitSessionId: string | undefined
  sidebarGroupBy: SidebarGroupBy
  sidebarSortBy: SidebarSortBy
  workspaceOrder: string[]
  sessionGroups: SessionGroupEntry[]
  /** The shortcuts at the top of the sidebar; the others are under its More menu. */
  sidebarItems: SidebarItem[]
  /** True once the operator explicitly edited sidebar shortcuts, so hidden defaults stay hidden. */
  sidebarItemsCustomized: boolean
  /** Folders and the operator's own groups that hold no Session to list, shown all the same. */
  sidebarShowEmpty: boolean
  /** Collaboration members listed among the Sessions, beside their leader's. */
  sidebarShowMembers: boolean
}

/** localStorage is outside the app: read it once, keeping only well-formed fields. */
function readPersisted(): Persisted {
  const fallback: Persisted = { sidebarCollapsed: false, collapsedWorkspaces: [], lastSessionId: undefined, detailWidth: DETAIL_MIN, splitRatio: 50, pinnedSessions: [], splitSessionId: undefined, sidebarGroupBy: "project", sidebarSortBy: "recency", workspaceOrder: [], sessionGroups: [], sidebarItems: [...DEFAULT_SIDEBAR_ITEMS], sidebarItemsCustomized: false, sidebarShowEmpty: true, sidebarShowMembers: false }
  try {
    const value: unknown = JSON.parse(localStorage.getItem(STORAGE_KEY) ?? "null")
    if (value === null || typeof value !== "object") return fallback
    const stored = value as Record<string, unknown>
    const width = typeof stored.detailWidth === "number" && Number.isFinite(stored.detailWidth)
      ? Math.min(DETAIL_MAX, Math.max(DETAIL_MIN, stored.detailWidth))
      : fallback.detailWidth
    const ratio = typeof stored.splitRatio === "number" && Number.isFinite(stored.splitRatio)
      ? Math.min(70, Math.max(30, Math.round(stored.splitRatio)))
      : fallback.splitRatio
    const storedSidebarItems = Array.isArray(stored.sidebarItems)
      ? SIDEBAR_ITEMS.filter((item) => (stored.sidebarItems as unknown[]).includes(item))
      : undefined
    const isLegacyDefaultSidebarItems = storedSidebarItems !== undefined
      && storedSidebarItems.length === 2
      && storedSidebarItems[0] === "search"
      && storedSidebarItems[1] === "plugins"
    const isCurrentDefaultSidebarItems = storedSidebarItems !== undefined
      && storedSidebarItems.length === DEFAULT_SIDEBAR_ITEMS.length
      && DEFAULT_SIDEBAR_ITEMS.every((item, idx) => storedSidebarItems[idx] === item)
    // Only auto-migrate pre-v2 snapshots that persisted the old default `["search", "plugins"]`
    // without an explicit `sidebarItemsCustomized` flag; preserve any custom pre-v2 subset.
    const sidebarItemsCustomized = stored.sidebarItemsCustomized === true
      || (stored.sidebarItemsCustomized === undefined
        && storedSidebarItems !== undefined
        && !isLegacyDefaultSidebarItems
        && !isCurrentDefaultSidebarItems)
    const sidebarItems = storedSidebarItems === undefined
      ? fallback.sidebarItems
      : sidebarItemsCustomized
        ? storedSidebarItems
        : [...DEFAULT_SIDEBAR_ITEMS]
    return {
      sidebarCollapsed: stored.sidebarCollapsed === true,
      collapsedWorkspaces: Array.isArray(stored.collapsedWorkspaces) ? stored.collapsedWorkspaces.filter((item): item is string => typeof item === "string") : [],
      lastSessionId: typeof stored.lastSessionId === "string" ? stored.lastSessionId : undefined,
      detailWidth: width,
      splitRatio: ratio,
      pinnedSessions: Array.isArray(stored.pinnedSessions) ? stored.pinnedSessions.filter((item): item is string => typeof item === "string") : [],
      splitSessionId: typeof stored.splitSessionId === "string" ? stored.splitSessionId : undefined,
      sidebarGroupBy: GROUP_BY.find((value) => value === stored.sidebarGroupBy) ?? fallback.sidebarGroupBy,
      sidebarSortBy: SORT_BY.find((value) => value === stored.sidebarSortBy) ?? fallback.sidebarSortBy,
      workspaceOrder: Array.isArray(stored.workspaceOrder) ? [...new Set(stored.workspaceOrder.filter((item): item is string => typeof item === "string"))] : [],
      sessionGroups: readSessionGroups(stored.sessionGroups),
      sidebarItems,
      sidebarItemsCustomized,
      sidebarShowEmpty: stored.sidebarShowEmpty !== false,
      sidebarShowMembers: stored.sidebarShowMembers === true,
    }
  } catch {
    return fallback
  }
}

/** Well-formed groups only; a Session sits in one group at most. */
function readSessionGroups(value: unknown): SessionGroupEntry[] {
  if (!Array.isArray(value)) return []
  const seen = new Set<string>()
  return value.flatMap((item) => {
    if (item === null || typeof item !== "object") return []
    const { id, name, sessionIds } = item as Record<string, unknown>
    if (typeof id !== "string" || typeof name !== "string" || !Array.isArray(sessionIds)) return []
    const members = sessionIds.filter((sessionId): sessionId is string => typeof sessionId === "string" && !seen.has(sessionId))
    members.forEach((sessionId) => seen.add(sessionId))
    return [{ id, name, sessionIds: members }]
  })
}

/** Layout persistence is best-effort: full or disabled localStorage is ignored. */
export const useUiStore = defineStore("ui", () => {
  const persisted = readPersisted()
  const sidebarCollapsed = ref(persisted.sidebarCollapsed)
  const collapsedWorkspaces = ref(persisted.collapsedWorkspaces)
  const lastSessionId = ref(persisted.lastSessionId)
  const drawerOpen = ref(false)
  const shellWidth = ref(typeof window !== "undefined" && window.innerWidth > 0 ? window.innerWidth : 1200)
  const shellMode = computed<ShellMode>(() => shellWidth.value < 720 ? "compact" : shellWidth.value < 960 ? "regular" : "wide")
  const detailWidth = ref(persisted.detailWidth)
  const splitRatio = ref(persisted.splitRatio)
  const pinnedSessions = ref(persisted.pinnedSessions)
  const sidebarGroupBy = ref(persisted.sidebarGroupBy)
  const sidebarSortBy = ref(persisted.sidebarSortBy)
  const workspaceOrder = ref(persisted.workspaceOrder)
  const sessionGroups = ref(persisted.sessionGroups)
  const sidebarItems = ref(persisted.sidebarItems)
  const sidebarItemsCustomized = ref(persisted.sidebarItemsCustomized)
  const sidebarShowEmpty = ref(persisted.sidebarShowEmpty)
  const sidebarShowMembers = ref(persisted.sidebarShowMembers)
  const newLine = ref<NewLineRequest | undefined>()
  const endingLine = ref<EndLineRequest | undefined>()
  /** The Session on screen, if any; a run that ends elsewhere leaves its Session unread. */
  const viewingSessionId = ref<string>()
  /** The Session viewed immediately before the current one, for quick back-and-forth switching. */
  const previousSessionId = ref<string>()
  /** Sessions whose run ended while another page was shown; kept for this page load only. */
  const unread = ref<string[]>([])
  /** Review comments per Session, for this page load only. */
  const reviewNotes = ref<Record<string, ReviewNote[]>>({})
  const composerInsert = ref<ComposerInsert>()
  const composerImage = shallowRef<ComposerImageRequest>()
  let insertSeq = 0
  const composerMenu = ref<ComposerMenuRequest>()
  const interruptRequest = ref<InterruptRequest>()
  /** ⌘F: the pane whose transcript opens its find bar. */
  const findRequest = ref<InterruptRequest>()
  /** ⌥⌘↑/↓: the pane whose transcript jumps to the previous or next turn. */
  const turnNavRequest = ref<TurnNavRequest>()
  /** F8 / ⌥E: the pane whose transcript jumps to the next error. */
  const errorNavRequest = ref<InterruptRequest>()
  /** ⌥⌘C / Ctrl+Alt+C: the pane whose transcript expands or collapses all work groups. */
  const workToggleRequest = ref<InterruptRequest>()
  /** ⌥⌘J / Ctrl+Alt+J: the pane whose transcript opens the session outline dialog. */
  const outlineRequest = ref<InterruptRequest>()
  /** A panel asking the Session's transcript to jump to one of its rows. */
  const transcriptJumpRequest = ref<TranscriptJumpRequest>()
  /** The composers on the page by pane, whose commands the command palette lists and runs. */
  const composers = shallowRef<Partial<Record<Pane, PaneComposer>>>({})
  const newSessionText = ref<NewSessionText>()
  /** Whether the keyboard shortcuts dialog is open. */
  const shortcutsOpen = ref(false)
  /** Whether the Session switcher is open. */
  const switcherOpen = ref(false)
  /** Whether the cross-session Global Attention Dock is open. */
  const attentionDockOpen = ref(false)
  /** The tab a link asks the Usage page to show; the page takes it once. */
  const statsTab = ref<"app" | "plan">()
  /** The Session shown beside the routed one, when the shell is wide enough. */
  const splitSessionId = ref(persisted.splitSessionId)
  const splitAvailable = computed(() => shellWidth.value >= SPLIT_MIN_WIDTH)
  /** The split Session only counts while the shell shows it beside a different routed Session. */
  const visibleSplitSessionId = computed<string | undefined>(() => {
    if (viewingSessionId.value === undefined || !splitAvailable.value) return undefined
    const id = splitSessionId.value
    if (id === undefined || id === viewingSessionId.value) return undefined
    return id
  })
  watch(visibleSplitSessionId, (sessionId) => {
    if (sessionId !== undefined && unread.value.includes(sessionId)) unread.value = unread.value.filter((id) => id !== sessionId)
  })
  /** The pane the operator last pressed or focused; it takes the keyboard's approvals. */
  const activePane = ref<Pane>("main")

  /** This window's own place, as it was read or last written. */
  const ownPlace = () => ({ sidebarCollapsed: sidebarCollapsed.value, lastSessionId: lastSessionId.value, detailWidth: detailWidth.value, splitRatio: splitRatio.value, splitSessionId: splitSessionId.value })
  let placeWritten = JSON.stringify(ownPlace())
  watch([sidebarCollapsed, collapsedWorkspaces, lastSessionId, detailWidth, splitRatio, pinnedSessions, splitSessionId, sidebarGroupBy, sidebarSortBy, workspaceOrder, sessionGroups, sidebarItems, sidebarItemsCustomized, sidebarShowEmpty, sidebarShowMembers], () => {
    try {
      // A window writes its own place only when it changed it: one that only took up another
      // window's sidebar change leaves the place stored, the window used last, as it is.
      const mine = ownPlace()
      const changed = JSON.stringify(mine) !== placeWritten
      placeWritten = JSON.stringify(mine)
      const stored = changed ? undefined : readPersisted()
      const place = stored === undefined ? mine : { sidebarCollapsed: stored.sidebarCollapsed, lastSessionId: stored.lastSessionId, detailWidth: stored.detailWidth, splitRatio: stored.splitRatio, splitSessionId: stored.splitSessionId }
      localStorage.setItem(STORAGE_KEY, JSON.stringify({
        ...place,
        collapsedWorkspaces: collapsedWorkspaces.value,
        pinnedSessions: pinnedSessions.value,
        sidebarGroupBy: sidebarGroupBy.value,
        sidebarSortBy: sidebarSortBy.value,
        workspaceOrder: workspaceOrder.value,
        sessionGroups: sessionGroups.value,
        sidebarItems: sidebarItems.value,
        sidebarItemsCustomized: sidebarItemsCustomized.value,
        sidebarShowEmpty: sidebarShowEmpty.value,
        sidebarShowMembers: sidebarShowMembers.value,
      }))
    } catch {
    }
  }, { deep: true })
  // What the sidebar lists is the same in every window; whether it is
  // collapsed, the panel's width and the Sessions shown are each window's own.
  onStoredElsewhere(STORAGE_KEY, () => {
    const stored = readPersisted()
    adopt(collapsedWorkspaces, stored.collapsedWorkspaces)
    adopt(pinnedSessions, stored.pinnedSessions)
    adopt(sidebarGroupBy, stored.sidebarGroupBy)
    adopt(sidebarSortBy, stored.sidebarSortBy)
    adopt(workspaceOrder, stored.workspaceOrder)
    adopt(sessionGroups, stored.sessionGroups)
    adopt(sidebarItemsCustomized, stored.sidebarItemsCustomized)
    adopt(sidebarItems, stored.sidebarItems)
    adopt(sidebarShowEmpty, stored.sidebarShowEmpty)
    adopt(sidebarShowMembers, stored.sidebarShowMembers)
  })

  useAppearanceStore()

  function setShellWidth(width: number): void {
    shellWidth.value = width
    if (shellMode.value !== "compact") drawerOpen.value = false
  }

  function isWorkspaceExpanded(cwd: string): boolean {
    return !collapsedWorkspaces.value.includes(cwd)
  }

  function togglePinned(sessionId: string): void {
    pinnedSessions.value = pinnedSessions.value.includes(sessionId)
      ? pinnedSessions.value.filter((id) => id !== sessionId)
      : [...pinnedSessions.value, sessionId]
  }

  function togglePinSession(sessionId: string): void {
    togglePinned(sessionId)
  }

  function unpin(sessionId: string): void {
    pinnedSessions.value = pinnedSessions.value.filter((id) => id !== sessionId)
  }

  /** Shows a shortcut at the top of the sidebar, or moves it under More; the top keeps a fixed order. */
  function setSidebarItem(item: SidebarItem, shown: boolean): void {
    sidebarItemsCustomized.value = true
    sidebarItems.value = SIDEBAR_ITEMS.filter((each) => each === item ? shown : sidebarItems.value.includes(each))
  }

  /** The group a Session sits in, if any. */
  function sessionGroupOf(sessionId: string): SessionGroupEntry | undefined {
    return sessionGroups.value.find((group) => group.sessionIds.includes(sessionId))
  }

  /** Moves a Session into a group, or out of every group without one. */
  function moveToSessionGroup(sessionId: string, groupId: string | undefined): void {
    sessionGroups.value = sessionGroups.value.map((group) => {
      const members = group.sessionIds.filter((id) => id !== sessionId)
      return { ...group, sessionIds: group.id === groupId ? [...members, sessionId] : members }
    })
  }

  /** A new group at the end of the list, holding `sessionId` when given. */
  function createSessionGroup(name: string, sessionId?: string): string {
    const id = `group-${Date.now().toString(36)}-${Math.random().toString(36).slice(2, 8)}`
    sessionGroups.value = [...sessionGroups.value, { id, name, sessionIds: [] }]
    if (sessionId !== undefined) moveToSessionGroup(sessionId, id)
    return id
  }

  function renameSessionGroup(groupId: string, name: string): void {
    sessionGroups.value = sessionGroups.value.map((group) => group.id === groupId ? { ...group, name } : group)
  }

  /** Removes the group; its Sessions return to their workspaces. */
  function deleteSessionGroup(groupId: string): void {
    sessionGroups.value = sessionGroups.value.filter((group) => group.id !== groupId)
    collapsedWorkspaces.value = collapsedWorkspaces.value.filter((item) => item !== groupKey(groupId))
  }

  function toggleWorkspace(cwd: string): void {
    collapsedWorkspaces.value = isWorkspaceExpanded(cwd)
      ? [...collapsedWorkspaces.value, cwd]
      : collapsedWorkspaces.value.filter((item) => item !== cwd)
  }

  /** Expands or collapses every listed workspace at once, leaving other collapse keys (custom groups) as they are. */
  function setAllWorkspacesExpanded(cwds: readonly string[], expanded: boolean): void {
    const paths = new Set(cwds)
    const kept = collapsedWorkspaces.value.filter((item) => !paths.has(item))
    collapsedWorkspaces.value = expanded ? kept : [...new Set([...kept, ...cwds])]
  }

  function setDetailWidth(width: number): void {
    detailWidth.value = Math.min(DETAIL_MAX, Math.max(DETAIL_MIN, Math.round(width)))
  }

  function setSplitRatio(ratio: number): void {
    splitRatio.value = Math.min(70, Math.max(30, Math.round(ratio)))
  }

  function viewSession(sessionId: string | undefined): void {
    const prior = viewingSessionId.value
    if (prior !== undefined && prior !== sessionId) previousSessionId.value = prior
    viewingSessionId.value = sessionId
    if (sessionId !== undefined && unread.value.includes(sessionId)) unread.value = unread.value.filter((id) => id !== sessionId)
  }

  function markUnread(sessionId: string): void {
    if (sessionId !== viewingSessionId.value && sessionId !== visibleSplitSessionId.value && !unread.value.includes(sessionId)) unread.value = [...unread.value, sessionId]
  }

  /** Marks a Session unread or read from its menu, as Claude Code's "Mark as unread". */
  function setUnread(sessionId: string, value: boolean): void {
    const others = unread.value.filter((id) => id !== sessionId)
    unread.value = value ? [...others, sessionId] : others
  }

  function markRead(sessionId: string): void {
    setUnread(sessionId, false)
  }

  function markAllRead(): void {
    unread.value = []
  }

  function openSplit(sessionId: string): void {
    if (sessionId === viewingSessionId.value) {
      closeSplit()
      return
    }
    splitSessionId.value = sessionId
    if (splitAvailable.value) {
      activePane.value = "split"
      if (unread.value.includes(sessionId)) unread.value = unread.value.filter((id) => id !== sessionId)
    }
  }

  function closeSplit(): void {
    splitSessionId.value = undefined
    activePane.value = "main"
  }

  function addReviewNote(sessionId: string, note: ReviewNote): void {
    const notes = (reviewNotes.value[sessionId] ?? []).filter((existing) => existing.key !== note.key)
    reviewNotes.value = { ...reviewNotes.value, [sessionId]: [...notes, note] }
  }

  function removeReviewNote(sessionId: string, key: string): void {
    reviewNotes.value = { ...reviewNotes.value, [sessionId]: (reviewNotes.value[sessionId] ?? []).filter((note) => note.key !== key) }
  }

  function clearReviewNotes(sessionId: string): void {
    if (reviewNotes.value[sessionId] === undefined) return
    const { [sessionId]: _removed, ...rest } = reviewNotes.value
    reviewNotes.value = rest
  }

  function requestComposerInsert(sessionId: string, text: string): void {
    composerInsert.value = { sessionId, text, id: ++insertSeq }
  }

  function requestComposerImage(sessionId: string, file: File): void {
    composerImage.value = { sessionId, file, id: ++insertSeq }
  }

  function requestComposerMenu(pane: Pane, menu: ComposerMenuRequest["menu"]): void {
    composerMenu.value = { pane, menu, id: ++insertSeq }
  }

  function requestInterrupt(pane: Pane): void {
    interruptRequest.value = { pane, id: ++insertSeq }
  }

  function requestFind(pane: Pane): void {
    findRequest.value = { pane, id: ++insertSeq }
  }

  function requestTurnNav(pane: Pane, direction: -1 | 1): void {
    turnNavRequest.value = { pane, direction, id: ++insertSeq }
  }

  function requestErrorNav(pane: Pane): void {
    errorNavRequest.value = { pane, id: ++insertSeq }
  }

  function requestWorkToggle(pane: Pane): void {
    workToggleRequest.value = { pane, id: ++insertSeq }
  }

  function requestOutline(pane: Pane): void {
    outlineRequest.value = { pane, id: ++insertSeq }
  }

  function requestTranscriptJump(sessionId: string, target: { key?: string; sequence?: number }): void {
    transcriptJumpRequest.value = { sessionId, ...target, id: ++insertSeq }
  }

  /** Puts `composer` in `pane`'s place; the function returned takes it out again, unless another took its place since. */
  function registerComposer(pane: Pane, composer: PaneComposer): () => void {
    composers.value = { ...composers.value, [pane]: composer }
    return () => {
      if (composers.value[pane] !== composer) return
      const rest = { ...composers.value }
      delete rest[pane]
      composers.value = rest
    }
  }

  function requestNewSessionText(text: string): void {
    newSessionText.value = { text, id: ++insertSeq }
  }

  /**
   * Whether the keyboard answers `branchId`'s approval: the right panel counts
   * only for the routed Session, whose panes it shows.
   */
  function approvalKeyboard(sessionId: string, branchId: string, approvals: readonly { branchId: string }[]): boolean {
    const panes = usePanesStore()
    const layout = sessionId === viewingSessionId.value ? panes.of(sessionId) : undefined
    return approvalKeyboardBranch(approvals, {
      detailOpen: layout?.open === true,
      detailExpanded: layout?.expanded === true,
      shellWidth: shellWidth.value,
      activeLine: layout?.view === "lines" ? panes.activeLine[sessionId] : undefined,
      detailFocused: panes.focused,
    }) === branchId
  }

  function requestNewLine(request: NewLineRequest): void {
    newLine.value = request
  }

  function closeNewLine(): void {
    newLine.value = undefined
  }

  function requestEndLine(request: EndLineRequest): void {
    endingLine.value = request
  }

  function closeEndLine(): void {
    endingLine.value = undefined
  }

  /** A closed Session keeps no line dialogs, line tabs, review notes or open panel caches. */
  function resetSessionTabs(sessionId: string): void {
    if (newLine.value?.sessionId === sessionId) newLine.value = undefined
    if (endingLine.value?.sessionId === sessionId) endingLine.value = undefined
    clearReviewNotes(sessionId)
    usePanesStore().reset(sessionId)
    useFilesStore().reset(sessionId)
    usePreviewsStore().reset(sessionId)
    useTerminalsStore().reset(sessionId)
  }

  return {
    sidebarCollapsed, lastSessionId, drawerOpen, shellWidth, shellMode, setShellWidth,
    isWorkspaceExpanded, toggleWorkspace, setAllWorkspacesExpanded, pinnedSessions, togglePinned, togglePinSession, unpin,
    detailWidth, splitRatio, setSplitRatio, newLine, endingLine, setDetailWidth,
    sidebarGroupBy, sidebarSortBy, workspaceOrder, sidebarItems, setSidebarItem, sidebarShowEmpty, sidebarShowMembers,
    sessionGroups, sessionGroupOf, moveToSessionGroup, createSessionGroup, renameSessionGroup, deleteSessionGroup,
    viewingSessionId, previousSessionId, unread, viewSession, markUnread, setUnread, markRead, markAllRead, splitSessionId, splitAvailable, visibleSplitSessionId, activePane, openSplit, closeSplit,
    reviewNotes, addReviewNote, removeReviewNote, clearReviewNotes, composerInsert, requestComposerInsert, composerImage, requestComposerImage, composerMenu, requestComposerMenu, interruptRequest, requestInterrupt, findRequest, requestFind, turnNavRequest, requestTurnNav, errorNavRequest, requestErrorNav, workToggleRequest, requestWorkToggle, outlineRequest, requestOutline, transcriptJumpRequest, requestTranscriptJump, shortcutsOpen, switcherOpen, attentionDockOpen, statsTab,
    composers, registerComposer, newSessionText, requestNewSessionText,
    approvalKeyboard,
    requestNewLine, closeNewLine, requestEndLine, closeEndLine, resetSessionTabs,
  }
})
