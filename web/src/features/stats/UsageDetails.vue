<script setup lang="ts">
import { computed, ref } from "vue"
import { useI18n } from "vue-i18n"
import UiSelect, { type UiSelectEntry } from "../../components/UiSelect.vue"
import type { RequestUsage, SessionStats, UsagePrice } from "../../rpc/protocol"
import { RANGES, cacheSavings, columns, compactNumber, dayNumber, groups, hitRate, modelKey, names, rangeStart, slots, speed, successRate, totals, type BreakdownRow, type Dimension, type Range, type Totals } from "./stats"
import UsageBreakdown from "./UsageBreakdown.vue"
import UsageCard from "./UsageCard.vue"
import UsageTiles from "./UsageTiles.vue"
import UsageTrend from "./UsageTrend.vue"

/** Model requests in a range ending today, optionally of one provider or model, by model or by provider. */
const props = defineProps<{ stats: SessionStats; weekStart: number }>()
const { t, locale } = useI18n()
const range = ref<Range>("week")
/** "", `p:<provider id>` or `m:<model key>`. */
const filter = ref("")
const by = ref<Dimension>("model")
const dimensions: Dimension[] = ["model", "provider"]
const named = computed(() => names(props.stats.models))
const prices = computed(() => {
  const list = new Map<string, UsagePrice>()
  for (const model of props.stats.models) if (model.price !== undefined) list.set(modelKey(model), model.price)
  return list
})
const today = computed(() => dayNumber(props.stats.today))
const start = computed(() => rangeStart(range.value, props.stats.requests, props.stats.today))
const rows = computed(() => props.stats.requests.filter((row) => {
  const day = dayNumber(row.date)
  return day >= start.value && day <= today.value && matches(row)
}))
const sum = computed(() => totals(rows.value, prices.value))
/** Slots follow all-time tokens, so neither the range nor the filter repaints a series. */
const colors = computed(() => slots(props.stats.requests, by.value))
const trend = computed(() => columns(range.value, rows.value, props.stats.hours.filter(matches), props.stats.today, start.value, props.weekStart, by.value, colors.value))
const series = computed(() => {
  const present = new Set<number>()
  for (const column of trend.value.columns) for (const [slot, tokens] of column.slots) if (tokens > 0) present.add(slot)
  const keys = new Map([...colors.value].map(([key, slot]) => [slot, key]))
  const list = [...present].sort((a, b) => (a || Infinity) - (b || Infinity)).map((slot) => {
    const key = keys.get(slot)
    return { slot, key, name: key === undefined ? t("stats.other") : label(key) }
  })
  // Two providers' models of one name are told apart by provider.
  return list.map((item) => item.key !== undefined && by.value === "model" && list.some((other) => other !== item && other.name === item.name)
    ? { slot: item.slot, name: `${item.name} · ${providerName(item.key.slice(0, item.key.indexOf("\u0001")))}` }
    : { slot: item.slot, name: item.name })
})
const options = computed(() => {
  const providers = new Map<string, { tokens: number; models: Map<string, number> }>()
  for (const row of props.stats.requests) {
    let provider = providers.get(row.providerId)
    if (provider === undefined) providers.set(row.providerId, provider = { tokens: 0, models: new Map() })
    provider.tokens += row.tokens
    provider.models.set(modelKey(row), (provider.models.get(modelKey(row)) ?? 0) + row.tokens)
  }
  return [...providers].sort((a, b) => b[1].tokens - a[1].tokens || a[0].localeCompare(b[0])).map(([id, provider]) => ({
    id,
    name: providerName(id),
    models: [...provider.models].sort((a, b) => b[1] - a[1] || a[0].localeCompare(b[0])).map(([key]) => ({ key, name: modelName(key) })),
  }))
})
const modelCount = computed(() => options.value.reduce((count, provider) => count + provider.models.length, 0))
const filterOptions = computed<UiSelectEntry[]>(() => [
  { value: "", label: t("stats.allModels") },
  ...options.value.map((provider) => ({
    label: provider.name,
    options: [
      ...(provider.models.length > 1 ? [{ value: `p:${provider.id}`, label: t("stats.providerAll", { name: provider.name }) }] : []),
      ...provider.models.map((model) => ({ value: `m:${model.key}`, label: model.name })),
    ],
  })),
])
const integer = computed(() => new Intl.NumberFormat(locale.value))
const percentFormat = computed(() => new Intl.NumberFormat(locale.value, { style: "percent", maximumFractionDigits: 1 }))
const moneyFormat = computed(() => new Intl.NumberFormat(locale.value, { style: "currency", currency: "USD" }))
const cacheSummary = computed(() => {
  const read = sum.value.cacheReadTokens
  if (read <= 0) return undefined
  let priced = false
  let savings = 0
  for (const row of rows.value) {
    if (row.cacheReadTokens <= 0) continue
    const price = prices.value.get(modelKey(row))
    if (price === undefined) continue
    priced = true
    savings += cacheSavings(row, price)
  }
  if (!priced) return { read, priced: false, savings: 0, reduction: 0 }
  const full = (sum.value.cost ?? 0) + savings
  return { read, priced: true, savings, reduction: full > 0 ? savings / full : 0 }
})
const tiles = computed(() => {
  const value = sum.value
  const list: { key: string; label: string; value: string; title?: string; detail?: string; tone?: "primary" }[] = [
    { key: "requests", label: t("stats.requests"), value: integer.value.format(value.requests) },
    {
      key: "tokens",
      label: t("stats.tokens"),
      value: compactNumber(value.tokens, locale.value),
      title: t("stats.tokensDetail", { prompt: integer.value.format(value.promptTokens), cached: integer.value.format(value.cacheReadTokens), completion: integer.value.format(value.completionTokens) }),
    },
    { key: "hitRate", label: t("stats.hitRate"), value: percent(hitRate(value)) },
    { key: "successRate", label: t("stats.successRate"), value: percent(successRate(value)) },
  ]
  const cache = cacheSummary.value
  if (cache !== undefined) {
    const tokens = compactNumber(cache.read, locale.value)
    list.push(cache.priced
      ? {
        key: "cacheSavings",
        label: t("stats.cacheSavings"),
        value: money(cache.savings),
        detail: t("stats.cacheSavingsDetail", { tokens, percent: percentFormat.value.format(cache.reduction) }),
        title: t("stats.costNote"),
        tone: "primary",
      }
      : {
        key: "cacheSavings",
        label: t("stats.cacheSavings"),
        value: tokens,
        detail: t("stats.cacheHits"),
        tone: "primary",
      })
  }
  if (prices.value.size > 0) {
    const unpriced = rows.value.some((row) => row.tokens > 0 && !prices.value.has(modelKey(row)))
    list.push({ key: "cost", label: t("stats.cost"), value: money(value.cost), title: t(unpriced ? "stats.costPartial" : "stats.costNote") })
  }
  return list
})
const compositionAll = computed(() => {
  const value = sum.value
  const read = value.cacheReadTokens
  const write = value.cacheWriteTokens
  const input = Math.max(0, value.promptTokens - read - write)
  const output = value.completionTokens
  const total = read + write + input + output
  if (total <= 0) return []
  const parts = [
    { key: "cacheRead", label: t("stats.cacheRead"), value: read, color: "var(--primary)" },
    { key: "cacheWrite", label: t("stats.cacheWrite"), value: write, color: "var(--info)" },
    { key: "inputTokens", label: t("stats.inputTokens"), value: input, color: "var(--warning)" },
    { key: "outputTokens", label: t("stats.outputTokens"), value: output, color: "var(--success)" },
  ]
  return parts.map((part) => ({
    ...part,
    share: part.value / total,
    percent: percentFormat.value.format(part.value / total),
    tokens: compactNumber(part.value, locale.value),
  }))
})
const composition = computed(() => compositionAll.value.filter((part) => part.value > 0))
const groupSavings = computed(() => {
  const map = new Map<string, number>()
  for (const row of rows.value) {
    const price = prices.value.get(modelKey(row))
    if (price === undefined) continue
    const key = by.value === "model" ? modelKey(row) : row.providerId
    map.set(key, (map.get(key) ?? 0) + cacheSavings(row, price))
  }
  return map
})
const breakdownColumns = computed(() => [
  ...(["requests", "tokens", "share", "hitRate", "successRate", "speed"] as const).map((key) => ({ key, label: t(`stats.${key}`) })),
  ...(prices.value.size > 0 ? [{ key: "cost", label: t("stats.cost") }] : []),
])
const breakdown = computed<BreakdownRow[]>(() => {
  const several = new Set(rows.value.map((row) => row.providerId)).size > 1
  return groups(rows.value, by.value, prices.value, colors.value).map((group) => {
    const share = sum.value.tokens > 0 ? group.totals.tokens / sum.value.tokens : 0
    const saved = groupSavings.value.get(group.key) ?? 0
    return {
      key: group.key,
      ...(group.slot === undefined ? {} : { slot: group.slot }),
      name: label(group.key),
      ...(by.value === "model" && several ? { detail: providerName(group.providerId) } : {}),
      ...(saved > 0 ? { savings: money(saved) } : {}),
      share,
      values: figures(group.totals, share),
    }
  })
})

