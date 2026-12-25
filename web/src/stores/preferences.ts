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
export const AUTO_COMPACT_WINDOWS: readonly number[] = [0, 64_000, 100_000, 128_000, 160_000, 200_000, 256_000, 400_000, 512_000]

/** Per-session soft spend budget presets in USD; 0 disables budget alerts. */
export const SESSION_BUDGET_PRESETS: readonly number[] = [0, 1, 2, 5, 10, 25]

type Persisted = {
  transcriptView: TranscriptView
  keepAwake: boolean
  autoArchive: boolean
  /** New Sessions compact as if the model's window were this many tokens; 0 leaves the model's own. */
  autoCompactWindow: number
  /** Per-session soft USD spend alert cap; 0 disables alerts. */
  sessionBudgetUsd: number
  /** The transcript shows keys, tokens and passwords masked. */
  maskSecrets: boolean
  /** The desktop app shows its menu bar item. */
  menuBar: boolean
  /** The desktop app's global shortcut for the quick entry box, an accelerator; empty for none. */
  quickEntry: string
  /** The desktop app shows system notifications. */
  desktopNotify: boolean
  desktopNotifyFinished: boolean
  desktopNotifyApproval: boolean
  desktopNotifyQuestion: boolean
  desktopNotifySound: boolean
  openWith?: string
}

function isView(value: unknown): value is TranscriptView {
  return TRANSCRIPT_VIEWS.includes(value as TranscriptView)
}

/** localStorage is outside the app: read it once, keeping only well-formed fields. */
function readPersisted(): Persisted {
  const fallback: Persisted = { transcriptView: "normal", keepAwake: true, autoArchive: false, autoCompactWindow: 0, sessionBudgetUsd: 0, maskSecrets: true, menuBar: true, quickEntry: QUICK_ENTRY_DEFAULT, desktopNotify: true, desktopNotifyFinished: true, desktopNotifyApproval: true, desktopNotifyQuestion: true, desktopNotifySound: true }
  try {
    const value: unknown = JSON.parse(localStorage.getItem(STORAGE_KEY) ?? "null")
    if (value === null || typeof value !== "object" || Array.isArray(value)) return fallback
    const stored = value as Record<string, unknown>
    const rawBudget = stored.sessionBudgetUsd
    const sessionBudgetUsd = typeof rawBudget === "number" && Number.isFinite(rawBudget) && rawBudget >= 0 && rawBudget <= 1000 ? rawBudget : fallback.sessionBudgetUsd
    return {
      transcriptView: isView(stored.transcriptView) ? stored.transcriptView : fallback.transcriptView,
      keepAwake: typeof stored.keepAwake === "boolean" ? stored.keepAwake : fallback.keepAwake,
      autoArchive: typeof stored.autoArchive === "boolean" ? stored.autoArchive : fallback.autoArchive,
      autoCompactWindow: AUTO_COMPACT_WINDOWS.includes(stored.autoCompactWindow as number) ? stored.autoCompactWindow as number : fallback.autoCompactWindow,
      sessionBudgetUsd,
      maskSecrets: typeof stored.maskSecrets === "boolean" ? stored.maskSecrets : fallback.maskSecrets,
      menuBar: typeof stored.menuBar === "boolean" ? stored.menuBar : fallback.menuBar,
      quickEntry: typeof stored.quickEntry === "string" && /^[A-Za-z0-9+]{0,64}$/.test(stored.quickEntry) ? stored.quickEntry : fallback.quickEntry,
      desktopNotify: typeof stored.desktopNotify === "boolean" ? stored.desktopNotify : fallback.desktopNotify,
      desktopNotifyFinished: typeof stored.desktopNotifyFinished === "boolean" ? stored.desktopNotifyFinished : fallback.desktopNotifyFinished,
      desktopNotifyApproval: typeof stored.desktopNotifyApproval === "boolean" ? stored.desktopNotifyApproval : fallback.desktopNotifyApproval,
      desktopNotifyQuestion: typeof stored.desktopNotifyQuestion === "boolean" ? stored.desktopNotifyQuestion : fallback.desktopNotifyQuestion,
      desktopNotifySound: typeof stored.desktopNotifySound === "boolean" ? stored.desktopNotifySound : fallback.desktopNotifySound,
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
  const sessionBudgetUsd = ref(persisted.sessionBudgetUsd)
  const maskSecrets = ref(persisted.maskSecrets)
  const menuBar = ref(persisted.menuBar)
  const quickEntry = ref(persisted.quickEntry)
  const desktopNotify = ref(persisted.desktopNotify)
  const desktopNotifyFinished = ref(persisted.desktopNotifyFinished)
  const desktopNotifyApproval = ref(persisted.desktopNotifyApproval)
  const desktopNotifyQuestion = ref(persisted.desktopNotifyQuestion)
  const desktopNotifySound = ref(persisted.desktopNotifySound)
  const openWith = ref(persisted.openWith)
  watch([transcriptView, keepAwake, autoArchive, autoCompactWindow, sessionBudgetUsd, maskSecrets, menuBar, quickEntry, desktopNotify, desktopNotifyFinished, desktopNotifyApproval, desktopNotifyQuestion, desktopNotifySound, openWith], () => {
    try {
      localStorage.setItem(STORAGE_KEY, JSON.stringify({
        transcriptView: transcriptView.value,
        keepAwake: keepAwake.value,
        autoArchive: autoArchive.value,
        autoCompactWindow: autoCompactWindow.value,
        sessionBudgetUsd: sessionBudgetUsd.value,
        maskSecrets: maskSecrets.value,
        menuBar: menuBar.value,
        quickEntry: quickEntry.value,
        desktopNotify: desktopNotify.value,
        desktopNotifyFinished: desktopNotifyFinished.value,
        desktopNotifyApproval: desktopNotifyApproval.value,
        desktopNotifyQuestion: desktopNotifyQuestion.value,
        desktopNotifySound: desktopNotifySound.value,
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
    adopt(sessionBudgetUsd, stored.sessionBudgetUsd)
    adopt(maskSecrets, stored.maskSecrets)
    adopt(menuBar, stored.menuBar)
    adopt(quickEntry, stored.quickEntry)
    adopt(desktopNotify, stored.desktopNotify)
    adopt(desktopNotifyFinished, stored.desktopNotifyFinished)
    adopt(desktopNotifyApproval, stored.desktopNotifyApproval)
    adopt(desktopNotifyQuestion, stored.desktopNotifyQuestion)
    adopt(desktopNotifySound, stored.desktopNotifySound)
    adopt(openWith, stored.openWith)
  })

  return { transcriptView, keepAwake, autoArchive, autoCompactWindow, sessionBudgetUsd, maskSecrets, menuBar, quickEntry, desktopNotify, desktopNotifyFinished, desktopNotifyApproval, desktopNotifyQuestion, desktopNotifySound, openWith }
})
