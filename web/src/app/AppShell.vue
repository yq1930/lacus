<script setup lang="ts">
import { computed, nextTick, onBeforeUnmount, onMounted, ref, watch } from "vue"
import { RouterView, useRoute, useRouter } from "vue-router"
import { useI18n } from "vue-i18n"
import { Menu, PanelLeftOpen, X } from "lucide-vue-next"
import AppSidebar from "../features/sidebar/AppSidebar.vue"
import DetailPanel from "../features/panes/DetailPanel.vue"
import ToastRegion from "../components/ToastRegion.vue"
import { recentlyComposing } from "../components/dialog-ime"
import ChatPage from "../features/session/ChatPage.vue"
import { useAutoArchive } from "./auto-archive"
import { useAutoFix } from "./auto-fix"
import { useAutoRecoverErrors } from "./auto-recover"
import EndLineDialog from "../features/panes/lines/EndLineDialog.vue"
import NewLineDialog from "../features/panes/lines/NewLineDialog.vue"
import { DETAIL_COVER_WIDTH } from "../features/panes/lines/line-state"
import { clearSessionNotifications, closeDesktopWindow, overlayTitleBar, soloWindow } from "../desktop"
import { settingsMessages } from "../i18n/settings"
import { useChatStore } from "../stores/chat"
import { useConnectionStore } from "../stores/connection"
import { useEnvironmentsStore } from "../stores/environments"
import { useFilesStore } from "../stores/files"
import { useGitStore } from "../stores/git"
import { usePanesStore, type DetailView, type PaneCommand } from "../stores/panes"
import { usePreferencesStore } from "../stores/preferences"
import { sessionName, useSessionsStore, workspaceName } from "../stores/sessions"
import { useTerminalsStore } from "../stores/terminals"
import { useToastStore } from "../stores/toast"
import { useUiStore, type Pane } from "../stores/ui"
import { copyText } from "../clipboard"
import { replyWords } from "../reply-words"
import { maskSecrets } from "../secret-mask"
import { useSessionState } from "../features/sidebar/session-state"
import { useKeepAwake } from "./keep-awake"
import { useBackgroundRuns } from "./background-runs"
import { useInterruptedRuns } from "./interrupted-runs"
import { useMenuBar } from "./menu-bar"
import { useQuickEntryShortcut } from "./quick-entry"
import SessionSwitcher from "./SessionSwitcher.vue"
import ShortcutsDialog from "./ShortcutsDialog.vue"
import GlobalAttentionDock from "../features/attention/GlobalAttentionDock.vue"
import { matchShortcut, shortcutContext, withKeys, type ShortcutCommand } from "./shortcuts"
import { useToolPanes } from "./tool-panes"
import { moveRunningCommands } from "../features/session/transcript/live-output"
import { hydrateModelEfficiency } from "../features/settings/model-efficiency"
import { hydrateIntelligenceBoost } from "../features/settings/intelligence-boost"

const route = useRoute()
const router = useRouter()
const { t } = useI18n()
const { t: settingsText } = useI18n({ messages: settingsMessages })
const chat = useChatStore()
const connection = useConnectionStore()
const sessions = useSessionsStore()
const ui = useUiStore()
const git = useGitStore()
const terminals = useTerminalsStore()
const files = useFilesStore()
const panes = usePanesStore()
const preferences = usePreferencesStore()
const toast = useToastStore()
const stateOf = useSessionState()
const root = ref<HTMLElement>()
const drawer = ref<HTMLDialogElement>()
const resizing = ref(false)
const splitResizing = ref(false)
let observer: ResizeObserver | undefined
let endResize: (() => void) | undefined
let endSplitResize: (() => void) | undefined

