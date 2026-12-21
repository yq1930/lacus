<script setup lang="ts">
import { computed, inject, ref, watch } from "vue"
import { useI18n } from "vue-i18n"
import { Image as ImageIcon, ImageOff } from "lucide-vue-next"
import { canChooseWorkspace, openWorkspacePath } from "../desktop"
import { RpcError } from "../rpc/client"
import { useChatStore } from "../stores/chat"
import { useFilesStore } from "../stores/files"
import { useToastStore } from "../stores/toast"
import { LINK_CONTEXT } from "./link-context"
import { fileName, imagePath, imageSource, loadImage, viewImage, type ImageFailure, type LoadedImage } from "./markdown-image"

/**
 * A Markdown image, which markstream hands here in place of its own. A file of
 * the Session's workspace shows inline, read through the file view, and a click
 * opens it there; one it cannot show says why. A picture on the web loads only
 * when the user asks, unless the Markdown is a file's own content: a reply's
 * address may carry what a prompt injection wants sent away. A right click is
 * the message's: its menu copies or saves the picture under the pointer.
 */
defineOptions({ inheritAttrs: false })
const props = defineProps<{ node: { src: string; alt: string; title: string | null; loading?: boolean } }>()

const { t } = useI18n()
const chat = useChatStore()
const files = useFilesStore()
const toast = useToastStore()
const link = inject(LINK_CONTEXT, undefined)

const source = computed(() => imageSource(props.node.src))
/** The address is still being written. */
const pending = computed(() => props.node.loading === true)
const path = computed(() => source.value.kind === "file" ? imagePath(source.value.path, link?.value?.base) : undefined)
const name = computed(() => {
  if (source.value.kind === "file") return fileName(source.value.path)
  if (source.value.kind === "web") return fileName(new URL(source.value.url).pathname) || source.value.host
  return ""
})
const label = computed(() => props.node.alt.trim() || name.value)
/** The web picture the user asked to see, or every one in a file's own content. */
const allowed = ref(link?.value?.fromFile === true)
const loaded = ref<LoadedImage>()
/** The browser could not draw what the address gave. */
const broken = ref(false)

const shown = computed(() => {
  if (broken.value || pending.value) return undefined
  if (source.value.kind === "inline") return source.value.url
  if (source.value.kind === "web") return allowed.value ? source.value.url : undefined
  return loaded.value !== undefined && "url" in loaded.value ? loaded.value.url : undefined
})
const failure = computed<ImageFailure | undefined>(() => {
  if (pending.value) return undefined
  if (broken.value) return source.value.kind === "web" ? "failed" : "notImage"
  if (source.value.kind === "file" && (path.value === undefined || link?.value === undefined)) return "failed"
  return loaded.value !== undefined && "failure" in loaded.value ? loaded.value.failure : undefined
})
/** A file of the Session's workspace opens in the file view on a click. */
const openable = computed(() => source.value.kind === "file" && path.value !== undefined && link?.value?.filePane === true && shown.value !== undefined)

async function read(sessionId: string, at: string): Promise<LoadedImage> {
  try {
    return viewImage(at, await chat.readFile(sessionId, at))
  } catch (cause) {
    if (cause instanceof RpcError && cause.appError === "file_not_found") return { failure: "missing" }
    if (cause instanceof RpcError && cause.appError === "file_outside_workspace") return { failure: "outside" }
    return { failure: "failed", message: cause instanceof Error ? cause.message : String(cause) }
  }
}

watch([path, () => link?.value?.sessionId, pending, () => (link?.value?.sessionId ? files.readable(link.value.sessionId) : false)], async ([at, sessionId, writing], _previous, onCleanup) => {
  let stale = false
  onCleanup(() => { stale = true })
  broken.value = false
  loaded.value = undefined
  if (writing || source.value.kind !== "file" || at === undefined || sessionId === undefined) return
  if (!files.readable(sessionId)) {
    loaded.value = { failure: "failed" }
    return
  }
  const result = await loadImage(sessionId, at, () => read(sessionId, at))
  if (!stale && path.value === at && link?.value?.sessionId === sessionId) loaded.value = result
}, { immediate: true })

watch(() => props.node.src, () => {
  broken.value = false
  allowed.value = link?.value?.fromFile === true
})

const reason = computed(() => failure.value === undefined ? "" : t(`chat.image.${failure.value}`))
const failureMessage = computed(() => loaded.value !== undefined && "message" in loaded.value ? loaded.value.message : undefined)

