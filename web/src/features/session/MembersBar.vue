<script setup lang="ts">
import { computed } from "vue"
import { useI18n } from "vue-i18n"
import { LoaderCircle, Square } from "lucide-vue-next"
import { useMemberStop } from "../panes/members/stop-members"
import { memberTask } from "../panes/members/member-state"
import type { SessionMember } from "../../stores/chat"

/**
 * Above the composer while main is idle and members it handed work to still
 * work: stopping main leaves them working, as the team runs them in the
 * background, so this says how many, opens them and stops them all.
 */
const props = defineProps<{ sessionId: string }>()
const emit = defineEmits<{ open: [requestId?: string] }>()
const { t } = useI18n()
const { working, stoppable, stopping, stopAll } = useMemberStop(() => props.sessionId)
const visible = computed(() => working.value.slice(0, 3))

function labelOf(member: SessionMember): string {
  return memberTask(member) || t("members.member")
}
</script>

<template>
  <section class="members-bar" :aria-label="t('members.title')">
    <LoaderCircle class="members-bar-icon is-spinning" :size="14" aria-hidden="true" />
    <span class="members-bar-text" role="status">{{ t("members.working", { count: working.length }, working.length) }}</span>
    <div v-if="visible.length" class="members-bar-pills" role="group" :aria-label="t('members.title')">
      <button v-for="member in visible" :key="member.requestId" type="button" class="ui-chip members-bar-chip" :aria-label="t('members.openMember', { name: labelOf(member) })" v-tooltip="labelOf(member)" @click="emit('open', member.requestId)">
        <span class="members-pulse" aria-hidden="true" />
        <span class="members-bar-chip-label">{{ labelOf(member) }}</span>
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
.members-bar-chip { max-width: 170px; min-width: 0; }
.members-bar-chip-label { min-width: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.members-bar-more { flex: none; }
.members-pulse { width: 6px; height: 6px; flex: none; border-radius: 50%; background: var(--primary); animation: members-pulse 1.8s ease-out infinite; }
@keyframes members-pulse {
  0% { box-shadow: 0 0 0 0 color-mix(in oklab, var(--primary) 40%, transparent); }
  70%, 100% { box-shadow: 0 0 0 4px transparent; }
}
@media (prefers-reduced-motion: reduce) { .members-pulse { animation: none; } }
</style>
