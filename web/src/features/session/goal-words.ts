import type { GoalStatus } from "../../goal"

type Translate = (key: string, params?: Record<string, unknown>) => string

/** The pause reasons Goal and Pursuit write (Goal A.5); any other shows as written. */
const PAUSE_REASONS = new Set(["user", "interrupted", "limit", "turn_failed", "evaluation_failed"])

/** Why a goal paused, in the operator's words. */
export function goalPauseReason(reason: string, t: Translate): string {
  return PAUSE_REASONS.has(reason) ? t(`goal.reason.${reason}`) : reason.replaceAll("_", " ")
}

/** A goal's status, as `/goal` and the goal bar name it. */
export function goalStatusWords(status: GoalStatus, t: Translate): string {
  switch (status.kind) {
    case "active": return t("goal.status.active")
    case "paused": return t("goal.status.paused", { reason: goalPauseReason(status.reason, t) })
    case "completed": return t("goal.status.completed")
    case "blocked": return t("goal.status.blocked")
    case "none": return t("goal.status.none")
  }
}
