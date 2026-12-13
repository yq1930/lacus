<script setup lang="ts">
import { nextTick, onBeforeUnmount, ref, type Component } from "vue"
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
const expanded = ref(false)
const left = ref(0)
const top = ref(0)
const beside = ref(false)
function close(): void { dialog.value?.close(); expanded.value = false }
async function open(from?: MouseEvent | HTMLElement): Promise<void> {
  const element = dialog.value
  if (!element) return
  const below = from instanceof HTMLElement ? from.getBoundingClientRect() : undefined
  const anchor = below ?? trigger.value?.getBoundingClientRect()
  const event = from instanceof MouseEvent ? from : undefined
  const side = props.side === "right" && below !== undefined && below.right + 4 + 208 <= window.innerWidth - 8 ? below : undefined
  beside.value = side !== undefined
  left.value = side ? side.right + 4 : Math.max(8, Math.min(below?.left ?? event?.clientX ?? (anchor?.right ?? 0) - 208, window.innerWidth - 216))
  top.value = side ? side.top : event?.clientY ?? (anchor?.bottom ?? 0) + 4
  element.showModal()
  expanded.value = true
  await nextTick()
  const first = element.querySelector<HTMLButtonElement>("button:not(:disabled)")
  if (side && first) top.value = side.top + side.height / 2 - element.clientTop - first.offsetTop - first.offsetHeight / 2
  // A menu that would run off the bottom opens above its anchor (the composer's), or is pulled up to fit.
  else if (!side && below !== undefined && top.value + element.offsetHeight > window.innerHeight - 8) top.value = below.top - element.offsetHeight - 4
  top.value = Math.max(8, Math.min(top.value, window.innerHeight - element.offsetHeight - 8))
  first?.focus()
}
function key(event: KeyboardEvent): void {
  if (!["ArrowDown", "ArrowUp", "Home", "End"].includes(event.key)) return
  event.preventDefault()
  const items = [...(dialog.value?.querySelectorAll<HTMLButtonElement>("button:not(:disabled)") ?? [])]
  const index = items.findIndex((item) => item === document.activeElement)
  const next = event.key === "Home" ? 0 : event.key === "End" ? items.length - 1 : (index + (event.key === "ArrowDown" ? 1 : -1) + items.length) % items.length
  items[next]?.focus()
}
onBeforeUnmount(close)
defineExpose({ open })
</script>

<template>
  <slot v-if="$slots.trigger" name="trigger" :open="open" :expanded="expanded" />
  <button v-else ref="trigger" type="button" class="ui-icon-button" :class="triggerClass" data-variant="ghost" data-size="sm" :aria-label="label" aria-haspopup="dialog" :aria-expanded="expanded" v-tooltip="label" @click.stop="open()"><component :is="icon ?? MoreHorizontal" aria-hidden="true" /></button>
  <dialog ref="dialog" class="row-action-menu ui-popover" :data-side="beside ? 'right' : undefined" :style="{ left: `${left}px`, top: `${top}px` }" :aria-label="label" @cancel="expanded = false" @close="expanded = false" @keydown="key" @click="($event.target === dialog || ($event.target as HTMLElement).closest('button')) && close()" @contextmenu.prevent.stop="$event.target === dialog && close()">
    <slot />
  </dialog>
</template>

<style scoped>
.row-action-menu { position: fixed; width: 208px; max-width: calc(100vw - 16px); margin: 0; padding: var(--space-1); }
.row-action-menu::backdrop { background: transparent; }
.row-action-menu[data-side="right"] { transform-origin: top left; }
</style>
