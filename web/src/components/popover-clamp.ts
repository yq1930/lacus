/** Shifts a popover horizontally so it stays inside the viewport and its nearest clipping ancestor. */
export function clampPopoverX(popover: HTMLElement | undefined, margin = 8): number {
  if (typeof window === "undefined" || popover === undefined || typeof popover.getBoundingClientRect !== "function") return 0
  if (!(typeof window.innerWidth === "number" && window.innerWidth > 0)) return 0
  const style = popover.style as CSSStyleDeclaration | undefined
  const previousTranslate = style?.translate
  if (style) {
    if (previousTranslate) style.translate = ""
  }
  const rect = popover.getBoundingClientRect()
  if (style) {
    if (previousTranslate) style.translate = previousTranslate
  }
  const unscaledWidth = typeof popover.offsetWidth === "number" ? popover.offsetWidth : 0
  let left = rect.left
  let right = rect.right
  if (unscaledWidth > 0 && rect.width > 0 && Math.abs(unscaledWidth - rect.width) > 0.5) {
    const origin = typeof getComputedStyle === "function" ? getComputedStyle(popover).transformOrigin : ""
    const match = /-?\d+(?:\.\d+)?/.exec(origin)
    const parsed = match === null ? Number.NaN : Number(match[0])
    const originX = Math.max(0, Math.min(unscaledWidth, Number.isFinite(parsed) ? parsed : unscaledWidth / 2))
    left = rect.left - (originX / unscaledWidth) * (unscaledWidth - rect.width)
    right = left + unscaledWidth
  }
  let minLeft = margin
  let maxRight = window.innerWidth - margin
  const ancestor = typeof popover.closest === "function"
    ? popover.closest<HTMLElement>(".chat-page, .split-region, .new-session-page")
    : null
  if (ancestor != null && typeof ancestor.getBoundingClientRect === "function") {
    const box = ancestor.getBoundingClientRect()
    minLeft = Math.max(minLeft, box.left + margin)
    maxRight = Math.min(maxRight, box.right - margin)
  }
  if (left < minLeft) return minLeft - left
  if (right > maxRight) return maxRight - right
  return 0
}
