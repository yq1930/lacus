import { REACHED_SHARE, type BudgetNotice, type TokenTarget } from "../../budget"
import { formatTokens } from "./composer/usage-format"

type Translate = (key: string, named: Record<string, unknown>, plural?: number) => string

/** The share of a target spent, in whole percent. */
export function budgetPercent(spent: number, target: number): number {
  return target > 0 ? Math.floor((spent * 100) / target) : 0
}

/**
 * How long the run needs to reach the share of its target past which it is not
 * continued, at its pace since `since`; undefined until there is a pace.
 */
export function budgetEta(run: TokenTarget, now: number): number | undefined {
  const elapsed = now - run.since
  const produced = run.spent - run.base
  if (elapsed < 10_000 || produced <= 0) return undefined
  return Math.max(0, run.target * REACHED_SHARE - run.spent) / (produced / elapsed)
}

/** A remaining time, roughly: under a minute, minutes, hours. */
export function budgetEtaWords(ms: number, t: Translate): string {
  const minutes = Math.round(ms / 60_000)
  if (minutes < 1) return t("budget.etaUnderMinute", {})
  if (minutes < 90) return t("budget.etaMinutes", { count: minutes }, minutes)
  const hours = Math.round(minutes / 60)
  return t("budget.etaHours", { count: hours }, hours)
}

/** A token-target row as the transcript notes it. */
export function budgetNoticeWords(notice: BudgetNotice, t: Translate): string {
  const target = formatTokens(notice.target)
  switch (notice.phase) {
    case "start":
      return t("budget.started", { target })
    case "continuation":
      return t("budget.continued", { count: notice.count, spent: formatTokens(notice.spent), target, percent: budgetPercent(notice.spent, notice.target) })
    case "end":
      return t(`budget.ended.${notice.reason}`, { spent: formatTokens(notice.spent), target })
  }
}
