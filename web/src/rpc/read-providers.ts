/** Readers for Provider replies: lists, catalogs and the global model selection. */
import type { ModelId, ProviderCatalog, ProviderSummary } from "./protocol"
import { fail, obj, arr, str, optStr, num, bool, modelId, type Json } from "./read-core"
import { readCatalogPricing } from "./model-pricing"

export function readProviderList(value: unknown): ProviderSummary[] {
  const source = obj(value, "provider.list")
  return arr(source.providers, "provider.list.providers").map((item, index) => {
    const at = `provider.list.providers[${index}]`
    const provider = obj(item, at)
    return {
      providerId: str(provider, "providerId", at),
      displayName: str(provider, "displayName", at),
      enabled: bool(provider, "enabled", at),
      credentialConfigured: bool(provider, "credentialConfigured", at),
    }
  })
}

export function readAccountProviders(value: unknown): Pick<ProviderSummary, "providerId" | "displayName">[] {
  return arr(value, "account.providers").map((item, index) => {
    const at = `account.providers[${index}]`
    const provider = obj(item, at)
    return { providerId: str(provider, "providerId", at), displayName: str(provider, "displayName", at) }
  })
}

function optionalObject(value: unknown, at: string): Json | undefined {
  return value === undefined || value === null ? undefined : obj(value, at)
}

/**
 * The reasoning effort values a catalog model accepts. Undefined unless the
 * model advertises reasoning preferences, as `/effort` requires (`configure.rs`).
 */
function readReasoningEfforts(model: Json, metadata: Json | undefined, at: string): string[] | undefined {
  const reasoning = metadata?.reasoning === undefined || metadata.reasoning === null ? undefined : obj(metadata.reasoning, `${at}.metadata.reasoning`)
  if (reasoning === undefined || reasoning.supported !== true) return undefined
  const capabilities = optionalObject(model.capabilities, `${at}.capabilities`)
  if (capabilities === undefined) return undefined
  if (capabilities.reasoning !== true) return undefined
  const efforts = reasoning.effortOptions === undefined || reasoning.effortOptions === null
    ? []
    : arr(reasoning.effortOptions, `${at}.metadata.reasoning.effortOptions`).map((effort, index) => {
      if (typeof effort !== "string") fail(`${at}.metadata.reasoning.effortOptions[${index}]`, "a string")
      return effort
    })
  if (reasoning.off !== undefined && reasoning.off !== null && !efforts.includes("none")) efforts.push("none")
  return efforts
}

function readDefaultReasoningEffort(metadata: Json | undefined, efforts: string[] | undefined, at: string): string | undefined {
  if (efforts === undefined || efforts.length === 0) return undefined
  const reasoning = metadata?.reasoning === undefined || metadata.reasoning === null ? undefined : obj(metadata.reasoning, `${at}.metadata.reasoning`)
  const effort = reasoning === undefined ? undefined : optStr(reasoning, "effort", `${at}.metadata.reasoning`)
  return effort !== undefined && efforts.includes(effort) ? effort : undefined
}

/** `provider.catalog`: `{catalog: null}` when the provider has no catalog. */
export function readProviderCatalog(value: unknown): ProviderCatalog | undefined {
  const source = obj(value, "provider.catalog")
  if (source.catalog === null) return undefined
  const catalog = obj(source.catalog, "provider.catalog.catalog")
  return {
    models: arr(catalog.models, "provider.catalog.models").map((item, index) => {
      const at = `provider.catalog.models[${index}]`
      const model = obj(item, at)
      const unavailableReason = optStr(model, "unavailableReason", at)
      const capabilities = optionalObject(model.capabilities, `${at}.capabilities`)
      const metadata = optionalObject(model.metadata, `${at}.metadata`)
      const reasoningEfforts = readReasoningEfforts(model, metadata, at)
      const defaultReasoningEffort = readDefaultReasoningEffort(metadata, reasoningEfforts, at)
      const pricing = readCatalogPricing(metadata)
      const contextWindow = capabilities?.contextWindow === undefined ? undefined : num(capabilities, "contextWindow", `${at}.capabilities`)
      const maxOutputTokens = capabilities?.maxOutputTokens === undefined ? undefined : num(capabilities, "maxOutputTokens", `${at}.capabilities`)
      return {
        id: str(model, "id", at),
        name: str(model, "name", at),
        ...(unavailableReason === undefined ? {} : { unavailableReason }),
        ...(reasoningEfforts === undefined ? {} : { reasoningEfforts }),
        ...(defaultReasoningEffort === undefined ? {} : { defaultReasoningEffort }),
        ...(contextWindow === undefined ? {} : { contextWindow }),
        ...(maxOutputTokens === undefined ? {} : { maxOutputTokens }),
        ...(pricing.price === undefined ? {} : { price: pricing.price }),
        ...(pricing.longContextThreshold === undefined ? {} : { longContextThreshold: pricing.longContextThreshold }),
        ...(pricing.serviceTiers === undefined ? {} : { serviceTiers: pricing.serviceTiers }),
      }
    }),
    disabledModelIds: arr(catalog.disabledModelIds, "provider.catalog.disabledModelIds").map((id, index) => {
      if (typeof id !== "string") fail(`provider.catalog.disabledModelIds[${index}]`, "a string")
      return id
    }),
  }
}

/**
 * `provider.selection`: the default model for a directory. The selection
 * object serializes in snake_case (`ProviderSelection` has no rename).
 */
export function readProviderSelection(value: unknown): ModelId | undefined {
  const source = obj(value, "provider.selection")
  if (source.selection === null) return undefined
  const selection = obj(source.selection, "provider.selection.selection")
  return { providerId: str(selection, "provider_id", "provider.selection"), modelId: str(selection, "model_id", "provider.selection") }
}
