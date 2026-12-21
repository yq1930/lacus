<script setup lang="ts">
import { computed, ref, watch } from "vue"
import { useI18n } from "vue-i18n"
import { calendarDate, compactNumber, ticks, type Point } from "./stats"
import UsageAxes from "./UsageAxes.vue"

/** Tokens used each week, one column a week. */
const props = defineProps<{ weeks: Point[] }>()
const { locale } = useI18n()
const scale = computed(() => ticks(Math.max(0, ...props.weeks.map((week) => week.tokens))))
const top = computed(() => scale.value[scale.value.length - 1] || 1)
/** About six dates along the axis, the newest week always among them. */
const labelEvery = computed(() => Math.max(1, Math.ceil(props.weeks.length / 6)))
const dayFormat = computed(() => new Intl.DateTimeFormat(locale.value, { month: "numeric", day: "numeric", timeZone: "UTC" }))
const rangeFormat = computed(() => new Intl.DateTimeFormat(locale.value, { year: "numeric", month: "short", day: "numeric", timeZone: "UTC" }))
const hovered = ref<number>()
const focused = ref<number>()
const pinned = ref<number>()
const focusIndex = ref<number>()
watch(() => [props.weeks.length, props.weeks[0]?.day, props.weeks[props.weeks.length - 1]?.day], () => {
  hovered.value = undefined
  focused.value = undefined
  pinned.value = undefined
  focusIndex.value = undefined
})
const bars = ref<HTMLElement>()
const activeIndex = computed(() => {
  const index = hovered.value ?? focused.value ?? pinned.value
  return index !== undefined && index >= 0 && index < props.weeks.length ? index : undefined
})
const readout = computed(() => {
  const index = activeIndex.value ?? props.weeks.length - 1
  const week = props.weeks[index]
  if (index < 0 || week === undefined) return undefined
  return { label: rangeFormat.value.formatRange(calendarDate(week.day), calendarDate(week.day + 6)), tokens: week.tokens }
})
const tabStop = computed(() => {
  const index = focusIndex.value ?? pinned.value ?? props.weeks.length - 1
  return index >= 0 && index < props.weeks.length ? index : -1
})

function describe(week: Point): string {
  return `${compactNumber(week.tokens, locale.value)} tokens · ${rangeFormat.value.formatRange(calendarDate(week.day), calendarDate(week.day + 6))}`
}

function labelled(index: number): boolean {
  return (props.weeks.length - 1 - index) % labelEvery.value === 0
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

function onBarsFocusOut(event: FocusEvent): void {
  const next = event.relatedTarget as Node | null
  if (next !== null && bars.value?.contains?.(next) === true) return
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
  const items = bars.value?.querySelectorAll?.(".bar-column")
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
  const last = props.weeks.length - 1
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
  <div class="usage-bars">
    <div v-if="readout" class="bars-readout">
      <p class="bars-total"><span>{{ readout.label }}</span><strong>{{ compactNumber(readout.tokens, locale) }} tokens</strong></p>
    </div>
    <UsageAxes :ticks="scale">
      <div ref="bars" class="bars" :data-active="activeIndex !== undefined || undefined" @mouseleave="hovered = undefined" @focusout="onBarsFocusOut">
        <button
          v-for="(week, index) in weeks"
          :key="week.day"
          type="button"
          class="bar-column"
          :data-active="activeIndex === index || undefined"
          :tabindex="tabIndex(index)"
          :aria-label="describe(week)"
          @mouseenter="hovered = index"
          @focus="onFocus(index, $event)"
          @click="togglePin(index)"
          @keydown="onKey($event, index)"
        >
          <span v-if="week.tokens > 0" class="bar" :style="{ height: `${week.tokens / top * 100}%` }" />
        </button>
      </div>
      <template #dates>
        <span v-for="(week, index) in weeks" :key="week.day" class="bar-date">{{ labelled(index) ? dayFormat.format(calendarDate(week.day)) : "" }}</span>
      </template>
    </UsageAxes>
  </div>
</template>

<style scoped>
.usage-bars { display: grid; gap: var(--space-3); }
.bars-readout { min-height: calc(1.45em); font-size: var(--text-sm); line-height: var(--leading-snug); }
.bars-total { display: flex; align-items: baseline; gap: var(--space-2); margin: 0; color: var(--muted-foreground); }
.bars-total > strong { color: var(--foreground); font-size: var(--text-md); font-weight: var(--weight-semibold); font-variant-numeric: tabular-nums; }
.bars { position: absolute; inset: 0; display: flex; }
.bar-column { display: flex; min-width: 0; min-height: 0; flex: 1; align-items: flex-end; justify-content: center; padding: 0; border: 0; background: transparent; font: inherit; cursor: pointer; appearance: none; -webkit-appearance: none; }
.bar-column:focus-visible { outline: none; background: color-mix(in oklab, var(--primary) 6%, transparent); border-radius: 3px 3px 0 0; }
.bar { width: min(24px, calc(100% - 2px)); border-radius: 4px 4px 0 0; background: var(--primary); transition: opacity var(--duration-hover) ease; }
.bars[data-active] > .bar-column:not([data-active]) > .bar { opacity: .45; }
.bar-column[data-active] > .bar { opacity: 1; }
.bar-date { display: flex; min-width: 0; flex: 1; justify-content: center; white-space: nowrap; }
.bar-date:first-child { justify-content: flex-start; }
.bar-date:last-child { justify-content: flex-end; }
</style>
