import type { TranslationKey } from "./i18n/en"
import { withoutChoices } from "./quick-replies"
import { withFindingsListed, type FindingLabels } from "./review-findings"

/** Looks a findings word up in the reader's language: the `t` of `useI18n`. */
export type FindingsTranslate = (key: Extract<TranslationKey, `findings.${string}`>) => string

/** The words a findings list is written with. */
export function findingLabels(t: FindingsTranslate): FindingLabels {
  return {
    severity: { critical: t("findings.severity.critical"), high: t("findings.severity.high"), medium: t("findings.severity.medium"), low: t("findings.severity.low") },
    unsure: t("findings.unsure"),
    failure: t("findings.failureLead"),
    fix: t("findings.fixLead"),
  }
}

/**
 * A reply's words as they are copied, quoted or previewed: the blocks the workspace draws as
 * controls of its own read as the reply's words would. Quick replies are left out, the buttons
 * being the workspace's, and review findings are written out as a numbered list.
 */
export function replyWords(text: string, t: FindingsTranslate): string {
  const words = withoutChoices(text)
  return words.includes("```findings") ? withFindingsListed(words, findingLabels(t)) : words
}
