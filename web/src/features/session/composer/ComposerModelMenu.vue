<script setup lang="ts">
import { computed, nextTick, onActivated, onBeforeUnmount, onDeactivated, onMounted, ref, useId, watch } from "vue"
import { useI18n } from "vue-i18n"
import { RouterLink } from "vue-router"
import { Check, ChevronDown, LoaderCircle, Pin, Search, Settings, Star, TriangleAlert } from "lucide-vue-next"
import { adopt, onStoredElsewhere } from "../../../stores/storage-sync"
import type { ModelId, ProviderModel } from "../../../rpc/protocol"
import { useModelsStore } from "../../../stores/models"
import { useConnectionStore } from "../../../stores/connection"
import { useToastStore } from "../../../stores/toast"
import { withKeys } from "../../../app/shortcuts"
import { moveInMenu } from "../../../components/menu-keys"
import { clampPopoverX } from "../../../components/popover-clamp"
import { formatModelPriceMeta, formatModelPriceTooltip, type ModelPriceLabels } from "./model-meta"

/**
 * The model picker: the current provider's models, numbered for the keyboard,
 * then the inline reasoning-effort control and the other providers' models under
 * More, then the default-model and settings actions. When the model cannot be
 * changed (no provider methods, or no `session.model.update` on this connection)
 * it only names the current model.
 */
type Option = { providerId: string; providerName: string; modelId: string; name: string; efforts: string[]; meta?: string; model: ProviderModel }
type PinnedModel = { providerId: string; modelId: string }

