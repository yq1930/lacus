<script lang="ts">
/** What the context popover does besides show the reading: read the window again, compact the Session now, and move where it compacts. */
export type ContextActions = {
  refresh: () => Promise<void>
  /** Absent where the Session cannot compact. */
  compact?: () => Promise<void>
  /** Has the Session compact as if the model's window were `tokens`, or the model's own with `"auto"`; absent where it cannot change that. */
  setWindow?: (tokens: number | "auto") => Promise<void>
}
</script>

<script setup lang="ts">
import { computed, nextTick, onActivated, onBeforeUnmount, onDeactivated, onMounted, ref, useId } from "vue"
import { useI18n } from "vue-i18n"
import { RouterLink } from "vue-router"
import { RefreshCw } from "lucide-vue-next"
import type { ContextPartKind, ContextUsage, ModelId } from "../../../rpc/protocol"
import { clampPopoverX } from "../../../components/popover-clamp"
import UiSelect, { type UiSelectOption } from "../../../components/UiSelect.vue"
import { useModelsStore } from "../../../stores/models"
import { formatTokens } from "./usage-format"

/**
 * The composer's context dial and, opened from it as Claude Code's, what fills the window: the share
 * used, a bar and list of its parts (`session.context.usage` `parts`), the autocompact buffer and free
 * space, and what is left before auto-compaction with a button that compacts now; below it, as Claude Code's, the
 * auto-compact threshold: the window the Session compacts against, the model's or a smaller one.
 */
const props = defineProps<{
  /** The Session's current model, whose long-context pricing threshold is guarded. */
  model?: ModelId
  usage: ContextUsage
  /** A run is under way: its end reads the window again, and the Session cannot compact until then. */
  running: boolean
  actions?: ContextActions
  /** The un-sent composer draft's estimated tokens, previewed as a striped delta on the bar. */
  draftTokens?: number
  /** The service tier in use; undefined is the model's default. */
  serviceTier?: string
  /** Switches the Session's service tier (for the one-click Flex cliff shortcut). */
  onSwitchTier?: (tier: string) => Promise<void> | void
}>()
const { t } = useI18n()
const models = useModelsStore()
const details = ref<HTMLDetailsElement>()
const content = ref<HTMLElement>()
const loading = ref(false)
const compacting = ref(false)
const saving = ref(false)
const capping = ref(false)
const switchingTier = ref(false)
const error = ref("")
const windowId = useId()
const shiftX = ref(0)
const contentStyle = computed(() => shiftX.value === 0 ? undefined : { translate: `${shiftX.value}px 0` })
const onResize = () => {
  if (details.value?.open === true) shiftX.value = clampPopoverX(content.value)
}
let resizeAttached = false
const attachResize = () => {
  if (resizeAttached || typeof window === "undefined") return
  resizeAttached = true
  window.addEventListener?.("resize", onResize)
}
const detachResize = () => {
  if (!resizeAttached) return
  resizeAttached = false
  if (typeof window !== "undefined") window.removeEventListener?.("resize", onResize)
}
let epoch = 0
let alive = true
onMounted(attachResize)
onActivated(() => {
  alive = true
  attachResize()
})
onDeactivated(() => {
  ++epoch
  detachResize()
  shiftX.value = 0
  loading.value = false
  compacting.value = false
  saving.value = false
  capping.value = false
  switchingTier.value = false
  error.value = ""
  if (details.value) details.value.open = false
})
onBeforeUnmount(() => {
  alive = false
  ++epoch
  detachResize()
})

/** Windows offered below the model's, largest first; each still leaves `MIN_ROOM` to fill once a reply's allowance is set aside. */
const WINDOWS = [800_000, 512_000, 400_000, 256_000, 200_000, 160_000, 128_000, 100_000, 64_000]
const MIN_ROOM = 32_000

