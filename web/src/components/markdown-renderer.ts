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

/**
 * markstream checks a diagram's syntax in a parser worker while it streams, and when the reply
 * completes with no worker set it draws "No worker instance set" where the diagram belongs. This
 * stands in for that worker on the main thread, where markstream's own fallback parses too, with
 * the mermaid already loaded for drawing. It answers `canParse`; it declines `findPrefix`, and
 * markstream falls back to its own guess at the longest drawable prefix.
 */
function inlineMermaidParser(): Worker {
  const parser = {
    onmessage: null as ((event: MessageEvent) => void) | null,
    onerror: null,
    onmessageerror: null,
    postMessage({ id, action, payload }: ParserCall): void {
      void canParse(action, payload)
        .then(
          result => ({ id, ok: true, result }),
          (error: unknown) => ({ id, ok: false, error: error instanceof Error ? error.message : String(error) }),
        )
        .then(data => parser.onmessage?.({ data } as MessageEvent))
    },
    terminate(): void {},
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
