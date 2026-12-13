import type { ImageBlock } from "./rpc/protocol"

/**
 * The pictures tool results carry, kept apart from the events that bring them,
 * newest first up to a budget of data-URL characters. The client keeps every
 * event it has read, so holding the pictures there would keep each screenshot
 * of every Session opened for as long as the window lives.
 */
const BUDGET = 24 * 1024 * 1024
const kept = new Map<string, string>()
let used = 0

/** cyrb53: the same picture, from the step's completion and from its result, is kept once. */
function digest(text: string): string {
  let h1 = 0xdeadbeef
  let h2 = 0x41c6ce57
  for (let index = 0; index < text.length; index++) {
    const code = text.charCodeAt(index)
    h1 = Math.imul(h1 ^ code, 2654435761)
    h2 = Math.imul(h2 ^ code, 1597334677)
  }
  h1 = Math.imul(h1 ^ (h1 >>> 16), 2246822507) ^ Math.imul(h2 ^ (h2 >>> 13), 3266489909)
  h2 = Math.imul(h2 ^ (h2 >>> 16), 2246822507) ^ Math.imul(h1 ^ (h1 >>> 13), 3266489909)
  return (4294967296 * (2097151 & h2) + (h1 >>> 0)).toString(36)
}

/** Keeps `image` and returns its key for `toolImage`. */
export function keepToolImage(image: ImageBlock): string {
  const url = `data:${image.source.mediaType};base64,${image.source.data}`
  const key = `${url.length.toString(36)}-${digest(image.source.data)}`
  const known = kept.get(key)
  kept.delete(key)
  kept.set(key, known ?? url)
  if (known !== undefined) return key
  used += url.length
  for (const [oldest, value] of kept) {
    if (used <= BUDGET || oldest === key) break
    kept.delete(oldest)
    used -= value.length
  }
  return key
}

/** The picture's data URL, or nothing once newer pictures took its place. */
export function toolImage(key: string): string | undefined {
  return kept.get(key)
}
