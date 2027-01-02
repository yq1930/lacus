<script lang="ts">
import { ref, type Component } from "vue"
import type { NodeRendererProps, ParseOptions } from "markstream-vue"

// Module scope, not per instance: a per-row cache made every row render its plain
// text first and swap in the renderer a tick later, so each session switch kept
// re-measuring the timeline and held the restore cover open.
let renderer: Component | undefined

/** The document theme, shared by every markdown instance, and one observer for all of them. */
const isDark = ref(false)
let themeObserver: MutationObserver | undefined
let themeUsers = 0

function readTheme(): void {
  if (typeof document === "undefined" || document.documentElement == null) return
  const root = document.documentElement
  isDark.value = root.dataset?.theme === "dark"
    || (typeof root.classList?.contains === "function" && root.classList.contains("dark"))
}

function watchTheme(): void {
  themeUsers += 1
  if (themeUsers > 1) return
  readTheme()
  if (typeof document === "undefined" || typeof MutationObserver === "undefined" || document.documentElement == null) return
  themeObserver = new MutationObserver(readTheme)
  themeObserver.observe(document.documentElement, { attributes: true, attributeFilter: ["class", "data-theme"] })
}

function unwatchTheme(): void {
  themeUsers = Math.max(0, themeUsers - 1)
  if (themeUsers > 0) return
  themeObserver?.disconnect()
  themeObserver = undefined
}

/**
 * Text reads as written, as GitHub shows it: the parser's typographer would turn a
 * `(c)` list label into ©, `--force` in prose into –force, and straight quotes curly.
 */
const literal: NonNullable<NodeRendererProps["customMarkdownIt"]> = (md) => md.set({ typographer: false })

/** Stands in for a masked character while the Markdown is parsed, so a mask never reads as emphasis. */
const HIDDEN = "\uE000"

/** Puts `*` back for the stand-in in every string of the parsed nodes. */
function reveal(value: unknown): void {
  if (Array.isArray(value)) {
    value.forEach(reveal)
    return
  }
  if (value === null || typeof value !== "object") return
  const node = value as Record<string, unknown>
  for (const [key, field] of Object.entries(node)) {
    if (typeof field !== "string") reveal(field)
    else if (field.includes(HIDDEN)) node[key] = field.replaceAll(HIDDEN, "*")
  }
}

</script>

<script setup lang="ts">
import { copyText } from "../clipboard"
import { canChooseWorkspace, openWorkspacePath } from "../desktop"
import { type AlertKind, githubAlerts } from "./markdown-alerts"
import { MARKDOWN_COMPONENTS, loadMarkdownRenderer } from "./markdown-renderer"
import { codeWrap } from "./markdown-code"
import { computed, inject, onBeforeUnmount, onMounted, shallowRef } from "vue"
import { useI18n } from "vue-i18n"
import { useAppearanceStore } from "../stores/appearance"
import { useFilesStore } from "../stores/files"
import { usePanesStore } from "../stores/panes"
import { localUrl, usePreviewsStore } from "../stores/previews"
import { isAbsolutePath } from "../stores/sessions"
import { useTerminalsStore } from "../stores/terminals"
import { useToastStore } from "../stores/toast"
import { useSecretMask } from "../secret-mask"
import { LINK_CONTEXT } from "./link-context"
import { markdownLinkLines, markdownLinkPath, markdownLinkTerminal } from "./markdown-links"

const props = defineProps<{
  content: string
  final: boolean
  messageId: string
}>()

