<script setup lang="ts">
import { computed, ref, watch } from "vue"
import { useI18n } from "vue-i18n"
import { RefreshCw } from "lucide-vue-next"
import { MAIN_BRANCH, type UsageReport, type UsageTotals } from "../../rpc/protocol"
import { useChatStore } from "../../stores/chat"
import { cacheHitRatio, formatShare, formatTokens, usageSummary } from "../session/composer/usage-format"
import { formatTimelineTimestamp } from "../session/transcript/timeline-time"
import { purposeText } from "../panes/lines/line-state"

/**
 * The model calls a Session recorded (`session.usage.report`): calls and tokens, the input with
 * what it read from cache, its hit rate over the calls that reported cache reads and what missed,
 * the output with its thinking tokens, a strip of main's latest turns each drawn as the input that
 * missed the cache, and each line's tokens.
 */
const props = defineProps<{ sessionId: string }>()
const { t, locale } = useI18n()
const chat = useChatStore()

const view = computed(() => chat.views[props.sessionId])
const report = ref<UsageReport>()
const error = ref("")
const loading = ref(false)

function message(cause: unknown): string {
  return cause instanceof Error && cause.message ? cause.message : String(cause)
}

async function load(): Promise<void> {
  if (loading.value) return
  loading.value = true
  const sessionId = props.sessionId
  try {
    const reading = await chat.usageReport(sessionId)
    if (sessionId !== props.sessionId) return
    report.value = reading
    error.value = ""
  } catch (cause) {
    if (sessionId === props.sessionId) error.value = message(cause)
  } finally {
    loading.value = false
  }
}

watch(() => props.sessionId, () => {
  report.value = undefined
  error.value = ""
  void load()
}, { immediate: true })
// A run adds model calls; read the totals again once it ends.
watch(() => view.value?.running, (running, before) => { if (before === true && running === false) void load() })

const lines = computed(() => (report.value?.branches ?? []).map((branch) => {
  const line = view.value?.lines.find((item) => item.id === branch.branchId)
  const purpose = purposeText(t, line?.purpose ?? "")
  const label = branch.branchId === MAIN_BRANCH ? t("usage.main") : purpose === "" ? branch.branchId : purpose
  return { branchId: branch.branchId, label, totalTokens: branch.totalTokens }
}))

const hit = computed(() => report.value === undefined ? undefined : cacheHitRatio(report.value))

/** The prompt tokens of the calls that reported cache reads, less what they read from cache. */
function missed(totals: UsageTotals): number {
  const read = totals.cacheReadTokens
  return read === undefined ? 0 : Math.max(0, (totals.cachePromptTokens ?? totals.promptTokens) - read)
}

const TURNS_SHOWN = 40
/** `main`'s latest turns, each drawn as the input that missed the cache. */
const turnBars = computed(() => {
  const turns = report.value?.cacheReadTokens === undefined ? [] : report.value.turns.slice(-TURNS_SHOWN)
  const values = turns.map(missed)
  const top = Math.max(0, ...values)
  return {
    top,
    bars: turns.map((turn, index) => ({
      turnId: turn.turnId,
      share: top > 0 ? values[index]! / top : 0,
      label: `${formatTimelineTimestamp(new Date(turn.at), locale.value)}\n${usageSummary(t, turn)}`,
    })),
  }
})
/** The bar the strip's one tab stop sits on; arrows move it, as a toolbar's do. */
const turnFocus = ref<number>()
const turnElements: HTMLElement[] = []
watch(report, () => { turnFocus.value = undefined })
function turnTabIndex(index: number): number {
  return index === (turnFocus.value ?? turnBars.value.bars.length - 1) ? 0 : -1
}
function moveTurn(event: KeyboardEvent, index: number): void {
  const last = turnBars.value.bars.length - 1
  const next = { ArrowLeft: index - 1, ArrowRight: index + 1, Home: 0, End: last }[event.key]
  if (next === undefined || next < 0 || next > last) return
  event.preventDefault()
  turnFocus.value = next
  turnElements[next]?.focus()
}
</script>

