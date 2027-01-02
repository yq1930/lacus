<script setup lang="ts">
import { computed, onActivated, onBeforeUnmount, onDeactivated, onMounted, ref, watch } from "vue"
import { useI18n } from "vue-i18n"
import { ChevronLeft, Copy, GitBranch, LoaderCircle, MessageSquarePlus, Square } from "lucide-vue-next"
import { copyText } from "../../../clipboard"
import { useSecretMask } from "../../../secret-mask"
import { useChatStore, type SessionMember } from "../../../stores/chat"
import { useConnectionStore } from "../../../stores/connection"
import { useModelsStore } from "../../../stores/models"
import { usePanesStore } from "../../../stores/panes"
import { useToastStore } from "../../../stores/toast"
import { useUiStore } from "../../../stores/ui"
import TimelineView from "../../session/transcript/TimelineView.vue"
import { formatElapsedSeconds } from "../../session/transcript/timeline-time"
import { formatTokens, formatUsd } from "../../session/composer/usage-format"
import { reportCost } from "../../stats/stats"
import { memberStatus, memberTask } from "./member-state"
import { useMemberUsageReports } from "./member-usage"
import { useMemberStop } from "./stop-members"

/** One member's own Session, read-only: its transcript as it works, and a stop while it runs. */
const props = defineProps<{ member: SessionMember; sessionId?: string }>()
const emit = defineEmits<{ back: [] }>()
const { t, locale } = useI18n()
const shown = useSecretMask()
const chat = useChatStore()
const connection = useConnectionStore()
const models = useModelsStore()
const panes = usePanesStore()
const toast = useToastStore()
const ui = useUiStore()
const root = ref<HTMLElement>()
const { stoppingIds, stopOne } = useMemberStop(() => props.member.sessionId ?? "")

let active = true
watch(() => props.member.sessionId, (sessionId) => { if (sessionId !== undefined) chat.open(sessionId) }, { immediate: true })
watch(() => connection.phase, (phase) => {
  if (!active || phase !== "connected" || props.member.sessionId === undefined) return
  chat.open(props.member.sessionId)
})
const view = computed(() => props.member.sessionId === undefined ? undefined : chat.views[props.member.sessionId])
const status = computed(() => memberStatus(props.member))
const stopping = computed(() => props.member.sessionId !== undefined && stoppingIds.value.has(props.member.sessionId))
const report = computed(() => props.member.finish?.text ?? "")
const mainSessionId = computed(() => props.sessionId ?? props.member.sessionId)
const memberUsage = useMemberUsageReports(() => [props.member], () => props.member.sessionId)
const memberModel = computed(() => memberUsage.modelOf(props.member) ?? view.value?.model)
const modelName = computed(() => {
  const model = memberUsage.modelOf(props.member)
  return model === undefined ? undefined : models.nameOf(model)
})
const durationLabel = computed(() => props.member.finish === undefined ? undefined : formatElapsedSeconds(props.member.finish.at - props.member.startedAt, locale.value))
const usageLabel = computed(() => {
  const report = memberUsage.reportOf(props.member)
  if (report === undefined || report.totalTokens <= 0) return undefined
  const tokens = formatTokens(report.totalTokens)
  const cost = formatUsd(reportCost(report, (id) => models.priceOf(id), memberUsage.modelOf(props.member)), locale.value)
  return cost === undefined ? tokens : `${tokens} · ${cost}`
})
watch(() => props.member.sessionId, () => {
  if (models.available && models.providers === undefined) void models.load()
}, { immediate: true })

function stop(): void {
  if (props.member.sessionId !== undefined) void stopOne(props.member.sessionId)
}
function loadOlder(): Promise<boolean> {
  return props.member.sessionId === undefined ? Promise.resolve(false) : chat.loadOlder(props.member.sessionId)
}
async function copyReport(): Promise<void> {
  if (report.value === "") return
  try {
    await copyText(shown.value(report.value))
    toast.push({ tone: "success", title: t("members.reportCopied") })
  } catch {
    toast.push({ tone: "danger", title: t("chat.copyFailed") })
  }
}
function insertReport(): void {
  const target = mainSessionId.value
  if (report.value === "" || target === undefined) return
  ui.requestComposerInsert(target, report.value)
}
function onKeydown(event: KeyboardEvent): void {
  if (event.key !== "ArrowLeft" || !event.altKey || event.ctrlKey || event.metaKey || event.shiftKey) return
  if (event.defaultPrevented || event.isComposing || event.keyCode === 229) return
  if (root.value?.isConnected !== true) return
  if (typeof document !== "undefined" && typeof document.querySelector === "function" && document.querySelector("dialog[open]") !== null) return
  const targetNode = typeof Node !== "undefined" && event.target instanceof Node ? event.target : null
  if (!panes.focused && (targetNode === null || root.value.contains(targetNode) !== true)) return
  const target = event.target
  if (typeof HTMLElement !== "undefined" && target instanceof HTMLElement && (target.isContentEditable || ["INPUT", "TEXTAREA", "SELECT"].includes(target.tagName))) return
  event.preventDefault()
  event.stopPropagation()
  emit("back")
}
let listening = false
function attachKeys(): void {
  if (listening || typeof window === "undefined" || typeof window.addEventListener !== "function") return
  listening = true
  window.addEventListener("keydown", onKeydown, true)
}
function detachKeys(): void {
  if (!listening) return
  listening = false
  if (typeof window !== "undefined" && typeof window.removeEventListener === "function") window.removeEventListener("keydown", onKeydown, true)
}
onMounted(() => {
  active = true
  attachKeys()
})
onActivated(() => {
  active = true
  attachKeys()
  if (props.member.sessionId !== undefined) chat.open(props.member.sessionId)
})
onDeactivated(() => {
  active = false
  detachKeys()
})
onBeforeUnmount(() => {
  active = false
  detachKeys()
})
</script>