const { t, locale } = useI18n()
const appearance = useAppearanceStore()
const toast = useToastStore()
const files = useFilesStore()
const previews = usePreviewsStore()
const panes = usePanesStore()
const terminals = useTerminalsStore()
const link = inject(LINK_CONTEXT, undefined)
/** markstream sizes code from a number, not CSS: the 14px type scale's 13/20 code size, scaled with the appearance font size. */
const codeBlockOptions = computed(() => ({
  fontSize: Math.round(appearance.fontSize * 13 / 14),
  lineHeight: Math.round(appearance.fontSize * 20 / 14),
  overflow: codeWrap.value ? "wrap" as const : "scroll" as const,
}))
const MarkdownRender = shallowRef(renderer)
const mask = useSecretMask()
const PEM_BEGIN_RE = /-----BEGIN [A-Z0-9 ]*PRIVATE KEY-----/g
const PEM_END_RE = /-----END [A-Z0-9 ]*PRIVATE KEY-----/
/** True only when a masked private-key PEM block was opened in `text` and has not yet been closed. */
function hasUnclosedPemBlock(text: string): boolean {
  PEM_BEGIN_RE.lastIndex = 0
  let lastBeginEnd = -1
  let match: RegExpExecArray | null
  while ((match = PEM_BEGIN_RE.exec(text)) !== null) {
    lastBeginEnd = match.index + match[0].length
  }
  if (lastBeginEnd === -1) return false
  return !PEM_END_RE.test(text.slice(lastBeginEnd))
}
/** True when a completed paragraph boundary can safely be masked once without straddling a multi-line secret. */
function safeMaskSplit(prefix: string): boolean {
  return !hasUnclosedPemBlock(prefix)
    && !/\bbearer\s*$/i.test(prefix)
    && !/[:=]\s*["'`]?$/.test(prefix.trimEnd())
}
let maskCache: { fn: (text: string, fill?: string) => string; rawPrefix: string; maskedPrefix: string } | undefined
const masked = computed(() => {
  const fn = mask.value
  const content = props.content
  if (props.final || content.length < 512) {
    maskCache = undefined
    return fn(content, HIDDEN)
  }
  if (maskCache !== undefined && maskCache.fn === fn && content.startsWith(maskCache.rawPrefix)) {
    const tail = content.slice(maskCache.rawPrefix.length)
    const boundary = tail.lastIndexOf("\n\n")
    if (boundary > 0) {
      const committed = tail.slice(0, boundary + 2)
      if (safeMaskSplit(committed)) {
        maskCache = {
          fn,
          rawPrefix: maskCache.rawPrefix + committed,
          maskedPrefix: maskCache.maskedPrefix + fn(committed, HIDDEN),
        }
        return maskCache.maskedPrefix + fn(tail.slice(boundary + 2), HIDDEN)
      }
    }
    return maskCache.maskedPrefix + fn(tail, HIDDEN)
  }
  const boundary = content.lastIndexOf("\n\n")
  if (boundary > 0) {
    const rawPrefix = content.slice(0, boundary + 2)
    if (safeMaskSplit(rawPrefix)) {
      const maskedPrefix = fn(rawPrefix, HIDDEN)
      maskCache = { fn, rawPrefix, maskedPrefix }
      return maskedPrefix + fn(content.slice(boundary + 2), HIDDEN)
    }
  }
  maskCache = undefined
  return fn(content, HIDDEN)
})
const hiding = computed(() => masked.value !== props.content)
/** GitHub's `> [!NOTE]` alerts become admonitions; while a mask is in effect its stand-in goes back to `*`. */
const parseOptions = computed<ParseOptions>(() => {
  const hide = hiding.value
  void locale.value
  const title = (kind: AlertKind) => t(`chat.alert.${kind}`)
  return {
    postTransformNodes(nodes) {
      if (hide) reveal(nodes)
      return githubAlerts(nodes, title)
    },
  }
})

let unmounted = false

onMounted(async () => {
  watchTheme()
  try {
    renderer ??= await loadMarkdownRenderer()
    if (!unmounted) MarkdownRender.value = renderer
  } catch {
    // Keep the plain-text fallback when the async chunk transiently fails to load.
  }
})

onBeforeUnmount(() => {
  unmounted = true
  unwatchTheme()
})

/** An HTML or SVG code block previews in the detail panel, where the Session has one. */
const codeBlockProps = computed(() => link?.value?.filePane === true
  ? { clipboardWriter: copyText, isShowPreview: true, showFontSizeButtons: false, onPreviewCode: previewCode }
  : { clipboardWriter: copyText, isShowPreview: false, showFontSizeButtons: false })

/** markstream's preview button: the block's code runs in the Session's preview pane. */
function previewCode(payload: { node?: { code?: unknown }; artifactType?: unknown }): void {
  const context = link?.value
  const code = payload.node?.code
  if (context === undefined || typeof code !== "string" || code.trim() === "") return
  previews.showArtifact(context.sessionId, { kind: payload.artifactType === "image/svg+xml" ? "svg" : "html", code })
}

/** Shows a `#terminal/ID` link's terminal in the Terminal tab; a closed one leaves the tab as it was, with a note. */
async function showTerminal(sessionId: string, terminalId: string): Promise<void> {
  try {
    await terminals.load(sessionId)
    if (unmounted || link?.value?.sessionId !== sessionId) return
    if (!(terminals.bySession[sessionId] ?? []).some((terminal) => terminal.terminalId === terminalId)) await terminals.reload(sessionId)
  } catch {
    return
  }
  if (unmounted || link?.value?.sessionId !== sessionId) return
  panes.show(sessionId, "terminal")
  if ((terminals.bySession[sessionId] ?? []).some((terminal) => terminal.terminalId === terminalId)) terminals.activate(sessionId, terminalId)
  else toast.push({ tone: "info", title: t("terminal.linkClosed") })
}

/**
 * A workspace path is not a page. A file of the Session's workspace opens in the
 * detail panel's file view, at the line the link names; the desktop app opens
 * any other path, and ⌘-click shows it in Finder; a browser copies it instead of
 * letting the click leave the session. A `#terminal/ID` link shows that terminal
 * in the detail panel's Terminal tab.
 */
async function onLinkClick(event: MouseEvent): Promise<void> {
  const anchor = event.target instanceof Element ? event.target.closest("a[href]") : null
  const href = anchor?.getAttribute("href") ?? ""
  const terminal = anchor === null ? undefined : markdownLinkTerminal(href)
  if (terminal !== undefined) {
    event.preventDefault()
    const context = link?.value
    if (context?.filePane === true && terminals.available) await showTerminal(context.sessionId, terminal)
    return
  }
  // A page on this computer, such as a dev server's, opens in the preview pane.
  const local = /^https?:\/\//i.test(href) ? localUrl(href) : undefined
  if (local !== undefined && link?.value?.filePane === true && !event.metaKey && !event.ctrlKey) {
    event.preventDefault()
    const sessionId = link.value.sessionId
    try {
      await previews.show(sessionId, local)
    } catch (cause) {
      if (!unmounted && link?.value?.sessionId === sessionId) {
        toast.push({ tone: "danger", title: t("chat.openFailed"), description: cause instanceof Error ? cause.message : String(cause) })
      }
    }
    return
  }
  const path = anchor === null ? undefined : markdownLinkPath(href)
  if (path === undefined) return
  event.preventDefault()
  const context = link?.value
  const sessionId = context?.sessionId
  const absolute = /^[/~]/.test(path) || isAbsolutePath(path) ? path : context === undefined ? undefined : `${context.base.replace(/\/+$/, "")}/${path}`
  if (absolute !== undefined && context?.filePane === true && sessionId !== undefined && !event.metaKey && !event.ctrlKey && files.readable(sessionId)) {
    try {
      const opened = await files.open(sessionId, absolute, markdownLinkLines(href))
      if (unmounted || link?.value?.sessionId !== sessionId) return
      if (opened) return
    } catch (cause) {
      if (!unmounted && link?.value?.sessionId === sessionId) {
        toast.push({ tone: "danger", title: t("chat.openFailed"), description: cause instanceof Error ? cause.message : String(cause) })
      }
      return
    }
  }
  if (canChooseWorkspace && absolute !== undefined) {
    try {
      await openWorkspacePath(absolute, event.metaKey)
    } catch (cause) {
      if (!unmounted && (sessionId === undefined || link?.value?.sessionId === sessionId)) {
        toast.push({ tone: "danger", title: t("chat.openFailed"), description: cause instanceof Error ? cause.message : String(cause) })
      }
    }
    return
  }
  try {
    await copyText(path)
    if (!unmounted && (sessionId === undefined || link?.value?.sessionId === sessionId)) {
      toast.push({ tone: "success", title: t("chat.pathCopied"), description: path })
    }
  } catch {
    if (!unmounted && (sessionId === undefined || link?.value?.sessionId === sessionId)) {
      toast.push({ tone: "danger", title: t("chat.copyFailed") })
    }
  }
}
</script>

<template>
  <component
    :is="MarkdownRender"
    v-if="MarkdownRender"
    class="chat-markdown"
    :class="{ dark: isDark }"
    :data-code-wrap="codeWrap ? '' : undefined"
    :content="masked"
    :parse-options="parseOptions"
    :custom-markdown-it="literal"
    :final="final"
    :index-key="messageId"
    :is-dark="isDark"
    :code-block-options="codeBlockOptions"
    :code-block-props="codeBlockProps"
    :custom-id="MARKDOWN_COMPONENTS"
    html-policy="escape"
    mode="chat"
    :node-virtual="false"
    @click="onLinkClick"
  />
  <div v-else class="chat-markdown chat-markdown--pending">{{ masked.replaceAll(HIDDEN, "*") }}</div>
</template>
