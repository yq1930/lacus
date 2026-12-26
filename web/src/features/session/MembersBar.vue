<script setup lang="ts">
import { computed } from "vue"
import { useI18n } from "vue-i18n"
import { LoaderCircle, Square } from "lucide-vue-next"
import { useMemberStop } from "../panes/members/stop-members"
import { memberTask } from "../panes/members/member-state"
import { memberActivityOf, memberPendingApprovals, memberStepCountOf, useMemberApprovalDescriptors } from "../panes/members/member-live"
import { useChatStore, type SessionMember } from "../../stores/chat"

/**
 * Above the composer while team members are working: shows live activity,
 * step count and pending-approval indicators, opens any member, and stops all.
 */
const props = defineProps<{ sessionId: string }>()
const emit = defineEmits<{ open: [requestId?: string] }>()
const { t } = useI18n()
const chat = useChatStore()
const { working, stoppable, stopping, stopAll } = useMemberStop(() => props.sessionId)
const approvalDescriptors = useMemberApprovalDescriptors(() => props.sessionId)
const visible = computed(() => working.value.slice(0, 3).map((member) => {
  const leaderView = chat.views[props.sessionId]
  const memberView = member.sessionId === undefined ? undefined : chat.views[member.sessionId]
  const name = labelOf(member)
  const activity = memberActivityOf(member, memberView, t)
  const steps = memberStepCountOf(memberView)
  const pendingApprovals = memberPendingApprovals(member, leaderView, memberView, approvalDescriptors)
  return { member, name, activity, steps, pendingApprovals }
}))

function labelOf(member: SessionMember): string {
  return memberTask(member) || t("members.member")
}
</script>

<template>
  <section class="members-bar" :aria-label="t('members.title')">
    <LoaderCircle class="members-bar-icon is-spinning" :size="14" aria-hidden="true" />
    <span class="members-bar-text" role="status">{{ t("members.working", { count: working.length }, working.length) }}</span>
    <div v-if="visible.length" class="members-bar-pills" role="group" :aria-label="t('members.title')">
      <button
        v-for="item in visible"
        :key="item.member.requestId"
        type="button"
        class="ui-chip members-bar-chip"
        :data-tone="item.pendingApprovals > 0 ? 'warning' : undefined"
        :aria-label="t('members.openMember', { name: item.name })"
        v-tooltip="item.activity ? `${item.name} · ${item.activity}` : item.name"
        @click="emit('open', item.member.requestId)"
      >
        <span class="members-pulse" :class="{ 'is-warning': item.pendingApprovals > 0 }" aria-hidden="true" />
        <span class="members-bar-chip-label">{{ item.name }}</span>
        <span v-if="item.steps > 0" class="members-bar-chip-steps">{{ item.steps }}</span>
      </button>
      <span v-if="working.length > visible.length" class="ui-badge members-bar-more" data-size="sm">+{{ working.length - visible.length }}</span>
    </div>
    <div class="members-bar-actions">
      <button type="button" class="ui-button" data-size="xs" data-variant="ghost" @click="emit('open')">{{ t("members.view") }}</button>
      <button type="button" class="ui-button" data-size="xs" data-variant="ghost" :disabled="stopping || !stoppable.length" :title="t('members.stopAllHint')" @click="stopAll">
        <Square aria-hidden="true" />{{ t("members.stopAll") }}
      </button>
    </div>
  </section>
</template>

<style scoped>
.members-bar { display: flex; align-items: center; gap: var(--space-2); padding: var(--space-1) var(--space-2) var(--space-1) var(--space-3); border: 1px solid var(--border); border-radius: var(--radius-lg); background: var(--card); font-size: var(--text-sm); }
.members-bar-icon { flex: none; color: var(--primary); }
.members-bar-text { min-width: 0; flex: 1; overflow: hidden; color: var(--fg-2); text-overflow: ellipsis; white-space: nowrap; }
.members-bar-actions { display: flex; flex: none; gap: var(--space-1); }
.members-bar-pills { display: flex; min-width: 0; flex: none; align-items: center; gap: var(--space-1); }
.members-bar-chip { max-width: 190px; min-width: 0; }
.members-bar-chip-label { min-width: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.members-bar-chip-steps { flex: none; padding: 0 4px; border-radius: var(--radius-pill); background: var(--muted); color: var(--muted-foreground); font-family: var(--font-mono); font-size: var(--text-2xs); font-variant-numeric: tabular-nums; }
.members-bar-more { flex: none; }
.members-pulse { width: 6px; height: 6px; flex: none; border-radius: 50%; background: var(--primary); animation: members-pulse 1.8s ease-out infinite; }
.members-pulse.is-warning { background: var(--warning); }
@keyframes members-pulse {
  0% { box-shadow: 0 0 0 0 color-mix(in oklab, var(--primary) 40%, transparent); }
  70%, 100% { box-shadow: 0 0 0 4px transparent; }
}
@media (prefers-reduced-motion: reduce) { .members-pulse { animation: none; } }
</style>
