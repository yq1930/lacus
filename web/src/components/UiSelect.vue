<script lang="ts">
export type UiSelectOption = {
  value: string
  label: string
  disabled?: boolean
  description?: string
  meta?: string
}

export type UiSelectGroup = {
  label: string
  options: readonly UiSelectOption[]
}

export type UiSelectEntry = UiSelectOption | UiSelectGroup
</script>

<script setup lang="ts">
import { computed, nextTick, onBeforeUnmount, onDeactivated, ref, useId } from "vue"
import { useI18n } from "vue-i18n"
import { Check, ChevronDown, Search } from "lucide-vue-next"
import { useDialogImeGuard } from "./dialog-ime"

defineOptions({ inheritAttrs: false })

const props = withDefaults(defineProps<{
  modelValue?: string
  options: readonly UiSelectEntry[]
  id?: string
  size?: "xs" | "sm" | "md" | "lg"
  disabled?: boolean
  placeholder?: string
  searchable?: boolean
  searchPlaceholder?: string
  emptyText?: string
  title?: string
  ariaLabel?: string
  ariaLabelledby?: string
  ariaDescribedby?: string
  ariaBusy?: boolean
  placement?: "start" | "end"
}>(), {
  size: "md",
  disabled: false,
  ariaBusy: false,
  placement: "start",
})

const emit = defineEmits<{
  "update:modelValue": [value: string]
  change: [value: string]
}>()

const uid = useId()
const listId = computed(() => `${props.id ?? uid}-listbox`)

let translate: ((key: string) => string) | undefined
try {
  const i18n = useI18n()
  if (typeof i18n?.t === "function") {
    const t = i18n.t
    translate = (key) => String(t(key))
  }
} catch {
  translate = undefined
}
function text(key: "ui.searchOptions" | "ui.noOptions", fallback: string): string {
  const value = translate?.(key)
  return value !== undefined && value !== "" && value !== key ? value : fallback
}

const isGroup = (entry: UiSelectEntry): entry is UiSelectGroup => "options" in entry
const allOptions = computed<UiSelectOption[]>(() => props.options.flatMap((entry) => isGroup(entry) ? entry.options : [entry]))
const showSearch = computed(() => props.searchable ?? allOptions.value.length >= 10)
const searchLabel = computed(() => props.searchPlaceholder ?? text("ui.searchOptions", "Search options"))
const emptyLabel = computed(() => props.emptyText ?? text("ui.noOptions", "No options"))
const selected = computed(() => allOptions.value.find((option) => option.value === props.modelValue))
const triggerTitle = computed(() => props.title ?? selected.value?.label ?? props.placeholder)

const query = ref("")
const ime = useDialogImeGuard()
const composing = ime.composing
const filtered = computed<UiSelectEntry[]>(() => {
  const needle = query.value.trim().toLocaleLowerCase()
  if (!showSearch.value || needle === "") return [...props.options]
  const fits = (option: UiSelectOption) => [option.label, option.description ?? "", option.meta ?? "", option.value].some((value) => value.toLocaleLowerCase().includes(needle))
  const list: UiSelectEntry[] = []
  for (const entry of props.options) {
    if (isGroup(entry)) {
      const options = entry.options.filter(fits)
      if (options.length > 0) list.push({ ...entry, options })
    } else if (fits(entry)) {
      list.push(entry)
    }
  }
  return list
})

type Row = { kind: "group"; key: string; label: string } | { kind: "option"; key: string; option: UiSelectOption }
const rows = computed<Row[]>(() => {
  const list: Row[] = []
  for (const entry of filtered.value) {
    if (isGroup(entry)) {
      list.push({ kind: "group", key: `group:${list.length}:${entry.label}`, label: entry.label })
      for (const option of entry.options) list.push({ kind: "option", key: `option:${list.length}:${option.value}`, option })
    } else {
      list.push({ kind: "option", key: `option:${list.length}:${entry.value}`, option: entry })
    }
  }
  return list
})

