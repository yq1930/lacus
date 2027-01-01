<script setup lang="ts">
import { computed, nextTick, onBeforeUnmount, onDeactivated, ref } from "vue"
import { useI18n } from "vue-i18n"
import { ChevronLeft, ChevronRight, X, ZoomIn, ZoomOut } from "lucide-vue-next"

/**
 * Lightbox preview over the page: supports single-image or gallery navigation
 * (← / →), 1:1 native-resolution zoom (Z or click on the image), and Esc /
 * backdrop / button dismissal.
 */
export type ImagePreviewOptions = {
  items?: readonly string[]
  index?: number
}

defineProps<{ label: string; alt?: string }>()
const emit = defineEmits<{ close: [] }>()
const { t } = useI18n()
const dialog = ref<HTMLDialogElement>()
const items = ref<string[]>([])
const currentIndex = ref(0)
const zoomed = ref(false)
const src = computed(() => items.value[currentIndex.value])
const hasGallery = computed(() => items.value.length > 1)
const canPrev = computed(() => currentIndex.value > 0)
const canNext = computed(() => currentIndex.value < items.value.length - 1)
let listening = false

function attachKeyListener(): void {
  if (listening || typeof window === "undefined" || typeof window.addEventListener !== "function") return
  window.addEventListener("keydown", onWindowKeydown, true)
  listening = true
}

function detachKeyListener(): void {
  if (!listening) return
  if (typeof window !== "undefined") window.removeEventListener?.("keydown", onWindowKeydown, true)
  listening = false
}

function open(next: string, options?: ImagePreviewOptions): void {
  const list = options?.items !== undefined && options.items.length > 0 ? [...options.items] : [next]
  const index = options?.index !== undefined && options.index >= 0 && options.index < list.length
    ? options.index
    : list.indexOf(next)
  if (index === -1) {
    items.value = [next]
    currentIndex.value = 0
  } else {
    items.value = list
    currentIndex.value = index
  }
  zoomed.value = false
  attachKeyListener()
  if (dialog.value?.open !== true) dialog.value?.showModal()
}

function close(): void {
  zoomed.value = false
  detachKeyListener()
  dialog.value?.close()
}

function step(delta: -1 | 1): void {
  if (items.value.length <= 1) return
  const next = currentIndex.value + delta
  if (next < 0 || next >= items.value.length) return
  currentIndex.value = next
  zoomed.value = false
  void nextTick(() => {
    const element = dialog.value
    if (element?.open === true && typeof document !== "undefined" && !element.contains(document.activeElement)) {
      element.focus()
    }
  })
}

function toggleZoom(): void {
  zoomed.value = !zoomed.value
}

function onWindowKeydown(event: KeyboardEvent): void {
  if (dialog.value?.open !== true) return
  if (event.isComposing || event.keyCode === 229) return
  if (event.key === "Escape") {
    event.preventDefault()
    event.stopPropagation()
    close()
    return
  }
  if (event.metaKey || event.ctrlKey || event.altKey) return
  if (event.key === "ArrowLeft" && canPrev.value) {
    event.preventDefault()
    event.stopPropagation()
    step(-1)
  } else if (event.key === "ArrowRight" && canNext.value) {
    event.preventDefault()
    event.stopPropagation()
    step(1)
  } else if ((event.key === "z" || event.key === "Z") && !event.repeat) {
    event.preventDefault()
    event.stopPropagation()
    toggleZoom()
  }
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
  zoomed.value = false
  detachKeyListener()
  emit("close")
}

onBeforeUnmount(close)
onDeactivated(close)
defineExpose({ open, close })
</script>

<template>
  <!-- Esc closes the dialog only: it must not reach the page, where it would stop the run. -->
  <dialog ref="dialog" tabindex="-1" class="ui-dialog image-preview" :data-zoomed="zoomed ? '' : undefined" :aria-label="label" @click="onClick" @keydown.esc.stop @close="closed">
    <div class="image-preview-body">
      <div class="image-preview-toolbar">
        <div v-if="hasGallery" class="image-preview-nav" role="group" :aria-label="t('imagePreview.counter', { current: currentIndex + 1, total: items.length })">
          <button type="button" class="ui-icon-button" data-variant="secondary" data-size="sm" :disabled="!canPrev" :aria-label="t('imagePreview.prev')" v-tooltip="t('imagePreview.prev')" @click="step(-1)">
            <ChevronLeft aria-hidden="true" />
          </button>
          <span class="image-preview-counter">{{ currentIndex + 1 }} / {{ items.length }}</span>
          <button type="button" class="ui-icon-button" data-variant="secondary" data-size="sm" :disabled="!canNext" :aria-label="t('imagePreview.next')" v-tooltip="t('imagePreview.next')" @click="step(1)">
            <ChevronRight aria-hidden="true" />
          </button>
        </div>
        <div class="image-preview-actions">
          <button type="button" class="ui-icon-button" data-variant="secondary" data-size="sm" :aria-pressed="zoomed" :aria-label="zoomed ? t('imagePreview.zoomOut') : t('imagePreview.zoomIn')" v-tooltip="zoomed ? t('imagePreview.zoomOut') : t('imagePreview.zoomIn')" @click="toggleZoom">
            <ZoomOut v-if="zoomed" aria-hidden="true" />
            <ZoomIn v-else aria-hidden="true" />
          </button>
          <button type="button" class="ui-icon-button image-preview-close" data-variant="secondary" data-size="sm" :aria-label="t('common.close')" autofocus @click="close">
            <X aria-hidden="true" />
          </button>
        </div>
      </div>
      <div class="image-preview-stage" :data-zoomed="zoomed ? '' : undefined">
        <img v-if="src" :src="src" :alt="alt ?? label" draggable="false" @click="toggleZoom">
      </div>
    </div>
  </dialog>
</template>

<style scoped>
.image-preview { width: fit-content; max-width: calc(100vw - var(--space-8)); padding: var(--space-2); }
.image-preview[data-zoomed] { max-height: calc(100dvh - var(--space-8)); }
.image-preview-body { display: grid; min-width: var(--space-12); justify-items: center; gap: var(--space-2); }
.image-preview-toolbar { display: flex; width: 100%; align-items: center; justify-content: space-between; gap: var(--space-2); }
.image-preview-nav { display: inline-flex; align-items: center; gap: var(--space-1); }
.image-preview-counter { min-width: 36px; text-align: center; color: var(--muted-foreground); font-family: var(--font-mono); font-size: var(--text-xs); font-variant-numeric: tabular-nums; }
.image-preview-actions { display: inline-flex; margin-left: auto; align-items: center; gap: var(--space-1); }
.image-preview-stage { display: grid; max-width: calc(100vw - var(--space-12)); max-height: calc(100dvh - var(--space-12) - var(--control-sm) - var(--space-2)); place-items: center; overflow: hidden; }
.image-preview-stage[data-zoomed] { place-items: start; overflow: auto; }
.image-preview-stage img { display: block; max-width: calc(100vw - var(--space-12)); max-height: calc(100dvh - var(--space-12) - var(--control-sm) - var(--space-2)); object-fit: contain; border-radius: var(--control-xs-radius); cursor: zoom-in; }
.image-preview-stage[data-zoomed] img { max-width: none; max-height: none; width: auto; height: auto; cursor: zoom-out; }
/* A picture stays centered on a compact shell, where other dialogs become bottom sheets. */
@media (max-width: 719.98px) {
  .ui-dialog.image-preview { width: fit-content; max-height: none; margin: auto; padding-bottom: var(--space-2); border-radius: var(--radius-xl); }
}
</style>
