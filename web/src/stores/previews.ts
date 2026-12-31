import { ref, watch } from "vue"
import { defineStore } from "pinia"
import { ConnectionLost, RequestTimeout, RpcError } from "../rpc/client"
import { readAck } from "../rpc/read"
import { readOpenedTerminal, readTerminalChunk, readTerminals } from "../rpc/terminal"
import { showPreview } from "../desktop"
import { widgetDocument, widgetTheme } from "../widgets"
import { useChatStore } from "./chat"
import { useConnectionStore } from "./connection"
import { usePanesStore } from "./panes"

/** A dev server of the project's `.claude/launch.json`, the file Claude Code reads its dev servers from. */
export type LaunchConfig = { name: string; command: string[]; port?: number; url?: string; cwd?: string }

/** A dev server running in a terminal of the Session, with its output as plain text. */
export type PreviewServer = { terminalId: string; name: string; url?: string; ready: boolean; exited: boolean; exitCode?: number; logs: string }

/** HTML or SVG code from a reply, or a reply's ```widget block, which the preview runs in a frame of its own. */
export type Artifact = { kind: "html" | "svg" | "widget"; code: string }

/** What the preview shows: an address and the server it belongs to, an artifact, or the model's browser. `reload` is new on every reload. */
export type Preview = { url?: string; serverId?: string; artifact?: Artifact; browser?: boolean; reload: number }

/** The page the artifact frame loads; the server serves it sandboxed, under its own policy. */
export const ARTIFACT_PAGE = "/artifact.html"

/**
 * The artifacts a reply's fenced code blocks hold: whole HTML pages, and SVG
 * images (an `svg` block, or an `xml` one that is an SVG). An HTML fragment is
 * left to its code block's own preview.
 */
