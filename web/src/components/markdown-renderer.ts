import { h, type Component, type FunctionalComponent } from "vue"
import type { Mermaid } from "mermaid"
import { CHOICES_LANGUAGE } from "../quick-replies"
import { FINDINGS_LANGUAGE } from "../review-findings"
import { TASK_LANGUAGE } from "../task-cards"
import { WIDGET_LANGUAGE } from "../widgets"
import ChoicesBlock from "./ChoicesBlock.vue"
import FindingsBlock from "./FindingsBlock.vue"
import MarkdownImage from "./MarkdownImage.vue"
import TaskBlock from "./TaskBlock.vue"
import WidgetBlock from "./WidgetBlock.vue"
import { createMarkdownCodeBlock, createMarkdownMermaid, createMarkdownTable } from "./markdown-code"

/** The renderer's `custom-id`: a ```widget block draws as the picture it holds (WidgetBlock), a ```task block as a card (TaskBlock), a ```choices block as quick replies (ChoicesBlock), a ```findings block as review findings (FindingsBlock), and a Markdown image as MarkdownImage. */
export const MARKDOWN_COMPONENTS = "lacus"

let loading: Promise<Component> | undefined

/**
 * markstream-vue, fetched once. Startup calls this to warm the chunk; destructuring only
 * the exports used keeps Rollup tree-shaking the package (a bare `import()` or
 * `module => module.default` kept all of it).
 */
export function loadMarkdownRenderer(): Promise<Component> {
  return loading ??= import("markstream-vue").then(({ default: renderer, setCustomComponents, setMermaidLoader, setMermaidWorker, CodeBlockNode, MermaidBlockNode, TableNode }) => {
    setMermaidLoader(loadMermaid)
    setMermaidWorker(inlineMermaidParser())
    setCustomComponents(MARKDOWN_COMPONENTS, { code_block: createMarkdownCodeBlock(CodeBlockNode), table: createMarkdownTable(TableNode), mermaid: createMarkdownMermaid(MermaidBlockNode), [WIDGET_LANGUAGE]: WidgetBlock, [TASK_LANGUAGE]: TaskBlock, [CHOICES_LANGUAGE]: ChoicesBlock, [FINDINGS_LANGUAGE]: FindingsBlock, image: imageNode(CodeBlockNode) })
    return renderer
  }).catch((error) => {
    loading = undefined
    throw error
  })
}

type ImageNodeProps = { node: { type: string } }

/**
 * A Markdown image draws as MarkdownImage. markstream also looks a code block's
 * language up among these components, so a ```image block reaches this entry
 * too: that one stays a code block.
 */
function imageNode(codeBlock: Component): FunctionalComponent<ImageNodeProps> {
  const draw: FunctionalComponent<ImageNodeProps> = (props, { attrs }) => h(props.node.type === "image" ? MarkdownImage as Component : codeBlock, { ...attrs, node: props.node })
  draw.props = ["node"]
  return draw
}

type ParserCall = { id: string, action: string, payload: { code: string, theme: "light" | "dark" } }

const MERMAID_STREAM_DEBOUNCE_MS = 180
const MERMAID_STREAM_MAX_WAIT_MS = 400
const MERMAID_RECENT_TTL_MS = 3000

/**
 * markstream checks a diagram's syntax in a parser worker while it streams, and when the reply
 * completes with no worker set it draws "No worker instance set" where the diagram belongs. This
 * stands in for that worker on the main thread, where markstream's own fallback parses too, with
 * the mermaid already loaded for drawing. It answers `canParse`; it declines `findPrefix`, and
 * markstream falls back to its own guess at the longest drawable prefix. Rapid streaming updates
 * of the same diagram are coalesced so `mermaid.parse` does not run on every token.
 */
