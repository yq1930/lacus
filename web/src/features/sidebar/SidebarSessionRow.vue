<script setup lang="ts">
import { computed, ref } from "vue"
import { RouterLink } from "vue-router"
import { useI18n } from "vue-i18n"
import { Archive, LoaderCircle, TriangleAlert } from "lucide-vue-next"
import type { TimelineRow } from "../../projection"
import { useChatStore, type SessionView } from "../../stores/chat"
import { useConnectionStore } from "../../stores/connection"
import { useGitStore } from "../../stores/git"
import { sessionName, useSessionsStore } from "../../stores/sessions"
import type { SessionSummary } from "../../rpc/protocol"
import SessionRowMenu from "./SessionRowMenu.vue"
import { useSessionState } from "./session-state"
import type { SessionAction } from "./session-actions"
import { useMinuteClock } from "../session/transcript/minute-clock"
import { formatRelativeTimeShort } from "../session/transcript/timeline-time"
import { useComposerDrafts } from "../session/composer/composer-drafts"
import { formatTokens, formatUsd } from "../session/composer/usage-format"
import { useModelsStore } from "../../stores/models"
import { sessionContextPressure, sessionEstimatedCost } from "./session-metrics"

/**
 * A Session in the sidebar: as in Claude Code desktop, its title (and `workspace` where the list
 * mixes workspaces), a warning triangle while it waits on the operator, a spinner while it runs and
 * a dot while it has news, then what can be done with it, which a right click on the row opens too.
 * A Collaboration member, listed where the sidebar shows members, is marked as one.
 */
const props = defineProps<{ session: SessionSummary; workspace?: string; activeSessionId?: string; busy?: boolean; query?: string; located?: boolean }>()
const emit = defineEmits<{ navigate: []; action: [kind: SessionAction, session: SessionSummary]; copy: [path: string] }>()
const { t, locale } = useI18n()
const stateOf = useSessionState()
const drafts = useComposerDrafts()
const menu = ref<InstanceType<typeof SessionRowMenu>>()
const connection = useConnectionStore()
const chat = useChatStore()
const models = useModelsStore()
const state = computed(() => stateOf(props.session))
const view = computed(() => chat.views[props.session.sessionId])
const pressure = computed(() => sessionContextPressure(view.value))
const contextTitle = computed(() => pressure.value === undefined ? undefined : `${formatTokens(pressure.value.used)} / ${formatTokens(pressure.value.limit)} (${pressure.value.percent}%)`)
const cost = computed(() => sessionEstimatedCost(view.value, (model) => models.priceOf(model)))
const costLabel = computed(() => cost.value !== undefined && cost.value >= 0.10 ? formatUsd(cost.value, locale.value) : undefined)
const hasDraft = computed(() => drafts.hasDraft(`session:${props.session.sessionId}:main`))
const name = computed(() => sessionName(props.session))
type TitleSegment = { text: string; hit: boolean }
const titleSegments = computed<TitleSegment[]>(() => {
  const text = name.value
  const needle = props.query?.trim().toLocaleLowerCase() ?? ""
  if (needle === "" || text === "") return [{ text, hit: false }]
  const pattern = new RegExp(`(${needle.replace(/[.*+?^${}()|[\]\\]/g, "\\$&")})`, "gi")
  const segments: TitleSegment[] = []
  let last = 0
  for (const match of text.matchAll(pattern)) {
    const index = match.index ?? 0
    if (index > last) segments.push({ text: text.slice(last, index), hit: false })
    segments.push({ text: match[0], hit: true })
    last = index + match[0].length
  }
  if (last < text.length) segments.push({ text: text.slice(last), hit: false })
  return segments.length === 0 ? [{ text, hit: false }] : segments
})
const git = useGitStore()
/** A Session in a linked worktree sits under its main repository, marked with the worktree's branch. */
const branch = computed(() => git.linkedMain(props.session.cwd) === undefined ? undefined : git.places[props.session.cwd]?.branch)
const sessions = useSessionsStore()
/** The Session that started this member, by its title, where it is known. */
const leader = computed(() => {
  const parent = props.session.parentSessionId === undefined ? undefined : sessions.byId.get(props.session.parentSessionId)
  return parent === undefined ? undefined : sessionName(parent)
})
const now = useMinuteClock()
const when = computed(() => formatRelativeTimeShort(new Date(props.session.updatedAt), now.value))

function activityFrom(rows: readonly TimelineRow[]): string | undefined {
  for (let index = rows.length - 1; index >= 0; index--) {
    const row = rows[index]!
    if (row.kind === "tool" && row.pending) return t("sidebar.live.tool", { name: row.name })
    if (row.kind === "thinking" && row.streaming) return t("sidebar.live.thinking")
  }
  return undefined
}

function currentActivity(current: SessionView): string | undefined {
  const candidates: readonly (readonly TimelineRow[])[] = [
    current.transcript.active,
    ...Object.values(current.branches).filter((branch) => branch.running).map((branch) => branch.rows),
  ]
  for (const rows of candidates) {
    const found = activityFrom(rows)
    if (found !== undefined) return found
  }
  return undefined
}

