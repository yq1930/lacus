import { computed, defineComponent, h, inject, ref, watch, withDirectives, type Component, type PropType } from "vue"
import { useI18n } from "vue-i18n"
import { ChevronDown, ChevronUp, LoaderCircle, MessageSquarePlus, SquareTerminal, WrapText } from "lucide-vue-next"
import type { CodeBlockNodeProps } from "markstream-vue"
import { usePanesStore } from "../stores/panes"
import { useTerminalsStore } from "../stores/terminals"
import { useToastStore } from "../stores/toast"
import { useUiStore } from "../stores/ui"
import type { Translate } from "../features/session/composer/usage-format"
import { LINK_CONTEXT } from "./link-context"
import { vTooltip } from "./tooltip"

const WRAP_STORAGE_KEY = "lacus.markdown.wrap"
const SHELL_LANGUAGES: ReadonlySet<string> = new Set(["bash", "sh", "zsh", "shell", "console"])

function readStoredWrap(): boolean {
  try {
    if (typeof localStorage === "undefined") return false
    const stored = localStorage.getItem(WRAP_STORAGE_KEY)
    return stored === "1" || stored === "true"
  } catch {
    return false
  }
}

/** Whether Markdown code blocks soft-wrap; shared by every reply and remembered in this browser. */
export const codeWrap = ref(readStoredWrap())
if (typeof window !== "undefined") {
  window.addEventListener("storage", (event) => {
    if (event.key !== WRAP_STORAGE_KEY) return
    codeWrap.value = event.newValue === "1" || event.newValue === "true"
  })
}

export function setCodeWrap(value: boolean): void {
  codeWrap.value = value
  try {
    if (typeof localStorage !== "undefined") localStorage.setItem(WRAP_STORAGE_KEY, value ? "1" : "0")
  } catch {
    // The choice stays for this page load.
  }
}

export function toggleCodeWrap(): void {
  setCodeWrap(!codeWrap.value)
}

export function isShellLanguage(language: string | undefined): boolean {
  return SHELL_LANGUAGES.has((language ?? "").trim().toLowerCase())
}

/** A shell block as typed command text: common `$ ` prompts and surrounding blank lines removed. */
export function shellCommandText(code: string): string {
  const lines = code.replace(/\r\n?/g, "\n").split("\n").map((line) => line.replace(/^\s*\$\s+/, ""))
  while (lines.length > 0 && (lines[0] ?? "").trim() === "") lines.shift()
  while (lines.length > 0 && (lines[lines.length - 1] ?? "").trim() === "") lines.pop()
  return lines.join("\n")
}