const settingsRoute = computed(() => route.path === "/settings" || route.path.startsWith("/settings/"))
/** Pages that draw their own header in place of the generic one. */
const chatRoute = computed(() => route.name === "chat-new" || route.name === "chat-session" || route.name === "schedules" || route.name === "stats" || route.name === "workflows" || route.name === "sessions")
/** Pages without a top bar of their own get an empty one to drag the window by. */
const titleBarStrip = computed(() => overlayTitleBar && settingsRoute.value)
const sessionId = computed(() => typeof route.params.sessionId === "string" ? route.params.sessionId : undefined)
/** True when the routed page renders its own `.session-header`, replacing the shell's compact header. */
const pageHasOwnHeader = computed(() => {
  if (route.name === "schedules" || route.name === "stats" || route.name === "workflows" || route.name === "sessions") return true
  if (route.name === "chat-session" && sessionId.value !== undefined) {
    const status = chat.views[sessionId.value]?.status
    return status !== undefined && status !== "loading" && status !== "closed" && status !== "failed"
  }
  return false
})
/** The routed Session's panes; the right panel shows only them. */
const layout = computed(() => route.name === "chat-session" && sessionId.value !== undefined ? panes.of(sessionId.value) : undefined)
const detailOpen = computed(() => layout.value?.open === true)
/** The panel lies over the transcript, the shell being too narrow for both side by side. */
const detailDrawer = computed(() => detailOpen.value && layout.value?.expanded !== true && ui.shellMode !== "compact" && ui.shellWidth < DETAIL_COVER_WIDTH)
const splitId = computed(() => {
  const id = ui.splitSessionId
  return route.name === "chat-session" && id !== undefined && id !== sessionId.value && ui.splitAvailable && sessions.byId.has(id) ? id : undefined
})
watch(splitId, (id) => {
  if (id === undefined) {
    ui.activePane = "main"
    return
  }
  clearSessionNotifications(id)
  ui.setUnread(id, false)
}, { immediate: true })
watch(sessionId, (id) => { if (id) clearSessionNotifications(id) }, { immediate: true })
// Every window opens the panes the model shows in the Sessions it has open.
useToolPanes()
useAutoRecoverErrors()
// Background work runs once, in the main window.
if (!soloWindow) {
  useKeepAwake()
  useBackgroundRuns()
  useInterruptedRuns()
  useMenuBar()
  useQuickEntryShortcut()
  useAutoArchive(() => [sessionId.value, splitId.value])
  useAutoFix()
}
/** A Session window has no sidebar to show or toggle. */
const sidebarShown = computed(() => !soloWindow && !ui.sidebarCollapsed)
const pageTitle = computed(() => {
  if (settingsRoute.value) return settingsText("settings")
  if (route.name === "chat-session" && typeof route.params.sessionId === "string") {
    const session = sessions.byId.get(route.params.sessionId)
    if (session === undefined) return t("route.session")
    return session.title ?? session.preview ?? (session.parentSessionId === undefined ? workspaceName(session.cwd) : sessionName(session))
  }
  if (route.name === "schedules") return t("schedules.title")
  if (route.name === "stats") return t("stats.title")
  if (route.name === "workflows") return t("workflows.title")
  if (route.name === "sessions") return t("sessions.title")
  if (route.name === "not-found") return t("route.notFound")
  return t("route.newSession")
})

watch(pageTitle, (title) => { document.title = `${title} — ${t("brand.product")}` }, { immediate: true })
watch(() => ui.drawerOpen, async (open) => {
  await nextTick()
  const element = drawer.value
  if (element === undefined || ui.drawerOpen !== open || !element.isConnected) return
  if (open && !element.open) element.showModal()
  else if (!open && element.open) element.close()
})

/**
 * Menus and popovers are native `<details>`, which only close from their own
 * summary; a press anywhere else or Escape dismisses them.
 */
const POPOVERS = "details.session-menu[open], details.composer-popover[open]"

function closeMenusOutside(event: PointerEvent): void {
  const target = event.target instanceof Node ? event.target : undefined
  // A menu's submenu placed in <body> (`data-popover-part`) is still that menu.
  if (target instanceof Element && target.closest("[data-popover-part]") !== null) return
  for (const menu of document.querySelectorAll<HTMLDetailsElement>(POPOVERS)) {
    if (target === undefined || !menu.contains(target)) menu.open = false
  }
}

/** The last "Switched to … view" toast, replaced by the next. */
let viewToast: number | undefined

/** The pane the operator is in, of those shown. */
const activePane = computed<Pane>(() => ui.activePane === "split" && splitId.value !== undefined ? "split" : "main")

/** Steps the Session in the active pane through the transcript views. */
function cycleTranscript(dry = false): boolean {
  const target = route.name !== "chat-session" ? undefined : activePane.value === "split" ? splitId.value : sessionId.value
  if (target === undefined) return false
  if (dry) return true
  const view = panes.cycleTranscript(target)
  if (viewToast !== undefined) toast.dismiss(viewToast)
  viewToast = toast.push({ tone: "info", title: t("transcript.switched", { view: t(`transcript.${view}`) }) })
  return true
}

/** Shows or hides one view of the right panel, where the Session has it. */
function togglePane(view: DetailView, dry = false): boolean {
  const id = sessionId.value
  if (route.name !== "chat-session" || id === undefined) return false
  const cwd = sessions.byId.get(id)?.cwd
  if (
    (view === "files" && !files.readable(id))
    || (view === "terminal" && !terminals.available)
    || (view === "git" && !(git.available && cwd !== undefined && git.places[cwd]?.root !== undefined))
  ) return false
  if (!dry) panes.toggle(id, view)
  return true
}

/** Closes the right panel, or the pane beside the routed Session. */
function closePane(dry = false): boolean {
  if (detailOpen.value && sessionId.value !== undefined) { if (!dry) panes.close(sessionId.value) }
  else if (splitId.value !== undefined) { if (!dry) ui.closeSplit() }
  else return false
  return true
}

