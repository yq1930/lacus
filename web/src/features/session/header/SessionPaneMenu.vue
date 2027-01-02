<script setup lang="ts">
import { computed, watch, type Component } from "vue"
import { useI18n } from "vue-i18n"
import { Activity, AppWindow, Check, FileDiff, Files, GitBranch, GitPullRequest, List, ListChecks, SquareTerminal, Users } from "lucide-vue-next"
import { shortcutText, type ShortcutCommand } from "../../../app/shortcuts"
import { MAIN_BRANCH } from "../../../rpc/protocol"
import { useChatStore } from "../../../stores/chat"
import { useConnectionStore } from "../../../stores/connection"
import { useFilesStore } from "../../../stores/files"
import { useGitStore } from "../../../stores/git"
import { usePanesStore, type DetailView } from "../../../stores/panes"
import { useSessionsStore } from "../../../stores/sessions"
import { changedFileCount } from "../../panes/changes/session-changes"

type PaneItem = { view: DetailView; icon: Component; label: string; command?: ShortcutCommand; count?: number; tone?: "primary" | "warning" }

/**
 * The right panel's views as items of the session header's menu, as Claude Code's: an icon and a
 * name each, a count where the view has one; checked while it shows.
 */
const props = defineProps<{ sessionId: string }>()
const { t } = useI18n()
const chat = useChatStore()
const connection = useConnectionStore()
const files = useFilesStore()
const git = useGitStore()
const panes = usePanesStore()
const sessions = useSessionsStore()

const view = computed(() => chat.views[props.sessionId])
const layout = computed(() => panes.of(props.sessionId))
const shown = (detail: DetailView) => layout.value.open && layout.value.view === detail
const cwd = computed(() => sessions.byId.get(props.sessionId)?.cwd)
watch(cwd, (path) => { if (path !== undefined && path !== "") void git.inspect([path], git.places[path]?.root === undefined) }, { immediate: true })

const items = computed<PaneItem[]>(() => {
  const structural = view.value?.structuralRows ?? view.value?.rows ?? []
  const changed = changedFileCount(structural, cwd.value)
  const hasPlan = view.value?.planning === true || view.value?.approvedPlan !== undefined || (view.value?.todos.length ?? 0) > 0 || structural.some((row) => row.kind === "tool" && row.name === "exit_plan_mode") === true
  const tasks = view.value?.backgroundTasks.filter((task) => !task.finish).length ?? 0
  const members = view.value?.members ?? []
  const working = members.filter((member) => !member.finish).length
  const lines = view.value?.lines.filter((line) => line.id !== MAIN_BRANCH) ?? []
  const linesBusy = lines.some((line) => line.state.kind === "working" || view.value?.approvals.some((request) => request.branchId === line.id))
  const gitCount = cwd.value !== undefined ? Object.keys(git.changesFor(cwd.value) ?? {}).length : 0
  return [
    { view: "details", icon: List, label: t("details.title") },
    ...(changed > 0 || view.value?.hasOlder || shown("changes") ? [{ view: "changes" as const, icon: FileDiff, label: t("sessionChanges.title"), command: "toggleDiff" as const, ...(changed > 0 ? { count: changed } : {}) }] : []),
    ...(files.readable(props.sessionId) ? [{ view: "files" as const, icon: Files, label: t("files.title"), command: "toggleFiles" as const }] : []),
    { view: "preview", icon: AppWindow, label: t("preview.title"), command: "togglePreview" as const },
    ...(connection.supports("terminal.open") ? [{ view: "terminal" as const, icon: SquareTerminal, label: t("terminal.title"), command: "toggleTerminal" as const }] : []),
    ...(hasPlan || shown("plan") ? [{ view: "plan" as const, icon: ListChecks, label: t("plan.panel"), command: "togglePlan" as const }] : []),
    { view: "tasks", icon: Activity, label: t("tasks.title"), ...(tasks > 0 ? { count: tasks, tone: "primary" as const } : {}) },
    ...(members.length > 0 || shown("members") ? [{ view: "members" as const, icon: Users, label: t("members.title"), ...(working > 0 ? { count: working, tone: "primary" as const } : {}) }] : []),
    ...(git.available && cwd.value !== undefined && git.places[cwd.value]?.root !== undefined ? [{ view: "git" as const, icon: GitPullRequest, label: t("git.tab"), command: "toggleGit" as const, ...(gitCount > 0 ? { count: gitCount } : {}) }] : []),
    ...(connection.supports("session.branch_end") ? [{ view: "lines" as const, icon: GitBranch, label: t("lines.title"), ...(lines.length > 0 ? { count: lines.length, ...(linesBusy ? { tone: "warning" as const } : {}) } : {}) }] : []),
  ]
})

function toggle(item: PaneItem): void {
  if (item.view === "lines") panes.toggleLines(props.sessionId)
  else if (item.view === "members" && !shown("members")) panes.openMember(props.sessionId, undefined)
  else panes.toggle(props.sessionId, item.view)
}
</script>

<template>
  <p class="ui-menu-label">{{ t("detail.views") }}</p>
  <button
    v-for="item in items"
    :key="item.view"
    type="button"
    role="menuitemcheckbox"
    class="ui-menu-item"
    :aria-checked="shown(item.view)"
    @click="toggle(item)"
  >
    <component :is="item.icon" aria-hidden="true" />
    <span class="pane-label">{{ item.label }}</span>
    <span class="pane-trailing">
      <span v-if="item.count !== undefined" class="pane-count" :data-tone="item.tone">{{ item.count }}</span>
      <kbd v-if="item.command && shortcutText(item.command)" class="pane-shortcut">{{ shortcutText(item.command) }}</kbd>
      <Check v-if="shown(item.view)" class="pane-check" aria-hidden="true" />
    </span>
  </button>
</template>

<style scoped>
.pane-label { min-width: 0; flex: 1; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.pane-trailing { display: inline-flex; flex: none; align-items: center; gap: 6px; margin-left: auto; }
.pane-count { color: var(--muted-foreground); font-family: var(--font-mono); font-size: var(--text-xs); font-variant-numeric: tabular-nums; }
.pane-count[data-tone="primary"] { color: var(--primary-ink); }
.pane-count[data-tone="warning"] { color: var(--warning); }
.pane-shortcut { color: var(--muted-foreground); font-family: var(--font-mono); font-size: var(--text-2xs); }
.pane-check { width: 14px; height: 14px; flex: none; color: var(--primary-ink); }
</style>
