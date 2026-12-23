<script setup lang="ts">
import { computed, ref } from "vue"
import { useI18n } from "vue-i18n"
import { ArrowUpDown, ChevronDown, ChevronUp } from "lucide-vue-next"
import type { BreakdownRow } from "./stats"

/** Each model's or provider's share of the range as one bar, then its figures; a row without a color slot is "Other". */
const props = defineProps<{ rows: BreakdownRow[]; columns: { key: string; label: string }[]; heading: string; activeKey?: string }>()
const emit = defineEmits<{ select: [key: string] }>()
const { t } = useI18n()
const SORTABLE = new Set(["tokens", "requests", "share", "hitRate", "successRate", "speed", "cost", "effectivePrice"])
const sortKey = ref<string>()
const sortDirection = ref<"asc" | "desc">("desc")
const segments = computed(() => {
  const list = props.rows.flatMap((row) => row.slot === undefined || row.share <= 0 ? [] : [{ key: row.key, name: row.name, slot: row.slot, share: row.share }])
  const other = props.rows.reduce((sum, row) => row.slot === undefined ? sum + row.share : sum, 0)
  return other > 0 ? [...list, { key: "", name: t("stats.other"), slot: 0, share: other }] : list
})
const sortedRows = computed(() => {
  const key = sortKey.value
  if (key === undefined) return props.rows
  const direction = sortDirection.value === "asc" ? 1 : -1
  return [...props.rows].sort((left, right) => {
    const a = sortValue(left, key)
    const b = sortValue(right, key)
    if (a === undefined && b === undefined) return 0
    if (a === undefined) return 1
    if (b === undefined) return -1
    return a === b ? 0 : (a - b) * direction
  })
})
function sortValue(row: BreakdownRow, key: string): number | undefined {
  const raw = row.sortValues?.[key]
  if (raw !== undefined) return raw
  const text = row.values[key]
  if (text === undefined || text === "—") return undefined
  const match = text.replace(/,/g, "").match(/-?\d+(?:\.\d+)?/)
  return match === null ? undefined : Number(match[0])
}
function toggleSort(key: string): void {
  if (!SORTABLE.has(key)) return
  if (sortKey.value === key) {
    sortDirection.value = sortDirection.value === "desc" ? "asc" : "desc"
    return
  }
  sortKey.value = key
  sortDirection.value = "desc"
}
function ariaSort(key: string): "ascending" | "descending" | "none" | undefined {
  if (!SORTABLE.has(key)) return undefined
  if (sortKey.value !== key) return "none"
  return sortDirection.value === "asc" ? "ascending" : "descending"
}
function selectKey(key: string): void {
  if (key !== "") emit("select", props.activeKey === key ? "" : key)
}
</script>

<template>
  <div class="usage-breakdown">
    <div v-if="segments.length > 1" class="breakdown-share" role="group" :aria-label="heading">
      <button
        v-for="segment in segments"
        :key="segment.key"
        type="button"
        class="breakdown-share-segment"
        :aria-pressed="segment.key !== '' && activeKey === segment.key"
        :aria-label="segment.name"
        :title="segment.name"
        :disabled="segment.key === ''"
        :style="{ flexGrow: segment.share, background: `var(--series-${segment.slot})` }"
        @click="selectKey(segment.key)"
      />
    </div>
    <div class="breakdown-scroll app-scroll-viewport">
      <table class="breakdown-table">
        <thead>
          <tr>
            <th scope="col">{{ heading }}</th>
            <th v-for="column in columns" :key="column.key" scope="col" :aria-sort="ariaSort(column.key)">
              <button
                v-if="SORTABLE.has(column.key)"
                type="button"
                class="breakdown-sort"
                :class="{ 'is-sorted': sortKey === column.key }"
                @click="toggleSort(column.key)"
              >
                <span>{{ column.label }}</span>
                <ChevronUp v-if="sortKey === column.key && sortDirection === 'asc'" :size="12" aria-hidden="true" />
                <ChevronDown v-else-if="sortKey === column.key && sortDirection === 'desc'" :size="12" aria-hidden="true" />
                <ArrowUpDown v-else :size="12" class="breakdown-sort-idle" aria-hidden="true" />
              </button>
              <template v-else>{{ column.label }}</template>
            </th>
          </tr>
        </thead>
        <tbody>
          <tr v-for="row in sortedRows" :key="row.key" class="breakdown-row" :data-active="activeKey === row.key || undefined" @click="selectKey(row.key)">
            <th scope="row">
              <button type="button" class="breakdown-label breakdown-drill" :aria-pressed="activeKey === row.key" @click.stop="selectKey(row.key)">
                <span class="breakdown-swatch" :style="{ background: `var(--series-${row.slot ?? 0})` }" aria-hidden="true" />
                <span class="breakdown-name">
                  <span class="breakdown-title-row">
                    <span>{{ row.name }}</span>
                    <small v-if="row.savings" class="breakdown-savings">{{ t("stats.savedAmount", { amount: row.savings }) }}</small>
                  </span>
                  <small v-if="row.detail">{{ row.detail }}</small>
                </span>
              </button>
            </th>
            <td v-for="column in columns" :key="column.key">{{ row.values[column.key] }}</td>
          </tr>
        </tbody>
      </table>
    </div>
  </div>