/** Hands `command` to a view of the routed Session's panel, showing the view, or only where it already shows. */
function paneCommand(view: DetailView, command: PaneCommand, whereShown = false, dry = false): boolean {
  const id = sessionId.value
  if (route.name !== "chat-session" || id === undefined) return false
  if ((view === "files" && !files.readable(id)) || (view === "terminal" && !terminals.available)) return false
  if (whereShown && !(layout.value?.open === true && layout.value.view === view)) return false
  if (!dry) panes.send(id, view, command)
  return true
}

/** Whether the right panel's file view holds the keyboard for the routed Session. */
function filesPaneFocused(): boolean {
  const id = sessionId.value
  return panes.focused && id !== undefined && panes.of(id).open && panes.of(id).view === "files"
}

/** Whether the right panel's terminal view holds the keyboard for the routed Session. */
function terminalPaneFocused(): boolean {
  const id = sessionId.value
  if (panes.focused && id !== undefined && panes.of(id).open && panes.of(id).view === "terminal") return true
  if (typeof document === "undefined" || typeof Element === "undefined") return false
  const active = document.activeElement
  return active instanceof Element && active.closest(".terminal-panel, .terminal-frame") !== null
}

function openComposerMenu(menu: "mode" | "model" | "attach" | "cycleEffort", dry = false): boolean {
  if (route.name !== "chat-new" && route.name !== "chat-session") return false
  if (!dry) ui.requestComposerMenu(activePane.value, menu)
  return true
}

/** Cycles to the next Session waiting on the operator or unread, waiting first and most recent first. */
function nextAttentionSession(dry = false): boolean {
  if (soloWindow) return false
  const byRecency = (left: { updatedAt: number }, right: { updatedAt: number }): number => right.updatedAt - left.updatedAt
  const waiting = sessions.listed.filter((session) => stateOf(session) === "waiting").sort(byRecency)
  const unread = sessions.listed.filter((session) => stateOf(session) === "unread").sort(byRecency)
  const ordered = [...waiting, ...unread]
  if (ordered.length === 0) {
    if (!dry) toast.push({ tone: "info", title: t("attention.none") })
    return false
  }
  if (dry) return true
  const index = ordered.findIndex((session) => session.sessionId === sessionId.value)
  const next = ordered[(index + 1) % ordered.length]!
  if (route.name !== "chat-session" || sessionId.value !== next.sessionId) {
    void router.push({ name: "chat-session", params: { sessionId: next.sessionId } })
  }
  return true
}

/** Jumps the routed pane's transcript to the previous or next turn. */
function jumpTurn(direction: -1 | 1, dry = false): boolean {
  if (route.name !== "chat-session") return false
  if (dry) return true
  if (document.querySelector("dialog[open]") !== null) return false
  ui.requestTurnNav(activePane.value, direction)
  return true
}

/**
 * What each command of the shortcut table does here; false when it does nothing on this page. With
 * `dry` it only says so, for the command palette, which lists the ones that would do something.
 */