/** A concise live hint from the Session view already in memory; never fetches anything. */
const live = computed<{ text: string; tone: "warning" | "primary" } | undefined>(() => {
  const current = view.value
  if (current === undefined) return undefined
  if (current.approvals.length > 0) return { tone: "warning", text: t("sidebar.live.approvals", { count: current.approvals.length }, current.approvals.length) }
  if (current.questions.length > 0) return { tone: "warning", text: t("sidebar.live.question") }
  if (current.reviews.length > 0) return { tone: "warning", text: t("sidebar.live.plan") }
  if (state.value !== "running" && current.running !== true && current.sessionRunning !== true) return undefined
  return { tone: "primary", text: currentActivity(current) ?? t("sidebar.live.thinking") }
})

function archive(event?: MouseEvent): void {
  event?.stopPropagation?.()
  emit("action", "archive", props.session)
}
</script>

<template>
  <li class="session-row" :data-session-id="session.sessionId" :data-waiting="state === 'waiting' ? 'true' : undefined" :data-failed="state === 'failed' ? 'true' : undefined" :data-located="located ? '' : undefined" @contextmenu.prevent="menu?.open($event)">
    <RouterLink
      class="session-open"
      :to="{ name: 'chat-session', params: { sessionId: session.sessionId } }"
      :data-open="session.sessionId === activeSessionId ? 'true' : undefined"
      :aria-current="session.sessionId === activeSessionId ? 'page' : undefined"
      :title="session.title ?? session.preview"
      @click="emit('navigate')"
    >
      <strong><template v-for="(segment, index) in titleSegments" :key="index"><mark v-if="segment.hit" class="session-title-hit">{{ segment.text }}</mark><template v-else>{{ segment.text }}</template></template></strong>
      <span v-if="live" class="ui-badge session-live" data-size="sm" :data-tone="live.tone" :title="live.text"><span class="session-live-text">{{ live.text }}</span></span>
      <span v-if="pressure" class="ui-badge session-context" data-size="sm" :data-tone="pressure.tone" :title="contextTitle" :aria-label="contextTitle">{{ pressure.percent }}%</span>
      <span v-if="costLabel" class="session-cost" :data-quiet="pressure?.tone !== 'danger' && pressure?.tone !== 'warning' ? '' : undefined" :title="`${t('usage.estimatedCost')}: ${costLabel}`">{{ costLabel }}</span>
      <span v-if="hasDraft && session.sessionId !== activeSessionId" class="session-draft" :title="t('sidebar.draft')">{{ t("sidebar.draft") }}</span>
      <span v-if="session.parentSessionId && (session.title ?? session.preview) !== undefined" class="session-member" :title="leader ? t('sidebar.memberOf', { name: leader }) : undefined">{{ t("sidebar.member") }}</span>
      <span v-if="branch" class="session-branch" :title="branch"><span class="session-branch-text">{{ branch }}</span></span>
      <span v-if="workspace" class="session-workspace">{{ workspace }}</span>
      <span v-if="state !== 'idle'" class="sr-only">, {{ t(`sidebar.state.${state}`) }}</span>
      <span class="session-state" aria-hidden="true">
        <LoaderCircle v-if="state === 'running'" class="is-spinning session-spinner" :size="13" />
        <TriangleAlert v-else-if="state === 'waiting'" class="session-warn" :size="13" />
        <span v-else-if="state === 'failed'" class="status-dot" data-state="failed" :title="t('sidebar.state.failed')" />
        <span v-else-if="state === 'unread'" class="status-dot" data-state="unread" />
      </span>
      <time class="session-time" :datetime="new Date(session.updatedAt).toISOString()">{{ when }}</time>
    </RouterLink>
    <span class="session-actions">
      <button
        v-if="connection.supports('session.archive')"
        type="button"
        class="ui-icon-button session-archive"
        data-variant="ghost"
        data-size="sm"
        :disabled="busy || session.running || connection.phase !== 'connected'"
        :aria-label="t('sidebar.archiveSession', { name })"
        :title="session.running ? t('sessions.locked') : undefined"
        v-tooltip="session.running ? t('sessions.locked') : t('sidebar.archive')"
        @click="archive"
      ><Archive aria-hidden="true" /></button>
      <SessionRowMenu ref="menu" :session="session" :active-session-id="activeSessionId" :busy="busy" @action="(kind, row) => emit('action', kind, row)" @copy="(path) => emit('copy', path)" />
    </span>
  </li>
</template>

