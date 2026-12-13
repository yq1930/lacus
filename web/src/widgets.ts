/**
 * Widgets: a reply's fenced code block whose info string is `widget`, drawn as a
 * live picture in place of its code (web-workspace §4.13). The block runs in a
 * frame of `/widget.html`, which the server serves sandboxed and without the
 * network; this module builds the document the frame becomes.
 */
import type { InjectionKey } from "vue"

/** The page a widget's frame loads. */
export const WIDGET_PAGE = "/widget.html"

/** The fence's info string that makes a code block a widget. */
export const WIDGET_LANGUAGE = "widget"

/** A widget asks to put this in the message box, for the user to send. */
export const WIDGET_PROMPT: InjectionKey<(text: string) => void> = Symbol("widget-prompt")

/**
 * The variables a widget colours and sets type with, and the workspace token each
 * one reads: the names the model is told (crates/lacus-app-server/src/widgets.rs),
 * plus `--destructive` for `--danger` and the neutral `--series-0`.
 */
const TOKENS: readonly (readonly [string, string])[] = [
  ["--background", "--background"],
  ["--foreground", "--foreground"],
  ["--card", "--card"],
  ["--muted", "--muted"],
  ["--muted-foreground", "--muted-foreground"],
  ["--border", "--border"],
  ["--primary", "--primary"],
  ["--primary-foreground", "--primary-foreground"],
  ["--accent", "--accent"],
  ["--success", "--success"],
  ["--warning", "--warning"],
  ["--danger", "--danger"],
  ["--destructive", "--danger"],
  ["--info", "--info"],
  ["--font-sans", "--font-sans"],
  ["--font-mono", "--font-mono"],
  ...Array.from({ length: 8 }, (_, index) => [`--series-${index}`, `--series-${index}`] as const),
]

/** The theme a widget is drawn in: its variables as a `:root` rule, and whether it is dark. */
export type WidgetTheme = { css: string; dark: boolean }

/** The workspace's theme now, as a widget takes it. */
export function widgetTheme(root: HTMLElement = document.documentElement): WidgetTheme {
  const style = getComputedStyle(root)
  const dark = root.dataset.theme === "dark" || root.classList.contains("dark")
  const declarations = TOKENS.flatMap(([name, token]) => {
    const value = style.getPropertyValue(token).trim()
    return value === "" || /[<>{};]/.test(value) ? [] : [`${name}:${value}`]
  })
  return { css: `:root{color-scheme:${dark ? "dark" : "light"};${declarations.join(";")}}`, dark }
}

/** A frame is never shorter or taller than these; past the top it scrolls inside. */
export const WIDGET_MIN_HEIGHT = 16
export const WIDGET_MAX_HEIGHT = 2400
/** The height a widget's frame starts at before it reports one. */
export const WIDGET_START_HEIGHT = 160

/** The page's own rules: transparent, the reply's type, nothing wider than the frame. */
const BASE = "html,body{margin:0;padding:0;background:transparent}body{color:var(--foreground);font:14px/1.6 var(--font-sans);overflow-wrap:anywhere;-webkit-font-smoothing:antialiased}svg,canvas,img,video{max-width:100%}"
/**
 * In a reply the frame grows to the page, so the page itself never scrolls:
 * with scroll bars always shown, one appearing would narrow the page, change
 * its height and leave an empty bar behind.
 */
const INLINE = "html{overflow:hidden}"
/** In the preview panel the page has the panel's height, scrolls in it, and keeps off its edges. */
const PANE = "body{padding:16px}"

/**
 * Runs before the widget's own code. It reports the page's height whenever it
 * changes (letting the page scroll once it passes the frame's cap), passes on
 * the first script error (WebKit mutes the details in a frame with no origin
 * of its own, and a muted "Script error." goes on empty), gives the widget
 * `sendPrompt`, and
 * takes the theme again when the workspace's changes. The frame cannot send
 * anything anywhere, so WebRTC, which could, is taken away first.
 */
const BOOT = `(function(){
var host=parent,height=-1,failed=false;
try{Object.defineProperty(window,"RTCPeerConnection",{value:undefined});Object.defineProperty(window,"webkitRTCPeerConnection",{value:undefined})}catch(e){}
function measure(){var root=document.documentElement,next=Math.ceil(root.getBoundingClientRect().height);if(next!==height){height=next;root.style.overflowY=next>${WIDGET_MAX_HEIGHT}?"auto":"";host.postMessage({lacusWidget:"height",height:next},"*")}}
window.sendPrompt=function(text){if(typeof text!=="string"||!text.trim())return;if(navigator.userActivation&&!navigator.userActivation.isActive)return;host.postMessage({lacusWidget:"prompt",text:text.slice(0,4000)},"*")};
addEventListener("error",function(event){if(failed)return;failed=true;var message=String(event.message||"");if(/^Script error\.?$/.test(message))message="";host.postMessage({lacusWidget:"error",message:message.slice(0,300)},"*")});
addEventListener("message",function(event){var data=event.data;if(event.source!==host||!data||data.lacusWidget!=="theme"||typeof data.css!=="string")return;var style=document.getElementById("lacus-widget-theme");if(style)style.textContent=data.css;document.documentElement.setAttribute("data-theme",data.dark?"dark":"light")});
document.addEventListener("DOMContentLoaded",function(){if(typeof ResizeObserver==="function"){var observer=new ResizeObserver(measure);observer.observe(document.documentElement);if(document.body)observer.observe(document.body)}measure()});
addEventListener("load",measure);
})();`

/** The document a widget's frame becomes: the theme, the page's rules and its reporter, then the widget. */
export function widgetDocument(code: string, theme: WidgetTheme, place: "inline" | "pane" = "inline"): string {
  return `<!doctype html><html data-theme="${theme.dark ? "dark" : "light"}"><head><meta charset="utf-8"><style id="lacus-widget-theme">${theme.css}</style><style>${BASE}${place === "pane" ? PANE : INLINE}</style><script>${BOOT}</script></head><body>${code}</body></html>`
}

/** Clicks in a widget put at most one prompt into the message box this often. */
const PROMPT_GAP = 500

/**
 * Checks a frame's `sendPrompt` messages: one counts only while the frame
 * holds the page's focus (the click that sent it moved the focus there), at
 * most once every half second. Gives the text to put into the message box.
 */
export function promptGate(): (frame: HTMLIFrameElement | undefined, text: unknown) => string | undefined {
  let last = -Infinity
  return (frame, text) => {
    const now = Date.now()
    if (typeof text !== "string" || text.trim() === "" || frame === undefined || document.activeElement !== frame || now - last < PROMPT_GAP) return undefined
    last = now
    return text.trim().slice(0, 4000)
  }
}

export function clampHeight(height: number): number {
  return Number.isFinite(height) ? Math.min(WIDGET_MAX_HEIGHT, Math.max(WIDGET_MIN_HEIGHT, Math.ceil(height))) : WIDGET_START_HEIGHT
}

const REMEMBERED = 200
const heights = new Map<string, number>()

/**
 * The height a widget last had. The transcript drops rows scrolled far away and
 * builds them again on the way back; starting a rebuilt frame at its last height
 * keeps the rows below it where they were.
 */
export function rememberedHeight(code: string): number | undefined {
  return heights.get(code)
}

export function rememberHeight(code: string, height: number): void {
  heights.delete(code)
  heights.set(code, height)
  if (heights.size > REMEMBERED) heights.delete(heights.keys().next().value as string)
}