/** The chart series in their fixed order, the conversation in the lake blue; the list beside the bar names every part. */
const COLORS: Record<ContextPartKind, string> = {
  messages: "var(--series-1)",
  tools: "var(--series-2)",
  mcpTools: "var(--series-3)",
  skills: "var(--series-4)",
  instructions: "var(--series-5)",
  systemPrompt: "var(--series-7)",
  state: "var(--series-0)",
}
const size = computed(() => props.usage.contextWindow)
const used = computed(() => props.usage.estimatedInputTokens)
const longContextThreshold = computed(() => props.model === undefined ? undefined : models.infoOf(props.model)?.longContextThreshold)
const thresholdTick = computed(() => props.usage.thresholdTokens > 0 && props.usage.thresholdTokens < size.value ? props.usage.thresholdTokens : undefined)
const longContextTick = computed(() => {
  const threshold = longContextThreshold.value
  return threshold !== undefined && threshold > 0 && threshold < size.value ? threshold : undefined
})
/** Warns as the context approaches the long-context pricing cliff. */
const crossingLongContext = computed(() => longContextTick.value !== undefined && used.value >= longContextTick.value * 0.8)
const modelSupportsFlex = computed(() => props.model !== undefined && models.infoOf(props.model)?.serviceTiers?.includes("flex") === true)
const canSwitchToFlex = computed(() => modelSupportsFlex.value && props.serviceTier !== "flex" && props.onSwitchTier !== undefined)
const cliffThresholdLabel = computed(() => longContextTick.value === undefined ? "" : formatTokens(longContextTick.value))
const canCapBelowCliff = computed(() => {
  const threshold = longContextTick.value
  if (threshold === undefined || props.actions?.setWindow === undefined) return false
  const current = props.usage.autoCompactWindow
  return current === undefined || current > threshold
})
const draftTokens = computed(() => Math.max(0, props.draftTokens ?? 0))
const projected = computed(() => used.value + draftTokens.value)
const ratio = computed(() => size.value <= 0 ? 0 : Math.min(1, Math.max(0, used.value / size.value)))
const percentText = computed(() => `${Math.round(ratio.value * 100)}%`)
const reserve = computed(() => Math.max(0, size.value - props.usage.thresholdTokens))
const free = computed(() => Math.max(0, props.usage.thresholdTokens - used.value))
/** An actionable settings shortcut for context parts that eat a large share of the window. */
function partAction(part: { kind: ContextPartKind; tokens: number }): { to: string; label: string } | undefined {
  if (size.value <= 0) return undefined
  const share = part.tokens / size.value
  if (part.kind === "mcpTools" && share >= 0.10) return { to: "/settings/mcp", label: t("context.manageMcp") }
  if (part.kind === "skills" && share >= 0.05) return { to: "/settings/skills", label: t("context.manageSkills") }
  return undefined
}
const parts = computed(() => [...props.usage.parts].sort((left, right) => right.tokens - left.tokens).map((part) => ({ ...part, action: partAction(part) })))
/** The model's window first, then the smaller ones; a window set elsewhere stays listed so the choice shows it. */
const windowChoices = computed(() => {
  const current = props.usage.autoCompactWindow
  const offered = WINDOWS.filter((tokens) => tokens < size.value && tokens - props.usage.outputTokens >= MIN_ROOM)
  if (current !== undefined && !offered.includes(current)) offered.push(current)
  return offered.sort((left, right) => right - left)
})
const windowValue = computed(() => props.usage.autoCompactWindow === undefined ? "auto" : String(props.usage.autoCompactWindow))
const windowOptions = computed<UiSelectOption[]>(() => [
  { value: "auto", label: t("context.windowModel", { size: formatTokens(size.value) }) },
  ...windowChoices.value.map((tokens) => ({ value: String(tokens), label: formatTokens(tokens) })),
])
/** Within a tenth of where auto-compaction starts. */
const near = computed(() => props.usage.thresholdTokens > 0 && used.value >= props.usage.thresholdTokens * 0.9)
const hasThreshold = computed(() => props.usage.thresholdTokens > 0)
const projectedOver = computed(() => hasThreshold.value && projected.value >= props.usage.thresholdTokens)
const projectedNear = computed(() => hasThreshold.value && projected.value >= props.usage.thresholdTokens * 0.9)
const compactFirst = computed(() => draftTokens.value > 0 && projectedNear.value && props.actions?.compact !== undefined)
const deltaStyle = computed(() => {
  return {
    width: shareWidth(draftTokens.value),
    background: projectedOver.value
      ? "repeating-linear-gradient(-45deg, color-mix(in oklab, var(--warning) 45%, transparent) 0 3px, transparent 3px 6px)"
      : "repeating-linear-gradient(-45deg, color-mix(in oklab, var(--primary) 45%, transparent) 0 3px, transparent 3px 6px)",
  }
})
const footerText = computed(() => {
  if (draftTokens.value > 0 && hasThreshold.value) {
    const headroom = Math.max(0, props.usage.thresholdTokens - projected.value)
    return t("context.untilCompactProjected", { tokens: formatTokens(headroom) })
  }
  return near.value ? t("context.compactSoon") : t("context.untilCompact", { tokens: formatTokens(free.value) })
})
/** A dial filling with the window, a wedge in a thin circle so it never reads as a spinner; its numbers in the tooltip. */
const label = computed(() => {
  const numbers = { used: formatTokens(used.value), size: formatTokens(size.value), percent: Math.round(ratio.value * 100) }
  return props.usage.thresholdTokens > 0
    ? t("composer.contextDetailsCompact", { ...numbers, threshold: formatTokens(props.usage.thresholdTokens) })
    : t("composer.contextDetails", numbers)
})

