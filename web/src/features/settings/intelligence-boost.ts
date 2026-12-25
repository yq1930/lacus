import { ref } from "vue"
import {
  readIntelligenceBoostSettings,
  type BoostLevelSetting,
  type IntelligenceBoostSettings,
} from "../../rpc/general-settings"
import { useConnectionStore } from "../../stores/connection"

export type IntelligenceBoostPatch = {
  level?: BoostLevelSetting
  preCompletionGate?: boolean
  criticReview?: boolean
  smartContextCeiling?: boolean
  modelAwareGuidance?: boolean
}

export const currentIntelligenceBoost = ref<IntelligenceBoostSettings>()
let hydratePromise: Promise<void> | undefined

export function supportsIntelligenceBoost(): boolean {
  const connection = useConnectionStore()
  return connection.supports("settings.view") && connection.supports("settings.edit")
}

export async function readIntelligenceBoost(): Promise<IntelligenceBoostSettings> {
  const value = await useConnectionStore().client.call(
    "settings.view",
    { source: "intelligence-boost", scope: "user" },
    readIntelligenceBoostSettings,
  )
  currentIntelligenceBoost.value = value
  return value
}

/** Hydrates the shared Intelligence Boost settings once on cold connect. */
export function hydrateIntelligenceBoost(): Promise<void> {
  if (!supportsIntelligenceBoost()) return Promise.resolve()
  if (currentIntelligenceBoost.value !== undefined) return Promise.resolve()
  if (hydratePromise !== undefined) return hydratePromise
  hydratePromise = readIntelligenceBoost().then(() => undefined).catch(() => undefined).finally(() => {
    hydratePromise = undefined
  })
  return hydratePromise
}

let writeQueue: Promise<unknown> = Promise.resolve()

export function editIntelligenceBoost(
  patch: IntelligenceBoostPatch,
  current?: IntelligenceBoostSettings,
): Promise<IntelligenceBoostSettings> {
  const connection = useConnectionStore()
  const run = writeQueue.then(async () => {
    const base = currentIntelligenceBoost.value ?? current ?? await readIntelligenceBoost()
    const updated = await connection.client.call(
      "settings.edit",
      {
        source: "intelligence-boost",
        scope: "user",
        expectedRevision: base.revision,
        document: {
          level: patch.level ?? base.level,
          preCompletionGate: patch.preCompletionGate ?? base.preCompletionGate,
          criticReview: patch.criticReview ?? base.criticReview,
          smartContextCeiling: patch.smartContextCeiling ?? base.smartContextCeiling,
          modelAwareGuidance: patch.modelAwareGuidance ?? base.modelAwareGuidance,
        },
        clear: [],
      },
      readIntelligenceBoostSettings,
    )
    currentIntelligenceBoost.value = updated
    return updated
  })
  writeQueue = run.catch(() => undefined)
  return run
}