function matches(row: RequestUsage): boolean {
  if (filter.value === "") return true
  return filter.value.startsWith("p:") ? row.providerId === filter.value.slice(2) : modelKey(row) === filter.value.slice(2)
}

function providerName(id: string): string {
  return named.value.provider.get(id) ?? (id || t("stats.unknown"))
}

function modelName(key: string): string {
  return named.value.model.get(key)?.modelName ?? (key.slice(key.indexOf("\u0001") + 1) || t("stats.unknown"))
}

function label(key: string): string {
  return by.value === "provider" ? providerName(key) : modelName(key)
}

function percent(value: number | undefined): string {
  return value === undefined ? "—" : percentFormat.value.format(value)
}

/** A cost under a cent shows as less than one. */
function money(value: number | undefined): string {
  if (value === undefined) return "—"
  return value > 0 && value < 0.01 ? `<${moneyFormat.value.format(0.01)}` : moneyFormat.value.format(value)
}

function rate(value: number | undefined): string {
  if (value === undefined) return "—"
  return `${new Intl.NumberFormat(locale.value, { maximumFractionDigits: value < 10 ? 1 : 0 }).format(value)} tok/s`
}

function figures(value: Totals, share: number): Record<string, string> {
  return {
    requests: integer.value.format(value.requests),
    tokens: compactNumber(value.tokens, locale.value),
    share: percent(share),
    hitRate: percent(hitRate(value)),
    successRate: percent(successRate(value)),
    speed: rate(speed(value)),
    cost: money(value.cost),
  }
}
</script>

