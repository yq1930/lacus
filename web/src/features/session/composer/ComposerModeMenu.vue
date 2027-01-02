<script lang="ts">
import type { PermissionPreset } from "../../../rpc/protocol"

/** How the line works: a permission preset, or plan mode over one. */
export type WorkMode = PermissionPreset | "plan"

/** The modes the composer's Shift+Tab steps through, in menu order; Full access is chosen in the menu only. */
export const CYCLE_MODES: readonly WorkMode[] = ["auto", "workspace-write", "plan"]
</script>

<script setup lang="ts">
import { computed, nextTick, onActivated, onBeforeUnmount, onDeactivated, onMounted, ref, watch, type Component } from "vue"
import { RouterLink } from "vue-router"
import { useI18n } from "vue-i18n"
import { Check, ChevronDown, Eye, Hand, ListChecks, PencilLine, ShieldCheck, Zap } from "lucide-vue-next"
import ConfirmDialog from "../../../components/ConfirmDialog.vue"
import { recentlyComposing } from "../../../components/dialog-ime"
import { moveInMenu } from "../../../components/menu-keys"
import { clampPopoverX } from "../../../components/popover-clamp"
import { withKeys } from "../../../app/shortcuts"
import type { PermissionPolicy } from "../../../rpc/protocol"

const props = defineProps<{
  /** The modes offered, in menu order. */
  modes: WorkMode[]
  current: WorkMode | undefined
  /** The Session policy, for its tool lists; absent before a Session exists. */
  policy?: PermissionPolicy
  disabled: boolean
}>()
const emit = defineEmits<{ select: [mode: WorkMode] }>()
const { t } = useI18n()
const details = ref<HTMLDetailsElement>()
const content = ref<HTMLDivElement>()
const confirm = ref<InstanceType<typeof ConfirmDialog>>()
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
let active = true
let unmounted = false
let chooseSeq = 0
let toggleSeq = 0
onMounted(() => {
  active = true
  attachResize()
})
onActivated(() => {
  active = true
  attachResize()
})
onDeactivated(() => {
  active = false
  ++chooseSeq
  ++toggleSeq
  detachResize()
  clearPulse()
  shiftX.value = 0
  if (details.value) details.value.open = false
})
onBeforeUnmount(() => {
  active = false
  unmounted = true
  ++chooseSeq
  ++toggleSeq
  detachResize()
  clearPulse()
})

const ICONS: Record<WorkMode, Component> = {
  "ask": Hand,
  "workspace-write": PencilLine,
  "auto": ShieldCheck,
  "full-access": Zap,
  "plan": ListChecks,
  "read-only": Eye,
}
const icon = computed(() => props.current === undefined ? Hand : ICONS[props.current])
/** The composer's Shift+Tab cycles Auto, Accept edits and Plan where two of them are offered. */
const cycles = computed(() => props.modes.filter((mode) => CYCLE_MODES.includes(mode)).length > 1)

/** The confirmation lives inside the menu, so the menu closes only once it is answered. */
async function choose(mode: WorkMode): Promise<void> {
  if (props.disabled || !props.modes.includes(mode)) return
  const seq = ++chooseSeq
  const confirmed = mode === props.current || mode !== "full-access" || await confirm.value?.open(t("composer.mode.fullAccessConfirm"))
  if (unmounted || !active || seq !== chooseSeq) return
  // Focus on an item would be lost as the menu hides; it goes back to the trigger instead.
  const activeEl = content.value?.ownerDocument?.activeElement
  const inside = activeEl != null && content.value?.contains(activeEl) === true
  shiftX.value = 0
  if (details.value) details.value.open = false
  if (inside) details.value?.querySelector("summary")?.focus()
  if (confirmed && !props.disabled && props.modes.includes(mode) && mode !== props.current) emit("select", mode)
}

/** An opened menu takes focus on the current mode, so its keys reach the menu. */
async function onToggle(): Promise<void> {
  const seq = ++toggleSeq
  if (props.disabled) {
    if (details.value) details.value.open = false
    shiftX.value = 0
    return
  }
  if (details.value?.open !== true) {
    shiftX.value = 0
    return
  }
  await nextTick()
  if (unmounted || !active || seq !== toggleSeq || details.value?.open !== true) return
  shiftX.value = clampPopoverX(content.value)
  if (typeof matchMedia === "function" && matchMedia("(pointer: coarse)").matches) return
  const items = content.value
  if (typeof items?.querySelector !== "function") return
  ;(items.querySelector<HTMLElement>('[role="menuitemradio"][aria-checked="true"]') ?? items.querySelector<HTMLElement>('[role="menuitemradio"]'))?.focus()
}

/** As in Claude Code, a number key picks the mode at that place; Escape closes the menu. */
function onKey(event: KeyboardEvent): void {
  if (event.defaultPrevented || event.isComposing || event.keyCode === 229 || recentlyComposing() || event.metaKey || event.ctrlKey || event.altKey) return
  if (event.key === "Escape") {
    event.preventDefault()
    event.stopPropagation()
    shiftX.value = 0
    if (details.value) details.value.open = false
    details.value?.querySelector("summary")?.focus()
    return
  }
  if (moveInMenu(event, event.currentTarget as HTMLElement)) return
  const number = Number(event.key)
  if (!Number.isInteger(number) || number < 1 || number > props.modes.length) return
  event.preventDefault()
  void choose(props.modes[number - 1]!)
}

const modePulsed = ref(false)
let pulseTimer: ReturnType<typeof setTimeout> | undefined
function clearPulse(): void {
  clearTimeout(pulseTimer)
  pulseTimer = undefined
  modePulsed.value = false
}
watch(() => props.current, (next, prev) => {
  if (prev === undefined || next === undefined || next === prev) return
  clearTimeout(pulseTimer)
  modePulsed.value = true
  pulseTimer = setTimeout(() => {
    pulseTimer = undefined
    modePulsed.value = false
  }, 280)
})

