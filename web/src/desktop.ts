declare global {
  interface Window {
    __TAURI__?: { core: { invoke<T>(command: string, args?: Record<string, unknown>): Promise<T> } }
    /** Set by the desktop app in a window that shows an SSH host's workspace. */
    __LACUS_REMOTE__?: { name: string }
  }
}

/**
 * The SSH host whose workspace this desktop window shows: its folders are on that computer,
 * so none of the desktop app's commands are offered here.
 */
export const remoteHost = typeof window !== "undefined" ? window.__LACUS_REMOTE__?.name : undefined

/** Whether the page is in a desktop app window, its own workspace's or an SSH host's. */
export const inDesktopShell = typeof window !== "undefined" && window.__TAURI__ !== undefined

/** The desktop app's commands, in its own workspace's windows only. */
const shell = inDesktopShell && remoteHost === undefined ? window.__TAURI__ : undefined

/** The desktop app in an SSH host's window, which may only report what runs (`quitGuard`). */
const remoteShell = inDesktopShell && remoteHost !== undefined ? window.__TAURI__ : undefined

export const canChooseWorkspace = shell !== undefined

/**
 * The desktop window on macOS draws no title bar: the page runs under the window
 * controls, leaves them room at its top-left and drags the window from its top bars.
 */
export const overlayTitleBar = inDesktopShell && navigator.userAgent.includes("Mac")

/**
 * This window shows one Session, opened from the main window's menu. It has
 * no sidebar, and the background work (notifications, auto-archive, CI
 * auto-fix, keeping the computer awake) stays with the main window.
 */
export const soloWindow = canChooseWorkspace && new URLSearchParams(window.location.search).has("solo")

/**
 * This window is the quick entry box a global shortcut brings up over any
 * app (`/quick`): it shows only the box, and the main window keeps the
 * background work.
 */
export const quickWindow = canChooseWorkspace && window.location.pathname === "/quick"

/**
 * Sets the desktop app's quick entry shortcut, an accelerator such as
 * `Control+Alt+KeyL`; empty turns it off. Rejects when it cannot be registered.
 */
export async function setQuickEntryShortcut(shortcut: string): Promise<void> {
  await shell?.core.invoke("quick_entry_shortcut", { shortcut })
}

/** Tells the desktop app the quick entry box has drawn, so its window shows. */
export function quickEntryReady(): void {
  void shell?.core.invoke("quick_entry_ready").catch(() => undefined)
}

/** Puts the quick entry box away; with a Session, the main window opens it. */
export function closeQuickEntry(session?: string): void {
  void shell?.core.invoke("quick_entry_close", { session: session ?? null }).catch(() => undefined)
}

/** Opens a Session in a desktop window of its own, or brings that window forward. */
export async function openSessionWindow(sessionId: string): Promise<void> {
  if (!shell) throw new Error("Session windows need the desktop app")
  await shell.core.invoke("open_session_window", { sessionId })
}

/**
 * Saves a file under a name the user may change: the desktop app asks with
 * the macOS save panel and answers where the file went, or undefined when the
 * user cancels; a browser downloads it and answers its name.
 */
export async function saveFile(name: string, data: string | Blob, mime?: string): Promise<string | undefined> {
  const tauri = shell
  if (tauri === undefined) {
    const url = URL.createObjectURL(typeof data === "string" ? new Blob([data], { type: mime ?? mimeOf(name) }) : data)
    const link = document.createElement("a")
    link.href = url
    link.download = name
    link.click()
    setTimeout(() => URL.revokeObjectURL(url), 60_000)
    return name
  }
  const file = typeof data === "string" ? { text: data } : { base64: await base64Of(data) }
  return await tauri.core.invoke<string | null>("save_file", { name, ...file }) ?? undefined
}

/** The MIME type a browser download uses when the caller names none, from the file's extension. */
function mimeOf(name: string): string {
  const lower = name.toLowerCase()
  if (lower.endsWith(".csv")) return "text/csv;charset=utf-8"
  if (lower.endsWith(".json")) return "application/json;charset=utf-8"
  if (lower.endsWith(".txt")) return "text/plain;charset=utf-8"
  return "text/markdown;charset=utf-8"
}

async function base64Of(blob: Blob): Promise<string> {
  const bytes = new Uint8Array(await blob.arrayBuffer())
  let binary = ""
  for (let start = 0; start < bytes.length; start += 0x8000) binary += String.fromCharCode(...bytes.subarray(start, start + 0x8000))
  return btoa(binary)
}

export async function chooseWorkspace(initialDirectory: string): Promise<string | null> {
  if (!shell) throw new Error("The native folder picker is unavailable")
  return shell.core.invoke<string | null>("choose_workspace", { initialDirectory: initialDirectory || null })
}

/**
 * Opens an absolute path with its default application, or shows it in Finder
 * (`reveal`, and whatever the shell will not open).
 */
export async function openWorkspacePath(path: string, reveal: boolean): Promise<void> {
  if (!shell) throw new Error("Opening files needs the desktop app")
  await shell.core.invoke("open_workspace_path", { path, reveal })
}

