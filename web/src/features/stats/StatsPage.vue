<script setup lang="ts">
import { computed, nextTick, ref, useId, watch } from "vue"
import { useI18n } from "vue-i18n"
import { Copy, Download, Menu } from "lucide-vue-next"
import BrandMark from "../../components/BrandMark.vue"
import { copyText } from "../../clipboard"
import type { SessionStats } from "../../rpc/protocol"
import { readSessionStats } from "../../rpc/read"
import { useAccountStore } from "../../stores/account"
import { useConnectionStore } from "../../stores/connection"
import { useToastStore } from "../../stores/toast"
import { useUiStore } from "../../stores/ui"
import { compactNumber, cumulative, summarize, weekly } from "./stats"
import PlanUsage from "./PlanUsage.vue"
import UsageBars from "./UsageBars.vue"
import UsageCalendar from "./UsageCalendar.vue"
import UsageCard from "./UsageCard.vue"
import UsageCumulative from "./UsageCumulative.vue"
import UsageDetails from "./UsageDetails.vue"
import UsageTiles from "./UsageTiles.vue"

type View = "daily" | "weekly" | "cumulative"
type Tab = "app" | "plan"

/** Model usage on this machine, read from its Session store, and the signed-in account's plan. */
const { t, locale } = useI18n()
const connection = useConnectionStore()
const account = useAccountStore()
const toast = useToastStore()
const ui = useUiStore()
const stats = ref<SessionStats>()
const details = ref<InstanceType<typeof UsageDetails>>()
const error = ref("")
const view = ref<View>("daily")
const chart = ref<HTMLElement>()
/** The page route is keyed by its full path, so the tab stays out of the query. */
const selected = ref<Tab>("app")
const views: View[] = ["daily", "weekly", "cumulative"]
const hasApp = computed(() => connection.supports("session.stats"))
/** A build with an account provider has a plan to show, or to sign in for. */
const hasPlan = computed(() => account.providerId !== undefined)
const loading = ref(hasApp.value)
const tabs = computed<Tab[]>(() => hasApp.value && hasPlan.value ? ["app", "plan"] : [])
const tab = computed<Tab>(() => (selected.value === "plan" || !hasApp.value) && hasPlan.value ? "plan" : "app")
/** Chinese calendars start the week on Monday. */
const weekStart = computed(() => locale.value.startsWith("zh") ? 1 : 0)
const shortName = computed(() => account.name?.split("@")[0] || account.name)
const tiles = computed(() => {
  if (stats.value === undefined) return []
  const summary = summarize(stats.value.days, stats.value.today)
  return [
    { key: "total", label: t("stats.total"), value: compactNumber(summary.total, locale.value) },
    { key: "peak", label: t("stats.peak"), value: compactNumber(summary.peak, locale.value) },
    { key: "longestTurn", label: t("stats.longestTurn"), value: duration(stats.value.longestTurnMs) },
    { key: "longestStreak", label: t("stats.longestStreak"), value: t("stats.days", { count: summary.longestStreak }, summary.longestStreak) },
    { key: "currentStreak", label: t("stats.currentStreak"), value: t("stats.days", { count: summary.currentStreak }, summary.currentStreak) },
  ]
})
const weeks = computed(() => stats.value === undefined ? [] : weekly(stats.value.days, stats.value.today, weekStart.value))
const running = computed(() => stats.value === undefined ? [] : cumulative(stats.value.days, stats.value.today, weekStart.value))
const dateFormat = computed(() => new Intl.DateTimeFormat(locale.value, { year: "numeric", month: "short", day: "numeric", timeZone: "UTC" }))
let generation = 0
const id = useId()

function tabId(option: Tab): string {
  return `${id}-tab-${option}`
}

function duration(ms: number | undefined): string {
  if (ms === undefined) return "—"
  const minutes = Math.floor(ms / 60_000)
  const hours = Math.floor(minutes / 60)
  if (hours > 0) return minutes % 60 > 0 ? t("stats.hoursMinutes", { hours, minutes: minutes % 60 }) : t("stats.hours", { hours })
  if (minutes > 0) return t("stats.minutes", { minutes })
  return t("stats.seconds", { seconds: Math.floor(ms / 1000) })
}

function select(next: Tab): void {
  selected.value = next
}
// A link elsewhere, as the sidebar's usage popover, opens the page on a tab.
watch(() => ui.statsTab, (request) => {
  if (request === undefined) return
  selected.value = request
  ui.statsTab = undefined
}, { immediate: true })

