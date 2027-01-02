<script setup lang="ts">
import { computed, nextTick, onBeforeUnmount, onDeactivated, ref, watch } from "vue"
import { useI18n } from "vue-i18n"
import { LoaderCircle, RotateCcw, Search, Square, SquareCheck } from "lucide-vue-next"
import { useDialogImeGuard } from "../../../components/dialog-ime"
import { moveInMenu } from "../../../components/menu-keys"
import { useModelsStore } from "../../../stores/models"
import { useToastStore } from "../../../stores/toast"
import { modelChoices, sameModel, type ModelChoice, type TurnRetry } from "../rewind"

/**
 * A turn's Retry (file-rewind.md §11): the message that started the turn sent again in a fork before
 * it, as Claude's Retry does, with the model it has or another the operator picks, as ChatGPT's
 * Switch model does; when files changed since, the operator can have them undone first.
 * `promptKey` is the row key of that message.
 */
const props = defineProps<{ retry: TurnRetry; promptKey: string }>()
const { t } = useI18n()
const models = useModelsStore()
const toast = useToastStore()
const trigger = ref<HTMLButtonElement>()
const dialog = ref<HTMLDialogElement>()
const menu = ref<HTMLElement>()
const search = ref<HTMLInputElement>()
const expanded = ref(false)
const left = ref(0)
const top = ref(0)
const query = ref("")
const ime = useDialogImeGuard()
/** How many files changed since the message can be undone; undefined while it is read. */
const restorable = ref<number>()
const restoreCode = ref(false)
const busy = ref(false)
let reading = 0
let unmounted = false
/** Where the button was when the menu opened, which the menu keeps to as what it holds loads. */
let anchor: DOMRect | undefined

/** The menu's width, which its placement keeps inside the window. */
const WIDTH = 272
/** The gap between the button and the menu, and the least room the menu leaves at the window's edges. */
const GAP = 4
const EDGE = 8
/** Past this many models the list gets a search field. */
const SEARCH_FROM = 8
const width = ref(WIDTH)

const choices = computed(() => modelChoices(models.providers ?? [], props.retry.model))
const current = computed(() => choices.value.find((choice) => sameModel(choice, props.retry.model)))
const currentName = computed(() => current.value?.name ?? props.retry.model?.modelId)
const others = computed(() => choices.value.filter((choice) => !sameModel(choice, props.retry.model)))
const providerCount = computed(() => new Set(others.value.map((choice) => choice.providerId)).size)
const shown = computed(() => {
  const wanted = query.value.trim().toLocaleLowerCase()
  return wanted === "" ? others.value : others.value.filter((choice) => `${choice.name} ${choice.modelId} ${choice.providerName}`.toLocaleLowerCase().includes(wanted))
})
/** The shown models in runs by provider, each run headed by its name where several providers show. */
const groups = computed(() => {
  const runs: { providerId: string; name: string; models: ModelChoice[] }[] = []
  for (const choice of shown.value) {
    const last = runs.at(-1)
    if (last?.providerId === choice.providerId) last.models.push(choice)
    else runs.push({ providerId: choice.providerId, name: choice.providerName, models: [choice] })
  }
  return runs
})

function close(): void {
  if (typeof window !== "undefined") window.removeEventListener?.("resize", close)
  dialog.value?.close()
  expanded.value = false
}

function onClosed(): void {
  if (typeof window !== "undefined") window.removeEventListener?.("resize", close)
  expanded.value = false
}

async function open(): Promise<void> {
  const element = dialog.value
  anchor = trigger.value?.getBoundingClientRect()
  if (!element || !anchor || busy.value) return
  query.value = ""
  ime.composing.value = false
  restoreCode.value = false
  restorable.value = undefined
  const asked = ++reading
  props.retry.restorable(props.promptKey)
    .then((count) => { if (asked === reading) restorable.value = count })
    .catch(() => { if (asked === reading) restorable.value = 0 })
  if (models.providers === undefined && models.available) void models.load()
  const viewportWidth = typeof window !== "undefined" && typeof window.innerWidth === "number" && window.innerWidth > 0 ? window.innerWidth : WIDTH + 2 * EDGE
  width.value = Math.max(0, Math.min(WIDTH, viewportWidth - 2 * EDGE))
  left.value = Math.max(EDGE, Math.min(anchor.left, Math.max(EDGE, viewportWidth - width.value - EDGE)))
  top.value = anchor.bottom + GAP
  if (!element.open) element.showModal()
  expanded.value = true
  if (typeof window !== "undefined") window.addEventListener?.("resize", close)
  await nextTick()
  if (!expanded.value || !element.open) return
  place()
  element.querySelector<HTMLButtonElement>("[role^='menuitem']")?.focus()
}

