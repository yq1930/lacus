import { ref, watch } from "vue"
import { canChooseWorkspace, setQuickEntryShortcut } from "../desktop"
import { usePreferencesStore } from "../stores/preferences"

/** Registering the shortcut failed: the settings row says so. */
export const quickEntryFailed = ref(false)

/**
 * A shortcut field is recording: the global shortcut is off meanwhile, so
 * pressing it again reaches the field instead of opening the box.
 */
export const recordingShortcut = ref(false)

/**
 * The desktop app's quick entry shortcut follows General settings: the main
 * window sends it on load and whenever it changes.
 */
export function useQuickEntryShortcut(): void {
  if (!canChooseWorkspace) return
  const preferences = usePreferencesStore()
  watch(() => recordingShortcut.value ? "" : preferences.quickEntry, async (shortcut) => {
    try {
      await setQuickEntryShortcut(shortcut)
      // Switched off for recording says nothing about the shortcut chosen.
      if (!recordingShortcut.value) quickEntryFailed.value = false
    } catch {
      quickEntryFailed.value = true
    }
  }, { immediate: true })
}