/** Arrow keys move between the tabs, as a tab list's do. */
function onTabKey(event: KeyboardEvent): void {
  if (event.isComposing || event.keyCode === 229) return
  const index = tabs.value.indexOf(tab.value)
  if (index < 0) return
  let next: Tab | undefined
  if (event.key === "ArrowRight") next = tabs.value[(index + 1) % tabs.value.length]
  else if (event.key === "ArrowLeft") next = tabs.value[(index - 1 + tabs.value.length) % tabs.value.length]
  else if (event.key === "Home") next = tabs.value[0]
  else if (event.key === "End") next = tabs.value[tabs.value.length - 1]
  else return
  if (next === undefined) return
  event.preventDefault()
  const list = event.currentTarget as HTMLElement
  select(next)
  void nextTick(() => list.querySelector<HTMLElement>('[role="tab"][aria-selected="true"]')?.focus())
}

async function load(): Promise<void> {
  if (connection.phase !== "connected" || !hasApp.value) return
  const request = ++generation
  loading.value = true
  try {
    const value = await connection.client.call("session.stats", {}, readSessionStats)
    if (request !== generation) return
    stats.value = value
    error.value = ""
  } catch (cause) {
    if (request === generation) error.value = cause instanceof Error && cause.message ? cause.message : String(cause)
  } finally {
    if (request === generation) loading.value = false
  }
}

async function copyReport(): Promise<void> {
  const report = details.value?.markdownReport()
  if (report === undefined) return
  try {
    await copyText(report)
    toast.push({ tone: "success", title: t("stats.reportCopied") })
  } catch {
    toast.push({ tone: "danger", title: t("chat.copyFailed") })
  }
}

function exportCsv(): void {
  void details.value?.exportCsv()
}

/** A window too narrow for a whole chart scrolls it, starting from the newest end. */
watch([view, stats, tab], async () => {
  await nextTick()
  const element = chart.value
  if (element !== undefined) element.scrollLeft = element.scrollWidth
}, { flush: "post" })
watch(() => connection.phase, (phase) => {
  if (phase !== "connected") {
    if (phase === "unauthenticated" || phase === "version-mismatch") loading.value = false
    return
  }
  void load()
  if (!account.loaded) void account.refresh()
}, { immediate: true })
</script>

<template>
  <section class="stats-page">
    <header class="session-header" data-tauri-drag-region="deep">
      <button v-if="ui.shellMode === 'compact'" class="ui-icon-button session-nav" data-variant="ghost" data-size="md" type="button" :aria-label="t('sidebar.openMenu')" @click="ui.drawerOpen = true"><Menu aria-hidden="true" /></button>
      <h1>{{ t("stats.title") }}</h1>
      <div v-if="tab === 'app' && stats" class="stats-header-actions">
        <button type="button" class="ui-button stats-report-action" data-size="sm" data-variant="secondary" @click="copyReport">
          <Copy aria-hidden="true" />{{ t("stats.copyReport") }}
        </button>
        <button type="button" class="ui-button stats-report-action" data-size="sm" data-variant="secondary" @click="exportCsv">
          <Download aria-hidden="true" />{{ t("stats.exportCsv") }}
        </button>
      </div>
    </header>
    <div class="stats-body app-scroll-viewport">
      <div v-if="account.name !== undefined" class="stats-profile">
        <BrandMark class="stats-avatar" aria-hidden="true" />
        <div class="stats-identity">
          <p class="stats-name">{{ shortName }}</p>
          <p v-if="account.email" class="stats-email">{{ account.email }}</p>
        </div>
      </div>
      <div v-if="tabs.length > 1" class="ui-tabs" role="tablist" :aria-label="t('stats.title')" @keydown="onTabKey">
        <button v-for="option in tabs" :id="tabId(option)" :key="option" type="button" role="tab" :aria-controls="`${id}-panel`" :aria-selected="tab === option" :tabindex="tab === option ? 0 : -1" @click="select(option)">{{ t(`stats.${option}`) }}</button>
      </div>
      <div :id="`${id}-panel`" class="stats-panel" :role="tabs.length > 1 ? 'tabpanel' : undefined" :aria-labelledby="tabs.length > 1 ? tabId(tab) : undefined">
        <PlanUsage v-if="tab === 'plan'" />
        <!-- Hidden rather than removed, so the range and filters outlast a look at the plan. -->
        <div v-show="tab === 'app'" class="stats-app">
          <p v-if="error" class="ui-banner" data-tone="danger" role="alert">{{ error }}</p>
          <template v-if="stats">
            <UsageTiles :tiles="tiles" />
            <UsageCard :title="t('stats.activity')">
              <template #actions>
                <div class="ui-segmented" role="group" :aria-label="t('stats.activity')">
                  <button v-for="option in views" :key="option" type="button" :aria-pressed="view === option" @click="view = option">{{ t(`stats.${option}`) }}</button>
                </div>
              </template>
              <div ref="chart" class="stats-chart app-scroll-viewport">
                <UsageCalendar v-if="view === 'daily'" :days="stats.days" :today="stats.today" :week-start="weekStart" />
                <UsageBars v-else-if="view === 'weekly'" :weeks="weeks" />
                <UsageCumulative v-else :points="running" />
              </div>
              <table class="sr-only">
                <caption>{{ t("stats.activity") }}</caption>
                <tbody>
                  <tr v-for="day in stats.days" :key="day.date">
                    <th scope="row">{{ dateFormat.format(new Date(`${day.date}T00:00:00Z`)) }}</th>
                    <td>{{ day.tokens }} tokens</td>
                  </tr>
                </tbody>
              </table>
            </UsageCard>
            <UsageDetails ref="details" :stats="stats" :week-start="weekStart" />
          </template>
          <div v-else-if="loading && !error" class="stats-skeleton" role="status" :aria-label="t('common.loading')">
            <div class="stats-skeleton-tiles">
              <div v-for="index in 5" :key="index" class="stats-skeleton-tile">
                <span class="ui-skeleton stats-skeleton-label" />
                <span class="ui-skeleton stats-skeleton-value" />
              </div>
            </div>
            <div class="ui-skeleton stats-skeleton-card" />
            <div class="ui-skeleton stats-skeleton-card stats-skeleton-card-detail" />
          </div>
        </div>
      </div>
    </div>
  </section>
