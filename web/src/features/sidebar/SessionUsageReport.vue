<script setup lang="ts">
import { computed, onBeforeUnmount, ref, watch } from "vue"
import { useI18n } from "vue-i18n"
import { RefreshCw } from "lucide-vue-next"
import { MAIN_BRANCH, type UsagePrice, type UsageReport, type UsageTotals } from "../../rpc/protocol"
import { useChatStore, type SessionMember } from "../../stores/chat"
import { useConnectionStore } from "../../stores/connection"
import { readSessionStats } from "../../rpc/read"
import { addUsage, cacheHitRatio, formatShare, formatTokens, usageSummary } from "../session/composer/usage-format"
import { formatTimelineTimestamp } from "../session/transcript/timeline-time"
import { purposeText } from "../panes/lines/line-state"
import { memberTask } from "../panes/members/member-state"
import { cacheSavings, costOf, modelKey } from "../stats/stats"

/**
 * The model calls a Session recorded (`session.usage.report`), with those of the team members it
 * handed work to, as Claude Code counts its subagents: calls and tokens, the input with what it read
 * from cache, its hit rate over the calls that reported cache reads and what missed, the output with
 * its thinking tokens, a strip of main's latest turns each drawn as the input that missed the cache,
 * each line's tokens and each member's.
 */
const props = defineProps<{ sessionId: string }>()
const { t, locale } = useI18n()
const chat = useChatStore()
const connection = useConnectionStore()

const view = computed(() => chat.views[props.sessionId])
const report = ref<UsageReport>()
const error = ref("")
const loading = ref(false)
const prices = ref<Map<string, UsagePrice>>(new Map())
let priceReading = 0
let reportReading = 0

/** Reads the catalog's list prices when the server publishes them; no priced rows are shown without one. */
async function loadPrices(): Promise<void> {
  if (typeof connection.supports !== "function" || !connection.supports("session.stats")) return
  const client = connection.client
  if (client === undefined || typeof client.call !== "function") return
  const reading = ++priceReading
  try {
    const stats = await client.call("session.stats", {}, readSessionStats)
    if (reading !== priceReading) return
    const next = new Map<string, UsagePrice>()
    for (const model of stats.models) if (model.price !== undefined) next.set(modelKey(model), model.price)
    prices.value = next
  } catch { /* public pricing unavailable: cost rows stay hidden */ }
}
watch(() => props.sessionId, () => { void loadPrices() }, { immediate: true })
watch(() => connection.phase, (phase) => { if (phase === "connected") void loadPrices() })

function message(cause: unknown): string {
  return cause instanceof Error && cause.message ? cause.message : String(cause)
}

async function load(): Promise<void> {
  const reading = ++reportReading
  loading.value = true
  const sessionId = props.sessionId
  try {
    const result = await chat.usageReport(sessionId)
    if (reading !== reportReading || sessionId !== props.sessionId) return
    report.value = result
    error.value = ""
  } catch (cause) {
    if (reading === reportReading && sessionId === props.sessionId) error.value = message(cause)
  } finally {
    if (reading === reportReading && sessionId === props.sessionId) loading.value = false
  }
}

watch(() => props.sessionId, () => {
  report.value = undefined
  error.value = ""
  void load()
}, { immediate: true })
// A run adds model calls; read the totals again once it ends.
watch(() => view.value?.running, (running, before) => { if (before === true && running === false) void load() })

/** The members' own Sessions, once delivery names them; a Session that took several tasks counts once, under its first. */
const memberSessions = computed(() => {
  const first = new Map<string, SessionMember>()
  for (const member of view.value?.members ?? []) if (member.sessionId !== undefined && !first.has(member.sessionId)) first.set(member.sessionId, member)
  return [...first].map(([sessionId, member]) => ({ sessionId, label: memberTask(member) || t("members.member") }))
})
type MemberUsage = { sessionId: string; label: string; report?: UsageReport }
const members = ref<MemberUsage[]>([])
let memberReading = 0

