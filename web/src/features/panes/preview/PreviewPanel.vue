<script setup lang="ts">
import { computed, nextTick, onActivated, onBeforeUnmount, onDeactivated, onMounted, ref, watch } from "vue"
import { useI18n } from "vue-i18n"
import { Camera, Check, Copy, ExternalLink, Globe, LayoutList, LoaderCircle, Monitor, Play, RefreshCw, RotateCw, ScrollText, Search, ShieldCheck, Smartphone, Sparkles, Square, Tablet, Wrench } from "lucide-vue-next"
import { copyText } from "../../../clipboard"
import { useSecretMask } from "../../../secret-mask"
import { MAIN_BRANCH } from "../../../rpc/protocol"
import { useChatStore } from "../../../stores/chat"
import { useConnectionStore } from "../../../stores/connection"
import { ARTIFACT_PAGE, artifactDocument, localUrl, usePreviewsStore, type LaunchConfig } from "../../../stores/previews"
import { useSessionsStore } from "../../../stores/sessions"
import { useToastStore } from "../../../stores/toast"
import { useUiStore } from "../../../stores/ui"
import { promptGate } from "../../../widgets"
import BrowserView from "./BrowserView.vue"

/**
 * The detail panel's preview of a Session: a dev server on this computer in a
 * frame, as Claude Code's Preview pane shows one. The servers come from the
 * project's `.claude/launch.json` and run in terminals of the Session; their
 * output shows below the page. Any address on this computer can be opened too,
 * and HTML or SVG from a reply runs here in a sandboxed frame of its own. The
 * model's browser shows here live too, for the user to watch and take over.
 */
const props = defineProps<{ sessionId: string }>()
const { t } = useI18n()
const mask = useSecretMask()
const chat = useChatStore()
const connection = useConnectionStore()
const previews = usePreviewsStore()
const sessions = useSessionsStore()
const toast = useToastStore()
const ui = useUiStore()
const logView = ref<HTMLElement>()
const logFilter = ref<"all" | "errors">("all")
const logQuery = ref("")
const logsCopied = ref(false)
let logsCopiedTimer: ReturnType<typeof setTimeout> | undefined
const ERROR_LINE = /\b(?:TypeError|SyntaxError|ReferenceError|Error)\s*:|Failed to compile|\bERR!|\bException\b|\bexit(?:ed)?\s+(?:with\s+)?(?:code\s+)?[1-9]\d*/i
/** The launch file the agent is asked to write, in Claude Code's format. */
const LAUNCH_EXAMPLE = JSON.stringify({ version: "0.0.1", configurations: [{ name: "web", runtimeExecutable: "npm", runtimeArgs: ["run", "dev"], port: 5173 }] })
const address = ref("")
const busy = ref<string>()
const detecting = ref(false)

