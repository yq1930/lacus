import { ref, watch } from "vue"
import { defineStore } from "pinia"
import { adopt, onStoredElsewhere } from "./storage-sync"

/** How a transcript shows the agent's work: grouped and folded, with its thinking open, or with everything open. */
export type TranscriptView = "normal" | "thinking" | "verbose"
export const TRANSCRIPT_VIEWS: readonly TranscriptView[] = ["normal", "thinking", "verbose"]

const STORAGE_KEY = "lacus-web.preferences.v1"

/** The quick entry shortcut until one is chosen: ⌃⌥L, which macOS and common apps leave free. */
export const QUICK_ENTRY_DEFAULT = "Control+Alt+KeyL"

/** The auto-compaction windows offered for new Sessions, in tokens; 0 follows the model. */
export const AUTO_COMPACT_WINDOWS: readonly number[] = [0, 128_000, 256_000, 512_000]

type Persisted = {
  transcriptView: TranscriptView
  keepAwake: boolean
  autoArchive: boolean
  /** New Sessions compact as if the model's window were this many tokens; 0 leaves the model's own. */
  autoCompactWindow: number
  /** The transcript shows keys, tokens and passwords masked. */
  maskSecrets: boolean
  /** The desktop app shows its menu bar item. */
  menuBar: boolean
  /** The desktop app's global shortcut for the quick entry box, an accelerator; empty for none. */
  quickEntry: string
  openWith?: string
}

function isView(value: unknown): value is TranscriptView {
  return TRANSCRIPT_VIEWS.includes(value as TranscriptView)
}

/** localStorage is outside the app: read it once, keeping only well-formed fields. */
function readPersisted(): Persisted {
  const fallback: Persisted = { transcriptView: "normal", keepAwake: true, autoArchive: false, autoCompactWindow: 0, maskSecrets: true, menuBar: true, quickEntry: QUICK_ENTRY_DEFAULT }
  try {
    const value: unknown = JSON.parse(localStorage.getItem(STORAGE_KEY) ?? "null")
    if (value === null || typeof value !== "object" || Array.isArray(value)) return fallback
    const stored = value as Record<string, unknown>
    return {
      transcriptView: isView(stored.transcriptView) ? stored.transcriptView : fallback.transcriptView,
      keepAwake: typeof stored.keepAwake === "boolean" ? stored.keepAwake : fallback.keepAwake,
      autoArchive: typeof stored.autoArchive === "boolean" ? stored.autoArchive : fallback.autoArchive,
      autoCompactWindow: AUTO_COMPACT_WINDOWS.includes(stored.autoCompactWindow as number) ? stored.autoCompactWindow as number : fallback.autoCompactWindow,
      maskSecrets: typeof stored.maskSecrets === "boolean" ? stored.maskSecrets : fallback.maskSecrets,
      menuBar: typeof stored.menuBar === "boolean" ? stored.menuBar : fallback.menuBar,
      quickEntry: typeof stored.quickEntry === "string" && /^[A-Za-z0-9+]{0,64}$/.test(stored.quickEntry) ? stored.quickEntry : fallback.quickEntry,
      ...(typeof stored.openWith === "string" ? { openWith: stored.openWith } : {}),
    }
  } catch { return fallback }
}

/**
 * Preferences of this browser: the default transcript view (each Session's own
 * is in the panes store), keeping the computer awake, auto-archive, the
 * auto-compaction window of new Sessions, masking secrets in transcripts, the
 * desktop app's menu bar item and quick entry shortcut, and the app folders
 * open in.
 */
export const usePreferencesStore = defineStore("preferences", () => {
  const persisted = readPersisted()
  const transcriptView = ref(persisted.transcriptView)
  const keepAwake = ref(persisted.keepAwake)
  const autoArchive = ref(persisted.autoArchive)
  const autoCompactWindow = ref(persisted.autoCompactWindow)
  const maskSecrets = ref(persisted.maskSecrets)
  const menuBar = ref(persisted.menuBar)
  const quickEntry = ref(persisted.quickEntry)
  const openWith = ref(persisted.openWith)
  watch([transcriptView, keepAwake, autoArchive, autoCompactWindow, maskSecrets, menuBar, quickEntry, openWith], () => {
    try {
      localStorage.setItem(STORAGE_KEY, JSON.stringify({
        transcriptView: transcriptView.value,
        keepAwake: keepAwake.value,
        autoArchive: autoArchive.value,
        autoCompactWindow: autoCompactWindow.value,
        maskSecrets: maskSecrets.value,
        menuBar: menuBar.value,
        quickEntry: quickEntry.value,
        openWith: openWith.value,
      }))
    } catch { /* best effort: full or disabled storage keeps the choice for this page load */ }
  })
  onStoredElsewhere(STORAGE_KEY, () => {
    const stored = readPersisted()
    adopt(transcriptView, stored.transcriptView)
    adopt(keepAwake, stored.keepAwake)
    adopt(autoArchive, stored.autoArchive)
    adopt(autoCompactWindow, stored.autoCompactWindow)
    adopt(maskSecrets, stored.maskSecrets)
    adopt(menuBar, stored.menuBar)
    adopt(quickEntry, stored.quickEntry)
    adopt(openWith, stored.openWith)
  })

  return { transcriptView, keepAwake, autoArchive, autoCompactWindow, maskSecrets, menuBar, quickEntry, openWith }
})
