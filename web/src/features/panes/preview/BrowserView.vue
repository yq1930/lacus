<script setup lang="ts">
import { onActivated, onBeforeUnmount, onDeactivated, onMounted, ref, watch } from "vue"
import { useI18n } from "vue-i18n"
import { Globe, LoaderCircle } from "lucide-vue-next"
import { recentlyComposing } from "../../../components/dialog-ime"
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
const emit = defineEmits<{
  page: [url: string | undefined]
  hud: [state: { width: number; height: number; live: boolean }]
}>()
const { t } = useI18n()
const connection = useConnectionStore()
const toast = useToastStore()
const view = ref<BrowserView>()
const src = ref<string>()
const screen = ref<HTMLImageElement>()
const keys = ref<HTMLTextAreaElement>()
const frameSize = ref({ width: 1280, height: 800 })
const keyboardFocused = ref(false)
const scale = ref<"fit" | "one">("fit")
/** The keys besides text the page takes; Tab stays with the window, so the keyboard can leave. */
const KEYS = new Set(["Enter", "Backspace", "Escape", "Delete", "ArrowLeft", "ArrowUp", "ArrowRight", "ArrowDown", "Home", "End", "PageUp", "PageDown"])
let disposed = false
let seq = 0
/** The service `seq` counts in: a restarted one counts from 0 again. */
let instance: string | undefined
/** The page's viewport in CSS pixels, from the newest frame. */
let viewport = { width: 1280, height: 800 }
let latestFrame: { data: string; width: number; height: number } | undefined
let sends = Promise.resolve()
let failing = false
let wheel = { x: 0, y: 0, deltaX: 0, deltaY: 0 }
let wheelFrame = 0
let stopConnected: (() => void) | undefined
let paused = false
let pumpGeneration = 0
let delayTimer: ReturnType<typeof setTimeout> | undefined
let delayResolve: (() => void) | undefined

function cancelDelay(): void {
  if (delayTimer !== undefined) {
    clearTimeout(delayTimer)
    delayTimer = undefined
  }
  const resolve = delayResolve
  delayResolve = undefined
  resolve?.()
}