/**
 * Alerts the user through the system. The desktop shell drops it while the window is in front
 * showing that Session, and routes a click back to the Session.
 */
export function notifyDesktop(title: string, body: string, options?: { sessionId?: string; activeSession?: boolean; sound?: boolean }): void {
  void shell?.core.invoke("notify_attention", {
    title,
    body,
    sessionId: options?.sessionId ?? null,
    activeSession: options?.activeSession ?? null,
    sound: options?.sound ?? true,
  }).catch(() => undefined)
}

/** Removes delivered system notifications for one Session. */
export function clearSessionNotifications(sessionId: string): void {
  void shell?.core.invoke("clear_session_notifications", { sessionId }).catch(() => undefined)
}

/** One file or folder the user dropped from Finder onto a workspace window. */
export type DesktopDropItem = { path: string; name: string; isDir: boolean }

/** A native drag over a workspace window, positioned in CSS pixels relative to the page. */
export type DesktopDropEvent =
  | { type: "enter"; x: number; y: number; count: number }
  | { type: "over"; x: number; y: number }
  | { type: "leave" }
  | { type: "drop"; x: number; y: number; items: DesktopDropItem[] }

const IMAGE_EXTENSIONS: readonly string[] = [".png", ".jpg", ".jpeg", ".webp", ".gif"]
const DOCUMENT_EXTENSIONS: readonly string[] = [".pdf", ".docx", ".xlsx", ".pptx", ".csv", ".rtf", ".odt", ".ods", ".odp", ".epub"]

function dropExtension(item: DesktopDropItem): string {
  const name = (item.name || item.path).toLowerCase()
  const dot = name.lastIndexOf(".")
  return dot === -1 ? "" : name.slice(dot)
}

/**
 * Splits dropped paths into `@` mentions and visual attachments: images always attach,
 * documents outside the workspace attach, and other files or folders outside it mention
 * their absolute path while files and folders inside it mention their path under `cwd`.
 */
export function classifyDroppedItems(items: readonly DesktopDropItem[], cwd?: string): { mentions: Array<{ label: string; path: string }>; attachPaths: string[] } {
  const mentions: Array<{ label: string; path: string }> = []
  const attachPaths: string[] = []
  const base = cwd === undefined || cwd === "" ? undefined : cwd.replace(/\\/g, "/").replace(/\/+$/, "")
  for (const item of items) {
    const path = item.path.replace(/\\/g, "/").replace(/\/+$/, "")
    const extension = dropExtension(item)
    if (!item.isDir && IMAGE_EXTENSIONS.includes(extension)) {
      attachPaths.push(item.path)
      continue
    }
    if (base !== undefined && (path === base || path.startsWith(`${base}/`))) {
      const relative = path === base ? item.name : path.slice(base.length + 1)
      mentions.push({ label: `@${relative}${item.isDir ? "/" : ""}`, path: item.path })
      continue
    }
    if (!item.isDir && DOCUMENT_EXTENSIONS.includes(extension)) {
      attachPaths.push(item.path)
      continue
    }
    mentions.push({ label: `@${item.path}${item.isDir ? "/" : ""}`, path: item.path })
  }
  return { mentions, attachPaths }
}

/** Reads a file dropped onto a workspace window as a `File`, for attachments that need bytes. */
export async function readDroppedFile(path: string): Promise<File> {
  if (!shell) throw new Error("Reading dropped files needs the desktop app")
  const payload = await shell.core.invoke<{ name: string; mime: string; base64: string }>("read_dropped_file", { path })
  const binary = atob(payload.base64)
  const bytes = new Uint8Array(binary.length)
  for (let index = 0; index < binary.length; index++) bytes[index] = binary.charCodeAt(index)
  return new File([bytes], payload.name, { type: payload.mime })
}

/** Closes the desktop app window that asked, hiding the main window. */
export async function closeDesktopWindow(): Promise<void> {
  await (shell ?? remoteShell)?.core.invoke("close_window")
}

/** An application the desktop app opens a folder in: an editor, a terminal or Finder. */
export type DesktopApp = { id: string; name: string; kind: "editor" | "terminal" | "finder"; icon?: string }

let installed: Promise<DesktopApp[]> | undefined

/** The editors, terminals and Finder installed, asked for once per page load; none outside the desktop app. */
export function installedApps(): Promise<DesktopApp[]> {
  const tauri = shell
  if (tauri === undefined) return Promise.resolve([])
  installed ??= tauri.core.invoke<DesktopApp[]>("installed_apps").catch(() => {
    installed = undefined
    return []
  })
  return installed
}

/** Opens an absolute path in one of the installed applications. */
export async function openInApp(id: string, path: string): Promise<void> {
  if (!shell) throw new Error("Opening a folder in another app needs the desktop app")
  await shell.core.invoke("open_in_app", { id, path })
}

const ipcEpoch = `${Date.now()}-${Math.random().toString(36).slice(2)}`

let awakeSeq = 0
let awakeInFlight = false
let pendingAwake: { active: boolean; seq: number } | undefined

