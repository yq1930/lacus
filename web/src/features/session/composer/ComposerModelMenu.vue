<script setup lang="ts">
import { computed, nextTick, onActivated, onBeforeUnmount, onDeactivated, onMounted, ref, useId, watch } from "vue"
import { useI18n } from "vue-i18n"
import { RouterLink } from "vue-router"
import { Check, ChevronDown, ChevronRight, LoaderCircle, Pin, Search, Settings, Star, Zap } from "lucide-vue-next"
import { adopt, onStoredElsewhere } from "../../../stores/storage-sync"
import type { ModelId, ProviderModel } from "../../../rpc/protocol"
import type { BoostLevelSetting } from "../../../rpc/general-settings"
import { useModelsStore } from "../../../stores/models"
import { useConnectionStore } from "../../../stores/connection"
import { useToastStore } from "../../../stores/toast"
import { withKeys } from "../../../app/shortcuts"
import { moveInMenu } from "../../../components/menu-keys"
import { clampPopoverX } from "../../../components/popover-clamp"
import { useDialogImeGuard } from "../../../components/dialog-ime"
import { fuzzyMatch, fuzzySegments } from "../../../fuzzy-match"
import { formatModelPriceMeta, formatModelPriceTooltip, formatPriceNumber, type ModelPriceLabels } from "./model-meta"
import { currentIntelligenceBoost, editIntelligenceBoost, hydrateIntelligenceBoost, supportsIntelligenceBoost } from "../../settings/intelligence-boost"

/**
 * The model picker, after Claude Code Desktop: two-line model rows, cascading
 * Claude-style submenus for reasoning effort and service tier, then the other
 * providers' models under More, then default-model and settings actions. When
 * the model cannot be changed (no provider methods, or no
 * `session.model.update` on this connection) it only names the current model.
 */
type Option = { providerId: string; providerName: string; modelId: string; name: string; efforts: string[]; meta?: string; model: ProviderModel }
type PinnedModel = { providerId: string; modelId: string }
type SubmenuKind = "effort" | "tier" | "boost"
type SubmenuPlacement = "right" | "left" | "inline"
type SubmenuAlign = "top" | "bottom"

/** How many of the current provider's models the menu lists with number keys. */
const PRIMARY = 9
const PINNED_MAX = 5
const PINNED_STORAGE_KEY = "lacus-web.composer.pinned-models.v1"
const SUBMENU_CLOSE_DELAY = 240
const SUBMENU_WIDTH = 268
const SUBMENU_SPACE = 280
const EFFORT_LABELS: Record<string, string> = {
  none: "composer.effortNone", minimal: "composer.effortMinimal", low: "composer.effortLow",
  medium: "composer.effortMedium", high: "composer.effortHigh", xhigh: "composer.effortXhigh",
  max: "composer.effortMax", ultra: "composer.effortUltra",
}

function readPinnedModels(): PinnedModel[] {
  try {
    if (typeof localStorage === "undefined") return []
    const value: unknown = JSON.parse(localStorage.getItem(PINNED_STORAGE_KEY) ?? "[]")
    if (!Array.isArray(value)) return []
    const seen = new Set<string>()
    const pins: PinnedModel[] = []
    for (const item of value) {
      if (item === null || typeof item !== "object") continue
      const { providerId, modelId } = item as Record<string, unknown>
      if (typeof providerId !== "string" || typeof modelId !== "string") continue
      const key = `${providerId}\u0000${modelId}`
      if (seen.has(key)) continue
      seen.add(key)
      pins.push({ providerId, modelId })
      if (pins.length >= PINNED_MAX) break
    }
    return pins
  } catch {
    return []
  }
}

const props = defineProps<{
  model: ModelId | undefined
  selectable: boolean
  disabled: boolean
  /** The reasoning effort in use; undefined is the provider's default. */
  effort?: string
  /** False where the effort cannot be changed here. */
  effortSelectable: boolean
  /** The service tier in use; undefined is the model's default. */
  serviceTier?: string
  /** False where the service tier cannot be changed here. */
  serviceTierSelectable?: boolean
}>()
const emit = defineEmits<{ select: [model: ModelId]; effort: [effort: string | undefined, notify?: boolean]; serviceTier: [tier: string | undefined] }>()
const { t } = useI18n()
const models = useModelsStore()
const connection = useConnectionStore()
const ime = useDialogImeGuard()
let unmounted = false
const savingDefault = ref(false)
const details = ref<HTMLDetailsElement>()
const content = ref<HTMLElement>()
const boostDetails = ref<HTMLDetailsElement>()
const boostContent = ref<HTMLElement>()
const id = useId()
const query = ref("")
const moreOpen = ref(false)
const moreSearch = ref<HTMLInputElement>()
const pinned = ref<PinnedModel[]>(readPinnedModels())
const shiftX = ref(0)
const contentStyle = computed(() => shiftX.value === 0 ? undefined : { translate: `${shiftX.value}px 0` })
const boostShiftX = ref(0)
const boostContentStyle = computed(() => boostShiftX.value === 0 ? undefined : { translate: `${boostShiftX.value}px 0` })
const openSubmenu = ref<SubmenuKind | null>(null)
const submenuPlacement = ref<SubmenuPlacement>("right")
const submenuAlign = ref<SubmenuAlign>("top")
const effortRow = ref<HTMLButtonElement>()
const tierRow = ref<HTMLButtonElement>()
const boostRow = ref<HTMLButtonElement>()
const savingBoost = ref(false)
const BOOST_LEVELS: readonly BoostLevelSetting[] = ["off", "balanced", "max"]
const boostAvailable = computed(() => supportsIntelligenceBoost() && connection.phase === "connected")
const boostLevel = computed<BoostLevelSetting | undefined>(() => currentIntelligenceBoost.value?.level)
function boostLabel(level: BoostLevelSetting): string {
  if (level === "off") return t("composer.boostOff")
  if (level === "max") return t("composer.boostMax")
  return t("composer.boostBalanced")
}
const boostValueLabel = computed(() => boostLevel.value === undefined ? "—" : boostLabel(boostLevel.value))
const boostTriggerLabel = computed(() => {
  if (boostLevel.value === undefined) return "—"
  if (boostLevel.value === "off") return t("composer.boostOffBadge")
  if (boostLevel.value === "max") return t("composer.boostMax")
  return t("composer.boostBalanced")
})
const boostPillTooltip = computed(() => {
  const settings = currentIntelligenceBoost.value
  if (settings === undefined) return t("composer.intelligenceBoost")
  if (settings.level === "off") return t("composer.cycleBoostOffHint")
  const enabled: string[] = []
  if (settings.preCompletionGate !== false) enabled.push(t("details.boostFlagGate"))
  if (settings.criticReview !== false) {
    enabled.push(settings.toolEnabledCritic !== false ? t("details.boostFlagToolCritic") : t("details.boostFlagCritic"))
  }
  if (settings.autoEscalation !== false) enabled.push(t("details.boostFlagEscalation"))
  if (settings.bestOfN >= 2) enabled.push(`Best-of-${settings.bestOfN}`)
  if (settings.smartContextCeiling !== false) enabled.push(t("details.boostFlagCeiling"))
  if (settings.modelAwareGuidance !== false) enabled.push(t("details.boostFlagGuidance"))
  return t("composer.cycleBoostHint", { current: boostValueLabel.value, features: enabled.join(" · ") })
})
watch(boostAvailable, (available) => {
  if (available && currentIntelligenceBoost.value === undefined) void hydrateIntelligenceBoost()
}, { immediate: true })
function closeBoost(restoreFocus = false): void {
  const active = boostContent.value?.ownerDocument?.activeElement
  const inside = active != null && boostDetails.value?.contains(active) === true
  boostShiftX.value = 0
  if (boostDetails.value) boostDetails.value.open = false
  if (restoreFocus && inside) boostDetails.value?.querySelector("summary")?.focus()
}
async function onBoostToggle(): Promise<void> {
  if (props.disabled || savingBoost.value) {
    if (boostDetails.value) boostDetails.value.open = false
    boostShiftX.value = 0
    return
  }
  if (boostDetails.value?.open !== true) {
    boostShiftX.value = 0
    return
  }
  if (details.value?.open === true) close()
  if (currentIntelligenceBoost.value === undefined) void hydrateIntelligenceBoost()
  await nextTick()
  if (unmounted || boostDetails.value?.isConnected !== true || boostDetails.value?.open !== true) return
  boostShiftX.value = clampPopoverX(boostContent.value)
  if (typeof matchMedia === "function" && matchMedia("(pointer: coarse)").matches) return
  const panel = boostContent.value
  if (typeof panel?.querySelector !== "function") return
  const active = panel.querySelector<HTMLElement>('[role="menuitemradio"][aria-checked="true"]')
  const first = panel.querySelector<HTMLElement>('[role="menuitemradio"]')
  ;(active ?? first)?.focus()
}
function onBoostKey(event: KeyboardEvent): void {
  if (event.defaultPrevented) return
  if (ime.active(event) || event.metaKey || event.ctrlKey || event.altKey) return
  if (event.key === "Escape") {
    event.preventDefault?.()
    event.stopPropagation?.()
    closeBoost(true)
    return
  }
  const menu = boostContent.value ?? event.currentTarget as HTMLElement | undefined
  if (menu !== undefined && typeof menu.querySelectorAll === "function" && moveInMenu(event, menu)) return
}
async function chooseBoostLevel(level: BoostLevelSetting, origin: "model" | "boost" = "model"): Promise<void> {
  if (origin === "boost") closeBoost(true)
  else closeToTrigger()
  if (savingBoost.value || level === boostLevel.value) return
  savingBoost.value = true
  try {
    await editIntelligenceBoost({ level })
    if (!unmounted) useToastStore().push({ tone: "success", title: t("switcher.optionSet", { setting: t("switcher.intelligenceBoost"), option: boostLabel(level) }) })
  } catch (cause) {
    if (!unmounted) useToastStore().push({ tone: "danger", title: t("composer.boostFailed"), description: cause instanceof Error ? cause.message : String(cause) })
  } finally {
    if (!unmounted) savingBoost.value = false
  }
}
let submenuCloseTimer: ReturnType<typeof setTimeout> | undefined
let openedByHover = false