/** Multiline commands travel as a bracketed paste so they wait for the operator's Enter. */
function terminalInput(command: string): string {
  const normalized = command.replace(/\r\n?/g, "\n").replace(/\x1b\[201~/g, "")
  return normalized.includes("\n") ? `\x1b[200~${normalized}\x1b[201~` : normalized
}

const commandQueues = new Map<string, Promise<unknown>>()

function serializeCommand<T>(sessionId: string, run: () => Promise<T>): Promise<T> {
  const previous = commandQueues.get(sessionId) ?? Promise.resolve()
  const next = previous.catch(() => undefined).then(run)
  commandQueues.set(sessionId, next)
  return next.finally(() => {
    if (commandQueues.get(sessionId) === next) commandQueues.delete(sessionId)
  })
}

/**
 * Sends a command to the Session's active terminal, opening one when none is
 * live, as a bracketed paste so multiline commands wait for Enter. Sends to
 * the same Session are serialized so two callers cannot open two terminals.
 */
export function sendCommandToTerminal(
  sessionId: string,
  base: string,
  command: string,
  deps: {
    panes: ReturnType<typeof usePanesStore>
    terminals: ReturnType<typeof useTerminalsStore>
    toast: ReturnType<typeof useToastStore>
    t: Translate
  },
): Promise<boolean> {
  const { panes, terminals, toast, t } = deps
  return serializeCommand(sessionId, async () => {
    try {
      await terminals.load(sessionId)
      const list = terminals.bySession[sessionId] ?? []
      const active = list.find((terminal) => terminal.terminalId === terminals.active[sessionId])
      if (active === undefined || active.exited) await terminals.open(sessionId, base)
      const target = terminals.active[sessionId]
      if (target === undefined) throw new Error(t("markdown.sendToTerminalFailed"))
      panes.show(sessionId, "terminal")
      await terminals.write(target, terminalInput(command))
      panes.focused = true
      panes.trigger(sessionId, "terminal", "focusTerminal")
      toast.push({ tone: "success", title: t("markdown.sentToTerminal"), description: t("markdown.sentToTerminalHint") })
      return true
    } catch (cause) {
      toast.push({ tone: "danger", title: t("markdown.sendToTerminalFailed"), description: cause instanceof Error ? cause.message : String(cause) })
      return false
    }
  })
}

type MarkdownCodeBlockNode = CodeBlockNodeProps["node"]
const COLLAPSE_MIN_LINES = 25
const COLLAPSED_LINES = 8

function codeLineCount(code: string): number {
  if (code === "") return 0
  const normalized = code.replace(/\r\n?/g, "\n")
  return (normalized.endsWith("\n") ? normalized.slice(0, -1) : normalized).split("\n").length
}

function fencedCode(code: string, language: string): string {
  const lines = code.replace(/\r\n?/g, "\n").split("\n")
  while (lines.length > 0 && lines[0]!.trim() === "") lines.shift()
  while (lines.length > 0 && lines[lines.length - 1]!.trim() === "") lines.pop()
  const body = lines.join("\n")
  const longest = Math.max(2, ...[...body.matchAll(/`+/g)].map((match) => match[0].length))
  const fence = "`".repeat(longest + 1)
  return `${fence}${language || "text"}\n${body}\n${fence}`
}

/** Wraps markstream's CodeBlockNode with Lacus' clean header actions: wrap toggle and shell send-to-terminal. */
export function createMarkdownCodeBlock(nodeComponent: Component): Component {
  return defineComponent({
    name: "LacusMarkdownCodeBlock",
    inheritAttrs: false,
    props: {
      node: { type: Object as PropType<MarkdownCodeBlockNode>, required: true },
      loading: { type: Boolean, default: undefined },
    },
    setup(props, { attrs }) {
      const { t } = useI18n()
      const link = inject(LINK_CONTEXT, undefined)
      const panes = usePanesStore()
      const terminals = useTerminalsStore()
      const toast = useToastStore()
      const ui = useUiStore()
      const sending = ref(false)
      const collapsed = ref(false)
      const language = computed(() => String(props.node.language ?? "").trim().toLowerCase().split(/\s+/)[0] ?? "")
      const languageLabel = computed(() => language.value || (props.node.diff === true ? "diff" : "text"))
      const shell = computed(() => isShellLanguage(language.value))
      const canSend = computed(() => shell.value && props.node.diff !== true && link?.value?.filePane === true && terminals.available && shellCommandText(String(props.node.code ?? "")) !== "")
      const canQuote = computed(() => props.node.diff !== true && link?.value?.filePane === true && String(props.node.code ?? "").trim() !== "")
      const lineCount = computed(() => codeLineCount(String(props.node.code ?? "")))
      const streaming = computed(() => typeof props.node.loading === "boolean" ? props.node.loading : props.loading === true)
      const collapsible = computed(() => lineCount.value >= COLLAPSE_MIN_LINES && !streaming.value)
      const wrapLabel = computed(() => t("markdown.wrapCode"))
      const collapseLabel = computed(() => t(collapsed.value ? "markdown.expandCode" : "markdown.collapseCode"))
      watch(collapsible, (can) => { if (!can) collapsed.value = false })

      async function sendToTerminal(): Promise<void> {
        if (sending.value || !canSend.value) return
        const context = link?.value
        if (context === undefined) return
        const command = shellCommandText(String(props.node.code ?? ""))
        if (command === "") return
        sending.value = true
        try {
          await sendCommandToTerminal(context.sessionId, context.base, command, { panes, terminals, toast, t })
        } finally {
          sending.value = false
        }
      }
      function quoteCode(): void {
        const context = link?.value
        if (!canQuote.value || context?.filePane !== true) return
        ui.requestComposerInsert(context.sessionId, fencedCode(String(props.node.code ?? ""), language.value || "text"))
      }

      return () => {
        const actions = [
          withDirectives(h("button", {
            type: "button",
            class: "ui-icon-button lacus-code-action",
            "data-variant": "ghost",
            "data-size": "xs",
            "aria-pressed": codeWrap.value ? "true" : "false",
            "aria-label": wrapLabel.value,
            onClick: (event: MouseEvent) => {
              event.stopPropagation()
              toggleCodeWrap()
            },
          }, [h(WrapText, { "aria-hidden": "true" })]), [[vTooltip, wrapLabel.value]]),
        ]
        if (canQuote.value) {
          const quoteLabel = t("markdown.quoteCode")
          actions.push(withDirectives(h("button", {
            type: "button",
            class: "ui-icon-button lacus-code-action",
            "data-variant": "ghost",
            "data-size": "xs",
            "aria-label": quoteLabel,
            onClick: (event: MouseEvent) => {
              event.stopPropagation()
              quoteCode()
            },
          }, [h(MessageSquarePlus, { "aria-hidden": "true" })]), [[vTooltip, quoteLabel]]))
        }
        if (collapsible.value) {
          const label = collapseLabel.value
          actions.push(withDirectives(h("button", {
            type: "button",
            class: "ui-icon-button lacus-code-action",
            "data-variant": "ghost",
            "data-size": "xs",
            "aria-pressed": collapsed.value ? "true" : "false",
            "aria-label": label,
            onClick: (event: MouseEvent) => {
              event.stopPropagation()
              collapsed.value = !collapsed.value
            },
          }, [h(collapsed.value ? ChevronDown : ChevronUp, { "aria-hidden": "true" })]), [[vTooltip, label]]))
        }
        if (canSend.value) {
          const sendLabel = t("markdown.sendToTerminal")
          actions.push(withDirectives(h("button", {
            type: "button",
            class: "ui-icon-button lacus-code-action",
            "data-variant": "ghost",
            "data-size": "xs",
            "aria-label": sendLabel,
            "aria-busy": sending.value ? "true" : undefined,
            disabled: sending.value,
            onClick: (event: MouseEvent) => {
              event.stopPropagation()
              void sendToTerminal()
            },
          }, [h(sending.value ? LoaderCircle : SquareTerminal, { "aria-hidden": "true", ...(sending.value ? { class: "is-spinning" } : {}) })]), [[vTooltip, sendLabel]]))
        }
        const meta = lineCount.value >= 2 ? t("markdown.lineCount", { count: lineCount.value }) : ""
        const collapsedNow = collapsible.value && collapsed.value
        const shell = h("div", {
          class: "lacus-code-shell",
          "data-collapsed": collapsedNow ? "" : undefined,
        }, [
          h(nodeComponent, { ...attrs, node: props.node, loading: props.loading, showCollapseButton: false }, {
            "header-left": () => h("div", { class: "lacus-code-header" }, [
              h("span", { class: "lacus-code-lang" }, languageLabel.value),
              ...(meta === "" ? [] : [h("span", { class: "lacus-code-meta" }, meta)]),
              h("div", { class: "lacus-code-actions" }, actions),
            ]),
          }),
          ...(collapsedNow ? [h("button", {
            type: "button",
            class: "lacus-code-expand-bar",
            onClick: (event: MouseEvent) => {
              event.stopPropagation()
              collapsed.value = false
            },
          }, t("markdown.expandRemainingLines", { count: Math.max(0, lineCount.value - COLLAPSED_LINES) }))] : []),
        ])
        return shell
      }
    },
  })
}
