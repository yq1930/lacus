/** Tolerant readers for model catalog pricing metadata shared by provider readers. */
import type { UsagePrice } from "./protocol"

type Json = Record<string, unknown>

function object(value: unknown): Json | undefined {
  return value !== null && typeof value === "object" && !Array.isArray(value) ? value as Json : undefined
}

function finite(value: unknown): number | undefined {
  return typeof value === "number" && Number.isFinite(value) && value >= 0 ? value : undefined
}

function positive(value: unknown): number | undefined {
  return typeof value === "number" && Number.isFinite(value) && value > 0 ? value : undefined
}

export type CatalogPricing = {
  price?: UsagePrice
  longContextThreshold?: number
  serviceTiers?: string[]
}

/**
 * Reads a model's list price and long-context pricing from `metadata.pricing`
 * or `metadata.raw.cost`, matching `provider/usage.rs`: cache prices come only
 * from raw cost, and a price denominated in another currency is not one.
 */
export function readCatalogPricing(metadata: unknown): CatalogPricing {
  const source = object(metadata)
  if (source === undefined) return {}
  const pricing = object(source.pricing)
  const raw = object(source.raw)
  const cost = object(raw?.cost)
  const currency = typeof pricing?.currency === "string" ? pricing.currency : undefined
  let price: UsagePrice | undefined
  if (currency === undefined || currency === "USD") {
    const input = finite(pricing?.inputTokenPrice) ?? finite(cost?.input)
    const output = finite(pricing?.outputTokenPrice) ?? finite(cost?.output)
    if (input !== undefined && output !== undefined) {
      const cacheRead = finite(cost?.cache_read)
      const cacheWrite = finite(cost?.cache_write)
      price = {
        input,
        output,
        ...(cacheRead === undefined ? {} : { cacheRead }),
        ...(cacheWrite === undefined ? {} : { cacheWrite }),
      }
    }
  }
  let longContextThreshold: number | undefined
  if (cost !== undefined) {
    if (cost.context_over_200k !== undefined && cost.context_over_200k !== null) longContextThreshold = 200_000
    else if (Array.isArray(cost.tiers)) {
      const sizes = cost.tiers
        .map((item) => positive(object(object(item)?.tier)?.size) ?? positive(object(item)?.size))
        .filter((size): size is number => size !== undefined)
      if (sizes.length > 0) longContextThreshold = Math.min(...sizes)
    }
  }
  let serviceTiers: string[] | undefined
  const tier = object(source.serviceTier)
  if (tier?.supported === true && Array.isArray(tier.options)) {
    const values = [...new Set(tier.options.filter((value): value is string => typeof value === "string" && value !== ""))]
    if (values.length > 0) serviceTiers = values
  }
  return {
    ...(price === undefined ? {} : { price }),
    ...(longContextThreshold === undefined ? {} : { longContextThreshold }),
    ...(serviceTiers === undefined ? {} : { serviceTiers }),
  }
}