/** How many of the current provider's models the menu lists with number keys. */
const PRIMARY = 9
const PINNED_MAX = 5
const PINNED_STORAGE_KEY = "lacus-web.composer.pinned-models.v1"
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
const emit = defineEmits<{ select: [model: ModelId]; effort: [effort: string | undefined]; serviceTier: [tier: string | undefined] }>()
const { t } = useI18n()
const models = useModelsStore()
const connection = useConnectionStore()
const savingDefault = ref(false)
const details = ref<HTMLDetailsElement>()
const content = ref<HTMLElement>()
const id = useId()
const query = ref("")
const moreOpen = ref(false)
const moreSearch = ref<HTMLInputElement>()
const pinned = ref<PinnedModel[]>(readPinnedModels())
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
onMounted(attachResize)
onActivated(attachResize)
onDeactivated(() => {
  detachResize()
  close()
})
let stopPinnedSync: (() => void) | undefined
onBeforeUnmount(() => {
  detachResize()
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
const searchResults = computed(() => needle.value === "" ? [] : options.value.filter((option) => [option.name, option.modelId, option.providerName].some((value) => value.toLocaleLowerCase().includes(needle.value))))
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

async function toggleMore(): Promise<void> {
  moreOpen.value = !moreOpen.value
  if (!moreOpen.value) return
  await nextTick()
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
  if (details.value?.open !== true) {
    shiftX.value = 0
    return
  }
  if (models.providers === undefined) await models.load()
  await nextTick()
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

/** Number keys pick a listed model; Escape closes the menu. */
function onKey(event: KeyboardEvent, fromInput = false): void {
  if (event.defaultPrevented) return
  if (event.isComposing || event.keyCode === 229 || event.metaKey || event.ctrlKey || event.altKey) return
  if (event.key === "Escape") {
    event.preventDefault?.()
    if (query.value !== "") {
      query.value = ""
      return
    }
    close()
    details.value?.querySelector("summary")?.focus()
    return
  }
  const menu = content.value ?? event.currentTarget as HTMLElement | undefined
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
  if (!Number.isInteger(number) || number < 1 || query.value.trim() !== "") return
  if (number <= pinnedOptions.value.length) {
    event.preventDefault?.()
    select(pinnedOptions.value[number - 1]!)
    return
  }
  if (pinnedOptions.value.length === 0 && number <= primary.value.length) {
    event.preventDefault?.()
    select(primary.value[number - 1]!)
  }
}

function onSearchInputKey(event: KeyboardEvent): void {
  if (typeof event.stopPropagation === "function") event.stopPropagation()
  onKey(event, true)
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
      <span v-if="effortLabel" class="ui-badge model-trigger-effort" data-size="sm" data-tone="primary"><TriangleAlert v-if="highestEffort" aria-hidden="true" />{{ effortLabel }}</span>
      <span v-if="tierBadge" class="ui-badge model-trigger-tier" data-size="sm" data-tone="primary">{{ tierBadge }}</span>
    </summary>
    <div ref="content" class="composer-popover-content ui-popover model-content" :style="contentStyle" role="menu" :aria-label="t('composer.command.models')" @keydown="onKey">
      <p v-if="models.providers === undefined && !models.error" class="menu-empty"><LoaderCircle class="is-spinning" aria-hidden="true" />{{ t("composer.modelLoading") }}</p>
      <p v-else-if="models.error && providers.length === 0" class="menu-empty">
        <button type="button" class="ui-button" data-variant="danger-ghost" data-size="sm" @click="models.load()">{{ t("composer.modelLoadRetry") }}</button>
      </p>
      <template v-else>
        <label v-if="showSearch" class="ui-menu-search model-search">
          <Search aria-hidden="true" />
          <input ref="moreSearch" v-model="query" type="text" :placeholder="t('composer.searchModels')" :aria-label="t('composer.searchModels')" @keydown="onSearchInputKey">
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
                  <span class="model-name">{{ option.name }}</span>
                  <span v-if="option.meta" class="model-option-meta">{{ option.meta }}</span>
                  <Check v-if="isCurrent(option)" class="ui-menu-check" aria-hidden="true" />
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
                  <span class="model-name">{{ option.name }}</span>
                  <span v-if="option.meta" class="model-option-meta">{{ option.meta }}</span>
                  <Check v-if="isCurrent(option)" class="ui-menu-check" aria-hidden="true" />
                  <kbd v-else class="ui-menu-meta">{{ index + 1 }}</kbd>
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
            <div v-for="(option, index) in primary" :key="`primary:${option.providerId}:${option.modelId}`" class="model-row">
              <button
                type="button"
                role="menuitemradio"
                class="ui-menu-item model-option"
                data-model-option
                :aria-checked="isCurrent(option)"
                :title="optionTitle(option)"
                :aria-keyshortcuts="pinnedOptions.length === 0 ? String(index + 1) : undefined"
                @click="select(option)"
              >
                <span class="model-name">{{ option.name }}</span>
                <span v-if="option.meta" class="model-option-meta">{{ option.meta }}</span>
                <Check v-if="isCurrent(option)" class="ui-menu-check" aria-hidden="true" />
                <kbd v-else-if="pinnedOptions.length === 0" class="ui-menu-meta">{{ index + 1 }}</kbd>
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
            <div class="model-effort">
              <p class="ui-menu-label model-effort-label">
                <span>{{ t("composer.reasoningEffort") }}</span>
                <TriangleAlert v-if="highestEffort" aria-hidden="true" />
              </p>
              <div class="ui-segmented model-effort-control" role="group" :aria-label="t('composer.reasoningEffort')">
                <button type="button" role="menuitemradio" :aria-checked="effort === undefined" @click="chooseEffort(undefined)">{{ t("composer.effortDefault") }}</button>
                <button v-for="choice in efforts" :key="choice" type="button" role="menuitemradio" :aria-checked="effort === choice" v-tooltip="choice === 'max' || choice === 'ultra' ? t('composer.effortHighestWarning') : undefined" @click="chooseEffort(choice)">
                  {{ label(choice) }}
                </button>
              </div>
              <p class="model-effort-hint">{{ t("composer.effortHint") }}</p>
            </div>
          </template>
          <template v-if="serviceTiers.length">
            <hr class="ui-menu-separator">
            <div class="model-effort">
              <p class="ui-menu-label model-effort-label">
                <span>{{ t("composer.serviceTier") }}</span>
              </p>
              <div class="ui-segmented model-effort-control" role="group" :aria-label="t('composer.serviceTier')">
                <button v-for="tier in serviceTiers" :key="tier" type="button" role="menuitemradio" :aria-checked="tierActive(tier)" @click="chooseServiceTier(tier)">
                  {{ tierLabel(tier) }}
                </button>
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
                <input ref="moreSearch" v-model="query" type="text" :placeholder="t('composer.searchModels')" :aria-label="t('composer.searchModels')" @keydown="onSearchInputKey">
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
                      <span class="model-name">{{ option.name }}</span>
                      <span v-if="option.meta" class="model-option-meta">{{ option.meta }}</span>
                      <Check v-if="isCurrent(option)" class="ui-menu-check" aria-hidden="true" />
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
    </div>
  </details>
</template>

<style scoped>
.model-trigger { max-width: min(300px, 36vw); }
.model-trigger-label { min-width: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.model-trigger-effort { flex: none; gap: 3px; }
.model-trigger-effort > svg { width: 12px; height: 12px; }
.model-trigger-effort > svg { color: color-mix(in oklab, var(--warning) 72%, var(--foreground)); }
.model-trigger-tier { flex: none; }
.model-menu[open] .model-trigger { background: var(--press); color: var(--foreground); }
.model-name { min-width: 0; flex: 1 1 auto; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.model-option-meta { flex: none; color: var(--muted-foreground); font-family: var(--font-mono); font-size: var(--text-2xs); font-variant-numeric: tabular-nums; white-space: nowrap; }
.model-content { display: flex; width: 248px; max-height: min(560px, calc(100dvh - 84px)); flex-direction: column; overflow-y: auto; overscroll-behavior: contain; border-radius: var(--radius-xl); padding: var(--space-1) var(--space-2); }
.model-content .ui-menu-item { font-size: var(--text-base); }
.model-content .ui-menu-check { color: var(--info); }
.model-list { display: flex; max-height: min(320px, 40dvh); flex-direction: column; gap: 2px; overflow-y: auto; }
.model-search { flex: none; }
.model-row { display: flex; min-width: 0; align-items: center; gap: 1px; }
.model-option { min-width: 0; flex: 1 1 auto; }
.model-pin { flex: none; color: var(--muted-foreground); }
.model-pin[aria-pressed="true"] { color: var(--primary-ink); }
.model-pin:hover:not(:disabled) { color: var(--foreground); }
.model-effort { display: grid; gap: var(--space-1); padding: var(--space-1) var(--space-2) var(--space-2); }
.model-effort-label { display: flex; align-items: center; gap: var(--space-1); margin: 0; padding: 0; }
.model-effort-label > svg { width: 12px; height: 12px; flex: none; color: color-mix(in oklab, var(--warning) 72%, var(--foreground)); }
.model-effort-control { display: flex; width: 100%; height: auto; flex-wrap: wrap; gap: 2px; padding: 2px; }
.model-effort-control > button { min-width: 0; height: var(--control-xs); flex: 1 1 auto; padding: 0 var(--space-2); font-size: var(--text-xs); white-space: nowrap; }
.model-effort-hint { margin: 0; color: var(--muted-foreground); font-size: var(--text-xs); line-height: var(--leading-snug); }
.model-more-toggle > svg { width: 14px; height: 14px; margin-left: auto; transition: transform var(--duration-press) var(--ease-out); }
.model-more-toggle > svg[data-open] { transform: rotate(180deg); }
.model-more { display: flex; min-height: 0; max-height: min(280px, 38dvh); flex-direction: column; }
.model-more-list { display: flex; min-height: 0; flex: 1; flex-direction: column; gap: 2px; overflow-y: auto; }
.model-actions a { color: inherit; text-decoration: none; }
@media (prefers-reduced-motion: reduce) {
  .model-more-chevron { transition: none; }
}
@container composer (max-width: 480px) {
  .model-menu { position: static; }
  .model-menu > .model-content { right: 0; left: 0; width: auto; max-width: none; transform-origin: bottom center; }
}
</style>