function share(tokens: number): string {
  if (size.value <= 0) return ""
  const percent = tokens / size.value * 100
  if (percent > 0 && percent < 0.1) return "<0.1%"
  return `${percent.toFixed(1)}%`
}

function shareWidth(tokens: number): string {
  return `${size.value <= 0 ? 0 : Math.min(100, Math.max(0, tokens / size.value * 100))}%`
}

function message(cause: unknown): string {
  return cause instanceof Error && cause.message ? cause.message : String(cause)
}

function close(): void {
  shiftX.value = 0
  if (details.value) details.value.open = false
}

async function refresh(): Promise<void> {
  const actions = props.actions
  if (actions === undefined || loading.value) return
  const req = epoch
  loading.value = true
  try {
    await actions.refresh()
    if (!alive || req !== epoch) return
    error.value = ""
  } catch (cause) {
    if (!alive || req !== epoch) return
    error.value = message(cause)
  } finally {
    if (alive && req === epoch) loading.value = false
  }
}

async function compact(): Promise<void> {
  const run = props.actions?.compact
  if (run === undefined || compacting.value || props.running) return
  const req = epoch
  compacting.value = true
  try {
    await run()
  } finally {
    if (alive && req === epoch) compacting.value = false
  }
}

/** Moves the threshold; the select shows the Session's window again once the reading that follows arrives, or at once on failure. */
async function chooseWindow(value: string): Promise<void> {
  const run = props.actions?.setWindow
  if (run !== undefined && !saving.value && value !== windowValue.value) {
    const req = epoch
    saving.value = true
    error.value = ""
    try {
      await run(value === "auto" ? "auto" : Number(value))
    } catch (cause) {
      if (!alive || req !== epoch) return
      error.value = t("context.windowFailed", { message: message(cause) })
    } finally {
      if (alive && req === epoch) saving.value = false
    }
  }
}

/** Caps the auto-compact window at the long-context threshold so the session compacts before the price cliff. */
async function capBelowCliff(): Promise<void> {
  const threshold = longContextTick.value
  const run = props.actions?.setWindow
  if (threshold === undefined || run === undefined || capping.value || saving.value) return
  const req = epoch
  capping.value = true
  error.value = ""
  try {
    await run(threshold)
  } catch (cause) {
    if (!alive || req !== epoch) return
    error.value = t("context.windowFailed", { message: message(cause) })
  } finally {
    if (alive && req === epoch) capping.value = false
  }
}

/** Switches the Session to the model's Flex tier, which halves this model's input cost. */
async function switchToFlex(): Promise<void> {
  const run = props.onSwitchTier
  if (!canSwitchToFlex.value || run === undefined || switchingTier.value) return
  const req = epoch
  switchingTier.value = true
  error.value = ""
  try {
    await run("flex")
  } catch (cause) {
    if (!alive || req !== epoch) return
    error.value = t("context.tierFailed", { message: message(cause) })
  } finally {
    if (alive && req === epoch) switchingTier.value = false
  }
}

/** Opening reads the window again; during a run the reading waits for its end. */
async function onToggle(): Promise<void> {
  if (details.value?.open !== true) {
    shiftX.value = 0
    return
  }
  error.value = ""
  if (!props.running) void refresh()
  await nextTick()
  if (details.value?.open === true) shiftX.value = clampPopoverX(content.value)
}