const preview = computed(() => previews.previews[props.sessionId] ?? { reload: 0 })
const servers = computed(() => previews.servers[props.sessionId] ?? [])
const shown = computed(() => servers.value.find((server) => server.terminalId === preview.value.serverId))
const configs = computed(() => previews.configs[props.sessionId])
const cwd = computed(() => sessions.byId.get(props.sessionId)?.cwd)
const startable = computed(() => connection.supports("terminal.open") && cwd.value !== undefined)
const browserAvailable = computed(() => connection.supports("browser.view"))
const browserView = ref<InstanceType<typeof BrowserView>>()
/** The address of the page the model's browser shows, while it shows one. */
const browserUrl = ref<string>()
/** The model's browser's newest frame size and whether it is live. */
const browserHud = ref({ width: 1280, height: 800, live: false })
const browserHudText = computed(() => `${browserHud.value.width}×${browserHud.value.height} · ${browserHud.value.live ? t("preview.browserLive") : t("preview.browserIdleStatus")}`)
type ViewportMode = "full" | "tablet" | "mobile"
const DEVICE_SIZES: Record<Exclude<ViewportMode, "full">, { portrait: { width: number; height: number }; landscape: { width: number; height: number } }> = {
  tablet: { portrait: { width: 768, height: 1024 }, landscape: { width: 1024, height: 768 } },
  mobile: { portrait: { width: 390, height: 844 }, landscape: { width: 844, height: 390 } },
}
const viewportMode = ref<ViewportMode>("full")
const landscape = ref(false)
const viewportAvailable = computed(() => preview.value.url !== undefined || (preview.value.artifact !== undefined && (preview.value.artifact.kind === "html" || preview.value.artifact.kind === "svg")))
const deviceMode = computed<ViewportMode>(() => viewportAvailable.value ? viewportMode.value : "full")
const deviceSize = computed(() => {
  const mode = deviceMode.value
  return mode === "full" ? undefined : DEVICE_SIZES[mode][landscape.value ? "landscape" : "portrait"]
})
const surface = ref<HTMLElement>()
const stageSize = ref({ width: 0, height: 0 })
let surfaceObserver: ResizeObserver | undefined
function attachSurfaceObserver(): void {
  if (surfaceObserver !== undefined) return
  const element = deviceMode.value === "full" ? undefined : surface.value
  if (element === undefined) return
  stageSize.value = { width: element.clientWidth, height: element.clientHeight }
  if (typeof ResizeObserver !== "function") return
  surfaceObserver = new ResizeObserver(([entry]) => {
    if (entry === undefined) return
    stageSize.value = { width: entry.contentRect.width, height: entry.contentRect.height }
  })
  surfaceObserver.observe(element)
}
function detachSurfaceObserver(): void {
  surfaceObserver?.disconnect()
  surfaceObserver = undefined
}
watch(() => deviceMode.value === "full" ? undefined : surface.value, (element, previous) => {
  if (element === previous) return
  detachSurfaceObserver()
  if (element === undefined) return
  if (deviceMode.value === "full") return
  attachSurfaceObserver()
})
const FIT_MARGIN_PX = 4
const deviceZoom = computed(() => {
  const size = deviceSize.value
  if (size === undefined) return 1
  const { width, height } = stageSize.value
  if (width <= 0 || height <= 0) return 1
  const fitWidth = Math.max(0, width - FIT_MARGIN_PX * 2) / size.width
  const fitHeight = Math.max(0, height - FIT_MARGIN_PX * 2) / size.height
  return Math.max(0.05, Math.min(1, fitWidth, fitHeight))
})
const deviceZoomPercent = computed(() => Math.max(1, Math.floor(deviceZoom.value * 100 + 1e-6)))
const deviceSizeText = computed(() => {
  const size = deviceSize.value
  if (size === undefined) return ""
  const base = `${size.width}×${size.height}`
  return deviceZoom.value < 1 ? `${base} · ${deviceZoomPercent.value}%` : base
})
const deviceSizeLabel = computed(() => {
  const size = deviceSize.value
  if (size === undefined) return ""
  const base = t("preview.viewportSize", { width: size.width, height: size.height })
  return deviceZoom.value < 1 ? `${base} · ${deviceZoomPercent.value}%` : base
})
const deviceStyle = computed(() => {
  const size = deviceSize.value
  if (size === undefined) return undefined
  return {
    "--device-width": `${size.width}px`,
    "--device-height": `${size.height}px`,
    "--device-ratio": `${size.width} / ${size.height}`,
    "--device-zoom": `${deviceZoom.value}`,
  }
})

function selectViewport(mode: ViewportMode): void {
  viewportMode.value = mode
}

function rotateViewport(): void {
  landscape.value = !landscape.value
}

function failure(cause: unknown): string {
  return cause instanceof Error && cause.message ? cause.message : String(cause)
}

const logLines = computed(() => (shown.value?.logs ?? "").split("\n"))
const isErrorLine = (line: string): boolean => ERROR_LINE.test(line)
const errorLines = computed(() => shown.value === undefined ? [] : logLines.value.filter(isErrorLine))
const serverFailed = computed(() => shown.value !== undefined && shown.value.exited && shown.value.exitCode !== undefined && shown.value.exitCode !== 0)
const errorCount = computed(() => errorLines.value.length)
const showAskAi = computed(() => errorCount.value > 0 || serverFailed.value)
const filteredLogs = computed(() => {
  const lines = logFilter.value === "errors" ? errorLines.value : logLines.value
  const query = logQuery.value.trim().toLowerCase()
  const matched = query === "" ? lines : lines.filter((line) => line.toLowerCase().includes(query))
  return matched.join("\n")
})

function onLogFilterKeydown(event: KeyboardEvent): void {
  if (event.isComposing || event.keyCode === 229) return
  if (event.key !== "Escape") return
  event.stopPropagation()
  if (logQuery.value !== "") {
    event.preventDefault()
    logQuery.value = ""
  }
}

async function copyLogs(): Promise<void> {
  try {
    await copyText(mask.value(shown.value?.logs ?? ""))
    if (!active) return
    logsCopied.value = true
    clearTimeout(logsCopiedTimer)
    logsCopiedTimer = setTimeout(() => { logsCopied.value = false }, 1500)
    toast.push({ tone: "success", title: t("preview.logsCopied") })
  } catch {
    if (active) toast.push({ tone: "danger", title: t("chat.copyFailed") })
  }
}

function scrollLogsToBottom(): void {
  const element = logView.value
  if (element !== undefined) element.scrollTop = element.scrollHeight
}

function askAiToFix(): void {
  const lines = errorLines.value.length > 0 ? errorLines.value : logLines.value.filter((line) => line.trim() !== "")
  const output = lines.slice(-40).join("\n") || "(no output)"
  const code = shown.value?.exited === true ? shown.value.exitCode : undefined
  const detail = code !== undefined && code !== 0 ? ` (${t("preview.exitCode", { code })})` : ""
  ui.requestComposerInsert(props.sessionId, t("preview.askAiFixPrompt", { name: shown.value?.name ?? t("preview.title"), detail, output }))
}

