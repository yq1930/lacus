import type { Directive } from "vue"

/**
 * `v-tooltip="text"`, or `{ text, keys }` for a control a shortcut also runs:
 * the control kit's `.ui-tooltip` in place of native `title`; a newline in the
 * text starts a line.
 * Hover shows it after 400ms (immediately while moving between tooltipped controls,
 * within 300ms of the last one closing), keyboard focus immediately; press, Escape, scroll,
 * leaving or moving the pointer elsewhere hides it. One shared element is shown as a
 * manual popover so it sits in the top layer, above modal dialogs, at fixed coordinates
 * next to its target.
 */
const HOVER_DELAY_MS = 400
const WARM_MS = 300
const GAP = 6
const VIEWPORT_MARGIN = 8
const TOOLTIP_ID = "ui-tooltip"

export type TooltipValue = string | { text: string; keys?: string } | undefined

type Target = HTMLElement & { _tooltip?: TooltipValue }

let tooltip: HTMLDivElement | undefined
let active: Target | undefined
let timer: ReturnType<typeof setTimeout> | undefined
/** The target whose hover tooltip is on its way in. */
let pendingTarget: Target | undefined
/** Until this time a hover shows without the delay: the pointer is sweeping a toolbar. */
let warmUntil = 0
/** The element the page returns focus to when the window comes back; that focus is not the user's. */
let focusedAtWindowBlur: Element | null = null
/** Touch browsers emulate mouseenter on tap, and no mouseleave follows to hide it. */
let touchInput = false

function element(): HTMLDivElement {
  if (tooltip !== undefined) return tooltip
  tooltip = document.createElement("div")
  tooltip.id = TOOLTIP_ID
  tooltip.className = "ui-tooltip"
  tooltip.setAttribute("role", "tooltip")
  tooltip.popover = "manual"
  Object.assign(tooltip.style, { position: "fixed", inset: "auto", margin: "0", border: "0", overflow: "visible" })
  document.body.append(tooltip)
  return tooltip
}

function tooltipText(value: TooltipValue): string {
  const text = typeof value === "string" ? value : value?.text
  return typeof text === "string" ? text : ""
}

function addDescribedBy(el: HTMLElement, id: string): void {
  const existing = (el.getAttribute("aria-describedby") ?? "").split(/\s+/).filter(Boolean)
  if (!existing.includes(id)) {
    existing.push(id)
    el.setAttribute("aria-describedby", existing.join(" "))
  }
}

function removeDescribedBy(el: HTMLElement, id: string): void {
  const existing = (el.getAttribute("aria-describedby") ?? "").split(/\s+/).filter(Boolean)
  const next = existing.filter((token) => token !== id)
  if (next.length === existing.length) return
  if (next.length === 0) el.removeAttribute("aria-describedby")
  else el.setAttribute("aria-describedby", next.join(" "))
}

function show(target: Target): void {
  clearTimeout(timer)
  pendingTarget = undefined
  const value = target._tooltip
  const text = tooltipText(value)
  if (!text || !target.isConnected) {
    if (active === target) hide()
    return
  }
  if (active !== undefined && active !== target) {
    removeDescribedBy(active, TOOLTIP_ID)
  }
  const node = element()
  node.textContent = text
  if (text.includes("\n")) node.setAttribute("data-lines", "")
  else node.removeAttribute("data-lines")
  if (typeof value === "object" && value.keys) {
    const keys = document.createElement("kbd")
    keys.className = "ui-kbd"
    keys.textContent = value.keys
    node.append(keys)
  }
  try {
    if (!node.matches(":popover-open")) node.showPopover()
  } catch {
  }
  active = target
  if (target.getAttribute("aria-label") !== text) addDescribedBy(target, TOOLTIP_ID)
  else removeDescribedBy(target, TOOLTIP_ID)
  place(target, node)
}

