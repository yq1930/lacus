<script setup lang="ts">
import { computed, onActivated, onBeforeUnmount, onDeactivated, onMounted, ref, watch } from "vue"
import { useI18n } from "vue-i18n"
import { ChevronDown, Repeat, Square } from "lucide-vue-next"
import type { Loop } from "../../repeat"
import { useSecretMask } from "../../secret-mask"
import { useChatStore } from "../../stores/chat"
import { useToastStore } from "../../stores/toast"
import { loopClock, loopNext, loopPace } from "./loop-words"
import { loopDue } from "../../repeat"

/**
 * The main line's `/loop` above the composer (Repeat §5): how it is timed, which
 * run it is on, when the next one comes and, opened, the whole prompt, the
 * reason the model gave for its delay and when the loop ends by itself. Stop
 * ends it as `/loop stop` does.
 */
const props = defineProps<{ sessionId: string; loop: Loop; running: boolean; writable: boolean }>()
const { t, locale } = useI18n()
const shown = useSecretMask()
const chat = useChatStore()
const toast = useToastStore()
const expanded = ref(false)
const pending = ref(false)
let unmounted = false
// The next run's countdown moves on its own.
const now = ref(Date.now())
let clock: ReturnType<typeof setInterval> | undefined
function startClock(): void {
  if (clock !== undefined) return
  now.value = Date.now()
  clock = setInterval(() => { now.value = Date.now() }, 15_000)
}
function stopClock(): void {
  if (clock === undefined) return
  clearInterval(clock)
  clock = undefined
}
onMounted(startClock)
onActivated(startClock)
onDeactivated(stopClock)
onBeforeUnmount(() => {
  unmounted = true
  stopClock()
})
watch(() => props.sessionId, () => {
  expanded.value = false
  pending.value = false
})

const pace = computed(() => loopPace(props.loop, t))
const next = computed(() => loopNext(props.loop, props.running, now.value, locale.value, t))
const countdown = computed(() => {
  const due = loopDue(props.loop)
  if (due === undefined) return undefined
  const total = props.loop.every !== undefined ? props.loop.every * 1000 : Math.max(1, due - props.loop.lastRunAt)
  const remaining = Math.max(0, due - now.value)
  return { remaining, percent: Math.min(100, Math.max(0, remaining / total * 100)) }
})
const hint = computed(() => {
  const prompt = shown.value(props.loop.prompt)
  return props.loop.wake?.reason === undefined ? prompt : `${prompt}\n${t("loop.reason", { reason: shown.value(props.loop.wake.reason) })}`
})

async function stop(): Promise<void> {
  if (pending.value) return
  const sessionId = props.sessionId
  pending.value = true
  try {
    await chat.writeLoop(sessionId, { call: "clear" })
  } catch (cause) {
    if (!unmounted) toast.push({ tone: "danger", title: t("loop.failed"), description: cause instanceof Error ? cause.message : String(cause) })
  } finally {
    if (!unmounted && props.sessionId === sessionId) pending.value = false
  }
}
</script>

<template>
  <section class="loop-bar" :aria-label="t('loop.bar')">
    <button type="button" class="loop-summary" :aria-expanded="expanded" :title="expanded ? undefined : hint" @click="expanded = !expanded">
      <Repeat class="loop-icon" :size="14" aria-hidden="true" />
      <span class="loop-title">{{ t("loop.bar") }}</span>
      <span class="ui-badge" data-size="sm" data-tone="primary">{{ pace }}</span>
      <span v-if="!expanded" class="loop-prompt">{{ shown(loop.prompt) }}</span>
      <span class="loop-next">{{ t("loop.runs", { count: loop.runs }) }} · {{ next }}</span>
      <ChevronDown class="loop-chevron" :data-open="expanded ? '' : undefined" :size="14" aria-hidden="true" />
    </button>
    <div v-if="writable" class="loop-actions">
      <button type="button" class="ui-button" data-size="xs" data-variant="ghost" :disabled="pending" :title="t('loop.stopHint')" @click="stop">
        <Square aria-hidden="true" />{{ t("loop.stop") }}
      </button>
    </div>
    <div v-if="expanded" class="loop-full">
      <p class="loop-full-prompt">{{ shown(loop.prompt) }}</p>
      <p v-if="loop.wake?.reason" class="loop-note">{{ t("loop.reason", { reason: shown(loop.wake.reason) }) }}</p>
      <p class="loop-note">{{ t("loop.expires", { time: loopClock(loop.expiresAt, now, locale) }) }}</p>
    </div>
    <div v-if="countdown" class="ui-progress loop-countdown" role="progressbar" :aria-label="t('loop.countdown')" aria-valuemin="0" aria-valuemax="100" :aria-valuenow="Math.round(countdown.percent)">
      <span :style="{ '--value': `${countdown.percent}%` }" />
    </div>
  </section>
</template>

<style scoped>
.loop-bar { display: grid; grid-template-columns: minmax(0, 1fr) auto; align-items: center; overflow: hidden; border: 1px solid var(--border); border-radius: var(--radius-lg); background: var(--card); font-size: var(--text-sm); }
.loop-summary { display: flex; align-items: center; gap: var(--space-2); min-width: 0; padding: var(--space-2) var(--space-3); border: 0; border-radius: var(--radius-lg); background: none; color: inherit; font: inherit; text-align: left; cursor: pointer; }
.loop-summary:focus-visible { outline: none; box-shadow: inset 0 0 0 2px var(--ring); }
.loop-icon { flex: none; color: var(--accent-strong); }
.loop-title { flex: none; font-weight: var(--weight-medium); }
.loop-summary > .ui-badge { flex: none; }
.loop-prompt { min-width: 0; overflow: hidden; color: var(--fg-2); text-overflow: ellipsis; white-space: nowrap; }
.loop-next { flex: none; margin-left: auto; color: var(--muted-foreground); font-variant-numeric: tabular-nums; white-space: nowrap; }
.loop-chevron { flex: none; color: var(--muted-foreground); transition: transform var(--duration-fast, 120ms) ease; }
.loop-chevron[data-open] { transform: rotate(180deg); }
.loop-actions { display: flex; gap: var(--space-1); padding-right: var(--space-2); }
.loop-full { grid-column: 1 / -1; max-height: 30vh; padding: 0 var(--space-3) var(--space-3); overflow-y: auto; }
.loop-full-prompt { margin: 0; color: var(--fg-2); line-height: 1.5; overflow-wrap: anywhere; white-space: pre-wrap; }
.loop-note { margin: var(--space-1) 0 0; color: var(--muted-foreground); font-size: var(--text-xs); overflow-wrap: anywhere; }
.loop-countdown { grid-column: 1 / -1; width: 100%; height: 3px; border-radius: 0; background: var(--primary-soft); }
.loop-countdown > span { background: var(--primary); }
@media (prefers-reduced-motion: reduce) { .loop-countdown > span, .loop-chevron { transition: none; } }
</style>