function delay(ms: number): Promise<void> {
  cancelDelay()
  return new Promise((resolve) => {
    delayResolve = resolve
    delayTimer = setTimeout(() => {
      delayTimer = undefined
      delayResolve = undefined
      resolve()
    }, ms)
  })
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
      if (!next.open) {
        src.value = undefined
        latestFrame = undefined
      } else if (next.frame !== undefined && next.frame.data.trim() !== "") {
        latestFrame = { data: next.frame.data.trim(), width: next.frame.width, height: next.frame.height }
        src.value = `data:image/jpeg;base64,${latestFrame.data}`
        viewport = { width: next.frame.width, height: next.frame.height }
        frameSize.value = { width: next.frame.width, height: next.frame.height }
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
  sends = sends.then(() => {
    if (disposed || paused) return
    return connection.client.call("browser.input", { sessionId, event }, readAck)
  }).then(() => { failing = false }, (cause: unknown) => {
    if (failing || disposed || paused) return
    failing = true
    toast.push({ tone: "danger", title: t("preview.browserInputFailed"), description: cause instanceof Error ? cause.message : String(cause) })
  })
}

function sendKey(key: string): void {
  if (disposed || paused) return
  send({ kind: "key", key })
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
  if (event.isComposing || event.keyCode === 229 || recentlyComposing() || event.metaKey || event.ctrlKey || event.altKey || !KEYS.has(event.key)) return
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

function isLive(): boolean {
  return !paused && !disposed && view.value?.open === true && src.value !== undefined
}
function captureFrame(): { data: string; mediaType: "image/jpeg"; width: number; height: number } | undefined {
  if (!isLive() || latestFrame === undefined || latestFrame.data.trim() === "") return undefined
  return { ...latestFrame, mediaType: "image/jpeg" }
}
defineExpose({ captureFrame })
function emitHud(): void {
  emit("hud", { width: frameSize.value.width, height: frameSize.value.height, live: isLive() })
}
watch([frameSize, view, src], emitHud, { immediate: true })

onMounted(() => { void pump() })
onDeactivated(() => {
  paused = true
  ++pumpGeneration
  stopConnected?.()
  stopConnected = undefined
  cancelDelay()
  if (wheelFrame !== 0) {
    cancelAnimationFrame(wheelFrame)
    wheelFrame = 0
  }
  wheel = { x: 0, y: 0, deltaX: 0, deltaY: 0 }
  emitHud()
})
onActivated(() => {
  if (!paused) return
  paused = false
  emitHud()
  if (!disposed) void pump()
})
onBeforeUnmount(() => {
  disposed = true
  latestFrame = undefined
  ++pumpGeneration
  stopConnected?.()
  stopConnected = undefined
  cancelDelay()
  cancelAnimationFrame(wheelFrame)
  wheelFrame = 0
  wheel = { x: 0, y: 0, deltaX: 0, deltaY: 0 }
  emit("page", undefined)
  emitHud()
})
</script>

<template>
  <div class="browser-view">
    <div v-if="src" class="browser-stage" :data-scale="scale">
      <img ref="screen" class="browser-screen" :src="src" :alt="t('preview.browserScreen')" draggable="false" @mousedown.prevent="focusKeys" @click="click" @wheel.prevent="scroll">
      <textarea ref="keys" class="browser-keys" :aria-label="t('preview.browserKeys')" autocomplete="off" autocapitalize="off" spellcheck="false" @focus="keyboardFocused = true" @blur="keyboardFocused = false" @keydown="keydown" @input="typed" @compositionend="flush" />
    </div>
    <div v-else-if="view?.open" class="browser-cover" role="status"><LoaderCircle class="is-spinning" aria-hidden="true" />{{ t("preview.browserLoading") }}</div>
    <div v-else-if="view" class="browser-cover">
      <Globe aria-hidden="true" />
      <p>{{ t("preview.browserIdle") }}</p>
      <small>{{ t("preview.browserIdleHint") }}</small>
    </div>
    <div v-else class="browser-cover" role="status"><LoaderCircle class="is-spinning" aria-hidden="true" /></div>
    <div v-if="view?.open" class="browser-hud" :data-keyboard="keyboardFocused ? 'true' : undefined">
      <span class="browser-hud-status" role="status">{{ keyboardFocused ? t("preview.keyboardActive") : t("preview.keyboardInactive") }}</span>
      <span class="browser-hud-keys">
        <button type="button" class="ui-chip browser-hud-key" :aria-label="t('preview.keyEsc')" v-tooltip="t('preview.keyEsc')" @mousedown.prevent @click="sendKey('Escape')">Esc</button>
        <button type="button" class="ui-chip browser-hud-key" :aria-label="t('preview.keyEnter')" v-tooltip="t('preview.keyEnter')" @mousedown.prevent @click="sendKey('Enter')">↵</button>
        <button type="button" class="ui-chip browser-hud-key" :aria-label="t('preview.keyBackspace')" v-tooltip="t('preview.keyBackspace')" @mousedown.prevent @click="sendKey('Backspace')">⌫</button>
      </span>
      <div class="ui-segmented browser-hud-scale" role="group" :aria-label="t('preview.browserScale')">
        <button type="button" :aria-pressed="scale === 'fit'" @mousedown.prevent @click="scale = 'fit'">{{ t("preview.scaleFit") }}</button>
        <button type="button" :aria-pressed="scale === 'one'" @mousedown.prevent @click="scale = 'one'">1:1</button>
      </div>
    </div>
  </div>
</template>

<style scoped>
.browser-view { position: relative; display: flex; min-height: 0; flex: 1; flex-direction: column; background: var(--muted); }
.browser-stage { position: relative; display: grid; min-height: 0; flex: 1; place-items: center; overflow: hidden; padding: var(--space-2); }
.browser-stage:has(.browser-keys:focus) .browser-screen { outline: 2px solid var(--ring); outline-offset: 2px; }
.browser-stage[data-scale="one"] { align-items: start; justify-items: start; overflow: auto; }
.browser-stage[data-scale="one"] .browser-screen { max-width: none; max-height: none; }
.browser-screen { display: block; max-width: 100%; max-height: 100%; border-radius: var(--control-xs-radius); box-shadow: 0 0 0 1px var(--border); background: var(--background); cursor: default; user-select: none; }
.browser-keys { position: absolute; top: 0; left: 0; width: 1px; height: 1px; padding: 0; border: 0; opacity: 0; resize: none; pointer-events: none; }
.browser-cover { display: flex; flex: 1; flex-direction: column; align-items: center; justify-content: center; gap: var(--space-2); padding: var(--space-4); color: var(--muted-foreground); font-size: var(--text-sm); text-align: center; }
.browser-cover > p { margin: 0; color: var(--foreground); }
.browser-cover > small { max-width: 32ch; font-size: var(--text-xs); }
.browser-cover > svg { width: 20px; height: 20px; }
.browser-hud {
  position: absolute; bottom: var(--space-3); left: 50%; z-index: 2;
  display: flex; max-width: calc(100% - var(--space-4)); flex-wrap: wrap; align-items: center; justify-content: center; gap: var(--space-2);
  padding: 6px var(--space-3); border: 1px solid var(--border); border-radius: var(--radius-pill);
  background: var(--card); color: var(--fg-2); box-shadow: var(--shadow-pop);
  font-size: var(--text-xs); transform: translateX(-50%);
  transition: border-color var(--duration-hover) ease, background-color var(--duration-hover) ease, color var(--duration-hover) ease;
}
.browser-hud[data-keyboard="true"] {
  border-color: color-mix(in oklab, var(--primary) 42%, var(--border));
  background: linear-gradient(0deg, var(--primary-soft), var(--primary-soft)), var(--card);
}
.browser-hud-status { padding-inline: var(--space-1); font-weight: var(--weight-medium); white-space: nowrap; }
.browser-hud[data-keyboard="true"] .browser-hud-status { color: var(--primary-ink); }
.browser-hud-keys { display: inline-flex; align-items: center; gap: var(--space-1); }
.browser-hud-key { height: 22px; padding: 0 var(--space-2); font-family: var(--font-mono); font-size: var(--text-2xs); }
.browser-hud-scale { height: var(--control-sm); padding: 2px; border-radius: var(--control-sm-radius); }
.browser-hud-scale > button { height: 22px; padding: 0 var(--space-2); font-size: var(--text-xs); }
.browser-hud-scale > button[aria-pressed="true"] { color: var(--primary-ink); }
</style>
