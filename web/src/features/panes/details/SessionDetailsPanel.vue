<script setup lang="ts">
import { computed } from "vue"
import { useI18n } from "vue-i18n"
import { Box, Copy, FileDiff, FileText, Files, Fingerprint, Folder, GitBranch, Laptop, SquareTerminal } from "lucide-vue-next"
import { copyText } from "../../../clipboard"
import { useChatStore } from "../../../stores/chat"
import { useFilesStore } from "../../../stores/files"
import { useGitStore } from "../../../stores/git"
import { useModelsStore } from "../../../stores/models"
import { usePanesStore } from "../../../stores/panes"
import { useSessionsStore, workspaceName } from "../../../stores/sessions"
import { useToastStore } from "../../../stores/toast"
import { useTerminalsStore } from "../../../stores/terminals"
import { cacheHitRatio, formatShare, formatTokens } from "../../session/composer/usage-format"
import { sessionChanges, workspacePath } from "../changes/session-changes"

/**
 * A Session's details, as Claude Code's session panel: where it works and what it has changed.
 * What fills its context window opens from the composer's dial, and its model usage from the
 * usage button at the foot of the sidebar.
 */
const props = defineProps<{ sessionId: string }>()
const { t } = useI18n()
const chat = useChatStore()
const files = useFilesStore()
const git = useGitStore()
const models = useModelsStore()
const panes = usePanesStore()
const sessions = useSessionsStore()
const toast = useToastStore()
const terminals = useTerminalsStore()

const view = computed(() => chat.views[props.sessionId])
const summary = computed(() => sessions.byId.get(props.sessionId))
const cwd = computed(() => summary.value?.cwd)
const workspace = computed(() => cwd.value === undefined ? undefined : git.linkedMain(cwd.value) ?? cwd.value)
const place = computed(() => cwd.value === undefined ? undefined : git.places[cwd.value])
const branch = computed(() => place.value?.root === undefined ? undefined : place.value.branch ?? t("git.detached"))
const model = computed(() => {
  const id = view.value?.model ?? summary.value?.model
  return id === undefined ? undefined : { name: models.nameOf(id), provider: models.providers?.find((provider) => provider.providerId === id.providerId)?.name }
})
const contextUsage = computed(() => view.value?.contextUsage)
const usageReport = computed(() => view.value?.usageReport)
const contextPercent = computed(() => {
  const usage = contextUsage.value
  if (usage === undefined || usage.contextWindow <= 0) return undefined
  return Math.min(100, Math.max(0, usage.estimatedInputTokens / usage.contextWindow * 100))
})
const contextPercentLabel = computed(() => contextPercent.value === undefined ? "" : `${Math.round(contextPercent.value)}%`)
const hasReport = computed(() => {
  const report = usageReport.value
  return report !== undefined && (report.calls > 0 || report.totalTokens > 0)
})
const hasUsage = computed(() => contextPercent.value !== undefined || hasReport.value)
const cacheHit = computed(() => {
  const report = usageReport.value
  return report === undefined ? undefined : cacheHitRatio(report)
})
const cacheHitLabel = computed(() => cacheHit.value === undefined ? "—" : formatShare(cacheHit.value))
const totalTokensLabel = computed(() => {
  const report = usageReport.value
  return report === undefined ? "" : formatTokens(report.totalTokens)
})
const canFiles = computed(() => files.readable(props.sessionId))
const canGit = computed(() => git.available && cwd.value !== undefined && place.value?.root !== undefined)
const canTerminal = computed(() => terminals.available)

const changed = computed(() => sessionChanges(view.value?.rows ?? [], cwd.value))
const added = computed(() => changed.value.reduce((total, file) => total + file.added, 0))
const removed = computed(() => changed.value.reduce((total, file) => total + file.removed, 0))
const CHANGED_SHOWN = 5
/** The first changed files, each named with the folder it sits in under the workspace. */
const shownChanges = computed(() => changed.value.slice(0, CHANGED_SHOWN).map((file) => {
  const shown = workspacePath(file.path, cwd.value)
  const cut = shown.lastIndexOf("/")
  return { path: file.path, name: shown.slice(cut + 1), folder: cut > 0 ? shown.slice(0, cut) : "" }
}))

function message(cause: unknown): string {
  return cause instanceof Error && cause.message ? cause.message : String(cause)
}

function openFile(path: string): void {
  void files.open(props.sessionId, path, undefined, true).catch((cause: unknown) => {
    toast.push({ tone: "danger", title: t("chat.openFailed"), description: message(cause) })
  })
}

async function copyField(value: string | undefined, titleKey: "chat.pathCopied" | "git.branchCopied" | "session.idCopied"): Promise<void> {
  if (value === undefined || value === "") return
  try {
    await copyText(value)
    toast.push({ tone: "success", title: t(titleKey), description: value })
  } catch {
    toast.push({ tone: "danger", title: t("chat.copyFailed") })
  }
}
</script>

