<script setup lang="ts">
import { useI18n } from "vue-i18n"
import { LoaderCircle, Square } from "lucide-vue-next"
import { useMemberStop } from "../panes/members/stop-members"

/**
 * Above the composer while main is idle and members it handed work to still
 * work: stopping main leaves them working, as the team runs them in the
 * background, so this says how many, opens them and stops them all.
 */
const props = defineProps<{ sessionId: string }>()
const emit = defineEmits<{ open: [] }>()
const { t } = useI18n()
const { working, stoppable, stopping, stopAll } = useMemberStop(() => props.sessionId)
</script>

<template>
  <section class="members-bar" :aria-label="t('members.title')">
    <LoaderCircle class="members-bar-icon is-spinning" :size="14" aria-hidden="true" />
    <span class="members-bar-text" role="status">{{ t("members.working", { count: working.length }, working.length) }}</span>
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
</style>
