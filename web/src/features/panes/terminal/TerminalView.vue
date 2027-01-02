<script setup lang="ts">
import { computed, nextTick, onActivated, onBeforeUnmount, onDeactivated, onMounted, ref, watch } from "vue"
import { useI18n } from "vue-i18n"
import { Terminal, type IDecoration, type ILink, type ILinkProvider, type IMarker, type ITheme } from "@xterm/xterm"
import { FitAddon } from "@xterm/addon-fit"
import { ArrowDown, CaseSensitive, ChevronDown, ChevronUp, Copy, MessageSquarePlus, Regex, Search, X } from "lucide-vue-next"
import "@xterm/xterm/css/xterm.css"
import { copyText } from "../../../clipboard"
import { recentlyComposing } from "../../../components/dialog-ime"
import { matchShortcut, shortcutContext, type ShortcutCommand } from "../../../app/shortcuts"
import { ConnectionLost, RpcError } from "../../../rpc/client"
import { readAck } from "../../../rpc/read"
import { readTerminalChunk } from "../../../rpc/terminal"
import { useAppearanceStore } from "../../../stores/appearance"
import { useConnectionStore } from "../../../stores/connection"
import { useFilesStore } from "../../../stores/files"
import { usePanesStore } from "../../../stores/panes"
import { localUrl, usePreviewsStore } from "../../../stores/previews"
import { useSessionsStore } from "../../../stores/sessions"
import { useTerminalsStore } from "../../../stores/terminals"
import { useToastStore } from "../../../stores/toast"
import { useUiStore } from "../../../stores/ui"
import { searchTerminalBuffer, TERMINAL_SEARCH_LIMIT, type TerminalSearchMatch } from "./terminal-search"

/**
 * One server terminal drawn by xterm.js: it replays the output the server
 * kept, then long-polls `terminal.read`, and sends keystrokes and its size.
 */
const props = withDefaults(defineProps<{ terminalId: string; sessionId: string; visible?: boolean; panelActive?: boolean }>(), { visible: true, panelActive: true })
const emit = defineEmits<{ exited: [terminalId: string, exitCode?: number]; gone: [terminalId: string]; restart: []; activity: [terminalId: string] }>()
const { t } = useI18n()
const connection = useConnectionStore()
const panes = usePanesStore()
const ui = useUiStore()
const appearance = useAppearanceStore()
const files = useFilesStore()
const previews = usePreviewsStore()
const sessions = useSessionsStore()
const terminals = useTerminalsStore()
const toast = useToastStore()
const host = ref<HTMLDivElement>()
const selection = ref("")
const atBottom = ref(true)
let terminal: Terminal | undefined
let fit: FitAddon | undefined
let resizeObserver: ResizeObserver | undefined
let themeObserver: MutationObserver | undefined
let disposed = false
let active = false
let initStarted = false
let cursor = 0
let writes = Promise.resolve()
let sentSize = ""
let frame = 0
let stopConnected: (() => void) | undefined
let pumpGeneration = 0
let exited = false

/** The app shortcuts the shell runs; keystrokes matching them pass through xterm untouched. */
const SHELL_SHORTCUTS: ReadonlySet<ShortcutCommand> = new Set([
  "newSession", "showShortcuts", "searchSessions", "switchPreviousSession", "toggleSidebar", "toggleTerminal", "togglePreview",
  "togglePlan", "toggleGit", "goToFile", "toggleFileList", "goToSymbol", "toggleDiff", "toggleFiles", "closePane", "toggleExpandPane", "switchPane",
  "nextTerminal", "prevTerminal", "newTerminal", "nextAttentionSession", "openAttentionDock", "openSettings",
  "findInSession", "openModelMenu", "openModeMenu", "prevTurn", "nextTurn", "jumpNextError",
  "cycleEffort", "cycleTranscriptMode", "toggleAllWork", "copyLastReply", "openOutline",
])
const shortcutKeys = shortcutContext()
const selectionKeys = shortcutKeys.mac ? "⌘⇧L" : "Ctrl+Shift+L"
const findNextKeys = shortcutKeys.mac ? "⌘G" : "Ctrl+G"
const findPrevKeys = shortcutKeys.mac ? "⇧⌘G" : "Shift+Ctrl+G"

const findOpen = ref(false)
const findQuery = ref("")
const findTerm = ref("")
const findMatchCase = ref(false)
const findRegex = ref(false)
const findIndex = ref(0)
const findMatches = ref<TerminalSearchMatch[]>([])
const findInvalid = ref(false)
const findInput = ref<HTMLInputElement>()
let findTimer: ReturnType<typeof setTimeout> | undefined
const findError = computed(() => findInvalid.value ? t("terminal.searchInvalidRegex") : "")
const findCount = computed(() => {
  if (findInvalid.value || findTerm.value === "") return ""
  if (findMatches.value.length === 0) return "0"
  const total = findMatches.value.length >= TERMINAL_SEARCH_LIMIT ? `${TERMINAL_SEARCH_LIMIT}+` : String(findMatches.value.length)
  return t("terminal.searchCount", { current: findIndex.value + 1, total })
})