/** The running server a launch entry started, if any. */
function running(config: LaunchConfig) {
  return servers.value.find((server) => server.name === config.name && !server.exited)
}

async function go(): Promise<void> {
  const url = localUrl(address.value)
  if (url === undefined) {
    toast.push({ tone: "danger", title: t("preview.notLocal") })
    return
  }
  const sessionId = props.sessionId
  try {
    await previews.show(sessionId, url)
  } catch (cause) {
    if (!active || props.sessionId !== sessionId) return
    toast.push({ tone: "danger", title: t("chat.openFailed"), description: failure(cause) })
  }
}

async function start(config: LaunchConfig): Promise<void> {
  const dir = cwd.value
  if (dir === undefined || busy.value !== undefined) return
  const sessionId = props.sessionId
  const epoch = opEpoch
  busy.value = config.name
  try {
    await previews.start(sessionId, dir, config)
  } catch (cause) {
    if (!active || epoch !== opEpoch || props.sessionId !== sessionId) return
    toast.push({ tone: "danger", title: t("preview.startFailed", { name: config.name }), description: failure(cause) })
  } finally {
    if (epoch === opEpoch && props.sessionId === sessionId) busy.value = undefined
  }
}

async function stop(terminalId: string): Promise<void> {
  const sessionId = props.sessionId
  try {
    await previews.stop(sessionId, terminalId)
  } catch (cause) {
    if (!active || props.sessionId !== sessionId) return
    toast.push({ tone: "danger", title: t("preview.stopFailed"), description: failure(cause) })
  }
}

async function restart(): Promise<void> {
  const server = shown.value
  const config = configs.value?.list?.find((entry) => entry.name === server?.name)
  if (!startable.value || busy.value !== undefined || server === undefined || config === undefined) return
  previews.dismiss(props.sessionId, server.terminalId)
  await start(config)
}

async function openServer(terminalId: string): Promise<void> {
  const server = servers.value.find((entry) => entry.terminalId === terminalId)
  if (server?.url === undefined) return
  const sessionId = props.sessionId
  try {
    await previews.show(sessionId, server.url, terminalId)
  } catch (cause) {
    if (!active || props.sessionId !== sessionId) return
    toast.push({ tone: "danger", title: t("chat.openFailed"), description: failure(cause) })
  }
}

/** Asks the main line to find the project's dev server and declare it, as Claude Code's "Detect dev server" does. */
async function detect(): Promise<void> {
  if (detecting.value) return
  const sessionId = props.sessionId
  const epoch = opEpoch
  detecting.value = true
  try {
    await chat.submit(sessionId, MAIN_BRANCH, t("preview.detectPrompt", { format: LAUNCH_EXAMPLE }))
    if (!active || epoch !== opEpoch || props.sessionId !== sessionId) return
    toast.push({ tone: "info", title: t("preview.detectSent") })
  } catch (cause) {
    if (!active || epoch !== opEpoch || props.sessionId !== sessionId) return
    toast.push({ tone: "danger", title: t("preview.detectFailed"), description: failure(cause) })
  } finally {
    if (epoch === opEpoch && props.sessionId === sessionId) detecting.value = false
  }
}

function openExternal(): void {
  if (preview.value.url !== undefined) window.open(preview.value.url, "_blank", "noopener")
}

const artifactFrame = ref<HTMLIFrameElement>()
/** The run whose frame has its document. */
let delivered: number | undefined

const allowPrompt = promptGate()

/**
 * The artifact page says it is ready: it gets the artifact's document, once
 * each run. A widget's `sendPrompt` goes into the Session's message box, as
 * from the reply.
 */
function onFrameMessage(event: MessageEvent): void {
  const frame = artifactFrame.value?.contentWindow
  const { artifact, reload } = preview.value
  if (frame == null || event.source !== frame || artifact === undefined) return
  const data = event.data as { lacusArtifact?: unknown; lacusWidget?: unknown; text?: unknown } | null
  if (artifact.kind === "widget" && data?.lacusWidget === "prompt") {
    const text = allowPrompt(artifactFrame.value, data.text)
    if (text !== undefined) ui.requestComposerInsert(props.sessionId, text)
    return
  }
  if (delivered === reload || data?.lacusArtifact !== "ready") return
  delivered = reload
  frame.postMessage({ html: artifactDocument(artifact) }, "*")
}

async function copyCode(): Promise<void> {
  const artifact = preview.value.artifact
  if (artifact === undefined) return
  try {
    await copyText(mask.value(artifact.code))
    toast.push({ tone: "success", title: t("preview.codeCopied") })
  } catch {
    toast.push({ tone: "danger", title: t("chat.copyFailed") })
  }
}

async function copyAddress(): Promise<void> {
  const url = preview.value.url
  if (url === undefined) return
  try {
    await copyText(url)
    toast.push({ tone: "success", title: t("preview.addressCopied") })
  } catch {
    toast.push({ tone: "danger", title: t("chat.copyFailed") })
  }
}