<template>
  <section class="session-usage" :aria-labelledby="`${sessionId}-usage`">
    <header class="usage-heading">
      <h3 :id="`${sessionId}-usage`">{{ t("usage.session") }}</h3>
      <button type="button" class="ui-icon-button" data-variant="ghost" data-size="xs" :aria-busy="loading" :aria-label="t('usage.refresh')" v-tooltip="t('usage.refresh')" @click="load"><RefreshCw :class="{ 'is-spinning': loading }" aria-hidden="true" /></button>
    </header>
    <p v-if="error" class="usage-note" role="alert">{{ error }}</p>
    <template v-else-if="report">
      <p class="usage-total"><strong>{{ t("usage.recorded", { calls: report.calls.toLocaleString() }) }}</strong><span>{{ formatTokens(report.totalTokens) }}</span></p>
      <figure v-if="turnBars.bars.length > 1" class="usage-turns">
        <figcaption><span>{{ t("usage.turns", { count: turnBars.bars.length }) }}</span><small v-if="turnBars.top > 0">{{ t("usage.turnsTop", { tokens: formatTokens(turnBars.top) }) }}</small></figcaption>
        <div class="usage-turn-strip" role="list" :aria-label="t('usage.turns', { count: turnBars.bars.length })">
          <span
            v-for="(bar, index) in turnBars.bars"
            :key="bar.turnId"
            :ref="(element) => { if (element) turnElements[index] = element as HTMLElement }"
            class="usage-turn"
            role="listitem"
            :tabindex="turnTabIndex(index)"
            :aria-label="bar.label"
            v-tooltip="bar.label"
            @focus="turnFocus = index"
            @keydown="moveTurn($event, index)"
          ><i v-if="bar.share > 0" :style="{ height: `max(2px, ${bar.share * 100}%)` }" /></span>
        </div>
      </figure>
      <ul class="usage-rows">
        <li><span>{{ t("usage.prompt") }}</span><small>{{ formatTokens(report.promptTokens) }}</small></li>
        <li v-if="hit !== undefined" class="is-part"><span>{{ t("usage.cacheHit") }}</span><small>{{ formatTokens(report.cacheReadTokens ?? 0) }}</small><small>{{ formatShare(hit) }}</small></li>
        <li v-if="hit !== undefined" class="is-part"><span>{{ t("usage.cacheMiss") }}</span><small>{{ formatTokens(missed(report)) }}</small></li>
        <li v-if="report.cacheWriteTokens !== undefined"><span>{{ t("usage.cacheWrite") }}</span><small>{{ formatTokens(report.cacheWriteTokens) }}</small></li>
        <li><span>{{ t("usage.completion") }}</span><small>{{ formatTokens(report.completionTokens) }}</small></li>
        <li v-if="report.reasoningTokens !== undefined" class="is-part"><span>{{ t("usage.thinking") }}</span><small>{{ formatTokens(report.reasoningTokens) }}</small></li>
      </ul>
      <ul v-if="lines.length > 1" class="usage-rows usage-lines">
        <li v-for="line in lines" :key="line.branchId" :title="line.branchId"><span>{{ line.label }}</span><small>{{ formatTokens(line.totalTokens) }}</small></li>
      </ul>
    </template>
    <p v-else-if="!loading" class="usage-note">{{ t("usage.empty") }}</p>
  </section>
</template>

<style scoped>
.session-usage { display: grid; gap: 2px; }
.usage-heading { display: flex; align-items: center; justify-content: space-between; gap: var(--space-2); margin-bottom: var(--space-1); }
.usage-heading h3 { margin: 0; font-size: var(--text-md); font-weight: var(--weight-medium); }
.usage-total { display: flex; align-items: baseline; justify-content: space-between; gap: var(--space-2); margin: 0 0 var(--space-2); font-size: var(--text-sm); }
.usage-total strong { font-weight: var(--weight-regular); color: var(--fg-2); }
.usage-total span { color: var(--muted-foreground); font-variant-numeric: tabular-nums; }
.usage-note { margin: 0; color: var(--muted-foreground); font-size: var(--text-sm); }
.usage-rows { display: grid; gap: 6px; margin: 0; padding: 0; list-style: none; }
.usage-rows li { display: grid; grid-template-columns: minmax(0, 1fr) auto 3.4em; align-items: center; gap: var(--space-2); font-size: var(--text-sm); }
.usage-rows li > span { overflow: hidden; color: var(--fg-2); text-overflow: ellipsis; white-space: nowrap; }
.usage-rows small { color: var(--muted-foreground); font-size: var(--text-sm); font-variant-numeric: tabular-nums; text-align: right; }
.usage-rows .is-part > span { padding-left: var(--space-3); color: var(--muted-foreground); }
.usage-turns { display: grid; gap: var(--space-1); margin: 0 0 var(--space-3); }
.usage-turns figcaption { display: flex; justify-content: space-between; gap: var(--space-2); color: var(--muted-foreground); font-size: var(--text-xs); }
.usage-turns figcaption small { font-size: inherit; font-variant-numeric: tabular-nums; white-space: nowrap; }
.usage-turn-strip { display: flex; height: 36px; border-bottom: 1px solid var(--border); }
.usage-turn { display: flex; min-width: 0; flex: 1 1 0; align-items: flex-end; justify-content: center; padding-inline: 1px; border-radius: 2px; outline: none; }
.usage-turn > i { width: 100%; max-width: 12px; border-radius: 4px 4px 0 0; background: var(--primary); }
.usage-turn:hover > i, .usage-turn:focus-visible > i { background: color-mix(in srgb, var(--primary) 75%, var(--foreground)); }
.usage-turn:focus-visible { box-shadow: var(--focus-ring); }
.usage-lines { margin-top: var(--space-2); padding-top: 6px; border-top: 1px solid var(--border); }
.usage-lines li > span { color: var(--muted-foreground); }
</style>