const decorations: Array<{ index: number; decoration: IDecoration }> = []
const markers: IMarker[] = []
let decorationListeners: Array<{ dispose(): void }> = []
let decorationsAvailable = true
const MAX_SEARCH_DECORATIONS = 200
let decoratedStart = 0
let decoratedEnd = 0

const TERMINAL_URL = /(?:(?:https?:\/\/)?(?:localhost|127\.0\.0\.1):\d+(?:[/?#][^\s"'<>]*)?|https?:\/\/[^\s"'<>]+)/gi
const TERMINAL_PATH = /(?<![\w./-])((?:~\/|\.{1,2}\/|\/)?(?:[\w.@+-]+\/)*[\w.@+-]+\.[A-Za-z0-9][A-Za-z0-9-]*):(\d+)(?::(\d+))?/g
type TerminalLinkTarget = { kind: "url"; url: string } | { kind: "external-url"; url: string } | { kind: "file"; path: string; line: number }
type TerminalLink = { start: number; end: number; text: string; target: TerminalLinkTarget }

function trimUrl(url: string): string {
  let end = url.length
  while (end > 0 && /[.,;:!?)\]}]/.test(url[end - 1] ?? "")) end--
  return url.slice(0, end)
}

function findTerminalLinks(text: string): TerminalLink[] {
  const links: TerminalLink[] = []
  const urlRanges: Array<{ start: number; end: number }> = []
  for (const match of text.matchAll(TERMINAL_URL)) {
    const start = match.index ?? 0
    const end = start + match[0].length
    urlRanges.push({ start, end })
    const trimmed = trimUrl(match[0])
    const local = localUrl(trimmed)
    if (local !== undefined) {
      links.push({ start, end: start + trimmed.length, text: trimmed, target: { kind: "url", url: local } })
    } else if (/^https?:\/\/[^\s"'<>]+$/i.test(trimmed)) {
      links.push({ start, end: start + trimmed.length, text: trimmed, target: { kind: "external-url", url: trimmed } })
    }
  }
  for (const match of text.matchAll(TERMINAL_PATH)) {
    const start = match.index ?? 0
    const end = start + match[0].length
    if (urlRanges.some((range) => start < range.end && end > range.start)) continue
    const line = Number(match[2])
    if (!Number.isSafeInteger(line) || line <= 0) continue
    links.push({ start, end, text: match[0], target: { kind: "file", path: match[1]!, line } })
  }
  return links.sort((left, right) => left.start - right.start || left.end - right.end)
}

function resolveWorkspacePath(path: string): string {
  if (path.startsWith("/") || path.startsWith("~/")) return path
  const base = sessions.byId.get(props.sessionId)?.cwd ?? ""
  const relative = path.replace(/^\.\//, "")
  return base === "" ? relative : `${base.replace(/\/+$/, "")}/${relative}`
}

function openTerminalLink(target: TerminalLinkTarget): void {
  if (target.kind === "url") {
    void previews.show(props.sessionId, target.url).catch((cause: unknown) => {
      toast.push({ tone: "danger", title: t("chat.openFailed"), description: cause instanceof Error ? cause.message : String(cause) })
    })
    return
  }
  if (target.kind === "external-url") {
    window.open(target.url, "_blank", "noopener,noreferrer")
    return
  }
  void files.open(props.sessionId, resolveWorkspacePath(target.path), { line: target.line, endLine: target.line }).then((opened) => {
    if (!opened) toast.push({ tone: "danger", title: t("terminal.fileNotInWorkspace"), description: target.path })
  }, (cause: unknown) => {
    toast.push({ tone: "danger", title: t("chat.openFailed"), description: cause instanceof Error ? cause.message : String(cause) })
  })
}

function terminalLinkProvider(): ILinkProvider {
  return {
    provideLinks(bufferLineNumber, callback) {
      const current = terminal
      const line = current?.buffer.active.getLine(bufferLineNumber - 1)
      if (current === undefined || line === undefined) {
        callback(undefined)
        return
      }
      let text = ""
      const starts: number[] = []
      const ends: number[] = []
      for (let col = 0; col < line.length; col++) {
        const cell = line.getCell(col)
        if (cell === undefined) break
        const width = cell.getWidth()
        if (width === 0) continue
        const raw = cell.getChars()
        const chars = raw === "" ? " " : raw
        text += chars
        for (let index = 0; index < chars.length; index++) {
          starts.push(col + 1)
          ends.push(col + width)
        }
      }
      const found = findTerminalLinks(text)
      if (found.length === 0) {
        callback(undefined)
        return
      }
      callback(found.map((entry): ILink => ({
        range: { start: { x: starts[entry.start]!, y: bufferLineNumber }, end: { x: ends[entry.end - 1]!, y: bufferLineNumber } },
        text: entry.text,
        activate: () => { openTerminalLink(entry.target) },
      })))
    },
  }
}

function updateScroll(position?: number): void {
  const buffer = terminal?.buffer.active
  if (buffer === undefined) return
  atBottom.value = (position ?? buffer.viewportY) >= buffer.baseY
}

function scrollToBottom(): void {
  terminal?.scrollToBottom()
  atBottom.value = true
}

function clear(): void {
  terminal?.clear()
  atBottom.value = true
  if (findOpen.value) runSearch()
  else clearDecorations()
}

function focus(): void {
  terminal?.focus()
}

async function openFind(): Promise<void> {
  findOpen.value = true
  await nextTick()
  const input = findInput.value
  input?.focus()
  input?.select()
}

/** The last `maxLines` non-empty logical lines of the terminal buffer, with wrapped rows joined. */
function recentOutput(maxLines = 40): string {
  const current = terminal
  const buffer = current?.buffer?.active
  if (buffer === undefined || maxLines <= 0) return ""
  const limit = Math.max(1, Math.floor(maxLines))
  const collected: string[] = []
  let parts: string[] = []
  let pending = false
  const flush = (): void => {
    if (!pending) return
    const text = parts.join("")
    if (text.trim() !== "") collected.push(text)
    parts = []
    pending = false
  }
  for (let row = buffer.length - 1; row >= 0 && collected.length < limit; row--) {
    const line = buffer.getLine(row)
    if (line === undefined) continue
    const text = line.translateToString(true)
    if (line.isWrapped) {
      parts.unshift(text)
      pending = true
      continue
    }
    parts.unshift(text)
    pending = true
    flush()
  }
  flush()
  return collected.reverse().slice(-limit).join("\n")
}

defineExpose({ clear, focus, openFind, recentOutput })

function terminalFontSize(): number {
  return Math.max(11, appearance.fontSize - 2)
}

function updateSelection(): void {
  const text = terminal?.getSelection() ?? ""
  selection.value = text.trim() === "" ? "" : text
}

function isSelectionShortcut(event: KeyboardEvent): boolean {
  return (event.metaKey || event.ctrlKey) && event.shiftKey && !event.altKey && (event.code === "KeyL" || event.key.toLowerCase() === "l")
}

function addSelectionToMessage(): void {
  const text = selection.value.replace(/\n+$/, "")
  if (text.trim() === "") return
  const longest = Math.max(2, ...[...text.matchAll(/`+/g)].map((run) => run[0].length))
  const fence = "`".repeat(longest + 1)
  ui.requestComposerInsert(props.sessionId, `${fence}text\n${text}\n${fence}`)
  terminal?.clearSelection()
  selection.value = ""
}

async function copySelection(): Promise<void> {
  const text = selection.value
  if (text === "") return
  try {
    await copyText(text)
    toast.push({ tone: "success", title: t("terminal.selectionCopied") })
  } catch {
    toast.push({ tone: "danger", title: t("chat.copyFailed") })
  }
}

function findSelection(): void {
  const text = selection.value
  if (text === "") return
  clearTimeout(findTimer)
  findOpen.value = true
  findQuery.value = text
  findTerm.value = text
  void nextTick(() => {
    findInput.value?.focus()
    findInput.value?.select?.()
  })
}

/** ANSI colors in the lake palette: blues from the app icon (deep lake, lake, bright lake, shallow water, ice white), the rest the status tones of styles/global.css, readable on its --background. */
const LIGHT: ITheme = { black: "#0c213a", red: "#c32831", green: "#087961", yellow: "#9e5a03", blue: "#0668bf", magenta: "#9c3b96", cyan: "#197d99", white: "#53677b", brightBlack: "#697d8e", brightRed: "#d73e41", brightGreen: "#0d8f73", brightYellow: "#b56d13", brightBlue: "#0b80d6", brightMagenta: "#b357ad", brightCyan: "#0e93e9", brightWhite: "#94a8b6" }
const DARK: ITheme = { black: "#273445", red: "#f47a79", green: "#53d1ab", yellow: "#eeb154", blue: "#0e93e9", magenta: "#d886d1", cyan: "#88dcf9", white: "#dbedf5", brightBlack: "#8b9fac", brightRed: "#ffa09c", brightGreen: "#80e9c6", brightYellow: "#facc7e", brightBlue: "#56b8f2", brightMagenta: "#e9a7e3", brightCyan: "#b6ebfe", brightWhite: "#e3f7ff" }

/** xterm takes sRGB hex; a canvas pixel converts the theme's CSS colors, oklch among them. */
const paint = document.createElement("canvas").getContext("2d", { willReadFrequently: true })
function rgb(color: string): string {
  if (paint === null) return color
  paint.clearRect(0, 0, 1, 1)
  paint.fillStyle = "#000"
  paint.fillStyle = color
  paint.fillRect(0, 0, 1, 1)
  return `#${[...paint.getImageData(0, 0, 1, 1).data.slice(0, 3)].map((channel) => channel.toString(16).padStart(2, "0")).join("")}`
}

function theme(element?: HTMLElement): ITheme {
  const style = element !== undefined && element.isConnected
    ? getComputedStyle(element)
    : getComputedStyle(document.documentElement)
  const color = (name: string) => rgb(style.getPropertyValue(name).trim())
  return {
    ...(document.documentElement.classList.contains("dark") ? DARK : LIGHT),
    background: color("--background"),
    foreground: color("--foreground"),
    cursor: color("--foreground"),
    cursorAccent: color("--background"),
    selectionBackground: `${color("--primary")}55`,
  }
}

let delayTimer: ReturnType<typeof setTimeout> | undefined
let delayResolve: (() => void) | undefined

function cancelDelay(): void {
  if (delayTimer !== undefined) {
    clearTimeout(delayTimer)
    delayTimer = undefined
  }
  const resolve = delayResolve
  delayResolve = undefined
  resolve?.()
}

function delay(ms: number): Promise<void> {
  cancelDelay()
  return new Promise((resolve) => {
    delayResolve = resolve
    delayTimer = setTimeout(() => {
      delayTimer = undefined
      delayResolve = undefined
      resolve()
    }, ms)
  })
}

function connected(): Promise<void> {
  if (connection.phase === "connected") return Promise.resolve()
  stopConnected?.()
  return new Promise((resolve) => {
    let done = false
    let stop: (() => void) | undefined
    const finish = (): void => {
      if (done) return
      done = true
      stop?.()
      if (stopConnected === finish) stopConnected = undefined
      resolve()
    }
    stop = watch(() => connection.phase, (phase) => {
      if (phase === "connected") finish()
    })
    stopConnected = finish
  })
}

function fitSize(): void {
  if (disposed || terminal === undefined || fit === undefined || host.value === undefined || host.value.offsetParent === null) return
  fit.fit()
  const size = `${terminal.cols}x${terminal.rows}`
  if (size === sentSize) return
  sentSize = size
  void connection.client.call("terminal.resize", { terminalId: props.terminalId, cols: terminal.cols, rows: terminal.rows }, readAck).catch(() => { sentSize = "" })
}

const WRITE_TIMEOUT_MS = 8_000
let pendingWrite = ""
let writeFlushScheduled = false

function send(data: string): void {
  if (disposed || exited || connection.phase !== "connected") return
  pendingWrite += data
  if (writeFlushScheduled) return
  writeFlushScheduled = true
  queueMicrotask(() => {
    writeFlushScheduled = false
    const chunk = pendingWrite
    pendingWrite = ""
    if (chunk === "" || disposed || exited || connection.phase !== "connected") return
    const terminalId = props.terminalId
    writes = writes
      .then(() => {
        if (disposed || exited || connection.phase !== "connected") return
        return connection.client.call("terminal.write", { terminalId, data: chunk }, readAck, WRITE_TIMEOUT_MS)
      })
      .catch(() => {
        // Drop failed write cleanly without blocking subsequent input for 30s.
      })
  })
}

async function pump(): Promise<void> {
  const gen = ++pumpGeneration
  const stopped = () => disposed || !active || exited || gen !== pumpGeneration
  while (!stopped()) {
    if (connection.phase !== "connected") {
      await connected()
      if (stopped()) return
      sentSize = ""
      fitSize()
      continue
    }
    try {
      const chunk = await connection.client.call("terminal.read", { terminalId: props.terminalId, cursor, waitMs: 20_000 }, readTerminalChunk, 30_000)
      if (stopped() || terminal === undefined) return
      if (chunk.reset) {
        terminal.reset()
        clearDecorations()
        findMatches.value = []
        findIndex.value = 0
        findInvalid.value = false
      }
      if (chunk.data !== "") {
        terminals.appendRecent(props.terminalId, chunk.data, chunk.reset)
        if (!props.visible) emit("activity", props.terminalId)
        if (chunk.reset) terminal.write(chunk.data, () => { if (!disposed && terminal !== undefined && findOpen.value) runSearch() })
        else terminal.write(chunk.data)
      } else if (chunk.reset) {
        terminals.appendRecent(props.terminalId, "", true)
        if (findOpen.value) runSearch()
      }
      cursor = chunk.cursor
      if (chunk.exited) {
        exited = true
        const notice = chunk.exitCode === undefined ? t("terminal.ended") : t("terminal.exited", { code: chunk.exitCode })
        terminal.write(`\r\n\x1b[2m${notice}\x1b[0m\r\n`)
        emit("exited", props.terminalId, chunk.exitCode)
        return
      }
    } catch (cause) {
      if (stopped()) return
      if (cause instanceof RpcError && cause.appError === "terminal_unknown") {
        emit("gone", props.terminalId)
        return
      }
      await delay(cause instanceof ConnectionLost ? 300 : 1000)
      if (stopped()) return
    }
  }
}

function paintDecoration(decoration: IDecoration, current: boolean): void {
  const element = decoration.element
  if (element === undefined) return
  element.classList.toggle("terminal-search-hit", true)
  element.classList.toggle("terminal-search-current", current)
}

function clearDecorations(): void {
  for (const listener of decorationListeners) listener.dispose()
  decorationListeners = []
  for (const entry of decorations) if (!entry.decoration.isDisposed) entry.decoration.dispose()
  decorations.length = 0
  for (const marker of markers) if (!marker.isDisposed) marker.dispose()
  markers.length = 0
  decoratedStart = 0
  decoratedEnd = 0
}

function updateDecorations(): void {
  for (const entry of decorations) paintDecoration(entry.decoration, entry.index === findIndex.value)
}

function decorateMatches(): void {
  clearDecorations()
  const current = terminal
  if (current === undefined || !decorationsAvailable || !findOpen.value || findMatches.value.length === 0) return
  const total = findMatches.value.length
  const start = total <= MAX_SEARCH_DECORATIONS
    ? 0
    : Math.min(Math.max(0, findIndex.value - Math.floor(MAX_SEARCH_DECORATIONS / 2)), total - MAX_SEARCH_DECORATIONS)
  const end = total <= MAX_SEARCH_DECORATIONS ? total : start + MAX_SEARCH_DECORATIONS
  decoratedStart = start
  decoratedEnd = end
  const buffer = current.buffer.active
  for (let index = start; index < end; index++) {
    const hit = findMatches.value[index]!
    let marker: IMarker | undefined
    try {
      marker = current.registerMarker(hit.row - (buffer.baseY + buffer.cursorY))
      if (marker === undefined) continue
      const decoration = current.registerDecoration({ marker, x: hit.col, width: Math.max(1, hit.width), layer: "bottom" })
      if (decoration === undefined) {
        marker.dispose()
        continue
      }
      markers.push(marker)
      decorations.push({ index, decoration })
      const paint = (): void => { paintDecoration(decoration, index === findIndex.value) }
      paint()
      decorationListeners.push(decoration.onRender(paint))
    } catch {
      marker?.dispose()
      decorationsAvailable = false
      clearDecorations()
      return
    }
  }
}

function revealMatch(): void {
  const current = terminal
  const match = findMatches.value[findIndex.value]
  if (current === undefined || match === undefined) return
  const buffer = current.buffer.active
  if (match.row < 0 || match.row >= buffer.length) return
  current.scrollToLine(match.row)
  if (decorationsAvailable && findMatches.value.length > MAX_SEARCH_DECORATIONS && (findIndex.value < decoratedStart || findIndex.value >= decoratedEnd)) {
    decorateMatches()
  }
  updateDecorations()
  const decorated = decorationsAvailable && decorations.some((entry) => entry.index === findIndex.value)
  if (decorated) current.clearSelection()
  else current.select(match.col, match.row, match.width)
  updateScroll()
}

function runSearch(): void {
  clearDecorations()
  const current = terminal
  if (current === undefined) {
    findMatches.value = []
    findInvalid.value = false
    findIndex.value = 0
    return
  }
  const result = searchTerminalBuffer(current.buffer.active, findTerm.value, { matchCase: findMatchCase.value, regex: findRegex.value })
  findMatches.value = result.matches
  findInvalid.value = result.error === "invalid-regex"
  findIndex.value = 0
  if (result.matches.length === 0) return
  decorateMatches()
  revealMatch()
}

function stepMatch(step: 1 | -1): void {
  const total = findMatches.value.length
  if (total === 0) return
  findIndex.value = (findIndex.value + step + total) % total
  revealMatch()
}

function toggleMatchCase(): void {
  clearTimeout(findTimer)
  findTerm.value = findQuery.value
  findMatchCase.value = !findMatchCase.value
  findInput.value?.focus()
}

function toggleFindRegex(): void {
  clearTimeout(findTimer)
  findTerm.value = findQuery.value
  findRegex.value = !findRegex.value
  findInput.value?.focus()
}

/** ⌘G and ⇧⌘G (Ctrl elsewhere): the next and previous match. */
function isFindStep(event: KeyboardEvent): boolean {
  return (shortcutKeys.mac ? event.metaKey && !event.ctrlKey : event.ctrlKey && !event.metaKey) && !event.altKey && event.key.toLowerCase() === "g"
}

/** Runs a pending debounced query first, landing on its first match; existing results step instead. */
function advanceFind(step: 1 | -1): void {
  if (findQuery.value !== findTerm.value) {
    clearTimeout(findTimer)
    findTerm.value = findQuery.value
    return
  }
  stepMatch(step)
}

function onFindKeydown(event: KeyboardEvent): void {
  if (event.isComposing || event.keyCode === 229 || recentlyComposing()) {
    if (event.key === "Escape") event.stopPropagation()
    return
  }
  if (event.key === "Enter" || isFindStep(event)) {
    event.preventDefault()
    advanceFind(event.shiftKey ? -1 : 1)
  } else if (event.key === "Escape") {
    event.preventDefault()
    event.stopPropagation()
    closeFind()
  }
}

function onFindBarKeydown(event: KeyboardEvent): void {
  if (event.key !== "Escape" || event.defaultPrevented) return
  if (event.isComposing || event.keyCode === 229 || recentlyComposing()) {
    event.stopPropagation()
    return
  }
  event.preventDefault()
  event.stopPropagation()
  closeFind()
}

function closeFind(): void {
  findOpen.value = false
  findQuery.value = ""
  findTerm.value = ""
  findMatches.value = []
  findInvalid.value = false
  findIndex.value = 0
  clearTimeout(findTimer)
  clearDecorations()
  terminal?.clearSelection()
  selection.value = ""
  terminal?.focus()
}

watch(findQuery, (value) => {
  clearTimeout(findTimer)
  if (value === "") {
    findTerm.value = ""
    return
  }
  findTimer = setTimeout(() => { findTerm.value = value }, 120)
})
watch([findTerm, findMatchCase, findRegex], () => {
  if (findOpen.value) runSearch()
})

function attachObservers(): void {
  const element = host.value
  if (disposed || !active || element === undefined || resizeObserver !== undefined || themeObserver !== undefined) return
  resizeObserver = new ResizeObserver(() => {
    cancelAnimationFrame(frame)
    frame = requestAnimationFrame(fitSize)
  })
  resizeObserver.observe(element)
  themeObserver = new MutationObserver(() => {
    if (terminal !== undefined) terminal.options.theme = theme(host.value)
  })
  themeObserver.observe(document.documentElement, { attributes: true, attributeFilter: ["class", "data-theme"] })
}

function detachObservers(): void {
  resizeObserver?.disconnect()
  resizeObserver = undefined
  themeObserver?.disconnect()
  themeObserver = undefined
  cancelAnimationFrame(frame)
  frame = 0
}

async function initTerminal(): Promise<void> {
  if (initStarted || disposed) return
  const element = host.value
  if (element === undefined || !element.isConnected) return
  initStarted = true
  const fontFamily = getComputedStyle(element).getPropertyValue("--font-mono").trim()
  // xterm measures its cell once; the web font has to be there first.
  await document.fonts.load(`${terminalFontSize()}px ${fontFamily}`).catch(() => [])
  if (disposed) return
  if (!active || !element.isConnected) {
    initStarted = false
    return
  }
  const fontSize = terminalFontSize()
  terminal = new Terminal({ fontFamily, fontSize, lineHeight: 1.2, cursorBlink: true, scrollback: 5000, theme: theme(element), allowProposedApi: true })
  fit = new FitAddon()
  terminal.loadAddon(fit)
  terminal.attachCustomKeyEventHandler((event) => {
    if (event.isComposing || event.keyCode === 229 || recentlyComposing()) return true
    if ((event.altKey && !event.metaKey && !event.ctrlKey) || event.getModifierState?.("AltGraph")) return true
    const tabMod = shortcutKeys.mac ? event.metaKey && !event.ctrlKey : event.ctrlKey && !event.metaKey
    if (tabMod && !event.altKey && !event.shiftKey && /^[1-9]$/.test(event.key)) return false
    if (event.type === "keydown" && isSelectionShortcut(event) && selection.value !== "") {
      event.preventDefault()
      addSelectionToMessage()
      return false
    }
    if (event.type === "keydown" && findOpen.value && isFindStep(event)) {
      event.preventDefault()
      advanceFind(event.shiftKey ? -1 : 1)
      return false
    }
    const command = matchShortcut(event, shortcutKeys)
    return !(command !== undefined && SHELL_SHORTCUTS.has(command))
  })
  terminal.open(element)
  terminal.onData(send)
  terminal.onSelectionChange(updateSelection)
  terminal.registerLinkProvider(terminalLinkProvider())
  terminal.onScroll((position) => { updateScroll(position) })
  terminal.onWriteParsed(() => { updateScroll() })
  updateScroll()
  if (!active) return
  if (props.visible) {
    fitSize()
    attachObservers()
    // The keys go to the terminal only where the operator moved to the panel, never to one the model showed.
    if (findOpen.value) findInput.value?.focus()
    else if (panes.focused) terminal.focus()
    if (findOpen.value && findTerm.value !== "") runSearch()
  }
  void pump()
}

function activateView(): void {
  if (disposed || active) return
  active = true
  if (terminal === undefined) {
    void initTerminal()
    return
  }
  if (props.visible) {
    attachObservers()
    const element = host.value
    terminal.options.theme = theme(element)
    fitSize()
    if (findOpen.value) findInput.value?.focus()
    else if (panes.focused) terminal.focus()
    // A query typed just before the view was hidden had its search timer cleared; search it now.
    if (findOpen.value && findQuery.value !== findTerm.value) findTerm.value = findQuery.value
  }
  if (!exited) void pump()
}

function deactivateView(): void {
  active = false
  ++pumpGeneration
  cancelDelay()
  stopConnected?.()
  stopConnected = undefined
  detachObservers()
  clearTimeout(findTimer)
  findTimer = undefined
  cancelAnimationFrame(frame)
  frame = 0
}

onMounted(() => {
  if (props.panelActive && host.value?.isConnected === true) activateView()
})

watch(() => props.panelActive, (isActive) => {
  if (isActive) {
    if (host.value?.isConnected === true) activateView()
  } else {
    deactivateView()
  }
})

watch(() => props.visible, (visible) => {
  if (disposed || !active || terminal === undefined) return
  if (!visible) {
    detachObservers()
    cancelAnimationFrame(frame)
    frame = 0
    return
  }
  terminal.options.theme = theme(host.value)
  attachObservers()
  void nextTick(() => {
    if (disposed || !active || !props.visible || terminal === undefined) return
    fitSize()
    if (findOpen.value) findInput.value?.focus()
    else if (panes.focused) terminal.focus()
    if (findOpen.value && findTerm.value !== "") runSearch()
  })
})

onActivated(() => {
  if (props.panelActive) activateView()
})

onDeactivated(deactivateView)

onBeforeUnmount(() => {
  disposed = true
  active = false
  cancelDelay()
  stopConnected?.()
  stopConnected = undefined
  clearTimeout(findTimer)
  findTimer = undefined
  clearDecorations()
  cancelAnimationFrame(frame)
  frame = 0
  detachObservers()
  terminal?.dispose()
  terminal = undefined
  fit = undefined
})

watch(() => appearance.fontSize, (size) => {
  if (terminal === undefined) return
  terminal.options.fontSize = Math.max(11, size - 2)
  fitSize()
})
</script>

<template>
  <div class="terminal-frame">
    <div ref="host" class="terminal-host" />
    <div v-if="findOpen" class="terminal-search" role="search" :aria-label="t('terminal.search')" :data-empty="findTerm !== '' && findMatches.length === 0 && !findInvalid ? '' : undefined" @keydown="onFindBarKeydown">
      <div class="terminal-search-row">
        <Search :size="14" class="terminal-search-icon" aria-hidden="true" />
        <input
          ref="findInput"
          v-model="findQuery"
          class="terminal-search-input"
          type="text"
          :placeholder="t('terminal.searchPlaceholder')"
          :aria-label="t('terminal.search')"
          :aria-invalid="findInvalid ? 'true' : undefined"
          autocomplete="off"
          autocapitalize="off"
          spellcheck="false"
          @keydown="onFindKeydown"
        >
        <span class="terminal-search-count" aria-live="polite">{{ findCount }}</span>
        <button type="button" class="ui-icon-button" data-variant="ghost" data-size="xs" :aria-pressed="findMatchCase" :aria-label="t('find.matchCase')" v-tooltip="t('find.matchCase')" @mousedown.prevent @click="toggleMatchCase">
          <CaseSensitive aria-hidden="true" />
        </button>
        <button type="button" class="ui-icon-button" data-variant="ghost" data-size="xs" :aria-pressed="findRegex" :aria-label="t('terminal.searchRegex')" v-tooltip="t('terminal.searchRegex')" @mousedown.prevent @click="toggleFindRegex">
          <Regex aria-hidden="true" />
        </button>
        <button type="button" class="ui-icon-button" data-variant="ghost" data-size="xs" :disabled="findMatches.length === 0" :aria-label="t('find.previous')" v-tooltip="{ text: t('find.previous'), keys: findPrevKeys }" @mousedown.prevent @click="stepMatch(-1)">
          <ChevronUp aria-hidden="true" />
        </button>
        <button type="button" class="ui-icon-button" data-variant="ghost" data-size="xs" :disabled="findMatches.length === 0" :aria-label="t('find.next')" v-tooltip="{ text: t('find.next'), keys: findNextKeys }" @mousedown.prevent @click="stepMatch(1)">
          <ChevronDown aria-hidden="true" />
        </button>
        <button type="button" class="ui-icon-button" data-variant="ghost" data-size="xs" :aria-label="t('find.close')" v-tooltip="{ text: t('find.close'), keys: 'Esc' }" @mousedown.prevent @click="closeFind">
          <X aria-hidden="true" />
        </button>
      </div>
      <p v-if="findError" class="terminal-search-error" role="alert">{{ findError }}</p>
    </div>
    <div v-if="selection && !findOpen" class="terminal-selection-action" @mousedown.prevent>
      <button type="button" class="ui-button" data-variant="secondary" data-size="xs" :aria-label="t('terminal.addToMessage')" v-tooltip="{ text: t('terminal.addToMessage'), keys: selectionKeys }" @click="addSelectionToMessage">
        <MessageSquarePlus :size="12" aria-hidden="true" />{{ t("terminal.addToMessage") }}
      </button>
      <button type="button" class="ui-button" data-variant="ghost" data-size="xs" :aria-label="t('terminal.copySelection')" v-tooltip="t('terminal.copySelection')" @click="copySelection">
        <Copy :size="12" aria-hidden="true" />{{ t("terminal.copySelection") }}
      </button>
      <button type="button" class="ui-button" data-variant="ghost" data-size="xs" :aria-label="t('terminal.findSelection')" v-tooltip="t('terminal.findSelection')" @click="findSelection">
        <Search :size="12" aria-hidden="true" />{{ t("terminal.findSelection") }}
      </button>
    </div>
    <button v-if="!atBottom" type="button" class="ui-button terminal-jump-bottom" data-variant="secondary" data-size="xs" :aria-label="t('terminal.backToBottom')" v-tooltip="t('terminal.backToBottom')" @mousedown.prevent @click="scrollToBottom">
      <ArrowDown :size="12" aria-hidden="true" />{{ t("terminal.backToBottom") }}
    </button>
  </div>
</template>

<style scoped>
.terminal-frame { position: relative; display: flex; min-width: 0; min-height: 0; flex: 1; flex-direction: column; padding: var(--space-2) var(--space-1) var(--space-1) var(--space-3); background: var(--background); }
.terminal-selection-action { position: absolute; top: var(--space-3); right: var(--space-3); z-index: 2; display: inline-flex; align-items: center; gap: 2px; padding: 2px; border: 1px solid var(--border); border-radius: var(--radius-pill); background: var(--card); box-shadow: var(--shadow-sm); }
.terminal-selection-action .ui-button { border-radius: var(--radius-pill); }
.terminal-jump-bottom { position: absolute; right: var(--space-3); bottom: var(--space-3); z-index: 2; border-radius: var(--radius-pill); box-shadow: var(--shadow-sm); }
.terminal-host { min-width: 0; min-height: 0; flex: 1; }
.terminal-search { position: absolute; top: var(--space-2); right: calc(var(--space-3) + 2px); z-index: 4; display: grid; width: min(360px, calc(100% - var(--space-4))); border: 1px solid var(--border); border-radius: var(--radius-lg); background: var(--card); box-shadow: var(--shadow-pop); font-size: var(--text-sm); }
.terminal-search:focus-within { border-color: color-mix(in oklab, var(--ring) 60%, var(--border)); }
.terminal-search-row { display: flex; min-width: 0; align-items: center; gap: 2px; padding: 3px 4px 3px var(--space-3); }
.terminal-search-icon { flex: none; margin-right: var(--space-1); color: var(--muted-foreground); }
.terminal-search-input { min-width: 0; flex: 1; height: var(--control-sm); padding: 0; border: 0; background: transparent; color: var(--foreground); font: inherit; outline: none; }
.terminal-search-input::placeholder { color: var(--muted-foreground); }
.terminal-search-count { flex: none; margin-inline: var(--space-1) var(--space-1); color: var(--muted-foreground); font-size: var(--text-xs); font-variant-numeric: tabular-nums; white-space: nowrap; }
.terminal-search[data-empty] .terminal-search-count { color: var(--danger); }
.terminal-search .ui-icon-button[aria-pressed="true"] { background: var(--primary-soft); color: var(--primary-ink); }
.terminal-search-error { margin: 0; padding: var(--space-1) var(--space-3) var(--space-2); border-top: 1px solid var(--border); color: var(--danger); font-size: var(--text-xs); }
.terminal-frame :deep(.xterm-decoration.terminal-search-hit) { border-radius: 2px; background-color: var(--highlight); }
.terminal-frame :deep(.xterm-decoration.terminal-search-current) { border-radius: 2px; background-color: color-mix(in oklab, var(--warning) 26%, transparent); box-shadow: inset 0 0 0 1px var(--warning); }
:global(.dark .terminal-frame .xterm-decoration.terminal-search-current) { background-color: color-mix(in oklab, var(--warning) 32%, transparent); box-shadow: inset 0 0 0 1px var(--warning); }
</style>
