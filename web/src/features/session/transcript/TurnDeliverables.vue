<script setup lang="ts">
import { computed, inject, ref } from "vue"
import { useI18n } from "vue-i18n"
import { AppWindow, Copy, File, FileDiff, FolderOpen, MessageSquarePlus, Shapes } from "lucide-vue-next"
import { copyText } from "../../../clipboard"
import { LINK_CONTEXT } from "../../../components/link-context"
import { canChooseWorkspace, openWorkspacePath } from "../../../desktop"
import { fileLink } from "../../../mentions"
import type { DeliveredFile } from "../../../rpc/protocol"
import { useSecretMask } from "../../../secret-mask"
import { useChatStore } from "../../../stores/chat"
import { useFilesStore } from "../../../stores/files"
import { usePanesStore } from "../../../stores/panes"
import { artifactTitle, fencedArtifacts, usePreviewsStore, type Artifact } from "../../../stores/previews"
import { useToastStore } from "../../../stores/toast"
import { useUiStore } from "../../../stores/ui"

/**
 * What a turn delivered: the files the agent handed over, and the HTML pages and
 * SVG images its last reply wrote out, which run in the preview pane.
 */
const props = defineProps<{ files: readonly DeliveredFile[]; reply?: string }>()
const { t } = useI18n()
const link = inject(LINK_CONTEXT)
const chat = useChatStore()
const viewer = useFilesStore()
const panes = usePanesStore()
const previews = usePreviewsStore()
const toast = useToastStore()
const ui = useUiStore()
const mask = useSecretMask()
const pending = ref<string>()
const context = computed(() => link?.value)

/** Where the Session has a detail panel to run them in; with secrets masked, as the reply shows them. */
const artifacts = computed(() => link?.value?.filePane === true && props.reply !== undefined ? fencedArtifacts(mask.value(props.reply)) : [])

function name(path: string): string {
  return path.split(/[/\\]/).at(-1) ?? path
}

function fileType(path: string): string {
  const base = name(path)
  const dot = base.lastIndexOf(".")
  if (dot <= 0 || dot === base.length - 1) return t("timeline.fileType")
  return base.slice(dot + 1).toUpperCase().slice(0, 6)
}

function previewKind(path: string): "html" | "svg" | undefined {
  const lower = name(path).toLowerCase()
  if (lower.endsWith(".svg")) return "svg"
  if (lower.endsWith(".html") || lower.endsWith(".htm")) return "html"
  return undefined
}

function absolute(path: string): string {
  const context = link?.value
  const base = (context?.base ?? "").replace(/\/+$/, "")
  return /^[/~]|^[A-Za-z]:[\\/]/.test(path) || base === "" ? path : `${base}/${path}`
}

async function open(path: string, reveal = false): Promise<void> {
  if (pending.value !== undefined) return
  pending.value = path
  try {
    const context = link?.value
    if (!reveal && context?.filePane && viewer.readable(context.sessionId)) {
      if (await viewer.open(context.sessionId, path)) return
    }
    if (canChooseWorkspace) {
      await openWorkspacePath(absolute(path), reveal)
    } else {
      await copyText(path)
      toast.push({ tone: "success", title: t("chat.pathCopied") })
    }
  } catch (cause) {
    toast.push({ tone: "danger", title: t("chat.openFailed"), description: String(cause) })
  } finally {
    pending.value = undefined
  }
}

async function previewFile(path: string): Promise<void> {
  const context = link?.value
  const kind = previewKind(path)
  if (context === undefined || kind === undefined || pending.value !== undefined) return
  pending.value = path
  try {
    const view = await chat.readFile(context.sessionId, absolute(path))
    if (view.kind !== "text" || view.text.trim() === "") {
      toast.push({ tone: "info", title: t("chat.openFailed"), description: t("files.binary") })
      return
    }
    previews.showArtifact(context.sessionId, { kind, code: view.text })
  } catch (cause) {
    toast.push({ tone: "danger", title: t("chat.openFailed"), description: String(cause) })
  } finally {
    pending.value = undefined
  }
}

function preview(artifact: Artifact): void {
  const context = link?.value
  if (context !== undefined) previews.showArtifact(context.sessionId, artifact)
}

function displayPath(path: string): string {
  const base = (link?.value?.base ?? "").replace(/\/+$/, "")
  return base !== "" && path.startsWith(`${base}/`) ? path.slice(base.length + 1) : path
}

async function copyPath(path: string): Promise<void> {
  try {
    await copyText(path)
    toast.push({ tone: "success", title: t("chat.pathCopied"), description: path })
  } catch {
    toast.push({ tone: "danger", title: t("chat.copyFailed") })
  }
}

function reference(path: string): void {
  const context = link?.value
  if (context === undefined) return
  const target = absolute(path)
  ui.requestComposerInsert(context.sessionId, fileLink(`@${displayPath(path)}`, target))
}

function openDiff(path: string): void {
  const context = link?.value
  if (context === undefined || context.filePane !== true) return
  panes.revealChange(context.sessionId, absolute(path))
}
</script>