const commands: Record<ShortcutCommand, (dry?: boolean) => boolean> = {
  showShortcuts: (dry) => {
    if (!dry) ui.shortcutsOpen = !ui.shortcutsOpen
    return true
  },
  toggleSidebar: (dry) => {
    if (soloWindow) return false
    if (dry) return true
    if (ui.shellMode === "compact") ui.drawerOpen = !ui.drawerOpen
    else ui.sidebarCollapsed = !ui.sidebarCollapsed
    return true
  },
  // A Session window leaves these to the app menu, which runs them in the main window.
  newSession: (dry) => {
    if (soloWindow) return false
    if (dry) return true
    const cwd = sessionId.value === undefined ? undefined : sessions.byId.get(sessionId.value)?.cwd
    void router.push({ name: "chat-new", ...(cwd === undefined ? {} : { query: { cwd } }) })
    return true
  },
  searchSessions: (dry) => {
    if (soloWindow) return false
    if (!dry) ui.switcherOpen = !ui.switcherOpen
    return true
  },
  switchPreviousSession: (dry) => {
    if (soloWindow) return false
    const target = ui.previousSessionId
    if (target === undefined || target === sessionId.value || !sessions.byId.has(target)) return false
    if (!dry) void router.push({ name: "chat-session", params: { sessionId: target } })
    return true
  },
  nextAttentionSession,
  openAttentionDock: (dry) => {
    if (soloWindow) return false
    if (!dry) ui.attentionDockOpen = !ui.attentionDockOpen
    return true
  },
  prevTurn: (dry) => jumpTurn(-1, dry),
  nextTurn: (dry) => jumpTurn(1, dry),
  jumpNextError: (dry) => {
    if (route.name !== "chat-session") return false
    if (dry) return true
    if (document.querySelector("dialog[open]") !== null) return false
    ui.requestErrorNav(activePane.value)
    return true
  },
  openSettings: (dry) => {
    if (soloWindow) return false
    if (!dry && !settingsRoute.value) void router.push("/settings")
    return true
  },
  cycleTranscriptMode: cycleTranscript,
  toggleAllWork: (dry) => {
    if (route.name !== "chat-session") return false
    if (dry) return true
    if (document.querySelector("dialog[open]") !== null) return false
    ui.requestWorkToggle(activePane.value)
    return true
  },
  copyLastReply: (dry) => {
    const target = route.name !== "chat-session" ? undefined : activePane.value === "split" ? splitId.value : sessionId.value
    if (target === undefined) return false
    const reply = [...(chat.views[target]?.rows ?? [])].reverse().find((row) => row.kind === "assistant" && row.text.trim() !== "")
    if (reply?.kind !== "assistant") {
      if (!dry) toast.push({ tone: "info", title: t("copy.none") })
      return false
    }
    if (dry) return true
    if (document.querySelector("dialog[open]") !== null) return false
    const raw = replyWords(reply.text, t)
    const text = preferences.maskSecrets ? maskSecrets(raw) : raw
    void copyText(text).then(
      () => { toast.push({ tone: "success", title: t("copy.done") }) },
      () => { toast.push({ tone: "danger", title: t("chat.copyFailed") }) },
    )
    return true
  },
  openOutline: (dry) => {
    if (route.name !== "chat-session") return false
    if (dry) return true
    if (document.querySelector("dialog[open]") !== null) return false
    ui.requestOutline(activePane.value)
    return true
  },
  toggleDiff: (dry) => togglePane("changes", dry),
  toggleFiles: (dry) => togglePane("files", dry),
  togglePreview: (dry) => togglePane("preview", dry),
  togglePlan: (dry) => togglePane("plan", dry),
  toggleTerminal: (dry) => togglePane("terminal", dry),
  toggleGit: (dry) => togglePane("git", dry),
  closePane,
  toggleExpandPane: (dry) => {
    if (!detailOpen.value || sessionId.value === undefined) return false
    if (!dry) panes.toggleExpanded(sessionId.value)
    return true
  },
  newTerminal: (dry) => paneCommand("terminal", "newTerminal", false, dry),
  nextTerminal: (dry) => {
    if (filesPaneFocused()) {
      if (!dry) panes.requestCommand(sessionId.value!, "files", "nextFile")
      return true
    }
    return paneCommand("terminal", "nextTerminal", true, dry)
  },
  prevTerminal: (dry) => {
    if (filesPaneFocused()) {
      if (!dry) panes.requestCommand(sessionId.value!, "files", "prevFile")
      return true
    }
    return paneCommand("terminal", "prevTerminal", true, dry)
  },
  toggleFileList: (dry) => paneCommand("files", "toggleFileList", true, dry),
  goToFile: (dry) => paneCommand("files", "goToFile", false, dry),
  goToSymbol: (dry) => {
    const id = sessionId.value
    if (route.name !== "chat-session" || id === undefined || files.active[id] === undefined) return false
    return paneCommand("files", "goToSymbol", false, dry)
  },
  openModeMenu: (dry) => openComposerMenu("mode", dry),
  openModelMenu: (dry) => openComposerMenu("model", dry),
  cycleEffort: (dry) => openComposerMenu("cycleEffort", dry),
  attachFiles: (dry) => openComposerMenu("attach", dry),
  switchPane,
  findInSession: (dry) => {
    if (route.name !== "chat-session") return false
    const id = sessionId.value
    if (terminalPaneFocused() && id !== undefined && terminals.active[id] !== undefined) {
      if (!dry) panes.requestCommand(id, "terminal", "findInTerminal")
      return true
    }
    if (filesPaneFocused() && id !== undefined && files.active[id] !== undefined) {
      if (!dry) panes.requestCommand(id, "files", "findInFile")
      return true
    }
    if (!dry) ui.requestFind(activePane.value)
    return true
  },
  // Whether a command runs in the foreground is not known ahead, so the palette does not offer this.
  moveToBackground: (dry) => {
    const target = route.name !== "chat-session" ? undefined : activePane.value === "split" ? splitId.value : sessionId.value
    return !dry && target !== undefined && moveRunningCommands(target)
  },
}

/** Runs a command of the shortcut table for the command palette, or with `dry` says whether it would do anything. */
function paletteCommand(command: ShortcutCommand, dry: boolean): boolean {
  return commands[command](dry)
}

/** Moves the keyboard to the other Session of a split view: its composer takes the focus. */
function switchPane(dry = false): boolean {
  if (splitId.value === undefined) return false
  if (dry) return true
  const next: Pane = activePane.value === "split" ? "main" : "split"
  ui.activePane = next
  void nextTick(() => root.value?.querySelector<HTMLTextAreaElement>(`${next === "split" ? ".split-region" : ".main-region"} textarea.composer-input`)?.focus())
  return true
}

/** The commands of the desktop app's menu, which it hands to the main window's page. */
const MENU_COMMANDS: readonly ShortcutCommand[] = ["newSession", "openSettings"]

