import type { Ref } from "vue"

/**
 * Runs `apply` whenever another page of this browser (a window, the quick
 * entry box, a tab) changes `key`. Each page keeps what it stored in memory
 * and writes all of it back on its next change, which would otherwise undo
 * what the other page changed meanwhile.
 */
export function onStoredElsewhere(key: string, apply: () => void): () => void {
  if (typeof window === "undefined") return () => {}
  const handler = (event: StorageEvent): void => {
    if (event.key === key) apply()
  }
  window.addEventListener("storage", handler)
  return () => window.removeEventListener("storage", handler)
}

/**
 * Sets `target` to `value` unless it already holds the same: setting it
 * anyway would write it back and set the other pages off again.
 */
export function adopt<T>(target: Ref<T>, value: T): void {
  if (JSON.stringify(target.value) !== JSON.stringify(value)) target.value = value
}
