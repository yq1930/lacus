import { onActivated, onBeforeUnmount, onDeactivated, ref, watch, type InjectionKey, type Ref } from "vue"
import { translate } from "../../../i18n"
import { RpcError } from "../../../rpc/client"
import { MAIN_BRANCH } from "../../../rpc/protocol"
import { useChatStore } from "../../../stores/chat"
import { useConnectionStore } from "../../../stores/connection"
import { useToastStore } from "../../../stores/toast"

/** The Session and line a transcript's calls run on, for reading a running command's output. */
export type CommandPlace = { sessionId: string; branchId: string }
export const COMMAND_PLACE: InjectionKey<Readonly<Ref<CommandPlace | undefined>>> = Symbol("command-place")

/** A running command: by the `exec` call that waits on it, or by the background task it became. */
export type CommandSource = { callId: string } | { taskId: string }

/** The pause after a read settles before the next one, as the Background tasks tab reads. */
const INTERVAL_MS = 1000

/**
 * The output so far of a running command, read with `session.exec.output` one second after the
 * last read settles while the client is connected, and whether the operator may move it to the
 * background. A call with no capture, as one still waiting for approval, is asked again; any other
 * refusal stops the reads. The text stays while the command runs on, as when it moves to the
 * background, and clears when it stops running.
 */
export function useLiveOutput(place: Readonly<Ref<CommandPlace | undefined>> | undefined, source: Readonly<Ref<CommandSource | undefined>>): { text: Readonly<Ref<string>>; movable: Readonly<Ref<boolean>> } {
  const chat = useChatStore()
  const connection = useConnectionStore()
  const text = ref("")
  const movable = ref(false)
  let generation = 0
  let timer: ReturnType<typeof setTimeout> | undefined
  let unavailable = false
  let active = true

  async function read(request: number): Promise<void> {
    if (!active) return
    const where = place?.value
    const from = source.value
    if (where === undefined || from === undefined || unavailable || connection.phase !== "connected") return
    try {
      if ("callId" in from) {
        const next = await chat.callOutput(where.sessionId, where.branchId, from.callId)
        if (request === generation) {
          text.value = next.text
          movable.value = next.movable
        }
      } else {
        const next = await chat.taskOutput(where.sessionId, where.branchId, from.taskId)
        if (request === generation) text.value = next
      }
    } catch (cause) {
      if (request === generation && cause instanceof RpcError && !("callId" in from && cause.appError === "exec_call_unknown")) unavailable = true
    }
    if (request === generation && active && !unavailable) timer = setTimeout(() => { timer = undefined; void read(request) }, INTERVAL_MS)
  }

  watch([() => place?.value?.sessionId, () => place?.value?.branchId, () => sourceKey(source.value), () => connection.phase], (next, previous) => {
    clearTimeout(timer)
    timer = undefined
    const request = ++generation
    if (next[2] !== previous?.[2]) {
      movable.value = false
      unavailable = false
      if (next[2] === undefined) text.value = ""
    }
    void read(request)
  }, { immediate: true })
  onActivated(() => {
    if (active) return
    active = true
    const request = ++generation
    void read(request)
  })
  onDeactivated(() => {
    active = false
    generation++
    clearTimeout(timer)
    timer = undefined
  })
  onBeforeUnmount(() => {
    active = false
    generation++
    clearTimeout(timer)
    timer = undefined
  })
  return { text, movable }
}

function sourceKey(source: CommandSource | undefined): string | undefined {
  if (source === undefined) return undefined
  return "callId" in source ? `call:${source.callId}` : `task:${source.taskId}`
}

/**
 * Moves the command `callId` waits on to the background, where it runs on as a task; a call with
 * no command to move, as one still waiting for approval, is left as it is. A failure shows as a toast.
 */
export async function moveCommand(sessionId: string, branchId: string, callId: string): Promise<void> {
  try {
    await useChatStore().moveCall(sessionId, branchId, callId)
  } catch (cause) {
    if (cause instanceof RpcError && cause.appError === "exec_call_unknown") return
    useToastStore().push({ tone: "danger", title: translate("work.moveFailed"), description: cause instanceof Error ? cause.message : String(cause) })
  }
}

/** Moves every command the main line's calls wait on to the background; false when none runs. */
export function moveRunningCommands(sessionId: string): boolean {
  const rows = useChatStore().views[sessionId]?.transcript.rows ?? []
  const calls = rows.flatMap((row) => row.kind === "tool" && row.name === "exec" && row.pending ? [row.callId] : [])
  for (const callId of calls) void moveCommand(sessionId, MAIN_BRANCH, callId)
  return calls.length > 0
}

/** The last `count` lines of a command's output as a terminal leaves them: a line redrawn after `\r` shows its last drawing. */
export function outputTail(text: string, count: number): string[] {
  const lines = text.split(/\r?\n/).map((line) => line.split("\r").filter(Boolean).pop() ?? "")
  return lines.slice(-count)
}
