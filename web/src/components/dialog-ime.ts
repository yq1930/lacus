import { ref } from "vue"

const CANCEL_GRACE_MS = 50

let lastCompositionEnd = 0

/** Whether an input method composition ended within the cancel grace window. */
export function recentlyComposing(): boolean {
  return lastCompositionEnd > 0 && Date.now() - lastCompositionEnd < CANCEL_GRACE_MS
}

if (typeof window !== "undefined" && typeof window.addEventListener === "function") {
  window.addEventListener("compositionend", () => { lastCompositionEnd = Date.now() }, true)
}

/**
 * Tracks IME composition in a dialog and guards its cancel event, so Escape
 * that ends a composition does not close the dialog or ask to discard.
 */
export function useDialogImeGuard() {
  const composing = ref(false)
  let endedAt = 0

  function onCompositionStart(): void {
    composing.value = true
  }

  function onCompositionEnd(): void {
    composing.value = false
    endedAt = Date.now()
    lastCompositionEnd = endedAt
  }

  function active(event?: KeyboardEvent): boolean {
    return composing.value
      || (event !== undefined && (event.isComposing || event.keyCode === 229))
      || (endedAt > 0 && Date.now() - endedAt < CANCEL_GRACE_MS)
      || recentlyComposing()
  }

  function cancel(event: Event, close: () => void): void {
    event.preventDefault()
    if (active()) {
      event.stopPropagation()
      return
    }
    close()
  }

  function onFormKeydown(event: KeyboardEvent): void {
    if (event.key !== "Enter" || !(event.target instanceof HTMLInputElement)) return
    if (active(event)) {
      event.preventDefault()
    }
  }

  return { composing, onCompositionStart, onCompositionEnd, active, cancel, onFormKeydown, recentlyComposing }
}