async function copyBrowserUrl(): Promise<void> {
  const url = browserUrl.value
  if (url === undefined || url === "") return
  try {
    await copyText(url)
    toast.push({ tone: "success", title: t("preview.addressCopied") })
  } catch {
    toast.push({ tone: "danger", title: t("chat.copyFailed") })
  }
}

function isSafeHttpUrl(url: string | undefined): boolean {
  if (url === undefined || url === "") return false
  try {
    const parsed = new URL(url)
    return parsed.protocol === "http:" || parsed.protocol === "https:"
  } catch {
    return false
  }
}

function openBrowserExternal(): void {
  const url = browserUrl.value
  if (!isSafeHttpUrl(url)) return
  window.open(url, "_blank", "noopener,noreferrer")
}

function attachBrowserScreenshot(): void {
  const frame = browserView.value?.captureFrame()
  if (frame === undefined) {
    toast.push({ tone: "danger", title: t("preview.screenshotFailed") })
    return
  }
  try {
    const raw = atob(frame.data.trim())
    if (raw.length === 0) throw new Error("empty frame")
    const bytes = new Uint8Array(raw.length)
    for (let i = 0; i < raw.length; i++) bytes[i] = raw.charCodeAt(i)
    const file = new File([bytes], `browser-${Date.now()}.jpg`, { type: frame.mediaType })
    ui.requestComposerImage(props.sessionId, file)
    toast.push({ tone: "success", title: t("preview.screenshotAttached") })
  } catch {
    toast.push({ tone: "danger", title: t("preview.screenshotFailed") })
  }
}

function syncStageSize(): void {
  const element = surface.value
  if (element !== undefined && deviceMode.value !== "full") {
    stageSize.value = { width: element.clientWidth, height: element.clientHeight }
  }
}

let frameListening = false
function attachFrameListener(): void {
  if (frameListening || typeof window === "undefined") return
  frameListening = true
  window.addEventListener("message", onFrameMessage)
}
function detachFrameListener(): void {
  if (!frameListening || typeof window === "undefined") return
  frameListening = false
  window.removeEventListener("message", onFrameMessage)
}

function requestArtifactHandshake(): void {
  const { artifact, reload } = preview.value
  const frame = artifactFrame.value?.contentWindow
  if (artifact === undefined || delivered === reload || frame == null) return
  frame.postMessage({ lacusArtifact: "ping" }, "*")
}

let active = true
let restoreReady = false
let restoreSeq = 0
let staleReconnect = false
let opEpoch = 0

function requestRestore(): void {
  const sessionId = props.sessionId
  if (!active || !restoreReady) return
  void previews.restore(sessionId, () => active && props.sessionId === sessionId).catch(() => undefined)
}

function rediscoverAndRestore(sessionId: string): void {
  const seq = ++restoreSeq
  restoreReady = false
  if (previews.configs[sessionId] === undefined || previews.configs[sessionId]?.error !== undefined) {
    void previews.loadConfigs(sessionId)
  }
  void previews.discover(sessionId).then(() => {
    if (seq !== restoreSeq || props.sessionId !== sessionId) return
    restoreReady = true
    requestRestore()
  }).catch(() => undefined)
}

onMounted(() => {
  active = true
  attachFrameListener()
})
onActivated(() => {
  active = true
  attachFrameListener()
  attachSurfaceObserver()
  if (staleReconnect && connection.phase === "connected") {
    staleReconnect = false
    rediscoverAndRestore(props.sessionId)
  } else {
    requestRestore()
  }
  void nextTick(() => {
    attachSurfaceObserver()
    syncStageSize()
    requestArtifactHandshake()
  })
})
onDeactivated(() => {
  active = false
  ++opEpoch
  busy.value = undefined
  detecting.value = false
  detachFrameListener()
  detachSurfaceObserver()
  clearTimeout(logsCopiedTimer)
  logsCopiedTimer = undefined
  logsCopied.value = false
  delivered = undefined
})
onBeforeUnmount(() => {
  active = false
  staleReconnect = false
  ++restoreSeq
  ++opEpoch
  detachFrameListener()
  detachSurfaceObserver()
  clearTimeout(logsCopiedTimer)
  logsCopiedTimer = undefined
  logsCopied.value = false
})

watch(() => props.sessionId, (sessionId) => {
  ++opEpoch
  busy.value = undefined
  detecting.value = false
  staleReconnect = false
  delivered = undefined
  browserUrl.value = undefined
  browserHud.value = { width: 1280, height: 800, live: false }
  logFilter.value = "all"
  logQuery.value = ""
  logsCopied.value = false
  clearTimeout(logsCopiedTimer)
  rediscoverAndRestore(sessionId)
}, { immediate: true })
watch(() => preview.value.url, (url) => { address.value = url ?? "" }, { immediate: true })
watch(() => connection.phase, (phase, before) => {
  if (phase !== "connected" || before === "connected") return
  if (!active) {
    staleReconnect = true
    return
  }
  staleReconnect = false
  rediscoverAndRestore(props.sessionId)
})
// The logs follow the end of the output while the reader is there.
watch(() => shown.value?.logs, async () => {
  const element = logView.value
  if (element === undefined) return
  const atEnd = element.scrollHeight - element.scrollTop - element.clientHeight < 24
  await nextTick()
  if (atEnd) element.scrollTop = element.scrollHeight
})
</script>

