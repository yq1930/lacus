<script setup lang="ts">
import { computed } from "vue"
import { useI18n } from "vue-i18n"
import { compactNumber } from "./stats"

/** A token axis from zero to the last tick, its gridlines, the plot in the default slot and the dates under it. */
const props = defineProps<{ ticks: number[]; format?: (value: number) => string }>()
const { locale } = useI18n()
const top = computed(() => props.ticks[props.ticks.length - 1] || 1)
const labels = computed(() => props.ticks.map((tick) => props.format === undefined ? compactNumber(tick, locale.value) : props.format(tick)))
/** The axis is as wide as its widest label, which is positioned out of flow. */
const widest = computed(() => labels.value.reduce((wide, label) => label.length > wide.length ? label : wide, ""))
</script>

<template>
  <div class="usage-axes">
    <div class="axes-ticks" aria-hidden="true" :data-widest="widest">
      <span v-for="(tick, index) in ticks" :key="tick" :style="{ bottom: `${tick / top * 100}%` }">{{ labels[index] }}</span>
    </div>
    <div class="axes-plot">
      <span v-for="tick in ticks" :key="tick" class="axes-grid" aria-hidden="true" :style="{ bottom: `${tick / top * 100}%` }" />
      <slot />
    </div>
    <div class="axes-dates" aria-hidden="true"><slot name="dates" /></div>
  </div>
</template>

<style scoped>
.usage-axes { display: grid; grid-template-columns: auto minmax(0, 1fr); grid-template-rows: 180px auto; column-gap: var(--space-2); padding: var(--space-2) 12px 2px 0; color: var(--muted-foreground); font-size: var(--text-xs); font-variant-numeric: tabular-nums; line-height: 1; }
.axes-ticks { position: relative; }
.axes-ticks::before { display: block; height: 0; visibility: hidden; content: attr(data-widest); white-space: nowrap; }
.axes-ticks > span { position: absolute; right: 0; transform: translateY(50%); white-space: nowrap; }
.axes-plot { position: relative; }
.axes-grid { position: absolute; right: 0; left: 0; height: 1px; background: var(--border); }
.axes-dates { position: relative; display: flex; grid-column: 2; min-height: calc(1em + 6px); padding-top: 6px; }
</style>