/** ⌘W: closes the focused terminal or file tab, else the window. */
function closeTabOrWindow(): void {
  const id = sessionId.value
  if (terminalPaneFocused() && id !== undefined && terminals.active[id] !== undefined) {
    panes.requestCommand(id, "terminal", "closeTerminal")
    return
  }
  if (filesPaneFocused() && id !== undefined && files.active[id] !== undefined) {
    panes.requestCommand(id, "files", "closeActiveTab")
    return
  }
  void closeDesktopWindow().catch(() => undefined)
}

function onMenuCommand(event: Event): void {
  const command = (event as CustomEvent<unknown>).detail
  if (command === "closeTabOrWindow" || command === "closeTab") {
    closeTabOrWindow()
    return
  }
  if (typeof command === "string" && (MENU_COMMANDS as readonly string[]).includes(command)) commands[command as ShortcutCommand]()
}
/** The pages the desktop app's menu bar item opens: a Session, or every Session. */
const NAVIGABLE = /^\/(?:chat\/[A-Za-z0-9-]{1,64}|sessions|schedules)$/
function onNavigate(event: Event): void {
  const path = (event as CustomEvent<unknown>).detail
  if (typeof path === "string" && NAVIGABLE.test(path) && route.fullPath !== path) void router.push(path)
}
/** The dialogs a shortcut opens, which the same keys close again. */
const TOGGLED_DIALOGS: Partial<Record<ShortcutCommand, string>> = {
  showShortcuts: "shortcuts-dialog",
  searchSessions: "session-switcher",
  openAttentionDock: "attention-dock",
}
const keys = shortcutContext()

/**
 * The pane whose run an Escape stops, as the composer's Escape does: pressed in that pane or with
 * nothing focused, outside text fields and dialogs.
 */
function interruptPane(event: KeyboardEvent): Pane | undefined {
  if (event.repeat || event.isComposing || event.keyCode === 229 || recentlyComposing() || event.altKey || event.ctrlKey || event.metaKey || event.shiftKey) return undefined
  if (document.querySelector("dialog[open]") !== null) return undefined
  const target = event.target
  if (!(target instanceof HTMLElement) || target.isContentEditable || ["INPUT", "TEXTAREA", "SELECT"].includes(target.tagName)) return undefined
  if (target.closest(".split-region") !== null) return "split"
  if (target.closest(".main-region") !== null) return "main"
  return target === document.body || target === document.documentElement ? activePane.value : undefined
}

function onKey(event: KeyboardEvent): void {
  if (event.key === "Escape") {
    // A menu that took the key itself, as a submenu closing, stays open; an
    // Escape that cancels an input method's candidates is the input method's.
    // While a modal dialog is open, let the dialog handle Escape rather than
    // collapsing an underlying <details> popover.
    if (event.defaultPrevented || event.isComposing || event.keyCode === 229 || recentlyComposing()) return
    if (document.querySelector("dialog[open]") !== null) return
    const menus = document.querySelectorAll<HTMLDetailsElement>(POPOVERS)
    for (const menu of menus) menu.open = false
    if (menus.length > 0) {
      event.preventDefault()
      return
    }
    // The panel lying over the transcript closes first, so a key meant for it does not stop the run.
    const id = sessionId.value
    if (detailDrawer.value && id !== undefined && document.querySelector("dialog[open]") === null && drawerKey(event.target)) {
      setTimeout(() => { if (!event.defaultPrevented) panes.close(id) })
      return
    }
    const pane = interruptPane(event)
    // Once every listener has had the key: an approval prompt that took it as Reject keeps it.
    if (pane !== undefined) setTimeout(() => { if (!event.defaultPrevented) ui.requestInterrupt(pane) })
    return
  }
  if (event.defaultPrevented || event.repeat || event.isComposing || event.keyCode === 229) return
  if (route.name === "chat-session" && sessionId.value !== undefined && !event.shiftKey && /^[1-9]$/.test(event.key)) {
    const tabMod = keys.mac ? event.metaKey && !event.ctrlKey && !event.altKey : event.ctrlKey && !event.metaKey && !event.altKey
    if (tabMod && document.querySelector("dialog[open]:not(.drawer-content)") === null) {
      const id = sessionId.value
      const wanted = Number(event.key)
      if (filesPaneFocused()) {
        const list = files.bySession[id] ?? []
        const target = wanted === 9 ? list.at(-1) : list[wanted - 1]
        if (target !== undefined) {
          event.preventDefault()
          files.activate(id, target.path)
          return
        }
      } else if (terminalPaneFocused()) {
        const list = terminals.bySession[id] ?? []
        const target = wanted === 9 ? list.at(-1) : list[wanted - 1]
        if (target !== undefined) {
          event.preventDefault()
          terminals.activate(id, target.terminalId)
          return
        }
      }
    }
  }
  const command = matchShortcut(event, keys)
  if (command === undefined) return
  // On non-Mac, Ctrl+Shift+G is also Find Previous when an in-pane find bar is visibly open in the active region; yield to it.
  if (!keys.mac && command === "toggleGit") {
    const activeEl = document.activeElement
    const activeRegion = (activeEl instanceof Element ? activeEl.closest(".detail-region, .split-region, .main-region") : null)
      ?? root.value?.querySelector(panes.focused ? ".detail-region" : activePane.value === "split" ? ".split-region" : ".main-region")
      ?? null
    if (activeRegion !== null) {
      const bars = activeRegion.querySelectorAll(".timeline-find, .file-find, .terminal-search")
      for (const bar of bars) {
        if (bar.getClientRects().length > 0) return
      }
    }
  }
  // Alt+<key> without Cmd/Ctrl types dead-key accents on macOS (e.g. Option+E)
  // and AltGr (which sets ctrlKey+altKey on Windows) types characters — never
  // hijack editable fields or terminals.
  if ((event.altKey && !event.metaKey && !event.ctrlKey) || event.getModifierState?.("AltGraph")) {
    const target = event.target
    if (
      target instanceof HTMLElement
      && (target.isContentEditable
        || ["INPUT", "TEXTAREA", "SELECT"].includes(target.tagName)
        || target.closest(".xterm") !== null)
    ) {
      return
    }
  }
  // An open dialog keeps the keyboard; one a shortcut opened still closes with its own keys.
  const dialog = document.querySelector("dialog[open]:not(.drawer-content)")
  const own = TOGGLED_DIALOGS[command]
  if (dialog !== null && !(own !== undefined && dialog.classList.contains(own))) return
  if (commands[command]()) event.preventDefault()
}