<style scoped>
.session-row { position: relative; display: flex; min-width: 0; align-items: center; gap: 2px; --_action-bg: color-mix(in oklab, var(--sidebar-foreground) 5%, var(--sidebar)); }
.session-row:has(.session-open[data-open="true"]):not([data-waiting="true"]) { --_action-bg: var(--card); }
:global(.dark .session-row:has(.session-open[data-open="true"]):not([data-waiting="true"])) { --_action-bg: color-mix(in oklab, rgb(227 247 255) 10%, var(--sidebar)); }
.session-row[data-waiting="true"] { --_action-bg: color-mix(in oklab, var(--warning) 10%, var(--sidebar)); }
.session-row[data-failed="true"] { --_action-bg: color-mix(in oklab, var(--danger) 8%, var(--sidebar)); }
.session-row[data-located] { animation: session-locate-pulse 900ms ease-out; }
.session-title-hit { padding: 0; border-radius: 2px; background: color-mix(in oklab, var(--primary) 24%, transparent); color: var(--foreground); }
@keyframes session-locate-pulse {
  0%, 100% { background: transparent; box-shadow: none; }
  25% { background: color-mix(in oklab, var(--primary) 20%, var(--sidebar)); box-shadow: inset 0 0 0 2px color-mix(in oklab, var(--primary) 55%, transparent); }
}
@media (prefers-reduced-motion: reduce) {
  .session-row[data-located] { animation: none; background: color-mix(in oklab, var(--primary) 16%, var(--sidebar)); box-shadow: inset 0 0 0 2px color-mix(in oklab, var(--primary) 55%, transparent); }
  .session-time, .session-state, .session-actions { transition: none; }
}
:global(.dark .session-row[data-waiting="true"]) { --_action-bg: color-mix(in oklab, var(--warning) 10%, var(--sidebar)); }
.session-row .session-open { flex: 1; min-width: 0; overflow: hidden; }
.session-row .session-open > strong { min-width: 72px; flex: 1 1 104px; }
.session-branch, .session-member { display: inline-flex; height: 18px; max-width: 72px; flex: 0 1 auto; align-items: center; justify-content: center; overflow: hidden; padding: 0 6px; border: 1px solid color-mix(in oklab, var(--border) 85%, transparent); border-radius: var(--radius-pill); background: color-mix(in oklab, var(--sidebar-foreground) 5%, transparent); color: var(--muted-foreground); font-size: var(--text-2xs); font-weight: var(--weight-regular); line-height: 1.15; white-space: nowrap; }
.session-branch { font-family: var(--font-mono); }
.session-branch-text { min-width: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.session-live { min-width: 0; max-width: 32%; flex: 0 1 auto; overflow: hidden; }
.session-live-text { display: block; min-width: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.session-context { flex: none; font-family: var(--font-mono); font-variant-numeric: tabular-nums; }
.session-cost { flex: none; color: var(--muted-foreground); font-family: var(--font-mono); font-size: var(--text-2xs); font-variant-numeric: tabular-nums; line-height: 1; opacity: .72; }
.session-cost[data-quiet] { opacity: .58; }
.session-draft { display: inline-flex; height: 18px; flex: none; align-items: center; justify-content: center; padding: 0 6px; border: 1px solid color-mix(in oklab, var(--primary) 35%, var(--border)); border-radius: var(--radius-pill); background: var(--primary-soft); color: var(--primary-ink); font-size: var(--text-2xs); font-weight: var(--weight-medium); line-height: 1.15; white-space: nowrap; }
.session-workspace { min-width: 0; max-width: 112px; flex: none; overflow: hidden; color: var(--muted-foreground); font-size: var(--text-xs); font-weight: var(--weight-regular); text-overflow: ellipsis; white-space: nowrap; }
.session-state { display: grid; width: 14px; height: 14px; flex: none; place-items: center; color: var(--muted-foreground); transition: opacity var(--duration-hover) ease; }
.session-spinner { color: var(--primary); }
.session-warn { color: var(--warning); }
.session-time { flex: none; color: var(--muted-foreground); font-family: var(--font-mono); font-size: var(--text-2xs); font-variant-numeric: tabular-nums; line-height: 1; transition: opacity var(--duration-hover) ease; }
.session-actions { position: absolute; top: 0; right: var(--space-1); bottom: 0; z-index: 1; display: flex; align-items: center; gap: 1px; padding-left: var(--space-4); border-radius: 0 var(--control-sm-radius) var(--control-sm-radius) 0; background: linear-gradient(to right, transparent, var(--_action-bg) 16px, var(--_action-bg)); opacity: 0; pointer-events: none; transition: opacity var(--duration-hover) ease; }
.session-row:is(:hover, :focus-within) .session-actions, .session-actions:has([aria-expanded="true"]) { opacity: 1; pointer-events: auto; }
.session-row:is(:hover, :focus-within) :is(.session-time, .session-state), .session-row:has(.session-actions [aria-expanded="true"]) :is(.session-time, .session-state) { opacity: 0; }
@media (hover: none) {
  .session-actions { position: static; padding-left: 0; border-radius: 0; background: none; opacity: 1; pointer-events: auto; }
  .session-row:is(:hover, :focus-within) :is(.session-time, .session-state) { opacity: 1; }
}
</style>
