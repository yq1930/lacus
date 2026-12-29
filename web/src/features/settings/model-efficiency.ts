import { ref } from "vue"
import { RpcError } from "../../rpc/client"
import {
  readModelEfficiencySettings,
  readPromptSuggestionSetting,
  type CacheRetentionSetting,
  type ModelEfficiencySettings,
  type SubagentEffortSetting,
} from "../../rpc/general-settings"
import { useConnectionStore } from "../../stores/connection"
import { usePreferencesStore } from "../../stores/preferences"

/** One preset of the Efficiency & Cost panel, shared by Settings and the command palette. */
export type EfficiencyPreset = "economy" | "balanced" | "max"
export type EfficiencyPresetValues = {
  cacheRetention: CacheRetentionSetting
  autoCompactWindow: number
  subagentEffort: SubagentEffortSetting
  suggestion: boolean
}
export const EFFICIENCY_PRESETS: Record<EfficiencyPreset, EfficiencyPresetValues> = {
  economy: { cacheRetention: "extended", autoCompactWindow: 160_000, subagentEffort: "low", suggestion: false },
  balanced: { cacheRetention: "extended", autoCompactWindow: 200_000, subagentEffort: "step_down", suggestion: true },
  max: { cacheRetention: "default", autoCompactWindow: 0, subagentEffort: "inherit", suggestion: true },
}

export type ModelEfficiencyPatch = {
  cacheRetention?: CacheRetentionSetting
  autoCompactWindow?: number | null
  subagentEffort?: SubagentEffortSetting
}

/** The latest `model-efficiency` document every surface shares, so reads and writes agree on its revision. */
export const currentEfficiency = ref<ModelEfficiencySettings>()
const CUSTOM_MODE_KEY = "lacus.efficiency.customMode"
function readStoredCustomMode(): boolean {
  try {
    return typeof localStorage !== "undefined" && localStorage.getItem(CUSTOM_MODE_KEY) === "1"
  } catch {
    return false
  }
}
/** Tracks whether the user explicitly selected the Custom efficiency tab before modifying individual controls. */
export const efficiencyCustomMode = ref<boolean>(readStoredCustomMode())
const SYNC_CHANNEL = "lacus:settings-sync"
let syncChannel: BroadcastChannel | undefined
function settingsSyncChannel(): BroadcastChannel | undefined {
  if (syncChannel !== undefined) return syncChannel
  if (typeof window === "undefined" || typeof BroadcastChannel === "undefined") return undefined
  try {
    syncChannel = new BroadcastChannel(SYNC_CHANNEL)
    ;(syncChannel as unknown as { unref?: () => void }).unref?.()
    syncChannel.onmessage = (event: MessageEvent) => {
      const msg = event.data as { kind?: string; value?: ModelEfficiencySettings; enabled?: boolean } | undefined
      if (msg?.kind === "model-efficiency" && msg.value !== undefined) {
        currentEfficiency.value = msg.value
        try { usePreferencesStore().autoCompactWindow = msg.value.autoCompactWindow ?? 0 } catch { /* Pinia may be inactive */ }
      } else if (msg?.kind === "efficiency-custom-mode" && typeof msg.enabled === "boolean") {
        efficiencyCustomMode.value = msg.enabled
      }
    }
  } catch {
    syncChannel = undefined
  }
  return syncChannel
}
settingsSyncChannel()

export function setEfficiencyCustomMode(enabled: boolean): void {
  efficiencyCustomMode.value = enabled
  try {
    if (typeof localStorage !== "undefined") {
      if (enabled) localStorage.setItem(CUSTOM_MODE_KEY, "1")
      else localStorage.removeItem(CUSTOM_MODE_KEY)
    }
    settingsSyncChannel()?.postMessage({ kind: "efficiency-custom-mode", enabled })
  } catch {
    // Ignore storage quota or privacy-mode failures.
  }
}
let hydratePromise: Promise<void> | undefined
let hydrateDirty = false

function rememberEfficiency(value: ModelEfficiencySettings): ModelEfficiencySettings {
  currentEfficiency.value = value
  usePreferencesStore().autoCompactWindow = value.autoCompactWindow ?? 0
  return value
}

/** Whether this server exposes the `model-efficiency` source and lets the client edit it. */
export function supportsModelEfficiency(): boolean {
  const connection = useConnectionStore()
  return connection.supports("settings.view") && connection.supports("settings.edit")
}

/**
 * Whether the server owns `autoCompactWindow`: it reads `model-efficiency` and applies it when a
 * Session is created, so a browser preference must not override it afterwards.
 */
export function serverManagesAutoCompact(): boolean {
  return supportsModelEfficiency()
}