</template>

<style scoped>
.stats-page { display: grid; min-width: 0; min-height: 0; grid-template-rows: auto minmax(0, 1fr); overflow: hidden; }
.stats-header-actions { display: flex; grid-area: panel; align-items: center; gap: var(--space-1); margin-left: auto; }
.ui-button.stats-report-action[data-variant="secondary"] { border-color: color-mix(in oklab, var(--primary) 32%, var(--border)); background: var(--primary-soft); color: var(--primary-ink); }
.ui-button.stats-report-action[data-variant="secondary"]:hover:not(:disabled) { border-color: var(--primary); background: color-mix(in oklab, var(--primary) 16%, var(--card)); color: var(--primary-ink); }
.stats-body { display: grid; min-height: 0; grid-template-columns: minmax(0, 1fr); align-content: start; gap: var(--space-6); overflow-y: auto; padding: var(--space-6) clamp(var(--space-4), 4vw, var(--space-8)); }
.stats-body > * { width: 100%; max-width: 880px; margin: 0 auto; }
.stats-profile { display: flex; align-items: center; gap: var(--space-4); }
.stats-avatar { width: 56px; height: 56px; flex: none; }
.stats-identity { min-width: 0; }
.stats-identity > p { margin: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.stats-name { font-size: var(--text-subtitle); font-weight: var(--weight-semibold); line-height: var(--leading-tight); }
.stats-identity > .stats-email { margin-top: var(--space-1); color: var(--muted-foreground); font-size: var(--text-sm); }
.stats-body > .ui-tabs { margin-bottom: calc(-1 * var(--space-2)); }
.stats-panel, .stats-app { display: grid; min-width: 0; gap: var(--space-6); }
.stats-chart { overflow: auto hidden; }
.stats-skeleton { display: grid; gap: var(--space-6); }
.stats-skeleton-tiles { display: grid; grid-template-columns: repeat(auto-fit, minmax(128px, 1fr)); gap: var(--space-4); }
.stats-skeleton-tile { display: grid; gap: var(--space-2); }
.stats-skeleton-label { width: 60%; height: 12px; border-radius: var(--radius-pill); }
.stats-skeleton-value { width: 80%; height: 28px; border-radius: var(--control-sm-radius); }
.stats-skeleton-card { height: 260px; border-radius: var(--radius-lg); }
.stats-skeleton-card-detail { height: 160px; }
</style>