function place(target: HTMLElement, node: HTMLElement): void {
  const anchor = target.getBoundingClientRect()
  const box = node.getBoundingClientRect()
  const above = anchor.top - GAP - box.height
  const below = anchor.bottom + GAP
  let top: number
  let placedAbove = true
  if (typeof window.innerHeight === "number" && window.innerHeight > 0) {
    const fitsAbove = above >= VIEWPORT_MARGIN
    const fitsBelow = below + box.height <= window.innerHeight - VIEWPORT_MARGIN
    if (fitsAbove) { top = above; placedAbove = true }
    else if (fitsBelow) { top = below; placedAbove = false }
    else {
      const aboveSpace = anchor.top - GAP - VIEWPORT_MARGIN
      const belowSpace = window.innerHeight - VIEWPORT_MARGIN - below
      placedAbove = aboveSpace >= belowSpace
      top = placedAbove ? above : below
    }
    const maxTop = Math.max(VIEWPORT_MARGIN, window.innerHeight - VIEWPORT_MARGIN - box.height)
    top = Math.min(Math.max(top, VIEWPORT_MARGIN), maxTop)
  } else {
    placedAbove = above >= VIEWPORT_MARGIN
    top = placedAbove ? above : below
  }
  const centered = anchor.left + anchor.width / 2 - box.width / 2
  const left = typeof window.innerWidth === "number" && window.innerWidth > 0
    ? Math.max(VIEWPORT_MARGIN, Math.min(centered, Math.max(VIEWPORT_MARGIN, window.innerWidth - VIEWPORT_MARGIN - box.width)))
    : Math.max(VIEWPORT_MARGIN, centered)
  node.setAttribute("data-side", placedAbove ? "top" : "bottom")
  node.style.left = `${Math.round(left)}px`
  node.style.top = `${Math.round(top)}px`
}

export function hideTooltip(): void {
  hide()
}

function hide(): void {
  clearTimeout(timer)
  timer = undefined
  pendingTarget = undefined
  if (active === undefined) return
  removeDescribedBy(active, TOOLTIP_ID)
  active = undefined
  try {
    if (tooltip?.matches(":popover-open")) tooltip.hidePopover()
  } catch {
  }
}

function onEnter(event: Event): void {
  const target = event.currentTarget as Target
  clearTimeout(timer)
  pendingTarget = undefined
  if (touchInput) return
  if (performance.now() < warmUntil) show(target)
  else {
    pendingTarget = target
    timer = setTimeout(() => {
      pendingTarget = undefined
      show(target)
    }, HOVER_DELAY_MS)
  }
}

/** Leaving a shown tooltip keeps the next one warm; press, Escape and scroll dismiss cold. */
function onLeave(): void {
  if (active !== undefined) warmUntil = performance.now() + WARM_MS
  hide()
}

function onFocus(event: FocusEvent): void {
  const target = event.currentTarget as Target
  if (target === focusedAtWindowBlur) {
    focusedAtWindowBlur = null
    return
  }
  if (target.matches(":focus-visible")) show(target)
}

/** A focus-shown tooltip sits away from the pointer, so no mouseleave will close it. */
function onPointerMove(event: PointerEvent): void {
  touchInput = event.pointerType === "touch"
  if (active !== undefined && !(event.target instanceof Node && active.contains(event.target))) hide()
}

function onWindowBlur(): void {
  focusedAtWindowBlur = document.activeElement
  hide()
}

function onKey(event: KeyboardEvent): void {
  if (event.isComposing || event.keyCode === 229) return
  if (event.key === "Escape" || event.metaKey || event.ctrlKey || event.altKey || (active !== undefined && !active.isConnected)) {
    hide()
  }
}

const listeners: [string, EventListener][] = [
  ["mouseenter", onEnter],
  ["mouseleave", onLeave],
  ["focus", onFocus as EventListener],
  ["blur", hide],
  ["pointerdown", hide],
  ["keydown", onKey as EventListener],
]

let globalBound = false
function bindGlobal(): void {
  if (globalBound) return
  globalBound = true
  window.addEventListener("scroll", hide, { capture: true, passive: true })
  window.addEventListener("resize", hide)
  window.addEventListener("keydown", onKey as EventListener)
  window.addEventListener("blur", onWindowBlur)
  document.addEventListener("pointermove", onPointerMove, { passive: true })
  document.addEventListener("pointerdown", (event) => {
    touchInput = event.pointerType === "touch"
    if (pendingTarget !== undefined || (active !== undefined && !(event.target instanceof Node && active.contains(event.target)))) {
      hide()
    }
  }, { capture: true, passive: true })
}

export const vTooltip: Directive<Target, TooltipValue> = {
  mounted(target, binding) {
    target._tooltip = binding.value
    for (const [type, listener] of listeners) target.addEventListener(type, listener)
    bindGlobal()
  },
  updated(target, binding) {
    target._tooltip = binding.value
    const text = tooltipText(binding.value)
    if (text === "") {
      if (pendingTarget === target) {
        clearTimeout(timer)
        timer = undefined
        pendingTarget = undefined
      }
      if (active === target) hide()
      return
    }
    if (active !== target) return
    show(target)
  },
  beforeUnmount(target) {
    if (pendingTarget === target) {
      clearTimeout(timer)
      timer = undefined
      pendingTarget = undefined
    }
    if (active === target) hide()
    for (const [type, listener] of listeners) target.removeEventListener(type, listener)
  },
}

declare module "vue" {
  interface GlobalDirectives {
    vTooltip: typeof vTooltip
  }
}
