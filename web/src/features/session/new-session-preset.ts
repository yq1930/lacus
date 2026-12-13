import type { PermissionPreset } from "../../rpc/protocol"

/** Where the mode last chosen for a new Session is kept, so the next one starts in it. */
const PRESET_KEY = "lacus.newSession.preset"

/** The mode a new Session starts in: the one last chosen, else "workspace-write". */
export function newSessionPreset(): PermissionPreset {
  try {
    const value = localStorage.getItem(PRESET_KEY)
    // Ask and Read only, which the mode menu no longer offers, fall back to the default.
    if (value === "workspace-write" || value === "auto" || value === "full-access") return value
  } catch {
    // Without storage: the default.
  }
  return "workspace-write"
}

export function rememberNewSessionPreset(preset: PermissionPreset): void {
  try { localStorage.setItem(PRESET_KEY, preset) } catch { /* the choice still applies to this Session */ }
}
