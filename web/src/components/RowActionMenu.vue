<script setup lang="ts">
import { nextTick, onBeforeUnmount, onDeactivated, ref, type Component } from "vue"
import { MoreHorizontal } from "lucide-vue-next"
/**
 * `icon` replaces the trigger's ⋯; `triggerClass` styles the trigger, since the menu has two roots.
 * The `trigger` slot draws a trigger of its own, which opens the menu under itself with `open(element)`;
 * an empty one leaves a menu only a right click opens, at the pointer, with `open(event)`.
 * `side="right"` opens it beside that element instead, its first item level with it, as Claude
 * Code's sidebar More menu, when the window has room there.
 */
const props = defineProps<{ label: string; icon?: Component; triggerClass?: string; side?: "below" | "right" }>()
const trigger = ref<HTMLButtonElement>()
const dialog = ref<HTMLDialogElement>()
const teleportTarget = typeof document !== "undefined" && typeof document.body?.appendChild === "function" ? document.body : undefined
const expanded = ref(false)
const left = ref(0)
const top = ref(0)
const beside = ref(false)
const above = ref(false)
function close(): void {
  if (typeof window !== "undefined") window.removeEventListener?.("resize", close)
  dialog.value?.close()
  expanded.value = false
}
function onClosed(): void {
  if (typeof window !== "undefined") window.removeEventListener?.("resize", close)
  expanded.value = false
}
async function open(from?: MouseEvent | HTMLElement): Promise<void> {
  const element = dialog.value
  if (!element) return
  if (!element.isConnected) return
  const event = typeof MouseEvent !== "undefined" && from instanceof MouseEvent ? from : undefined
  const anchor = event === undefined && from !== undefined && typeof (from as { getBoundingClientRect?: unknown }).getBoundingClientRect === "function"
    ? from as HTMLElement
    : undefined
  const below = anchor?.getBoundingClientRect()
  const origin = below ?? trigger.value?.getBoundingClientRect()
  const viewportWidth = typeof window !== "undefined" && typeof window.innerWidth === "number" ? window.innerWidth : 0
  const viewportHeight = typeof window !== "undefined" && typeof window.innerHeight === "number" ? window.innerHeight : 0
  const side = props.side === "right" && below !== undefined && below.right + 4 + 208 <= viewportWidth - 8 ? below : undefined
  beside.value = side !== undefined
  above.value = false
  const initialLeft = below?.left ?? event?.clientX ?? (origin?.right ?? 0) - 208
  left.value = side ? side.right + 4 : Math.max(8, viewportWidth > 0 ? Math.min(initialLeft, viewportWidth - 216) : initialLeft)
  top.value = side ? side.top : event?.clientY ?? (origin?.bottom ?? 0) + 4
  if (!element.open) element.showModal()
  expanded.value = true
  if (typeof window !== "undefined") window.addEventListener?.("resize", close)
  await nextTick()
  if (!element.open || !expanded.value || !element.isConnected) {
    if (typeof window !== "undefined") window.removeEventListener?.("resize", close)
    return
  }
  const first = typeof element.querySelector === "function" ? element.querySelector<HTMLElement>("button:not(:disabled), a[href]") : undefined
  const width = element.offsetWidth || 208
  const height = element.offsetHeight || 0
  if (side !== undefined) {
    if (first) top.value = side.top + side.height / 2 - (element.clientTop ?? 0) - first.offsetTop - first.offsetHeight / 2
    left.value = Math.max(8, Math.min(side.right + 4, Math.max(8, viewportWidth - width - 8)))
    top.value = Math.max(8, Math.min(top.value, Math.max(8, viewportHeight - height - 8)))
  } else {
    if (event !== undefined) {
      left.value = event.clientX
      top.value = event.clientY
      if (viewportHeight > 0 && top.value + height > viewportHeight - 8) {
        if (event.clientY - height >= 8 || event.clientY - 8 > viewportHeight - 8 - event.clientY) {
          above.value = true
          top.value = event.clientY - height
        }
      }
    } else if (origin !== undefined) {
      if (origin.bottom + 4 + height > viewportHeight - 8 && origin.top - 4 - 8 > viewportHeight - 8 - origin.bottom - 4) {
        above.value = true
        top.value = origin.top - height - 4
      } else {
        top.value = origin.bottom + 4
      }
      left.value = below?.left ?? origin.right - width
    }
    if (viewportWidth > 0) left.value = Math.max(8, Math.min(left.value, Math.max(8, viewportWidth - width - 8)))
    if (viewportHeight > 0) top.value = Math.max(8, Math.min(top.value, Math.max(8, viewportHeight - height - 8)))
  }
  first?.focus()
}
function onDialogClick(event?: MouseEvent): void {
  if (!event) return
  event.stopPropagation?.()
  const element = dialog.value
  if (!element) return
  const target = event.target as (HTMLElement & { closest?: (selector: string) => Element | null }) | null
  if (target !== element) {
    if (controlOf(target) !== null) close()
    else event.preventDefault?.()
    return
  }
  const box = typeof element.getBoundingClientRect === "function" ? element.getBoundingClientRect() : undefined
  if (box !== undefined && box.width > 0 && box.height > 0
    && event.clientX >= box.left && event.clientX <= box.right && event.clientY >= box.top && event.clientY <= box.bottom) {
    event.preventDefault?.()
    return
  }
  event.preventDefault?.()
  close()
}
function controlOf(target: HTMLElement | null): Element | null {
  if (target === null) return null
  if (typeof target.closest === "function") return target.closest("button:not(:disabled), a")
  let node = target as unknown as { tagName?: string; type?: string; disabled?: boolean; props?: Record<string, unknown>; parent?: unknown } | null | undefined
  while (node !== null && node !== undefined) {
    const tag = (node.tagName ?? node.type ?? "").toLowerCase()
    if (tag === "button" || tag === "a") {
      const disabled = node.disabled === true || typeof node.disabled === "string" || node.props?.disabled === true || typeof node.props?.disabled === "string"
      return disabled ? null : node as unknown as Element
    }
    node = node.parent as typeof node
  }
  return null
}
function key(event: KeyboardEvent): void {
  if (event.isComposing || event.keyCode === 229) return
  if (!["ArrowDown", "ArrowUp", "Home", "End"].includes(event.key)) return
  const found = typeof dialog.value?.querySelectorAll === "function" ? dialog.value.querySelectorAll<HTMLElement>("button:not(:disabled), a[href]") : []
  const items = [...found]
  if (items.length === 0) return
  event.preventDefault()
  const focused = typeof document !== "undefined" ? document.activeElement : null
  const index = items.findIndex((item) => item === focused)
  const next = event.key === "Home"
    ? 0
    : event.key === "End"
      ? items.length - 1
      : index === -1
        ? (event.key === "ArrowDown" ? 0 : items.length - 1)
        : (index + (event.key === "ArrowDown" ? 1 : -1) + items.length) % items.length
  items[next]?.focus()
}
onBeforeUnmount(close)
onDeactivated(close)
defineExpose({ open })
</script>

