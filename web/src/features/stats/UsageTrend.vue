<script setup lang="ts">
import { computed, ref, watch } from "vue"
import { useI18n } from "vue-i18n"
import { calendarDate, compactNumber, ticks, type Column, type Unit } from "./stats"
import UsageAxes from "./UsageAxes.vue"

/**
 * Tokens a column, stacked by series from the bottom in `series` order; slot 0 is "Other".
 * The legend reads out the range, or the column under the pointer.
 */
const props = defineProps<{ columns: Column[]; unit: Unit; series: { slot: number; name: string }[] }>()
const { t, locale } = useI18n()
const hovered = ref<number>()
const focused = ref<number>()
const pinned = ref<number>()
const focusIndex = ref<number>()
watch(() => [props.unit, props.columns.length, props.columns[0]?.start, props.columns[props.columns.length - 1]?.start], () => {
  hovered.value = undefined
  focused.value = undefined
  pinned.value = undefined
  focusIndex.value = undefined
})
const columnsElement = ref<HTMLElement>()
const activeIndex = computed(() => {
  const index = hovered.value ?? focused.value ?? pinned.value
  return index !== undefined && index >= 0 && index < props.columns.length ? index : undefined
})
const scale = computed(() => ticks(Math.max(0, ...props.columns.map((column) => column.tokens))))
const top = computed(() => scale.value[scale.value.length - 1] || 1)
const hourFormat = computed(() => new Intl.DateTimeFormat(locale.value, { hour: "2-digit", minute: "2-digit", hourCycle: "h23", timeZone: "UTC" }))
const dayFormat = computed(() => new Intl.DateTimeFormat(locale.value, { month: "numeric", day: "numeric", timeZone: "UTC" }))
const dateFormat = computed(() => new Intl.DateTimeFormat(locale.value, { year: "numeric", month: "short", day: "numeric", timeZone: "UTC" }))
const readout = computed(() => {
  const column = activeIndex.value === undefined ? undefined : props.columns[activeIndex.value]
  const shown = column === undefined ? props.columns : [column]
  return {
    label: column === undefined ? t("stats.rangeTotal") : describe(column),
    tokens: shown.reduce((sum, item) => sum + item.tokens, 0),
    series: props.series.map((item) => ({ ...item, tokens: shown.reduce((sum, entry) => sum + (entry.slots.get(item.slot) ?? 0), 0) })),
  }
})
const tabStop = computed(() => {
  const index = focusIndex.value ?? pinned.value ?? props.columns.length - 1
  return index >= 0 && index < props.columns.length ? index : -1
})
/** About eight dates along the axis, the newest column among them; every third hour. */
const labelEvery = computed(() => props.unit === "hour" ? 3 : Math.max(1, Math.ceil(props.columns.length / 8)))

function hour(start: number): string {
  return hourFormat.value.format(new Date(Date.UTC(1970, 0, 1, start)))
}

function describe(column: Column): string {
  if (props.unit === "hour") return hour(column.start)
  if (props.unit === "week") return dateFormat.value.formatRange(calendarDate(column.start), calendarDate(column.start + 6))
  return dateFormat.value.format(calendarDate(column.start))
}

function axisLabel(column: Column, index: number): string {
  const shown = props.unit === "hour" ? index % labelEvery.value === 0 : (props.columns.length - 1 - index) % labelEvery.value === 0
  if (!shown) return ""
  return props.unit === "hour" ? hour(column.start) : dayFormat.value.format(calendarDate(column.start))
}

function tabIndex(index: number): number {
  return index === tabStop.value ? 0 : -1
}

function keyboardFocus(target: EventTarget | null): boolean {
  const element = target as HTMLElement | null
  return element === null || typeof element.matches !== "function" || element.matches(":focus-visible")
}

function onFocus(index: number, event: FocusEvent): void {
  focusIndex.value = index
  focused.value = keyboardFocus(event.currentTarget) ? index : undefined
}

function onColumnsFocusOut(event: FocusEvent): void {
  const next = event.relatedTarget as Node | null
  if (next !== null && columnsElement.value?.contains?.(next) === true) return
  focused.value = undefined
}

function togglePin(index: number): void {
  pinned.value = pinned.value === index ? undefined : index
  focusIndex.value = index
}

function moveFocus(index: number): void {
  hovered.value = undefined
  focusIndex.value = index
  focused.value = index
  const items = columnsElement.value?.querySelectorAll?.(".trend-column")
  ;(items?.[index] as HTMLButtonElement | undefined)?.focus()
}

