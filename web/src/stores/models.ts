import { computed, onScopeDispose, ref, shallowRef, watch } from "vue"
import { defineStore } from "pinia"
import { readAccountProviders, readProviderCatalog, readProviderList, readProviderSelection } from "../rpc/read"
import type { ModelId, ProviderModel, UsagePrice } from "../rpc/protocol"
import { useConnectionStore } from "./connection"
import { readDefaultSelection, readSelectedModel } from "../rpc/general-settings"

export type ProviderModels = { providerId: string; name: string; models: ProviderModel[] }

/** Selectable static and managed models, loaded through the web entry's read-only methods. */
export const useModelsStore = defineStore("models", () => {
  const providers = ref<ProviderModels[]>()
  const error = ref("")
  const refreshedSeq = ref(0)
  /** The providers the account serves, which an untargeted request tries before the static ones. */
  const accountIds = shallowRef<ReadonlySet<string>>(new Set())
  let loading: Promise<void> | undefined
  let loadSeq = 0

  const connection = useConnectionStore()
  const channel = typeof window !== "undefined" && typeof BroadcastChannel !== "undefined"
    ? new BroadcastChannel("lacus:models-updated")
    : undefined
  if (channel !== undefined) {
    channel.addEventListener("message", () => {
      if (connection.phase === "connected" && available.value) void load(true, false)
    })
    onScopeDispose(() => { channel.close() })
  }
  watch(() => connection.phase, (phase, previous) => {
    if (phase === "connected" && previous !== undefined && previous !== "connected" && (providers.value !== undefined || error.value !== "") && available.value) {
      void load(true, false)
    }
  })

  const available = computed(() => {
    return connection.supports("provider.list") && connection.supports("provider.catalog")
  })

  function load(force = false, broadcast = force): Promise<void> {
    if (!force && loading !== undefined) return loading
    const seq = ++loadSeq
    const current = loadProviders(seq, force, broadcast).finally(() => {
      if (loading === current) loading = undefined
    })
    loading = current
    return loading
  }

  async function loadProviders(seq: number, force: boolean, broadcast: boolean): Promise<void> {
    const client = connection.client
    if (seq === loadSeq) error.value = ""
    const discovery = await Promise.allSettled([
      client.call("provider.list", {}, readProviderList).then((list) => list.filter((provider) => provider.enabled)),
      connection.supports("account.providers") ? client.call("account.providers", {}, readAccountProviders) : [],
    ])
    if (seq !== loadSeq) return
    let failure = ""
    const [listed, managed] = discovery.map((result) => {
      if (result.status === "rejected") {
        failure = failure || (result.reason instanceof Error ? result.reason.message : String(result.reason))
        return []
      }
      return result.value
    })
    const candidates = [...listed!, ...managed!]
    const usable = [...new Map(candidates.map((provider) => [provider.providerId, provider])).values()]
    const catalogs = await Promise.allSettled(usable.map((provider) => client.call("provider.catalog", { providerId: provider.providerId }, readProviderCatalog)))
    if (seq !== loadSeq) return
    const next = usable.flatMap((provider, index) => {
      const result = catalogs[index]!
      if (result.status === "rejected") {
        failure = failure || (result.reason instanceof Error ? result.reason.message : String(result.reason))
        return []
      }
      const catalog = result.value
      if (catalog === undefined) return []
      const disabled = new Set(catalog.disabledModelIds)
      const models = catalog.models.filter((model) => model.unavailableReason === undefined && !disabled.has(model.id))
      return models.length === 0 ? [] : [{ providerId: provider.providerId, name: provider.displayName, models }]
    })
    error.value = failure
    if (next.length === 0 && failure !== "" && providers.value !== undefined) return
    accountIds.value = new Set(managed!.map((provider) => provider.providerId))
    providers.value = next
    if (force && failure === "") refreshedSeq.value++
    if (broadcast && failure === "") {
      try { channel?.postMessage("updated") } catch { /* ignore closed channel */ }
    }
  }

  /** The defaults the entry reports for `cwd`: the workspace's (none for an empty `cwd`), then the global one. */
  async function defaultsFor(cwd: string): Promise<ModelId[]> {
    const connection = useConnectionStore()
    if (!connection.supports("provider.selection")) return []
    const read = (params: { cwd?: string }) => connection.client.call("provider.selection", params, readProviderSelection).catch(() => undefined)
    const found = await Promise.all([cwd === "" ? undefined : read({ cwd }), read({})])
    return found.filter((model): model is ModelId => model !== undefined)
  }

  /** The default model a new session in `cwd` would get, when the entry reports one; an empty `cwd` asks for the global default. */
  async function defaultFor(cwd: string): Promise<ModelId | undefined> {
    return (await defaultsFor(cwd))[0]
  }

  /** Whether `model` is in the model menu: its provider is enabled and its catalog offers the model. */
  function usable(model: ModelId): boolean {
    return providers.value?.some((provider) => provider.providerId === model.providerId && provider.models.some((item) => item.id === model.modelId)) === true
  }

  /**
   * Whether `model` is known not to work now: the last load read every provider and catalog, and the
   * model is not among them (its provider removed or disabled, or the model withdrawn, disabled or
   * unavailable). False while that is not known.
   */
  function unusable(model: ModelId): boolean {
    return providers.value !== undefined && error.value === "" && !usable(model)
  }

  /**
   * A usable model to take over from `current`, which stays out: a usable default of `cwd` (the
   * workspace's, then the global one), then another model of the same provider, then the account's
   * models and the other providers' in menu order, as the App Server tries an untargeted request.
   * `skip` leaves out more: models or whole providers known to fail.
   */
  async function fallback(cwd: string, current: ModelId, skip: (model: ModelId) => boolean = () => false): Promise<ModelId | undefined> {
    const fits = (model: ModelId) => usable(model) && (model.providerId !== current.providerId || model.modelId !== current.modelId) && !skip(model)
    const preferred = (await defaultsFor(cwd)).find(fits)
    if (preferred !== undefined) return preferred
    const rank = (providerId: string) => providerId === current.providerId ? 0 : accountIds.value.has(providerId) ? 1 : 2
    const ordered = [...(providers.value ?? [])].sort((left, right) => rank(left.providerId) - rank(right.providerId))
    for (const provider of ordered) {
      for (const model of provider.models) {
        const candidate = { providerId: provider.providerId, modelId: model.id }
        if (fits(candidate)) return candidate
      }
    }
    return undefined
  }

  function nameOf(model: ModelId): string {
    const provider = providers.value?.find((item) => item.providerId === model.providerId)
    return provider?.models.find((item) => item.id === model.modelId)?.name ?? model.modelId
  }

  /** The catalog entry of `model`, when its provider and model are loaded. */
  function infoOf(model: ModelId): ProviderModel | undefined {
    const provider = providers.value?.find((item) => item.providerId === model.providerId)
    return provider?.models.find((item) => item.id === model.modelId)
  }

  /** The catalog list price of `model`, in US dollars per million tokens. */
  function priceOf(model: ModelId): UsagePrice | undefined {
    return infoOf(model)?.price
  }

  /** The usable priced model with the lowest blended input + output price, tie-broken by ids. */
  function cheapestModel(): { providerId: string; providerName: string; model: ProviderModel } | undefined {
    let best: { providerId: string; providerName: string; model: ProviderModel; blend: number } | undefined
    for (const provider of providers.value ?? []) {
      for (const model of provider.models) {
        const price = model.price
        if (price === undefined) continue
        const blend = price.input + price.output
        const candidate = { providerId: provider.providerId, providerName: provider.name, model, blend }
        if (best === undefined
          || blend < best.blend
          || (blend === best.blend && (candidate.providerId < best.providerId
            || (candidate.providerId === best.providerId && candidate.model.id < best.model.id)))) {
          best = candidate
        }
      }
    }
    return best === undefined ? undefined : { providerId: best.providerId, providerName: best.providerName, model: best.model }
  }

  async function setGlobalDefault(model: ModelId): Promise<void> {
    const client = useConnectionStore().client
    const current = await client.call("provider.selection", {}, readDefaultSelection)
    if (current?.providerId === model.providerId && current.modelId === model.modelId) return
    await client.call("provider.select", { providerId: model.providerId, modelId: model.modelId, ...(current ? { expectedVersion: current.version } : {}) }, readSelectedModel)
  }

  return { providers, error, available, refreshedSeq, load, defaultFor, usable, unusable, fallback, nameOf, infoOf, priceOf, cheapestModel, setGlobalDefault }
})
