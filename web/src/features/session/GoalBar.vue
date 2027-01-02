<script setup lang="ts">
import { computed, onBeforeUnmount, ref, watch } from "vue"
import { useI18n } from "vue-i18n"
import { ChevronDown, Copy, Pause, Play, Target, X } from "lucide-vue-next"
import { copyText } from "../../clipboard"
import type { Goal, GoalCall } from "../../goal"
import { useSecretMask } from "../../secret-mask"
import { useChatStore } from "../../stores/chat"
import { useToastStore } from "../../stores/toast"
import { goalStatusWords } from "./goal-words"

/**
 * The main line's goal above the composer, while it is still being worked
 * toward (active, paused or blocked): what it is, who judges it done, and the
 * pause, resume and clear calls `/goal` makes. A finished or cleared goal
 * leaves the bar; `/goal` still shows it.
 */
const props = defineProps<{ sessionId: string; goal: Goal; writable: boolean }>()
const { t } = useI18n()
const shown = useSecretMask()
const chat = useChatStore()
const toast = useToastStore()
const expanded = ref(false)
const pending = ref(false)
let unmounted = false
const status = computed(() => goalStatusWords(props.goal.status, t))
const tone = computed(() => props.goal.status.kind === "active" ? "primary" : props.goal.status.kind === "blocked" ? "warning" : undefined)

watch(() => props.sessionId, () => {
  expanded.value = false
  pending.value = false
})
onBeforeUnmount(() => { unmounted = true })

async function copyGoal(): Promise<void> {
  try {
    await copyText(shown.value(props.goal.objective))
    if (!unmounted) toast.push({ tone: "success", title: t("goal.copied") })
  } catch {
    if (!unmounted) toast.push({ tone: "danger", title: t("chat.copyFailed") })
  }
}

async function write(call: GoalCall): Promise<void> {
  if (pending.value) return
  const sessionId = props.sessionId
  pending.value = true
  try {
    await chat.writeGoal(sessionId, call, undefined)
  } catch (cause) {
    if (!unmounted) toast.push({ tone: "danger", title: t("goal.failed"), description: cause instanceof Error ? cause.message : String(cause) })
  } finally {
    if (!unmounted && props.sessionId === sessionId) pending.value = false
  }
}
</script>

<template>
  <section class="goal-bar" :data-status="goal.status.kind" :aria-label="t('goal.bar')">
    <button type="button" class="goal-summary" :aria-expanded="expanded" :title="expanded ? undefined : shown(goal.objective)" v-tooltip="expanded ? t('goal.collapse') : t('goal.expand')" @click="expanded = !expanded">
      <Target class="goal-icon" :size="14" aria-hidden="true" />
      <span class="goal-title">{{ t("goal.bar") }}</span>
      <span class="ui-badge" data-size="sm" :data-tone="tone">{{ status }}</span>
      <span v-if="goal.evaluator" class="ui-badge" data-size="sm" data-tone="info" :title="t('goal.evaluatorHint')">{{ t("goal.evaluator") }}</span>
      <span v-if="!expanded" class="goal-objective">{{ shown(goal.objective) }}</span>
      <ChevronDown class="goal-chevron" :data-open="expanded ? '' : undefined" :size="14" aria-hidden="true" />
    </button>
    <div class="goal-actions">
      <button type="button" class="ui-icon-button" data-size="xs" data-variant="ghost" :aria-label="t('goal.copy')" v-tooltip="t('goal.copy')" @click="copyGoal"><Copy aria-hidden="true" /></button>
      <button v-if="writable && goal.status.kind === 'active'" type="button" class="ui-button" data-size="xs" data-variant="ghost" :disabled="pending" @click="write('pause')">
        <Pause aria-hidden="true" />{{ t("goal.pause") }}
      </button>
      <button v-else-if="writable" type="button" class="ui-button" data-size="xs" data-variant="ghost" :disabled="pending" @click="write('resume')">
        <Play aria-hidden="true" />{{ t("goal.continue") }}
      </button>
      <button v-if="writable" type="button" class="ui-button" data-size="xs" data-variant="ghost" :disabled="pending" :title="t('goal.clearHint')" @click="write('clear')">
        <X aria-hidden="true" />{{ t("goal.clear") }}
      </button>
    </div>
    <p v-if="expanded" class="goal-full">{{ shown(goal.objective) }}</p>
  </section>
</template>

<style scoped>
.goal-bar { display: grid; grid-template-columns: minmax(0, 1fr) auto; align-items: center; border: 1px solid var(--border); border-radius: var(--radius-lg); background: var(--card); font-size: var(--text-sm); }
.goal-summary { display: flex; align-items: center; gap: var(--space-2); min-width: 0; padding: var(--space-2) var(--space-3); border: 0; border-radius: var(--radius-lg); background: none; color: inherit; font: inherit; text-align: left; cursor: pointer; }
.goal-summary:focus-visible { outline: none; box-shadow: inset 0 0 0 2px var(--ring); }
.goal-icon { flex: none; color: var(--muted-foreground); }
.goal-bar[data-status="active"] .goal-icon { color: var(--accent-strong); }
.goal-title { flex: none; font-weight: var(--weight-medium); }
.goal-summary > .ui-badge { flex: none; }
.goal-objective { min-width: 0; overflow: hidden; color: var(--fg-2); text-overflow: ellipsis; white-space: nowrap; }
.goal-chevron { flex: none; margin-left: auto; color: var(--muted-foreground); transition: transform var(--duration-fast, 120ms) ease; }
.goal-chevron[data-open] { transform: rotate(180deg); }
.goal-actions { display: flex; gap: var(--space-1); padding-right: var(--space-2); }
.goal-full { grid-column: 1 / -1; max-height: 30vh; margin: 0; padding: 0 var(--space-3) var(--space-3); overflow-y: auto; color: var(--fg-2); line-height: 1.5; overflow-wrap: anywhere; white-space: pre-wrap; }
@media (prefers-reduced-motion: reduce) { .goal-chevron { transition: none; } }
</style>
