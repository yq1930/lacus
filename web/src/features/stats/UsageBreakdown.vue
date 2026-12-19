<script setup lang="ts">
import { computed } from "vue"
import { useI18n } from "vue-i18n"
import type { BreakdownRow } from "./stats"

/** Each model's or provider's share of the range as one bar, then its figures; a row without a color slot is "Other". */
const props = defineProps<{ rows: BreakdownRow[]; columns: { key: string; label: string }[]; heading: string }>()
const { t } = useI18n()
const segments = computed(() => {
  const list = props.rows.flatMap((row) => row.slot === undefined || row.share <= 0 ? [] : [{ key: row.key, slot: row.slot, share: row.share }])
  const other = props.rows.reduce((sum, row) => row.slot === undefined ? sum + row.share : sum, 0)
  return other > 0 ? [...list, { key: "", slot: 0, share: other }] : list
})
</script>

<template>
  <div class="usage-breakdown">
    <div v-if="segments.length > 1" class="breakdown-share" aria-hidden="true">
      <span v-for="segment in segments" :key="segment.key" :style="{ flexGrow: segment.share, background: `var(--series-${segment.slot})` }" />
    </div>
    <div class="breakdown-scroll app-scroll-viewport">
      <table class="breakdown-table">
        <thead>
          <tr>
            <th scope="col">{{ heading }}</th>
            <th v-for="column in columns" :key="column.key" scope="col">{{ column.label }}</th>
          </tr>
        </thead>
        <tbody>
          <tr v-for="row in rows" :key="row.key">
            <th scope="row">
              <span class="breakdown-label">
                <span class="breakdown-swatch" :style="{ background: `var(--series-${row.slot ?? 0})` }" aria-hidden="true" />
                <span class="breakdown-name">
                  <span class="breakdown-title-row">
                    <span>{{ row.name }}</span>
                    <small v-if="row.savings" class="breakdown-savings">{{ t("stats.savedAmount", { amount: row.savings }) }}</small>
                  </span>
                  <small v-if="row.detail">{{ row.detail }}</small>
                </span>
              </span>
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
.breakdown-share > span { min-width: 2px; flex-basis: 0; }
.breakdown-scroll { overflow-x: auto; }
.breakdown-table { width: 100%; border-collapse: collapse; font-size: var(--text-sm); font-variant-numeric: tabular-nums; white-space: nowrap; }
.breakdown-table :is(th, td) { padding: var(--space-2) 0 var(--space-2) var(--space-4); border-bottom: 1px solid var(--border); text-align: right; }
.breakdown-table :is(th, td):first-child { padding-left: 0; text-align: left; }
.breakdown-table thead th { padding-top: 0; color: var(--muted-foreground); font-weight: var(--weight-regular); }
.breakdown-table tbody tr:last-child > :is(th, td) { border-bottom: 0; padding-bottom: 0; }
.breakdown-table tbody th { font-weight: var(--weight-regular); }
.breakdown-label { display: flex; max-width: 280px; align-items: center; gap: var(--space-2); }
.breakdown-swatch { width: 10px; height: 10px; flex: none; border-radius: 2px; }
.breakdown-name { display: grid; min-width: 0; }
.breakdown-name > * { overflow: hidden; text-overflow: ellipsis; }
.breakdown-title-row { display: flex; min-width: 0; align-items: baseline; gap: var(--space-2); }
.breakdown-title-row > span { min-width: 0; overflow: hidden; text-overflow: ellipsis; }
.breakdown-savings { flex: none; color: var(--primary-ink); font-size: var(--text-2xs); font-variant-numeric: tabular-nums; white-space: nowrap; }
.breakdown-name > small { color: var(--muted-foreground); font-size: var(--text-xs); }
</style>