/**
 * Below the button, or above it when only that side has room. When neither has, the side with more,
 * with the menu kept to it and its models scrolling, so the menu never covers its own button.
 */
function place(): void {
  const element = dialog.value
  if (!element || !anchor || !expanded.value) return
  if (element.style) element.style.maxHeight = ""
  const height = element.offsetHeight
  const viewportHeight = typeof window !== "undefined" && typeof window.innerHeight === "number" && window.innerHeight > 0 ? window.innerHeight : EDGE * 2 + height
  const below = viewportHeight - EDGE - anchor.bottom - GAP
  const above = anchor.top - GAP - EDGE
  const downward = height <= below || (height > above && below >= above)
  const maxRoom = Math.max(0, viewportHeight - 2 * EDGE)
  const room = Math.min(maxRoom, Math.max(120, downward ? below : above))
  if (element.style) element.style.maxHeight = `${room}px`
  const wanted = downward ? anchor.bottom + GAP : anchor.top - GAP - Math.min(height, room)
  top.value = Math.max(EDGE, Math.min(wanted, Math.max(EDGE, viewportHeight - EDGE - Math.min(height, room))))
}
// The count of files and the models arrive after the menu opens, and it grows with them.
watch([restorable, () => models.providers, query], () => void nextTick(place))

function onKey(event: KeyboardEvent): void {
  if (ime.active(event)) return
  const element = menu.value
  const field = search.value
  if (!element) return
  if (!field) {
    moveInMenu(event, element)
    return
  }
  // With a search field, ↑/↓ pass through it in its place between the retry items and the models,
  // and a letter typed on an item goes to it, as in a menu that filters as one types.
  if (event.key === "ArrowDown" || event.key === "ArrowUp") {
    const stops = [...element.querySelectorAll<HTMLElement>("[role^='menuitem'], input")]
    const at = stops.indexOf(event.target as HTMLElement)
    const down = event.key === "ArrowDown"
    const next = at < 0 ? (down ? 0 : stops.length - 1) : (at + (down ? 1 : -1) + stops.length) % stops.length
    event.preventDefault()
    stops[next]?.focus()
  } else if (event.target !== field && event.key.length === 1 && event.key !== " " && !event.metaKey && !event.ctrlKey && !event.altKey) {
    field.focus()
  } else {
    moveInMenu(event, element)
  }
}

/** Enter in the search field retries with the first model it leaves, unless an input method is composing. */
function pickFirst(event: KeyboardEvent): void {
  if (ime.active(event)) {
    event.preventDefault()
    return
  }
  const first = shown.value[0]
  if (first === undefined) return
  event.preventDefault()
  void run(first)
}

function onClick(event: MouseEvent): void {
  event.stopPropagation?.()
  const element = dialog.value
  if (!element || event.target !== element) return
  const box = typeof element.getBoundingClientRect === "function" ? element.getBoundingClientRect() : undefined
  if (box !== undefined && box.width > 0 && box.height > 0) {
    if (event.clientX < box.left || event.clientX > box.right || event.clientY < box.top || event.clientY > box.bottom) {
      event.preventDefault?.()
      close()
    }
    return
  }
  event.preventDefault?.()
  close()
}

async function run(model: ModelChoice | undefined): Promise<void> {
  if (busy.value) return
  busy.value = true
  close()
  try {
    await props.retry.run(props.promptKey, model, restoreCode.value)
  } catch (cause) {
    if (!unmounted) toast.push({ tone: "danger", title: t("retry.failed"), description: cause instanceof Error ? cause.message : String(cause) })
  } finally {
    if (!unmounted) busy.value = false
  }
}