defineExpose({ open: () => {
  if (!props.disabled && details.value) details.value.open = true
} })
</script>

<template>
  <details ref="details" class="composer-popover work-mode-menu" :class="{ 'is-disabled': disabled }" @toggle="onToggle">
    <summary class="ui-button work-mode-trigger" :class="{ 'is-pulsed': modePulsed }" data-variant="ghost" data-size="sm" data-trailing :data-mode="current" :tabindex="disabled ? -1 : undefined" :aria-disabled="disabled || undefined" aria-haspopup="menu" :aria-label="t('composer.mode.label')" v-tooltip="cycles ? { text: t('composer.mode.label'), keys: 'Shift+Tab' } : withKeys(t('composer.mode.label'), 'openModeMenu')">
      <component :is="icon" aria-hidden="true" />
      <span>{{ current === undefined ? t("composer.mode.label") : t(`composer.mode.${current}`) }}</span>
      <ChevronDown class="work-mode-chevron" aria-hidden="true" />
    </summary>
    <div ref="content" class="composer-popover-content ui-popover work-mode-content" :style="contentStyle" data-width="lg" role="menu" :aria-label="t('composer.mode.label')" @keydown="onKey">
      <button
        v-for="(mode, index) in modes"
        :key="mode"
        type="button"
        role="menuitemradio"
        class="ui-menu-item"
        data-two-line
        :aria-checked="mode === current"
        :aria-keyshortcuts="String(index + 1)"
        @click="choose(mode)"
      >
        <component :is="ICONS[mode]" aria-hidden="true" />
        <span class="work-mode-text"><span>{{ t(`composer.mode.${mode}`) }}</span><small class="ui-menu-desc">{{ t(`composer.mode.description.${mode}`) }}</small></span>
        <Check v-if="mode === current" class="ui-menu-check" aria-hidden="true" />
        <kbd class="ui-menu-meta work-mode-number" aria-hidden="true">{{ index + 1 }}</kbd>
      </button>
      <template v-if="policy?.allowedTools.length || policy?.disallowedTools.length">
        <hr class="ui-menu-separator">
        <p v-if="policy?.allowedTools.length" class="work-mode-note">{{ t("composer.mode.allowedTools") }}: {{ policy.allowedTools.join(", ") }}</p>
        <p v-if="policy?.disallowedTools.length" class="work-mode-note">{{ t("composer.mode.disallowedTools") }}: {{ policy.disallowedTools.join(", ") }}</p>
      </template>
      <template v-if="policy">
        <hr class="ui-menu-separator">
        <RouterLink class="ui-menu-item work-mode-link" role="menuitem" :to="{ name: 'settings-permissions' }" @click="details && (details.open = false)">{{ t("composer.mode.processIsolation") }}</RouterLink>
      </template>
      <p v-if="cycles" class="work-mode-keys">{{ t("composer.mode.cycleKeys") }}</p>
    </div>
  </details>
  <ConfirmDialog ref="confirm" />
</template>

<style scoped>
.work-mode-menu .work-mode-trigger {
  gap: 5px; padding-inline: 10px 8px; border-radius: var(--radius-pill);
  color: var(--fg-2); font-size: var(--text-sm); font-weight: var(--weight-medium);
}
.work-mode-menu .work-mode-trigger > svg { width: 13px; height: 13px; }
.work-mode-menu .work-mode-trigger[data-mode="plan"] {
  border-color: color-mix(in oklab, var(--primary) 22%, transparent);
  background: var(--primary-soft); color: var(--primary-ink);
}
.work-mode-menu .work-mode-trigger[data-mode="full-access"] {
  border-color: color-mix(in oklab, var(--warning) 24%, transparent);
  background: color-mix(in oklab, var(--warning) 10%, transparent);
  color: color-mix(in oklab, var(--warning) 74%, var(--foreground));
}
.work-mode-menu .work-mode-trigger[data-mode="full-access"] > svg:first-child { color: color-mix(in oklab, var(--warning) 78%, var(--foreground)); }
.work-mode-menu .work-mode-trigger[data-mode="workspace-write"] > svg:first-child { color: var(--success); }
.work-mode-menu .work-mode-trigger.is-pulsed { box-shadow: 0 0 0 2px color-mix(in oklab, var(--primary) 34%, transparent); }
.work-mode-chevron { width: 13px; height: 13px; color: var(--muted-foreground); transition: transform var(--duration-press) var(--ease-out); }
.work-mode-menu[open] .work-mode-chevron { transform: rotate(180deg); }
@media (prefers-reduced-motion: reduce) {
  .work-mode-chevron { transition: none; }
  .work-mode-menu .work-mode-trigger.is-pulsed { box-shadow: none; }
}
.work-mode-content { display: grid; gap: 2px; max-height: min(460px, calc(100dvh - 100px)); overflow-y: auto; overscroll-behavior: contain; }
.work-mode-text { display: grid; min-width: 0; flex: 1; }
/* The number keeps to the title line, after the check mark as in Claude Code. */
.work-mode-number { margin-left: 0; line-height: 18px; }
.work-mode-note { margin: 0; padding: var(--space-1) var(--space-2); color: var(--muted-foreground); font-size: var(--text-xs); overflow-wrap: anywhere; }
.work-mode-link { color: var(--muted-foreground); font-size: var(--text-sm); }
.work-mode-keys { margin: var(--space-1) 0 0; padding: var(--space-2) var(--space-2) var(--space-1); border-top: 1px solid var(--border); color: var(--muted-foreground); font-size: var(--text-xs); }
</style>