function flushKeepAwake(): void {
  if (awakeInFlight || pendingAwake === undefined || !shell) return
  const next = pendingAwake
  pendingAwake = undefined
  awakeInFlight = true
  void shell.core.invoke("keep_awake", { active: next.active, epoch: ipcEpoch, seq: next.seq })
    .catch(() => undefined)
    .finally(() => {
      awakeInFlight = false
      flushKeepAwake()
    })
}

/** Keeps the computer from idle-sleeping while `active`; a browser has no such control. */
export function keepAwake(active: boolean): void {
  if (!shell) return
  pendingAwake = { active, seq: ++awakeSeq }
  flushKeepAwake()
}

/**
 * How many Sessions run: quitting the desktop app, which stops their turns,
 * asks first while any does; in an SSH host's window, so does closing it.
 */
export function quitGuard(running: number): void {
  void (shell ?? remoteShell)?.core.invoke("quit_guard", { running }).catch(() => undefined)
}

/** A Session the desktop app's menu bar item lists, and what one waiting on the operator waits for. */
export type MenuBarEntry = { id: string; title: string; waitsFor?: "approval" | "question" | "plan" }

let menuBarSeq = 0
let menuBarInFlight = false
let pendingMenuBar: { shown: boolean; waiting: MenuBarEntry[]; running: MenuBarEntry[]; seq: number } | undefined

function flushMenuBarStatus(): void {
  if (menuBarInFlight || pendingMenuBar === undefined || !shell) return
  const next = pendingMenuBar
  pendingMenuBar = undefined
  menuBarInFlight = true
  void shell.core.invoke("menu_bar_status", {
    shown: next.shown,
    waiting: next.waiting,
    running: next.running,
    epoch: ipcEpoch,
    seq: next.seq,
  })
    .catch(() => undefined)
    .finally(() => {
      menuBarInFlight = false
      flushMenuBarStatus()
    })
}

/** What the desktop app's menu bar item shows: whether it shows at all, and the Sessions waiting on the operator and running. */
export function menuBarStatus(shown: boolean, waiting: readonly MenuBarEntry[], running: readonly MenuBarEntry[]): void {
  if (!shell) return
  pendingMenuBar = {
    shown,
    waiting: [...waiting],
    running: [...running],
    seq: ++menuBarSeq,
  }
  flushMenuBarStatus()
}

/** Lets the desktop window's preview frame show a dev server on this computer; a browser needs nothing. */
export async function showPreview(url: string): Promise<void> {
  await shell?.core.invoke("show_preview", { url })
}

/** A computer the desktop app opens a workspace window on over `ssh`. */
export type SshHost = { id: string; name: string; destination: string; port?: number; identityFile?: string; connected: boolean }

/** A host as saved: no id adds one. */
export type SshHostInput = { id?: string; name: string; destination: string; port?: number; identityFile?: string }

/** The SSH hosts the desktop app keeps; none elsewhere. */
export async function sshHosts(): Promise<SshHost[]> {
  return await shell?.core.invoke<SshHost[]>("ssh_hosts") ?? []
}

export async function saveSshHost(input: SshHostInput): Promise<SshHost> {
  if (!shell) throw new Error("SSH hosts need the desktop app")
  return { ...await shell.core.invoke<Omit<SshHost, "connected">>("save_ssh_host", { input }), connected: false }
}

export async function removeSshHost(id: string): Promise<void> {
  if (!shell) throw new Error("SSH hosts need the desktop app")
  await shell.core.invoke("remove_ssh_host", { id })
}

/**
 * Opens the host's workspace in a window of its own, or brings that window forward: the first
 * time it copies Lacus there, then starts it and forwards its port, which may take a while.
 */
export async function openSshHost(id: string): Promise<void> {
  if (!shell) throw new Error("SSH hosts need the desktop app")
  await shell.core.invoke("open_ssh_host", { id })
}

/** Whether Lacus.app itself holds a macOS permission, asked from its main process. */
export type DesktopPermissionInfo = {
  accessibility: boolean
  screenRecording: boolean
  bundlePath?: string
  adHocSigned: boolean
}

export async function computerPermissionInfo(): Promise<DesktopPermissionInfo> {
  if (!shell) throw new Error("Computer permissions need the desktop app")
  return await shell.core.invoke<DesktopPermissionInfo>("computer_permission_info")
}

export async function requestComputerPermission(permission: "accessibility" | "screenRecording"): Promise<DesktopPermissionInfo> {
  if (!shell) throw new Error("Computer permissions need the desktop app")
  return await shell.core.invoke<DesktopPermissionInfo>("request_computer_permission", { permission })
}

export async function restartLocalService(): Promise<void> {
  if (!shell) throw new Error("Restarting the local service needs the desktop app")
  await shell.core.invoke("restart_local_service")
}

export async function revealAppBundle(): Promise<void> {
  if (!shell) throw new Error("Showing Lacus.app needs the desktop app")
  await shell.core.invoke("reveal_app_bundle")
}
