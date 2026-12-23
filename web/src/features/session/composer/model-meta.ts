import type { ProviderModel } from "../../../rpc/protocol"

/** A number as a price without trailing zeros: `0.25`, `1.5`, `8`. */
export function formatPriceNumber(value: number): string {
  if (!Number.isFinite(value)) return "—"
  return Number.isInteger(value) ? String(value) : String(Number(value.toFixed(4)))
}

/** A token window as the menus word it: `1M`, `256K`, `128K`. */
export function formatModelContextSize(tokens: number): string {
  if (!Number.isFinite(tokens) || tokens <= 0) return "0"
  if (tokens >= 1_000_000) {
    const value = tokens / 1_000_000
    return `${Number.isInteger(value) ? value : Number(value.toFixed(1))}M`
  }
  if (tokens >= 1000) {
    const value = tokens / 1000
    return `${Number.isInteger(value) ? value : Number(value.toFixed(1))}K`
  }
  return String(Math.round(tokens))
}

/** Compact model metadata for menus: `$0.25/$1.5 · 1M`, `$0.25/$1.5`, or just the window. */
export function formatModelPriceMeta(model: Pick<ProviderModel, "price" | "contextWindow">): string | undefined {
  const parts: string[] = []
  if (model.price !== undefined) {
    parts.push(`$${formatPriceNumber(model.price.input)}/$${formatPriceNumber(model.price.output)}`)
  }
  if (model.contextWindow !== undefined && model.contextWindow > 0) {
    parts.push(formatModelContextSize(model.contextWindow))
  }
  return parts.length === 0 ? undefined : parts.join(" · ")
}

export type ModelPriceLabels = {
  input: string
  output: string
  cacheRead: string
  cacheWrite: string
  contextWindow: string
  longContext: string
  serviceTiers: string
}

const DEFAULT_PRICE_LABELS: ModelPriceLabels = {
  input: "Input",
  output: "Output",
  cacheRead: "Cache read",
  cacheWrite: "Cache write",
  contextWindow: "Context window",
  longContext: "Long-context pricing from",
  serviceTiers: "Service tiers",
}

/** Full pricing details for a model's tooltip. */
export function formatModelPriceTooltip(
  model: Pick<ProviderModel, "price" | "contextWindow" | "maxOutputTokens" | "longContextThreshold" | "serviceTiers">,
  labels: Partial<ModelPriceLabels> = {},
): string | undefined {
  const text = { ...DEFAULT_PRICE_LABELS, ...labels }
  const lines: string[] = []
  if (model.price !== undefined) {
    lines.push(`${text.input} $${formatPriceNumber(model.price.input)} · ${text.output} $${formatPriceNumber(model.price.output)} / 1M`)
    if (model.price.cacheRead !== undefined || model.price.cacheWrite !== undefined) {
      const parts: string[] = []
      if (model.price.cacheRead !== undefined) parts.push(`${text.cacheRead} $${formatPriceNumber(model.price.cacheRead)}`)
      if (model.price.cacheWrite !== undefined) parts.push(`${text.cacheWrite} $${formatPriceNumber(model.price.cacheWrite)}`)
      lines.push(`${parts.join(" · ")} / 1M`)
    }
  }
  if (model.contextWindow !== undefined && model.contextWindow > 0) {
    const output = model.maxOutputTokens !== undefined && model.maxOutputTokens > 0 ? ` · ${text.output} ${formatModelContextSize(model.maxOutputTokens)}` : ""
    lines.push(`${text.contextWindow} ${formatModelContextSize(model.contextWindow)}${output}`)
  }
  if (model.longContextThreshold !== undefined && model.longContextThreshold > 0) {
    lines.push(`${text.longContext} ${formatModelContextSize(model.longContextThreshold)}`)
  }
  if (model.serviceTiers !== undefined && model.serviceTiers.length > 0) {
    lines.push(`${text.serviceTiers} ${model.serviceTiers.join(" / ")}`)
  }
  return lines.length === 0 ? undefined : lines.join("\n")
}
