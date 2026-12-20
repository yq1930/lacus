<script setup lang="ts">
import { onBeforeUnmount, onDeactivated, ref } from "vue"
import { useI18n } from "vue-i18n"
import { X } from "lucide-vue-next"

/** One picture shown large over the page; Esc, the close button or a click beside it closes it. */
defineProps<{ label: string; alt?: string }>()
const emit = defineEmits<{ close: [] }>()
const { t } = useI18n()
const dialog = ref<HTMLDialogElement>()
const src = ref<string>()

function open(next: string): void {
  src.value = next
  if (dialog.value?.open !== true) dialog.value?.showModal()
}

function close(): void {
  dialog.value?.close()
}

/** A click outside the dialog's box closes it; a click on its padding does not. */
function onClick(event: MouseEvent): void {
  const element = dialog.value
  if (!element || event.target !== element) return
  const box = typeof element.getBoundingClientRect === "function" ? element.getBoundingClientRect() : undefined
  const width = box === undefined ? 0 : (box.width > 0 ? box.width : (typeof box.right === "number" && typeof box.left === "number" ? box.right - box.left : 0))
  const height = box === undefined ? 0 : (box.height > 0 ? box.height : (typeof box.bottom === "number" && typeof box.top === "number" ? box.bottom - box.top : 0))
  if (box !== undefined && width > 0 && height > 0) {
    if (event.clientX < box.left || event.clientX > box.right || event.clientY < box.top || event.clientY > box.bottom) close()
    return
  }
  close()
}

function closed(): void {
  src.value = undefined
  emit("close")
}

onBeforeUnmount(close)
onDeactivated(close)
defineExpose({ open, close })
</script>

<template>
  <!-- Esc closes the dialog only: it must not reach the page, where it would stop the run. -->
  <dialog ref="dialog" class="ui-dialog image-preview" :aria-label="label" @click="onClick" @keydown.esc.stop @close="closed">
    <div class="image-preview-body">
      <button type="button" class="ui-icon-button image-preview-close" data-variant="secondary" data-size="sm" :aria-label="t('common.close')" autofocus @click="close"><X aria-hidden="true" /></button>
      <img v-if="src" :src="src" :alt="alt ?? label" draggable="false">
    </div>
  </dialog>
</template>

<style scoped>
.image-preview { width: fit-content; max-width: calc(100vw - var(--space-8)); padding: var(--space-2); }
.image-preview-body { display: grid; min-width: var(--space-12); justify-items: center; gap: var(--space-2); }
.image-preview-body img { display: block; max-width: calc(100vw - var(--space-12)); max-height: calc(100dvh - var(--space-12) - var(--control-sm) - var(--space-2)); object-fit: contain; border-radius: var(--control-xs-radius); }
.image-preview-close { justify-self: end; }
/* A picture stays centered on a compact shell, where other dialogs become bottom sheets. */
@media (max-width: 719.98px) {
  .ui-dialog.image-preview { width: fit-content; max-height: none; margin: auto; padding-bottom: var(--space-2); border-radius: var(--radius-xl); }
}
</style>