const trigger = ref<HTMLButtonElement>()
const dialog = ref<HTMLDialogElement>()
const searchInput = ref<HTMLInputElement>()
/** Teleport modal listbox out of ancestor `<label>` and parent `<dialog>` in real browsers while keeping Node custom-renderer tests inline. */
const teleportTarget = typeof document !== "undefined" && typeof document.body?.appendChild === "function" ? document.body : undefined
const expanded = ref(false)
const above = ref(false)
const left = ref(0)
const top = ref(0)
const width = ref(180)
const minWidth = ref(0)
const menuStyle = computed(() => ({
  left: `${left.value}px`,
  top: `${top.value}px`,
  width: `${width.value}px`,
  minWidth: `${minWidth.value}px`,
}))

function optionDisabled(element: HTMLElement): boolean {
  const node = element as unknown as { disabled?: unknown; props?: Record<string, unknown>; hasAttribute?: (name: string) => boolean }
  return node.disabled === true || node.disabled === ""
    || node.props?.disabled === true || node.props?.disabled === ""
    || (typeof node.hasAttribute === "function" && node.hasAttribute("disabled"))
}
function optionElements(): HTMLElement[] {
  const element = dialog.value
  if (!element || typeof element.querySelectorAll !== "function") return []
  return [...element.querySelectorAll<HTMLElement>('[role="option"]')]
}
function enabledOptions(): HTMLElement[] {
  return optionElements().filter((option) => !optionDisabled(option))
}
function optionValue(element: HTMLElement): string | undefined {
  const node = element as unknown as { dataset?: Record<string, string>; props?: Record<string, unknown>; getAttribute?: (name: string) => string | null }
  return node.dataset?.value ?? (node.props?.["data-value"] as string | undefined) ?? (typeof node.getAttribute === "function" ? node.getAttribute("data-value") ?? undefined : undefined)
}
function optionElementText(element: HTMLElement): string {
  const node = element as unknown as { textContent?: string; text?: string; children?: unknown[] }
  if (typeof node.textContent === "string" && node.textContent !== "") return node.textContent
  if (typeof node.text === "string" && node.text !== "") return node.text
  return Array.isArray(node.children) ? node.children.map((child) => optionElementText(child as HTMLElement)).join("") : ""
}
function focusOption(element: HTMLElement | undefined): void {
  if (element && typeof element.focus === "function") element.focus()
}

async function open(): Promise<void> {
  if (props.disabled || expanded.value) return
  const element = dialog.value
  if (!element || element.isConnected === false) return
  const win = typeof window !== "undefined" ? window : undefined
  const viewportWidth = typeof win?.innerWidth === "number" && win.innerWidth > 0 ? win.innerWidth : 1024
  const viewportHeight = typeof win?.innerHeight === "number" && win.innerHeight > 0 ? win.innerHeight : 768
  const rect = trigger.value && typeof trigger.value.getBoundingClientRect === "function"
    ? trigger.value.getBoundingClientRect()
    : { left: 0, right: 0, top: 0, bottom: 0, width: 0, height: 0 }
  const anchorWidth = typeof rect.width === "number" ? rect.width : 0
  const menuWidth = Math.min(Math.max(anchorWidth, 180), Math.min(420, viewportWidth - 16))
  width.value = menuWidth
  minWidth.value = Math.min(anchorWidth, viewportWidth - 16)
  above.value = false
  const alignedLeft = props.placement === "end" ? rect.right - menuWidth : rect.left
  left.value = Math.max(8, Math.min(alignedLeft, Math.max(8, viewportWidth - menuWidth - 8)))
  top.value = rect.bottom + 4
  query.value = ""
  ime.composing.value = false
  const nativeModal = typeof element.showModal === "function"
  try {
    if (!element.open) {
      if (nativeModal) element.showModal()
      else if (typeof element.setAttribute === "function") element.setAttribute("open", "")
    }
  } catch {
    // A dialog already removed from the document cannot enter the top layer.
    return
  }
  if (nativeModal && element.open !== true) return
  expanded.value = true
  if (typeof win?.addEventListener === "function") win.addEventListener("resize", onResize)
  await nextTick()
  if (!expanded.value) return
  if (element.open !== true) {
    if (nativeModal) close()
    return
  }
  let height = typeof element.offsetHeight === "number" ? element.offsetHeight : 0
  if (height === 0 && typeof element.getBoundingClientRect === "function") height = element.getBoundingClientRect().height ?? 0
  const roomAbove = rect.top - 4 - 8
  const roomBelow = viewportHeight - 8 - rect.bottom - 4
  if (rect.bottom + 4 + height > viewportHeight - 8 && roomAbove > roomBelow) {
    above.value = true
    top.value = Math.max(8, rect.top - height - 4)
  } else {
    top.value = rect.bottom + 4
  }
  top.value = Math.max(8, Math.min(top.value, Math.max(8, viewportHeight - height - 8)))
  if (showSearch.value) {
    if (searchInput.value && typeof searchInput.value.focus === "function") searchInput.value.focus()
    return
  }
  const options = optionElements()
  const current = options.find((option) => optionValue(option) === props.modelValue)
  if (current && typeof current.scrollIntoView === "function") current.scrollIntoView({ block: "nearest" })
  focusOption(current !== undefined && !optionDisabled(current) ? current : enabledOptions()[0])
}

