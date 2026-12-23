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
  return useConnectionStore().client.call("settings.view", { source: "model-efficiency", scope: "user" }, readModelEfficiencySettings)
}

let writeQueue: Promise<unknown> = Promise.resolve()

/**
 * Merges `patch` into `model-efficiency` on the server, one write at a time, then mirrors the
 * server's `autoCompactWindow` into `preferences` so both views always agree.
 */
export function editModelEfficiency(patch: ModelEfficiencyPatch, current?: ModelEfficiencySettings): Promise<ModelEfficiencySettings> {
  const connection = useConnectionStore()
  const run = writeQueue.then(async () => {
    const base = current ?? await readModelEfficiency()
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
    usePreferencesStore().autoCompactWindow = updated.autoCompactWindow ?? 0
    return updated
  })
  writeQueue = run.catch(() => undefined)
  return run
}