/** Reads each member Session's report; one that cannot be read keeps its row without figures. */
async function loadMembers(): Promise<void> {
  const reading = ++memberReading
  const targets = memberSessions.value
  const settled = await Promise.allSettled(targets.map((target) => chat.usageReport(target.sessionId)))
  if (reading !== memberReading) return
  members.value = targets.map((target, index) => {
    const result = settled[index]
    return result?.status === "fulfilled" ? { ...target, report: result.value } : target
  })
}
watch(() => props.sessionId, () => {
  members.value = []
  void loadMembers()
}, { immediate: true })
// A member that joins or finishes has calls to add.
watch(() => (view.value?.members ?? []).map((member) => `${member.sessionId ?? ""}:${member.finish?.at ?? ""}`).join(), (now, before) => { if (now !== before) void loadMembers() })

/** The Session's figures with its members' added. */
const totals = computed<UsageTotals | undefined>(() => report.value === undefined ? undefined : members.value.reduce<UsageTotals>((sum, member) => member.report === undefined ? sum : addUsage(sum, member.report), report.value))
const counted = computed(() => members.value.filter((member) => member.report !== undefined).length)

const lines = computed(() => (report.value?.branches ?? []).map((branch) => {
  const line = view.value?.lines.find((item) => item.id === branch.branchId)
  const purpose = purposeText(t, line?.purpose ?? "")
  const label = branch.branchId === MAIN_BRANCH ? t("usage.main") : purpose === "" ? branch.branchId : purpose
  return { branchId: branch.branchId, label, totalTokens: branch.totalTokens }
}))

const hit = computed(() => totals.value === undefined ? undefined : cacheHitRatio(totals.value))
const price = computed<UsagePrice | undefined>(() => {
  const model = view.value?.model
  if (model === undefined) return undefined
  return prices.value.get(modelKey(model))
})
const moneyFormat = computed(() => new Intl.NumberFormat(locale.value, { style: "currency", currency: "USD" }))

/** A positive cost under a cent shows as less than one; zero and NaN hide rather than show `$0.00`. */
function money(value: number): string | undefined {
  if (!Number.isFinite(value) || value <= 0) return undefined
  const format = moneyFormat.value
  return value < 0.01 ? `<${format.format(0.01)}` : format.format(value)
}
const cost = computed(() => {
  const current = price.value
  const sum = totals.value
  return current === undefined || sum === undefined ? undefined : money(costOf(sum, current))
})
const savings = computed(() => {
  const current = price.value
  const sum = totals.value
  return current === undefined || sum === undefined ? undefined : money(cacheSavings(sum, current))
})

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
const turnElements: (HTMLElement | undefined)[] = []
watch(report, () => {
  turnFocus.value = undefined
  turnElements.length = 0
})
function turnTabIndex(index: number): number {
  return index === (turnFocus.value ?? turnBars.value.bars.length - 1) ? 0 : -1
}
function moveTurn(event: KeyboardEvent, index: number): void {
  if (event.isComposing || event.keyCode === 229) return
  const last = turnBars.value.bars.length - 1
  const next = { ArrowLeft: index - 1, ArrowRight: index + 1, Home: 0, End: last }[event.key]
  if (next === undefined || next < 0 || next > last) return
  event.preventDefault()
  turnFocus.value = next
  turnElements[next]?.focus()
}

onBeforeUnmount(() => {
  ++priceReading
  ++reportReading
  ++memberReading
  turnElements.length = 0
})
</script>

