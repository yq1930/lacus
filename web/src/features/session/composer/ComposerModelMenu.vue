<script setup lang="ts">
import { computed, nextTick, onBeforeUnmount, onMounted, ref, useId } from "vue"
import { useI18n } from "vue-i18n"
import { RouterLink } from "vue-router"
import { Check, ChevronRight, LoaderCircle, Search, Settings, Star, TriangleAlert } from "lucide-vue-next"
import type { ModelId } from "../../../rpc/protocol"
import { useModelsStore } from "../../../stores/models"
import { useConnectionStore } from "../../../stores/connection"
import { useToastStore } from "../../../stores/toast"
import { withKeys } from "../../../app/shortcuts"
import { moveInMenu } from "../../../components/menu-keys"
import { clampPopoverX } from "../../../components/popover-clamp"

/**
 * The model picker: the current provider's models, numbered for the keyboard,
 * then the reasoning effort and the other providers' models in submenus, then
 * the default-model and settings actions. When the model cannot be changed (no
 * provider methods, or no `session.model.update` on this connection) it only
 * names the current model.
 */
type Option = { providerId: string; providerName: string; modelId: string; name: string; efforts: string[] }
type Submenu = "effort" | "more"

/** How many of the current provider's models the menu lists with number keys. */
const PRIMARY = 9
const SUBMENU_WIDTH = 320
const SUBMENU_GAP = 3
const SUBMENU_MAX_HEIGHT = 420
const SUBMENU_CLOSE_DELAY = 150
/** The submenu keeps this far from the window's edges. */
const VIEWPORT_MARGIN = 8
const EFFORT_LABELS: Record<string, string> = {
  none: "composer.effortNone", minimal: "composer.effortMinimal", low: "composer.effortLow",
  medium: "composer.effortMedium", high: "composer.effortHigh", xhigh: "composer.effortXhigh",
  max: "composer.effortMax", ultra: "composer.effortUltra",
}

const props = defineProps<{
  model: ModelId | undefined
  selectable: boolean
  disabled: boolean
  /** The reasoning effort in use; undefined is the provider's default. */
  effort?: string
  /** False where the effort cannot be changed here. */
  effortSelectable: boolean
}>()
const emit = defineEmits<{ select: [model: ModelId]; effort: [effort: string | undefined] }>()
const { t } = useI18n()
const models = useModelsStore()
const connection = useConnectionStore()
const savingDefault = ref(false)
const details = ref<HTMLDetailsElement>()
const content = ref<HTMLElement>()
const id = useId()
const query = ref("")
const submenu = ref<Submenu>()
const shiftX = ref(0)
let closeTimer: ReturnType<typeof setTimeout> | undefined
/**
 * Where the open submenu sits: in the window, beside the menu with its bottom level with its row,
 * above every pane as Claude Code's is (the chat page clips its own overflow); or in the menu on a
 * window too narrow for either side.
 */
const placement = ref<{ side: "left" | "right" | "inline"; left: number; top?: number; bottom?: number; maxHeight: number }>({ side: "right", left: 0, bottom: 0, maxHeight: SUBMENU_MAX_HEIGHT })
const panelStyle = computed(() => {
  const value = placement.value
  if (value.side === "inline") return undefined
  return {
    left: `${value.left}px`,
    ...(value.top === undefined ? { bottom: `${value.bottom ?? 0}px` } : { top: `${value.top}px` }),
    maxHeight: `${value.maxHeight}px`,
  }
})
const contentStyle = computed(() => shiftX.value === 0 ? undefined : { translate: `${shiftX.value}px 0` })
function keepSubmenu(): void {
  clearTimeout(closeTimer)
  closeTimer = undefined
}
function scheduleCloseSubmenu(): void {
  clearTimeout(closeTimer)
  closeTimer = setTimeout(() => {
    closeTimer = undefined
    submenu.value = undefined
  }, SUBMENU_CLOSE_DELAY)
}
function closeSubmenu(restoreFocus = false): void {
  keepSubmenu()
  const kind = submenu.value
  submenu.value = undefined
  if (restoreFocus && kind !== undefined && typeof content.value?.querySelector === "function") content.value.querySelector<HTMLButtonElement>(`[data-submenu="${kind}"]`)?.focus()
}
const onResize = () => {
  closeSubmenu(true)
  if (details.value?.open === true) shiftX.value = clampPopoverX(content.value)
}
onMounted(() => { if (typeof window !== "undefined") window.addEventListener?.("resize", onResize) })
onBeforeUnmount(() => {
  keepSubmenu()
  if (typeof window !== "undefined") window.removeEventListener?.("resize", onResize)
})

