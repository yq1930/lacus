import type { ScheduleRun, ScheduleRunState } from "../../rpc/schedule"

/** The badge tone of a run state; an absent tone is the neutral badge. */
export const RUN_TONE: Record<ScheduleRunState, "primary" | "success" | "warning" | "danger" | undefined> = {
  launching: "primary",
  submitted: "primary",
  running: "primary",
  completed: "success",
  skipped: "warning",
  missed: "warning",
  cancelled: undefined,
  failed: "danger",
  timed_out: "danger",
  lost: "danger",
}

/** Reasons the Scheduler records in a run's detail that read better in words (Scheduler A.1). */
const EXPLAINED = new Set(["overlap", "capacity", "disabled", "changed", "policy", "withdrawn", "withdrawn_at_deadline"])

/** A window's grace: a scheduled run created later than this after its window is a catch-up (Scheduler A.4). */
const GRACE_MS = 60_000

/** When a catch-up started: a scheduled run that started past its window's grace, which only a catch-up does. */
export function catchUpStart(run: ScheduleRun): Date | undefined {
  if (run.window === "manual" || run.state === "skipped" || run.state === "missed") return undefined
  const created = new Date(run.createdAt)
  return created.getTime() - new Date(run.window).getTime() >= GRACE_MS ? created : undefined
}

/** What a run's detail adds to its state, if anything. */
export function runDetail(run: ScheduleRun, t: (key: string) => string): string | undefined {
  if (run.detail === "" || run.detail === run.state) return undefined
  return EXPLAINED.has(run.detail) ? t(`schedules.details.${run.detail}`) : run.detail
}