function inlineMermaidParser(): Worker {
  type PendingEntry = { call: ParserCall; timer: ReturnType<typeof setTimeout>; queuedAt: number }
  const pending: PendingEntry[] = []
  const recent: Array<{ code: string; theme: string; at: number }> = []
  const reply = (data: { id: string; ok: true; result: boolean } | { id: string; ok: false; error: string }) => {
    parser.onmessage?.({ data } as MessageEvent)
  }
  const run = (call: ParserCall) => {
    void canParse(call.action, call.payload)
      .then(
        result => ({ id: call.id, ok: true as const, result }),
        (error: unknown) => ({ id: call.id, ok: false as const, error: error instanceof Error ? error.message : String(error) }),
      )
      .then(reply)
  }
  const isStreamingContinuation = (prev: string, next: string): boolean => {
    if (next.startsWith(prev)) return true
    if (prev.length >= 16 && next.startsWith(prev.slice(0, prev.length - 4))) return true
    return false
  }
  const recordRecent = (code: string, theme: string, now: number) => {
    for (let index = recent.length - 1; index >= 0; index -= 1) {
      if (now - recent[index]!.at > MERMAID_RECENT_TTL_MS) recent.splice(index, 1)
    }
    const existing = recent.find((entry) => entry.theme === theme && isStreamingContinuation(entry.code, code))
    if (existing !== undefined) {
      existing.code = code
      existing.at = now
    } else {
      recent.push({ code, theme, at: now })
      if (recent.length > 16) recent.shift()
    }
  }
  const parser = {
    onmessage: null as ((event: MessageEvent) => void) | null,
    onerror: null,
    onmessageerror: null,
    postMessage(call: ParserCall): void {
      if (call.action !== "canParse") {
        run(call)
        return
      }
      const now = Date.now()
      const { code, theme } = call.payload
      const matchIndex = pending.findIndex((entry) => entry.call.payload.theme === theme && isStreamingContinuation(entry.call.payload.code, code))
      if (matchIndex !== -1) {
        const prev = pending[matchIndex]!
        clearTimeout(prev.timer)
        pending.splice(matchIndex, 1)
        reply({ id: prev.call.id, ok: false, error: "superseded" })
        recordRecent(code, theme, now)
        const waited = now - prev.queuedAt
        if (waited >= MERMAID_STREAM_MAX_WAIT_MS) {
          run(call)
          return
        }
        const delay = Math.min(MERMAID_STREAM_DEBOUNCE_MS, MERMAID_STREAM_MAX_WAIT_MS - waited)
        const entry: PendingEntry = {
          call,
          queuedAt: prev.queuedAt,
          timer: setTimeout(() => {
            const idx = pending.indexOf(entry)
            if (idx !== -1) pending.splice(idx, 1)
            run(entry.call)
          }, delay),
        }
        pending.push(entry)
        return
      }
      const continuing = recent.some((entry) => now - entry.at <= MERMAID_RECENT_TTL_MS && entry.theme === theme && isStreamingContinuation(entry.code, code))
      recordRecent(code, theme, now)
      if (!continuing) {
        run(call)
        return
      }
      const entry: PendingEntry = {
        call,
        queuedAt: now,
        timer: setTimeout(() => {
          const idx = pending.indexOf(entry)
          if (idx !== -1) pending.splice(idx, 1)
          run(entry.call)
        }, MERMAID_STREAM_DEBOUNCE_MS),
      }
      pending.push(entry)
    },
    terminate(): void {
      for (const entry of pending.splice(0)) clearTimeout(entry.timer)
      recent.length = 0
    },
  }
  return parser as unknown as Worker
}

async function canParse(action: string, { code, theme }: ParserCall["payload"]): Promise<boolean> {
  if (action !== "canParse") throw new Error(`Unsupported parser action: ${action}`)
  const { default: mermaid } = await import("mermaid")
  const themed = code.trimStart().startsWith("%%{") ? code : `%%{init: {"theme": "${theme === "dark" ? "dark" : "default"}"}}%%\n${code}`
  await mermaid.parse(themed)
  return true
}

/** A design token's value on <html>, as styles/global.css writes it: each one read here is a hex in both themes. */
function token(name: string): string {
  return getComputedStyle(document.documentElement).getPropertyValue(name).trim()
}

/**
 * Mermaid draws in its stock themes, lavender in light and grey in dark. markstream heads each
 * diagram with an init directive naming one of them ("default" or "dark"); that becomes the base
 * theme on our tokens: nodes in the accent tint ringed in lake blue, lines in the muted ink, on
 * the card. A diagram that brings its own directive keeps it.
 */
function onLake(code: string): string {
  return code.replace(/^%%\{init: (\{.*?\})\}%%\n/, (directive, json: string) => {
    let init: { theme?: string }
    try {
      init = JSON.parse(json) as { theme?: string }
    } catch {
      // A directive Mermaid reads but JSON does not (single quotes, say) is the diagram's own.
      return directive
    }
    if (init.theme !== "default" && init.theme !== "dark") return directive
    const ink = token("--foreground")
    const themeVariables = {
      darkMode: init.theme === "dark",
      background: token("--card"),
      primaryColor: token("--accent"), primaryBorderColor: token("--primary"), primaryTextColor: ink,
      secondaryColor: token("--muted"), tertiaryColor: token("--background"),
      lineColor: token("--muted-foreground"), textColor: ink,
      noteBkgColor: token("--muted"), noteBorderColor: token("--primary"), noteTextColor: ink,
    }
    return `%%{init: ${JSON.stringify({ ...init, theme: "base", themeVariables })}}%%\n`
  })
}

async function loadMermaid(): Promise<Mermaid> {
  const { default: mermaid } = await import("mermaid")
  return { ...mermaid, render: (id, code, container) => mermaid.render(id, onLake(code), container) }
}