<template>
  <slot v-if="$slots.trigger" name="trigger" :open="open" :expanded="expanded" />
  <button v-else ref="trigger" type="button" class="ui-icon-button" :class="triggerClass" data-variant="ghost" data-size="sm" :aria-label="label" aria-haspopup="dialog" :aria-expanded="expanded" v-tooltip="label" @click.stop="open()"><component :is="icon ?? MoreHorizontal" aria-hidden="true" /></button>
  <Teleport :to="teleportTarget" :disabled="teleportTarget === undefined">
    <dialog ref="dialog" class="row-action-menu ui-popover" data-popover-part :data-side="beside ? 'right' : undefined" :data-placement="above ? 'top' : undefined" :style="{ left: `${left}px`, top: `${top}px` }" :aria-label="label" @cancel="expanded = false" @close="onClosed" @keydown="key" @click="onDialogClick" @contextmenu.prevent.stop="$event.target === dialog && close()">
      <slot />
    </dialog>
  </Teleport>
</template>

<style scoped>
.row-action-menu { position: fixed; width: 208px; max-width: calc(100vw - 16px); max-height: calc(100dvh - 16px); margin: 0; padding: var(--space-1); overflow-y: auto; overscroll-behavior: contain; }
.row-action-menu::backdrop { background: transparent; }
.row-action-menu[data-side="right"] { transform-origin: top left; --popover-enter-x: -5px; --popover-enter-y: 0; }
.row-action-menu[data-placement="top"] { transform-origin: bottom; --popover-enter-y: 4px; }
</style>
