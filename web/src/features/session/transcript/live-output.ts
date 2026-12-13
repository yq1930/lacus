import { onBeforeUnmount, ref, watch, type InjectionKey, type Ref } from "vue"
import { RpcError } from "../../../rpc/client"
import { useChatStore } from "../../../stores/chat"
import { useConnectionStore } from "../../../stores/connection"

/** The Session and line a transcript's calls run on, for reading a running command's output. */
export type CommandPlace = { sessionId: string; branchId: string }
export const COMMAND_PLACE: InjectionKey<Readonly<Ref<CommandPlace | undefined>>> = Symbol("command-place")

/** The pause after a read settles before the next one, as the Background tasks tab reads. */
const INTERVAL_MS = 1000

/**
 * The output so far of the `exec` command call `callId` waits on, read with
 * `session.exec.output` one second after the last read settles while it runs
 * and the client is connected. A call with no capture, one still waiting for
 * approval or whose command moved to the background, is asked again; a service
 * that cannot read calls stops the reads. The text stays when they stop.
 */
export function useLiveOutput(place: Readonly<Ref<CommandPlace | undefined>> | undefined, callId: Readonly<Ref<string | undefined>>): Readonly<Ref<string>> {
  const chat = useChatStore()
  const connection = useConnectionStore()
  const text = ref("")
  let generation = 0
  let timer: ReturnType<typeof setTimeout> | undefined
  let unavailable = false

  async function read(request: number): Promise<void> {
    const where = place?.value
    const call = callId.value
    if (where === undefined || call === undefined || unavailable || connection.phase !== "connected") return
    try {
      const next = await chat.callOutput(where.sessionId, where.branchId, call)
      if (request === generation) text.value = next
    } catch (cause) {
      // No capture yet, as while the call waits for approval, or none any more: ask again until the call ends.
      if (request === generation && cause instanceof RpcError && cause.appError !== "exec_call_unknown") unavailable = true
    }
    if (request === generation && !unavailable) timer = setTimeout(() => void read(request), INTERVAL_MS)
  }

  watch([() => place?.value?.sessionId, () => place?.value?.branchId, callId, () => connection.phase], (next, previous) => {
    clearTimeout(timer)
    const request = ++generation
    if (next[2] !== previous?.[2]) {
      text.value = ""
      unavailable = false
    }
    void read(request)
  }, { immediate: true })
  onBeforeUnmount(() => {
    generation++
    clearTimeout(timer)
  })
  return text
}

/** The last `count` lines of a command's output as a terminal leaves them: a line redrawn after `\r` shows its last drawing. */
export function outputTail(text: string, count: number): string[] {
  const lines = text.split(/\r?\n/).map((line) => line.split("\r").filter(Boolean).pop() ?? "")
  return lines.slice(-count)
}
