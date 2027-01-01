import type { TranslationKey } from "../../i18n"
import type { FileMention } from "../../mentions"
import type { FileChange, ImageBlock, ModelId, TurnChanges } from "../../rpc/protocol"
import type { ProviderModels } from "../../stores/models"
import type { SentMessage } from "./composer/queued-draft"

/**
 * Going back to before a message of the main line, as Claude Code's rewind does (file-rewind.md §11):
 * the conversation through a fork at the message's cut, the code by undoing the file changes of every
 * turn since, the latest turn first.
 */

/**
 * What a user message's editor calls, by the message's row key (use-rewind.ts `resend`): how many of
 * the files changed since could be restored with it, and the send of the edit in the message's place.
 * `parked` keeps the edits whose rows the list let go of as it scrolled, which they take up on return.
 */
export type MessageEditing = {
  restorable: (key: string) => Promise<number>
  send: (key: string, edit: SentMessage, restoreCode: boolean) => Promise<void>
  parked: Map<string, ParkedEdit>
}

/**
 * What a turn's Retry calls, by the row key of the message that started the turn (use-rewind.ts
 * `resend`): the model the Session uses now, how many of the files changed since could be restored,
 * and the retry itself, the message sent again in a fork before it, with `model` when it is another.
 */
export type TurnRetry = {
  model: ModelId | undefined
  restorable: (key: string) => Promise<number>
  run: (key: string, model: ModelChoice | undefined, restoreCode: boolean) => Promise<void>
}

/** A model a retry can switch to, with its provider's name. */
export type ModelChoice = ModelId & { name: string; providerName: string }

/** The models `providers` offer, the current model's provider first, as a retry lists them. */
export function modelChoices(providers: readonly ProviderModels[], current: ModelId | undefined): ModelChoice[] {
  const own = providers.filter((provider) => provider.providerId === current?.providerId)
  return [...own, ...providers.filter((provider) => provider.providerId !== current?.providerId)].flatMap((provider) => provider.models.map((model) => ({
    providerId: provider.providerId,
    modelId: model.id,
    name: model.name,
    providerName: provider.name,
  })))
}

/** Whether `choice` is `model`. */
export function sameModel(choice: ModelId, model: ModelId | undefined): boolean {
  return choice.providerId === model?.providerId && choice.modelId === model.modelId
}

/**
 * The models `words` name, as `/retry <model>` reads them: the ones whose name or id is the words,
 * letter case and spaces aside, else the ones whose name or id holds them. One is the model meant;
 * none or several leave the operator to say it better.
 */
export function modelsNamed(words: string, choices: readonly ModelChoice[]): ModelChoice[] {
  const plain = (text: string) => text.toLocaleLowerCase().replace(/\s+/gu, "")
  const wanted = plain(words)
  if (wanted === "") return []
  const qualified = (choice: ModelChoice) => plain(`${choice.providerId}/${choice.modelId}`)
  const exactQualified = choices.filter((choice) => qualified(choice) === wanted)
  if (exactQualified.length > 0) return exactQualified
  const exact = choices.filter((choice) => plain(choice.name) === wanted || plain(choice.modelId) === wanted)
  return exact.length > 0
    ? exact
    : choices.filter((choice) => plain(choice.name).includes(wanted) || plain(choice.modelId).includes(wanted) || qualified(choice).includes(wanted))
}

/** An edit under way while its row is off the list: its words, their file links, its pictures and its choice of files. */
export type ParkedEdit = { draft: string; mentions: FileMention[]; images: ImageBlock[]; restoreCode: boolean; restoreCount: number }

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
