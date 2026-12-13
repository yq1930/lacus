/**
 * `$skill:` references in the operator's words (Skills §9): `$skill:`, optional
 * spaces, then the name, the run of non-whitespace after them. A message shows
 * without the references of the Skills it loaded, which its "Loaded skill"
 * lines name instead; its text keeps them, so a copy or a resend loads them again.
 */
const REFERENCE = /\$skill:\s*(\S+)[ \t]*/g

/** `text` without its references to the Skills in `loaded`; a reference to any other stays as written. */
export function withoutLoadedReferences(text: string, loaded: readonly string[]): string {
  if (loaded.length === 0 || !text.includes("$skill:")) return text
  const words = text.replace(REFERENCE, (reference: string, name: string) => loaded.includes(name) ? "" : reference)
  return words === text ? text : words.trim()
}

/** A message as a preview reads it: its words without the loaded Skills' references, or the Skills' names when that leaves nothing. */
export function messageWords(text: string, loaded: readonly string[] = []): string {
  const words = withoutLoadedReferences(text, loaded)
  return words.trim() === "" && loaded.length > 0 ? loaded.join(" ") : words
}