const providers = computed(() => models.providers ?? [])
const options = computed<Option[]>(() => providers.value.flatMap((provider) => provider.models.map((model) => ({
  providerId: provider.providerId,
  providerName: provider.name,
  modelId: model.id,
  name: model.name,
  efforts: model.reasoningEfforts ?? [],
}))))
const ownProvider = computed(() => providers.value.find((provider) => provider.providerId === props.model?.providerId) ?? providers.value[0])
/** The current provider's first models, the current one always among them. */
const primary = computed(() => {
  const own = options.value.filter((option) => option.providerId === ownProvider.value?.providerId)
  const listed = own.slice(0, PRIMARY)
  const index = own.findIndex(isCurrent)
  if (index >= PRIMARY) listed[PRIMARY - 1] = own[index]!
  return listed
})
const others = computed(() => options.value.filter((option) => !primary.value.includes(option)))
/** "More models": the others by provider, or every match while searching. */
const groups = computed(() => {
  const needle = query.value.trim().toLocaleLowerCase()
  const listed = needle === ""
    ? others.value
    : options.value.filter((option) => [option.name, option.modelId, option.providerName].some((value) => value.toLocaleLowerCase().includes(needle)))
  const byProvider = new Map<string, { providerId: string; name: string; options: Option[] }>()
  for (const option of listed) {
    const group = byProvider.get(option.providerId) ?? { providerId: option.providerId, name: option.providerName, options: [] }
    group.options.push(option)
    byProvider.set(option.providerId, group)
  }
  return [...byProvider.values()]
})
const efforts = computed(() => props.effortSelectable ? options.value.find(isCurrent)?.efforts ?? [] : [])
const triggerLabel = computed(() => props.model === undefined ? t("composer.notConfigured") : models.nameOf(props.model))
/** The provider's name for its badge; a provider id is often a UUID. */
const providerName = computed(() => providers.value.find((provider) => provider.providerId === props.model?.providerId)?.name ?? props.model?.providerId ?? "")
const effortLabel = computed(() => props.effort === undefined ? undefined : label(props.effort))
const highestEffort = computed(() => props.effort === "max" || props.effort === "ultra")

// The trigger names the model from the catalog once it is loaded.
onMounted(() => {
  if (props.selectable && models.available && models.providers === undefined) void models.load()
})

function isCurrent(option: Option): boolean {
  return option.providerId === props.model?.providerId && option.modelId === props.model.modelId
}

function label(effort: string): string {
  return EFFORT_LABELS[effort] ? t(EFFORT_LABELS[effort]!) : effort
}

function close(): void {
  keepSubmenu()
  shiftX.value = 0
  if (details.value) details.value.open = false
}

/** Closes the menu after a choice; focus on one of its items, which hides with it, goes back to the trigger. */
function closeToTrigger(): void {
  const active = content.value?.ownerDocument?.activeElement
  const inside = active != null && (details.value?.contains(active) === true || active.closest("[data-popover-part]") !== null)
  close()
  if (inside) details.value?.querySelector("summary")?.focus()
}

