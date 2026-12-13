import type { TranslationKey } from "../../i18n"
import type { FileChange, ImageBlock, TurnChanges } from "../../rpc/protocol"

/**
 * Going back to before a message of the main line, as Claude Code's rewind does (file-rewind.md §11):
 * the conversation through a fork at the message's cut, the code by undoing the file changes of every
 * turn since, the latest turn first.
 */

/** A main-line message a rewind can go back before: one not sent while a turn ran. */
export type RewindMessage = { key: string; text: string; images: readonly ImageBlock[]; at: number; cut: number }
/** A main-line turn that ended, by its `turn/end`, and how many files its `write` and `edit` changed. */
export type RewindTurn = { turnId: string; sequence: number; files: number }
/** What a rewind takes back. */
export type RewindScope = "both" | "conversation" | "code"
/** A file the turns since a message changed, as undoing them all leaves it. */
export type RewindFile = { path: string; created: boolean; status: FileChange["status"] }

/** The turns since `message` that changed files, the latest first: the order their changes are undone in. */
export function turnsSince(turns: readonly RewindTurn[], message: Pick<RewindMessage, "cut">): RewindTurn[] {
  return turns.filter((turn) => turn.sequence > message.cut && turn.files > 0).sort((a, b) => b.sequence - a.sequence)
}

/**
 * The files of `changes` (the turns since a message, latest first), by path. A file is `created` when
 * the earliest of those turns made it, so undoing removes it; its status is that of its latest change
 * not undone yet, since undoing that one is what lets an earlier turn's change be undone after it
 * (file-rewind.md §6): `restorable` comes back, `changed` and `unrecorded` stay as they are.
 */
export function rewindFiles(changes: readonly TurnChanges[]): RewindFile[] {
  const files = new Map<string, RewindFile>()
  for (const turn of changes) {
    for (const file of turn.files) {
      const known = files.get(file.path)
      if (known === undefined) {
        files.set(file.path, { path: file.path, created: file.change === "created", status: file.status })
        continue
      }
      known.created = file.change === "created"
      if (known.status === "restored") known.status = file.status
    }
  }
  return [...files.values()].sort((a, b) => a.path.localeCompare(b.path))
}

/** The commands those turns ran, each once, earliest first: what they changed is not undone. */
export function rewindCommands(changes: readonly TurnChanges[]): string[] {
  return [...new Set([...changes].reverse().flatMap((turn) => turn.commands.map((command) => command.command)))]
}

const REFUSALS: ReadonlyArray<[RegExp, TranslationKey]> = [
  [/not a rest point: a turn is open/u, "rewind.refused.turn"],
  [/not a rest point: an input is waiting/u, "rewind.refused.input"],
  [/not a rest point: a background task/u, "rewind.refused.task"],
  [/member conversation cannot be forked/u, "rewind.refused.member"],
]

/** Why the conversation cannot go back before the message, as `session.fork` refused it; undefined for another failure. */
export function forkRefusal(message: string): TranslationKey | undefined {
  return REFUSALS.find(([pattern]) => pattern.test(message))?.[1]
}