<template>
  <section class="session-usage" :aria-labelledby="`${sessionId}-usage`">
    <header class="usage-heading">
      <h3 :id="`${sessionId}-usage`">{{ t("usage.session") }}</h3>
      <button type="button" class="ui-icon-button" data-variant="ghost" data-size="xs" :aria-busy="loading" :aria-label="t('usage.refresh')" v-tooltip="t('usage.refresh')" @click="load(); loadMembers()"><RefreshCw :class="{ 'is-spinning': loading }" aria-hidden="true" /></button>
    </header>
    <p v-if="error" class="usage-note" role="alert">{{ error }}</p>
    <template v-else-if="report && totals">
      <p class="usage-total"><strong>{{ counted > 0 ? t("usage.recordedWithMembers", { calls: totals.calls.toLocaleString(), count: counted }, counted) : t("usage.recorded", { calls: totals.calls.toLocaleString() }) }}</strong><span>{{ formatTokens(totals.totalTokens) }}</span></p>
      <figure v-if="turnBars.bars.length > 1" class="usage-turns">
        <figcaption><span>{{ t("usage.turns", { count: turnBars.bars.length }) }}</span><small v-if="turnBars.top > 0">{{ t("usage.turnsTop", { tokens: formatTokens(turnBars.top) }) }}</small></figcaption>
        <div class="usage-turn-strip" role="list" :aria-label="t('usage.turns', { count: turnBars.bars.length })">
          <span
            v-for="(bar, index) in turnBars.bars"
            :key="bar.turnId"
            :ref="(element) => { if (element) turnElements[index] = element as HTMLElement; else turnElements[index] = undefined }"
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
        <li><span>{{ t("usage.prompt") }}</span><small>{{ formatTokens(totals.promptTokens) }}</small></li>
        <li v-if="hit !== undefined" class="is-part"><span>{{ t("usage.cacheHit") }}</span><small>{{ formatTokens(totals.cacheReadTokens ?? 0) }}</small><small>{{ formatShare(hit) }}</small></li>
        <li v-if="hit !== undefined" class="is-part"><span>{{ t("usage.cacheMiss") }}</span><small>{{ formatTokens(missed(totals)) }}</small></li>
        <li v-if="totals.cacheWriteTokens !== undefined"><span>{{ t("usage.cacheWrite") }}</span><small>{{ formatTokens(totals.cacheWriteTokens) }}</small></li>
        <li><span>{{ t("usage.completion") }}</span><small>{{ formatTokens(totals.completionTokens) }}</small></li>
        <li v-if="totals.reasoningTokens !== undefined" class="is-part"><span>{{ t("usage.thinking") }}</span><small>{{ formatTokens(totals.reasoningTokens) }}</small></li>
        <li v-if="cost !== undefined"><span>{{ t("usage.estimatedCost") }}</span><small>{{ cost }}</small></li>
        <li v-if="savings !== undefined" class="is-part"><span>{{ t("usage.cacheSavings") }}</span><small>{{ savings }}</small></li>
      </ul>
      <ul v-if="lines.length > 1 || members.length > 0" class="usage-rows usage-lines">
        <li v-for="line in lines" :key="line.branchId" :title="line.branchId"><span>{{ line.label }}</span><small>{{ formatTokens(line.totalTokens) }}</small></li>
        <li v-if="members.length > 0" class="usage-group"><span>{{ t("members.title") }}</span></li>
        <li v-for="member in members" :key="member.sessionId" class="is-part" :title="member.label">
          <span>{{ member.label }}</span>
          <small v-if="member.report">{{ formatTokens(member.report.totalTokens) }}</small>
          <small v-else v-tooltip="t('usage.memberUnread')">—</small>
        </li>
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
.usage-turn-strip { display: flex; height: 36px; padding: 2px 2px 0; border-bottom: 1px solid var(--border); }
.usage-turn { display: flex; min-width: 0; flex: 1 1 0; align-items: flex-end; justify-content: center; padding-inline: 1px; border-radius: 2px; outline: none; }
.usage-turn > i { width: 100%; max-width: 12px; border-radius: 4px 4px 0 0; background: var(--primary); }
.usage-turn:hover { background: var(--hover); }
.usage-turn:hover > i, .usage-turn:focus-visible > i { background: color-mix(in srgb, var(--primary) 75%, var(--foreground)); }
.usage-turn:focus-visible { box-shadow: var(--focus-ring); }
.usage-lines { margin-top: var(--space-2); padding-top: 6px; border-top: 1px solid var(--border); }
.usage-lines li > span { color: var(--muted-foreground); }
.usage-lines .usage-group > span { color: var(--fg-2); }
</style>