/** The directory has no change notification; coming back to the tab refreshes it. */
function onFocus(): void {
  if (sessionId.value !== undefined) clearSessionNotifications(sessionId.value)
  if (ui.visibleSplitSessionId !== undefined) clearSessionNotifications(ui.visibleSplitSessionId)
  if (connection.phase !== "connected") return
  void sessions.refresh()
  void useEnvironmentsStore().refresh()
}

onMounted(() => {
  if (connection.phase === "connected") {
    void hydrateModelEfficiency()
    void hydrateIntelligenceBoost()
  }
  if (root.value !== undefined) {
    observer = new ResizeObserver(([entry]) => {
      if (entry !== undefined) ui.setShellWidth(entry.contentRect.width)
    })
    observer.observe(root.value)
  }
  window.addEventListener("keydown", onKey)
  window.addEventListener("lacus:command", onMenuCommand)
  window.addEventListener("lacus:navigate", onNavigate)
  window.addEventListener("focus", onFocus)
  window.addEventListener("dragover", refuseStrayDrop)
  window.addEventListener("drop", refuseStrayDrop)
  document.addEventListener("pointerdown", closeMenusOutside, true)
})

watch(() => connection.phase, (phase, previous) => {
  if (phase === "connected") {
    const force = previous !== undefined && previous !== "connected"
    void hydrateModelEfficiency(force)
    void hydrateIntelligenceBoost(force)
  }
})

onBeforeUnmount(() => {
  endResize?.()
  endSplitResize?.()
  observer?.disconnect()
  window.removeEventListener("keydown", onKey)
  window.removeEventListener("lacus:command", onMenuCommand)
  window.removeEventListener("lacus:navigate", onNavigate)
  window.removeEventListener("focus", onFocus)
  window.removeEventListener("dragover", refuseStrayDrop)
  window.removeEventListener("drop", refuseStrayDrop)
  document.removeEventListener("pointerdown", closeMenusOutside, true)
})

/** A file dropped where nothing takes it would open in the app's place; such a drop is refused. */
function refuseStrayDrop(event: DragEvent): void {
  if (event.defaultPrevented || ![...(event.dataTransfer?.types ?? [])].includes("Files")) return
  event.preventDefault()
  if (event.type === "dragover" && event.dataTransfer) event.dataTransfer.dropEffect = "none"
}

function closeDrawerFromBackdrop(event: MouseEvent): void {
  if (event.target === drawer.value) ui.drawerOpen = false
}

function startResize(event: PointerEvent): void {
  if (event.button !== 0 || !event.isPrimary) return
  if (ui.shellMode === "compact") return
  endResize?.()
  const startX = event.clientX
  const startWidth = ui.detailWidth
  resizing.value = true
  const move = (next: PointerEvent): void => {
    ui.setDetailWidth(startWidth + startX - next.clientX)
  }
  const stop = (): void => {
    resizing.value = false
    window.removeEventListener("pointermove", move)
    window.removeEventListener("pointerup", stop)
    window.removeEventListener("pointercancel", stop)
    window.removeEventListener("blur", stop)
    if (endResize === stop) endResize = undefined
  }
  endResize = stop
  window.addEventListener("pointermove", move)
  window.addEventListener("pointerup", stop, { once: true })
  window.addEventListener("pointercancel", stop, { once: true })
  window.addEventListener("blur", stop, { once: true })
}

function resizeBy(delta: number): void {
  ui.setDetailWidth(ui.detailWidth + delta)
}

