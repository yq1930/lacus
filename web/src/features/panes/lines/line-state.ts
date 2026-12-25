import type { LineState, LineView } from "../../../lines"
import type { TimelineRow } from "../../../projection"
import { MAIN_BRANCH, type ApprovalDecision } from "../../../rpc/protocol"

export type Translate = (key: string, params?: Record<string, unknown>) => string

export const DETAIL_COVER_WIDTH = 1100

export type ApprovalLayout = {
  detailOpen: boolean
  detailExpanded: boolean
  shellWidth: number
  activeLine?: string | undefined
  detailFocused?: boolean
}

export type ApprovalKeyEvent = {
  key: string
  defaultPrevented?: boolean
  altKey?: boolean
  ctrlKey?: boolean
  metaKey?: boolean
  shiftKey?: boolean
  isComposing?: boolean
  keyCode?: number
  repeat?: boolean
  target?: unknown
}

export function shortId(id: string): string {
  return id.slice(0, 8)
}

export function lineStateLabel(t: Translate, state: LineState): string {
  switch (state.kind) {
    case "main": return t("lines.state.main")
    case "working": return t("lines.state.working")
    case "waiting": return t("lines.state.waiting")
    case "ended-itself": return t("lines.state.endedItself")
    case "ended-by-operation": return t("lines.state.endedByOperation")
    case "ended-with": return t("lines.state.endedWith", { id: state.ancestor })
    case "creation-failed": return t("lines.state.creationFailed")
  }
}

export function lineStateTone(state: LineState): "primary" | "warning" | "danger" | undefined {
  if (state.kind === "working") return "primary"
  if (state.kind === "creation-failed") return "danger"
  if (state.kind === "ended-with") return "warning"
  return undefined
}

/**
 * A line's purpose as the operator reads it. Goal opens an evaluator line with
 * a marker meant for the model (Pursuit §4.2), so that line is named for what
 * it does instead.
 */
export function purposeText(t: Translate, purpose: string): string {
  const trimmed = purpose.trim()
  return trimmed.startsWith('<lacus-goal kind="evaluate"') ? t("goal.evaluationLine") : trimmed
}

export function lineName(t: Translate, line: LineView | undefined, branchId: string): string {
  const purpose = purposeText(t, line?.purpose ?? "")
  return purpose === "" ? shortId(branchId) : purpose
}

/** The latest non-empty assistant reply in a branch's in-memory rows. */
export function latestAssistantReply(rows: readonly TimelineRow[]): string {
  for (let index = rows.length - 1; index >= 0; index--) {
    const row = rows[index]!
    if (row.kind === "assistant" && row.text.trim() !== "") return row.text
  }
  return ""
}

/** Text flattened onto one line for a compact preview. */
export function previewLine(text: string, max = 120): string {
  const line = text.replace(/\s+/g, " ").trim()
  if (line === "") return ""
  const characters = [...line]
  return characters.length <= max ? line : `${characters.slice(0, max).join("").trimEnd()}…`
}

/**
 * The branch whose visible approval prompt owns the window keyboard shortcuts
 * (`Enter`/`y` allow, `Escape`/`n` deny), or `undefined` when no visible
 * surface has a pending approval.
 */
export function approvalKeyboardBranch(
  approvals: readonly { branchId: string }[],
  layout: ApprovalLayout,
): string | undefined {
  const mainVisible = !layout.detailOpen || (!layout.detailExpanded && layout.shellWidth >= DETAIL_COVER_WIDTH)
  const activeLine = layout.detailOpen ? layout.activeLine : undefined
  const mainHas = mainVisible && approvals.some((request) => request.branchId === MAIN_BRANCH)
  const lineHas = activeLine !== undefined && approvals.some((request) => request.branchId === activeLine)
  if (mainHas && lineHas) return layout.detailFocused ? activeLine : MAIN_BRANCH
  if (lineHas) return activeLine
  if (mainHas) return MAIN_BRANCH
  return undefined
}

export type ApprovalKeyAction = ApprovalDecision | "session" | "dir" | "always" | "feedback"

export type ApprovalKeyOptions = {
  keyboard?: boolean
  pending?: boolean
  dialogOpen?: boolean
  /** The extra choices the card shows; each answers its key only while visible. */
  session?: boolean
  dir?: boolean
  always?: boolean
  feedback?: boolean
}

export function approvalKeyDecision(
  event: ApprovalKeyEvent,
  options: ApprovalKeyOptions = {},
): ApprovalKeyAction | undefined {
  if (options.keyboard === false || options.pending || event.defaultPrevented || options.dialogOpen) return undefined
  if (event.altKey || event.ctrlKey || event.metaKey || event.isComposing || event.keyCode === 229 || event.repeat) return undefined
  const target = event.target as { tagName?: unknown; isContentEditable?: unknown } | null | undefined
  if (target !== null && typeof target === "object") {
    const tag = target.tagName
    if (tag === "INPUT" || tag === "TEXTAREA" || tag === "SELECT" || target.isContentEditable === true) return undefined
    if (event.key === "Enter" && (tag === "BUTTON" || tag === "A" || tag === "SUMMARY")) return undefined
  }
  if (event.key === "1" || (event.key === "Enter" && !event.shiftKey) || event.key === "y" || event.key === "Y") return "allow"
  if (event.key === "Escape" || event.key === "n" || event.key === "N") return "deny"
  if (options.session === true && (event.key === "s" || event.key === "S")) return "session"
  if (options.dir === true && (event.key === "d" || event.key === "D")) return "dir"
  if (options.always === true && (event.key === "a" || event.key === "A")) return "always"
  if (options.feedback === true && (event.key === "f" || event.key === "F")) return "feedback"
  return undefined
}
