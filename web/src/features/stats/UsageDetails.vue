<script setup lang="ts">
import { computed, ref } from "vue"
import { useI18n } from "vue-i18n"
import { RouterLink } from "vue-router"
import { X } from "lucide-vue-next"
import UiSelect, { type UiSelectEntry } from "../../components/UiSelect.vue"
import { saveFile } from "../../desktop"
import type { RequestUsage, SessionStats, UsagePrice } from "../../rpc/protocol"
import { useToastStore } from "../../stores/toast"
import { RANGES, cacheSavings, columns, compactNumber, dayNumber, groups, hitRate, modelKey, names, rangeStart, slots, speed, successRate, totals, type BreakdownRow, type Dimension, type Range, type Totals, type TrendMetric } from "./stats"
import UsageBreakdown from "./UsageBreakdown.vue"
import UsageCard from "./UsageCard.vue"
import UsageTiles from "./UsageTiles.vue"
import UsageTrend from "./UsageTrend.vue"

/** Model requests in a range ending today, optionally of one provider or model, by model or by provider. */
const props = defineProps<{ stats: SessionStats; weekStart: number }>()
const { t, locale } = useI18n()
const toast = useToastStore()
const range = ref<Range>("today")
const TREND_METRICS: readonly TrendMetric[] = ["tokens", "cost", "hitRate"]
const trendMetric = ref<TrendMetric>("tokens")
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
const trend = computed(() => columns(range.value, rows.value, props.stats.hours.filter(matches), props.stats.today, start.value, props.weekStart, by.value, colors.value, prices.value))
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
      ...(provider.models.length > 1 || filter.value === `p:${provider.id}` ? [{ value: `p:${provider.id}`, label: t("stats.providerAll", { name: provider.name }) }] : []),
      ...provider.models.map((model) => ({ value: `m:${model.key}`, label: model.name })),
    ],
  })),
])
const integer = computed(() => new Intl.NumberFormat(locale.value))
const percentFormat = computed(() => new Intl.NumberFormat(locale.value, { style: "percent", maximumFractionDigits: 1 }))
const moneyFormat = computed(() => new Intl.NumberFormat(locale.value, { style: "currency", currency: "USD" }))
const unitPriceFormat = computed(() => new Intl.NumberFormat(locale.value, { style: "currency", currency: "USD", currencyDisplay: "narrowSymbol", minimumFractionDigits: 2, maximumFractionDigits: 3 }))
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
  if (value.reasoningTokens > 0) {
    const share = value.completionTokens > 0 ? value.reasoningTokens / value.completionTokens : 0
    list.push({
      key: "reasoning",
      label: t("stats.reasoningTokens"),
      value: compactNumber(value.reasoningTokens, locale.value),
      detail: t("stats.reasoningShare", { percent: percentFormat.value.format(share) }),
      title: t("stats.reasoningDetail", { tokens: integer.value.format(value.reasoningTokens), completion: integer.value.format(value.completionTokens) }),
    })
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
  ...(prices.value.size > 0 ? [{ key: "effectivePrice", label: t("stats.effectivePrice") }] : []),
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
      sortValues: sortFigures(group.totals, share),
    }
  })
})
const filterLabel = computed(() => {
  if (filter.value === "") return ""
  if (filter.value.startsWith("p:")) return t("stats.providerAll", { name: providerName(filter.value.slice(2)) })
  if (filter.value.startsWith("m:")) return modelName(filter.value.slice(2))
  return ""
})
const activeBreakdownKey = computed(() => filter.value === "" ? undefined : filter.value.slice(2))
const cacheInsight = computed(() => {
  const cache = cacheSummary.value
  const rate = hitRate(sum.value)
  if (cache === undefined || rate === undefined) return undefined
  const tokens = compactNumber(cache.read, locale.value)
  return {
    text: t("stats.cacheInsight", { rate: percentFormat.value.format(rate), tokens }),
    title: cache.priced
      ? t("stats.cacheSavingsDetail", { tokens, percent: percentFormat.value.format(cache.reduction) })
      : t("stats.cacheHits"),
  }
})
const effectiveBlendedPrice = computed(() => {
  const value = sum.value
  return value.cost !== undefined && value.tokens > 0 ? value.cost / value.tokens * 1e6 : undefined
})
/** Prompt tokens read from cache against every prompt token: uncached input, cache reads and cache writes. */
const cacheEfficiency = computed(() => {
  const value = sum.value
  const read = value.cacheReadTokens
  const write = value.cacheWriteTokens
  const input = Math.max(0, value.promptTokens - read - write)
  const total = input + read + write
  if (total <= 0) return undefined
  return { rate: read / total, read, write, input, total }
})
const cacheEfficiencyLabel = computed(() => {
  const cache = cacheSummary.value
  if (cache === undefined) return undefined
  return cache.priced ? t("stats.savedAmount", { amount: money(cache.savings) }) : t("stats.cacheHits")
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

/** A cost per million tokens: `$0.42`, or `< $0.01` for a tiny effective price. */
function unitPrice(value: number | undefined): string {
  if (value === undefined) return "—"
  if (value > 0 && value < 0.01) return `<${unitPriceFormat.value.format(0.01)}`
  return unitPriceFormat.value.format(value)
}

function rate(value: number | undefined): string {
  if (value === undefined) return "—"
  return `${new Intl.NumberFormat(locale.value, { maximumFractionDigits: value < 10 ? 1 : 0 }).format(value)} tok/s`
}

function figures(value: Totals, share: number): Record<string, string> {
  const effective = value.cost !== undefined && value.tokens > 0 ? value.cost / value.tokens * 1e6 : undefined
  return {
    requests: integer.value.format(value.requests),
    tokens: compactNumber(value.tokens, locale.value),
    share: percent(share),
    hitRate: percent(hitRate(value)),
    successRate: percent(successRate(value)),
    speed: rate(speed(value)),
    cost: money(value.cost),
    effectivePrice: unitPrice(effective),
  }
}

function sortFigures(value: Totals, share: number): Record<string, number | undefined> {
  const effective = value.cost !== undefined && value.tokens > 0 ? value.cost / value.tokens * 1e6 : undefined
  return {
    requests: value.requests,
    tokens: value.tokens,
    share,
    hitRate: hitRate(value),
    successRate: successRate(value),
    speed: speed(value),
    cost: value.cost,
    effectivePrice: effective,
  }
}

function drillDown(key: string): void {
  if (key === "") {
    filter.value = ""
    return
  }
  filter.value = by.value === "model" ? `m:${key}` : `p:${key}`
}

function markdownCell(value: string): string {
  return value.replace(/\|/g, "\\|").replace(/\s*\n\s*/g, " ")
}

function markdownReport(): string {
  const cache = cacheSummary.value
  const cacheText = cache === undefined
    ? "—"
    : cache.priced
      ? `${money(cache.savings)} (${t("stats.cacheSavingsDetail", { tokens: compactNumber(cache.read, locale.value), percent: percentFormat.value.format(cache.reduction) })})`
      : `${compactNumber(cache.read, locale.value)} ${t("stats.tokens")}`
  const lines = [
    `# ${t("stats.reportTitle")}`,
    "",
    `- ${t("stats.range")}: ${t(`stats.${range.value}`)}`,
    `- ${t("stats.filter")}: ${filterLabel.value || t("stats.allModels")}`,
    `- ${t("stats.tokens")}: ${compactNumber(sum.value.tokens, locale.value)}`,
    `- ${t("stats.reasoningTokens")}: ${compactNumber(sum.value.reasoningTokens, locale.value)}`,
    `- ${t("stats.requests")}: ${integer.value.format(sum.value.requests)}`,
    `- ${t("stats.hitRate")}: ${percent(hitRate(sum.value))}`,
    `- ${t("stats.cacheSavings")}: ${cacheText}`,
    `- ${t("stats.cost")}: ${money(sum.value.cost)}`,
    `- ${t("stats.effectivePrice")}: ${unitPrice(effectiveBlendedPrice.value)}`,
    "",
    `## ${t("stats.breakdown")}`,
    "",
    `| ${[t("stats.model"), t("stats.provider"), t("stats.requests"), t("stats.tokens"), t("stats.reasoningTokens"), t("stats.share"), t("stats.hitRate"), t("stats.cost"), t("stats.effectivePrice")].map(markdownCell).join(" | ")} |`,
    `| ${["---", "---", "---:", "---:", "---:", "---:", "---:", "---:", "---:"].join(" | ")} |`,
  ]
  for (const group of groups(rows.value, "model", prices.value, colors.value)) {
    const share = sum.value.tokens > 0 ? group.totals.tokens / sum.value.tokens : 0
    const effective = group.totals.cost !== undefined && group.totals.tokens > 0 ? group.totals.cost / group.totals.tokens * 1e6 : undefined
    const cells = [
      modelName(group.key),
      providerName(group.providerId),
      integer.value.format(group.totals.requests),
      compactNumber(group.totals.tokens, locale.value),
      compactNumber(group.totals.reasoningTokens, locale.value),
      percent(share),
      percent(hitRate(group.totals)),
      money(group.totals.cost),
      unitPrice(effective),
    ]
    lines.push(`| ${cells.map(markdownCell).join(" | ")} |`)
  }
  return `${lines.join("\n")}\n`
}

function csvCell(value: string | number | undefined): string {
  if (value === undefined) return ""
  const text = String(value)
  return /[",\n\r]/.test(text) ? `"${text.replaceAll("\"", "\"\"")}"` : text
}

function rounded(value: number): number {
  return Math.round(value * 1e6) / 1e6
}

function csvReport(): string {
  const several = new Set(rows.value.map((row) => row.providerId)).size > 1
  const header = [
    t(`stats.${by.value}`),
    ...(by.value === "model" && several ? [t("stats.provider")] : []),
    t("stats.requests"),
    t("stats.tokens"),
    t("stats.reasoningTokens"),
    `${t("stats.share")} (%)`,
    `${t("stats.hitRate")} (%)`,
    `${t("stats.successRate")} (%)`,
    `${t("stats.speed")} (tok/s)`,
    `${t("stats.cost")} (USD)`,
    `${t("stats.effectivePrice")} (USD/1M)`,
  ]
  const lines = [header.map(csvCell).join(",")]
  for (const group of groups(rows.value, by.value, prices.value, colors.value)) {
    const share = sum.value.tokens > 0 ? group.totals.tokens / sum.value.tokens * 100 : 0
    const hit = hitRate(group.totals)
    const success = successRate(group.totals)
    const rate = speed(group.totals)
    const effective = group.totals.cost !== undefined && group.totals.tokens > 0 ? group.totals.cost / group.totals.tokens * 1e6 : undefined
    const cells: Array<string | number | undefined> = [
      label(group.key),
      ...(by.value === "model" && several ? [providerName(group.providerId)] : []),
      group.totals.requests,
      group.totals.tokens,
      group.totals.reasoningTokens,
      rounded(share),
      hit === undefined ? undefined : rounded(hit * 100),
      success === undefined ? undefined : rounded(success * 100),
      rate === undefined ? undefined : rounded(rate),
      group.totals.cost === undefined ? undefined : rounded(group.totals.cost),
      effective === undefined ? undefined : rounded(effective),
    ]
    lines.push(cells.map(csvCell).join(","))
  }
  return `${lines.join("\n")}\n`
}

async function exportCsv(): Promise<void> {
  const name = `lacus-usage-${range.value}.csv`
  try {
    const path = await saveFile(name, "\uFEFF" + csvReport(), "text/csv;charset=utf-8")
    if (path === undefined) return
    toast.push({ tone: "success", title: t("export.saved"), description: path })
  } catch (cause) {
    toast.push({ tone: "danger", title: t("export.saveFailed"), description: cause instanceof Error ? cause.message : String(cause) })
  }
}

defineExpose({ markdownReport, csvReport, exportCsv })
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
    <div v-if="filter !== ''" class="details-filter-bar">
      <span class="ui-chip details-filter-chip">
        <span>{{ t("stats.filteredBy", { filter: filterLabel }) }}</span>
        <button type="button" class="ui-chip-remove" :aria-label="t('stats.clearFilter')" v-tooltip="t('stats.clearFilter')" @click="filter = ''">
          <X aria-hidden="true" />
        </button>
      </span>
    </div>
    <UsageTiles :tiles="tiles" />
    <section v-if="sum.requests > 0" class="usage-efficiency-insight" :aria-label="t('stats.efficiencyInsight')">
      <div class="efficiency-insight-main">
        <span class="efficiency-insight-label">{{ t("stats.efficiencyInsight") }}</span>
        <span v-if="cacheSummary?.priced" class="ui-badge efficiency-insight-badge" data-tone="primary" data-size="sm">{{ t("stats.cacheNetSavings", { amount: money(cacheSummary.savings) }) }}</span>
        <span v-if="effectiveBlendedPrice !== undefined" class="ui-badge efficiency-insight-badge" data-tone="primary" data-size="sm">{{ t("stats.effectiveBlendedPrice", { price: unitPrice(effectiveBlendedPrice) }) }}</span>
      </div>
      <RouterLink class="ui-button" data-variant="secondary" data-size="sm" to="/settings/agent">{{ t("stats.tuneEfficiency") }}</RouterLink>
    </section>
    <section v-if="cacheEfficiency" class="usage-cache-kpi" :aria-label="t('stats.cacheEfficiency')">
      <div class="cache-kpi-main">
        <div class="cache-kpi-heading">
          <span class="cache-kpi-label">{{ t("stats.cacheEfficiency") }}</span>
          <span class="cache-kpi-detail">{{ t("stats.cacheEfficiencyDetail", { rate: percent(cacheEfficiency.rate) }) }}</span>
        </div>
        <div class="cache-kpi-metric-row">
          <strong class="cache-kpi-rate">{{ percent(cacheEfficiency.rate) }}</strong>
          <span v-if="cacheEfficiencyLabel" class="ui-badge cache-kpi-saved" data-tone="primary" data-size="sm">{{ cacheEfficiencyLabel }}</span>
        </div>
        <div class="ui-progress cache-kpi-bar" data-size="md" role="progressbar" :aria-label="t('stats.cacheEfficiency')" aria-valuemin="0" aria-valuemax="100" :aria-valuenow="Math.round(cacheEfficiency.rate * 100)">
          <span :style="{ '--value': `${Math.min(100, Math.max(0, cacheEfficiency.rate * 100))}%` }" />
        </div>
      </div>
      <dl class="cache-kpi-facts">
        <div><dt>{{ t("stats.cacheRead") }}</dt><dd>{{ compactNumber(cacheEfficiency.read, locale) }}</dd></div>
        <div><dt>{{ t("stats.cacheWrite") }}</dt><dd>{{ compactNumber(cacheEfficiency.write, locale) }}</dd></div>
        <div><dt>{{ t("stats.uncachedPrompt") }}</dt><dd>{{ compactNumber(cacheEfficiency.input, locale) }}</dd></div>
        <div><dt>{{ t("stats.cacheSavings") }}</dt><dd class="cache-kpi-ink">{{ cacheSummary?.priced ? money(cacheSummary.savings) : compactNumber(cacheEfficiency.read, locale) }}</dd></div>
      </dl>
    </section>
    <div v-if="composition.length > 0" class="token-composition">
      <div class="token-composition-top">
        <div class="token-composition-bar" role="img" :aria-label="t('stats.tokenComposition')">
          <div v-for="part in composition" :key="part.key" class="token-composition-segment" :style="{ flexGrow: part.value, background: part.color }" :title="`${part.label} ${part.tokens} (${part.percent})`" />
        </div>
        <span v-if="cacheInsight" class="ui-badge token-cache-insight" data-tone="primary" data-size="sm" :title="cacheInsight.title">{{ cacheInsight.text }}</span>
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
        <template #actions>
          <div class="ui-segmented trend-metric-switch" role="group" :aria-label="t('stats.trendMetric')">
            <button v-for="option in TREND_METRICS" :key="option" type="button" :aria-pressed="trendMetric === option" @click="trendMetric = option">{{ t(`stats.metric.${option}`) }}</button>
          </div>
        </template>
        <UsageTrend :columns="trend.columns" :unit="trend.unit" :series="series" :metric="trendMetric" />
      </UsageCard>
      <UsageCard :title="t('stats.breakdown')">
        <UsageBreakdown :rows="breakdown" :columns="breakdownColumns" :heading="t(`stats.${by}`)" :active-key="activeBreakdownKey" @select="drillDown" />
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
.details-filter-bar { display: flex; }
.details-filter-chip { color: var(--primary-ink); border-color: color-mix(in oklab, var(--primary) 35%, var(--border)); background: var(--primary-soft); }
.token-composition { display: grid; gap: var(--space-2); }
.token-composition-top { display: flex; min-width: 0; flex-wrap: wrap; align-items: center; gap: var(--space-2); }
.token-composition-bar { display: flex; height: 6px; gap: 2px; overflow: hidden; border-radius: var(--radius-pill); background: var(--muted); }
.token-composition-top > .token-composition-bar { flex: 1 1 140px; min-width: 140px; }
.token-composition-segment { min-width: 2px; flex-basis: 0; }
.token-cache-insight { flex: none; color: var(--primary-ink); background: var(--primary-soft); font-family: var(--font-mono); font-variant-numeric: tabular-nums; }
.token-composition-legend { display: flex; min-width: 0; flex-wrap: nowrap; align-items: center; gap: var(--space-3); margin: 0; padding: 0; overflow-x: auto; color: var(--muted-foreground); font-size: var(--text-xs); list-style: none; white-space: nowrap; scrollbar-width: thin; }
.token-composition-legend > li { display: inline-flex; flex: none; align-items: center; gap: var(--space-1); }
.token-composition-legend i { width: 7px; height: 7px; flex: none; border-radius: 50%; }
.token-composition-legend strong { color: var(--foreground); font-family: var(--font-mono); font-size: var(--text-xs); font-variant-numeric: tabular-nums; font-weight: var(--weight-medium); }
.details-empty { margin: 0; padding: var(--space-8) 0; color: var(--muted-foreground); font-size: var(--text-sm); text-align: center; }
.usage-efficiency-insight { display: flex; flex-wrap: wrap; align-items: center; justify-content: space-between; gap: var(--space-3); padding: var(--space-3) var(--space-4); border: 1px solid color-mix(in oklab, var(--primary) 26%, var(--border)); border-radius: var(--radius-lg); background: linear-gradient(120deg, var(--primary-soft), transparent 70%), var(--card); }
.efficiency-insight-main { display: flex; min-width: 0; flex-wrap: wrap; align-items: center; gap: var(--space-2); }
.efficiency-insight-label { color: var(--primary-ink); font-size: var(--text-sm); font-weight: var(--weight-medium); }
.efficiency-insight-badge { font-family: var(--font-mono); font-variant-numeric: tabular-nums; }
.trend-metric-switch { height: var(--control-sm); padding: 2px; }
.trend-metric-switch > button { height: 22px; padding: 0 var(--space-2); font-size: var(--text-xs); }
.usage-cache-kpi { display: grid; grid-template-columns: minmax(0, 1.2fr) minmax(0, 1fr); gap: var(--space-4); padding: var(--space-4) var(--space-5); border: 1px solid color-mix(in oklab, var(--primary) 22%, var(--border)); border-radius: var(--radius-lg); background: linear-gradient(135deg, var(--primary-soft), transparent 72%), var(--card); }
.cache-kpi-main { display: grid; gap: var(--space-2); align-content: start; min-width: 0; }
.cache-kpi-heading { display: flex; flex-wrap: wrap; align-items: baseline; gap: var(--space-1) var(--space-2); }
.cache-kpi-label { color: var(--foreground); font-size: var(--text-sm); font-weight: var(--weight-medium); }
.cache-kpi-detail { color: var(--muted-foreground); font-size: var(--text-xs); font-variant-numeric: tabular-nums; }
.cache-kpi-metric-row { display: flex; flex-wrap: wrap; align-items: center; gap: var(--space-2); }
.cache-kpi-rate { color: var(--primary-ink); font-size: var(--text-title); font-weight: var(--weight-semibold); font-variant-numeric: tabular-nums; line-height: var(--leading-tight); }
.cache-kpi-saved { font-variant-numeric: tabular-nums; }
.cache-kpi-bar { width: 100%; }
.cache-kpi-bar > span { background: var(--primary); }
.cache-kpi-facts { display: grid; margin: 0; grid-template-columns: repeat(2, minmax(0, 1fr)); gap: var(--space-2) var(--space-4); align-content: center; }
.cache-kpi-facts > div { display: grid; gap: 2px; min-width: 0; }
.cache-kpi-facts dt { color: var(--muted-foreground); font-size: var(--text-xs); }
.cache-kpi-facts dd { margin: 0; overflow: hidden; color: var(--foreground); font-size: var(--text-md); font-weight: var(--weight-medium); font-variant-numeric: tabular-nums; text-overflow: ellipsis; white-space: nowrap; }
.cache-kpi-facts dd.cache-kpi-ink { color: var(--primary-ink); }
@media (max-width: 560px) { .usage-cache-kpi { grid-template-columns: minmax(0, 1fr); } }
@media (prefers-reduced-motion: reduce) { .cache-kpi-bar > span { transition: none; } }
</style>