<template>
  <ul v-if="files.length > 0 || artifacts.length > 0" class="turn-deliverables" :aria-label="t('timeline.deliveredFiles')">
    <li v-for="file in files" :key="file.path" class="delivery">
      <button type="button" class="ui-menu-item delivery-file" :title="file.path" :disabled="pending !== undefined" :aria-busy="pending === file.path" @click="open(file.path, $event.metaKey)">
        <File :size="17" aria-hidden="true" />
        <span class="delivery-text">
          <span class="delivery-title-row"><strong>{{ name(file.path) }}</strong><span class="ui-badge delivery-type" data-size="sm" data-tone="primary" data-mono>{{ fileType(file.path) }}</span></span>
          <small v-if="file.description" class="delivery-desc">{{ file.description }}</small>
          <small class="delivery-path">{{ displayPath(file.path) }}</small>
        </span>
      </button>
      <button v-if="context?.filePane === true && previewKind(file.path) !== undefined" type="button" class="ui-icon-button delivery-preview" data-size="sm" data-variant="ghost" :disabled="pending !== undefined" :aria-label="t('files.preview')" v-tooltip="t('files.preview')" @click="previewFile(file.path)">
        <AppWindow aria-hidden="true" />
      </button>
      <button v-if="canChooseWorkspace" type="button" class="ui-icon-button delivery-reveal" data-size="sm" data-variant="ghost" :aria-label="t('files.reveal')" v-tooltip="t('files.reveal')" :disabled="pending !== undefined" @click="open(file.path, true)">
        <FolderOpen aria-hidden="true" />
      </button>
      <div class="delivery-actions">
        <button v-if="context?.filePane === true" type="button" class="ui-icon-button" data-variant="ghost" data-size="sm" :aria-label="t('timeline.viewDiff')" v-tooltip="t('timeline.viewDiff')" @click="openDiff(file.path)"><FileDiff aria-hidden="true" /></button>
        <button type="button" class="ui-icon-button" data-variant="ghost" data-size="sm" :aria-label="t('files.copyPath')" v-tooltip="t('files.copyPath')" @click="copyPath(file.path)"><Copy aria-hidden="true" /></button>
        <button type="button" class="ui-icon-button" data-variant="ghost" data-size="sm" :disabled="link?.sessionId === undefined" :aria-label="t('timeline.referenceFile')" v-tooltip="t('timeline.referenceFile')" @click="reference(file.path)"><MessageSquarePlus aria-hidden="true" /></button>
      </div>
    </li>
    <li v-for="(artifact, index) in artifacts" :key="`artifact-${index}`" class="delivery">
      <button type="button" class="ui-menu-item delivery-file" @click="preview(artifact)">
        <Shapes v-if="artifact.kind === 'svg'" :size="17" aria-hidden="true" />
        <AppWindow v-else :size="17" aria-hidden="true" />
        <span class="delivery-text">
          <span class="delivery-title-row"><strong>{{ artifactTitle(artifact) ?? t(artifact.kind === "svg" ? "preview.svg" : "preview.html") }}</strong><span class="ui-badge delivery-type" data-size="sm" data-tone="primary" data-mono>{{ artifact.kind === "svg" ? "SVG" : "HTML" }}</span></span>
          <small>{{ t(artifact.kind === "svg" ? "timeline.artifactSvg" : "timeline.artifactHtml") }}</small>
        </span>
      </button>
    </li>
  </ul>
</template>

<style scoped>
.turn-deliverables { display: grid; flex: 0 0 100%; gap: var(--space-2); margin: var(--space-1) 0; padding: 0; list-style: none; }
.delivery { display: flex; min-width: 0; align-items: center; gap: var(--space-1); padding: var(--space-1); border: 1px solid var(--border); border-radius: var(--radius-lg); color: var(--foreground); }
.delivery-file { flex: 1; min-width: 0; height: auto; min-height: var(--control-md); align-items: center; text-align: left; }
.delivery-file > svg { flex: none; color: var(--muted-foreground); }
.delivery-text { display: grid; min-width: 0; }
.delivery-title-row { display: flex; min-width: 0; align-items: center; gap: var(--space-2); }
.delivery-title-row strong { min-width: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; font-weight: var(--weight-medium); }
.delivery-type { flex: none; }
.delivery-text small { overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.delivery-desc { color: var(--fg-2); }
.delivery-path { color: var(--muted-foreground); font-family: var(--font-mono); font-size: var(--text-2xs); }
.delivery-preview { flex: none; }
.delivery-reveal { flex: none; }
.delivery-actions { display: inline-flex; flex: none; align-items: center; gap: 1px; opacity: 0; pointer-events: none; transition: opacity var(--duration-hover) ease; }
.delivery:is(:hover, :focus-within) .delivery-actions { opacity: 1; pointer-events: auto; }
@media (hover: none) { .delivery-actions { opacity: 1; pointer-events: auto; } }
@media (prefers-reduced-motion: reduce) { .delivery-actions { transition: none; } }
</style>