/** A picture inside a link belongs to the link; any other opens in the file view, or with ⌘ in Finder. */
async function open(event: MouseEvent): Promise<void> {
  const context = link?.value
  const at = path.value
  if (context === undefined || at === undefined) return
  if (event.currentTarget instanceof Element && event.currentTarget.closest("a[href]") !== null) return
  if (event.metaKey && canChooseWorkspace) {
    await reveal(at, true)
    return
  }
  try {
    if (await files.open(context.sessionId, at)) return
  } catch (cause) {
    toast.push({ tone: "danger", title: t("chat.openFailed"), description: cause instanceof Error ? cause.message : String(cause) })
    return
  }
  if (canChooseWorkspace) await reveal(at, false)
}

/** A file outside the workspace opens with the computer's own app, or shows in Finder. */
async function reveal(at: string, inFinder: boolean): Promise<void> {
  try {
    await openWorkspacePath(at, inFinder)
  } catch (cause) {
    toast.push({ tone: "danger", title: t("chat.openFailed"), description: cause instanceof Error ? cause.message : String(cause) })
  }
}
</script>

<template>
  <span v-if="shown !== undefined" class="md-image">
    <button v-if="openable" type="button" class="md-image-open" :title="path" :aria-label="t('chat.image.open', { name })" @click="open">
      <img :src="shown" :alt="node.alt" loading="lazy" decoding="async" referrerpolicy="no-referrer" @error="broken = true">
    </button>
    <img v-else :src="shown" :alt="node.alt" :title="node.title ?? undefined" loading="lazy" decoding="async" referrerpolicy="no-referrer" @error="broken = true">
  </span>
  <button v-else-if="source.kind === 'web' && !broken && !pending" type="button" class="md-image-chip" :title="source.url" @click="allowed = true">
    <ImageIcon aria-hidden="true" /><span class="md-image-label">{{ label }}</span><span class="md-image-note">{{ source.host }}</span><span class="md-image-action">{{ t("chat.image.load") }}</span>
  </button>
  <button v-else-if="failure === 'outside' && canChooseWorkspace && path !== undefined" type="button" class="md-image-chip" :title="path" @click.exact="reveal(path, false)" @click.meta="reveal(path, true)">
    <ImageOff aria-hidden="true" /><span class="md-image-label">{{ label }}</span><span class="md-image-note">{{ reason }}</span><span class="md-image-action">{{ t("chat.image.openApp") }}</span>
  </button>
  <span v-else-if="failure !== undefined" class="md-image-chip" :title="failureMessage ?? path ?? node.src"><ImageOff aria-hidden="true" /><span class="md-image-label">{{ label }}</span><span class="md-image-note">{{ reason }}</span></span>
  <span v-else-if="source.kind !== 'none'" class="md-image-chip" data-pending :title="path"><ImageIcon aria-hidden="true" /><span class="md-image-label">{{ label }}</span></span>
  <span v-else class="md-image-alt">{{ node.alt }}</span>
</template>

<style scoped>
.md-image { display: block; margin: var(--space-2) 0; }
.md-image img { display: block; max-width: 100%; max-height: min(60vh, 520px); width: auto; height: auto; border: 1px solid var(--border); border-radius: var(--radius-lg); background: var(--muted); }
.md-image-open { display: inline-block; max-width: 100%; padding: 0; border: 0; border-radius: var(--radius-lg); background: none; cursor: zoom-in; }
.md-image-open:focus-visible { outline: none; box-shadow: var(--focus-ring); }
.md-image-chip { display: inline-flex; max-width: 100%; align-items: center; gap: var(--space-1); padding: 1px var(--space-2); border: 1px solid var(--border); border-radius: var(--radius-pill); background: transparent; color: var(--muted-foreground); font: inherit; font-size: var(--text-sm); line-height: var(--leading-snug); vertical-align: middle; }
.md-image-chip > svg { width: 14px; height: 14px; flex: none; }
.md-image-chip[data-pending] > svg { animation: md-image-pulse 1.2s ease-in-out infinite; }
.md-image-label { min-width: 0; overflow: hidden; color: var(--foreground); text-overflow: ellipsis; white-space: nowrap; }
.md-image-note { flex: none; white-space: nowrap; }
.md-image-note::before { content: "·"; margin-right: var(--space-1); }
.md-image-action { flex: none; color: var(--primary-ink); font-weight: var(--weight-medium); white-space: nowrap; }
button.md-image-chip { cursor: pointer; transition: background-color var(--duration-hover) var(--ease-out); }
button.md-image-chip:hover { background: var(--hover); }
button.md-image-chip:focus-visible { outline: none; box-shadow: var(--focus-ring); }
.md-image-alt { color: var(--muted-foreground); }
@keyframes md-image-pulse { 50% { opacity: 0.4; } }
@media (prefers-reduced-motion: reduce) { .md-image-chip[data-pending] > svg { animation: none; } }
</style>