<template>
  <div class="usage-details">
    <div class="details-filters">
      <div class="ui-segmented" role="group" :aria-label="t('stats.range')">
        <button v-for="option in RANGES" :key="option" type="button" :aria-pressed="range === option" @click="range = option">{{ t(`stats.${option}`) }}</button>
      </div>
      <UiSelect v-if="modelCount > 1" v-model="filter" :options="filterOptions" size="md" :aria-label="t('stats.filter')" />
      <div class="ui-segmented details-by" role="group" :aria-label="t('stats.groupBy')">
        <button v-for="option in dimensions" :key="option" type="button" :aria-pressed="by === option" @click="by = option">{{ t(`stats.${option}`) }}</button>
      </div>
    </div>
    <UsageTiles :tiles="tiles" />
    <div v-if="composition.length > 0" class="token-composition">
      <div class="token-composition-bar" role="img" :aria-label="t('stats.tokenComposition')">
        <div v-for="part in composition" :key="part.key" class="token-composition-segment" :style="{ flexGrow: part.value, background: part.color }" :title="`${part.label} ${part.tokens} (${part.percent})`" />
      </div>
      <ul class="token-composition-legend" :aria-label="t('stats.tokenComposition')">
        <li v-for="part in compositionAll" :key="part.key" :title="`${part.label} ${part.tokens} (${part.percent})`">
          <i :style="{ background: part.color }" aria-hidden="true" />
          <span>{{ part.label }}</span>
          <strong>{{ part.percent }}</strong>
        </li>
      </ul>
    </div>
    <p v-if="sum.requests === 0" class="details-empty">{{ t("stats.noRequests") }}</p>
    <template v-else>
      <UsageCard :title="t('stats.trend')">
        <UsageTrend :columns="trend.columns" :unit="trend.unit" :series="series" />
      </UsageCard>
      <UsageCard :title="t('stats.breakdown')">
        <UsageBreakdown :rows="breakdown" :columns="breakdownColumns" :heading="t(`stats.${by}`)" />
      </UsageCard>
    </template>
  </div>
</template>

<style scoped>
/* Series colors are the global --series-* tokens (styles/global.css). */
.usage-details { display: grid; gap: var(--space-6); }
.details-filters { display: flex; flex-wrap: wrap; align-items: center; gap: var(--space-3); }
.details-filters > :deep(.ui-select) { width: auto; max-width: 260px; }
.details-by { margin-left: auto; }
.token-composition { display: grid; gap: var(--space-2); }
.token-composition-bar { display: flex; height: 6px; gap: 2px; overflow: hidden; border-radius: var(--radius-pill); background: var(--muted); }
.token-composition-segment { min-width: 2px; flex-basis: 0; }
.token-composition-legend { display: flex; min-width: 0; flex-wrap: nowrap; align-items: center; gap: var(--space-3); margin: 0; padding: 0; overflow-x: auto; color: var(--muted-foreground); font-size: var(--text-xs); list-style: none; white-space: nowrap; scrollbar-width: thin; }
.token-composition-legend > li { display: inline-flex; flex: none; align-items: center; gap: var(--space-1); }
.token-composition-legend i { width: 7px; height: 7px; flex: none; border-radius: 50%; }
.token-composition-legend strong { color: var(--foreground); font-family: var(--font-mono); font-size: var(--text-xs); font-variant-numeric: tabular-nums; font-weight: var(--weight-medium); }
.details-empty { margin: 0; padding: var(--space-8) 0; color: var(--muted-foreground); font-size: var(--text-sm); text-align: center; }
</style>