/** Opens the popover from `/context`, as the dial does, with focus on the dial so Escape closes it. */
function open(): void {
  if (!details.value) return
  details.value.open = true
  details.value.querySelector("summary")?.focus()
}
defineExpose({ open })

/** Escape closes the popover and leaves focus on the dial, so a second Escape is the pane's. */
function dismiss(event: KeyboardEvent): void {
  if (details.value?.open !== true) return
  if (event.isComposing || event.keyCode === 229) return
  event.preventDefault()
  event.stopPropagation()
  shiftX.value = 0
  details.value.open = false
  details.value.querySelector("summary")?.focus()
}
</script>

<template>
  <details ref="details" class="composer-popover context-menu" @toggle="onToggle" @keydown.esc="dismiss">
    <summary class="ui-icon-button context-dial" data-variant="ghost" data-size="sm" :data-near="near ? '' : undefined" aria-haspopup="dialog" :aria-label="label" v-tooltip="label">
      <svg viewBox="0 0 16 16" aria-hidden="true"><circle cx="8" cy="8" r="7" class="context-track" /><circle v-if="ratio > 0" cx="8" cy="8" r="2.75" class="context-fill" :stroke-dasharray="`${ratio * 17.28} 17.28`" transform="rotate(-90 8 8)" /></svg>
      <span class="context-dial-percent" aria-hidden="true">{{ percentText }}</span>
    </summary>
    <div ref="content" class="composer-popover-content is-end ui-popover context-popover" :style="contentStyle" data-width="lg" role="dialog" :aria-label="t('context.title')">
      <header class="context-heading">
        <h3>{{ t("context.title") }}</h3>
        <button v-if="actions" type="button" class="ui-icon-button" data-variant="ghost" data-size="xs" :aria-busy="loading" :aria-label="t('context.refresh')" v-tooltip="t('context.refresh')" @click="refresh"><RefreshCw :class="{ 'is-spinning': loading }" aria-hidden="true" /></button>
      </header>
      <p class="context-total"><strong>{{ t("context.used", { percent: share(used) }) }}</strong><span>{{ formatTokens(used) }} / {{ formatTokens(size) }}</span></p>
      <div class="context-bar" role="img" :aria-label="t('context.used', { percent: share(used) })">
        <span v-for="part in parts" :key="part.kind" :style="{ width: shareWidth(part.tokens), background: COLORS[part.kind] }" />
        <span v-if="parts.length === 0" :style="{ width: shareWidth(used), background: COLORS.messages }" />
        <span v-if="draftTokens > 0" class="context-draft-delta" :style="deltaStyle" aria-hidden="true" />
        <span v-if="thresholdTick !== undefined" class="context-tick" data-kind="compact" :style="{ left: shareWidth(thresholdTick) }" aria-hidden="true" />
        <span v-if="longContextTick !== undefined" class="context-tick" data-kind="long" :style="{ left: shareWidth(longContextTick) }" aria-hidden="true" />
      </div>
      <div v-if="crossingLongContext" class="context-cliff" role="status">
        <p>{{ t("context.longContextPrice", { threshold: cliffThresholdLabel }) }}</p>
        <button v-if="canSwitchToFlex" type="button" class="ui-button" data-variant="secondary" data-size="xs" :disabled="switchingTier" :aria-busy="switchingTier" @click="switchToFlex">{{ t("composer.serviceTierFlex") }}</button>
        <button v-if="canCapBelowCliff" type="button" class="ui-button" data-variant="secondary" data-size="xs" :disabled="capping || saving" :aria-busy="capping" @click="capBelowCliff">{{ t("context.capBelowCliff", { threshold: cliffThresholdLabel }) }}</button>
        <button v-else-if="actions?.compact" type="button" class="ui-button" data-variant="secondary" data-size="xs" :disabled="running || compacting" :aria-busy="compacting" @click="compact">{{ t(compacting ? "context.compacting" : "context.compact") }}</button>
      </div>
      <ul class="context-parts" :aria-label="t('context.title')">
        <li v-for="part in parts" :key="part.kind">
          <i :style="{ background: COLORS[part.kind] }" aria-hidden="true" />
          <span class="context-part-label">
            <span class="context-part-name">{{ t(`context.part.${part.kind}`) }}</span>
            <RouterLink v-if="part.action" class="context-part-action" :to="part.action.to" @click="close">{{ part.action.label }}</RouterLink>
          </span>
          <small>{{ formatTokens(part.tokens) }}</small><small>{{ share(part.tokens) }}</small>
        </li>
        <li v-if="draftTokens > 0" class="context-draft-row" :data-tone="projectedOver ? 'warning' : 'primary'">
          <i aria-hidden="true" /><span>{{ t("context.currentDraft", { tokens: formatTokens(draftTokens) }) }}</span><small>+{{ formatTokens(draftTokens) }}</small><small>{{ share(draftTokens) }}</small>
        </li>
        <li class="is-quiet context-reserve"><i aria-hidden="true" /><span>{{ t("context.reserve") }}</span><small>{{ formatTokens(reserve) }}</small><small>{{ share(reserve) }}</small></li>
        <li class="is-quiet is-free"><i aria-hidden="true" /><span>{{ t("context.free") }}</span><small>{{ formatTokens(free) }}</small><small>{{ share(free) }}</small></li>
      </ul>
      <footer class="context-compact">
        <span :data-near="near || projectedNear ? '' : undefined" :data-tone="projectedOver ? 'warning' : undefined" :title="projectedOver ? t('context.projectedOverCompact') : undefined">{{ footerText }}</span>
        <button v-if="actions?.compact" type="button" class="ui-button" data-variant="secondary" data-size="sm" :data-compact-first="compactFirst ? '' : undefined" :disabled="running || compacting" :aria-busy="compacting" @click="compact">{{ t(compacting ? "context.compacting" : compactFirst ? "context.compactFirst" : "context.compact") }}</button>
      </footer>
      <template v-if="actions?.setWindow">
        <div class="context-window">
          <label :for="windowId">{{ t("context.window") }}</label>
          <UiSelect :id="windowId" :model-value="windowValue" :options="windowOptions" size="sm" placement="end" :aria-busy="saving" :aria-describedby="`${windowId}-note`" @change="chooseWindow" />
        </div>
        <p :id="`${windowId}-note`" class="context-window-note">{{ t("context.windowNote") }}</p>
      </template>
      <p v-if="error" class="context-note" role="alert">{{ error }}</p>
      <p v-else-if="running" class="context-note">{{ t("context.refreshAfterTurn") }}</p>
    </div>
  </details>