<template>
  <div class="preview-panel">
    <form class="preview-bar" @submit.prevent="go">
      <button v-if="preview.url || preview.serverId || preview.artifact || preview.browser" type="button" class="ui-icon-button" data-variant="ghost" data-size="sm" :aria-label="t('preview.servers')" v-tooltip="t('preview.servers')" @click="previews.leave(sessionId)"><LayoutList aria-hidden="true" /></button>
      <template v-if="preview.artifact">
        <span class="preview-artifact" v-tooltip="t('preview.isolated')"><ShieldCheck aria-hidden="true" />{{ t(`preview.${preview.artifact.kind}`) }}</span>
        <button type="button" class="ui-icon-button" data-variant="ghost" data-size="sm" :aria-label="t('preview.rerun')" v-tooltip="t('preview.rerun')" @click="previews.reload(sessionId)"><RefreshCw aria-hidden="true" /></button>
        <button type="button" class="ui-icon-button" data-variant="ghost" data-size="sm" :aria-label="t('preview.copyCode')" v-tooltip="t('preview.copyCode')" @click="copyCode"><Copy aria-hidden="true" /></button>
      </template>
      <template v-else-if="preview.browser">
        <span class="preview-artifact preview-browser"><Globe aria-hidden="true" />{{ t("preview.browser") }}</span>
        <span v-if="browserUrl" class="preview-browser-url" :title="browserUrl">{{ browserUrl }}</span>
        <span class="ui-badge preview-browser-badge" data-tone="primary" data-mono>{{ browserHudText }}</span>
        <button type="button" class="ui-icon-button" data-variant="ghost" data-size="sm" :disabled="!browserHud.live" :aria-label="t('preview.attachScreenshot')" v-tooltip="t('preview.attachScreenshot')" @click="attachBrowserScreenshot"><Camera aria-hidden="true" /></button>
        <button type="button" class="ui-icon-button" data-variant="ghost" data-size="sm" :disabled="!browserUrl" :aria-label="t('preview.copyAddress')" v-tooltip="t('preview.copyAddress')" @click="copyBrowserUrl"><Copy aria-hidden="true" /></button>
        <button type="button" class="ui-icon-button" data-variant="ghost" data-size="sm" :disabled="!isSafeHttpUrl(browserUrl)" :aria-label="t('preview.openExternal')" v-tooltip="t('preview.openExternal')" @click="openBrowserExternal"><ExternalLink aria-hidden="true" /></button>
      </template>
      <input v-else v-model="address" class="ui-field preview-address" data-size="sm" spellcheck="false" autocomplete="off" :placeholder="t('preview.addressPlaceholder')" :aria-label="t('preview.address')" />
      <template v-if="preview.url">
        <button type="button" class="ui-icon-button" data-variant="ghost" data-size="sm" :aria-label="t('preview.reload')" v-tooltip="t('preview.reload')" @click="previews.reload(sessionId)"><RefreshCw aria-hidden="true" /></button>
        <button type="button" class="ui-icon-button" data-variant="ghost" data-size="sm" :aria-label="t('preview.openExternal')" v-tooltip="t('preview.openExternal')" @click="openExternal"><ExternalLink aria-hidden="true" /></button>
        <button type="button" class="ui-icon-button" data-variant="ghost" data-size="sm" :aria-label="t('preview.copyAddress')" v-tooltip="t('preview.copyAddress')" @click="copyAddress"><Copy aria-hidden="true" /></button>
      </template>
      <template v-if="viewportAvailable">
        <div class="ui-segmented preview-viewport-switch" role="group" :aria-label="t('preview.viewport')">
          <button type="button" :aria-pressed="deviceMode === 'full'" :aria-label="t('preview.viewportFull')" v-tooltip="t('preview.viewportFull')" @click="selectViewport('full')"><Monitor aria-hidden="true" /></button>
          <button type="button" :aria-pressed="deviceMode === 'tablet'" :aria-label="t('preview.viewportTablet')" v-tooltip="t('preview.viewportTablet')" @click="selectViewport('tablet')"><Tablet aria-hidden="true" /></button>
          <button type="button" :aria-pressed="deviceMode === 'mobile'" :aria-label="t('preview.viewportMobile')" v-tooltip="t('preview.viewportMobile')" @click="selectViewport('mobile')"><Smartphone aria-hidden="true" /></button>
        </div>
        <template v-if="deviceSize">
          <button type="button" class="ui-icon-button" data-variant="ghost" data-size="sm" :aria-label="t('preview.rotate')" v-tooltip="t('preview.rotate')" @click="rotateViewport"><RotateCw aria-hidden="true" /></button>
          <span class="preview-device-size" :aria-label="deviceSizeLabel" :title="deviceSizeLabel">{{ deviceSizeText }}</span>
        </template>
      </template>
      <template v-if="shown">
        <button type="button" class="ui-icon-button preview-log-toggle" data-variant="ghost" data-size="sm" :aria-pressed="previews.logsOpen" :aria-label="previews.logsOpen ? t('preview.hideLogs') : t('preview.showLogs')" v-tooltip="previews.logsOpen ? t('preview.hideLogs') : t('preview.showLogs')" @click="previews.logsOpen = !previews.logsOpen"><ScrollText aria-hidden="true" /><span v-if="errorCount > 0" class="ui-badge preview-log-badge" data-size="sm" data-tone="danger">{{ errorCount }}</span></button>
        <button v-if="!shown.exited" type="button" class="ui-icon-button" data-variant="ghost" data-size="sm" :aria-label="t('preview.stop')" v-tooltip="t('preview.stop')" @click="stop(shown.terminalId)"><Square aria-hidden="true" /></button>
      </template>
    </form>
    <div class="preview-body">
      <BrowserView v-if="preview.browser" ref="browserView" :key="sessionId" :session-id="sessionId" @page="browserUrl = $event" @hud="browserHud = $event" />
      <div v-else-if="preview.artifact || preview.url" ref="surface" class="preview-surface" :data-device="deviceMode === 'full' ? undefined : deviceMode">
        <div class="preview-device" :style="deviceStyle">
          <iframe v-if="preview.artifact" ref="artifactFrame" :key="`artifact#${preview.reload}`" class="preview-frame" :src="ARTIFACT_PAGE" :title="t(`preview.${preview.artifact.kind}`)" sandbox="allow-scripts" @load="requestArtifactHandshake" />
          <iframe v-else-if="preview.url" :key="`${preview.url}#${preview.reload}`" class="preview-frame" :src="preview.url" :title="t('preview.title')" sandbox="allow-scripts allow-same-origin allow-forms allow-popups allow-modals allow-downloads" />
        </div>
      </div>
      <div v-if="shown && shown.exited" class="preview-cover">
        <p>{{ t("preview.stopped") }}<template v-if="shown.exitCode !== undefined"> {{ t("preview.exitCode", { code: shown.exitCode }) }}</template></p>
        <span class="preview-cover-actions">
          <button v-if="configs?.list?.some((entry) => entry.name === shown!.name)" type="button" class="ui-button" data-variant="primary" data-size="sm" :disabled="!startable || busy !== undefined" @click="restart"><Play aria-hidden="true" />{{ t("preview.restart") }}</button>
          <button v-if="!previews.logsOpen" type="button" class="ui-button" data-variant="secondary" data-size="sm" @click="previews.logsOpen = true"><ScrollText aria-hidden="true" />{{ t("preview.showLogs") }}</button>
        </span>
      </div>
      <div v-else-if="shown && !shown.ready" class="preview-cover" role="status"><LoaderCircle class="is-spinning" aria-hidden="true" />{{ t("preview.starting", { name: shown.name }) }}</div>
      <section v-if="!preview.url && !preview.artifact && !preview.browser && !shown" class="preview-home">
        <h3 class="preview-heading">{{ t("preview.servers") }}</h3>
        <p v-if="configs?.error" class="ui-banner" data-tone="danger" role="alert">{{ t("preview.launchError", { error: configs.error }) }}</p>
        <ul v-else-if="configs?.list?.length" class="preview-servers">
          <li v-for="config in configs.list" :key="config.name" class="preview-server">
            <span class="preview-server-main">
              <strong><span v-if="running(config)" class="status-dot" data-state="running" aria-hidden="true" />{{ config.name }}</strong>
              <small :title="config.command.join(' ')">{{ config.command.join(" ") }}<template v-if="config.port"> · {{ config.port }}</template></small>
            </span>
            <template v-if="running(config)">
              <button type="button" class="ui-button" data-variant="secondary" data-size="sm" :disabled="running(config)!.url === undefined" @click="openServer(running(config)!.terminalId)">{{ t("preview.open") }}</button>
              <button type="button" class="ui-icon-button" data-variant="ghost" data-size="sm" :aria-label="t('preview.stop')" v-tooltip="t('preview.stop')" @click="stop(running(config)!.terminalId)"><Square aria-hidden="true" /></button>
            </template>
            <button v-else type="button" class="ui-button" data-variant="primary" data-size="sm" :disabled="!startable || busy !== undefined" @click="start(config)"><Play aria-hidden="true" />{{ t("preview.start") }}</button>
          </li>
        </ul>
        <div v-else-if="configs" class="preview-empty">
          <p>{{ t("preview.noServers") }}</p>
          <button v-if="chat.views[sessionId]?.status === 'ready'" type="button" class="ui-button" data-variant="secondary" data-size="sm" :disabled="detecting" @click="detect"><Sparkles aria-hidden="true" />{{ t("preview.detect") }}</button>
        </div>
        <template v-if="browserAvailable">
          <h3 class="preview-heading preview-heading-next">{{ t("preview.browser") }}</h3>
          <div class="preview-server">
            <span class="preview-server-main">
              <strong><Globe aria-hidden="true" />{{ t("preview.browser") }}</strong>
              <small class="is-prose">{{ t("preview.browserHint") }}</small>
            </span>
            <button type="button" class="ui-button" data-variant="secondary" data-size="sm" @click="previews.showBrowser(sessionId)">{{ t("preview.open") }}</button>
          </div>
        </template>
      </section>
    </div>
    <template v-if="shown && previews.logsOpen">
      <div class="preview-diag">
        <div class="ui-segmented preview-log-filter" role="group" :aria-label="t('preview.logFilter')">
          <button type="button" :aria-pressed="logFilter === 'all'" @click="logFilter = 'all'">{{ t("preview.logsAll") }}</button>
          <button type="button" :aria-pressed="logFilter === 'errors'" @click="logFilter = 'errors'">{{ t("preview.logsErrors") }}<span v-if="errorCount > 0" class="preview-diag-count">{{ errorCount }}</span></button>
        </div>
        <div class="ui-field-wrap preview-log-search">
          <Search aria-hidden="true" />
          <input v-model="logQuery" class="ui-field" data-size="sm" type="search" spellcheck="false" :placeholder="t('preview.filterLogs')" :aria-label="t('preview.filterLogs')" @keydown="onLogFilterKeydown">
        </div>
        <button type="button" class="ui-button" data-variant="secondary" data-size="sm" @click="copyLogs"><Check v-if="logsCopied" aria-hidden="true" /><Copy v-else aria-hidden="true" />{{ t("preview.copyLogs") }}</button>
        <button type="button" class="ui-button" data-variant="secondary" data-size="sm" @click="scrollLogsToBottom">{{ t("preview.scrollToBottom") }}</button>
        <button v-if="showAskAi" type="button" class="ui-button preview-ask-ai" data-variant="secondary" data-size="sm" @click="askAiToFix"><Wrench aria-hidden="true" />{{ t("preview.askAiFix") }}</button>
      </div>
      <pre ref="logView" class="preview-logs">{{ filteredLogs || (shown.logs ? t("preview.noMatchingLogs") : t("preview.noLogs")) }}</pre>
    </template>
  </div>
