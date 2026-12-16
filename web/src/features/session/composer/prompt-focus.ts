function isIdleComposer(element: Element | null): boolean {
  if (element === null || element.tagName !== "TEXTAREA") return false
  return element.classList?.contains?.("composer-input") === true && (element as { value?: unknown }).value === ""
}

/**
 * Focuses a prompt card itself (it carries tabindex -1), never one of its buttons: the card answers
 * keys through its own guard, and a focused button would take Enter or Space without it. Focus moves
 * when it is free, when it is already inside the card, or when the persistent composer is idle and
 * empty after sending, so approval keys stay live without taking focus from a draft the operator is
 * typing or from any other field.
 */
export function takeFocus(card: HTMLElement | undefined): void {
  const doc = card?.ownerDocument
  if (card === undefined || doc == null) return
  const active = doc.activeElement
  if (active !== null && active !== doc.body && !card.contains(active) && !isIdleComposer(active)) return
  card.focus({ preventScroll: true })
}