function startSplitResize(event: PointerEvent): void {
  if (event.button !== 0 || !event.isPrimary) return
  endSplitResize?.()
  const region = event.currentTarget instanceof Element ? event.currentTarget.closest(".content-region") : null
  const contentWidth = region instanceof HTMLElement ? region.clientWidth : ui.shellWidth
  const width = Math.max(1, contentWidth - (detailOpen.value && !detailDrawer.value ? ui.detailWidth : 0))
  const startX = event.clientX
  const startRatio = ui.splitRatio
  splitResizing.value = true
  const move = (next: PointerEvent): void => {
    ui.setSplitRatio(startRatio + ((next.clientX - startX) / width) * 100)
  }
  const stop = (): void => {
    splitResizing.value = false
    window.removeEventListener("pointermove", move)
    window.removeEventListener("pointerup", stop)
    window.removeEventListener("pointercancel", stop)
    window.removeEventListener("blur", stop)
    if (endSplitResize === stop) endSplitResize = undefined
  }
  endSplitResize = stop
  window.addEventListener("pointermove", move)
  window.addEventListener("pointerup", stop, { once: true })
  window.addEventListener("pointercancel", stop, { once: true })
  window.addEventListener("blur", stop, { once: true })
}

function resizeSplitBy(delta: number): void {
  ui.setSplitRatio(ui.splitRatio + delta)
}

function focusMain(): void {
  panes.focused = false
  ui.activePane = "main"
}

function focusSplit(): void {
  panes.focused = false
  ui.activePane = "split"
}

/** A key pressed in the panel lying over the transcript, or with nothing focused. */
function drawerKey(target: EventTarget | null): boolean {
  if (!(target instanceof Element)) return false
  return target === document.body || target === document.documentElement || target.closest(".detail-region") !== null
}

/** Controls keep the panel: the header's panel button toggles it itself, and a link in the transcript may open a view in it. */
const KEEPS_DRAWER = 'a, button, input, select, textarea, summary, label, [role="button"], [contenteditable="true"]'

/** A press on the transcript beside the panel lying over it closes the panel; a control pressed there keeps it. */
function pressMain(event: PointerEvent): void {
  focusMain()
  const id = sessionId.value
  if (!detailDrawer.value || id === undefined) return
  if (event.target instanceof Element && event.target.closest(KEEPS_DRAWER) !== null) return
  panes.close(id)
}
</script>