function onKey(event: KeyboardEvent, index: number): void {
  if (event.isComposing || event.keyCode === 229) return
  if (event.key === "Escape") {
    if (pinned.value !== undefined) {
      event.preventDefault()
      event.stopPropagation()
      pinned.value = undefined
    }
    return
  }
  const last = props.columns.length - 1
  if (last < 0) return
  const next = event.key === "ArrowLeft" ? index - 1
    : event.key === "ArrowRight" ? index + 1
      : event.key === "Home" ? 0
        : event.key === "End" ? last
          : undefined
  if (next === undefined) return
  event.preventDefault()
  if (next < 0 || next > last) return
  moveFocus(next)
}
</script>

<template>
  <div class="usage-trend">
    <div class="trend-readout">
      <p class="trend-total"><span>{{ readout.label }}</span><strong>{{ compactNumber(readout.tokens, locale) }}</strong></p>
      <ul v-if="series.length > 1" class="trend-legend">
        <li v-for="item in readout.series" :key="item.slot">
          <span class="trend-swatch" :style="{ background: `var(--series-${item.slot})` }" aria-hidden="true" />
          <span class="trend-name">{{ item.name }}</span>
          <span class="trend-value">{{ compactNumber(item.tokens, locale) }}</span>
        </li>
      </ul>
    </div>
    <UsageAxes :ticks="scale">
      <div ref="columnsElement" class="trend-columns" :data-active="activeIndex !== undefined || undefined" @mouseleave="hovered = undefined" @focusout="onColumnsFocusOut">
        <button
          v-for="(column, index) in columns"
          :key="column.start"
          type="button"
          class="trend-column"
          :data-active="activeIndex === index || undefined"
          :tabindex="tabIndex(index)"
          :aria-label="describe(column)"
          @mouseenter="hovered = index"
          @focus="onFocus(index, $event)"
          @click="togglePin(index)"
          @keydown="onKey($event, index)"
        >
          <span v-if="column.tokens > 0" class="trend-stack" :style="{ height: `${column.tokens / top * 100}%` }">
            <template v-for="item in series" :key="item.slot">
              <span v-if="column.slots.get(item.slot)" class="trend-segment" :style="{ flexGrow: column.slots.get(item.slot), background: `var(--series-${item.slot})` }" />
            </template>
          </span>
        </button>
      </div>
      <template #dates>
        <span v-for="(column, index) in columns" :key="column.start" class="trend-date">{{ axisLabel(column, index) }}</span>
      </template>
    </UsageAxes>
    <table class="sr-only">
      <tbody>
        <tr v-for="column in columns" :key="column.start">
          <th scope="row">{{ describe(column) }}</th>
          <td>{{ column.tokens }} tokens</td>
        </tr>
      </tbody>
    </table>
  </div>
</template>

<style scoped>
.usage-trend { display: grid; gap: var(--space-3); }
.trend-readout { display: grid; gap: var(--space-2); min-height: calc(2 * 1.45em + var(--space-2)); font-size: var(--text-sm); line-height: var(--leading-snug); }
.trend-total { display: flex; align-items: baseline; gap: var(--space-2); margin: 0; color: var(--muted-foreground); }
.trend-total > strong { color: var(--foreground); font-size: var(--text-md); font-weight: var(--weight-semibold); font-variant-numeric: tabular-nums; }
.trend-legend { display: flex; flex-wrap: wrap; gap: var(--space-1) var(--space-4); margin: 0; padding: 0; list-style: none; }
.trend-legend > li { display: flex; min-width: 0; align-items: center; gap: 6px; }
.trend-swatch { width: 10px; height: 10px; flex: none; border-radius: 2px; }
.trend-name { color: var(--muted-foreground); white-space: nowrap; }
.trend-value { font-variant-numeric: tabular-nums; }
.trend-columns { position: absolute; inset: 0; display: flex; }
.trend-column { display: flex; min-width: 0; min-height: 0; flex: 1; align-items: flex-end; justify-content: center; padding: 0; border: 0; background: transparent; font: inherit; cursor: pointer; appearance: none; -webkit-appearance: none; }
.trend-column:focus-visible { outline: none; background: color-mix(in oklab, var(--primary) 6%, transparent); box-shadow: inset 0 0 0 1px color-mix(in oklab, var(--primary) 45%, transparent); border-radius: 3px; }
.trend-stack { display: flex; width: min(24px, calc(100% - 2px)); flex-direction: column-reverse; overflow: hidden; border-radius: 4px 4px 0 0; transition: opacity var(--duration-hover) ease; }
.trend-segment { min-height: 0; flex-basis: 0; box-sizing: border-box; }
.trend-segment + .trend-segment { border-bottom: 2px solid var(--card); }
.trend-columns[data-active] > .trend-column:not([data-active]) > .trend-stack { opacity: .5; }
.trend-date { display: flex; min-width: 0; flex: 1; justify-content: center; white-space: nowrap; }
.trend-date:first-child { justify-content: flex-start; }
.trend-date:last-child { justify-content: flex-end; }
</style>
