<script setup lang="ts">
import { computed, ref, watch } from "vue"
import { useI18n } from "vue-i18n"
import type { UsageDay } from "../../rpc/protocol"
import { CALENDAR_WEEKS, calendar, calendarDate, compactNumber, type CalendarCell } from "./stats"

/** A year of daily token use as a contribution calendar: one column a week, darker for more. */
const props = defineProps<{ days: UsageDay[]; today: string; weekStart: number }>()
const { t, locale } = useI18n()
const weeks = computed(() => calendar(props.days, props.today, props.weekStart))
const cellsByDay = computed(() => {
  const map = new Map<number, CalendarCell>()
  for (const week of weeks.value) for (const cell of week) if (cell) map.set(cell.day, cell)
  return map
})
const days = computed(() => [...cellsByDay.value.keys()])
/** The first day of 1970 that falls on each weekday, Sunday first. */
const WEEKDAY_EPOCH = [3, 4, 5, 6, 0, 1, 2]
const weekdays = computed(() => {
  const format = new Intl.DateTimeFormat(locale.value, { weekday: "short", timeZone: "UTC" })
  return Array.from({ length: 7 }, (_, row) => {
    const weekday = (props.weekStart + row) % 7
    return weekday % 2 === 1 && weekday < 6 ? format.format(calendarDate(WEEKDAY_EPOCH[weekday] ?? 0)) : ""
  })
})
/** A month is named over the first week that starts in it, unless the next name would crowd it. */
const months = computed(() => {
  const format = new Intl.DateTimeFormat(locale.value, { month: "short", timeZone: "UTC" })
  const labels: { week: number; text: string }[] = []
  let previous = -1
  weeks.value.forEach((week, index) => {
    const first = week[0]
    if (first === undefined) return
    const month = calendarDate(first.day).getUTCMonth()
    if (month !== previous) labels.push({ week: index, text: format.format(calendarDate(first.day)) })
    previous = month
  })
  return labels.filter((label, index) => index === labels.length - 1
    ? CALENDAR_WEEKS - label.week >= 2
    : (labels[index + 1]?.week ?? CALENDAR_WEEKS) - label.week >= 3)
})
const dateFormat = computed(() => new Intl.DateTimeFormat(locale.value, { year: "numeric", month: "short", day: "numeric", timeZone: "UTC" }))
const hovered = ref<number>()
const focused = ref<number>()
const locked = ref<number>()
const focusDay = ref<number>()
watch(cellsByDay, (cells) => {
  if (hovered.value !== undefined && !cells.has(hovered.value)) hovered.value = undefined
  if (focused.value !== undefined && !cells.has(focused.value)) focused.value = undefined
  if (locked.value !== undefined && !cells.has(locked.value)) locked.value = undefined
  if (focusDay.value !== undefined && !cells.has(focusDay.value)) focusDay.value = undefined
})
const cellsElement = ref<HTMLElement>()
const activeDay = computed(() => hovered.value ?? focused.value ?? locked.value)
const readout = computed(() => {
  const day = activeDay.value
  const cell = day === undefined ? undefined : cellsByDay.value.get(day)
  if (cell === undefined) return undefined
  return { date: dateFormat.value.format(calendarDate(cell.day)), tokens: compactNumber(cell.tokens, locale.value) }
})
const tabStop = computed(() => focusDay.value ?? locked.value ?? days.value[days.value.length - 1])

function describe(day: number, tokens: number): string {
  return `${compactNumber(tokens, locale.value)} tokens · ${dateFormat.value.format(calendarDate(day))}`
}

function tabIndex(day: number): number {
  return day === tabStop.value ? 0 : -1
}

function keyboardFocus(target: EventTarget | null): boolean {
  const element = target as HTMLElement | null
  return element === null || typeof element.matches !== "function" || element.matches(":focus-visible")
}

function onCellFocus(day: number, event: FocusEvent): void {
  focusDay.value = day
  focused.value = keyboardFocus(event.currentTarget) ? day : undefined
}

function onCellsFocusOut(event: FocusEvent): void {
  const next = event.relatedTarget as Node | null
  if (next !== null && cellsElement.value?.contains?.(next) === true) return
  focused.value = undefined
}

function toggleLock(day: number): void {
  locked.value = locked.value === day ? undefined : day
  focusDay.value = day
}

function moveFocus(day: number): void {
  hovered.value = undefined
  focusDay.value = day
  focused.value = day
  const target = cellsElement.value?.querySelector?.(`[data-day="${day}"]`) as HTMLElement | null | undefined
  target?.focus()
}

function onCellKey(event: KeyboardEvent, day: number): void {
  if (event.isComposing || event.keyCode === 229) return
  if (event.key === "Escape") {
    if (locked.value !== undefined) {
      event.preventDefault()
      event.stopPropagation()
      locked.value = undefined
    }
    return
  }
  const first = days.value[0]
  const last = days.value[days.value.length - 1]
  if (first === undefined || last === undefined) return
  const next = event.key === "ArrowLeft" ? day - 7
    : event.key === "ArrowRight" ? day + 7
      : event.key === "ArrowUp" ? day - 1
        : event.key === "ArrowDown" ? day + 1
          : event.key === "Home" ? first
            : event.key === "End" ? last
              : undefined
  if (next === undefined) return
  event.preventDefault()
  if (next < first || next > last) return
  moveFocus(next)
}
</script>

