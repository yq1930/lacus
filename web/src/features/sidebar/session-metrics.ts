import type { ContextUsage, ModelId, UsagePrice } from "../../rpc/protocol"
import type { SessionView } from "../../stores/chat"
import { costOf, reportCost } from "../stats/stats"

/** How full a Session's context is against the window it compacts at (or its model's window). */
export type ContextPressure = { ratio: number; percent: number; used: number; limit: number; tone: "warning" | "danger" }

/** The effective context limit a Session's reading counts against: its compaction threshold when smaller. */
function effectiveLimit(usage: ContextUsage): number {
  return usage.thresholdTokens > 0 ? usage.thresholdTokens : usage.contextWindow
}

export function sessionContextRatio(view: Pick<SessionView, "contextUsage"> | undefined): number | undefined {
  const usage = view?.contextUsage
  if (usage === undefined) return undefined
  const limit = effectiveLimit(usage)
  if (!Number.isFinite(limit) || limit <= 0) return undefined
  return Math.max(0, usage.estimatedInputTokens) / limit
}

export function sessionContextPressure(view: Pick<SessionView, "contextUsage"> | undefined): ContextPressure | undefined {
  const usage = view?.contextUsage
  const ratio = sessionContextRatio(view)
  if (usage === undefined || ratio === undefined || ratio < 0.70) return undefined
  return {
    ratio,
    percent: Math.round(ratio * 100),
    used: Math.round(Math.max(0, usage.estimatedInputTokens)),
    limit: Math.round(effectiveLimit(usage)),
    tone: ratio >= 0.85 ? "danger" : "warning",
  }
}

/** The Session's estimated cost from data already in memory: its loaded report, else its transcript's turn totals. */
export function sessionEstimatedCost(
  view: SessionView | undefined,
  priceOf: (model: ModelId) => UsagePrice | undefined,
): number | undefined {
  if (view === undefined) return undefined
  if (view.usageReport !== undefined) {
    const cost = reportCost(view.usageReport, priceOf, view.model)
    if (cost !== undefined) return cost
  }
  const price = view.model === undefined ? undefined : priceOf(view.model)
  if (price === undefined) return undefined
  let total = 0
  let seen = false
  for (const row of [...view.transcript.settled, ...view.transcript.active]) {
    if (row.kind !== "turn-summary" || row.usage === undefined) continue
    seen = true
    total += costOf(row.usage, price)
  }
  return seen ? total : undefined
}
