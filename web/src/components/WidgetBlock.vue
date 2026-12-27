<script setup lang="ts">
import { computed, inject, nextTick, onActivated, onBeforeUnmount, onDeactivated, onMounted, ref, watch } from "vue"
import { useI18n } from "vue-i18n"
import { Check, Code, Copy, Eye, LoaderCircle, Maximize2, RotateCw, TriangleAlert } from "lucide-vue-next"
import { copyText } from "../clipboard"
import { usePreviewsStore } from "../stores/previews"
import { useToastStore } from "../stores/toast"
import { WIDGET_PAGE, WIDGET_PROMPT, WIDGET_START_HEIGHT, clampHeight, promptGate, rememberHeight, rememberedHeight, widgetDocument, widgetTheme } from "../widgets"
import { LINK_CONTEXT } from "./link-context"

/**
 * A reply's ```widget block, which markstream hands here in place of its code
 * block: while the block streams, a line saying it is being drawn; once whole,
 * the picture, in a frame of the widget page (sandboxed, without the network)
 * as tall as it reports. The page sends nothing but these messages, each
 * checked as coming from this frame: its height, its first script error, and
 * text for the message box, taken only while the frame has the focus, that is
 * right after the user clicked in it.
 */
defineOptions({ inheritAttrs: false })
const props = defineProps<{ node: { code?: string; raw?: string; loading?: boolean }; loading?: boolean }>()

const { t } = useI18n()
const toast = useToastStore()
const previews = usePreviewsStore()
const link = inject(LINK_CONTEXT, undefined)
const prompt = inject(WIDGET_PROMPT, undefined)

const code = computed(() => (props.node.code ?? "").trim())
const streaming = computed(() => props.loading === true || props.node.loading === true)
const lines = computed(() => code.value === "" ? 0 : code.value.split("\n").length)
const frame = ref<HTMLIFrameElement>()
const height = ref(rememberedHeight(code.value) ?? WIDGET_START_HEIGHT)
const showCode = ref(false)
const error = ref<string>()
const copied = ref(false)
/** Each run is a new frame, which asks for the document once. */
const run = ref(0)
let delivered = -1
const allowPrompt = promptGate()
let copiedTimer: ReturnType<typeof setTimeout> | undefined

watch(code, (next, previous) => {
  if (next === previous) return
  height.value = rememberedHeight(next) ?? height.value
  error.value = undefined
  run.value++
})

function onMessage(event: MessageEvent): void {
  const target = frame.value?.contentWindow
  if (target == null || event.source !== target) return
  const data = event.data as { lacusWidget?: unknown; height?: unknown; text?: unknown; message?: unknown } | null
  switch (data?.lacusWidget) {
    case "ready":
      if (delivered === run.value) return
      delivered = run.value
      target.postMessage({ lacusWidget: "show", html: widgetDocument(code.value, widgetTheme()) }, "*")
      return
    case "height":
      if (showCode.value || typeof data.height !== "number" || !Number.isFinite(data.height) || data.height <= 0) return
      height.value = clampHeight(data.height)
      rememberHeight(code.value, height.value)
      return
    case "error":
      if (typeof data.message === "string" && error.value === undefined) error.value = data.message
      return
    case "prompt": {
      const text = allowPrompt(frame.value, data.text)
      if (text !== undefined) prompt?.(text)
    }
  }
}

/** A changed theme reaches a drawn widget without drawing it again. */
const themes = new MutationObserver(() => {
  frame.value?.contentWindow?.postMessage({ lacusWidget: "theme", ...widgetTheme() }, "*")
})

let attached = false
function attach(): void {
  if (attached) return
  attached = true
  window.addEventListener("message", onMessage)
  themes.observe(document.documentElement, { attributes: true, attributeFilter: ["class", "data-theme"] })
}
function detach(): void {
  if (!attached) return
  attached = false
  window.removeEventListener("message", onMessage)
  themes.disconnect()
}
function requestHandshake(): void {
  if (delivered === run.value) return
  frame.value?.contentWindow?.postMessage({ lacusWidget: "ping" }, "*")
}
onMounted(() => {
  attach()
  void nextTick(requestHandshake)
})
onActivated(() => {
  attach()
  void nextTick(requestHandshake)
})
onDeactivated(() => {
  detach()
  delivered = -1
  clearCopyTimer()
})
onBeforeUnmount(() => {
  detach()
  clearCopyTimer()
})

function clearCopyTimer(): void {
  clearTimeout(copiedTimer)
  copiedTimer = undefined
  copied.value = false
}

async function copy(): Promise<void> {
  try {
    await copyText(code.value)
    copied.value = true
    clearTimeout(copiedTimer)
    copiedTimer = setTimeout(() => { copied.value = false }, 1500)
    toast.push({ tone: "success", title: t("preview.codeCopied") })
  } catch {
    toast.push({ tone: "danger", title: t("chat.copyFailed") })
  }
}

function reload(): void {
  error.value = undefined
  delivered = -1
  run.value++
}

