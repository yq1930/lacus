/**
 * A branch's task list and plan mode, folded from the keyed blocks Planning
 * writes (docs/design/plugins/Planning.md §3): the latest live block of each
 * key decides, a retired one clears it, and a branch start restarts the fold.
 */
import type { RawBlock, SessionEvent, TodoItem } from "./rpc/protocol"

const TODO_KEY = "todo:list"
const PLAN_KEY = "plan:mode"
const APPROVED_PLAN_KEY = "plan:approved"
const MARKS: Record<string, TodoItem["status"]> = { "[x]": "completed", "[>]": "in_progress", "[ ]": "pending" }

function unescape(text: string): string {
  return text
    .replaceAll("&#125;", "}")
    .replaceAll("&#123;", "{")
    .replaceAll("&#93;", "]")
    .replaceAll("&#91;", "[")
    .replaceAll("&quot;", "\"")
    .replaceAll("&lt;", "<")
    .replaceAll("&gt;", ">")
    .replaceAll("&amp;", "&")
}

function parseTodoLine(line: string): TodoItem | undefined {
  const status = MARKS[line.slice(0, 3)]
  if (status === undefined) return undefined
  let rest = line.slice(4).trim()
  let id: string | undefined
  if (rest.startsWith("[id:")) {
    const end = rest.indexOf("]")
    if (end > 4) {
      const parsed = unescape(rest.slice(4, end))
      if (parsed !== "") id = parsed
      rest = rest.slice(end + 1).trimStart()
    }
  }
  let ownerSessionId: string | undefined
  const ownerIdx = rest.lastIndexOf(" {owner: ")
  if (ownerIdx >= 0 && rest.endsWith("}")) {
    const parsed = unescape(rest.slice(ownerIdx + 9, -1))
    if (parsed !== "") ownerSessionId = parsed
    rest = rest.slice(0, ownerIdx).trimEnd()
  }
  let verify: string | undefined
  const verifyIdx = rest.lastIndexOf(" {verify: ")
  if (verifyIdx >= 0 && rest.endsWith("}")) {
    const parsed = unescape(rest.slice(verifyIdx + 10, -1))
    if (parsed !== "") verify = parsed
    rest = rest.slice(0, verifyIdx).trimEnd()
  }
  const content = unescape(rest)
  return {
    status,
    content,
    ...(id === undefined ? {} : { id }),
    ...(verify === undefined ? {} : { verify }),
    ...(ownerSessionId === undefined ? {} : { ownerSessionId }),
  }
}

export class PlanningFold {
  private todoBlock: string | undefined
  private planBlock: string | undefined
  private approvedPlanBlock: string | undefined

  apply(event: SessionEvent): void {
    const content = event.content
    switch (content.kind) {
      case "branch-start":
        this.todoBlock = undefined
        this.planBlock = undefined
        this.approvedPlanBlock = undefined
        break
      case "input":
      case "source-input":
        for (const block of content.blocks) this.add(block)
        break
    }
  }

  /** Whether plan mode is on for this branch. */
  get planning(): boolean {
    return this.planBlock?.startsWith("<lacus-plan status=\"active\"") === true
  }

  /** Adopts a server-acknowledged `session.plan.set` toggle immediately before the throttled event arrives. */
  adoptPlanning(active: boolean): void {
    this.planBlock = active ? '<lacus-plan status="active">' : undefined
  }

  /** The branch's persisted approved plan markdown, surviving history windowing and compaction. */
  get approvedPlan(): string | undefined {
    const raw = this.approvedPlanBlock
    if (raw === undefined) return undefined
    const body = raw
      .replace(/^<lacus-approved-plan>\n?/, "")
      .replace(/\n?<\/lacus-approved-plan>$/, "")
      .trim()
    return body === "" ? undefined : body
  }

  /** The branch's task list, in order. */
  todos(): TodoItem[] {
    if (this.todoBlock === undefined) return []
    return this.todoBlock.split("\n").slice(1, -1).flatMap((line) => {
      const item = parseTodoLine(line)
      return item === undefined ? [] : [item]
    })
  }

  private add(block: RawBlock): void {
    if (block.key === TODO_KEY) this.todoBlock = block.retire ? undefined : block.text
    else if (block.key === PLAN_KEY) this.planBlock = block.retire ? undefined : block.text
    else if (block.key === APPROVED_PLAN_KEY) this.approvedPlanBlock = block.retire ? undefined : block.text
  }
}