/** Reads the `model-efficiency` source. */
export async function readModelEfficiency(): Promise<ModelEfficiencySettings> {
  const value = await useConnectionStore().client.call("settings.view", { source: "model-efficiency", scope: "user" }, readModelEfficiencySettings)
  return rememberEfficiency(value)
}

/** Hydrates the shared document on cold connect or forced reconnect refresh, so every surface agrees on revision. */
export function hydrateModelEfficiency(force = false): Promise<void> {
  if (!supportsModelEfficiency()) return Promise.resolve()
  if (!force && currentEfficiency.value !== undefined) return Promise.resolve()
  if (hydratePromise !== undefined) {
    if (force) hydrateDirty = true
    return hydratePromise
  }
  hydratePromise = (async () => {
    try {
      do {
        hydrateDirty = false
        await readModelEfficiency().catch(() => undefined)
      } while (hydrateDirty && supportsModelEfficiency())
    } finally {
      hydratePromise = undefined
    }
  })()
  return hydratePromise
}

let writeQueue: Promise<unknown> = Promise.resolve()

/**
 * Merges `patch` into `model-efficiency` on the server, one write at a time, then mirrors the
 * server's `autoCompactWindow` into `preferences` so both views always agree.
 */
export function editModelEfficiency(patch: ModelEfficiencyPatch, current?: ModelEfficiencySettings): Promise<ModelEfficiencySettings> {
  const connection = useConnectionStore()
  const writeOnce = async (base: ModelEfficiencySettings): Promise<ModelEfficiencySettings> => {
    const nextWindow = patch.autoCompactWindow !== undefined ? patch.autoCompactWindow : base.autoCompactWindow
    const updated = await connection.client.call("settings.edit", {
      source: "model-efficiency",
      scope: "user",
      expectedRevision: base.revision,
      document: {
        cacheRetention: patch.cacheRetention ?? base.cacheRetention,
        autoCompactWindow: nextWindow === 0 ? null : nextWindow,
        subagentEffort: patch.subagentEffort ?? base.subagentEffort,
      },
      clear: [],
    }, readModelEfficiencySettings)
    const saved = rememberEfficiency(updated)
    try {
      settingsSyncChannel()?.postMessage({ kind: "model-efficiency", value: saved })
    } catch { /* ignore cross-window broadcast errors */ }
    return saved
  }
  const run = writeQueue.then(async () => {
    const base = currentEfficiency.value ?? current ?? await readModelEfficiency()
    try {
      return await writeOnce(base)
    } catch (cause) {
      if (cause instanceof RpcError && cause.appError === "settings_conflict") {
        const fresh = await readModelEfficiency()
        return await writeOnce(fresh)
      }
      throw cause
    }
  })
  writeQueue = run.catch(() => undefined)
  return run
}

export type PromptSuggestionController = {
  setting?: { enabled: boolean }
  error: string
  load(): Promise<void>
  setEnabled(enabled: boolean): Promise<void>
}

/**
 * Applies a built-in Efficiency & Cost preset atomically across `model-efficiency` and
 * `prompt-suggestion`, then exits custom preset mode so every surface stays in sync.
 */
export async function applyEfficiencyPreset(
  preset: EfficiencyPreset,
  options?: {
    current?: ModelEfficiencySettings
    promptSuggestion?: PromptSuggestionController
  },
): Promise<ModelEfficiencySettings> {
  const target = EFFICIENCY_PRESETS[preset]
  const updated = await editModelEfficiency(target, options?.current)
  let controller = options?.promptSuggestion
  if (controller === undefined) {
    try {
      const { usePromptSuggestionStore } = await import("../../stores/prompt-suggestion")
      controller = usePromptSuggestionStore()
    } catch {
      controller = undefined
    }
  }
  if (controller !== undefined) {
    if (controller.setting === undefined) await controller.load()
    if (controller.setting === undefined && controller.error !== "") throw new Error(controller.error)
    if (controller.setting !== undefined && controller.setting.enabled !== target.suggestion) {
      await controller.setEnabled(target.suggestion)
      if (controller.error !== "") throw new Error(controller.error)
      if (controller.setting?.enabled !== target.suggestion) throw new Error("The prompt suggestion setting did not change")
    }
  } else {
    const connection = useConnectionStore()
    if (connection.supports("settings.read") && connection.supports("settings.update")) {
      const current = await connection.client.call(
        "settings.read",
        { source: "prompt-suggestion", scope: "user" },
        readPromptSuggestionSetting,
      ).catch(() => undefined)
      if (current !== undefined && current.enabled !== target.suggestion) {
        await connection.client.call(
          "settings.update",
          {
            source: "prompt-suggestion",
            scope: "user",
            expectedRevision: current.revision,
            document: { enabled: target.suggestion, maxChars: current.maxChars },
          },
          readPromptSuggestionSetting,
        )
      }
    }
  }
  setEfficiencyCustomMode(false)
  return updated
}