async function onToggle(): Promise<void> {
  submenu.value = undefined
  query.value = ""
  keepSubmenu()
  if (details.value?.open !== true) {
    shiftX.value = 0
    return
  }
  if (models.providers === undefined) await models.load()
  await nextTick()
  shiftX.value = clampPopoverX(content.value)
  if (typeof matchMedia === "function" && matchMedia("(pointer: coarse)").matches) return
  if (typeof content.value?.querySelector !== "function") return
  const selected = content.value.querySelector<HTMLElement>('[role="menuitemradio"][aria-checked="true"]')
  const first = content.value.querySelector<HTMLElement>('[role="menuitemradio"]')
  const target = selected ?? first
  target?.focus()
}

/** Opens a submenu beside the menu, its bottom level with its row. */
async function openSubmenu(kind: Submenu, row: EventTarget | null, focus = false): Promise<void> {
  keepSubmenu()
  const box = typeof content.value?.getBoundingClientRect === "function" ? content.value.getBoundingClientRect() : undefined
  const rect = row !== null && typeof row === "object" && typeof (row as { getBoundingClientRect?: unknown }).getBoundingClientRect === "function"
    ? (row as HTMLElement).getBoundingClientRect()
    : undefined
  if (box !== undefined && rect !== undefined && typeof window !== "undefined" && typeof window.innerWidth === "number" && typeof window.innerHeight === "number") {
    const right = box.right + SUBMENU_GAP
    const left = box.left - SUBMENU_GAP - SUBMENU_WIDTH
    const side = window.innerWidth < 720 ? "inline"
      : right + SUBMENU_WIDTH <= window.innerWidth - VIEWPORT_MARGIN ? "right"
        : left >= VIEWPORT_MARGIN ? "left" : "inline"
    const leftEdge = side === "left" ? left : right
    const roomAbove = rect.bottom - VIEWPORT_MARGIN
    const roomBelow = window.innerHeight - Math.max(VIEWPORT_MARGIN, rect.top) - VIEWPORT_MARGIN
    if (roomAbove < 180 && roomBelow > roomAbove) {
      const top = Math.max(VIEWPORT_MARGIN, rect.top)
      const availBelow = Math.max(0, window.innerHeight - top - VIEWPORT_MARGIN)
      placement.value = { side, left: leftEdge, top, maxHeight: Math.min(SUBMENU_MAX_HEIGHT, availBelow) }
    } else {
      const bottom = Math.max(VIEWPORT_MARGIN, window.innerHeight - rect.bottom)
      const availAbove = Math.max(0, window.innerHeight - bottom - VIEWPORT_MARGIN)
      placement.value = { side, left: leftEdge, bottom, maxHeight: Math.min(SUBMENU_MAX_HEIGHT, availAbove) }
    }
  }
  if (submenu.value !== kind) {
    submenu.value = kind
    query.value = ""
  }
  if (focus) {
    await nextTick()
    const panel = typeof document !== "undefined" && typeof document.getElementById === "function" ? document.getElementById(`${id}-${kind}`) : null
    const first = typeof panel?.querySelector === "function"
      ? (panel.querySelector<HTMLElement>('input, [aria-checked="true"]') ?? panel.querySelector<HTMLElement>("button"))
      : undefined
    first?.focus()
  }
}

function select(option: Option): void {
  closeToTrigger()
  if (!isCurrent(option)) emit("select", { providerId: option.providerId, modelId: option.modelId })
}

function chooseEffort(effort: string | undefined): void {
  closeToTrigger()
  if (effort !== props.effort) emit("effort", effort)
}

async function makeDefault(): Promise<void> {
  const model = props.model
  if (!model || savingDefault.value) return
  savingDefault.value = true
  try {
    await models.setGlobalDefault(model)
    close()
    useToastStore().push({ tone: "success", title: t("composer.defaultSaved", { model: models.nameOf(model) }) })
  } catch (cause) { useToastStore().push({ tone: "danger", title: t("composer.defaultFailed"), description: cause instanceof Error ? cause.message : String(cause) }) }
  finally { savingDefault.value = false }
}

