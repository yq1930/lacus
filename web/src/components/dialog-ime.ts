import { ref } from "vue"

const CANCEL_GRACE_MS = 50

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
  }

  function cancel(event: Event, close: () => void): void {
    event.preventDefault()
    if (composing.value || (endedAt > 0 && Date.now() - endedAt < CANCEL_GRACE_MS)) {
      event.stopPropagation()
      return
    }
    close()
  }

  return { composing, onCompositionStart, onCompositionEnd, cancel }
}
