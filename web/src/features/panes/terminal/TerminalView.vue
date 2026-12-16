<script setup lang="ts">
import { onBeforeUnmount, onMounted, ref, watch } from "vue"
import { useI18n } from "vue-i18n"
import { Terminal, type ITheme } from "@xterm/xterm"
import { FitAddon } from "@xterm/addon-fit"
import { MessageSquarePlus } from "lucide-vue-next"
import "@xterm/xterm/css/xterm.css"
import { matchShortcut, shortcutContext, type ShortcutCommand } from "../../../app/shortcuts"
import { ConnectionLost, RpcError } from "../../../rpc/client"
import { readAck } from "../../../rpc/read"
import { readTerminalChunk } from "../../../rpc/terminal"
import { useAppearanceStore } from "../../../stores/appearance"
import { useConnectionStore } from "../../../stores/connection"
import { usePanesStore } from "../../../stores/panes"
import { useUiStore } from "../../../stores/ui"

/**
 * One server terminal drawn by xterm.js: it replays the output the server
 * kept, then long-polls `terminal.read`, and sends keystrokes and its size.
 */
const props = defineProps<{ terminalId: string; sessionId: string }>()
const emit = defineEmits<{ exited: [terminalId: string]; gone: [terminalId: string] }>()
const { t } = useI18n()
const connection = useConnectionStore()
const panes = usePanesStore()
const ui = useUiStore()
const appearance = useAppearanceStore()
const host = ref<HTMLDivElement>()
const selection = ref("")
let terminal: Terminal | undefined
let fit: FitAddon | undefined
let resizeObserver: ResizeObserver | undefined
let themeObserver: MutationObserver | undefined
let disposed = false
let cursor = 0
let writes = Promise.resolve()
let sentSize = ""
let frame = 0

/** The app shortcuts the shell runs; keystrokes matching them pass through xterm untouched. */
const SHELL_SHORTCUTS: ReadonlySet<ShortcutCommand> = new Set([
  "searchSessions", "toggleSidebar", "toggleTerminal", "goToFile", "toggleDiff", "toggleFiles",
  "closePane", "toggleExpandPane", "switchPane", "nextTerminal", "prevTerminal", "newTerminal",
  "nextAttentionSession", "openSettings",
])
const shortcutKeys = shortcutContext()
const selectionKeys = shortcutKeys.mac ? "⌘⇧L" : "Ctrl+Shift+L"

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

function theme(element: HTMLElement): ITheme {
  const style = getComputedStyle(element)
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

function delay(ms: number): Promise<void> {
  return new Promise((resolve) => setTimeout(resolve, ms))
}

function connected(): Promise<void> {
  if (connection.phase === "connected") return Promise.resolve()
  return new Promise((resolve) => {
    const stop = watch(() => connection.phase, (phase) => {
      if (phase !== "connected") return
      stop()
      resolve()
    })
  })
}

function fitSize(): void {
  if (terminal === undefined || fit === undefined || host.value?.offsetParent === null) return
  fit.fit()
  const size = `${terminal.cols}x${terminal.rows}`
  if (size === sentSize) return
  sentSize = size
  void connection.client.call("terminal.resize", { terminalId: props.terminalId, cols: terminal.cols, rows: terminal.rows }, readAck).catch(() => { sentSize = "" })
}

function send(data: string): void {
  const terminalId = props.terminalId
  writes = writes.then(() => connection.client.call("terminal.write", { terminalId, data }, readAck)).catch(() => undefined)
}

async function pump(): Promise<void> {
  while (!disposed) {
    if (connection.phase !== "connected") {
      await connected()
      sentSize = ""
      fitSize()
      continue
    }
    try {
      const chunk = await connection.client.call("terminal.read", { terminalId: props.terminalId, cursor, waitMs: 20_000 }, readTerminalChunk, 30_000)
      if (disposed || terminal === undefined) return
      if (chunk.reset) terminal.reset()
      if (chunk.data !== "") terminal.write(chunk.data)
      cursor = chunk.cursor
      if (chunk.exited) {
        const notice = chunk.exitCode === undefined ? t("terminal.ended") : t("terminal.exited", { code: chunk.exitCode })
        terminal.write(`\r\n\x1b[2m${notice}\x1b[0m\r\n`)
        emit("exited", props.terminalId)
        return
      }
    } catch (cause) {
      if (disposed) return
      if (cause instanceof RpcError && cause.appError === "terminal_unknown") {
        emit("gone", props.terminalId)
        return
      }
      await delay(cause instanceof ConnectionLost ? 300 : 1000)
    }
  }
}

onMounted(async () => {
  const element = host.value
  if (element === undefined) return
  const fontFamily = getComputedStyle(element).getPropertyValue("--font-mono").trim()
  // xterm measures its cell once; the web font has to be there first.
  await document.fonts.load(`${terminalFontSize()}px ${fontFamily}`).catch(() => [])
  if (disposed) return
  const fontSize = terminalFontSize()
  terminal = new Terminal({ fontFamily, fontSize, lineHeight: 1.2, cursorBlink: true, scrollback: 5000, theme: theme(element) })
  fit = new FitAddon()
  terminal.loadAddon(fit)
  terminal.attachCustomKeyEventHandler((event) => {
    if (event.type === "keydown" && isSelectionShortcut(event) && selection.value !== "") {
      event.preventDefault()
      addSelectionToMessage()
      return false
    }
    const command = matchShortcut(event, shortcutKeys)
    return !(command !== undefined && SHELL_SHORTCUTS.has(command))
  })
  terminal.open(element)
  terminal.onData(send)
  terminal.onSelectionChange(updateSelection)
  fitSize()
  resizeObserver = new ResizeObserver(() => {
    cancelAnimationFrame(frame)
    frame = requestAnimationFrame(fitSize)
  })
  resizeObserver.observe(element)
  themeObserver = new MutationObserver(() => { if (terminal !== undefined) terminal.options.theme = theme(element) })
  themeObserver.observe(document.documentElement, { attributes: true, attributeFilter: ["class"] })
  // The keys go to the terminal only where the operator moved to the panel, never to one the model showed.
  if (panes.focused) terminal.focus()
  void pump()
})

onBeforeUnmount(() => {
  disposed = true
  cancelAnimationFrame(frame)
  resizeObserver?.disconnect()
  themeObserver?.disconnect()
  terminal?.dispose()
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
    <button v-if="selection" type="button" class="ui-button terminal-selection-action" data-variant="secondary" data-size="xs" :aria-label="t('terminal.addToMessage')" v-tooltip="{ text: t('terminal.addToMessage'), keys: selectionKeys }" @mousedown.prevent @click="addSelectionToMessage">
      <MessageSquarePlus :size="12" aria-hidden="true" />{{ t("terminal.addToMessage") }}
    </button>
  </div>
</template>

<style scoped>
.terminal-frame { position: relative; display: flex; min-width: 0; min-height: 0; flex: 1; padding: var(--space-2) var(--space-1) var(--space-1) var(--space-3); background: var(--background); }
.terminal-selection-action { position: absolute; top: var(--space-3); right: var(--space-3); z-index: 2; border-radius: var(--radius-pill); box-shadow: var(--shadow-sm); }
.terminal-host { min-width: 0; min-height: 0; flex: 1; }
</style>
