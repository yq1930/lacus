<script setup lang="ts">
import { computed, nextTick, onBeforeUnmount, onMounted, ref, useId } from "vue"
import { useI18n } from "vue-i18n"
import { RouterLink } from "vue-router"
import { Check, ChevronDown, LoaderCircle, Search, Settings, Star, TriangleAlert } from "lucide-vue-next"
import type { ModelId } from "../../../rpc/protocol"
import { useModelsStore } from "../../../stores/models"
import { useConnectionStore } from "../../../stores/connection"
import { useToastStore } from "../../../stores/toast"
import { withKeys } from "../../../app/shortcuts"
import { moveInMenu } from "../../../components/menu-keys"
import { clampPopoverX } from "../../../components/popover-clamp"

/**
 * The model picker: the current provider's models, numbered for the keyboard,
 * then the inline reasoning-effort control and the other providers' models under
 * More, then the default-model and settings actions. When the model cannot be
 * changed (no provider methods, or no `session.model.update` on this connection)
 * it only names the current model.
 */
type Option = { providerId: string; providerName: string; modelId: string; name: string; efforts: string[] }

/** How many of the current provider's models the menu lists with number keys. */
const PRIMARY = 9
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
const moreOpen = ref(false)
const moreSearch = ref<HTMLInputElement>()
const shiftX = ref(0)
const contentStyle = computed(() => shiftX.value === 0 ? undefined : { translate: `${shiftX.value}px 0` })
const onResize = () => {
  if (details.value?.open === true) shiftX.value = clampPopoverX(content.value)
}
onMounted(() => { if (typeof window !== "undefined") window.addEventListener?.("resize", onResize) })
onBeforeUnmount(() => { if (typeof window !== "undefined") window.removeEventListener?.("resize", onResize) })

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
  shiftX.value = 0
  if (details.value) details.value.open = false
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
  const selected = content.value.querySelector<HTMLElement>('[role="menuitemradio"][aria-checked="true"]')
  const first = content.value.querySelector<HTMLElement>('[role="menuitemradio"]')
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
function onKey(event: KeyboardEvent): void {
  if (event.defaultPrevented) return
  if (event.isComposing || event.keyCode === 229 || event.metaKey || event.ctrlKey || event.altKey) return
  if (event.key === "Escape") {
    event.preventDefault()
    close()
    details.value?.querySelector("summary")?.focus()
    return
  }
  if (moveInMenu(event, event.currentTarget as HTMLElement)) return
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
    <div ref="content" class="composer-popover-content ui-popover model-content" :style="contentStyle" role="menu" :aria-label="t('composer.command.models')" @keydown="onKey">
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
            @click="select(option)"
          >
            <span class="model-name">{{ option.name }}</span>
            <Check v-if="isCurrent(option)" class="ui-menu-check" aria-hidden="true" />
            <kbd v-else class="ui-menu-meta">{{ index + 1 }}</kbd>
          </button>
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
            <label class="ui-menu-search">
              <Search aria-hidden="true" />
              <input ref="moreSearch" v-model="query" type="text" :placeholder="t('composer.searchModels')" :aria-label="t('composer.searchModels')">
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
.model-trigger-effort { display: inline-flex; flex: none; align-items: center; gap: var(--space-1); color: var(--muted-foreground); }
.model-trigger-effort > svg { width: 12px; height: 12px; }
.model-trigger-effort > svg { color: var(--warning); }
.model-menu[open] .model-trigger { background: var(--press); color: var(--foreground); }
.model-name { min-width: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.model-content { display: flex; width: 248px; max-height: min(560px, calc(100dvh - 84px)); flex-direction: column; overflow-y: auto; overscroll-behavior: contain; border-radius: var(--radius-xl); padding: var(--space-1) var(--space-2); }
.model-content .ui-menu-item { font-size: var(--text-base); }
.model-content .ui-menu-check { color: var(--info); }
.model-list { display: flex; max-height: min(320px, 40dvh); flex-direction: column; gap: 2px; overflow-y: auto; }
.model-effort { display: grid; gap: var(--space-1); padding: var(--space-1) var(--space-2) var(--space-2); }
.model-effort-label { display: flex; align-items: center; gap: var(--space-1); margin: 0; padding: 0; }
.model-effort-label > svg { width: 12px; height: 12px; flex: none; color: var(--warning); }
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