export function fencedArtifacts(markdown: string): Artifact[] {
  const found: Artifact[] = []
  const lines = markdown.split("\n")
  for (let index = 0; index < lines.length; index++) {
    const open = /^ {0,3}(`{3,}|~{3,})\s*([\w+-]*)/.exec(lines[index] ?? "")
    if (open === null) continue
    const fence = open[1] ?? "```"
    const close = new RegExp(`^ {0,3}${fence.startsWith("`") ? "`" : "~"}{${fence.length},}\\s*$`)
    const body: string[] = []
    while (++index < lines.length && !close.test(lines[index] ?? "")) body.push(lines[index] ?? "")
    const code = body.join("\n").trim()
    const kind = (open[2] ?? "").toLowerCase()
    if ((kind === "html" || kind === "htm") && /^(?:<!--[\s\S]*?-->\s*)*<(?:!doctype\s+html|html)[\s>]/i.test(code)) found.push({ kind: "html", code })
    else if ((kind === "svg" || kind === "xml") && /^(?:<\?xml[^>]*>\s*)?(?:<!--[\s\S]*?-->\s*)*<svg[\s>]/i.test(code)) found.push({ kind: "svg", code })
  }
  return found
}

/** What an artifact calls itself: its `<title>`, else its first heading. */
export function artifactTitle(artifact: Artifact): string | undefined {
  const named = /<title[^>]*>([^<]*)<\/title>/i.exec(artifact.code)?.[1] ?? /<h1[^>]*>([^<]*)<\/h1>/i.exec(artifact.code)?.[1]
  const title = named?.replace(/\s+/g, " ").trim()
  return title === undefined || title === "" ? undefined : title.slice(0, 80)
}

/** The document an artifact becomes: HTML as written, an SVG drawn on a page of its own, a widget as the transcript draws it. */
export function artifactDocument(artifact: Artifact): string {
  const code = artifact.code.trim()
  if (artifact.kind === "widget") return widgetDocument(code, widgetTheme(), "pane")
  if (artifact.kind === "svg") {
    const dark = typeof document !== "undefined" && (document.documentElement.classList.contains("dark") || document.documentElement.dataset.theme === "dark")
    const checkerA = dark ? "#2b333d" : "#f2f4f6"
    const checkerB = dark ? "#343e4a" : "#e5e9ed"
    const backdrop = `html,body{height:100%;margin:0}body{display:grid;place-items:center;background-color:${checkerA};background-image:conic-gradient(from 90deg at 50% 50%,${checkerB} 25%,${checkerA} 0 50%,${checkerB} 0 75%,${checkerA} 0);background-size:16px 16px}body>svg{max-width:100%}`
    return `<!doctype html><style>${backdrop}</style>${code}`
  }
  return /^<!doctype/i.test(code) ? code : `<!doctype html>${code}`
}

const LAUNCH_FILE = ".claude/launch.json"
/** Logs past this many characters drop their beginning. */
const LOG_MAX = 200_000
/** A server whose output names no address is shown anyway after this long. */
const READY_AFTER_MS = 15_000
const LOCAL_HOSTS = new Set(["localhost", "127.0.0.1", "0.0.0.0", "[::1]", "[::]"])

/** `input` as an address on this computer (a bare `host:port` is taken as http), else undefined. */
export function localUrl(input: string): string | undefined {
  const text = input.trim()
  if (text === "") return undefined
  let url: URL
  try {
    url = new URL(/^[a-z][a-z0-9+.-]*:\/\//i.test(text) ? text : `http://${text}`)
  } catch {
    return undefined
  }
  if ((url.protocol !== "http:" && url.protocol !== "https:") || !LOCAL_HOSTS.has(url.hostname)) return undefined
  if (url.hostname !== "localhost" && url.hostname !== "127.0.0.1") url.hostname = "localhost"
  return url.href
}

/** The dev servers a launch file declares; entries without a name or a program are left out. */
export function parseLaunch(text: string): LaunchConfig[] {
  const value: unknown = JSON.parse(text)
  const entries = value !== null && typeof value === "object" && Array.isArray((value as { configurations?: unknown }).configurations) ? (value as { configurations: unknown[] }).configurations : []
  return entries.flatMap((entry) => {
    if (entry === null || typeof entry !== "object") return []
    const source = entry as Record<string, unknown>
    if (typeof source.name !== "string" || source.name.trim() === "" || typeof source.runtimeExecutable !== "string" || source.runtimeExecutable === "") return []
    const args = Array.isArray(source.runtimeArgs) ? source.runtimeArgs.filter((arg): arg is string => typeof arg === "string") : []
    const config: LaunchConfig = { name: source.name.trim().slice(0, 100), command: [source.runtimeExecutable, ...args] }
    if (typeof source.port === "number" && Number.isInteger(source.port) && source.port > 0 && source.port < 65536) config.port = source.port
    const url = typeof source.url === "string" ? localUrl(source.url) : undefined
    if (url !== undefined) config.url = url
    if (typeof source.cwd === "string" && source.cwd !== "") config.cwd = source.cwd
    return [config]
  })
}

/** Terminal output as plain text: colours and cursor movement gone, a line redrawn in place kept as last drawn. */
export function cleanLog(text: string): string {
  return text
    .replace(/\x1b\][^\x07\x1b]*(?:\x07|\x1b\\)/g, "")
    .replace(/\x1b\[[0-9;?]*[ -/]*[@-~]/g, "")
    .replace(/\x1b[@-Z\\-_]/g, "")
    .replace(/\r\n/g, "\n")
    .split("\n")
    .map((line) => line.slice(line.lastIndexOf("\r") + 1))
    .join("\n")
}

/** The first address on this computer the output names, on `port` when one is given. */
export function servedUrl(logs: string, port?: number): string | undefined {
  for (const match of logs.matchAll(/https?:\/\/(?:localhost|127\.0\.0\.1|0\.0\.0\.0|\[::1?\])(?::\d+)?[^\s'"<>)\]]*/g)) {
    const url = localUrl(match[0])
    if (url === undefined) continue
    if (port === undefined) return url
    const parsed = new URL(url)
    const effectivePort = parsed.port || (parsed.protocol === "https:" ? "443" : "80")
    if (effectivePort === String(port)) return url
  }
  return undefined
}

function message(cause: unknown): string {
  return cause instanceof Error && cause.message ? cause.message : String(cause)
}

/**
 * Each Session's dev servers and what its preview shows. The servers' terminals
 * outlive the page, and the Session's panes remember the server its preview
 * showed, shown again while that server still runs.
 */
export const usePreviewsStore = defineStore("previews", () => {
  const chat = useChatStore()
  const connection = useConnectionStore()
  const panes = usePanesStore()
  const configs = ref<Record<string, { list?: LaunchConfig[]; error?: string }>>({})
  const servers = ref<Record<string, PreviewServer[]>>({})
  const previews = ref<Record<string, Preview>>({})
  /** Whether the logs of the shown server are open below it. */
  const logsOpen = ref(false)
  const following = new Set<string>()
  const followTokens = new Map<string, number>()
  let followSeq = 0
  const discovering = new Map<string, Promise<void>>()
  const loadingConfigs = new Map<string, Promise<void>>()
  const resetSeq = new Map<string, number>()
  /** The Sessions whose preview showed the model's browser in this window. */
  const browserShown = new Set<string>()

  // A restarted service has none of the terminals.
  watch(() => connection.hello?.instanceId, (next, previous) => {
    if (previous === undefined || next === previous) return
    servers.value = {}
    following.clear()
    followTokens.clear()
    discovering.clear()
    loadingConfigs.clear()
    browserShown.clear()
    const nextPreviews: Record<string, Preview> = {}
    for (const [sessionId, preview] of Object.entries(previews.value)) {
      if (preview.serverId === undefined) nextPreviews[sessionId] = preview
      else panes.setPreview(sessionId, undefined)
    }
    previews.value = nextPreviews
  })

  function update(sessionId: string, terminalId: string, change: (server: PreviewServer) => PreviewServer): void {
    const existing = servers.value[sessionId]
    if (existing === undefined) return
    servers.value = { ...servers.value, [sessionId]: existing.map((server) => server.terminalId === terminalId ? change(server) : server) }
  }

  function find(sessionId: string, terminalId: string | undefined): PreviewServer | undefined {
    return servers.value[sessionId]?.find((server) => server.terminalId === terminalId)
  }

  /** Reads the project's launch file; a missing one declares no servers. */
  function loadConfigs(sessionId: string): Promise<void> {
    const inflight = loadingConfigs.get(sessionId)
    if (inflight !== undefined) return inflight
    let task!: Promise<void>
    task = (async () => {
      try {
        const view = await chat.readFile(sessionId, LAUNCH_FILE)
        if (loadingConfigs.get(sessionId) !== task) return
        const list = view.kind === "text" ? parseLaunch(view.text) : []
        configs.value = { ...configs.value, [sessionId]: { list } }
      } catch (cause) {
        if (loadingConfigs.get(sessionId) !== task) return
        const missing = cause instanceof RpcError && cause.appError === "file_not_found"
        configs.value = { ...configs.value, [sessionId]: missing ? { list: [] } : { error: message(cause) } }
      }
    })().finally(() => {
      if (loadingConfigs.get(sessionId) === task) loadingConfigs.delete(sessionId)
    })
    loadingConfigs.set(sessionId, task)
    return task
  }

  /** Finds the Session's servers still running from before this page load and follows their output. */
  function discover(sessionId: string): Promise<void> {
    if (!connection.supports("terminal.list")) return Promise.resolve()
    const pending = discovering.get(sessionId)
    if (pending !== undefined) return pending
    let task!: Promise<void>
    task = (async () => {
      if (configs.value[sessionId] === undefined || configs.value[sessionId]?.error !== undefined) {
        await loadConfigs(sessionId)
      }
      const listed = await connection.client.call("terminal.list", { owner: sessionId }, readTerminals)
      if (discovering.get(sessionId) !== task) return
      const known = servers.value[sessionId] ?? []
      const found = listed.filter((terminal) => terminal.command !== undefined && !known.some((server) => server.terminalId === terminal.terminalId))
      if (found.length === 0) return
      const current = servers.value[sessionId] ?? []
      const fresh = found.filter((terminal) => !current.some((server) => server.terminalId === terminal.terminalId))
      if (fresh.length === 0) return
      const declared = configs.value[sessionId]?.list ?? []
      const matched = fresh.map((terminal) => {
        const config = declared.find((entry) => entry.name === terminal.title)
        const url = config?.url ?? (config?.port === undefined ? undefined : `http://localhost:${config.port}/`)
        return {
          terminal,
          port: config?.port,
          server: {
            terminalId: terminal.terminalId,
            name: terminal.title,
            ...(url === undefined ? {} : { url }),
            ready: false,
            exited: terminal.exited,
            logs: "",
          },
        }
      })
      servers.value = { ...servers.value, [sessionId]: [...current, ...matched.map((item) => item.server)] }
      for (const item of matched) void follow(sessionId, item.terminal.terminalId, item.port)
    })()
    discovering.set(sessionId, task)
    const settle = (): void => {
      if (discovering.get(sessionId) === task) discovering.delete(sessionId)
    }
    task.then(settle, settle)
    return task
  }

  /** Shows `url` (an address on this computer) in the Session's preview, as part of the running server that serves its origin. Where `stillShown` turns false while opening, the preview is left as it was. */
  async function show(sessionId: string, url: string, serverId?: string, focus = true, stillShown?: () => boolean): Promise<void> {
    await showPreview(url)
    if (stillShown !== undefined && !stillShown()) return
    const origin = new URL(url).origin
    const owner = serverId ?? servers.value[sessionId]?.find((server) => !server.exited && server.url !== undefined && new URL(server.url).origin === origin)?.terminalId
    previews.value = { ...previews.value, [sessionId]: { url, ...(owner === undefined ? {} : { serverId: owner }), reload: (previews.value[sessionId]?.reload ?? 0) + 1 } }
    panes.setPreview(sessionId, owner === undefined ? undefined : { url, serverId: owner })
    if (focus) panes.show(sessionId, "preview")
    else panes.reveal(sessionId, "preview")
  }

  /** Runs HTML or SVG from a reply in the Session's preview. */
  function showArtifact(sessionId: string, artifact: Artifact): void {
    previews.value = { ...previews.value, [sessionId]: { artifact, reload: (previews.value[sessionId]?.reload ?? 0) + 1 } }
    panes.setPreview(sessionId, undefined)
    panes.show(sessionId, "preview")
  }

  /**
   * Shows the model's browser live in the Session's preview. `byModel` is the
   * model opening a page: that shows it once a Session in this window, while
   * the preview shows nothing the user opened, and leaves the keyboard where
   * the user has it.
   */
  function showBrowser(sessionId: string, byModel = false): void {
    if (!connection.supports("browser.view")) return
    const preview = previews.value[sessionId]
    if (byModel && (browserShown.has(sessionId) || preview?.url !== undefined || preview?.serverId !== undefined || preview?.artifact !== undefined)) return
    browserShown.add(sessionId)
    if (!preview?.browser) previews.value = { ...previews.value, [sessionId]: { browser: true, reload: (preview?.reload ?? 0) + 1 } }
    panes.setPreview(sessionId, undefined)
    if (byModel) panes.reveal(sessionId, "preview")
    else panes.show(sessionId, "preview")
  }

  /** Shows the server the Session's panes remember, once its servers are found, where it still runs, its panel is still the one shown and nothing else was shown. */
  async function restore(sessionId: string, wanted?: () => boolean): Promise<void> {
    const stillShown = (): boolean => {
      if (wanted !== undefined && !wanted()) return false
      const layout = panes.of(sessionId)
      return layout.open && layout.view === "preview"
    }
    if (!stillShown()) return
    const saved = panes.of(sessionId).preview
    if (saved === undefined || previews.value[sessionId] !== undefined) return
    const server = find(sessionId, saved.serverId)
    if (server === undefined || server.exited) {
      if (stillShown()) panes.setPreview(sessionId, undefined)
      return
    }
    update(sessionId, saved.serverId, (current) => ({
      ...current,
      url: current.url ?? saved.url,
      ready: true,
    }))
    await show(sessionId, saved.url, saved.serverId, false, stillShown)
  }

  function reload(sessionId: string): void {
    const preview = previews.value[sessionId]
    if (preview !== undefined) previews.value = { ...previews.value, [sessionId]: { ...preview, reload: preview.reload + 1 } }
  }

  /** Back to the server list; running servers keep running. */
  function leave(sessionId: string): void {
    previews.value = { ...previews.value, [sessionId]: { reload: (previews.value[sessionId]?.reload ?? 0) + 1 } }
    panes.setPreview(sessionId, undefined)
  }

  /** Starts a launch file's server in a terminal of the Session and shows it once it serves. */
  async function start(sessionId: string, cwd: string, config: LaunchConfig): Promise<void> {
    const seq = resetSeq.get(sessionId) ?? 0
    const instanceId = connection.hello?.instanceId
    const folder = config.cwd === undefined ? cwd : config.cwd.startsWith("/") ? config.cwd : `${cwd.replace(/\/+$/, "")}/${config.cwd}`
    const terminal = await connection.client.call("terminal.open", { owner: sessionId, cwd: folder, cols: 120, rows: 40, command: config.command, title: config.name }, readOpenedTerminal)
    const stillValid = (): boolean => (resetSeq.get(sessionId) ?? 0) === seq && connection.hello?.instanceId === instanceId
    if (!stillValid()) {
      if (connection.hello?.instanceId === instanceId) {
        void connection.client.call("terminal.close", { terminalId: terminal.terminalId }, readAck).catch(() => {})
      }
      return
    }
    const url = config.url ?? (config.port === undefined ? undefined : `http://localhost:${config.port}/`)
    servers.value = { ...servers.value, [sessionId]: [...(servers.value[sessionId] ?? []), { terminalId: terminal.terminalId, name: config.name, ...(url === undefined ? {} : { url }), ready: false, exited: false, logs: "" }] }
    void follow(sessionId, terminal.terminalId, config.port)
    if (url !== undefined) await show(sessionId, url, terminal.terminalId, true, stillValid)
    else {
      previews.value = { ...previews.value, [sessionId]: { serverId: terminal.terminalId, reload: (previews.value[sessionId]?.reload ?? 0) + 1 } }
      logsOpen.value = true
    }
  }

  async function stop(sessionId: string, terminalId: string): Promise<void> {
    try {
      await connection.client.call("terminal.close", { terminalId }, readAck)
    } catch (cause) {
      if (!(cause instanceof RpcError && cause.appError === "terminal_unknown")) throw cause
    }
    update(sessionId, terminalId, (server) => ({ ...server, exited: true }))
  }

  /** Forgets a stopped server. */
  function dismiss(sessionId: string, terminalId: string): void {
    servers.value = { ...servers.value, [sessionId]: (servers.value[sessionId] ?? []).filter((server) => server.terminalId !== terminalId) }
    if (previews.value[sessionId]?.serverId === terminalId) leave(sessionId)
  }

  /**
   * Resolves a moment after the connection is up again, so that a restarted
   * service, which forgets the servers, has been noticed first.
   */
  function reconnected(sessionId: string, terminalId: string): Promise<boolean> {
    const settle = () => new Promise<boolean>((resolve) => setTimeout(() => resolve(true), 1_000))
    if (find(sessionId, terminalId) === undefined) return Promise.resolve(false)
    if (connection.phase === "connected") return settle()
    if (connection.phase === "unauthenticated" || connection.phase === "version-mismatch") {
      return Promise.resolve(false)
    }
    return new Promise((resolve) => {
      const stop = watch(
        [() => connection.phase, () => connection.hello?.instanceId, () => find(sessionId, terminalId) === undefined],
        ([phase, , gone]) => {
          if (gone === true || phase === "unauthenticated" || phase === "version-mismatch") {
            stop()
            resolve(false)
            return
          }
          if (phase !== "connected") return
          stop()
          void settle().then(resolve)
        },
      )
    })
  }

  /** Reads a server's output until it exits, and shows it once the output names its address. */
  async function follow(sessionId: string, terminalId: string, port?: number): Promise<void> {
    if (following.has(terminalId)) return
    following.add(terminalId)
    const seq = resetSeq.get(sessionId) ?? 0
    const token = ++followSeq
    followTokens.set(terminalId, token)
    const stale = (): boolean => (resetSeq.get(sessionId) ?? 0) !== seq || followTokens.get(terminalId) !== token
    const started = Date.now()
    let cursor = 0
    try {
      for (;;) {
        if (stale()) return
        const server = find(sessionId, terminalId)
        if (server === undefined) return
        let chunk
        try {
          chunk = await connection.client.call("terminal.read", { terminalId, cursor, waitMs: 5_000 }, readTerminalChunk, 15_000)
        } catch (cause) {
          // The server's terminal outlives the connection: read on from the
          // same place once it is back.
          if (stale()) return
          if (!(cause instanceof ConnectionLost || cause instanceof RequestTimeout)) throw cause
          if (!(await reconnected(sessionId, terminalId)) || stale()) return
          continue
        }
        if (stale()) return
        cursor = chunk.cursor
        const latest = find(sessionId, terminalId)
        if (latest === undefined) return
        const logs = `${chunk.reset ? "" : latest.logs}${cleanLog(chunk.data)}`.slice(-LOG_MAX)
        const named = !latest.ready || latest.url === undefined ? servedUrl(logs, port) : undefined
        const ready = latest.ready || named !== undefined || Date.now() - started > READY_AFTER_MS
        const url = latest.url ?? named
        update(sessionId, terminalId, (current) => ({ ...current, logs, ready, ...(url === undefined ? {} : { url }), exited: chunk.exited, ...(chunk.exitCode === undefined ? {} : { exitCode: chunk.exitCode }) }))
        const opened = (ready && !latest.ready) || (named !== undefined && latest.url === undefined)
        if (opened && url !== undefined) {
          const preview = previews.value[sessionId]
          if (preview?.serverId === terminalId) {
            try {
              await showPreview(url)
              if (stale()) return
              const current = previews.value[sessionId]
              if (current?.serverId === terminalId) {
                previews.value = { ...previews.value, [sessionId]: { url, serverId: terminalId, reload: current.reload + 1 } }
                panes.setPreview(sessionId, { url, serverId: terminalId })
              }
            } catch {
              // Opening the preview frame failing does not mean the dev server exited.
            }
          }
        }
        if (chunk.exited) return
      }
    } catch (cause) {
      if (stale()) return
      if (!(cause instanceof RpcError && cause.appError === "terminal_unknown")) update(sessionId, terminalId, (server) => ({ ...server, logs: `${server.logs}\n${message(cause)}\n`.slice(-LOG_MAX) }))
      update(sessionId, terminalId, (server) => ({ ...server, exited: true }))
    } finally {
      if (followTokens.get(terminalId) === token) {
        followTokens.delete(terminalId)
        following.delete(terminalId)
      }
    }
  }

  /** Releases per-session preview state and buffered server logs when a Session closes or is deleted. */
  function reset(sessionId: string): void {
    resetSeq.set(sessionId, (resetSeq.get(sessionId) ?? 0) + 1)
    const sessionServers = servers.value[sessionId] ?? []
    for (const server of sessionServers) {
      followTokens.delete(server.terminalId)
      following.delete(server.terminalId)
    }
    if (configs.value[sessionId] !== undefined) {
      const { [sessionId]: _cfg, ...rest } = configs.value
      configs.value = rest
    }
    if (servers.value[sessionId] !== undefined) {
      const { [sessionId]: _srv, ...rest } = servers.value
      servers.value = rest
    }
    if (previews.value[sessionId] !== undefined) {
      const { [sessionId]: _prev, ...rest } = previews.value
      previews.value = rest
    }
    discovering.delete(sessionId)
    loadingConfigs.delete(sessionId)
    browserShown.delete(sessionId)
  }

  return { configs, servers, previews, logsOpen, loadConfigs, discover, show, showArtifact, showBrowser, restore, reload, leave, start, stop, dismiss, reset }
})
