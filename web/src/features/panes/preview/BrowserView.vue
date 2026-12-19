<script setup lang="ts">
import { onActivated, onBeforeUnmount, onDeactivated, onMounted, ref, watch } from "vue"
import { useI18n } from "vue-i18n"
import { Globe, LoaderCircle } from "lucide-vue-next"
import { ConnectionLost } from "../../../rpc/client"
import { readAck } from "../../../rpc/read"
import { readBrowserView, type BrowserView } from "../../../rpc/browser"
import { useConnectionStore } from "../../../stores/connection"
import { useToastStore } from "../../../stores/toast"

/**
 * The model's browser, live, as Claude Code's browser pane shows it: the
 * newest frame of its page, long-polled with `browser.view`, and the user's
 * clicks, wheel, keys and text passed to the page with `browser.input`, so
 * the user can watch the model and take over, to sign in for one.
 */
const props = defineProps<{ sessionId: string }>()
const emit = defineEmits<{ page: [url: string | undefined] }>()
const { t } = useI18n()
const connection = useConnectionStore()
const toast = useToastStore()
const view = ref<BrowserView>()
const src = ref<string>()
const screen = ref<HTMLImageElement>()
const keys = ref<HTMLTextAreaElement>()
/** The keys besides text the page takes; Tab stays with the window, so the keyboard can leave. */
const KEYS = new Set(["Enter", "Backspace", "Escape", "Delete", "ArrowLeft", "ArrowUp", "ArrowRight", "ArrowDown", "Home", "End", "PageUp", "PageDown"])
let disposed = false
let seq = 0
/** The service `seq` counts in: a restarted one counts from 0 again. */
let instance: string | undefined
/** The page's viewport in CSS pixels, from the newest frame. */
let viewport = { width: 1280, height: 800 }
let sends = Promise.resolve()
let failing = false
let wheel = { x: 0, y: 0, deltaX: 0, deltaY: 0 }
let wheelFrame = 0
let stopConnected: (() => void) | undefined
let paused = false
let pumpGeneration = 0

function delay(ms: number): Promise<void> {
  return new Promise((resolve) => setTimeout(resolve, ms))
}

function connected(): Promise<void> {
  if (connection.phase === "connected") return Promise.resolve()
  stopConnected?.()
  return new Promise((resolve) => {
    let done = false
    let stop: (() => void) | undefined
    const finish = (): void => {
      if (done) return
      done = true
      stop?.()
      if (stopConnected === finish) stopConnected = undefined
      resolve()
    }
    stop = watch(() => connection.phase, (phase) => {
      if (phase === "connected") finish()
    })
    stopConnected = finish
  })
}

async function pump(): Promise<void> {
  const gen = ++pumpGeneration
  const stopped = (): boolean => disposed || paused || gen !== pumpGeneration
  while (!stopped()) {
    if (connection.phase !== "connected") {
      await connected()
      if (stopped()) return
      continue
    }
    if (connection.hello?.instanceId !== instance) {
      instance = connection.hello?.instanceId
      seq = 0
    }
    try {
      if (stopped()) return
      const next = await connection.client.call("browser.view", { sessionId: props.sessionId, after: seq, waitMs: 20_000 }, readBrowserView, 30_000)
      if (stopped()) return
      seq = next.seq
      if (!next.open) src.value = undefined
      else if (next.frame !== undefined) {
        src.value = `data:image/jpeg;base64,${next.frame.data}`
        viewport = { width: next.frame.width, height: next.frame.height }
      }
      view.value = next
      emit("page", next.open ? next.url : undefined)
    } catch (cause) {
      if (stopped()) return
      await delay(cause instanceof ConnectionLost ? 300 : 1000)
      if (stopped()) return
    }
  }
}

/** Sends the user's input in order; one notice for a run of failures. */
function send(event: Record<string, unknown>): void {
  const sessionId = props.sessionId
  sends = sends.then(() => connection.client.call("browser.input", { sessionId, event }, readAck)).then(() => { failing = false }, (cause: unknown) => {
    if (failing || disposed) return
    failing = true
    toast.push({ tone: "danger", title: t("preview.browserInputFailed"), description: cause instanceof Error ? cause.message : String(cause) })
  })
}

/** Where the pointer is on the frame, as fractions of its width and height. */
function point(event: MouseEvent): { x: number; y: number } | undefined {
  const box = screen.value?.getBoundingClientRect()
  if (box === undefined || box.width === 0 || box.height === 0) return undefined
  const fraction = (value: number) => Math.min(1, Math.max(0, value))
  return { x: fraction((event.clientX - box.left) / box.width), y: fraction((event.clientY - box.top) / box.height) }
}

/** The keys go to the page once the user clicks it. */
function focusKeys(): void {
  keys.value?.focus({ preventScroll: true })
}

