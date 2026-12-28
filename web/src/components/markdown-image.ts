import { markdownLinkPath } from "./markdown-links"

/**
 * Where a Markdown image's address points: a picture written into the address
 * itself, a picture on the web, or a file on this computer (absolute, `~/…`,
 * `file:` or relative to the Markdown's folder).
 */
export type ImageSource =
  | { kind: "inline"; url: string }
  | { kind: "web"; url: string; host: string }
  | { kind: "file"; path: string }
  | { kind: "none" }

const INLINE = /^data:image\/(?:png|jpe?g|gif|webp|avif|bmp|svg\+xml)[;,]/i

export function imageSource(src: string): ImageSource {
  const text = src.trim()
  if (text === "") return { kind: "none" }
  if (INLINE.test(text)) return { kind: "inline", url: text }
  if (/^https?:\/\//i.test(text)) {
    try {
      const url = new URL(text)
      return { kind: "web", url: url.href, host: url.host }
    } catch {
      return { kind: "none" }
    }
  }
  const path = markdownLinkPath(text)
  return path === undefined || path === "" ? { kind: "none" } : { kind: "file", path }
}

/** A Windows drive (`C:\…`, `C:/…`) or UNC (`\\server\share`) path, absolute on its own. */
const WINDOWS_ABSOLUTE = /^(?:[a-z]:[\\/]|\\\\)/i

/** The path a file image names, a relative one against `base`; none without a base to resolve it against. */
export function imagePath(path: string, base: string | undefined): string | undefined {
  if (/^[/~]/.test(path) || WINDOWS_ABSOLUTE.test(path)) return path
  if (base === undefined) return undefined
  return `${base.replace(/\/+$/, "")}/${path.replace(/^(?:\.\/)+/, "")}`
}

/** The last segment of a path, which names the file. */
export function fileName(path: string): string {
  return path.replace(/[\\/]+$/, "").split(/[\\/]/).at(-1) || path
}

/** Why a file image does not show: not found, outside the Session's workspace, not a picture, too large to send, or another failure. */
export type ImageFailure = "missing" | "outside" | "notImage" | "tooLarge" | "failed"

export type LoadedImage = { url: string } | { failure: ImageFailure; message?: string }

/** What the file view holds for a path, as far as a picture needs it. */
export type ImageView =
  | { kind: "image"; mime: string; data: string }
  | { kind: "text"; text: string }
  | { kind: "binary"; size: number }
  | { kind: "directory" }

/** The largest picture the file view sends; a larger one reads as any other binary file. */
const IMAGE_MAX_BYTES = 10 * 1024 * 1024
const PICTURE = /\.(?:png|jpe?g|gif|webp|avif|bmp|ico|tiff?|heic)$/i

/** The picture a file view holds: an image as is, an SVG file's text as an SVG picture. */
export function viewImage(path: string, view: ImageView): LoadedImage {
  if (view.kind === "image") return { url: `data:${view.mime};base64,${view.data}` }
  if (view.kind === "text" && /\.svg$/i.test(path) && /<svg[\s>]/i.test(view.text)) {
    return { url: `data:image/svg+xml;charset=utf-8,${encodeURIComponent(view.text)}` }
  }
  if (view.kind === "binary" && view.size > IMAGE_MAX_BYTES && PICTURE.test(path)) return { failure: "tooLarge" }
  return { failure: "notImage" }
}

/** How long a read picture is reused: long enough for a list that remounts rows while it scrolls, short enough to show a file the agent drew again. */
const KEEP_MS = 30_000
const KEPT = 64
const kept = new Map<string, { at: number; loaded: Promise<LoadedImage> }>()

/** Reads `path` of `sessionId` once per `KEEP_MS`, sharing the read between the images that show it. */
export function loadImage(sessionId: string, path: string, read: () => Promise<LoadedImage>, now = Date.now()): Promise<LoadedImage> {
  const key = `${sessionId}\u0000${path}`
  const entry = kept.get(key)
  if (entry !== undefined && now - entry.at < KEEP_MS) return entry.loaded
  const loaded = read()
  kept.delete(key)
  kept.set(key, { at: now, loaded })
  while (kept.size > KEPT) kept.delete(kept.keys().next().value as string)
  return loaded
}