onBeforeUnmount(() => {
  unmounted = true
  ++reading
  close()
})
onDeactivated(close)
</script>

<template>
  <button ref="trigger" class="ui-icon-button" data-variant="ghost" data-size="sm" type="button" aria-haspopup="menu" :aria-expanded="expanded" :disabled="busy" v-tooltip="t('timeline.retryTurn')" :aria-label="t('timeline.retryTurn')" @click.stop="open">
    <LoaderCircle v-if="busy" class="is-spinning" aria-hidden="true" />
    <RotateCcw v-else aria-hidden="true" />
  </button>
  <dialog ref="dialog" class="retry-menu ui-popover" :style="{ left: `${left}px`, top: `${top}px`, width: `${width}px` }" :aria-label="t('retry.again')" @cancel="ime.cancel($event, close)" @compositionstart="ime.onCompositionStart" @compositionend="ime.onCompositionEnd" @close="onClosed" @click.stop="onClick" @contextmenu.prevent.stop="$event.target === dialog && close()">
    <div v-if="expanded" ref="menu" role="menu" :aria-label="t('retry.again')" @keydown="onKey">
      <button type="button" role="menuitem" class="ui-menu-item" @click="run(undefined)">
        <RotateCcw aria-hidden="true" />
        <span>{{ t("retry.again") }}</span>
        <span v-if="currentName" class="retry-current" :title="currentName">{{ currentName }}</span>
      </button>
      <button v-if="restorable !== undefined && restorable > 0" type="button" role="menuitemcheckbox" class="ui-menu-item" :aria-checked="restoreCode" @click="restoreCode = !restoreCode">
        <SquareCheck v-if="restoreCode" aria-hidden="true" />
        <Square v-else aria-hidden="true" />
        <span>{{ t("retry.restore", { count: restorable }, restorable) }}</span>
      </button>
      <template v-if="models.available">
        <hr class="ui-menu-separator">
        <p class="ui-menu-label">{{ t("retry.withModel") }}</p>
        <label v-if="others.length > SEARCH_FROM" class="ui-menu-search">
          <Search aria-hidden="true" />
          <input ref="search" v-model="query" type="text" :placeholder="t('retry.searchModels')" :aria-label="t('retry.searchModels')" @compositionstart="ime.onCompositionStart" @compositionend="ime.onCompositionEnd" @blur="ime.composing.value = false" @keydown.enter="pickFirst">
        </label>
        <div class="retry-models">
          <p v-if="models.providers === undefined && !models.error" class="menu-empty"><LoaderCircle class="is-spinning" aria-hidden="true" />{{ t("composer.modelLoading") }}</p>
          <p v-else-if="shown.length === 0" class="menu-empty">{{ t(others.length === 0 ? "retry.noModels" : "composer.noModels") }}</p>
          <template v-for="group in groups" :key="group.providerId">
            <p v-if="providerCount > 1" class="retry-provider">{{ group.name }}</p>
            <button v-for="choice in group.models" :key="`${choice.providerId}:${choice.modelId}`" type="button" role="menuitem" class="ui-menu-item" :title="`${choice.name} · ${choice.providerName}`" @click="run(choice)">
              <span>{{ choice.name }}</span>
            </button>
          </template>
        </div>
      </template>
    </div>
  </dialog>
</template>

<style scoped>
.retry-menu { position: fixed; max-width: calc(100vw - 16px); max-height: calc(100vh - 16px); margin: 0; padding: var(--space-1); overflow-y: auto; }
.retry-menu[open], .retry-menu [role="menu"] { display: flex; flex-direction: column; min-height: 0; }
.retry-menu [role="menu"] > :not(.retry-models) { flex: none; }
.retry-menu::backdrop { background: transparent; }
.retry-current { min-width: 0; max-width: 45%; margin-left: auto; overflow: hidden; color: var(--muted-foreground); font-size: var(--text-xs); text-overflow: ellipsis; white-space: nowrap; }
.retry-models { min-height: 0; max-height: min(320px, 50vh); overflow-y: auto; }
.retry-provider { margin: 0; padding: 6px var(--space-2) 2px; color: var(--muted-foreground); font-size: var(--text-xs); }
</style>