function click(event: MouseEvent): void {
  const at = point(event)
  if (at !== undefined) send({ kind: "click", ...at, count: Math.min(3, Math.max(1, event.detail || 1)) })
}

/** Wheel turns within a frame go together, scaled to the page's pixels. */
function scroll(event: WheelEvent): void {
  const at = point(event)
  const width = screen.value?.getBoundingClientRect().width ?? 0
  if (at === undefined || width === 0) return
  const unit = event.deltaMode === WheelEvent.DOM_DELTA_LINE ? 16 : event.deltaMode === WheelEvent.DOM_DELTA_PAGE ? viewport.height : 1
  const scale = unit * (event.deltaMode === WheelEvent.DOM_DELTA_PIXEL ? viewport.width / width : 1)
  wheel = { ...at, deltaX: wheel.deltaX + event.deltaX * scale, deltaY: wheel.deltaY + event.deltaY * scale }
  if (wheelFrame !== 0) return
  wheelFrame = requestAnimationFrame(() => {
    wheelFrame = 0
    const { x, y, deltaX, deltaY } = wheel
    wheel = { x: 0, y: 0, deltaX: 0, deltaY: 0 }
    if (deltaX !== 0 || deltaY !== 0) send({ kind: "wheel", x, y, deltaX, deltaY })
  })
}

function keydown(event: KeyboardEvent): void {
  if (event.isComposing || event.keyCode === 229 || event.metaKey || event.ctrlKey || event.altKey || !KEYS.has(event.key)) return
  event.preventDefault()
  send({ kind: "key", key: event.key })
}

/** Typed, pasted or composed text goes to the page as it is committed. */
function flush(): void {
  const area = keys.value
  if (area === undefined || area.value === "") return
  const text = area.value
  area.value = ""
  send({ kind: "text", text })
}

function typed(event: Event): void {
  if (!(event as InputEvent).isComposing) flush()
}

onMounted(() => { void pump() })
onDeactivated(() => {
  paused = true
  ++pumpGeneration
  stopConnected?.()
  stopConnected = undefined
  if (wheelFrame !== 0) {
    cancelAnimationFrame(wheelFrame)
    wheelFrame = 0
  }
})
onActivated(() => {
  if (!paused) return
  paused = false
  if (!disposed) void pump()
})
onBeforeUnmount(() => {
  disposed = true
  ++pumpGeneration
  stopConnected?.()
  stopConnected = undefined
  cancelAnimationFrame(wheelFrame)
  wheelFrame = 0
  emit("page", undefined)
})
</script>

<template>
  <div class="browser-view">
    <div v-if="src" class="browser-stage" @mousedown.prevent="focusKeys">
      <img ref="screen" class="browser-screen" :src="src" :alt="t('preview.browserScreen')" draggable="false" @click="click" @wheel.prevent="scroll">
      <textarea ref="keys" class="browser-keys" :aria-label="t('preview.browserKeys')" autocomplete="off" autocapitalize="off" spellcheck="false" @keydown="keydown" @input="typed" @compositionend="flush" />
    </div>
    <div v-else-if="view?.open" class="browser-cover" role="status"><LoaderCircle class="is-spinning" aria-hidden="true" />{{ t("preview.browserLoading") }}</div>
    <div v-else-if="view" class="browser-cover">
      <Globe aria-hidden="true" />
      <p>{{ t("preview.browserIdle") }}</p>
      <small>{{ t("preview.browserIdleHint") }}</small>
    </div>
    <div v-else class="browser-cover" role="status"><LoaderCircle class="is-spinning" aria-hidden="true" /></div>
  </div>
</template>

<style scoped>
.browser-view { position: relative; display: flex; min-height: 0; flex: 1; flex-direction: column; background: var(--muted); }
.browser-stage { position: relative; display: grid; min-height: 0; flex: 1; place-items: center; overflow: hidden; padding: var(--space-2); }
.browser-stage:has(.browser-keys:focus) .browser-screen { outline: 2px solid var(--ring); outline-offset: 2px; }
.browser-screen { display: block; max-width: 100%; max-height: 100%; border-radius: var(--control-xs-radius); box-shadow: 0 0 0 1px var(--border); background: var(--background); cursor: default; user-select: none; }
.browser-keys { position: absolute; top: 0; left: 0; width: 1px; height: 1px; padding: 0; border: 0; opacity: 0; resize: none; pointer-events: none; }
.browser-cover { display: flex; flex: 1; flex-direction: column; align-items: center; justify-content: center; gap: var(--space-2); padding: var(--space-4); color: var(--muted-foreground); font-size: var(--text-sm); text-align: center; }
.browser-cover > p { margin: 0; color: var(--foreground); }
.browser-cover > small { max-width: 32ch; font-size: var(--text-xs); }
.browser-cover > svg { width: 20px; height: 20px; }
</style>