function onResize(): void {
  close()
}

function close(restoreFocus = false): void {
  if (typeof window !== "undefined") window.removeEventListener?.("resize", onResize)
  const element = dialog.value
  if (element && expanded.value) {
    try {
      if (typeof element.close === "function") element.close()
      else if (typeof element.removeAttribute === "function") element.removeAttribute("open")
    } catch {
      // The dialog was already closed or detached.
    }
  }
  expanded.value = false
  ime.composing.value = false
  if (restoreFocus && trigger.value && typeof trigger.value.focus === "function") trigger.value.focus()
}

function onClosed(): void {
  if (typeof window !== "undefined") window.removeEventListener?.("resize", onResize)
  expanded.value = false
}

function toggle(): void {
  if (props.disabled) return
  if (expanded.value) close()
  else void open()
}

function pick(option: UiSelectOption, event?: MouseEvent): void {
  event?.stopPropagation?.()
  if (option.disabled) return
  if (option.value !== props.modelValue) {
    emit("update:modelValue", option.value)
    emit("change", option.value)
  }
  close(true)
}

function onTriggerKey(event: KeyboardEvent): void {
  if (!["ArrowDown", "ArrowUp", "Enter", " "].includes(event.key)) return
  event.preventDefault()
  void open()
}

function onMenuKey(event: KeyboardEvent): void {
  if (event.isComposing || event.keyCode === 229 || composing.value || ime.composing.value || ime.recentlyComposing()) {
    if (event.key === "Escape") event.stopPropagation()
    return
  }
  if (event.key === "Escape") {
    if (ime.composing.value || ime.recentlyComposing()) {
      event.stopPropagation()
      return
    }
    event.preventDefault()
    event.stopPropagation()
    close(true)
    return
  }
  const target = event.target as HTMLElement | null
  const tag = String((target as unknown as { tagName?: string; type?: string } | null)?.tagName ?? (target as unknown as { type?: string } | null)?.type ?? "").toLowerCase()
  const typing = tag === "input" || tag === "textarea" || (target as unknown as { isContentEditable?: boolean } | null)?.isContentEditable === true
  if (typing && event.key === "Enter") {
    const first = enabledOptions()[0]
    if (!first) return
    event.preventDefault()
    const value = optionValue(first)
    const option = value === undefined ? undefined : allOptions.value.find((item) => item.value === value && !item.disabled)
    if (option) pick(option)
    return
  }
  const items = enabledOptions()
  if (items.length === 0) return
  const active = typeof document !== "undefined" ? document.activeElement : null
  const index = items.indexOf(active as HTMLElement)
  if (typing && (event.key === "Home" || event.key === "End")) return
  if (["ArrowDown", "ArrowUp", "Home", "End"].includes(event.key)) {
    event.preventDefault()
    const next = event.key === "Home" ? 0
      : event.key === "End" ? items.length - 1
        : index < 0 ? (event.key === "ArrowDown" ? 0 : items.length - 1)
          : (index + (event.key === "ArrowDown" ? 1 : -1) + items.length) % items.length
    focusOption(items[next])
    return
  }
  if (typing || event.key.length !== 1 || event.metaKey || event.ctrlKey || event.altKey) return
  const needle = event.key.toLocaleLowerCase()
  const ordered = index < 0 ? items : [...items.slice(index + 1), ...items.slice(0, index + 1)]
  const match = ordered.find((item) => optionElementText(item).trim().toLocaleLowerCase().startsWith(needle))
  if (!match) return
  event.preventDefault()
  focusOption(match)
}