</template>

<style scoped>
.usage-breakdown { display: grid; gap: var(--space-4); }
.breakdown-share { display: flex; height: 8px; gap: 2px; overflow: hidden; border-radius: 4px; }
.breakdown-share-segment { min-width: 2px; flex-basis: 0; padding: 0; border: 0; cursor: pointer; }
.breakdown-share-segment:disabled { cursor: default; }
.breakdown-share-segment:focus-visible { outline: none; box-shadow: inset 0 0 0 2px var(--ring); }
.breakdown-share-segment[aria-pressed="true"] { box-shadow: inset 0 0 0 2px var(--primary-ink); }
.breakdown-scroll { overflow-x: auto; }
.breakdown-table { width: 100%; border-collapse: collapse; font-size: var(--text-sm); font-variant-numeric: tabular-nums; white-space: nowrap; }
.breakdown-table :is(th, td) { padding: var(--space-2) 0 var(--space-2) var(--space-4); border-bottom: 1px solid var(--border); text-align: right; }
.breakdown-table :is(th, td):first-child { padding-left: 0; text-align: left; }
.breakdown-table thead th { padding-top: 0; color: var(--muted-foreground); font-weight: var(--weight-regular); }
.breakdown-table tbody tr:last-child > :is(th, td) { border-bottom: 0; padding-bottom: 0; }
.breakdown-table tbody th { font-weight: var(--weight-regular); }
.breakdown-sort { display: inline-flex; align-items: center; gap: 3px; padding: 0; border: 0; border-radius: 4px; background: none; color: inherit; font: inherit; cursor: pointer; }
.breakdown-sort:hover, .breakdown-sort.is-sorted { color: var(--primary-ink); }
.breakdown-sort:focus-visible { outline: none; box-shadow: var(--focus-ring); }
.breakdown-sort svg { flex: none; color: var(--primary-ink); }
.breakdown-sort .breakdown-sort-idle { opacity: .35; }
.breakdown-row { cursor: pointer; transition: background-color var(--duration-hover) ease; }
.breakdown-row:hover > :is(th, td) { background: color-mix(in oklab, var(--primary) 4%, transparent); }
.breakdown-row[data-active] > :is(th, td) { background: var(--primary-soft); }
.breakdown-label { display: flex; max-width: 280px; align-items: center; gap: var(--space-2); }
.breakdown-drill { padding: 0; border: 0; border-radius: 4px; background: none; color: inherit; font: inherit; text-align: left; cursor: pointer; }
.breakdown-drill:focus-visible { outline: none; box-shadow: var(--focus-ring); }
.breakdown-swatch { width: 10px; height: 10px; flex: none; border-radius: 2px; }
.breakdown-name { display: grid; min-width: 0; }
.breakdown-name > * { overflow: hidden; text-overflow: ellipsis; }
.breakdown-title-row { display: flex; min-width: 0; align-items: baseline; gap: var(--space-2); }
.breakdown-title-row > span { min-width: 0; overflow: hidden; text-overflow: ellipsis; }
.breakdown-savings { flex: none; color: var(--primary-ink); font-size: var(--text-2xs); font-variant-numeric: tabular-nums; white-space: nowrap; }
.breakdown-name > small { color: var(--muted-foreground); font-size: var(--text-xs); }
</style>
