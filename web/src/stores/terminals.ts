import { computed, ref, watch } from "vue"
import { defineStore } from "pinia"
import { RpcError } from "../rpc/client"
import { readAck } from "../rpc/read"
import { readOpenedTerminal, readTerminals, type TerminalSummary } from "../rpc/terminal"
import { stripAnsi } from "../features/session/transcript/ansi"
import { useConnectionStore } from "./connection"

/** Each Session's terminals, the tabs of its terminal panel; the server keeps them across reloads. */
export const useTerminalsStore = defineStore("terminals", () => {
  const connection = useConnectionStore()
  const bySession = ref<Record<string, TerminalSummary[]>>({})
  const active = ref<Record<string, string | undefined>>({})
  const aliases = ref<Record<string, string>>({})
  const exitCodes = ref<Record<string, number | undefined>>({})
  const available = computed(() => connection.supports("terminal.open"))
  let loads = new Map<string, Promise<void>>()
  const loadedSessions = new Set<string>()
  const mutationSeq = new Map<string, number>()
  const localOpenedSeq = new Map<string, number>()
  const closedTerminals = new Set<string>()
  const recentRaw = new Map<string, string>()
  const MAX_RECENT_CHARS = 8000

  function terminalKey(sessionId: string, terminalId: string): string {
    return `${sessionId}\0${terminalId}`
  }

  function bumpMutation(sessionId: string): number {
    const next = (mutationSeq.get(sessionId) ?? 0) + 1
    mutationSeq.set(sessionId, next)
    return next
  }

  // Terminals belong to the server process; a restarted one has none of them.
  watch(() => connection.hello?.instanceId, (next, previous) => {
    if (previous === undefined || next === previous) return
    loads = new Map()
    loadedSessions.clear()
    mutationSeq.clear()
    localOpenedSeq.clear()
    closedTerminals.clear()
    recentRaw.clear()
    bySession.value = {}
    active.value = {}
    aliases.value = {}
    exitCodes.value = {}
  })

  // Reconnecting to the same server can miss terminal opens/closes while offline.
  watch(() => connection.phase, (phase, previous) => {
    if (phase === "connected" && previous !== undefined && previous !== "connected") {
      loadedSessions.clear()
      loads = new Map()
    }
  })

  function mergeTerminals(sessionId: string, terminals: TerminalSummary[], startSeq: number): TerminalSummary[] {
    const local = bySession.value[sessionId] ?? []
    const localById = new Map(local.map((terminal) => [terminal.terminalId, terminal]))
    const merged: TerminalSummary[] = []
    const seen = new Set<string>()
    for (const terminal of terminals) {
      const key = terminalKey(sessionId, terminal.terminalId)
      if (closedTerminals.has(key)) continue
      const existing = localById.get(terminal.terminalId)
      merged.push(existing === undefined
        ? terminal
        : { ...terminal, exited: terminal.exited || existing.exited })
      seen.add(terminal.terminalId)
    }
    if ((mutationSeq.get(sessionId) ?? 0) !== startSeq) {
      for (const terminal of local) {
        const key = terminalKey(sessionId, terminal.terminalId)
        if (seen.has(terminal.terminalId) || closedTerminals.has(key)) continue
        if ((localOpenedSeq.get(key) ?? 0) <= startSeq) continue
        merged.push(terminal)
        seen.add(terminal.terminalId)
      }
    }
    return merged
  }

  function load(sessionId: string): Promise<void> {
    if (loadedSessions.has(sessionId)) return Promise.resolve()
    let pending = loads.get(sessionId)
    if (pending === undefined) {
      const startSeq = mutationSeq.get(sessionId) ?? 0
      // A list a later one replaced, or a restart dropped, changes nothing.
      const current: Promise<void> = connection.client.call("terminal.list", { owner: sessionId }, readTerminals).then((terminals) => {
        if (loads.get(sessionId) !== current) return
        loads.delete(sessionId)
        loadedSessions.add(sessionId)
        const merged = mergeTerminals(sessionId, terminals, startSeq)
        bySession.value = { ...bySession.value, [sessionId]: merged }
        if (!merged.some((terminal) => terminal.terminalId === active.value[sessionId])) activate(sessionId, merged.at(-1)?.terminalId)
      }, (cause: unknown) => {
        if (loads.get(sessionId) === current) loads.delete(sessionId)
        throw cause
      })
      pending = current
      loads.set(sessionId, pending)
    }
    return pending
  }

  /** Lists a Session's terminals again, as the server has them now: the model started one with `terminal_run`. */
  function reload(sessionId: string): Promise<void> {
    loadedSessions.delete(sessionId)
    loads.delete(sessionId)
    return load(sessionId)
  }

  const resetSeq = new Map<string, number>()

  async function open(sessionId: string, cwd: string): Promise<void> {
    const seq = resetSeq.get(sessionId) ?? 0
    const instanceId = connection.hello?.instanceId
    bumpMutation(sessionId)
    const terminal = await connection.client.call("terminal.open", { owner: sessionId, cwd, cols: 80, rows: 24 }, readOpenedTerminal)
    if ((resetSeq.get(sessionId) ?? 0) !== seq || connection.hello?.instanceId !== instanceId) {
      if (connection.hello?.instanceId === instanceId) {
        void connection.client.call("terminal.close", { terminalId: terminal.terminalId }, readAck).catch(() => {})
      }
      return
    }
    const mutSeq = bumpMutation(sessionId)
    localOpenedSeq.set(terminalKey(sessionId, terminal.terminalId), mutSeq)
    const terminals = bySession.value[sessionId] ?? []
    const existing = terminals.findIndex((item) => item.terminalId === terminal.terminalId)
    const next = existing === -1 ? [...terminals, terminal] : terminals.map((item, index) => index === existing ? terminal : item)
    bySession.value = { ...bySession.value, [sessionId]: next }
    activate(sessionId, terminal.terminalId)
  }

  /** Sends keystrokes or pasted text to a terminal without an Enter of its own. */
  async function write(terminalId: string, data: string): Promise<void> {
    await connection.client.call("terminal.write", { terminalId, data }, readAck)
  }

  function activate(sessionId: string, terminalId: string | undefined): void {
    active.value = { ...active.value, [sessionId]: terminalId }
  }

  function markExited(sessionId: string, terminalId: string, exitCode?: number): void {
    bumpMutation(sessionId)
    if (exitCode !== undefined) exitCodes.value = { ...exitCodes.value, [terminalId]: exitCode }
    bySession.value = { ...bySession.value, [sessionId]: (bySession.value[sessionId] ?? []).map((terminal) => terminal.terminalId === terminalId ? { ...terminal, exited: true } : terminal) }
  }

  function rename(terminalId: string, alias: string): void {
    const text = alias.trim()
    const next = { ...aliases.value }
    if (text === "") delete next[terminalId]
    else next[terminalId] = text.slice(0, 80)
    aliases.value = next
  }

  function exitCodeOf(terminalId: string): number | undefined {
    return exitCodes.value[terminalId]
  }

  /** Appends raw terminal output into a bounded in-memory tail buffer for `@terminal` context. */
  function appendRecent(terminalId: string, data: string, reset = false): void {
    const base = reset ? "" : (recentRaw.get(terminalId) ?? "")
    const combined = base + data
    recentRaw.set(terminalId, combined.length > MAX_RECENT_CHARS ? combined.slice(-MAX_RECENT_CHARS) : combined)
  }

  /** Returns the last `maxLines` ANSI-stripped non-empty lines from a terminal's rolling buffer. */
  function recentTextOf(terminalId: string, maxLines = 40): string {
    const raw = recentRaw.get(terminalId)
    if (raw === undefined || raw === "") return ""
    const lines = stripAnsi(raw)
      .replace(/\r\n?/g, "\n")
      .split("\n")
      .map((line) => line.trimEnd())
      .filter((line) => line.trim() !== "")
    return lines.slice(-Math.max(1, maxLines)).join("\n")
  }

  /** Drops a terminal from its Session's tabs, activating its neighbour. */
  function forget(sessionId: string, terminalId: string): void {
    bumpMutation(sessionId)
    closedTerminals.add(terminalKey(sessionId, terminalId))
    recentRaw.delete(terminalId)
    if (aliases.value[terminalId] !== undefined) {
      const { [terminalId]: _alias, ...restAliases } = aliases.value
      aliases.value = restAliases
    }
    if (exitCodes.value[terminalId] !== undefined) {
      const { [terminalId]: _code, ...restCodes } = exitCodes.value
      exitCodes.value = restCodes
    }
    const terminals = bySession.value[sessionId] ?? []
    const index = terminals.findIndex((terminal) => terminal.terminalId === terminalId)
    const rest = terminals.filter((terminal) => terminal.terminalId !== terminalId)
    bySession.value = { ...bySession.value, [sessionId]: rest }
    if (active.value[sessionId] === terminalId) activate(sessionId, (rest[index] ?? rest[index - 1])?.terminalId)
  }

  async function close(sessionId: string, terminalId: string): Promise<void> {
    const seq = resetSeq.get(sessionId) ?? 0
    const instanceId = connection.hello?.instanceId
    bumpMutation(sessionId)
    try {
      await connection.client.call("terminal.close", { terminalId }, readAck)
    } catch (cause) {
      if (!(cause instanceof RpcError && cause.appError === "terminal_unknown")) throw cause
    }
    if ((resetSeq.get(sessionId) ?? 0) !== seq || connection.hello?.instanceId !== instanceId) return
    forget(sessionId, terminalId)
  }

  /** Releases cached terminal state and output buffers when a Session closes or is deleted. */
  function reset(sessionId: string): void {
    resetSeq.set(sessionId, (resetSeq.get(sessionId) ?? 0) + 1)
    const terminals = bySession.value[sessionId] ?? []
    if (terminals.length > 0) {
      const nextAliases = { ...aliases.value }
      const nextExitCodes = { ...exitCodes.value }
      for (const terminal of terminals) {
        delete nextAliases[terminal.terminalId]
        delete nextExitCodes[terminal.terminalId]
        recentRaw.delete(terminal.terminalId)
      }
      aliases.value = nextAliases
      exitCodes.value = nextExitCodes
    }
    if (bySession.value[sessionId] !== undefined) {
      const { [sessionId]: _list, ...rest } = bySession.value
      bySession.value = rest
    }
    if (active.value[sessionId] !== undefined) {
      const { [sessionId]: _active, ...rest } = active.value
      active.value = rest
    }
    loads.delete(sessionId)
    loadedSessions.delete(sessionId)
    mutationSeq.delete(sessionId)
    const prefix = `${sessionId}\0`
    for (const key of [...localOpenedSeq.keys()]) {
      if (key.startsWith(prefix)) localOpenedSeq.delete(key)
    }
    for (const key of [...closedTerminals]) {
      if (key.startsWith(prefix)) closedTerminals.delete(key)
    }
  }

  return { bySession, active, aliases, exitCodes, available, load, reload, open, write, activate, markExited, rename, exitCodeOf, appendRecent, recentTextOf, forget, close, reset }
})