const onResize = () => {
  if (details.value?.open === true) shiftX.value = clampPopoverX(content.value)
  if (boostDetails.value?.open === true) boostShiftX.value = clampPopoverX(boostContent.value)
  updateSubmenuPlacement()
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
onMounted(attachResize)
onActivated(attachResize)
onDeactivated(() => {
  detachResize()
  close()
  closeBoost()
})
let stopPinnedSync: (() => void) | undefined
onBeforeUnmount(() => {
  unmounted = true
  detachResize()
  clearSubmenuClose()
  stopPinnedSync?.()
})

watch(pinned, (value) => {
  try {
    if (typeof localStorage !== "undefined") localStorage.setItem(PINNED_STORAGE_KEY, JSON.stringify(value))
  } catch {
  }
}, { deep: true })
if (typeof window !== "undefined" && typeof window.addEventListener === "function") {
  stopPinnedSync = onStoredElsewhere(PINNED_STORAGE_KEY, () => adopt(pinned, readPinnedModels()))
}

const providers = computed(() => models.providers ?? [])
const options = computed<Option[]>(() => providers.value.flatMap((provider) => provider.models.map((model) => ({
  providerId: provider.providerId,
  providerName: provider.name,
  modelId: model.id,
  name: model.name,
  efforts: model.reasoningEfforts ?? [],
  ...(formatModelPriceMeta(model) === undefined ? {} : { meta: formatModelPriceMeta(model) }),
  model,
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
const pinnedOptions = computed(() => pinned.value.flatMap((entry) => {
  const found = options.value.find((option) => option.providerId === entry.providerId && option.modelId === entry.modelId)
  return found === undefined ? [] : [found]
}))
const showSearch = computed(() => options.value.length > 6)
const needle = computed(() => query.value.trim().toLocaleLowerCase())
const searchScored = computed(() => {
  const q = query.value.trim()
  if (q === "") return [] as Array<{ option: Option; score: number; nameRanges: Array<[number, number]> }>
  const scored: Array<{ option: Option; score: number; nameRanges: Array<[number, number]> }> = []
  for (const option of options.value) {
    const byName = fuzzyMatch(q, option.name)
    const byId = fuzzyMatch(q, option.modelId)
    const byProvider = fuzzyMatch(q, option.providerName)
    const best = Math.max(
      byName ? byName.score + 20 : Number.NEGATIVE_INFINITY,
      byId ? byId.score + 10 : Number.NEGATIVE_INFINITY,
      byProvider ? byProvider.score : Number.NEGATIVE_INFINITY,
    )
    if (!Number.isFinite(best)) continue
    scored.push({ option, score: best, nameRanges: byName?.ranges ?? [] })
  }
  return scored.sort((left, right) => right.score - left.score || left.option.name.localeCompare(right.option.name))
})
const searchResults = computed(() => searchScored.value.map((item) => item.option))
const searchRanges = computed(() => new Map(searchScored.value.map((item) => [`${item.option.providerId}\u0000${item.option.modelId}`, item.nameRanges])))
function optionNameSegments(option: Option) {
  const ranges = searchRanges.value.get(`${option.providerId}\u0000${option.modelId}`)
  return ranges !== undefined && ranges.length > 0 ? fuzzySegments(option.name, ranges) : [{ text: option.name, hit: false }]
}
const searching = computed(() => showSearch.value && needle.value !== "")
function providerGroups(list: readonly Option[]): { providerId: string; name: string; options: Option[] }[] {
  const byProvider = new Map<string, { providerId: string; name: string; options: Option[] }>()
  for (const option of list) {
    const group = byProvider.get(option.providerId) ?? { providerId: option.providerId, name: option.providerName, options: [] }
    group.options.push(option)
    byProvider.set(option.providerId, group)
  }
  return [...byProvider.values()]
}
const resultGroups = computed(() => providerGroups(searchResults.value))
/** "More models": the others by provider, or every match while searching. */
const groups = computed(() => {
  const listed = needle.value === "" ? others.value : searchResults.value
  return providerGroups(listed)
})
const efforts = computed(() => props.effortSelectable ? options.value.find(isCurrent)?.efforts ?? [] : [])
const canCycleEffort = computed(() =>
  props.effortSelectable
  && efforts.value.length > 0
  && (efforts.value.length > 1 || props.effort === undefined || props.effort !== efforts.value[0]),
)
const currentModel = computed(() => options.value.find(isCurrent)?.model)
const serviceTiers = computed(() => {
  if (props.serviceTierSelectable !== true) return []
  const advertised = currentModel.value?.serviceTiers ?? []
  if (advertised.length === 0) return []
  // "default" and "auto" both mean the model's standard tier; keep one Standard slot first so a
  // model advertising only non-standard tiers can always switch back.
  const tiers = ["standard"]
  for (const tier of advertised) {
    const normalized = tier === "default" || tier === "auto" ? "standard" : tier
    if (!tiers.includes(normalized)) tiers.push(normalized)
  }
  return tiers
})
const tierBadge = computed(() => props.serviceTier === "flex" || props.serviceTier === "priority" ? tierLabel(props.serviceTier) : undefined)
const priceLabels = computed<ModelPriceLabels>(() => ({
  input: t("modelMeta.input"),
  output: t("modelMeta.output"),
  cacheRead: t("modelMeta.cacheRead"),
  cacheWrite: t("modelMeta.cacheWrite"),
  contextWindow: t("modelMeta.contextWindow"),
  longContext: t("modelMeta.longContext"),
  serviceTiers: t("modelMeta.serviceTiers"),
}))
const triggerLabel = computed(() => props.model === undefined ? t("composer.notConfigured") : models.nameOf(props.model))
/** The provider's name for its badge; a provider id is often a UUID. */
const providerName = computed(() => providers.value.find((provider) => provider.providerId === props.model?.providerId)?.name ?? props.model?.providerId ?? "")
const effortLabel = computed(() => props.effort === undefined ? undefined : label(props.effort))
const effortValueLabel = computed(() => props.effort === undefined ? t("composer.effortDefault") : label(props.effort))
const serviceTierValueLabel = computed(() => props.serviceTier === undefined ? t("composer.serviceTierStandard") : tierLabel(props.serviceTier))
const highestEffort = computed(() => props.effort === "max" || props.effort === "ultra")
const effortHintText = computed(() => {
  const output = currentModel.value?.price?.output
  if (output !== undefined) return t("composer.effortHintPriced", { output: `$${formatPriceNumber(output)}` })
  return t("composer.effortHint")
})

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

function tierLabel(tier: string): string {
  if (tier === "flex") return t("composer.serviceTierFlex")
  if (tier === "standard" || tier === "default" || tier === "auto") return t("composer.serviceTierStandard")
  if (tier === "priority") return t("composer.serviceTierPriority")
  return tier
}

function tierActive(tier: string): boolean {
  const current = props.serviceTier
  if (tier === "standard" || tier === "default" || tier === "auto") return current === undefined || current === "default" || current === "auto" || current === "standard"
  return current === tier
}

function chooseServiceTier(tier: string): void {
  closeToTrigger()
  if (tierActive(tier)) return
  emit("serviceTier", tier === "standard" || tier === "default" || tier === "auto" ? undefined : tier)
}

function optionTitle(option: Option): string {
  const head = `${option.name} · ${option.providerName}`
  const tooltip = formatModelPriceTooltip(option.model, priceLabels.value)
  return tooltip === undefined ? head : `${head}\n${tooltip}`
}

function close(): void {
  shiftX.value = 0
  ime.composing.value = false
  clearSubmenuClose()
  openedByHover = false
  openSubmenu.value = null
  if (details.value) details.value.open = false
}

function isPinned(option: Option): boolean {
  return pinned.value.some((entry) => entry.providerId === option.providerId && entry.modelId === option.modelId)
}

function pinDisabled(option: Option): boolean {
  return !isPinned(option) && pinned.value.length >= PINNED_MAX
}

function pinLabel(option: Option): string {
  return t(isPinned(option) ? "composer.unpinModel" : "composer.pinModel")
}

function togglePin(option: Option): void {
  if (isPinned(option)) {
    pinned.value = pinned.value.filter((entry) => entry.providerId !== option.providerId || entry.modelId !== option.modelId)
    return
  }
  if (pinned.value.length >= PINNED_MAX) return
  pinned.value = [...pinned.value, { providerId: option.providerId, modelId: option.modelId }]
}

function clearSubmenuClose(): void {
  clearTimeout(submenuCloseTimer)
  submenuCloseTimer = undefined
}

function scheduleSubmenuClose(): void {
  clearSubmenuClose()
  submenuCloseTimer = setTimeout(() => {
    submenuCloseTimer = undefined
    openedByHover = false
    openSubmenu.value = null
  }, SUBMENU_CLOSE_DELAY)
}

function submenuHost(kind: SubmenuKind): HTMLElement | null {
  return content.value?.querySelector<HTMLElement>(`.model-submenu-host[data-submenu="${kind}"]`) ?? null
}

function isInlineViewport(): boolean {
  return typeof window !== "undefined" && typeof window.matchMedia === "function"
    && window.matchMedia("(max-width: 640px), (pointer: coarse)").matches
}

function isCoarsePointer(): boolean {
  return typeof window !== "undefined" && typeof window.matchMedia === "function" && window.matchMedia("(pointer: coarse)").matches
}

function updateSubmenuPlacement(): void {
  if (openSubmenu.value === null) return
  if (isInlineViewport()) {
    submenuPlacement.value = "inline"
    submenuAlign.value = "top"
    return
  }
  const host = submenuHost(openSubmenu.value)
  if (host === null) {
    submenuPlacement.value = "right"
    submenuAlign.value = "top"
    return
  }
  const rect = host.getBoundingClientRect()
  const scope = content.value?.closest<HTMLElement>(".chat-page, .split-region, .new-session-page")
  const scopeRect = scope?.getBoundingClientRect()
  const leftEdge = Math.max(0, scopeRect ? scopeRect.left : 0)
  const rightEdge = Math.min(window.innerWidth, scopeRect ? scopeRect.right : window.innerWidth)
  const rightSpace = rightEdge - rect.right
  const leftSpace = rect.left - leftEdge
  if (rightSpace >= SUBMENU_SPACE) submenuPlacement.value = "right"
  else if (leftSpace >= SUBMENU_SPACE) submenuPlacement.value = "left"
  else submenuPlacement.value = "inline"
  const panelHeight = 360
  submenuAlign.value = submenuPlacement.value !== "inline"
    && window.innerHeight - rect.top < panelHeight
    && rect.bottom > panelHeight
    ? "bottom"
    : "top"
}

async function focusSubmenuOption(kind: SubmenuKind): Promise<void> {
  await nextTick()
  if (unmounted || details.value?.open !== true || openSubmenu.value !== kind) return
  updateSubmenuPlacement()
  const panel = content.value?.querySelector<HTMLElement>(`[data-submenu-panel="${kind}"]`)
  if (panel === null || panel === undefined) return
  const active = panel.querySelector<HTMLElement>('[role="menuitemradio"][aria-checked="true"]')
  const first = panel.querySelector<HTMLElement>('[role="menuitemradio"]')
  ;(active ?? first)?.focus()
}

async function showSubmenu(kind: SubmenuKind, focus: boolean): Promise<void> {
  if (kind === "effort" && efforts.value.length === 0) return
  if (kind === "tier" && serviceTiers.value.length === 0) return
  if (kind === "boost" && !boostAvailable.value) return
  clearSubmenuClose()
  if (openSubmenu.value === kind) {
    if (focus) await focusSubmenuOption(kind)
    return
  }
  openSubmenu.value = kind
  updateSubmenuPlacement()
  if (focus) await focusSubmenuOption(kind)
}

function closeSubmenu(kind?: SubmenuKind, restoreFocus = false): void {
  clearSubmenuClose()
  openedByHover = false
  const closing = kind ?? openSubmenu.value
  openSubmenu.value = null
  if (!restoreFocus || closing === null) return
  const target = closing === "tier" ? tierRow.value : closing === "boost" ? boostRow.value : effortRow.value
  void nextTick(() => {
    if (!unmounted && details.value?.open === true) target?.focus()
  })
}

function toggleSubmenu(kind: SubmenuKind): void {
  if (openSubmenu.value === kind) {
    if (openedByHover && submenuPlacement.value !== "inline") {
      openedByHover = false
      void focusSubmenuOption(kind)
    } else {
      closeSubmenu(kind)
    }
    return
  }
  openedByHover = false
  void showSubmenu(kind, true)
}

function hoverSubmenu(kind: SubmenuKind): void {
  if (isCoarsePointer()) return
  clearSubmenuClose()
  if (openSubmenu.value !== kind) {
    openedByHover = true
    void showSubmenu(kind, false)
  }
}

function onSubmenuKey(event: KeyboardEvent, kind: SubmenuKind): void {
  if (event.isComposing || event.keyCode === 229 || event.metaKey || event.ctrlKey || event.altKey) return
  event.stopPropagation?.()
  if (event.key === "Escape" || event.key === "ArrowLeft") {
    event.preventDefault?.()
    closeSubmenu(kind, true)
    return
  }
  if (event.key === "ArrowDown" || event.key === "ArrowUp" || event.key === "Home" || event.key === "End") {
    event.preventDefault?.()
    const panel = event.currentTarget as HTMLElement
    const items = Array.from(panel.querySelectorAll<HTMLElement>('[role="menuitemradio"], [role="menuitem"]'))
    if (items.length === 0) return
    if (event.key === "Home") {
      items[0]?.focus()
      return
    }
    if (event.key === "End") {
      items[items.length - 1]?.focus()
      return
    }
    const index = items.indexOf(document.activeElement as HTMLElement)
    const step = event.key === "ArrowDown" ? 1 : -1
    items[(index + step + items.length) % items.length]?.focus()
  }
}

watch(() => [efforts.value.length, serviceTiers.value.length, boostAvailable.value] as const, () => {
  if (openSubmenu.value === "effort" && efforts.value.length === 0) closeSubmenu("effort")
  if (openSubmenu.value === "tier" && serviceTiers.value.length === 0) closeSubmenu("tier")
  if (openSubmenu.value === "boost" && !boostAvailable.value) closeSubmenu("boost")
})

async function toggleMore(): Promise<void> {
  moreOpen.value = !moreOpen.value
  if (!moreOpen.value) return
  await nextTick()
  if (unmounted || !moreOpen.value || details.value?.open !== true) return
  if (showSearch.value) {
    const firstMore = content.value?.querySelector<HTMLElement>(".model-more-list [data-model-option]")
    if (firstMore) {
      firstMore.focus()
      return
    }
  }
  moreSearch.value?.focus()
}

/** Closes the menu after a choice; focus on one of its items, which hides with it, goes back to the trigger. */
function closeToTrigger(): void {
  const active = content.value?.ownerDocument?.activeElement
  const inside = active != null && details.value?.contains(active) === true
  close()
  if (inside) details.value?.querySelector("summary")?.focus()
}

async function onToggle(): Promise<void> {
  query.value = ""
  moreOpen.value = false
  ime.composing.value = false
  clearSubmenuClose()
  openedByHover = false
  openSubmenu.value = null
  if (props.disabled) {
    if (details.value) details.value.open = false
    shiftX.value = 0
    return
  }
  if (details.value?.open !== true) {
    shiftX.value = 0
    return
  }
  if (boostDetails.value?.open === true) closeBoost()
  if (currentIntelligenceBoost.value === undefined) void hydrateIntelligenceBoost()
  if (models.providers === undefined) await models.load()
  await nextTick()
  if (unmounted || details.value?.isConnected !== true || details.value?.open !== true) return
  shiftX.value = clampPopoverX(content.value)
  if (typeof matchMedia === "function" && matchMedia("(pointer: coarse)").matches) return
  if (typeof content.value?.querySelector !== "function") return
  const selected = content.value.querySelector<HTMLElement>('[data-model-option][aria-checked="true"]')
  const first = content.value.querySelector<HTMLElement>('[data-model-option]')
  const target = selected ?? first
  target?.focus()
}

function select(option: Option): void {
  closeToTrigger()
  if (!isCurrent(option)) emit("select", { providerId: option.providerId, modelId: option.modelId })
}

function chooseEffort(effort: string | undefined): void {
  closeToTrigger()
  if (effort !== props.effort) emit("effort", effort)
}

function cycleEffort(step: 1 | -1 = 1): boolean {
  if (props.disabled || !canCycleEffort.value) return false
  const order = efforts.value
  const currentIndex = props.effort === undefined ? -1 : order.indexOf(props.effort)
  const nextIndex = currentIndex < 0
    ? (step > 0 ? 0 : order.length - 1)
    : (currentIndex + step + order.length) % order.length
  const next = order[nextIndex]!
  if (next === props.effort) return false
  emit("effort", next, true)
  return true
}

const quickOptions = computed(() => {
  const seen = new Set<string>()
  const list: Option[] = []
  for (const option of [...pinnedOptions.value, ...primary.value]) {
    const key = `${option.providerId}:${option.modelId}`
    if (seen.has(key)) continue
    seen.add(key)
    list.push(option)
    if (list.length >= 9) break
  }
  return list
})

function quickIndexOf(option: Option): number | undefined {
  const idx = quickOptions.value.findIndex((item) => item.providerId === option.providerId && item.modelId === option.modelId)
  return idx >= 0 ? idx + 1 : undefined
}

const effortBars = computed(() => {
  const order = efforts.value
  const total = Math.min(Math.max(order.length, 1), 4)
  const idx = props.effort === undefined ? -1 : order.indexOf(props.effort)
  const filled = idx < 0 ? 0 : Math.min(total, Math.max(1, Math.round(((idx + 1) / order.length) * total)))
  return { total, filled }
})

async function makeDefault(): Promise<void> {
  const model = props.model
  if (!model || savingDefault.value) return
  savingDefault.value = true
  try {
    await models.setGlobalDefault(model)
    if (unmounted) return
    close()
    useToastStore().push({ tone: "success", title: t("composer.defaultSaved", { model: models.nameOf(model) }) })
  } catch (cause) { if (!unmounted) useToastStore().push({ tone: "danger", title: t("composer.defaultFailed"), description: cause instanceof Error ? cause.message : String(cause) }) }
  finally { if (!unmounted) savingDefault.value = false }
}

/** Number keys pick a listed model; ArrowRight opens a submenu; Escape backs out one layer at a time. */
function onKey(event: KeyboardEvent, fromInput = false): void {
  if (event.defaultPrevented) return
  if (ime.active(event)) {
    if (fromInput && (event.key === "Enter" || event.key === "Escape")) {
      event.preventDefault?.()
      event.stopPropagation?.()
    }
    return
  }
  if (event.metaKey || event.ctrlKey || event.altKey) return
  if (event.key === "Escape") {
    event.preventDefault?.()
    event.stopPropagation?.()
    if (openSubmenu.value !== null) {
      closeSubmenu(openSubmenu.value, true)
      return
    }
    if (query.value !== "") {
      query.value = ""
      return
    }
    close()
    details.value?.querySelector("summary")?.focus()
    return
  }
  const target = event.target as HTMLElement | null
  const rowKind = target?.closest?.<HTMLElement>("[data-submenu-row]")?.dataset.submenuRow as SubmenuKind | undefined
  if (!fromInput && rowKind !== undefined) {
    if (event.key === "ArrowRight" || event.key === "Enter") {
      event.preventDefault?.()
      void showSubmenu(rowKind, true)
      return
    }
    if (event.key === "ArrowLeft") {
      event.preventDefault?.()
      if (openSubmenu.value !== null) closeSubmenu(openSubmenu.value)
      return
    }
  }
  const menu = content.value ?? event.currentTarget as HTMLElement | undefined
  if (!fromInput && showSearch.value && moreSearch.value !== undefined && event.key === "ArrowUp" && menu !== undefined && typeof menu.querySelectorAll === "function") {
    const items = [...menu.querySelectorAll<HTMLElement>('[role^="menuitem"]')].filter((item) => item.closest('[role="menu"]') === menu && !item.matches(":disabled"))
    if (items.length > 0 && items[0] === event.target) {
      event.preventDefault?.()
      moreSearch.value.focus()
      return
    }
  }
  if (menu !== undefined && typeof menu.querySelectorAll === "function" && moveInMenu(event, menu)) return
  if (fromInput || (typeof HTMLInputElement !== "undefined" && event.target instanceof HTMLInputElement)) {
    if (event.key === "Enter") {
      const first = searchResults.value[0]
      if (first !== undefined) {
        event.preventDefault?.()
        select(first)
      }
    }
    return
  }
  const number = Number(event.key)
  if (Number.isInteger(number) && number >= 1 && number <= quickOptions.value.length && query.value.trim() === "") {
    event.preventDefault?.()
    select(quickOptions.value[number - 1]!)
    return
  }
  // Type-to-filter while focus is on a menu item (mirrors RetryMenu).
  if (showSearch.value && moreSearch.value !== undefined && event.key.length === 1 && event.key !== " ") {
    event.preventDefault?.()
    if (event.key !== "/") query.value += event.key
    moreSearch.value.focus()
  }
}

function onSearchInputKey(event: KeyboardEvent): void {
  if (typeof event.stopPropagation === "function") event.stopPropagation()
  onKey(event, true)
}

defineExpose({ open: () => {
  if (props.selectable && models.available && !props.disabled && details.value) details.value.open = true
}, cycleEffort })
</script>

<template>
  <div class="model-menu-group">
  <span v-if="!selectable || !models.available" class="ui-button model-trigger" data-variant="ghost" data-size="sm" aria-disabled="true">
    <span class="model-trigger-label">{{ triggerLabel }}</span>
  </span>
  <details v-else ref="details" class="composer-popover model-menu" :class="{ 'is-disabled': disabled }" @toggle="onToggle">
    <summary class="ui-button model-trigger" data-variant="ghost" data-size="sm" data-trailing aria-haspopup="menu" :tabindex="disabled ? -1 : undefined" :aria-disabled="disabled || undefined" v-tooltip="withKeys(model ? `${triggerLabel} · ${providerName}` : t('composer.command.models'), 'openModelMenu')">
      <span class="model-trigger-label">{{ triggerLabel }}</span>
      <span v-if="effortLabel && efforts.length === 0" class="model-trigger-effort" :data-highest="highestEffort || undefined">{{ effortLabel }}</span>
      <span v-if="tierBadge" class="model-trigger-tier">{{ tierBadge }}</span>
      <ChevronDown class="model-trigger-chevron" aria-hidden="true" />
    </summary>
    <div ref="content" class="composer-popover-content is-end ui-popover model-content" :data-more-open="moreOpen || undefined" :style="contentStyle" role="menu" :aria-label="t('composer.command.models')" @keydown="onKey">
      <p v-if="models.providers === undefined && !models.error" class="menu-empty"><LoaderCircle class="is-spinning" aria-hidden="true" />{{ t("composer.modelLoading") }}</p>
      <p v-else-if="models.error && providers.length === 0" class="menu-empty">
        <button type="button" class="ui-button" data-variant="danger-ghost" data-size="sm" @click="models.load()">{{ t("composer.modelLoadRetry") }}</button>
      </p>
      <template v-else>
        <label v-if="showSearch" class="ui-menu-search model-search">
          <Search aria-hidden="true" />
          <input ref="moreSearch" v-model="query" type="text" :placeholder="t('composer.searchModels')" :aria-label="t('composer.searchModels')" @compositionstart="ime.onCompositionStart" @compositionend="ime.onCompositionEnd" @blur="ime.composing.value = false" @keydown="onSearchInputKey">
        </label>
        <template v-if="searching">
          <div class="model-list model-results" role="group" :aria-label="t('composer.searchModels')">
            <p v-if="searchResults.length === 0" class="menu-empty">{{ t("composer.noModels") }}</p>
            <template v-for="group in resultGroups" :key="`result-${group.providerId}`">
              <p v-if="providers.length > 1" class="ui-menu-label">{{ group.name }}</p>
              <div v-for="option in group.options" :key="`result:${option.providerId}:${option.modelId}`" class="model-row">
                <button
                  type="button"
                  role="menuitemradio"
                  class="ui-menu-item model-option"
                  data-model-option
                  :aria-checked="isCurrent(option)"
                  :title="optionTitle(option)"
                  @click="select(option)"
                >
                  <span class="model-option-head">
                    <span class="model-name"><template v-for="(seg, segIdx) in optionNameSegments(option)" :key="segIdx"><mark v-if="seg.hit" class="model-match">{{ seg.text }}</mark><template v-else>{{ seg.text }}</template></template></span>
                    <Check v-if="isCurrent(option)" :size="15" class="model-option-check" aria-hidden="true" />
                  </span>
                  <span v-if="option.meta" class="model-option-meta">{{ option.meta }}</span>
                </button>
                <button
                  type="button"
                  class="ui-icon-button model-pin"
                  data-variant="ghost"
                  data-size="xs"
                  :aria-pressed="isPinned(option)"
                  :disabled="pinDisabled(option)"
                  :aria-label="pinLabel(option)"
                  v-tooltip="pinLabel(option)"
                  @click="togglePin(option)"
                >
                  <Pin aria-hidden="true" :fill="isPinned(option) ? 'currentColor' : 'none'" />
                </button>
              </div>
            </template>
          </div>
        </template>
        <template v-else>
          <template v-if="pinnedOptions.length && query.trim() === ''">
            <p class="ui-menu-label">{{ t("composer.pinned") }}</p>
            <div class="model-list model-pinned">
              <div v-for="(option, index) in pinnedOptions" :key="`pinned:${option.providerId}:${option.modelId}`" class="model-row">
                <button
                  type="button"
                  role="menuitemradio"
                  class="ui-menu-item model-option"
                  data-model-option
                  :aria-checked="isCurrent(option)"
                  :title="optionTitle(option)"
                  :aria-keyshortcuts="String(index + 1)"
                  @click="select(option)"
                >
                  <span class="model-option-head">
                    <span class="model-name">{{ option.name }}</span>
                    <Check v-if="isCurrent(option)" :size="15" class="model-option-check" aria-hidden="true" />
                    <kbd v-else class="ui-menu-meta model-option-key">{{ index + 1 }}</kbd>
                  </span>
                  <span v-if="option.meta" class="model-option-meta">{{ option.meta }}</span>
                </button>
                <button
                  type="button"
                  class="ui-icon-button model-pin"
                  data-variant="ghost"
                  data-size="xs"
                  :aria-pressed="isPinned(option)"
                  :aria-label="pinLabel(option)"
                  v-tooltip="pinLabel(option)"
                  @click="togglePin(option)"
                >
                  <Pin aria-hidden="true" fill="currentColor" />
                </button>
              </div>
            </div>
            <hr class="ui-menu-separator">
          </template>
          <p v-if="providers.length > 1 && ownProvider" class="ui-menu-label">{{ ownProvider.name }}</p>
          <div class="model-list">
            <p v-if="primary.length === 0" class="menu-empty">{{ t("composer.noModels") }}</p>
            <div v-for="option in primary" :key="`primary:${option.providerId}:${option.modelId}`" class="model-row">
              <button
                type="button"
                role="menuitemradio"
                class="ui-menu-item model-option"
                data-model-option
                :aria-checked="isCurrent(option)"
                :title="optionTitle(option)"
                :aria-keyshortcuts="!isPinned(option) && quickIndexOf(option) !== undefined ? String(quickIndexOf(option)) : undefined"
                @click="select(option)"
              >
                <span class="model-option-head">
                  <span class="model-name">{{ option.name }}</span>
                  <Check v-if="isCurrent(option)" :size="15" class="model-option-check" aria-hidden="true" />
                  <kbd v-else-if="!isPinned(option) && quickIndexOf(option) !== undefined" class="ui-menu-meta model-option-key">{{ quickIndexOf(option) }}</kbd>
                </span>
                <span v-if="option.meta" class="model-option-meta">{{ option.meta }}</span>
              </button>
              <button
                type="button"
                class="ui-icon-button model-pin"
                data-variant="ghost"
                data-size="xs"
                :aria-pressed="isPinned(option)"
                :disabled="pinDisabled(option)"
                :aria-label="pinLabel(option)"
                v-tooltip="pinLabel(option)"
                @click="togglePin(option)"
              >
                <Pin aria-hidden="true" :fill="isPinned(option) ? 'currentColor' : 'none'" />
              </button>
            </div>
          </div>
          <template v-if="efforts.length">
            <hr class="ui-menu-separator">
            <div
              class="model-submenu-host"
              data-submenu="effort"
              @mouseenter="hoverSubmenu('effort')"
              @mouseleave="scheduleSubmenuClose"
            >
              <button
                ref="effortRow"
                type="button"
                role="menuitem"
                class="ui-menu-item model-submenu-trigger"
                data-submenu-row="effort"
                aria-haspopup="menu"
                :aria-expanded="openSubmenu === 'effort'"
                :aria-controls="`${id}-effort-submenu`"
                @click="toggleSubmenu('effort')"
              >
                <span class="model-submenu-label">{{ t("composer.reasoningEffort") }}</span>
                <span class="model-submenu-value">{{ effortValueLabel }}</span>
                <ChevronRight :size="14" class="model-submenu-chevron" :class="{ 'is-open': openSubmenu === 'effort' && submenuPlacement === 'inline' }" aria-hidden="true" />
              </button>
              <div
                v-if="openSubmenu === 'effort'"
                :id="`${id}-effort-submenu`"
                class="model-submenu-panel"
                data-submenu-panel="effort"
                :data-placement="submenuPlacement"
                :data-align="submenuAlign"
                role="menu"
                :aria-label="t('composer.reasoningEffort')"
                :style="submenuPlacement === 'inline' ? undefined : { width: `${SUBMENU_WIDTH}px` }"
                @mouseenter="clearSubmenuClose"
                @keydown="onSubmenuKey($event, 'effort')"
              >
                <p class="model-submenu-hint">{{ effortHintText }}</p>
                <div class="model-submenu-list">
                  <button
                    v-if="effort === undefined"
                    type="button"
                    role="menuitemradio"
                    class="model-submenu-option"
                    aria-checked="true"
                    @click="chooseEffort(undefined)"
                  >
                    <span class="model-submenu-option-label">{{ t("composer.effortDefault") }}</span>
                    <Check :size="15" class="model-submenu-check" aria-hidden="true" />
                  </button>
                  <button
                    v-for="choice in efforts"
                    :key="choice"
                    type="button"
                    role="menuitemradio"
                    class="model-submenu-option"
                    :aria-checked="effort === choice"
                    @click="chooseEffort(choice)"
                  >
                    <span class="model-submenu-option-label">{{ label(choice) }}</span>
                    <span v-if="currentModel?.defaultReasoningEffort === choice" class="model-submenu-badge" data-tone="neutral">{{ t("composer.effortCatalogDefault") }}</span>
                    <span v-else-if="choice === 'max' || choice === 'ultra'" class="model-submenu-badge" data-tone="warning">{{ t("composer.effortUsageWarning") }}</span>
                    <Check v-if="effort === choice" :size="15" class="model-submenu-check" aria-hidden="true" />
                  </button>
                </div>
              </div>
            </div>
          </template>
          <template v-if="serviceTiers.length">
            <hr class="ui-menu-separator">
            <div
              class="model-submenu-host"
              data-submenu="tier"
              @mouseenter="hoverSubmenu('tier')"
              @mouseleave="scheduleSubmenuClose"
            >
              <button
                ref="tierRow"
                type="button"
                role="menuitem"
                class="ui-menu-item model-submenu-trigger"
                data-submenu-row="tier"
                aria-haspopup="menu"
                :aria-expanded="openSubmenu === 'tier'"
                :aria-controls="`${id}-tier-submenu`"
                @click="toggleSubmenu('tier')"
              >
                <span class="model-submenu-label">{{ t("composer.serviceTier") }}</span>
                <span class="model-submenu-value">{{ serviceTierValueLabel }}</span>
                <ChevronRight :size="14" class="model-submenu-chevron" :class="{ 'is-open': openSubmenu === 'tier' && submenuPlacement === 'inline' }" aria-hidden="true" />
              </button>
              <div
                v-if="openSubmenu === 'tier'"
                :id="`${id}-tier-submenu`"
                class="model-submenu-panel"
                data-submenu-panel="tier"
                :data-placement="submenuPlacement"
                :data-align="submenuAlign"
                role="menu"
                :aria-label="t('composer.serviceTier')"
                :style="submenuPlacement === 'inline' ? undefined : { width: `${SUBMENU_WIDTH}px` }"
                @mouseenter="clearSubmenuClose"
                @keydown="onSubmenuKey($event, 'tier')"
              >
                <p class="model-submenu-hint">{{ t("composer.serviceTierHint") }}</p>
                <div class="model-submenu-list">
                  <button
                    v-for="tier in serviceTiers"
                    :key="tier"
                    type="button"
                    role="menuitemradio"
                    class="model-submenu-option"
                    :aria-checked="tierActive(tier)"
                    @click="chooseServiceTier(tier)"
                  >
                    <span class="model-submenu-option-label">{{ tierLabel(tier) }}</span>
                    <Check v-if="tierActive(tier)" :size="15" class="model-submenu-check" aria-hidden="true" />
                  </button>
                </div>
              </div>
            </div>
          </template>
          <template v-if="boostAvailable">
            <hr class="ui-menu-separator">
            <div
              class="model-submenu-host"
              data-submenu="boost"
              @mouseenter="hoverSubmenu('boost')"
              @mouseleave="scheduleSubmenuClose"
            >
              <button
                ref="boostRow"
                type="button"
                role="menuitem"
                class="ui-menu-item model-submenu-trigger"
                data-submenu-row="boost"
                aria-haspopup="menu"
                :aria-expanded="openSubmenu === 'boost'"
                :aria-controls="`${id}-boost-submenu`"
                @click="toggleSubmenu('boost')"
              >
                <span class="model-submenu-label">{{ t("composer.intelligenceBoost") }}</span>
                <span class="model-submenu-value" :data-ultra="boostLevel === 'max' || undefined">{{ boostValueLabel }}</span>
                <ChevronRight :size="14" class="model-submenu-chevron" :class="{ 'is-open': openSubmenu === 'boost' && submenuPlacement === 'inline' }" aria-hidden="true" />
              </button>
              <div
                v-if="openSubmenu === 'boost'"
                :id="`${id}-boost-submenu`"
                class="model-submenu-panel"
                data-submenu-panel="boost"
                :data-placement="submenuPlacement"
                :data-align="submenuAlign"
                role="menu"
                :aria-label="t('composer.intelligenceBoost')"
                :style="submenuPlacement === 'inline' ? undefined : { width: `${SUBMENU_WIDTH}px` }"
                @mouseenter="clearSubmenuClose"
                @keydown="onSubmenuKey($event, 'boost')"
              >
                <p class="model-submenu-hint">{{ t("composer.boostHint") }}</p>
                <div class="model-submenu-list">
                  <button
                    v-for="level in BOOST_LEVELS"
                    :key="level"
                    type="button"
                    role="menuitemradio"
                    class="model-submenu-option"
                    :aria-checked="boostLevel === level"
                    :disabled="savingBoost"
                    @click="chooseBoostLevel(level)"
                  >
                    <span class="model-submenu-option-label">{{ boostLabel(level) }}</span>
                    <span v-if="level === 'balanced'" class="model-submenu-badge" data-tone="neutral">{{ t("composer.effortRecommended") }}</span>
                    <span v-else-if="level === 'max'" class="model-submenu-badge" data-tone="warning"><Zap aria-hidden="true" />{{ t("composer.boostUltraBadge") }}</span>
                    <Check v-if="boostLevel === level" :size="15" class="model-submenu-check" aria-hidden="true" />
                  </button>
                </div>
                <hr class="ui-menu-separator model-submenu-sep">
                <RouterLink class="ui-menu-item model-submenu-settings" role="menuitem" to="/settings/agent" @click="close">
                  <Settings :size="14" aria-hidden="true" />
                  <span>{{ t("composer.boostSettings") }}</span>
                </RouterLink>
              </div>
            </div>
          </template>
          <template v-if="others.length">
            <hr class="ui-menu-separator">
            <button
              type="button"
              role="menuitem"
              class="ui-menu-item model-more-toggle"
              aria-haspopup="true"
              :aria-expanded="moreOpen"
              :aria-controls="`${id}-more`"
              @click="toggleMore"
            >
              <span>{{ t("composer.moreModels") }}</span>
              <ChevronDown class="model-more-chevron" :data-open="moreOpen ? '' : undefined" aria-hidden="true" />
            </button>
            <div v-if="moreOpen" :id="`${id}-more`" class="model-more" role="group" :aria-label="t('composer.moreModels')">
              <label v-if="!showSearch" class="ui-menu-search">
                <Search aria-hidden="true" />
                <input ref="moreSearch" v-model="query" type="text" :placeholder="t('composer.searchModels')" :aria-label="t('composer.searchModels')" @compositionstart="ime.onCompositionStart" @compositionend="ime.onCompositionEnd" @blur="ime.composing.value = false" @keydown="onSearchInputKey">
              </label>
              <div class="model-more-list">
                <p v-if="groups.length === 0" class="menu-empty">{{ t("composer.noModels") }}</p>
                <template v-for="group in groups" :key="group.providerId">
                  <p class="ui-menu-label">{{ group.name }}</p>
                  <div v-for="option in group.options" :key="`more:${option.providerId}:${option.modelId}`" class="model-row">
                    <button
                      type="button"
                      role="menuitemradio"
                      class="ui-menu-item model-option"
                      data-model-option
                      :aria-checked="isCurrent(option)"
                      :title="optionTitle(option)"
                      @click="select(option)"
                    >
                      <span class="model-option-head">
                        <span class="model-name">{{ option.name }}</span>
                        <Check v-if="isCurrent(option)" :size="15" class="model-option-check" aria-hidden="true" />
                      </span>
                      <span v-if="option.meta" class="model-option-meta">{{ option.meta }}</span>
                    </button>
                    <button
                      type="button"
                      class="ui-icon-button model-pin"
                      data-variant="ghost"
                      data-size="xs"
                      :aria-pressed="isPinned(option)"
                      :disabled="pinDisabled(option)"
                      :aria-label="pinLabel(option)"
                      v-tooltip="pinLabel(option)"
                      @click="togglePin(option)"
                    >
                      <Pin aria-hidden="true" :fill="isPinned(option) ? 'currentColor' : 'none'" />
                    </button>
                  </div>
                </template>
              </div>
            </div>
          </template>
        </template>
      </template>
      <hr class="ui-menu-separator">
      <div class="model-actions">
        <button v-if="model && connection.supports('provider.select') && connection.supports('provider.selection')" type="button" role="menuitem" class="ui-menu-item" :disabled="savingDefault || connection.phase !== 'connected'" @click="makeDefault"><Star aria-hidden="true" />{{ t("composer.setDefault") }}</button>
        <RouterLink class="ui-menu-item" role="menuitem" to="/settings/providers" @click="close"><Settings aria-hidden="true" />{{ t("composer.modelSettings") }}</RouterLink>
      </div>
      <div v-if="providers.length > 0" class="cc-choice-footer model-menu-footer" aria-hidden="true">
        <span v-if="!searching && quickOptions.length > 0" class="cc-choice-hint"><kbd class="ui-kbd">{{ quickOptions.length > 1 ? `1–${quickOptions.length}` : "1" }}</kbd>{{ t("quickReply.keys.pick") }}</span>
        <span class="cc-choice-hint"><kbd class="ui-kbd">↑</kbd><kbd class="ui-kbd">↓</kbd>{{ t("quickReply.keys.navigate") }}</span>
        <span v-if="!searching && (efforts.length > 0 || serviceTiers.length > 0 || boostAvailable)" class="cc-choice-hint"><kbd class="ui-kbd">→</kbd>{{ t("composer.modelKeys.submenu") }}</span>
        <span class="cc-choice-hint"><kbd class="ui-kbd">Esc</kbd>{{ t("composer.keyClose") }}</span>
      </div>
    </div>
  </details>
  <button
    v-if="selectable && models.available && effortSelectable && efforts.length > 0"
    type="button"
    class="ui-button effort-cycle-pill"
    data-variant="ghost"
    data-size="xs"
    :data-highest="highestEffort || undefined"
    :data-active="effort !== undefined || undefined"
    :disabled="disabled || !canCycleEffort"
    :aria-label="t('composer.cycleEffortHint', { current: effortValueLabel })"
    v-tooltip="withKeys(t('composer.cycleEffortHint', { current: effortValueLabel }), 'cycleEffort')"
    @click.stop="cycleEffort($event.shiftKey ? -1 : 1)"
  >
    <span v-if="effortBars.total > 1" class="effort-bars" aria-hidden="true">
      <span v-for="step in effortBars.total" :key="step" class="effort-bar" :data-filled="step <= effortBars.filled || undefined" />
    </span>
    <span>{{ effortValueLabel }}</span>
  </button>
  <details
    v-if="boostAvailable"
    ref="boostDetails"
    class="composer-popover boost-menu"
    :class="{ 'is-disabled': disabled || savingBoost }"
    @toggle="onBoostToggle"
  >
    <summary
      class="ui-button boost-trigger"
      data-variant="ghost"
      data-size="xs"
      :data-balanced="boostLevel === 'balanced' || undefined"
      :data-ultra="boostLevel === 'max' || undefined"
      :data-off="boostLevel === 'off' || undefined"
      aria-haspopup="menu"
      :tabindex="disabled || savingBoost ? -1 : undefined"
      :aria-disabled="disabled || savingBoost || undefined"
      :aria-label="boostPillTooltip"
      v-tooltip="boostPillTooltip"
    >
      <Zap v-if="boostLevel !== 'off'" :size="11" aria-hidden="true" />
      <span>{{ boostTriggerLabel }}</span>
      <ChevronDown class="boost-trigger-chevron" aria-hidden="true" />
    </summary>
    <div
      ref="boostContent"
      class="composer-popover-content is-end ui-popover boost-content"
      :style="boostContentStyle"
      role="menu"
      :aria-label="t('composer.intelligenceBoost')"
      @keydown="onBoostKey"
    >
      <p class="model-submenu-hint">{{ t("composer.boostHint") }}</p>
      <div class="model-submenu-list" role="group" :aria-label="t('composer.intelligenceBoost')">
        <button
          v-for="level in BOOST_LEVELS"
          :key="`bar-${level}`"
          type="button"
          role="menuitemradio"
          class="model-submenu-option"
          :aria-checked="boostLevel === level"
          :disabled="savingBoost"
          @click="chooseBoostLevel(level, 'boost')"
        >
          <span class="model-submenu-option-label">{{ boostLabel(level) }}</span>
          <span v-if="level === 'balanced'" class="model-submenu-badge" data-tone="neutral">{{ t("composer.effortRecommended") }}</span>
          <span v-else-if="level === 'max'" class="model-submenu-badge" data-tone="warning"><Zap aria-hidden="true" />{{ t("composer.boostUltraBadge") }}</span>
          <Check v-if="boostLevel === level" :size="15" class="model-submenu-check" aria-hidden="true" />
        </button>
      </div>
      <hr class="ui-menu-separator model-submenu-sep" aria-hidden="true">
      <RouterLink class="ui-menu-item model-submenu-settings" role="menuitem" to="/settings/agent" @click="closeBoost()">
        <Settings :size="14" aria-hidden="true" />
        <span>{{ t("composer.boostSettings") }}</span>
      </RouterLink>
    </div>
  </details>
  </div>
</template>

<style scoped>
.model-menu-group { display: inline-flex; min-width: 0; align-items: center; gap: 2px; }
.effort-cycle-pill { flex: none; padding-inline: 7px; border-radius: var(--radius-pill); color: var(--muted-foreground); font-size: var(--text-xs); font-weight: var(--weight-medium); gap: 4px; white-space: nowrap; }
.effort-cycle-pill[data-active] { background: var(--primary-soft); color: var(--primary-ink); }
.effort-cycle-pill[data-highest] { background: var(--warning-soft); color: color-mix(in oklab, var(--warning) 76%, var(--foreground)); }
.effort-bars { display: inline-flex; align-items: flex-end; gap: 1.5px; height: 9px; flex: none; }
.effort-bar { width: 2px; border-radius: 1px; background: color-mix(in oklab, currentcolor 26%, transparent); }
.effort-bar:nth-child(1) { height: 4px; }
.effort-bar:nth-child(2) { height: 6px; }
.effort-bar:nth-child(3) { height: 7.5px; }
.effort-bar:nth-child(4) { height: 9px; }
.effort-bar[data-filled] { background: currentcolor; }
.model-menu-footer { margin: var(--space-1) calc(-1 * var(--space-2)) calc(-1 * var(--space-2)); border-radius: 0 0 var(--radius-xl) var(--radius-xl); }
.boost-trigger { flex: none; padding-inline: 7px 6px; border-radius: var(--radius-pill); color: var(--muted-foreground); font-size: var(--text-xs); font-weight: var(--weight-medium); gap: 3px; white-space: nowrap; }
.boost-trigger[data-balanced] { background: var(--primary-soft); color: var(--primary-ink); }
.boost-trigger[data-ultra] { background: var(--warning-soft); color: color-mix(in oklab, var(--warning) 76%, var(--foreground)); }
.boost-trigger[data-off] { background: var(--muted); color: var(--muted-foreground); }
.boost-trigger-chevron { width: 11px; height: 11px; flex: none; opacity: .72; transition: transform var(--duration-press) var(--ease-out); }
.boost-menu[open] .boost-trigger-chevron { transform: rotate(180deg); }
.boost-content { display: flex; width: min(276px, calc(100vw - 24px)); max-width: none; flex-direction: column; padding: var(--space-3) var(--space-2); border-radius: var(--radius-xl); }
.model-match { padding: 0 1px; border-radius: 2px; background: var(--primary-soft); color: var(--primary-ink); }
.model-trigger { max-width: min(300px, 38vw); gap: 5px; padding-inline: 10px; border-radius: var(--radius-pill); color: var(--foreground); font-size: var(--text-sm); }
.model-trigger[data-trailing] { padding-inline: 10px 8px; }
.model-trigger-label { min-width: 0; overflow: hidden; font-weight: var(--weight-medium); line-height: 1.2; text-overflow: ellipsis; white-space: nowrap; }
.model-trigger-effort { display: inline-flex; flex: none; align-items: center; gap: 3px; color: var(--muted-foreground); font-size: var(--text-xs); font-weight: var(--weight-regular); line-height: 1.2; white-space: nowrap; }
.model-trigger-effort[data-highest] { color: color-mix(in oklab, var(--warning) 76%, var(--foreground)); }
.model-trigger-tier { flex: none; color: var(--muted-foreground); font-size: var(--text-xs); line-height: 1.2; white-space: nowrap; }
.model-submenu-value[data-ultra] { color: color-mix(in oklab, var(--warning) 76%, var(--foreground)); font-weight: var(--weight-medium); }
.model-submenu-sep { margin-block: var(--space-1); }
.model-submenu-settings { font-size: var(--text-sm); color: inherit; text-decoration: none; }
.model-trigger-chevron { width: 13px; height: 13px; flex: none; color: var(--muted-foreground); transition: transform var(--duration-press) var(--ease-out); }
.model-menu[open] .model-trigger { background: var(--hover); color: var(--foreground); }
.model-menu[open] .model-trigger-chevron { transform: rotate(180deg); }
.model-content { display: flex; width: min(320px, calc(100vw - 24px)); max-width: none; flex-direction: column; overflow: visible; border-radius: var(--radius-xl); padding: var(--space-2); }
.model-content .ui-menu-item { font-size: var(--text-base); }
.model-content .ui-menu-check { color: var(--primary); }
.model-list { display: flex; min-height: 0; max-height: min(320px, 40dvh); flex-direction: column; gap: 2px; overflow-y: auto; overscroll-behavior: contain; }
.model-search { flex: none; }
.model-row { display: flex; min-width: 0; align-items: stretch; gap: 2px; }
.model-option { display: flex; width: auto; min-width: 0; min-height: 44px; flex: 1 1 0; flex-direction: column; align-items: stretch; justify-content: center; gap: 2px; padding: 7px 10px; }
.model-option-head { display: flex; min-width: 0; align-items: center; gap: var(--space-2); }
.model-name { min-width: 0; flex: 1 1 auto; color: var(--foreground); font-weight: var(--weight-medium); overflow-wrap: anywhere; }
.model-option-check { flex: none; margin-left: auto; color: var(--primary); }
.model-option-key { flex: none; margin-left: auto; }
.model-option-meta { display: block; min-width: 0; overflow: hidden; color: var(--muted-foreground); font-family: var(--font-mono); font-size: var(--text-xs); font-variant-numeric: tabular-nums; text-overflow: ellipsis; white-space: nowrap; }
.model-pin { flex: none; align-self: center; color: var(--muted-foreground); opacity: 0; transition: opacity var(--duration-hover) ease, color var(--duration-hover) ease; }
.model-row:is(:hover, :focus-within) .model-pin,
.model-pin[aria-pressed="true"],
.model-pin:focus-visible { opacity: 1; }
.model-pin[aria-pressed="true"] { color: var(--primary-ink); }
.model-pin:hover:not(:disabled) { color: var(--foreground); }
.model-submenu-host { position: relative; min-width: 0; }
.model-submenu-trigger { justify-content: flex-start; }
.model-submenu-label { min-width: 0; overflow: hidden; color: var(--foreground); font-size: var(--text-md); text-overflow: ellipsis; white-space: nowrap; }
.model-submenu-value { flex: none; margin-left: auto; color: var(--muted-foreground); font-size: var(--text-xs); white-space: nowrap; }
.model-submenu-chevron { width: 14px; height: 14px; flex: none; color: var(--muted-foreground); transition: transform var(--duration-press) var(--ease-out), color var(--duration-hover) ease; }
.model-submenu-trigger:hover .model-submenu-chevron, .model-submenu-trigger[aria-expanded="true"] .model-submenu-chevron { color: currentcolor; }
.model-submenu-chevron.is-open { transform: rotate(90deg); }
.model-submenu-panel { position: absolute; top: calc(-1 * var(--space-2)); left: calc(100% + 14px); z-index: var(--z-popover); display: flex; width: 268px; max-height: min(360px, calc(100dvh - 32px)); flex-direction: column; overflow-y: auto; overscroll-behavior: contain; padding: var(--space-3) var(--space-2); border: 1px solid var(--border); border-radius: var(--radius-xl); background: var(--card); color: var(--card-foreground); box-shadow: var(--shadow-pop); }
.model-submenu-panel[data-placement="right"] { transform-origin: top left; --popover-enter-x: -6px; --popover-enter-y: 0; animation: ui-popover-in var(--duration-fast) var(--ease-spring) both; }
.model-submenu-panel[data-placement="left"] { right: calc(100% + 14px); left: auto; transform-origin: top right; --popover-enter-x: 6px; --popover-enter-y: 0; animation: ui-popover-in var(--duration-fast) var(--ease-spring) both; }
.model-submenu-panel[data-align="bottom"] { top: auto; bottom: calc(-1 * var(--space-2)); }
.model-submenu-panel[data-placement="right"][data-align="bottom"] { transform-origin: bottom left; }
.model-submenu-panel[data-placement="left"][data-align="bottom"] { transform-origin: bottom right; }
.model-submenu-panel[data-placement="inline"] { position: static; width: auto; margin: var(--space-1) 0 var(--space-2); transform: none; animation: ui-reveal-in var(--duration-hover) var(--ease-out) both; }
.model-submenu-panel::before { position: absolute; top: 0; bottom: 0; width: 14px; content: ""; }
.model-submenu-panel[data-placement="right"]::before { left: -14px; }
.model-submenu-panel[data-placement="left"]::before { right: -14px; }
.model-submenu-panel[data-placement="inline"]::before { display: none; }
.model-submenu-hint { margin: 0; padding: 0 var(--space-2) var(--space-2); color: var(--muted-foreground); font-size: var(--text-xs); line-height: var(--leading-snug); }
.model-submenu-list { display: flex; flex-direction: column; gap: 1px; }
.model-submenu-option { display: flex; width: 100%; min-width: 0; height: 34px; align-items: center; gap: var(--space-2); padding: 0 var(--space-2); border: 0; border-radius: var(--control-sm-radius); background: transparent; color: var(--foreground); font: inherit; font-size: var(--text-sm); line-height: 1.3; text-align: left; cursor: pointer; outline: none; transition: background-color var(--duration-hover) ease; }
.model-submenu-option:is(:hover, :focus-visible) { background: var(--hover); }
.model-submenu-option:active { background: var(--press); }
.model-submenu-option:is([aria-checked="true"]) { font-weight: var(--weight-medium); }
.model-submenu-option-label { min-width: 0; flex: 0 1 auto; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.model-submenu-badge { display: inline-flex; height: 18px; flex: none; align-items: center; justify-content: center; gap: 3px; padding: 0 6px; border-radius: var(--radius-pill); font-size: var(--text-2xs); font-weight: var(--weight-medium); line-height: 1.15; white-space: nowrap; }
.model-submenu-badge[data-tone="neutral"] { background: var(--muted); color: var(--muted-foreground); }
.model-submenu-badge[data-tone="warning"] { background: var(--warning-soft); color: color-mix(in oklab, var(--warning) 72%, var(--foreground)); }
.model-submenu-badge > svg { width: 11px; height: 11px; flex: none; }
.model-submenu-check { width: 15px; height: 15px; flex: none; margin-left: auto; color: var(--primary); }
.model-more-toggle > svg { width: 14px; height: 14px; margin-left: auto; transition: transform var(--duration-press) var(--ease-out); }
.model-more-toggle > svg[data-open] { transform: rotate(180deg); }
.model-more { display: flex; min-height: 0; max-height: min(280px, 38dvh); flex-direction: column; animation: ui-reveal-in var(--duration-hover) var(--ease-out) both; }
.model-more-list { display: flex; min-height: 0; max-height: min(280px, 38dvh); flex: 1; flex-direction: column; gap: 2px; overflow-y: auto; overscroll-behavior: contain; }
.model-content[data-more-open] .model-pinned { max-height: min(120px, 16dvh); }
.model-content[data-more-open] .model-list:not(.model-pinned) { max-height: min(160px, 20dvh); }
.model-content[data-more-open] .model-more,
.model-content[data-more-open] .model-more-list { max-height: min(220px, 26dvh); }
.model-actions a { color: inherit; text-decoration: none; }
@media (hover: none) { .model-pin { opacity: 1; } }
@media (prefers-reduced-motion: reduce) {
  .model-more-chevron, .model-submenu-chevron, .model-trigger-chevron, .boost-trigger-chevron, .model-pin { transition: none; }
  .model-submenu-panel, .model-more { animation: none; }
}
@container composer (max-width: 480px) {
  .model-menu, .boost-menu { position: static; }
  .model-menu > .model-content, .boost-menu > .boost-content { right: 0; left: 0; width: auto; max-width: none; transform-origin: bottom center; }
}
</style>
