/** Readers of the `browser.*` management replies (docs/design/plugins/Browser.md §6). */
import { bool, finite, num, obj, optStr, str } from "./read-core"

/** The newest frame of the model's browser: a JPEG, and the page's viewport in CSS pixels. */
export type BrowserFrame = { data: string; width: number; height: number }

/** The model's browser as `browser.view` answers: `frame` only when it is newer than the change asked after. */
export type BrowserView = { seq: number; open: boolean; url?: string; frame?: BrowserFrame }

export function readBrowserView(value: unknown): BrowserView {
  const at = "browser.view"
  const source = obj(value, at)
  const view: BrowserView = { seq: num(source, "seq", at), open: bool(source, "open", at) }
  const url = optStr(source, "url", at)
  if (url !== undefined) view.url = url
  if (source.frame !== undefined) {
    const frame = obj(source.frame, `${at}.frame`)
    view.frame = { data: str(frame, "data", `${at}.frame`), width: finite(frame, "width", `${at}.frame`), height: finite(frame, "height", `${at}.frame`) }
  }
  return view
}
