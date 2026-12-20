import { computed, ref, watch } from "vue"
import { defineStore } from "pinia"
import { RpcError } from "../rpc/client"
import { readAck } from "../rpc/read"
import { readOpenedTerminal, readTerminals, type TerminalSummary } from "../rpc/terminal"
import { useConnectionStore } from "./connection"

/** Each Session's terminals, the tabs of its terminal panel; the server keeps them across reloads. */
export const useTerminalsStore = defineStore("terminals", () => {
  const connection = useConnectionStore()
  const bySession = ref<Record<string, TerminalSummary[]>>({})
  const active = ref<Record<string, string | undefined>>({})
  const available = computed(() => connection.supports("terminal.open"))
  let loads = new Map<string, Promise<void>>()
  const mutationSeq = new Map<string, number>()
  const closedTerminals = new Set<string>()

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
    mutationSeq.clear()
    closedTerminals.clear()
    bySession.value = {}
    active.value = {}
  })

  function mergeTerminals(sessionId: string, terminals: TerminalSummary[], startSeq: number): TerminalSummary[] {
    if ((mutationSeq.get(sessionId) ?? 0) === startSeq) {
      const filtered = terminals.filter((terminal) => !closedTerminals.has(terminalKey(sessionId, terminal.terminalId)))
      return filtered.length === terminals.length ? terminals : filtered
    }
    const local = bySession.value[sessionId] ?? []
    const localById = new Map(local.map((terminal) => [terminal.terminalId, terminal]))
    const merged: TerminalSummary[] = []
    const seen = new Set<string>()
    for (const terminal of terminals) {
      if (closedTerminals.has(terminalKey(sessionId, terminal.terminalId))) continue
      merged.push(localById.get(terminal.terminalId) ?? terminal)
      seen.add(terminal.terminalId)
    }
    for (const terminal of local) {
      if (seen.has(terminal.terminalId) || closedTerminals.has(terminalKey(sessionId, terminal.terminalId))) continue
      merged.push(terminal)
      seen.add(terminal.terminalId)
    }
    return merged
  }

  function load(sessionId: string): Promise<void> {
    let pending = loads.get(sessionId)
    if (pending === undefined) {
      const startSeq = mutationSeq.get(sessionId) ?? 0
      // A list a later one replaced, or a restart dropped, changes nothing.
      const current: Promise<void> = connection.client.call("terminal.list", { owner: sessionId }, readTerminals).then((terminals) => {
        if (loads.get(sessionId) !== current) return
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
    loads.delete(sessionId)
    return load(sessionId)
  }

  async function open(sessionId: string, cwd: string): Promise<void> {
    bumpMutation(sessionId)
    const terminal = await connection.client.call("terminal.open", { owner: sessionId, cwd, cols: 80, rows: 24 }, readOpenedTerminal)
    bumpMutation(sessionId)
    bySession.value = { ...bySession.value, [sessionId]: [...(bySession.value[sessionId] ?? []), terminal] }
    activate(sessionId, terminal.terminalId)
  }

  /** Sends keystrokes or pasted text to a terminal without an Enter of its own. */
  async function write(terminalId: string, data: string): Promise<void> {
    await connection.client.call("terminal.write", { terminalId, data }, readAck)
  }

  function activate(sessionId: string, terminalId: string | undefined): void {
    active.value = { ...active.value, [sessionId]: terminalId }
  }

  function markExited(sessionId: string, terminalId: string): void {
    bumpMutation(sessionId)
    bySession.value = { ...bySession.value, [sessionId]: (bySession.value[sessionId] ?? []).map((terminal) => terminal.terminalId === terminalId ? { ...terminal, exited: true } : terminal) }
  }

  /** Drops a terminal from its Session's tabs, activating its neighbour. */
  function forget(sessionId: string, terminalId: string): void {
    bumpMutation(sessionId)
    closedTerminals.add(terminalKey(sessionId, terminalId))
    const terminals = bySession.value[sessionId] ?? []
    const index = terminals.findIndex((terminal) => terminal.terminalId === terminalId)
    const rest = terminals.filter((terminal) => terminal.terminalId !== terminalId)
    bySession.value = { ...bySession.value, [sessionId]: rest }
    if (active.value[sessionId] === terminalId) activate(sessionId, (rest[index] ?? rest[index - 1])?.terminalId)
  }

  async function close(sessionId: string, terminalId: string): Promise<void> {
    bumpMutation(sessionId)
    try {
      await connection.client.call("terminal.close", { terminalId }, readAck)
    } catch (cause) {
      if (!(cause instanceof RpcError && cause.appError === "terminal_unknown")) throw cause
    }
    forget(sessionId, terminalId)
  }

  return { bySession, active, available, load, reload, open, write, activate, markExited, forget, close }
})