<template>
  <div
    ref="root"
    class="app-shell"
    :data-mode="ui.shellMode"
    :data-sidebar-collapsed="!sidebarShown"
    :data-solo="soloWindow || undefined"
    :data-chat-route="chatRoute"
    :data-settings-route="settingsRoute"
    :data-page-header="pageHasOwnHeader ? 'true' : undefined"
    :data-detail-resizing="resizing ? 'true' : undefined"
    :data-split-resizing="splitResizing ? 'true' : undefined"
  >
    <ToastRegion />

    <header v-if="ui.shellMode === 'compact' && !settingsRoute" class="compact-header" data-tauri-drag-region="deep">
      <button v-if="!soloWindow" class="ui-icon-button" data-variant="ghost" data-size="md" type="button" :aria-label="t('sidebar.openMenu')" @click="ui.drawerOpen = true">
        <Menu aria-hidden="true" />
      </button>
      <span class="compact-title">{{ pageTitle }}</span>
    </header>

    <dialog v-if="ui.shellMode === 'compact' && !soloWindow" ref="drawer" class="drawer-content" @click="closeDrawerFromBackdrop" @close="ui.drawerOpen = false">
      <h2 class="sr-only">{{ t("sidebar.workspaces") }}</h2>
      <button autofocus class="ui-icon-button drawer-close" data-variant="ghost" data-size="md" type="button" :aria-label="t('sidebar.closeMenu')" @click="ui.drawerOpen = false">
        <X aria-hidden="true" />
      </button>
      <div class="sidebar-host" @pointerdown="panes.focused = false" @focusin="panes.focused = false">
        <AppSidebar @navigate="ui.drawerOpen = false" />
      </div>
    </dialog>

    <div v-if="ui.shellMode !== 'compact' && sidebarShown && !settingsRoute" class="sidebar-host" @pointerdown="panes.focused = false" @focusin="panes.focused = false">
      <AppSidebar />
    </div>

    <div
      class="content-region"
      :data-has-detail="detailOpen"
      :data-detail-expanded="layout?.expanded === true"
      :data-split="splitId !== undefined"
      :style="{ '--detail-width': `${ui.detailWidth}px`, '--split-ratio': ui.splitRatio }"
    >
      <main id="main" class="main-region" :aria-label="t('a11y.mainContent')" :data-active="splitId !== undefined && ui.activePane === 'main'" @pointerdown="pressMain" @focusin="focusMain">
        <button v-if="!soloWindow && ui.sidebarCollapsed && ui.shellMode !== 'compact' && !settingsRoute" class="ui-icon-button sidebar-reopen" data-variant="ghost" data-size="md" type="button" :aria-label="t('sidebar.openMenu')" v-tooltip="withKeys(t('sidebar.openMenu'), 'toggleSidebar')" @click="ui.sidebarCollapsed = false">
          <PanelLeftOpen aria-hidden="true" />
        </button>
        <div v-if="titleBarStrip" class="window-titlebar" data-tauri-drag-region="deep" />
        <header v-if="!settingsRoute" class="main-header" data-tauri-drag-region="deep">
          <div><p>{{ t("brand.product") }} {{ connection.hello?.serverVersion }}</p><strong>{{ pageTitle }}</strong></div>
        </header>
        <p v-if="connection.phase === 'reconnecting'" class="reconnect-banner" role="status">{{ t("page.reconnecting") }}</p>
        <RouterView v-slot="{ Component, route: current }">
          <KeepAlive :max="4" include="ChatPage">
            <component :is="Component" :key="current.name === 'chat-session' ? `chat:${String(current.params.sessionId)}` : (settingsRoute ? 'settings' : current.fullPath)" />
          </KeepAlive>
        </RouterView>
      </main>

      <div
        v-if="splitId"
        class="split-resizer"
        role="separator"
        aria-orientation="vertical"
        :aria-label="t('split.resize')"
        :aria-valuenow="ui.splitRatio"
        aria-valuemin="30"
        aria-valuemax="70"
        :aria-valuetext="`${ui.splitRatio}%`"
        :data-resizing="splitResizing ? 'true' : undefined"
        tabindex="0"
        @pointerdown.prevent="startSplitResize"
        @dblclick="ui.setSplitRatio(50)"
        @keydown.left.prevent="resizeSplitBy(-5)"
        @keydown.right.prevent="resizeSplitBy(5)"
      >
        <span v-if="splitResizing" class="resizer-pill" aria-hidden="true">{{ Math.round(ui.splitRatio) }}% / {{ Math.round(100 - ui.splitRatio) }}%</span>
      </div>

      <section v-if="splitId" class="split-region" :aria-label="t('split.region')" :data-active="ui.activePane === 'split'" @pointerdown="focusSplit" @focusin="focusSplit">
        <ChatPage :key="splitId" :session-id="splitId" pane="split" />
      </section>

      <div
        v-if="detailOpen"
        class="detail-resizer"
        role="separator"
        aria-orientation="vertical"
        :aria-label="t('lines.resize')"
        :aria-valuenow="ui.detailWidth"
        :aria-valuemin="320"
        :aria-valuemax="720"
        :data-resizing="resizing ? 'true' : undefined"
        tabindex="0"
        @pointerdown.prevent="startResize"
        @dblclick="ui.setDetailWidth(420)"
        @keydown.left.prevent="resizeBy(16)"
        @keydown.right.prevent="resizeBy(-16)"
      >
        <span v-if="resizing" class="resizer-pill" aria-hidden="true">{{ Math.round(ui.detailWidth) }}px · {{ t("shell.doubleClickReset") }}</span>
      </div>
      <div v-if="detailDrawer && sessionId" class="detail-scrim" aria-hidden="true" @pointerdown="panes.close(sessionId)" />
      <aside v-if="detailOpen && sessionId" class="detail-region" data-active="true" :aria-label="t('detail.panel')" @pointerdown="panes.focused = true" @focusin="panes.focused = true">
        <DetailPanel :session-id="sessionId" />
      </aside>
    </div>

    <NewLineDialog v-if="ui.newLine" />
    <EndLineDialog v-if="ui.endingLine" />
    <ShortcutsDialog :command="paletteCommand" />
    <GlobalAttentionDock />
    <SessionSwitcher :pane="activePane" :command="paletteCommand" />
  </div>
</template>

<style scoped>
.resizer-pill { position: absolute; top: 50%; left: 50%; z-index: var(--z-popover); padding: 3px 9px; border: 1px solid color-mix(in oklab, var(--primary) 35%, var(--border)); border-radius: var(--radius-pill); background: var(--card); color: var(--foreground); font-family: var(--font-mono); font-size: var(--text-2xs); font-variant-numeric: tabular-nums; white-space: nowrap; box-shadow: var(--shadow-pop); pointer-events: none; transform: translate(-50%, -50%); }
.detail-scrim { position: absolute; inset: 0; z-index: calc(var(--z-popover) - 2); background: rgb(2 7 19 / 18%); animation: detail-scrim-in var(--duration-fast) var(--ease-out) both; }
@keyframes detail-scrim-in { from { opacity: 0; } }
@media (prefers-reduced-motion: reduce) { .detail-scrim { animation: none; } }
.sidebar-host { display: flex; grid-column: 1; min-width: 0; min-height: 0; }
.sidebar-host > :deep(.app-sidebar) { width: 100%; min-width: 0; flex: 1; }
.drawer-content > .sidebar-host { height: 100%; }
</style>