/** Number keys pick a listed model; Escape closes a submenu, then the menu. */
function onKey(event: KeyboardEvent): void {
  // A submenu in the menu handles its keys before they reach the menu.
  if (event.defaultPrevented) return
  if (event.isComposing || event.keyCode === 229 || event.metaKey || event.ctrlKey || event.altKey) return
  if (submenu.value !== undefined && (event.key === "Escape" || event.key === "ArrowLeft" && !(event.target instanceof HTMLInputElement))) {
    event.preventDefault()
    closeSubmenu(true)
    return
  }
  if (event.key === "Escape") {
    event.preventDefault()
    close()
    details.value?.querySelector("summary")?.focus()
    return
  }
  if (moveInMenu(event, event.currentTarget as HTMLElement)) {
    // Moving on in the menu leaves an open submenu's row behind, so the submenu closes.
    if (event.currentTarget === content.value && submenu.value !== undefined) closeSubmenu()
    return
  }
  if (event.target instanceof HTMLInputElement) return
  const number = Number(event.key)
  if (Number.isInteger(number) && number >= 1 && number <= primary.value.length) {
    event.preventDefault()
    select(primary.value[number - 1]!)
  }
}

defineExpose({ open: () => {
  if (props.selectable && models.available && !props.disabled && details.value) details.value.open = true
} })
</script>

