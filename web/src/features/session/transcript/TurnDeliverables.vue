<script setup lang="ts">
import { computed, inject, ref } from "vue"
import { useI18n } from "vue-i18n"
import { AppWindow, File, FolderOpen, Shapes } from "lucide-vue-next"
import { copyText } from "../../../clipboard"
import { LINK_CONTEXT } from "../../../components/link-context"
import { canChooseWorkspace, openWorkspacePath } from "../../../desktop"
import type { DeliveredFile } from "../../../rpc/protocol"
import { useSecretMask } from "../../../secret-mask"
import { useFilesStore } from "../../../stores/files"
import { artifactTitle, fencedArtifacts, usePreviewsStore, type Artifact } from "../../../stores/previews"
import { useToastStore } from "../../../stores/toast"

/**
 * What a turn delivered: the files the agent handed over, and the HTML pages and
 * SVG images its last reply wrote out, which run in the preview pane.
 */
const props = defineProps<{ files: readonly DeliveredFile[]; reply?: string }>()
const { t } = useI18n()
const link = inject(LINK_CONTEXT)
const viewer = useFilesStore()
const previews = usePreviewsStore()
const toast = useToastStore()
const mask = useSecretMask()
const pending = ref<string>()

/** Where the Session has a detail panel to run them in; with secrets masked, as the reply shows them. */
const artifacts = computed(() => link?.value?.filePane === true && props.reply !== undefined ? fencedArtifacts(mask.value(props.reply)) : [])

function name(path: string): string {
  return path.split(/[/\\]/).at(-1) ?? path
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
      await openWorkspacePath(path, reveal)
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

function preview(artifact: Artifact): void {
  const context = link?.value
  if (context !== undefined) previews.showArtifact(context.sessionId, artifact)
}
</script>

<template>
  <ul v-if="files.length > 0 || artifacts.length > 0" class="turn-deliverables" :aria-label="t('timeline.deliveredFiles')">
    <li v-for="file in files" :key="file.path" class="delivery">
      <button type="button" class="ui-menu-item delivery-file" :title="file.path" :disabled="pending !== undefined" :aria-busy="pending === file.path" @click="open(file.path, $event.metaKey)">
        <File :size="17" aria-hidden="true" />
        <span class="delivery-text">
          <strong>{{ name(file.path) }}</strong>
          <small v-if="file.description">{{ file.description }}</small>
        </span>
      </button>
      <button v-if="canChooseWorkspace" type="button" class="ui-icon-button delivery-reveal" data-size="sm" data-variant="ghost" :aria-label="t('files.reveal')" v-tooltip="t('files.reveal')" :disabled="pending !== undefined" @click="open(file.path, true)">
        <FolderOpen aria-hidden="true" />
      </button>
    </li>
    <li v-for="(artifact, index) in artifacts" :key="`artifact-${index}`" class="delivery">
      <button type="button" class="ui-menu-item delivery-file" @click="preview(artifact)">
        <Shapes v-if="artifact.kind === 'svg'" :size="17" aria-hidden="true" />
        <AppWindow v-else :size="17" aria-hidden="true" />
        <span class="delivery-text">
          <strong>{{ artifactTitle(artifact) ?? t(artifact.kind === "svg" ? "preview.svg" : "preview.html") }}</strong>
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
.delivery-text strong { overflow: hidden; text-overflow: ellipsis; white-space: nowrap; font-weight: var(--weight-medium); }
.delivery-text small { overflow: hidden; color: var(--muted-foreground); text-overflow: ellipsis; white-space: nowrap; }
.delivery-reveal { flex: none; }
</style>