</template>

<style scoped>
.preview-panel { display: flex; min-width: 0; min-height: 0; flex-direction: column; background: var(--background); container-type: inline-size; }
.preview-bar { display: flex; min-width: 0; height: 40px; flex: none; align-items: center; gap: var(--space-1); padding: 0 var(--space-2); border-bottom: 1px solid var(--border); }
.preview-address { min-width: 0; flex: 1; font-family: var(--font-mono); font-size: var(--text-xs); }
.preview-artifact { display: inline-flex; min-width: 0; flex: 1; align-items: center; gap: 6px; padding: 0 var(--space-1); color: var(--muted-foreground); font-size: var(--text-xs); white-space: nowrap; }
.preview-artifact > svg { width: 14px; height: 14px; flex: none; }
.preview-browser { flex: none; }
.preview-browser-url { min-width: 0; flex: 1; overflow: hidden; color: var(--muted-foreground); font-family: var(--font-mono); font-size: var(--text-xs); text-overflow: ellipsis; white-space: nowrap; }
.preview-browser-badge { flex: none; }
.preview-body { position: relative; display: flex; min-height: 0; flex: 1; flex-direction: column; }
.preview-surface { display: flex; min-width: 0; min-height: 0; flex: 1; flex-direction: column; }
.preview-device { display: flex; min-width: 0; min-height: 0; flex: 1; flex-direction: column; }
.preview-surface[data-device] {
  align-items: center;
  justify-content: center;
  align-items: safe center;
  justify-content: safe center;
  padding: var(--space-4);
  overflow: auto;
  background-color: color-mix(in oklab, var(--muted) 72%, var(--background));
  background-image: radial-gradient(color-mix(in oklab, var(--border) 65%, transparent) 1px, transparent 1px);
  background-size: 16px 16px;
}
.preview-surface[data-device] .preview-device {
  width: calc(var(--device-width) * var(--device-zoom, 1) + 2px);
  height: calc(var(--device-height) * var(--device-zoom, 1) + 2px);
  flex: none;
  overflow: hidden;
  border: 1px solid color-mix(in oklab, var(--primary) 40%, var(--border));
  border-radius: var(--radius-xl);
  background: var(--background);
  box-shadow: var(--shadow-sm), 0 18px 40px -20px color-mix(in oklab, var(--primary) 38%, transparent);
}
.preview-surface[data-device] .preview-device > .preview-frame {
  display: block;
  width: var(--device-width);
  height: var(--device-height);
  flex: none;
  transform: scale(var(--device-zoom, 1));
  transform-origin: top left;
}
.preview-frame { width: 100%; min-height: 0; flex: 1; border: 0; background: var(--background); }
.preview-viewport-switch { height: var(--control-sm); padding: 2px; border-radius: var(--control-sm-radius); }
.preview-viewport-switch > button { width: 24px; height: 22px; padding: 0; border-radius: var(--control-xs-radius); }
.preview-viewport-switch > button > svg { width: 13px; height: 13px; }
.preview-viewport-switch > button[aria-pressed="true"] { color: var(--primary-ink); }
.preview-device-size { flex: none; padding: 0 var(--space-1); color: var(--muted-foreground); font-family: var(--font-mono); font-size: var(--text-2xs); font-variant-numeric: tabular-nums; white-space: nowrap; }
.preview-cover { position: absolute; inset: 0; display: flex; flex-direction: column; align-items: center; justify-content: center; gap: var(--space-3); padding: var(--space-4); background: var(--background); color: var(--muted-foreground); font-size: var(--text-sm); text-align: center; }
.preview-cover > p { margin: 0; }
.preview-cover > svg { width: 18px; height: 18px; }
.preview-cover-actions { display: inline-flex; gap: var(--space-2); }
.preview-home { min-height: 0; flex: 1; overflow: auto; padding: var(--space-4); }
.preview-heading { margin: 0 0 var(--space-3); color: var(--muted-foreground); font-size: var(--text-xs); font-weight: var(--weight-medium); }
.preview-servers { display: grid; gap: var(--space-2); margin: 0; padding: 0; list-style: none; }
.preview-server { display: flex; align-items: center; gap: var(--space-2); padding: var(--space-2) var(--space-2) var(--space-2) var(--space-3); border: 1px solid var(--border); border-radius: var(--radius-lg); background: var(--card); transition: border-color var(--duration-hover) ease, background-color var(--duration-hover) ease; }
.preview-server-main { display: grid; min-width: 0; flex: 1; gap: 2px; }
.preview-server-main strong { display: inline-flex; align-items: center; gap: 6px; font-size: var(--text-sm); font-weight: var(--weight-medium); }
.preview-server-main small { overflow: hidden; color: var(--muted-foreground); font-family: var(--font-mono); font-size: var(--text-xs); text-overflow: ellipsis; white-space: nowrap; }
.preview-server-main strong > svg { width: 14px; height: 14px; color: var(--muted-foreground); }
.preview-server-main small.is-prose { font-family: inherit; white-space: normal; }
.preview-heading-next { margin-top: var(--space-5); }
.preview-empty { display: grid; justify-items: start; gap: var(--space-3); color: var(--muted-foreground); font-size: var(--text-sm); }
.preview-empty > p { margin: 0; }
.preview-log-toggle { position: relative; }
.preview-log-badge { position: absolute; top: -3px; right: -3px; min-width: 16px; height: 16px; padding: 0 3px; font-size: var(--text-2xs); }
.preview-diag { display: flex; min-width: 0; flex: none; flex-wrap: wrap; align-items: center; gap: var(--space-1) var(--space-2); padding: var(--space-1) var(--space-2); border-top: 1px solid var(--border); background: var(--background); animation: ui-reveal-in var(--duration-hover) var(--ease-out) both; }
.preview-log-filter { height: var(--control-sm); padding: 2px; border-radius: var(--control-sm-radius); }
.preview-log-filter > button { height: 22px; gap: 4px; padding: 0 var(--space-2); border-radius: var(--control-xs-radius); font-size: var(--text-xs); }
.preview-log-filter > button[aria-pressed="true"] { color: var(--primary-ink); }
.preview-diag-count { color: var(--danger); font-family: var(--font-mono); font-size: var(--text-2xs); font-variant-numeric: tabular-nums; }
.preview-log-search { min-width: 96px; flex: 1 1 120px; }
.preview-log-search .ui-field { height: var(--control-sm); padding-left: 28px; font-size: var(--text-xs); }
.preview-diag .ui-button.preview-ask-ai { border-color: color-mix(in oklab, var(--primary) 38%, var(--border)); color: var(--primary-ink); }
.preview-logs { height: 38%; min-height: 96px; flex: none; margin: 0; overflow: auto; padding: var(--space-2) var(--space-3); border-top: 1px solid var(--border); background: var(--muted); color: color-mix(in oklab, var(--foreground) 85%, transparent); font: var(--text-xs)/1.5 var(--font-mono); white-space: pre-wrap; overflow-wrap: anywhere; }
@container (max-width: 460px) {
  .preview-bar { height: auto; flex-wrap: wrap; row-gap: 6px; padding-block: 6px; }
  .preview-bar > .preview-address,
  .preview-bar > .preview-artifact:first-child { flex: 1 1 100%; order: -1; }
  .preview-browser-url { flex: 1 1 100%; }
}
@media (prefers-reduced-motion: reduce) {
  .preview-viewport-switch > button, .preview-server { transition: none; }
  .preview-diag { animation: none; }
}
</style>
