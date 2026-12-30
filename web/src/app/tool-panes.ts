import { onBeforeUnmount, onScopeDispose } from "vue"
import { useI18n } from "vue-i18n"
import { useChatStore } from "../stores/chat"
import { useFilesStore } from "../stores/files"
import { usePanesStore, type DetailView } from "../stores/panes"
import { localUrl, usePreviewsStore } from "../stores/previews"
import { useTerminalsStore } from "../stores/terminals"
import { useToastStore } from "../stores/toast"

/** The panes a `show_pane` call opens that take nothing more, by the view that shows each. */
const PLAIN: Record<string, DetailView> = { plan: "plan", tasks: "tasks", members: "members", git: "git", details: "details" }

function text(input: Record<string, unknown>, key: string): string | undefined {
  const value = input[key]
  return typeof value === "string" && value.trim() !== "" ? value.trim() : undefined
}

function lineNumber(input: Record<string, unknown>, key: string): number | undefined {
  const value = input[key]
  return typeof value === "number" && Number.isSafeInteger(value) && value >= 1 ? value : undefined
}

/**
 * Opens the panes the model asks for with `show_pane` (web workspace §4.21) as
 * its calls complete in a Session this window has open, the way the user's own
 * links open them: a file in the file view at its lines, a terminal in the
 * Terminal tab, a page in the preview. A `browser` call that opens a page shows
 * the model's browser in the preview (§4.23), and a `terminal_run` call shows
 * the terminal it started and drops the one it closed from the tab (§4.4). The
 * keyboard stays where the user left it: the model opening a pane is not the
 * user moving to it, so a terminal it shows never takes the keys the user is
 * typing.
 */
export function useToolPanes(): void {
  const { t } = useI18n()
  const chat = useChatStore()
  const panes = usePanesStore()
  const files = useFilesStore()
  const terminals = useTerminalsStore()
  const previews = usePreviewsStore()
  const toast = useToastStore()
  let disposed = false
  onScopeDispose(() => { disposed = true })

  function isAlive(sessionId: string): boolean {
    if (disposed) return false
    const view = chat.views[sessionId]
    return view !== undefined && view.status !== "closed"
  }

  async function showTerminal(sessionId: string, name: string | undefined, started = false): Promise<void> {
    // A terminal the model just started is listed first: a Terminal tab that shows no terminal opens a shell of its own.
    if (started && terminals.available) await terminals.reload(sessionId).catch(() => undefined)
    if (!isAlive(sessionId)) return
    if (name === undefined || !terminals.available) {
      panes.reveal(sessionId, "terminal")
      return
    }
    await terminals.load(sessionId)
    if (!isAlive(sessionId)) return
    panes.reveal(sessionId, "terminal")
    const open = terminals.bySession[sessionId] ?? []
    // As the tool names one: by its id, else by its title, else by its title in any case.
    const found = open.find((terminal) => terminal.terminalId === name)
      ?? open.find((terminal) => terminal.title === name)
      ?? open.find((terminal) => terminal.title.toLowerCase() === name.toLowerCase())
    if (found !== undefined) terminals.activate(sessionId, found.terminalId)
    else toast.push({ tone: "info", title: t("terminal.linkClosed") })
  }

  async function open(sessionId: string, input: Record<string, unknown>): Promise<void> {
    if (input.closed === "terminal") {
      const id = text(input, "terminal")
      if (id !== undefined) terminals.forget(sessionId, id)
      return
    }
    switch (input.pane) {
      case "changes": {
        const path = text(input, "path")
        if (path === undefined) panes.reveal(sessionId, "changes")
        else panes.revealChange(sessionId, path)
        return
      }
      case "file": {
        const path = text(input, "path")
        if (path === undefined || !files.readable(sessionId)) return
        const line = lineNumber(input, "line")
        const endLine = lineNumber(input, "endLine")
        await files.open(sessionId, path, line === undefined ? undefined : { line, ...(endLine === undefined ? {} : { endLine }) }, false, false)
        return
      }
      case "terminal":
        await showTerminal(sessionId, text(input, "terminal"), input.started === true)
        return
      case "browser":
        previews.showBrowser(sessionId, true)
        return
      case "preview": {
        const url = text(input, "url")
        const page = url === undefined ? undefined : localUrl(url)
        if (page === undefined) {
          if (isAlive(sessionId)) panes.reveal(sessionId, "preview")
        } else {
          await previews.show(sessionId, page, undefined, false, () => isAlive(sessionId))
        }
        return
      }
      default: {
        const view = PLAIN[String(input.pane)]
        if (view !== undefined) panes.reveal(sessionId, view)
      }
    }
  }

  chat.setPaneOpener((sessionId, input) => {
    void open(sessionId, input).catch((cause: unknown) => {
      // A terminal list or a preview that fails leaves its pane as it is, as a link's does.
      if (input.pane === "file") toast.push({ tone: "danger", title: t("chat.openFailed"), description: cause instanceof Error ? cause.message : String(cause) })
    })
  })
  onBeforeUnmount(() => chat.setPaneOpener(undefined))
}
