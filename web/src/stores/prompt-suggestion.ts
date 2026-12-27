import { ref } from "vue"
import { defineStore } from "pinia"
import { readPromptSuggestionSetting, type PromptSuggestionSetting } from "../rpc/general-settings"
import { useConnectionStore } from "./connection"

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
    if (!connection.supports("settings.read") || !connection.supports("settings.update")) return
    if (saving.value) return
    const ticket = ++seq
    try {
      const next = await connection.client.call("settings.read", { source: "prompt-suggestion", scope: "user" }, readPromptSuggestionSetting)
      if (ticket === seq) setting.value = next
    } catch {
      if (ticket === seq) setting.value = undefined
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
    const run = Promise.resolve()
      .then(() => useConnectionStore().client.call("settings.update", { source: "prompt-suggestion", scope: "user", expectedRevision: current.revision, document: { enabled, maxChars: current.maxChars } }, readPromptSuggestionSetting))
      .then((next) => { if (ticket === seq) setting.value = next })
      .catch((cause: unknown) => { if (ticket === seq) error.value = cause instanceof Error ? cause.message : String(cause) })
      .finally(() => {
        if (ticket === seq) saving.value = false
        pending = undefined
      })
    pending = run
    await run
  }

  return { setting, error, saving, load, setEnabled }
})