<template>
  <div class="session-details app-scroll-viewport">
    <section class="details-section" :aria-labelledby="`${sessionId}-environment`">
      <h3 :id="`${sessionId}-environment`">{{ t("details.environment") }}</h3>
      <p v-if="workspace !== undefined" class="details-row" :title="workspace"><Laptop aria-hidden="true" /><span>{{ workspaceName(workspace) }}</span></p>
      <div v-if="cwd" class="details-row details-copy-row" :title="cwd">
        <Folder aria-hidden="true" /><span class="details-path">{{ cwd }}</span>
        <button type="button" class="ui-icon-button details-copy" data-variant="ghost" data-size="xs" :aria-label="t('workspace.copyPath')" v-tooltip="t('workspace.copyPath')" @click="copyField(cwd, 'chat.pathCopied')"><Copy aria-hidden="true" /></button>
      </div>
      <div v-if="branch" class="details-row details-copy-row" :title="branch">
        <button type="button" class="details-branch-link" @click="panes.show(sessionId, 'git')"><GitBranch aria-hidden="true" /><span>{{ branch }}</span></button>
        <button v-if="place?.branch !== undefined" type="button" class="ui-icon-button details-copy" data-variant="ghost" data-size="xs" :aria-label="t('git.copyBranch')" v-tooltip="t('git.copyBranch')" @click="copyField(branch, 'git.branchCopied')"><Copy aria-hidden="true" /></button>
      </div>
      <div class="details-row details-copy-row" :title="sessionId">
        <Fingerprint aria-hidden="true" /><span class="details-mono">{{ sessionId }}</span>
        <button type="button" class="ui-icon-button details-copy" data-variant="ghost" data-size="xs" :aria-label="t('session.copyId')" v-tooltip="t('session.copyId')" @click="copyField(sessionId, 'session.idCopied')"><Copy aria-hidden="true" /></button>
      </div>
      <p v-if="model" class="details-row"><Box aria-hidden="true" /><span>{{ model.name }}</span><small v-if="model.provider">{{ model.provider }}</small></p>
    </section>

    <section v-if="hasUsage" class="details-section" :aria-labelledby="`${sessionId}-usage`">
      <header class="details-heading">
        <h3 :id="`${sessionId}-usage`">{{ t("details.usage") }}</h3>
      </header>
      <div class="details-usage">
        <template v-if="contextPercent !== undefined">
          <div class="details-usage-bar" role="progressbar" :aria-label="t('composer.contextUsage')" aria-valuemin="0" aria-valuemax="100" :aria-valuenow="Math.round(contextPercent)">
            <span :style="{ width: `${contextPercent}%` }" />
          </div>
          <div class="details-usage-row"><span>{{ t("composer.contextUsage") }}</span><small>{{ contextPercentLabel }}</small></div>
        </template>
        <div v-if="hasReport" class="details-usage-stats">
          <span><small>{{ t("stats.hitRate") }}</small><strong>{{ cacheHitLabel }}</strong></span>
          <span><small>{{ t("stats.total") }}</small><strong>{{ totalTokensLabel }}</strong></span>
        </div>
      </div>
    </section>

    <section class="details-section details-shortcuts-section" :aria-label="t('details.shortcuts')">
      <div class="details-shortcuts" role="group" :aria-label="t('details.shortcuts')">
        <button type="button" class="ui-button" data-variant="secondary" data-size="xs" @click="panes.show(sessionId, 'changes')"><FileDiff aria-hidden="true" />{{ t("sessionChanges.title") }}</button>
        <button v-if="canGit" type="button" class="ui-button" data-variant="secondary" data-size="xs" @click="panes.show(sessionId, 'git')"><GitBranch aria-hidden="true" />{{ t("git.tab") }}</button>
        <button v-if="canTerminal" type="button" class="ui-button" data-variant="secondary" data-size="xs" @click="panes.show(sessionId, 'terminal')"><SquareTerminal aria-hidden="true" />{{ t("terminal.title") }}</button>
        <button v-if="canFiles" type="button" class="ui-button" data-variant="secondary" data-size="xs" @click="panes.show(sessionId, 'files')"><Files aria-hidden="true" />{{ t("files.title") }}</button>
      </div>
    </section>

    <section v-if="changed.length > 0" class="details-section" :aria-labelledby="`${sessionId}-changes`">
      <header class="details-heading">
        <h3 :id="`${sessionId}-changes`">{{ t("details.changes") }}</h3>
      </header>
      <button type="button" class="details-row details-file details-stat" @click="panes.show(sessionId, 'changes')"><FileDiff aria-hidden="true" /><span class="is-added">+{{ added.toLocaleString() }}</span><span class="is-removed">−{{ removed.toLocaleString() }}</span></button>
      <button v-for="file in shownChanges" :key="file.path" type="button" class="details-row details-file" :title="file.path" @click="openFile(file.path)">
        <FileText aria-hidden="true" /><span>{{ file.name }}</span><small v-if="file.folder">{{ file.folder }}</small>
      </button>
      <button v-if="changed.length > CHANGED_SHOWN" type="button" class="details-more" @click="panes.show(sessionId, 'changes')">{{ t("details.showAll", { count: changed.length }) }}</button>
    </section>
  </div>
