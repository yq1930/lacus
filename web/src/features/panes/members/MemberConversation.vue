<script setup lang="ts">
import { computed, watch } from "vue"
import { useI18n } from "vue-i18n"
import { ChevronLeft, GitBranch, LoaderCircle, Square } from "lucide-vue-next"
import { useChatStore, type SessionMember } from "../../../stores/chat"
import TimelineView from "../../session/transcript/TimelineView.vue"
import { memberStatus, memberTask } from "./member-state"
import { useMemberStop } from "./stop-members"

/** One member's own Session, read-only: its transcript as it works, and a stop while it runs. */
const props = defineProps<{ member: SessionMember }>()
const emit = defineEmits<{ back: [] }>()
const { t } = useI18n()
const chat = useChatStore()
const { stoppingIds, stopOne } = useMemberStop(() => props.member.sessionId ?? "")

watch(() => props.member.sessionId, (sessionId) => { if (sessionId !== undefined) chat.open(sessionId) }, { immediate: true })
const view = computed(() => props.member.sessionId === undefined ? undefined : chat.views[props.member.sessionId])
const status = computed(() => memberStatus(props.member))
const stopping = computed(() => props.member.sessionId !== undefined && stoppingIds.value.has(props.member.sessionId))

function stop(): void {
  if (props.member.sessionId !== undefined) void stopOne(props.member.sessionId)
}
function loadOlder(): Promise<boolean> {
  return props.member.sessionId === undefined ? Promise.resolve(false) : chat.loadOlder(props.member.sessionId)
}
</script>

<template>
  <section class="member-conversation" :aria-label="memberTask(member)">
    <header class="member-crumb">
      <button type="button" class="ui-icon-button" data-variant="ghost" data-size="sm" :aria-label="t('members.all')" v-tooltip="t('members.all')" @click="emit('back')">
        <ChevronLeft aria-hidden="true" />
      </button>
      <strong>{{ memberTask(member) }}</strong>
      <span v-if="member.worktree" class="member-worktree" v-tooltip="t('members.worktreeHint')">
        <GitBranch :size="12" aria-hidden="true" />{{ t("members.worktree") }}
      </span>
      <span class="member-state" :data-status="status">{{ t(`members.status.${status}`) }}</span>
      <button v-if="status === 'running' && view?.running" type="button" class="ui-icon-button" data-variant="ghost" data-size="sm" :aria-label="t('members.stop')" v-tooltip="t('members.stop')" :disabled="stopping" @click="stop">
        <LoaderCircle v-if="stopping" :size="14" class="is-spinning" aria-hidden="true" />
        <Square v-else aria-hidden="true" />
      </button>
    </header>
    <div v-if="!view || view.status === 'loading'" class="member-loading" role="status">
      <LoaderCircle :size="16" class="is-spinning" aria-hidden="true" />
      <span>{{ view ? t("common.loading") : t("members.starting") }}</span>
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
.member-loading { display: flex; min-height: 0; flex: 1; align-items: center; justify-content: center; gap: var(--space-2); color: var(--muted-foreground); font-size: var(--text-sm); }
</style>
