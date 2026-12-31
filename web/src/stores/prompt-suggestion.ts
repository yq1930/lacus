import { ref } from "vue"
import { defineStore } from "pinia"
import { RpcError } from "../rpc/client"
import { readPromptSuggestionSetting, type PromptSuggestionSetting } from "../rpc/general-settings"
import { useConnectionStore } from "./connection"

/** A server that does not know this Settings source keeps showing no row instead of an error. */
function sourceMissing(cause: unknown): boolean {
  return cause instanceof RpcError && (cause.appError === "settings_unknown_source" || cause.appError === "unknown_method")
}

/** The daemon's `prompt-suggestion` switch (PromptSuggestion §10), as the general settings show it. */
export const usePromptSuggestionStore = defineStore("prompt-suggestion", () => {
  const setting = ref<PromptSuggestionSetting>()
  const error = ref("")
  const saving = ref(false)
  let seq = 0
  let pending: Promise<void> | undefined

  /** Reads the switch; a daemon that cannot read or write the source shows no row. */
  async function load(): Promise<void> {
    const connection = useConnectionStore()
    if (!connection.supports("settings.read") || !connection.supports("settings.update")) {
      if (!saving.value) {
        ++seq
        setting.value = undefined
        error.value = ""
      }
      return
    }
    if (saving.value) return
    const ticket = ++seq
    error.value = ""
    try {
      const next = await connection.client.call("settings.read", { source: "prompt-suggestion", scope: "user" }, readPromptSuggestionSetting)
      if (ticket === seq) {
        setting.value = next
        error.value = ""
      }
    } catch (cause) {
      if (ticket !== seq) return
      setting.value = undefined
      error.value = sourceMissing(cause) ? "" : cause instanceof Error ? cause.message : String(cause)
    }
  }

  /** Writes the switch, waiting for an earlier write instead of silently dropping the change. */
  async function setEnabled(enabled: boolean): Promise<void> {
    while (pending !== undefined) {
      const wait = pending
      await wait
      if (pending === wait) pending = undefined
    }
    const current = setting.value
    if (current === undefined || current.enabled === enabled) return
    const ticket = ++seq
    saving.value = true
    error.value = ""
    const run = (async () => {
      const client = useConnectionStore().client
      try {
        try {
          const next = await client.call("settings.update", { source: "prompt-suggestion", scope: "user", expectedRevision: current.revision, document: { enabled, maxChars: current.maxChars } }, readPromptSuggestionSetting)
          if (ticket === seq) setting.value = next
        } catch (cause) {
          if (!(cause instanceof RpcError && cause.appError === "settings_conflict")) throw cause
          const latest = await client.call("settings.read", { source: "prompt-suggestion", scope: "user" }, readPromptSuggestionSetting)
          if (ticket !== seq) return
          setting.value = latest
          if (latest.enabled === enabled) return
          const retried = await client.call("settings.update", { source: "prompt-suggestion", scope: "user", expectedRevision: latest.revision, document: { enabled, maxChars: latest.maxChars } }, readPromptSuggestionSetting)
          if (ticket === seq) setting.value = retried
        }
      } catch (cause: unknown) {
        if (ticket === seq) error.value = cause instanceof Error ? cause.message : String(cause)
      } finally {
        if (ticket === seq) saving.value = false
        pending = undefined
      }
    })()
    pending = run
    await run
  }

  return { setting, error, saving, load, setEnabled }
})