</template>

<style scoped>
.session-details { display: flex; min-height: 0; flex-direction: column; overflow-y: auto; padding: 0 var(--space-4) var(--space-6); }
.details-section { display: grid; gap: 2px; padding-block: var(--space-4); }
.details-section + .details-section { border-top: 1px solid var(--border); }
.details-section h3 { margin: 0 0 var(--space-2); font-size: var(--text-md); font-weight: var(--weight-medium); }
.details-heading { display: flex; align-items: center; justify-content: space-between; gap: var(--space-2); }
.details-heading h3 { margin-bottom: var(--space-1); }
.details-row { display: flex; min-width: 0; min-height: var(--control-sm); align-items: center; gap: var(--space-3); margin: 0; padding: 0; color: var(--foreground); font: inherit; font-size: var(--text-md); }
.details-row > svg { width: 16px; height: 16px; flex: none; color: var(--muted-foreground); }
.details-row > span { min-width: 0; flex: none; max-width: 60%; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.details-row > small { min-width: 0; flex: 1; overflow: hidden; color: var(--muted-foreground); font-size: var(--text-xs); text-overflow: ellipsis; white-space: nowrap; }
.details-row > .details-path { max-width: none; flex: 1; color: var(--muted-foreground); font-size: var(--text-sm); }
.details-row > .details-mono { max-width: none; flex: 1; color: var(--muted-foreground); font-family: var(--font-mono); font-size: var(--text-xs); }
.details-copy-row > .details-copy { flex: none; margin-left: auto; color: var(--muted-foreground); }
.details-branch-link { display: flex; min-width: 0; flex: 1; align-items: center; gap: var(--space-3); padding: 0; border: 0; background: transparent; color: var(--foreground); font: inherit; font-size: var(--text-md); text-align: left; cursor: pointer; }
.details-branch-link > svg { width: 16px; height: 16px; flex: none; color: var(--muted-foreground); }
.details-branch-link > span { min-width: 0; max-width: 100%; flex: 1; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.details-branch-link:hover > span { color: var(--primary-ink); }
.details-branch-link:focus-visible { outline: none; box-shadow: var(--focus-ring); border-radius: var(--control-xs-radius); }
.details-usage { display: grid; gap: var(--space-2); }
.details-usage-bar { height: 2px; overflow: hidden; border-radius: var(--radius-pill); background: color-mix(in oklab, var(--border) 75%, transparent); }
.details-usage-bar > span { display: block; height: 100%; border-radius: inherit; background: var(--primary); transition: width var(--duration-hover) var(--ease-out); }
.details-usage-row { display: flex; align-items: baseline; justify-content: space-between; gap: var(--space-2); color: var(--muted-foreground); font-size: var(--text-xs); }
.details-usage-row small { color: var(--foreground); font-family: var(--font-mono); font-variant-numeric: tabular-nums; }
.details-usage-stats { display: grid; grid-template-columns: repeat(2, minmax(0, 1fr)); gap: var(--space-2); }
.details-usage-stats > span { display: grid; min-width: 0; gap: 1px; padding: var(--space-1) var(--space-2); border: 1px solid color-mix(in oklab, var(--border) 80%, transparent); border-radius: var(--control-sm-radius); background: var(--card); }
.details-usage-stats small { color: var(--muted-foreground); font-size: var(--text-2xs); }
.details-usage-stats strong { overflow: hidden; color: var(--foreground); font-family: var(--font-mono); font-size: var(--text-sm); font-weight: var(--weight-medium); font-variant-numeric: tabular-nums; text-overflow: ellipsis; white-space: nowrap; }
.details-shortcuts { display: flex; flex-wrap: wrap; gap: var(--space-1); }
.details-shortcuts .ui-button { flex: 1 1 auto; justify-content: center; }
.details-file { width: 100%; border: 0; border-radius: var(--control-sm-radius); background: transparent; cursor: pointer; text-align: left; }
.details-file:hover { background: var(--hover); }
.details-stat { gap: var(--space-2); font-variant-numeric: tabular-nums; }
.is-added { color: var(--success); }
.is-removed { color: var(--danger); }
.details-more { justify-self: start; margin-top: 2px; padding: 4px var(--space-1); border: 0; background: transparent; color: var(--muted-foreground); font-size: var(--text-sm); cursor: pointer; }
.details-more:hover { color: var(--foreground); }
@media (prefers-reduced-motion: reduce) {
  .details-usage-bar > span { transition: none; }
}
</style>