<template>
  <div class="usage-calendar">
    <div class="calendar-months" :style="{ gridTemplateColumns: `repeat(${CALENDAR_WEEKS}, minmax(0, 1fr))` }">
      <span v-for="label in months" :key="label.week" :data-align="CALENDAR_WEEKS - label.week < 3 ? 'end' : undefined" :style="{ gridColumn: `${label.week + 1} / span ${Math.min(3, CALENDAR_WEEKS - label.week)}` }">{{ label.text }}</span>
    </div>
    <div class="calendar-weekdays">
      <span v-for="(label, row) in weekdays" :key="row">{{ label }}</span>
    </div>
    <div ref="cellsElement" class="calendar-cells" :style="{ gridTemplateColumns: `repeat(${CALENDAR_WEEKS}, minmax(0, 1fr))` }" @mouseleave="hovered = undefined" @focusout="onCellsFocusOut">
      <template v-for="(week, column) in weeks" :key="column">
        <template v-for="(cell, row) in week" :key="row">
          <button
            v-if="cell"
            type="button"
            class="calendar-cell"
            :data-level="cell.level"
            :data-day="cell.day"
            :data-selected="locked === cell.day ? 'true' : undefined"
            :tabindex="tabIndex(cell.day)"
            :aria-label="describe(cell.day, cell.tokens)"
            @mouseenter="hovered = cell.day"
            @focus="onCellFocus(cell.day, $event)"
            @click="toggleLock(cell.day)"
            @keydown="onCellKey($event, cell.day)"
          ></button>
          <span v-else class="calendar-cell" data-future aria-hidden="true" />
        </template>
      </template>
    </div>
    <div class="calendar-footer">
      <p class="calendar-readout">
        <template v-if="readout">
          <span>{{ readout.date }}</span><span aria-hidden="true"> · </span><strong>{{ readout.tokens }} tokens</strong>
        </template>
        <span v-else class="calendar-hint">{{ t("stats.calendarHint") }}</span>
      </p>
      <div class="calendar-legend">
        <span>{{ t("stats.less") }}</span>
        <span v-for="level in 5" :key="level" class="calendar-cell" :data-level="level - 1" />
        <span>{{ t("stats.more") }}</span>
      </div>
    </div>
  </div>
</template>

<style scoped>
.usage-calendar {
  /* The icon's water by depth, shallow to deep: a lighter bright lake (clears 2:1 on the card), bright lake, deep lake, deep blue. */
  --heat-0: #e1ebf0; --heat-1: #60bff4; --heat-2: #0e93e9; --heat-3: #0668bf; --heat-4: #093768;
  display: grid; min-width: 600px; grid-template-columns: auto minmax(0, 1fr); gap: 4px var(--space-2); padding: 4px 8px 2px 2px; color: var(--muted-foreground); font-size: var(--text-xs);
}
/* In the dark the busiest days rise to the surface: deep water up to the shallow water's light. */
:global(.dark .usage-calendar) { --heat-0: #1f2b3b; --heat-1: #094f92; --heat-2: #0668bf; --heat-3: #0e93e9; --heat-4: #88dcf9; }
.calendar-months { display: grid; grid-column: 2; line-height: 1; }
.calendar-months > span { white-space: nowrap; }
.calendar-months > span[data-align="end"] { justify-self: end; }
.calendar-weekdays { display: grid; grid-template-rows: repeat(7, minmax(0, 1fr)); row-gap: 3px; line-height: 1; }
.calendar-weekdays > span { display: flex; align-items: center; }
.calendar-cells { display: grid; grid-template-rows: repeat(7, auto); grid-auto-flow: column; gap: 3px; }
.calendar-cell { position: relative; display: block; width: 100%; min-width: 0; min-height: 0; aspect-ratio: 1; padding: 0; border: 0; border-radius: 2px; background: var(--heat-0); appearance: none; -webkit-appearance: none; }
.calendar-cells > button.calendar-cell { cursor: pointer; }
.calendar-cell[data-level="1"] { background: var(--heat-1); }
.calendar-cell[data-level="2"] { background: var(--heat-2); }
.calendar-cell[data-level="3"] { background: var(--heat-3); }
.calendar-cell[data-level="4"] { background: var(--heat-4); }
.calendar-cells > .calendar-cell:not([data-future]):hover { z-index: 1; box-shadow: 0 0 0 1.5px var(--card), 0 0 0 3px var(--foreground); }
.calendar-cells > .calendar-cell[data-selected="true"]:not([data-future]),
.calendar-cells > .calendar-cell:focus-visible:not([data-future]) { z-index: 2; outline: none; box-shadow: 0 0 0 1.5px var(--card), 0 0 0 3px var(--primary); }
.calendar-cell[data-future] { visibility: hidden; }
.calendar-footer { display: flex; flex-wrap: wrap; grid-column: 2; min-width: 0; align-items: center; justify-content: space-between; gap: var(--space-2) var(--space-4); margin-top: var(--space-2); min-height: 20px; }
.calendar-readout { min-width: 0; margin: 0; overflow: hidden; color: var(--fg-2); font-size: var(--text-xs); line-height: var(--leading-snug); text-overflow: ellipsis; white-space: nowrap; }
.calendar-readout > strong { color: var(--foreground); font-weight: var(--weight-medium); font-variant-numeric: tabular-nums; }
.calendar-hint { color: var(--muted-foreground); }
.calendar-legend { display: flex; align-items: center; justify-content: flex-end; gap: 3px; }
.calendar-legend > .calendar-cell { width: 10px; flex: none; }
.calendar-legend > span:first-child { margin-right: 2px; }
.calendar-legend > span:last-child { margin-left: 2px; }
</style>
