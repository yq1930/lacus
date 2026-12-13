import { unlinkMentions } from "../../../mentions"
import type { ImageBlock, QueuedInput } from "../../../rpc/protocol"
import { imageBlock } from "../../../rpc/read-events"
import type { ComposerDraft } from "./composer-drafts"

/** A message as the operator sent it: their words (file links and `$skill:` references in them) and its images. */
export type SentMessage = { text: string; images: readonly ImageBlock[] }

/**
 * Puts withdrawn queued messages back into `draft`, ahead of what it holds: their words, with file
 * links as `@path` mentions again, and their images as attachments.
 */
export function restoreQueued(draft: ComposerDraft, inputs: readonly QueuedInput[]): void {
  restoreMessages(draft, inputs.map((input) => ({ text: input.text, images: input.user.content.flatMap((block) => imageBlock(block) ?? []) })))
}

/** Puts sent messages back into `draft` as {@link restoreQueued} does: a withdrawn one, or one a rewind went back before. */
export function restoreMessages(draft: ComposerDraft, messages: readonly SentMessage[]): void {
  const texts: string[] = []
  for (const message of messages) {
    // The operator's own words: a loaded Skill's block stays out, and its `$skill:` reference loads it again on resend.
    const { text, mentions } = unlinkMentions(message.text)
    if (text.trim() !== "") texts.push(text)
    draft.mentions = [...draft.mentions, ...mentions.filter((mention) => !draft.mentions.some((known) => known.label === mention.label && known.path === mention.path))]
    for (const image of message.images) draft.images = [...draft.images, { id: ++draft.nextId, url: `data:${image.source.mediaType};base64,${image.source.data}`, block: image }]
  }
  if (texts.length > 0) draft.text = [...texts, draft.text].filter((part) => part !== "").join("\n\n")
}
