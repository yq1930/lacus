import { ref } from "vue"
import { RpcError } from "../../rpc/client"
import {
  readIntelligenceBoostSettings,
  type BestOfNSetting,
  type BoostLevelSetting,
  type IntelligenceBoostSettings,
} from "../../rpc/general-settings"
import type { ModelId } from "../../rpc/protocol"
import { useConnectionStore } from "../../stores/connection"

export type IntelligenceBoostPatch = {
  level?: BoostLevelSetting
  preCompletionGate?: boolean
  criticReview?: boolean
  smartContextCeiling?: boolean
  modelAwareGuidance?: boolean
  criticModel?: ModelId | null
  toolEnabledCritic?: boolean
  specVerificationGate?: boolean
  autoEscalation?: boolean
  escalationModel?: ModelId | null
  bestOfN?: BestOfNSetting
}

export const currentIntelligenceBoost = ref<IntelligenceBoostSettings>()
let hydratePromise: Promise<void> | undefined
let hydrateDirty = false

const SYNC_CHANNEL = "lacus:settings-sync"
let syncChannel: BroadcastChannel | undefined
function settingsSyncChannel(): BroadcastChannel | undefined {
  if (syncChannel !== undefined) return syncChannel
  if (typeof window === "undefined" || typeof BroadcastChannel === "undefined") return undefined
  try {
    syncChannel = new BroadcastChannel(SYNC_CHANNEL)
    ;(syncChannel as unknown as { unref?: () => void }).unref?.()
    syncChannel.onmessage = (event: MessageEvent) => {
      const msg = event.data as { kind?: string; value?: IntelligenceBoostSettings } | undefined
      if (msg?.kind === "intelligence-boost" && msg.value !== undefined) {
        currentIntelligenceBoost.value = msg.value
      }
    }
  } catch {
    syncChannel = undefined
  }
  return syncChannel
}
settingsSyncChannel()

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

/** Hydrates the shared Intelligence Boost settings on cold connect or forced reconnect refresh. */
export function hydrateIntelligenceBoost(force = false): Promise<void> {
  if (!supportsIntelligenceBoost()) return Promise.resolve()
  if (!force && currentIntelligenceBoost.value !== undefined) return Promise.resolve()
  if (hydratePromise !== undefined) {
    if (force) hydrateDirty = true
    return hydratePromise
  }
  hydratePromise = (async () => {
    try {
      do {
        hydrateDirty = false
        await readIntelligenceBoost().catch(() => undefined)
      } while (hydrateDirty && supportsIntelligenceBoost())
    } finally {
      hydratePromise = undefined
    }
  })()
  return hydratePromise
}

let writeQueue: Promise<unknown> = Promise.resolve()

export function editIntelligenceBoost(
  patch: IntelligenceBoostPatch,
  current?: IntelligenceBoostSettings,
): Promise<IntelligenceBoostSettings> {
  const connection = useConnectionStore()
  const writeOnce = async (base: IntelligenceBoostSettings): Promise<IntelligenceBoostSettings> => {
    const criticModel = patch.criticModel !== undefined ? patch.criticModel : (base.criticModel ?? null)
    const escalationModel = patch.escalationModel !== undefined ? patch.escalationModel : (base.escalationModel ?? null)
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
          criticModel,
          toolEnabledCritic: patch.toolEnabledCritic ?? base.toolEnabledCritic,
          specVerificationGate: patch.specVerificationGate ?? base.specVerificationGate,
          autoEscalation: patch.autoEscalation ?? base.autoEscalation,
          escalationModel,
          bestOfN: patch.bestOfN ?? base.bestOfN,
        },
        clear: [],
      },
      readIntelligenceBoostSettings,
    )
    currentIntelligenceBoost.value = updated
    try {
      settingsSyncChannel()?.postMessage({ kind: "intelligence-boost", value: updated })
    } catch { /* ignore cross-window broadcast errors */ }
    return updated
  }
  const run = writeQueue.then(async () => {
    const base = currentIntelligenceBoost.value ?? current ?? await readIntelligenceBoost()
    try {
      return await writeOnce(base)
    } catch (cause) {
      if (cause instanceof RpcError && cause.appError === "settings_conflict") {
        const fresh = await readIntelligenceBoost()
        return await writeOnce(fresh)
      }
      throw cause
    }
  })
  writeQueue = run.catch(() => undefined)
  return run
}