<template>
  <span v-if="!selectable || !models.available" class="ui-button model-trigger" data-variant="ghost" data-size="sm" aria-disabled="true">
    <span class="model-trigger-label">{{ triggerLabel }}</span>
  </span>
  <details v-else ref="details" class="composer-popover model-menu" :class="{ 'is-disabled': disabled }" @toggle="onToggle">
    <summary class="ui-button model-trigger" data-variant="ghost" data-size="sm" aria-haspopup="menu" :aria-disabled="disabled || undefined" v-tooltip="withKeys(highestEffort ? t('composer.effortHighestWarning') : model ? `${triggerLabel} · ${providerName}` : t('composer.command.models'), 'openModelMenu')">
      <span class="model-trigger-label">{{ triggerLabel }}</span>
      <span v-if="effortLabel" class="model-trigger-effort">{{ effortLabel }}<TriangleAlert v-if="highestEffort" aria-hidden="true" /></span>
    </summary>
    <div ref="content" class="composer-popover-content is-end ui-popover model-content" :style="contentStyle" role="menu" :aria-label="t('composer.command.models')" @keydown="onKey">
      <p v-if="models.providers === undefined && !models.error" class="menu-empty"><LoaderCircle class="is-spinning" aria-hidden="true" />{{ t("composer.modelLoading") }}</p>
      <p v-else-if="models.error && providers.length === 0" class="menu-empty">
        <button type="button" class="ui-button" data-variant="danger-ghost" data-size="sm" @click="models.load()">{{ t("composer.modelLoadRetry") }}</button>
      </p>
      <template v-else>
        <p v-if="providers.length > 1 && ownProvider" class="ui-menu-label">{{ ownProvider.name }}</p>
        <div class="model-list">
          <p v-if="primary.length === 0" class="menu-empty">{{ t("composer.noModels") }}</p>
          <button
            v-for="(option, index) in primary"
            :key="`${option.providerId}:${option.modelId}`"
            type="button"
            role="menuitemradio"
            class="ui-menu-item"
            :aria-checked="isCurrent(option)"
            :title="`${option.name} · ${option.providerName}`"
            :aria-keyshortcuts="String(index + 1)"
            @mouseenter="scheduleCloseSubmenu"
            @click="select(option)"
          >
            <span class="model-name">{{ option.name }}</span>
            <Check v-if="isCurrent(option)" class="ui-menu-check" aria-hidden="true" />
            <kbd v-else class="ui-menu-meta">{{ index + 1 }}</kbd>
          </button>
        </div>
        <hr v-if="efforts.length || others.length" class="ui-menu-separator">
        <div v-if="efforts.length" class="model-submenu">
          <button
            type="button"
            class="ui-menu-item model-submenu-row"
            role="menuitem"
            aria-haspopup="menu"
            :aria-expanded="submenu === 'effort'"
            :data-highlighted="submenu === 'effort' ? '' : undefined"
            data-submenu="effort"
            :aria-controls="submenu === 'effort' ? `${id}-effort` : undefined"
            @mouseenter="keepSubmenu(); openSubmenu('effort', $event.currentTarget)"
            @click="openSubmenu('effort', $event.currentTarget, true)"
            @keydown.right.prevent="openSubmenu('effort', $event.currentTarget, true)"
          >
            <span>{{ t("composer.reasoningEffort") }}</span>
            <span class="model-submenu-value">{{ effortLabel ?? t("composer.effortDefault") }}<TriangleAlert v-if="highestEffort" aria-hidden="true" /></span>
            <ChevronRight aria-hidden="true" />
          </button>
          <Teleport to="body" :disabled="placement.side === 'inline'">
            <div v-if="submenu === 'effort'" :id="`${id}-effort`" class="ui-popover model-submenu-panel" role="menu" :aria-label="t('composer.reasoningEffort')" :data-side="placement.side" :style="panelStyle" data-popover-part @mouseenter="keepSubmenu" @keydown="onKey">
              <p class="model-submenu-hint">{{ t("composer.effortHint") }}</p>
              <button type="button" role="menuitemradio" class="ui-menu-item" :aria-checked="effort === undefined" @click="chooseEffort(undefined)">
                <span>{{ t("composer.effortDefault") }}</span>
                <Check v-if="effort === undefined" class="ui-menu-check" aria-hidden="true" />
              </button>
              <button v-for="choice in efforts" :key="choice" type="button" role="menuitemradio" class="ui-menu-item" :aria-checked="effort === choice" v-tooltip="choice === 'max' || choice === 'ultra' ? t('composer.effortHighestWarning') : undefined" @click="chooseEffort(choice)">
                <span>{{ label(choice) }}</span>
                <TriangleAlert v-if="choice === 'max' || choice === 'ultra'" class="model-effort-warning" aria-hidden="true" />
                <Check v-if="effort === choice" class="ui-menu-check" aria-hidden="true" />
              </button>
            </div>
          </Teleport>
        </div>
        <hr v-if="efforts.length && others.length" class="ui-menu-separator">
        <div v-if="others.length" class="model-submenu">
          <button
            type="button"
            class="ui-menu-item model-submenu-row"
            role="menuitem"
            aria-haspopup="menu"
            :aria-expanded="submenu === 'more'"
            :data-highlighted="submenu === 'more' ? '' : undefined"
            data-submenu="more"
            :aria-controls="submenu === 'more' ? `${id}-more` : undefined"
            @mouseenter="keepSubmenu(); openSubmenu('more', $event.currentTarget)"
            @click="openSubmenu('more', $event.currentTarget, true)"
            @keydown.right.prevent="openSubmenu('more', $event.currentTarget, true)"
          >
            <span>{{ t("composer.moreModels") }}</span>
            <ChevronRight aria-hidden="true" />
          </button>
          <Teleport to="body" :disabled="placement.side === 'inline'">
            <div v-if="submenu === 'more'" :id="`${id}-more`" class="ui-popover model-submenu-panel model-more" role="menu" :aria-label="t('composer.moreModels')" :data-side="placement.side" :style="panelStyle" data-popover-part @mouseenter="keepSubmenu" @keydown="onKey">
              <label class="ui-menu-search">
                <Search aria-hidden="true" />
                <input v-model="query" type="text" :placeholder="t('composer.searchModels')" :aria-label="t('composer.searchModels')">
              </label>
              <div class="model-more-list">
                <p v-if="groups.length === 0" class="menu-empty">{{ t("composer.noModels") }}</p>
                <template v-for="group in groups" :key="group.providerId">
                  <p class="ui-menu-label">{{ group.name }}</p>
                  <button
                    v-for="option in group.options"
                    :key="`${option.providerId}:${option.modelId}`"
                    type="button"
                    role="menuitemradio"
                    class="ui-menu-item"
                    :aria-checked="isCurrent(option)"
                    :title="`${option.name} · ${option.providerName}`"
                    @click="select(option)"
                  >
                    <span class="model-name">{{ option.name }}</span>
                    <Check v-if="isCurrent(option)" class="ui-menu-check" aria-hidden="true" />
                  </button>
                </template>
              </div>
            </div>
          </Teleport>
        </div>
      </template>
      <hr class="ui-menu-separator">
      <div class="model-actions" @mouseenter="scheduleCloseSubmenu">
        <button v-if="model && connection.supports('provider.select') && connection.supports('provider.selection')" type="button" role="menuitem" class="ui-menu-item" :disabled="savingDefault || connection.phase !== 'connected'" @click="makeDefault"><Star aria-hidden="true" />{{ t("composer.setDefault") }}</button>
        <RouterLink class="ui-menu-item" role="menuitem" to="/settings/providers" @click="close"><Settings aria-hidden="true" />{{ t("composer.modelSettings") }}</RouterLink>
      </div>
    </div>
  </details>
