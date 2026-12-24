import { computed, defineComponent, h, inject, onBeforeUnmount, ref, watch, withDirectives, type Component, type PropType } from "vue"
import { useI18n } from "vue-i18n"
import { AppWindow, ChevronDown, ChevronUp, Copy, Download, FileText, GitCompareArrows, LoaderCircle, MessageSquarePlus, Search, SquareTerminal, WrapText } from "lucide-vue-next"
import type { CodeBlockNodeProps } from "markstream-vue"
import { copyText } from "../clipboard"
import { useFilesStore } from "../stores/files"
import { usePanesStore } from "../stores/panes"
import { usePreviewsStore } from "../stores/previews"
import { useTerminalsStore } from "../stores/terminals"
import { useToastStore } from "../stores/toast"
import { useUiStore } from "../stores/ui"
import type { Translate } from "../features/session/composer/usage-format"
import { useChatStore } from "../stores/chat"
import CodeCompareDialog from "./CodeCompareDialog.vue"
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
if (typeof window !== "undefined" && typeof window.addEventListener === "function") {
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

const OUTPUT_WRAP_STORAGE_KEY = "lacus-web.output.wrap"

function readStoredOutputWrap(): boolean {
  try {
    if (typeof localStorage === "undefined") return true
    const stored = localStorage.getItem(OUTPUT_WRAP_STORAGE_KEY)
    return stored === null ? true : stored !== "false"
  } catch {
    return true
  }
}

/** Whether tool and shell output soft-wrap; shared by every timeline card and remembered in this browser. */
export const outputWrap = ref(readStoredOutputWrap())
if (typeof window !== "undefined" && typeof window.addEventListener === "function") {
  window.addEventListener("storage", (event) => {
    if (event.key !== OUTPUT_WRAP_STORAGE_KEY) return
    outputWrap.value = event.newValue === null ? true : event.newValue !== "false"
  })
}

export function setOutputWrap(value: boolean): void {
  outputWrap.value = value
  try {
    if (typeof localStorage !== "undefined") localStorage.setItem(OUTPUT_WRAP_STORAGE_KEY, String(value))
  } catch {
    // The choice stays for this page load.
  }
}

export function toggleOutputWrap(): void {
  setOutputWrap(!outputWrap.value)
}

export function isShellLanguage(language: string | undefined): boolean {
  return SHELL_LANGUAGES.has((language ?? "").trim().toLowerCase())
}

const PATH_EXTENSION = /\.(?:[a-z][a-z0-9]{0,9})$/i
const COMMENT_START = /^(?:\/\/|#|--|;|\/\*+|\*|<!--)/

function pathToken(raw: string): string | undefined {
  let token = raw.trim().replace(/^[("'`]+|[)"'`,;]+$/g, "").replace(/^(?:path|file)=/i, "")
  token = token.replace(/:\d+(?::\d+)?$/, "")
  if (token === "" || token.includes("://") || /^[a-z][a-z0-9+.-]*:/i.test(token)) return undefined
  if (token.startsWith("/") || token.startsWith("~/") || token.startsWith("..") || token.startsWith("//")) return undefined
  if (token.startsWith("#") || /[\s\\="'`]/.test(token)) return undefined
  token = token.replace(/^\.\//, "")
  if (token === "") return undefined
  return token.includes("/") || PATH_EXTENSION.test(token) ? token : undefined
}

/** A workspace-relative path named by a code block's info string or first comment line. */
export function codeBlockPath(info: string, code: string): string | undefined {
  for (const raw of info.trim().split(/\s+/)) {
    const token = raw === "" ? undefined : pathToken(raw)
    if (token !== undefined) return token
  }
  const first = code.replace(/\r\n?/g, "\n").split("\n").find((line) => line.trim() !== "")?.trim()
  if (first === undefined || !COMMENT_START.test(first)) return undefined
  const body = first.replace(COMMENT_START, "").replace(/\s*(?:\*\/|-->)\s*$/, "").trim()
  for (const raw of body.split(/\s+/)) {
    const token = raw === "" ? undefined : pathToken(raw)
    if (token !== undefined) return token
  }
  return undefined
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
const AUTO_COLLAPSE_MIN_LINES = 45
/** Blocks the reader expanded by hand stay open across remounts, keyed by language, position and text hash. */
const manuallyExpandedBlocks = new Set<string>()
/** Blocks the reader folded by hand stay folded across remounts. */
const manuallyCollapsedBlocks = new Set<string>()
/** Blocks seen live-streaming: settling them must not auto-collapse and yank the reader's place. */
const MAX_SEEN_STREAMING_BLOCKS = 500
const seenStreamingBlocks = new Set<string>()

function rememberStreamingBlock(key: string): void {
  seenStreamingBlocks.delete(key)
  seenStreamingBlocks.add(key)
  if (seenStreamingBlocks.size > MAX_SEEN_STREAMING_BLOCKS) {
    const oldest = seenStreamingBlocks.values().next().value
    if (oldest !== undefined) seenStreamingBlocks.delete(oldest)
  }
}

function codeBlockKey(code: string, language: string): string {
  let hash = 5381
  for (let index = 0; index < code.length; index++) hash = ((hash << 5) + hash + code.charCodeAt(index)) | 0
  return `${language}:${code.length}:${hash}`
}

type MarkdownTableCell = { raw?: string; children?: readonly unknown[]; align?: string }
type MarkdownTableRow = { cells?: readonly MarkdownTableCell[] }
type MarkdownTableNode = { header?: MarkdownTableRow; rows?: readonly MarkdownTableRow[]; loading?: boolean }
type MarkdownMermaidNode = { code?: string; loading?: boolean }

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
      const chat = useChatStore()
      const panes = usePanesStore()
      const terminals = useTerminalsStore()
      const toast = useToastStore()
      const ui = useUiStore()
      const files = useFilesStore()
      const sending = ref(false)
      const comparing = ref(false)
      const compare = ref<{ snippet: string; localText: string; path: string; language?: string; sessionId: string }>()
      let alive = true
      const info = computed(() => String(props.node.language ?? "").trim())
      const language = computed(() => info.value.toLowerCase().split(/\s+/)[0] ?? "")
      const languageLabel = computed(() => language.value || (props.node.diff === true ? "diff" : "text"))
      const shell = computed(() => isShellLanguage(language.value))
      const filePath = computed(() => props.node.diff === true ? undefined : codeBlockPath(info.value, String(props.node.code ?? "")))
      const canSend = computed(() => shell.value && props.node.diff !== true && link?.value?.filePane === true && terminals.available && shellCommandText(String(props.node.code ?? "")) !== "")
      const canQuote = computed(() => props.node.diff !== true && link?.value?.filePane === true && String(props.node.code ?? "").trim() !== "")
      const canOpenPath = computed(() => {
        const context = link?.value
        return context?.filePane === true && files.readable(context.sessionId)
      })
      const canCompare = computed(() => props.node.diff !== true && filePath.value !== undefined && canOpenPath.value && String(props.node.code ?? "").trim() !== "")
      const lineCount = computed(() => codeLineCount(String(props.node.code ?? "")))
      const streaming = computed(() => typeof props.node.loading === "boolean" ? props.node.loading : props.loading === true)
      const collapsible = computed(() => lineCount.value >= COLLAPSE_MIN_LINES && !streaming.value)
      const blockKey = computed(() => codeBlockKey(String(props.node.code ?? ""), `${String(props.node.language ?? "")}:${props.node.sourceMap?.startLine ?? ""}`))
      const userExpanded = ref(manuallyExpandedBlocks.has(blockKey.value))
      const collapsed = ref(false)
      const autoCollapsed = ref(false)
      let everStreamed = streaming.value
      function markExpanded(): void {
        userExpanded.value = true
        collapsed.value = false
        autoCollapsed.value = false
        manuallyCollapsedBlocks.delete(blockKey.value)
        manuallyExpandedBlocks.add(blockKey.value)
      }
      function toggleCollapsed(): void {
        if (!collapsible.value) return
        if (collapsed.value) {
          markExpanded()
          return
        }
        collapsed.value = true
        autoCollapsed.value = false
        userExpanded.value = false
        manuallyExpandedBlocks.delete(blockKey.value)
        manuallyCollapsedBlocks.add(blockKey.value)
      }
      /** Auto-collapses completed long blocks; never while streaming and never after the reader expanded one. */
      function syncAutoCollapse(): void {
        if (streaming.value) {
          if (autoCollapsed.value) {
            collapsed.value = false
            autoCollapsed.value = false
          }
          return
        }
        if (userExpanded.value) {
          if (autoCollapsed.value) {
            collapsed.value = false
            autoCollapsed.value = false
          }
          return
        }
        if (lineCount.value >= AUTO_COLLAPSE_MIN_LINES && !everStreamed && !seenStreamingBlocks.has(blockKey.value)) {
          collapsed.value = true
          autoCollapsed.value = true
        }
      }
      watch([streaming, lineCount, blockKey], ([isStreaming], [wasStreaming]) => {
        const key = blockKey.value
        if (isStreaming) {
          everStreamed = true
        } else if (wasStreaming === true || everStreamed) {
          // Record only the settled key once streaming finishes so intermediate deltas never grow the set.
          rememberStreamingBlock(key)
        }
        userExpanded.value = manuallyExpandedBlocks.has(key)
        const manualCollapsed = manuallyCollapsedBlocks.has(key)
        if (manualCollapsed && collapsible.value) {
          collapsed.value = true
          autoCollapsed.value = false
          return
        }
        if (manualCollapsed) manuallyCollapsedBlocks.delete(key)
        syncAutoCollapse()
      }, { immediate: true })
      const wrapLabel = computed(() => t("markdown.wrapCode"))
      const collapseLabel = computed(() => t(collapsed.value ? "markdown.expandCode" : "markdown.collapseCode"))
      watch(collapsible, (can) => {
        if (!can) {
          collapsed.value = false
          autoCollapsed.value = false
          manuallyCollapsedBlocks.delete(blockKey.value)
        }
      })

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
      async function openPath(): Promise<void> {
        const context = link?.value
        const path = filePath.value
        if (context === undefined || context.filePane !== true || path === undefined) return
        try {
          const opened = await files.open(context.sessionId, path)
          if (!opened) toast.push({ tone: "danger", title: t("terminal.fileNotInWorkspace"), description: path })
        } catch (cause) {
          toast.push({ tone: "danger", title: t("chat.openFailed"), description: cause instanceof Error ? cause.message : String(cause) })
        }
      }
      async function compareWithLocal(): Promise<void> {
        const context = link?.value
        const path = filePath.value
        if (!canCompare.value || context === undefined || path === undefined || comparing.value) return
        comparing.value = true
        try {
          const view = await chat.readFile(context.sessionId, path)
          if (!alive || link?.value?.sessionId !== context.sessionId || filePath.value !== path) return
          if (view.kind !== "text") {
            toast.push({ tone: "danger", title: t("chat.openFailed"), description: path })
            return
          }
          compare.value = { snippet: String(props.node.code ?? ""), localText: view.text, path, language: language.value || "text", sessionId: context.sessionId }
        } catch (cause) {
          if (alive) toast.push({ tone: "danger", title: t("chat.openFailed"), description: cause instanceof Error ? cause.message : String(cause) })
        } finally {
          comparing.value = false
        }
      }
      onBeforeUnmount(() => { alive = false })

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
        if (canCompare.value) {
          const compareLabel = t("markdown.compareLocal")
          actions.push(withDirectives(h("button", {
            type: "button",
            class: "ui-icon-button lacus-code-action",
            "data-variant": "ghost",
            "data-size": "xs",
            "aria-label": compareLabel,
            "aria-busy": comparing.value ? "true" : undefined,
            disabled: comparing.value,
            onClick: (event: MouseEvent) => {
              event.stopPropagation()
              void compareWithLocal()
            },
          }, [h(comparing.value ? LoaderCircle : GitCompareArrows, { "aria-hidden": "true", ...(comparing.value ? { class: "is-spinning" } : {}) })]), [[vTooltip, compareLabel]]))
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
              toggleCollapsed()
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
        const autoCollapsedNow = collapsedNow && autoCollapsed.value && !streaming.value
        const path = filePath.value
        const openPathLabel = path === undefined ? "" : t("markdown.openFile", { path })
        const shell = h("div", {
          class: "lacus-code-shell",
          "data-collapsed": collapsedNow ? "" : undefined,
          "data-auto-collapsed": autoCollapsedNow ? "" : undefined,
        }, [
          h(nodeComponent, { ...attrs, node: props.node, loading: props.loading, showCollapseButton: false }, {
            "header-left": () => h("div", { class: "lacus-code-header" }, [
              h("span", { class: "lacus-code-lang" }, languageLabel.value),
              ...(meta === "" ? [] : [h("span", { class: "lacus-code-meta" }, meta)]),
              ...(path === undefined ? [] : [canOpenPath.value
                ? h("button", {
                  type: "button",
                  class: "ui-chip lacus-code-path",
                  "data-mono": "",
                  title: openPathLabel,
                  "aria-label": openPathLabel,
                  onClick: (event: MouseEvent) => {
                    if (typeof event?.stopPropagation === "function") event.stopPropagation()
                    void openPath()
                  },
                }, [h(FileText, { "aria-hidden": "true" }), h("span", { class: "lacus-code-path-text" }, path)])
                : h("span", { class: "ui-chip lacus-code-path is-static", "data-mono": "", title: path }, [h(FileText, { "aria-hidden": "true" }), h("span", { class: "lacus-code-path-text" }, path)])]),
              h("div", { class: "lacus-code-actions" }, actions),
            ]),
          }),
          ...(collapsedNow ? [h("button", {
            type: "button",
            class: "lacus-code-expand-bar",
            onClick: (event: MouseEvent) => {
              event.stopPropagation()
              markExpanded()
            },
          }, autoCollapsedNow
            ? t("markdown.showAllLines", { count: lineCount.value })
            : t("markdown.expandRemainingLines", { count: Math.max(0, lineCount.value - COLLAPSED_LINES) }))] : []),
          ...(compare.value === undefined ? [] : [h(CodeCompareDialog, {
            snippet: compare.value.snippet,
            localText: compare.value.localText,
            path: compare.value.path,
            language: compare.value.language,
            sessionId: compare.value.sessionId,
            onClose: () => { compare.value = undefined },
          })]),
        ])
        return shell
      }
    },
  })
}

function plainText(value: unknown): string {
  if (value === null || typeof value !== "object") return ""
  const node = value as Record<string, unknown>
  if (Array.isArray(node.children) && node.children.length > 0) return node.children.map(plainText).join("")
  if (typeof node.content === "string") return node.content
  if (typeof node.text === "string") return node.text
  if (typeof node.raw === "string") return node.raw
  return ""
}

function tableCellText(cell: MarkdownTableCell): string {
  const text = plainText(cell).replace(/\s+/g, " ").trim()
  return text === "" ? String(cell.raw ?? "").trim() : text
}

function tableRows(node: MarkdownTableNode): readonly MarkdownTableRow[] {
  return [node.header ?? {}, ...(node.rows ?? [])]
}

/** A Markdown table as tab-separated text, one line per row, ready to paste into a spreadsheet. */
export function tableTsv(node: MarkdownTableNode): string {
  return tableRows(node).map((row) => (row.cells ?? []).map((cell) => tableCellText(cell).replace(/\t/g, " ").replace(/\r?\n/g, " ")).join("\t")).join("\n")
}

/** A Markdown table written back as Markdown, keeping cell content and column alignment. */
export function tableMarkdown(node: MarkdownTableNode): string {
  const row = (value: MarkdownTableRow): string => `| ${(value.cells ?? []).map((cell) => String(cell.raw ?? tableCellText(cell)).replace(/\|/g, "\\|").replace(/\r?\n/g, " ").trim()).join(" | ")} |`
  const header = node.header ?? {}
  const align = (header.cells ?? []).map((cell) => cell.align === "center" ? ":---:" : cell.align === "right" ? "---:" : cell.align === "left" ? ":---" : "---")
  return [row(header), `| ${align.join(" | ")} |`, ...(node.rows ?? []).map(row)].join("\n")
}

function csvCell(cell: MarkdownTableCell): string {
  const text = tableCellText(cell).replace(/\r?\n/g, " ")
  return /[",\r\n]/.test(text) ? `"${text.replaceAll('"', '""')}"` : text
}

/** A Markdown table as RFC-4180 CSV, header first, without the UTF-8 BOM an exporter adds. */
export function tableCsv(node: MarkdownTableNode): string {
  return tableRows(node).map((row) => (row.cells ?? []).map(csvCell).join(",")).join("\r\n")
}

/** Wraps markstream's TableNode with the Lake Blue utility bar above the table. */
export function createMarkdownTable(tableComponent: Component): Component {
  return defineComponent({
    name: "LacusMarkdownTable",
    inheritAttrs: false,
    props: { node: { type: Object as PropType<MarkdownTableNode>, required: true } },
    setup(props, { attrs, slots }) {
      const { t } = useI18n()
      const toast = useToastStore()
      const rows = computed(() => 1 + (props.node.rows?.length ?? 0))
      const cols = computed(() => props.node.header?.cells?.length ?? 0)
      const bodyRows = computed(() => props.node.rows ?? [])
      const filterActive = computed(() => rows.value >= 6 && props.node.loading !== true)
      const query = ref("")
      const normalizedQuery = computed(() => query.value.trim().toLocaleLowerCase())
      const shownRows = computed(() => {
        const needle = normalizedQuery.value
        if (needle === "") return bodyRows.value
        return bodyRows.value.filter((row) => (row.cells ?? []).some((cell) => tableCellText(cell).toLocaleLowerCase().includes(needle)))
      })
      const renderedNode = computed<MarkdownTableNode>(() => filterActive.value && normalizedQuery.value !== ""
        ? { ...props.node, rows: shownRows.value }
        : props.node)
      const filterEmpty = computed(() => filterActive.value && normalizedQuery.value !== "" && bodyRows.value.length > 0 && shownRows.value.length === 0)
      function exportCsv(): void {
        if (typeof document === "undefined" || typeof URL === "undefined" || typeof URL.createObjectURL !== "function") return
        const csv = `\ufeff${tableCsv(props.node)}\r\n`
        const blob = new Blob([csv], { type: "text/csv;charset=utf-8" })
        const url = URL.createObjectURL(blob)
        try {
          const anchor = document.createElement("a")
          anchor.href = url
          anchor.download = "table.csv"
          anchor.style.display = "none"
          document.body.append(anchor)
          anchor.click()
          anchor.remove()
        } finally {
          URL.revokeObjectURL(url)
        }
      }
      async function copy(text: string): Promise<void> {
        try {
          await copyText(text)
          toast.push({ tone: "success", title: t("markdown.tableCopied") })
        } catch {
          toast.push({ tone: "danger", title: t("chat.copyFailed") })
        }
      }
      return () => {
        const bar = [
          h("span", { class: "ui-badge", "data-size": "sm", "data-tone": "primary", "aria-label": t("markdown.tableSize", { rows: rows.value, cols: cols.value }) }, `${rows.value}×${cols.value}`),
        ]
        if (filterActive.value) {
          bar.push(
            h("label", { class: "ui-field-wrap lacus-table-filter" }, [
              h(Search, { "aria-hidden": "true" }),
              h("input", {
                class: "ui-field",
                "data-size": "xs",
                type: "search",
                value: query.value,
                placeholder: t("markdown.tableFilter"),
                "aria-label": t("markdown.tableFilter"),
                onInput: (event: Event) => { query.value = (event.target as HTMLInputElement).value },
              }),
            ]),
            h("span", {
              class: "ui-badge lacus-table-filter-count",
              "data-size": "sm",
              "data-mono": "",
              "aria-label": t("markdown.tableFilterCount", { matched: shownRows.value.length, total: bodyRows.value.length }),
            }, `${shownRows.value.length} / ${bodyRows.value.length}`),
            h("button", {
              type: "button",
              class: "ui-button",
              "data-variant": "ghost",
              "data-size": "xs",
              "aria-label": t("markdown.exportCsv"),
              onClick: () => exportCsv(),
            }, [h(Download, { "aria-hidden": "true" }), t("markdown.exportCsv")]),
          )
        }
        bar.push(
          h("button", { type: "button", class: "ui-button", "data-variant": "ghost", "data-size": "xs", "aria-label": t("markdown.copyTsv"), onClick: () => void copy(tableTsv(props.node)) }, t("markdown.copyTsv")),
          h("button", { type: "button", class: "ui-button", "data-variant": "ghost", "data-size": "xs", "aria-label": t("markdown.copyMarkdown"), onClick: () => void copy(tableMarkdown(props.node)) }, t("markdown.copyMarkdown")),
        )
        return h("div", {
          class: "lacus-table-shell",
          "data-filtered": filterActive.value && normalizedQuery.value !== "" ? "" : undefined,
        }, [
          h("div", { class: "lacus-table-bar" }, bar),
          ...(filterEmpty.value ? [h("p", { class: "lacus-table-empty", role: "status" }, t("markdown.tableEmpty"))] : []),
          h(tableComponent, { ...attrs, node: renderedNode.value }, slots),
        ])
      }
    },
  })
}

/** Wraps markstream's Mermaid node with top-right preview and copy-source actions. */
export function createMarkdownMermaid(mermaidComponent: Component): Component {
  return defineComponent({
    name: "LacusMarkdownMermaid",
    inheritAttrs: false,
    props: { node: { type: Object as PropType<MarkdownMermaidNode>, required: true } },
    setup(props, { attrs, slots }) {
      const { t } = useI18n()
      const link = inject(LINK_CONTEXT, undefined)
      const previews = usePreviewsStore()
      const toast = useToastStore()
      const root = ref<HTMLElement>()
      const view = ref<"diagram" | "source">("diagram")
      const code = computed(() => String(props.node.code ?? ""))
      function renderedSvg(): string {
        const container = root.value
        if (container === null || container === undefined) return ""
        const svg = container.querySelector?.(".mermaid-preview-area svg") ?? container.querySelector?.("svg")
        if (svg === null || svg === undefined) return ""
        const outer = (svg as { outerHTML?: unknown }).outerHTML
        if (typeof outer === "string" && outer !== "") return outer
        return typeof XMLSerializer === "function" ? new XMLSerializer().serializeToString(svg) : ""
      }
      function openPreview(): void {
        const context = link?.value
        const markup = renderedSvg()
        if (context === undefined || context.filePane !== true || markup === "") return
        previews.showArtifact(context.sessionId, { kind: "svg", code: markup })
      }
      async function copySource(): Promise<void> {
        if (code.value.trim() === "") return
        try {
          await copyText(code.value)
          toast.push({ tone: "success", title: t("markdown.mermaidCopied") })
        } catch {
          toast.push({ tone: "danger", title: t("chat.copyFailed") })
        }
      }
      return () => {
        const actions = [
          h("div", { class: "ui-segmented lacus-mermaid-switch", role: "group", "aria-label": t("markdown.mermaidView") }, [
            h("button", {
              type: "button",
              "aria-pressed": view.value === "diagram" ? "true" : "false",
              onClick: (event: MouseEvent) => {
                if (typeof event?.stopPropagation === "function") event.stopPropagation()
                view.value = "diagram"
              },
            }, t("markdown.mermaidDiagram")),
            h("button", {
              type: "button",
              "aria-pressed": view.value === "source" ? "true" : "false",
              onClick: (event: MouseEvent) => {
                if (typeof event?.stopPropagation === "function") event.stopPropagation()
                view.value = "source"
              },
            }, t("markdown.mermaidSource")),
          ]),
        ]
        if (view.value === "diagram" && link?.value?.filePane === true) {
          actions.push(withDirectives(h("button", {
            type: "button",
            class: "ui-icon-button",
            "data-variant": "ghost",
            "data-size": "xs",
            "aria-label": t("markdown.openPreview"),
            onClick: (event: MouseEvent) => {
              if (typeof event?.stopPropagation === "function") event.stopPropagation()
              openPreview()
            },
          }, [h(AppWindow, { "aria-hidden": "true" })]), [[vTooltip, t("markdown.openPreview")]]))
        }
        actions.push(withDirectives(h("button", {
          type: "button",
          class: "ui-icon-button",
          "data-variant": "ghost",
          "data-size": "xs",
          "aria-label": t("markdown.copyMermaid"),
          disabled: code.value.trim() === "",
          onClick: (event: MouseEvent) => {
            if (typeof event?.stopPropagation === "function") event.stopPropagation()
            void copySource()
          },
        }, [h(Copy, { "aria-hidden": "true" })]), [[vTooltip, t("markdown.copyMermaid")]]))
        return h("div", { ref: root, class: "lacus-mermaid-shell" }, [
          h("div", { class: "lacus-mermaid-actions" }, actions),
          view.value === "source"
            ? h("pre", { class: "lacus-mermaid-source", "data-mono": "", tabindex: "0" }, [h("code", null, code.value)])
            : h(mermaidComponent, { ...attrs, node: props.node }, slots),
        ])
      }
    },
  })
}