/** Where the Session has a detail panel: the widget runs larger in its preview pane. */
const openable = computed(() => link?.value?.filePane === true)
function open(): void {
  const context = link?.value
  if (context !== undefined) previews.showArtifact(context.sessionId, { kind: "widget", code: code.value })
}
</script>

<template>
  <div v-if="streaming" class="widget-pending" role="status">
    <LoaderCircle class="is-spinning" aria-hidden="true" />
    <span>{{ t("widget.drawing") }}</span>
    <span v-if="lines > 0" class="widget-pending-lines">{{ t("widget.lines", { count: lines }, lines) }}</span>
  </div>
  <figure v-else class="widget-block" :aria-label="t('widget.frame')">
    <div class="widget-actions">
      <button type="button" class="ui-icon-button" data-variant="ghost" data-size="sm" :aria-pressed="showCode" :aria-label="t(showCode ? 'widget.showVisual' : 'widget.showCode')" v-tooltip="t(showCode ? 'widget.showVisual' : 'widget.showCode')" @click="showCode = !showCode">
        <Eye v-if="showCode" aria-hidden="true" />
        <Code v-else aria-hidden="true" />
      </button>
      <button type="button" class="ui-icon-button" data-variant="ghost" data-size="sm" :aria-label="t('preview.reload')" v-tooltip="t('preview.reload')" @click="reload">
        <RotateCw aria-hidden="true" />
      </button>
      <button type="button" class="ui-icon-button" data-variant="ghost" data-size="sm" :aria-label="t('preview.copyCode')" v-tooltip="t('preview.copyCode')" @click="copy">
        <Check v-if="copied" class="is-copied" aria-hidden="true" /><Copy v-else aria-hidden="true" />
      </button>
      <button v-if="openable" type="button" class="ui-icon-button" data-variant="ghost" data-size="sm" :aria-label="t('widget.open')" v-tooltip="t('widget.open')" @click="open">
        <Maximize2 aria-hidden="true" />
      </button>
    </div>
    <pre v-if="showCode" class="widget-code"><code>{{ code }}</code></pre>
    <iframe
      v-show="!showCode"
      ref="frame"
      :key="run"
      class="widget-frame"
      :src="WIDGET_PAGE"
      sandbox="allow-scripts"
      :title="t('widget.frame')"
      :style="{ height: `${height}px` }"
      @load="requestHandshake"
    />
    <p v-if="error !== undefined" class="widget-error"><TriangleAlert aria-hidden="true" />{{ error ? t("widget.failed", { message: error }) : t("widget.failedQuiet") }}</p>
  </figure>
</template>

<style scoped>
.widget-pending { display: flex; align-items: center; gap: var(--space-2); min-height: var(--control-lg); margin: var(--space-3) 0; padding: 0 var(--space-3); border: 1px dashed var(--border); border-radius: var(--radius-lg); color: var(--muted-foreground); font-size: var(--text-sm); }
.widget-pending > svg { width: 14px; height: 14px; flex: none; }
.widget-pending-lines { margin-left: auto; font-family: var(--font-mono); font-size: var(--text-xs); }
.widget-block { position: relative; margin: var(--space-3) 0; border: 1px solid transparent; border-radius: var(--radius-lg); transition: border-color var(--duration-hover) ease, box-shadow var(--duration-hover) ease; }
.widget-block:is(:hover, :focus-within) { border-color: color-mix(in oklab, var(--primary) 35%, var(--border)); box-shadow: 0 0 0 2px color-mix(in oklab, var(--primary) 10%, transparent); }
.widget-actions .is-copied { color: var(--success); }
.widget-frame { display: block; width: 100%; border: 0; background: transparent; }
.widget-code { max-height: 360px; margin: 0; overflow: auto; padding: var(--space-3); padding-right: calc(var(--space-3) + 96px); border-radius: var(--radius-lg); background: var(--muted); font: var(--text-sm)/var(--leading-mono) var(--font-mono); white-space: pre-wrap; overflow-wrap: anywhere; }
.widget-actions { position: absolute; top: var(--space-1); right: var(--space-1); z-index: 1; display: flex; gap: 2px; padding: 2px; border: 1px solid var(--border); border-radius: var(--control-md-radius); background: var(--card); box-shadow: var(--shadow-sm); opacity: 0; transition: opacity 120ms ease; }
.widget-block:hover > .widget-actions, .widget-block:focus-within > .widget-actions, .widget-actions:has([aria-pressed="true"]) { opacity: 1; }
@media (hover: none) { .widget-actions { opacity: 1; } }
.widget-error { display: flex; align-items: center; gap: var(--space-1); margin: var(--space-1) 0 0; color: color-mix(in oklab, var(--warning) 72%, var(--foreground)); font-size: var(--text-xs); }
.widget-error > svg { width: 12px; height: 12px; flex: none; }
@media (prefers-reduced-motion: reduce) { .widget-actions, .widget-block { transition: none; } }
</style>
