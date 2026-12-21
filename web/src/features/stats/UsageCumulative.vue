<script setup lang="ts">
import { computed, ref, watch } from "vue"
import { useI18n } from "vue-i18n"
import { calendarDate, compactNumber, ticks, type Point } from "./stats"
import UsageAxes from "./UsageAxes.vue"

/** The running token total at the end of each day. */
const props = defineProps<{ points: Point[] }>()
const { locale } = useI18n()
const scale = computed(() => ticks(props.points[props.points.length - 1]?.tokens ?? 0))
const top = computed(() => scale.value[scale.value.length - 1] || 1)
/** Each day takes an equal slot of the width, its point at the slot's middle, under its hover column. */
const slots = computed(() => Math.max(1, props.points.length))
const line = computed(() => props.points.map((point, index) => `${index === 0 ? "M" : "L"}${index + 0.5} ${100 - point.tokens / top.value * 100}`).join(" "))
const area = computed(() => props.points.length === 0 ? "" : `${line.value} L${slots.value - 0.5} 100 L0.5 100 Z`)
/** Five dates along the axis: the first, the last, and three between. */
const dates = computed(() => {
  const last = props.points.length - 1
  return [...new Set([0, 0.25, 0.5, 0.75, 1].map((share) => Math.round(share * last)))]
    .flatMap((index) => {
      const point = props.points[index]
      return point === undefined ? [] : [{ index, day: point.day }]
    })
})
const dayFormat = computed(() => new Intl.DateTimeFormat(locale.value, { month: "numeric", day: "numeric", timeZone: "UTC" }))
const dateFormat = computed(() => new Intl.DateTimeFormat(locale.value, { year: "numeric", month: "short", day: "numeric", timeZone: "UTC" }))
const hovered = ref<number>()
const focused = ref<number>()
const pinned = ref<number>()
const focusIndex = ref<number>()
watch(() => [props.points.length, props.points[0]?.day, props.points[props.points.length - 1]?.day], () => {
  hovered.value = undefined
  focused.value = undefined
  pinned.value = undefined
  focusIndex.value = undefined
})
const hits = ref<HTMLElement>()
const activeIndex = computed(() => {
  const index = hovered.value ?? focused.value ?? pinned.value
  return index !== undefined && index >= 0 && index < props.points.length ? index : undefined
})
const readout = computed(() => {
  const point = activeIndex.value === undefined ? props.points[props.points.length - 1] : props.points[activeIndex.value]
  return point === undefined
    ? undefined
    : { label: dateFormat.value.format(calendarDate(point.day)), tokens: point.tokens }
})
const tabStop = computed(() => {
  const index = focusIndex.value ?? pinned.value ?? props.points.length - 1
  return index >= 0 && index < props.points.length ? index : -1
})

function describe(point: Point): string {
  return `${compactNumber(point.tokens, locale.value)} tokens · ${dateFormat.value.format(calendarDate(point.day))}`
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

function onHitsFocusOut(event: FocusEvent): void {
  const next = event.relatedTarget as Node | null
  if (next !== null && hits.value?.contains?.(next) === true) return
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
  const items = hits.value?.querySelectorAll?.(".hit")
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
  const last = props.points.length - 1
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
  <div class="usage-cumulative">
    <div v-if="readout" class="cumulative-readout">
      <p class="cumulative-total"><span>{{ readout.label }}</span><strong>{{ compactNumber(readout.tokens, locale) }} tokens</strong></p>
    </div>
    <UsageAxes :ticks="scale">
      <svg v-if="points.length > 0" class="lines" :viewBox="`0 0 ${slots} 100`" preserveAspectRatio="none">
        <path class="area" :d="area" />
        <path class="line" :d="line" />
      </svg>
      <div ref="hits" class="hits" @mouseleave="hovered = undefined" @focusout="onHitsFocusOut">
        <button
          v-for="(point, index) in points"
          :key="point.day"
          type="button"
          class="hit"
          :data-active="activeIndex === index || undefined"
          :tabindex="tabIndex(index)"
          :aria-label="describe(point)"
          @mouseenter="hovered = index"
          @focus="onFocus(index, $event)"
          @click="togglePin(index)"
          @keydown="onKey($event, index)"
        >
          <span class="dot" :style="{ bottom: `${point.tokens / top * 100}%` }" />
        </button>
      </div>
      <template #dates>
        <span v-for="date in dates" :key="date.day" class="date" :style="{ left: `${(date.index + 0.5) / slots * 100}%` }">{{ dayFormat.format(calendarDate(date.day)) }}</span>
      </template>
    </UsageAxes>
  </div>
</template>

<style scoped>
.usage-cumulative { display: grid; gap: var(--space-3); }
.cumulative-readout { min-height: calc(1.45em); font-size: var(--text-sm); line-height: var(--leading-snug); }
.cumulative-total { display: flex; align-items: baseline; gap: var(--space-2); margin: 0; color: var(--muted-foreground); }
.cumulative-total > strong { color: var(--foreground); font-size: var(--text-md); font-weight: var(--weight-semibold); font-variant-numeric: tabular-nums; }
.lines { position: absolute; inset: 0; width: 100%; height: 100%; overflow: visible; }
.area { fill: var(--primary); fill-opacity: .1; }
.line { fill: none; stroke: var(--primary); stroke-width: 2; stroke-linecap: round; stroke-linejoin: round; vector-effect: non-scaling-stroke; }
.hits { position: absolute; inset: 0; display: flex; }
.hit { position: relative; min-width: 0; min-height: 0; flex: 1; padding: 0; border: 0; background: transparent; font: inherit; cursor: pointer; appearance: none; -webkit-appearance: none; }
.hit:focus-visible { outline: none; }
.hit[data-active]::before { position: absolute; top: 0; bottom: 0; left: 50%; z-index: 1; width: 1px; background: var(--border-strong); content: ""; }
.dot { position: absolute; left: 50%; z-index: 2; display: none; width: 10px; height: 10px; border: 2px solid var(--card); border-radius: 50%; background: var(--primary); transform: translate(-50%, 50%); }
.hit[data-active] > .dot { display: block; }
.date { position: absolute; top: 6px; transform: translateX(-50%); white-space: nowrap; }
.date:first-child { transform: none; }
.date:last-child { transform: translateX(-100%); }
</style>
