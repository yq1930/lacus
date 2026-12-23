import { MAIN_BRANCH, type ModelId, type PermissionPreset } from "../../rpc/protocol"
import { useChatStore } from "../../stores/chat"
import { useConnectionStore } from "../../stores/connection"
import { useModelsStore } from "../../stores/models"
import { usePreferencesStore } from "../../stores/preferences"
import { useSessionsStore } from "../../stores/sessions"
import { serverManagesAutoCompact } from "../settings/model-efficiency"

/** A Session to start and the message it starts with. */
export type SessionStart = {
  /** The folder it runs in; empty for a scratch directory of its own. */
  cwd: string
  /** The environment it is listed under; the folder itself when absent. */
  environment?: string
  /** Its model; the folder's default when absent. */
  model?: ModelId
  effort?: string
  preset: PermissionPreset
  /** Starts in plan mode over `preset`. */
  planning?: boolean
  /** A title instead of the one the first message would earn it. */
  title?: string
  text: string
}

/**
 * Starts a Session and sends its first message without opening it, as the
 * new-session page does before it opens one: for the places that start work
 * from elsewhere, a suggested task's card and the quick entry box. Resolves
 * to the Session's id once the message is sent.
 */
export function useStartSession(): (start: SessionStart) => Promise<string> {
  const sessions = useSessionsStore()
  const chat = useChatStore()
  const connection = useConnectionStore()
  const preferences = usePreferencesStore()
  return async (start) => {
    const environment = start.environment ?? start.cwd
    const sessionId = await sessions.create(start.cwd, start.model, start.effort, environment)
      // A model gone since it was chosen: the folder's default instead.
      .catch((cause: unknown) => start.model === undefined ? Promise.reject(cause) : sessions.create(start.cwd, undefined, undefined, environment))
    if (start.title !== undefined) await sessions.rename(sessionId, start.title).catch(() => undefined)
    if (!serverManagesAutoCompact() && preferences.autoCompactWindow > 0) await chat.setAutoCompact(sessionId, preferences.autoCompactWindow).catch(() => undefined)
    // The preset first: plan mode keeps the preset it replaces to restore on approval.
    // Without its mode the Session still runs, in the daemon's default.
    if (connection.supports("session.permission.get") && connection.supports("session.permission.update")) await chat.setPermission(sessionId, start.preset).catch(() => undefined)
    if (start.planning === true) await chat.setPlanning(sessionId, true).catch(() => undefined)
    await chat.submit(sessionId, MAIN_BRANCH, start.text, { images: [], pastes: [], files: [] })
    // The main window lists it running at once, and so does the menu bar's menu it reports to.
    sessions.announce()
    void sessions.refresh()
    return sessionId
  }
}

/** The model a new Session in `cwd` gets: the folder's default, or a usable one in its place. */
export async function folderModel(cwd: string): Promise<ModelId | undefined> {
  const models = useModelsStore()
  const model = await models.defaultFor(cwd)
  return model !== undefined && models.unusable(model) ? await models.fallback(cwd, model) ?? model : model
}