</template>

<style scoped>
.model-trigger { max-width: min(300px, 36vw); }
.model-trigger-label { min-width: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.model-trigger-effort, .model-submenu-value { display: inline-flex; flex: none; align-items: center; gap: var(--space-1); color: var(--muted-foreground); }
.model-trigger-effort > svg, .model-submenu-value > svg { width: 12px; height: 12px; }
.model-trigger-effort > svg, .model-submenu-value > svg, .ui-menu-item > .model-effort-warning { color: var(--warning); }
.model-menu[open] .model-trigger { background: var(--press); color: var(--foreground); }
.model-name { min-width: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
/* Submenus sit outside the menu's box, so the menu itself does not clip; its model list scrolls instead. */
.model-content { display: flex; width: 218px; flex-direction: column; border-radius: var(--radius-xl); padding: var(--space-1) var(--space-2); }
.model-content:has(.model-submenu-panel[data-side="inline"]) { max-height: calc(100dvh - 84px); overflow-y: auto; }
.model-content .ui-menu-item, .model-submenu-panel .ui-menu-item { font-size: var(--text-base); }
.model-content .ui-menu-check, .model-submenu-panel .ui-menu-check { color: var(--info); }
.model-list { display: flex; max-height: min(320px, 40dvh); flex-direction: column; gap: 2px; overflow-y: auto; }
.model-submenu-row > :first-child { flex: 1; }
.model-submenu-value { font-size: var(--text-sm); }
/* Beside the menu the submenu is in <body>, placed in the window, so no pane clips it. */
.model-submenu-panel { position: fixed; width: 320px; overflow-y: auto; border-radius: var(--radius-xl); padding: var(--space-1) var(--space-2); transform-origin: bottom left; --popover-enter-y: 0px; }
.model-submenu-panel[data-side="left"] { transform-origin: bottom right; }
.model-submenu-panel[data-side="inline"] { position: static; width: auto; max-height: 260px; margin: 2px 0 var(--space-1) var(--space-3); border: 0; box-shadow: none; padding: 0; }
.model-submenu-hint { margin: 0; padding: var(--space-1) var(--space-2) var(--space-2); color: var(--muted-foreground); font-size: var(--text-sm); line-height: var(--leading-snug); }
.model-more { display: flex; flex-direction: column; overflow: hidden; }
.model-more-list { display: flex; min-height: 0; flex: 1; flex-direction: column; gap: 2px; overflow-y: auto; }
.model-actions a { color: inherit; text-decoration: none; }
@container composer (max-width: 480px) {
  .model-menu { position: static; }
  .model-content.is-end { right: 0; left: 0; width: auto; max-width: none; transform-origin: bottom center; }
}
</style>