</template>

<style scoped>
.context-dial { width: auto; gap: 4px; padding: 0 6px; border-radius: var(--radius-pill); color: var(--muted-foreground); }
.context-dial svg { width: 15px; height: 15px; fill: none; }
.context-dial .context-track { stroke: var(--border-strong); stroke-width: 1; }
.context-dial .context-fill { stroke: currentColor; stroke-width: 5.5; transition: stroke-dasharray var(--duration-slow) var(--ease-out), stroke var(--duration-hover) ease; }
.context-dial[data-near] .context-fill { stroke: var(--danger); }
.context-dial-percent { font-family: var(--font-mono); font-size: var(--text-xs); font-weight: var(--weight-regular); font-variant-numeric: tabular-nums; }
.context-dial[data-near] .context-dial-percent { color: var(--danger); }
.context-popover { display: grid; max-height: min(520px, 70dvh); overflow-y: auto; padding: var(--space-3) var(--space-4) var(--space-4); }
.context-heading { display: flex; align-items: center; justify-content: space-between; gap: var(--space-2); margin-bottom: var(--space-2); }
.context-heading h3 { margin: 0; font-size: var(--text-md); font-weight: var(--weight-medium); }
.context-total { display: flex; align-items: baseline; justify-content: space-between; margin: 0 0 var(--space-2); font-size: var(--text-md); }
.context-total strong { font-weight: var(--weight-medium); }
.context-total span { color: var(--muted-foreground); font-size: var(--text-sm); font-variant-numeric: tabular-nums; }
.context-bar { display: flex; height: 4px; overflow: hidden; border-radius: var(--radius-pill); background: var(--muted); margin-bottom: var(--space-3); }
.context-bar { position: relative; }
.context-bar > span { height: 100%; flex: none; }
.context-bar > span:not(.context-tick) { transition: width var(--duration-slow) var(--ease-out); }
.context-bar > span + span { border-left: 1px solid var(--card); }
.context-bar > .context-tick { position: absolute; top: 0; bottom: 0; width: 1px; height: auto; border: 0; background: color-mix(in oklab, var(--foreground) 55%, transparent); pointer-events: none; }
.context-bar > .context-tick[data-kind="long"] { background: color-mix(in oklab, var(--warning) 85%, var(--foreground)); }
.context-draft-delta { background-repeat: repeat; }
.context-cliff { display: flex; flex-wrap: wrap; align-items: center; gap: var(--space-2); margin: 0 0 var(--space-3); padding: var(--space-2) var(--space-3); border: 1px solid color-mix(in oklab, var(--warning) 38%, var(--border)); border-radius: var(--control-sm-radius); background: color-mix(in oklab, var(--primary-soft) 55%, var(--card)); color: var(--fg-2); font-size: var(--text-xs); line-height: var(--leading-snug); }
.context-cliff > p { min-width: 0; flex: 1 1 180px; margin: 0; }
.context-cliff > .ui-button { flex: none; }
.context-parts { display: grid; gap: 6px; margin: 0; padding: 0; list-style: none; }
.context-parts li { display: grid; grid-template-columns: 10px minmax(0, 1fr) auto 3.4em; align-items: center; gap: var(--space-2); font-size: var(--text-sm); }
.context-parts i { width: 10px; height: 10px; border-radius: 2px; }
.context-parts li > span { overflow: hidden; color: var(--fg-2); text-overflow: ellipsis; white-space: nowrap; }
.context-part-label { display: inline-flex; min-width: 0; align-items: baseline; gap: var(--space-2); }
.context-part-name { min-width: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.context-part-action { flex: none; color: var(--primary-ink); font-size: var(--text-2xs); font-weight: var(--weight-medium); text-decoration: none; }
.context-part-action:hover { text-decoration: underline; text-underline-offset: 2px; }
.context-part-action:focus-visible { border-radius: var(--control-xs-radius); outline: none; box-shadow: var(--focus-ring); }
.context-parts small { color: var(--muted-foreground); font-size: var(--text-sm); font-variant-numeric: tabular-nums; text-align: right; }
.context-parts .context-draft-row i { background: repeating-linear-gradient(-45deg, color-mix(in oklab, var(--primary) 45%, transparent) 0 3px, transparent 3px 6px); }
.context-parts .context-draft-row[data-tone="warning"] i { background: repeating-linear-gradient(-45deg, color-mix(in oklab, var(--warning) 45%, transparent) 0 3px, transparent 3px 6px); }
.context-parts .context-draft-row[data-tone="warning"] > span { color: color-mix(in oklab, var(--warning) 78%, var(--foreground)); }
.context-parts .context-reserve { margin-top: var(--space-2); }
.context-parts .is-quiet i { background: var(--border-strong); }
.context-parts .is-free i { background: transparent; box-shadow: inset 0 0 0 1px var(--border-strong); }
.context-compact { display: flex; min-height: var(--control-sm); align-items: center; justify-content: space-between; gap: var(--space-2); margin-top: var(--space-3); padding-top: var(--space-3); border-top: 1px solid var(--border); color: var(--muted-foreground); font-size: var(--text-sm); }
.context-compact > span[data-near] { color: var(--danger); }
.context-compact > span[data-tone="warning"] { color: color-mix(in oklab, var(--warning) 78%, var(--foreground)); }
.context-compact > .ui-button { flex: none; }
.context-window { display: flex; align-items: center; justify-content: space-between; gap: var(--space-3); margin-top: var(--space-2); color: var(--fg-2); font-size: var(--text-sm); }
.context-window :deep(.ui-select) { width: auto; max-width: 62%; flex: none; }
.context-window-note { margin: var(--space-1) 0 0; color: var(--muted-foreground); font-size: var(--text-xs); }
.context-note { margin: var(--space-2) 0 0; color: var(--muted-foreground); font-size: var(--text-xs); }
@media (prefers-reduced-motion: reduce) {
  .context-dial .context-fill, .context-bar > span:not(.context-tick) { transition: none; }
}
</style>
