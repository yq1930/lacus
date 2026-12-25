import { ref } from "vue"
import {
  readModelEfficiencySettings,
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
export function setEfficiencyCustomMode(enabled: boolean): void {
  efficiencyCustomMode.value = enabled
  try {
    if (typeof localStorage === "undefined") return
    if (enabled) localStorage.setItem(CUSTOM_MODE_KEY, "1")
    else localStorage.removeItem(CUSTOM_MODE_KEY)
  } catch {
    // Ignore storage quota or privacy-mode failures.
  }
}
let hydratePromise: Promise<void> | undefined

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

/** Hydrates the shared document once on cold connect, so every surface starts from the same revision. */
export function hydrateModelEfficiency(): Promise<void> {
  if (!supportsModelEfficiency()) return Promise.resolve()
  if (currentEfficiency.value !== undefined) return Promise.resolve()
  if (hydratePromise !== undefined) return hydratePromise
  hydratePromise = readModelEfficiency().then(() => undefined).catch(() => undefined).finally(() => {
    hydratePromise = undefined
  })
  return hydratePromise
}

let writeQueue: Promise<unknown> = Promise.resolve()

/**
 * Merges `patch` into `model-efficiency` on the server, one write at a time, then mirrors the
 * server's `autoCompactWindow` into `preferences` so both views always agree.
 */
export function editModelEfficiency(patch: ModelEfficiencyPatch, current?: ModelEfficiencySettings): Promise<ModelEfficiencySettings> {
  const connection = useConnectionStore()
  const run = writeQueue.then(async () => {
    const base = currentEfficiency.value ?? current ?? await readModelEfficiency()
    const updated = await connection.client.call("settings.edit", {
      source: "model-efficiency",
      scope: "user",
      expectedRevision: base.revision,
      document: {
        cacheRetention: patch.cacheRetention ?? base.cacheRetention,
        autoCompactWindow: patch.autoCompactWindow !== undefined ? patch.autoCompactWindow : base.autoCompactWindow,
        subagentEffort: patch.subagentEffort ?? base.subagentEffort,
      },
      clear: [],
    }, readModelEfficiencySettings)
    return rememberEfficiency(updated)
  })
  writeQueue = run.catch(() => undefined)
  return run
}
