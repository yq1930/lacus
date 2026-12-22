<script setup lang="ts">
import { computed, onActivated, onBeforeUnmount, onDeactivated, onMounted, ref } from "vue"
import { useI18n } from "vue-i18n"
import { Gauge, Plus, Square } from "lucide-vue-next"
import { MAX_TARGET, MIN_TARGET, REACHED_SHARE, type TokenTarget } from "../../budget"
import { formatTokens } from "./composer/usage-format"
import { budgetEta, budgetEtaWords, budgetPercent } from "./budget-words"
import { useUiStore } from "../../stores/ui"

/**
 * The main line's token target above the composer (Goal §10): how much of it
 * the request has spent, where automatic continuation stops (the mark at 90%),
 * how often it was continued and roughly how long the rest takes at its pace.
 * Stop stops the turn, which ends the target.
 */
const props = defineProps<{ budget: TokenTarget; running: boolean; stopping: boolean; sessionId?: string }>()
const emit = defineEmits<{ stop: [] }>()
const { t } = useI18n()
const ui = useUiStore()
// The remaining time moves on its own.
const now = ref(Date.now())
let clock: ReturnType<typeof setInterval> | undefined
function startClock(): void {
  if (clock !== undefined) return
  now.value = Date.now()
  clock = setInterval(() => { now.value = Date.now() }, 5_000)
}
function stopClock(): void {
  if (clock === undefined) return
  clearInterval(clock)
  clock = undefined
}
onMounted(startClock)
onActivated(startClock)
onDeactivated(stopClock)
onBeforeUnmount(stopClock)

const percent = computed(() => budgetPercent(props.budget.spent, props.budget.target))
const tier = computed<"warning" | "danger" | undefined>(() => percent.value >= 100 ? "danger" : percent.value >= 80 ? "warning" : undefined)
const fill = computed(() => `${Math.min(100, percent.value)}%`)
const progress = computed(() => t("budget.progress", { spent: formatTokens(props.budget.spent), target: formatTokens(props.budget.target), percent: percent.value }))
const meta = computed(() => {
  const parts: string[] = []
  if (props.budget.continuations > 0) parts.push(t("budget.continuations", { count: props.budget.continuations }, props.budget.continuations))
  const eta = props.running ? budgetEta(props.budget, now.value) : undefined
  if (eta !== undefined) parts.push(budgetEtaWords(eta, t))
  return parts.join(" · ")
})
function raiseBudget(): void {
  const sessionId = props.sessionId
  if (sessionId === undefined) return
  const next = Math.min(MAX_TARGET, Math.max(MIN_TARGET, props.budget.target * 2))
  ui.requestComposerInsert(sessionId, `+${formatTokens(next)} `)
}
</script>

<template>
  <section class="budget-bar" :aria-label="t('budget.bar')" :data-tier="tier">
    <div class="budget-summary" :title="t('budget.hint')">
      <Gauge class="budget-icon" :size="14" aria-hidden="true" />
      <span class="budget-title">{{ t("budget.bar") }}</span>
      <span class="budget-meter" role="progressbar" :aria-label="t('budget.bar')" aria-valuemin="0" :aria-valuemax="budget.target" :aria-valuenow="Math.min(budget.spent, budget.target)" :aria-valuetext="progress">
        <span class="budget-fill" :style="{ width: fill }" />
        <span class="budget-mark" :style="{ left: `${REACHED_SHARE * 100}%` }" />
      </span>
      <span class="budget-progress">{{ progress }}</span>
      <span v-if="meta" class="budget-meta">{{ meta }}</span>
    </div>
    <div class="budget-actions">
      <button v-if="tier === 'danger' && sessionId !== undefined && budget.target < MAX_TARGET" type="button" class="ui-button" data-size="xs" data-variant="secondary" :title="t('budget.raiseHint')" @click="raiseBudget">
        <Plus aria-hidden="true" />{{ t("budget.raise") }}
      </button>
      <button type="button" class="ui-button" data-size="xs" data-variant="ghost" :disabled="!running || stopping" :title="t('budget.stopHint')" @click="emit('stop')">
        <Square aria-hidden="true" />{{ t("budget.stop") }}
      </button>
    </div>
  </section>
</template>

<style scoped>
.budget-bar { display: grid; grid-template-columns: minmax(0, 1fr) auto; align-items: center; border: 1px solid var(--border); border-radius: var(--radius-lg); background: var(--card); font-size: var(--text-sm); }
.budget-summary { display: flex; align-items: center; gap: var(--space-2); min-width: 0; padding: var(--space-2) var(--space-3); }
.budget-icon { flex: none; color: var(--accent-strong); }
.budget-title { flex: none; font-weight: var(--weight-medium); }
.budget-meter { position: relative; flex: 1 1 64px; min-width: 48px; max-width: 220px; height: 4px; border-radius: var(--radius-pill); background: var(--muted); }
.budget-fill { position: absolute; inset: 0 auto 0 0; border-radius: inherit; background: var(--primary); transition: width var(--duration-normal, 200ms) ease; }
.budget-mark { position: absolute; top: -2px; bottom: -2px; width: 1px; background: var(--muted-foreground); opacity: 0.6; }
.budget-progress { flex: none; font-variant-numeric: tabular-nums; white-space: nowrap; }
.budget-meta { min-width: 0; margin-left: auto; overflow: hidden; color: var(--muted-foreground); font-variant-numeric: tabular-nums; text-overflow: ellipsis; white-space: nowrap; }
.budget-actions { display: flex; gap: var(--space-1); padding-right: var(--space-2); }
.budget-bar[data-tier="warning"] { border-color: color-mix(in oklab, var(--warning) 38%, var(--border)); background: linear-gradient(90deg, var(--warning-soft), transparent 72%), var(--card); }
.budget-bar[data-tier="warning"] .budget-icon, .budget-bar[data-tier="warning"] .budget-progress { color: var(--warning); }
.budget-bar[data-tier="warning"] .budget-meter { background: var(--warning-soft); }
.budget-bar[data-tier="warning"] .budget-fill { background: var(--warning); }
.budget-bar[data-tier="danger"] { border-color: color-mix(in oklab, var(--danger) 42%, var(--border)); background: linear-gradient(90deg, var(--danger-soft), transparent 72%), var(--card); }
.budget-bar[data-tier="danger"] .budget-icon, .budget-bar[data-tier="danger"] .budget-progress { color: var(--danger); }
.budget-bar[data-tier="danger"] .budget-meter { background: var(--danger-soft); }
.budget-bar[data-tier="danger"] .budget-fill { background: var(--danger); }
@media (prefers-reduced-motion: reduce) { .budget-fill { transition: none; } }
</style>