function interactiveInsideDialog(target: EventTarget | null): boolean {
  const element = target as (HTMLElement & { closest?: (selector: string) => Element | null }) | null
  if (!element || typeof element.closest !== "function") return false
  return element.closest("button:not(:disabled), input, textarea, select, a[href], label.ui-menu-search") !== null
}

function onDialogClick(event?: MouseEvent): void {
  if (!event) return
  event.stopPropagation?.()
  const element = dialog.value
  if (!element) return
  if (event.target !== element) {
    // Non-interactive hits (disabled options, group headings, padding) must not trigger ancestor <label> activation.
    if (!interactiveInsideDialog(event.target)) event.preventDefault?.()
    return
  }
  const box = typeof element.getBoundingClientRect === "function" ? element.getBoundingClientRect() : undefined
  if (box !== undefined && box.width > 0 && box.height > 0
    && event.clientX >= box.left && event.clientX <= box.right
    && event.clientY >= box.top && event.clientY <= box.bottom) {
    event.preventDefault?.()
    return
  }
  event.preventDefault?.()
  close(true)
}

function onDialogContextMenu(event: MouseEvent): void {
  const element = dialog.value
  if (!element || event.target !== element) return
  event.preventDefault?.()
  event.stopPropagation?.()
  close(true)
}

onBeforeUnmount(() => close())
onDeactivated(() => close())
</script>

<template>
  <span class="ui-select" :class="$attrs.class" :style="($attrs.style as any)">
    <button
      ref="trigger"
      :id="id"
      type="button"
      class="ui-field ui-select-trigger"
      :data-size="size"
      role="combobox"
      aria-haspopup="listbox"
      :aria-expanded="expanded"
      :aria-controls="listId"
      :aria-label="ariaLabel"
      :aria-labelledby="ariaLabelledby"
      :aria-describedby="ariaDescribedby"
      :aria-busy="ariaBusy || undefined"
      :disabled="disabled"
      :title="triggerTitle"
      @click.stop="toggle"
      @keydown="onTriggerKey"
    >
      <span class="ui-select-value" :class="{ 'is-placeholder': selected === undefined }">{{ selected?.label ?? placeholder ?? "" }}</span>
      <ChevronDown class="ui-select-chevron" aria-hidden="true" />
    </button>
    <Teleport :to="teleportTarget" :disabled="teleportTarget === undefined">
      <dialog
        ref="dialog"
        class="ui-select-menu ui-popover"
        data-popover-part
        :data-placement="above ? 'top' : undefined"
        :style="menuStyle"
        :aria-label="ariaLabel"
        :aria-labelledby="ariaLabelledby"
        @cancel="ime.cancel($event, () => close(true))"
        @compositionstart="ime.onCompositionStart"
        @compositionend="ime.onCompositionEnd"
        @close="onClosed"
        @click="onDialogClick"
        @contextmenu="onDialogContextMenu"
        @keydown="onMenuKey"
      >
        <label v-if="showSearch" class="ui-menu-search">
          <Search aria-hidden="true" />
          <input ref="searchInput" v-model="query" type="text" spellcheck="false" autocomplete="off" :placeholder="searchLabel" :aria-label="searchLabel" @compositionstart="ime.onCompositionStart" @compositionend="ime.onCompositionEnd">
        </label>
        <div :id="listId" class="ui-select-list" role="listbox" :aria-label="ariaLabel" :aria-labelledby="ariaLabelledby">
          <template v-if="rows.length">
            <template v-for="row in rows" :key="row.key">
              <p v-if="row.kind === 'group'" class="ui-menu-label">{{ row.label }}</p>
              <button
                v-else
                type="button"
                role="option"
                class="ui-menu-item ui-select-option"
                :data-value="row.option.value"
                :aria-selected="row.option.value === modelValue"
                :disabled="row.option.disabled"
                :data-two-line="row.option.description ? '' : undefined"
                @click="pick(row.option, $event)"
              >
                <span>{{ row.option.label }}<span v-if="row.option.description" class="ui-menu-desc">{{ row.option.description }}</span></span>
                <span v-if="row.option.meta" class="ui-menu-meta">{{ row.option.meta }}</span>
                <Check v-if="row.option.value === modelValue" class="ui-menu-check" aria-hidden="true" />
              </button>
            </template>
          </template>
          <p v-else class="ui-select-empty">{{ emptyLabel }}</p>
        </div>
      </dialog>
    </Teleport>
  </span>
</template>