<template>
  <section ref="root" class="member-conversation" :aria-label="memberTask(member)">
    <header class="member-crumb">
      <button type="button" class="ui-icon-button" data-variant="ghost" data-size="sm" :aria-label="t('members.all')" v-tooltip="{ text: t('members.all'), keys: 'Alt+←' }" @click="emit('back')">
        <ChevronLeft aria-hidden="true" />
      </button>
      <strong>{{ memberTask(member) }}</strong>
      <span v-if="modelName" class="ui-badge member-model" data-size="sm">{{ modelName }}</span>
      <span v-if="usageLabel" class="member-usage">{{ usageLabel }}</span>
      <span v-if="durationLabel" class="member-duration">{{ durationLabel }}</span>
      <span v-if="member.worktree" class="member-worktree" v-tooltip="t('members.worktreeHint')">
        <GitBranch :size="12" aria-hidden="true" />{{ t("members.worktree") }}
      </span>
      <span class="member-state" :data-status="status">{{ t(`members.status.${status}`) }}</span>
      <template v-if="member.finish !== undefined">
        <button type="button" class="ui-icon-button" data-variant="ghost" data-size="sm" :disabled="report === ''" :aria-label="t('members.copyReport')" v-tooltip="t('members.copyReport')" @click="copyReport">
          <Copy aria-hidden="true" />
        </button>
        <button type="button" class="ui-icon-button" data-variant="ghost" data-size="sm" :disabled="report === '' || mainSessionId === undefined" :aria-label="t('members.insertReport')" v-tooltip="t('members.insertReport')" @click="insertReport">
          <MessageSquarePlus aria-hidden="true" />
        </button>
      </template>
      <button v-if="status === 'running' && view?.running" type="button" class="ui-icon-button" data-variant="ghost" data-size="sm" :aria-label="t('members.stop')" v-tooltip="t('members.stop')" :disabled="stopping" @click="stop">
        <LoaderCircle v-if="stopping" :size="14" class="is-spinning" aria-hidden="true" />
        <Square v-else aria-hidden="true" />
      </button>
    </header>
    <div v-if="!view || view.status === 'loading'" class="member-loading" role="status">
      <LoaderCircle :size="16" class="is-spinning" aria-hidden="true" />
      <span>{{ view ? t("common.loading") : t("members.starting") }}</span>
    </div>
    <div v-else-if="view.status === 'failed'" class="member-error" role="alert">
      <p class="ui-banner" data-tone="danger">{{ view.error || t("chat.openFailed") }}</p>
      <button type="button" class="ui-button" data-variant="secondary" data-size="sm" @click="chat.reload(view.sessionId)">
        {{ t("chat.retryLoad") }}
      </button>
    </div>
    <TimelineView
      v-else
      :transcript="view.transcript"
      :load-older="view.hasOlder ? loadOlder : undefined"
      :loading-older="view.loadingOlder"
      :older-error="view.olderError"
      :running="view.running"
      :run-started-at="view.turnStartedAt"
      :quotable="false"
      :empty="t('members.noActivity')"
      variant="panel"
      :session-id="member.sessionId"
      :model="memberModel"
    />
  </section>
</template>

<style scoped>
.member-conversation { display: flex; min-width: 0; min-height: 0; flex: 1; flex-direction: column; background: var(--background); }
.member-conversation > :deep(.timeline-shell) { min-height: 0; flex: 1 1 auto; }
.member-crumb { display: flex; min-width: 0; flex: none; align-items: center; gap: var(--space-2); padding: var(--space-2) var(--space-3); border-bottom: 1px solid var(--border); }
.member-crumb strong { min-width: 0; flex: 1; overflow: hidden; color: var(--foreground); font-size: var(--text-md); font-weight: var(--weight-medium); text-overflow: ellipsis; white-space: nowrap; }
.member-state { flex: none; color: var(--muted-foreground); font-size: var(--text-xs); }
.member-worktree { display: inline-flex; flex: none; align-items: center; gap: 3px; color: var(--muted-foreground); font-size: var(--text-xs); }
.member-state[data-status="running"] { color: var(--primary-ink); }
.member-state[data-status="failed"] { color: var(--danger); }
.member-model { flex: none; max-width: 180px; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; color: var(--primary-ink); }
.member-usage { flex: none; color: var(--muted-foreground); font-family: var(--font-mono); font-size: var(--text-2xs); font-variant-numeric: tabular-nums; white-space: nowrap; }
.member-duration { flex: none; color: var(--muted-foreground); font-size: var(--text-2xs); font-variant-numeric: tabular-nums; white-space: nowrap; }
.member-loading { display: flex; min-height: 0; flex: 1; align-items: center; justify-content: center; gap: var(--space-2); color: var(--muted-foreground); font-size: var(--text-sm); }
.member-error { display: flex; min-height: 0; flex: 1; flex-direction: column; align-items: center; justify-content: center; gap: var(--space-3); padding: var(--space-4); }
</style>
