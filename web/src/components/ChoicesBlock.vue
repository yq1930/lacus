<script setup lang="ts">
import { computed, inject, nextTick, onActivated, onBeforeUnmount, onDeactivated, onMounted, ref, watch } from "vue"
import { useI18n } from "vue-i18n"
import { ArrowUp, ChevronRight, CornerDownLeft, LoaderCircle, MessageSquarePlus, PencilLine } from "lucide-vue-next"
import { getActivePinia } from "pinia"
import { shortcutContext } from "../app/shortcuts"
import { parseChoices, QUICK_REPLY } from "../quick-replies"
import { usePanesStore } from "../stores/panes"
import { useToastStore } from "../stores/toast"
import { useUiStore } from "../stores/ui"
import { WIDGET_PROMPT } from "../widgets"
import { useDialogImeGuard } from "./dialog-ime"

/**
 * A reply's ```choices block, which markstream hands here in place of its code
 * block: a Claude Code style vertical numbered option selector with keyboard
 * navigation (1-9, ArrowUp/ArrowDown, Home/End, Enter), hover/active cursor,
 * one-click insert into composer, and a trailing inline "Type something else"
 * custom reply row. Only the Session's latest reply shows it while the user
 * may answer; a block that holds no replies stays code.
 */
defineOptions({ inheritAttrs: false })
const props = defineProps<{ node: { code?: string; raw?: string; loading?: boolean }; loading?: boolean }>()

const { t } = useI18n()
const toast = useToastStore()
const pinia = getActivePinia()
const panes = pinia ? usePanesStore(pinia) : undefined
const ui = pinia ? useUiStore(pinia) : undefined
const mac = shortcutContext().mac
const reply = inject(QUICK_REPLY, undefined)
const insertPrompt = inject(WIDGET_PROMPT, undefined)

const root = ref<HTMLElement>()
const otherInput = ref<HTMLInputElement>()
const code = computed(() => (props.node.code ?? "").trim())
const streaming = computed(() => props.loading === true || props.node.loading === true)
const choices = computed(() => streaming.value ? undefined : parseChoices(code.value))
const send = computed(() => reply?.value)
const interactive = computed(() => choices.value !== undefined && send.value !== undefined)
const totalOptions = computed(() => (choices.value?.length ?? 0) + 1)
const otherIndex = computed(() => choices.value?.length ?? 0)

/** Active highlighted row index (0..choices.length, where choices.length is the custom "Other" row). */
const activeIndex = ref(0)
/** The choice text currently being sent; disables duplicate triggers until settled. */
const sending = ref<string>()
/** Whether the trailing inline custom reply row is open for typing. */
const otherOpen = ref(false)
const otherText = ref("")
const ime = useDialogImeGuard()
const canSendOther = computed(() => otherText.value.trim() !== "" && sending.value === undefined)

let listening = false
let active = false

watch(choices, () => {
  activeIndex.value = 0
  otherOpen.value = false
  otherText.value = ""
})

watch(interactive, (enabled) => {
  if (enabled) {
    attach()
  } else {
    detach()
    otherOpen.value = false
    otherText.value = ""
    sending.value = undefined
  }
})

function textFocus(): boolean {
  if (typeof document === "undefined") return false
  const active = document.activeElement
  if (active === null || active === undefined) return false
  const tag = active.tagName
  if (tag === "TEXTAREA" || tag === "SELECT") return true
  if (tag === "INPUT") {
    const type = (active as HTMLInputElement).type
    return type !== "checkbox" && type !== "radio" && type !== "button" && type !== "submit" && type !== "reset"
  }
  return (active as HTMLElement).isContentEditable === true
}

function ownsKeyboard(): boolean {
  const el = root.value
  if (el?.isConnected !== true) return false
  if (typeof document !== "undefined") {
    if (document.querySelector("dialog[open], details.composer-popover[open], details.session-menu[open], .history-search-popover") !== null) return false
    if (document.querySelector("[data-inline-interaction-prompt]") !== null) return false
  }
  const inDetail = el.closest(".detail-panel") !== null
  if (!inDetail && panes?.focused) return false
  const inSplit = el.closest(".split-region") !== null
  if (ui?.visibleSplitSessionId !== undefined) {
    const activeSplit = ui.activePane === "split"
    if (inSplit !== activeSplit) return false
  }
  return true
}

function focusOption(index: number): void {
  const el = root.value
  if (el === undefined) return
  const clamped = Math.min(Math.max(0, index), totalOptions.value - 1)
  activeIndex.value = clamped
  const button = el.querySelector<HTMLButtonElement>(`[data-choice-index="${clamped}"]`)
  button?.focus()
}

function onCardKeydown(event: KeyboardEvent): void {
  if (!interactive.value || sending.value !== undefined) return
  if (otherOpen.value) return
  if (event.isComposing || event.keyCode === 229) return
  if (event.metaKey || event.ctrlKey || event.altKey) return
  if (event.key === "ArrowDown") {
    event.preventDefault()
    event.stopPropagation()
    focusOption((activeIndex.value + 1) % totalOptions.value)
  } else if (event.key === "ArrowUp") {
    event.preventDefault()
    event.stopPropagation()
    focusOption((activeIndex.value - 1 + totalOptions.value) % totalOptions.value)
  } else if (event.key === "Home") {
    event.preventDefault()
    event.stopPropagation()
    focusOption(0)
  } else if (event.key === "End") {
    event.preventDefault()
    event.stopPropagation()
    focusOption(totalOptions.value - 1)
  }
}

function onWindowKeydown(event: KeyboardEvent): void {
  if (!interactive.value || sending.value !== undefined) return
  if (event.defaultPrevented || event.repeat || event.isComposing || event.keyCode === 229) return
  if (event.metaKey || event.ctrlKey || event.altKey) return
  if (textFocus() || !ownsKeyboard()) return
  if (!/^[1-9]$/.test(event.key)) return
  const index = Number(event.key) - 1
  const list = choices.value
  if (list === undefined) return
  if (index < list.length) {
    event.preventDefault()
    activeIndex.value = index
    void choose(list[index]!)
  } else if (index === list.length) {
    event.preventDefault()
    void openOther()
  }
}

function attach(): void {
  if (!active || listening || !interactive.value || typeof window === "undefined" || typeof window.addEventListener !== "function") return
  window.addEventListener("keydown", onWindowKeydown)
  listening = true
}

function detach(): void {
  if (!listening) return
  if (typeof window !== "undefined") window.removeEventListener?.("keydown", onWindowKeydown)
  listening = false
}

onMounted(() => {
  active = true
  attach()
})
onActivated(() => {
  active = true
  attach()
})
onDeactivated(() => {
  active = false
  detach()
})
onBeforeUnmount(() => {
  active = false
  detach()
})

function insertToComposer(choice: string): void {
  if (insertPrompt === undefined) return
  insertPrompt(choice)
}

function onChoiceClick(choice: string, index: number, event?: MouseEvent): void {
  activeIndex.value = index
  if (event?.altKey && insertPrompt !== undefined) {
    insertToComposer(choice)
    return
  }
  void choose(choice)
}

async function openOther(): Promise<void> {
  if (sending.value !== undefined) return
  activeIndex.value = otherIndex.value
  otherOpen.value = true
  await nextTick()
  otherInput.value?.focus()
}

function closeOther(restoreFocus: boolean): void {
  ime.composing.value = false
  otherOpen.value = false
  if (restoreFocus) {
    void nextTick(() => focusOption(otherIndex.value))
  }
}

function onOtherBlur(event: FocusEvent): void {
  ime.composing.value = false
  if (otherText.value.trim() !== "") return
  const next = event.relatedTarget
  if (next instanceof Node && root.value?.querySelector(".choice-other-form")?.contains(next)) return
  otherOpen.value = false
}

function onOtherKeydown(event: KeyboardEvent): void {
  if (ime.active(event)) {
    if (event.key === "Enter") event.preventDefault()
    if (event.key === "Escape") {
      event.preventDefault()
      event.stopPropagation()
    }
    return
  }
  if (event.key === "Escape") {
    event.preventDefault()
    event.stopPropagation()
    otherText.value = ""
    closeOther(true)
    return
  }
  if (event.key === "ArrowUp" && otherText.value === "") {
    event.preventDefault()
    event.stopPropagation()
    otherOpen.value = false
    void nextTick(() => focusOption(Math.max(0, otherIndex.value - 1)))
    return
  }
  if (event.key === "Enter" && !event.shiftKey) {
    event.preventDefault()
    event.stopPropagation()
    void submitOther()
  }
}

async function submitOther(): Promise<void> {
  if (ime.composing.value) return
  const text = otherText.value.trim()
  if (text === "" || sending.value !== undefined) return
  const ok = await choose(text)
  if (ok) {
    otherText.value = ""
    otherOpen.value = false
  }
}

async function choose(choice: string): Promise<boolean> {
  const submit = send.value
  if (submit === undefined || sending.value !== undefined) return false
  sending.value = choice
  try {
    await submit(choice)
    return true
  } catch (cause) {
    toast.push({ tone: "danger", title: t("quickReply.failed"), description: cause instanceof Error ? cause.message : String(cause) })
    return false
  } finally {
    sending.value = undefined
  }
}
</script>

<template>
  <pre v-if="!streaming && choices === undefined" class="choices-code"><code>{{ code }}</code></pre>
  <div
    v-else-if="interactive && choices !== undefined"
    ref="root"
    class="choices-card"
    role="group"
    :aria-label="t('quickReply.label')"
    @keydown="onCardKeydown"
  >
    <ol class="choices-list" role="list">
      <li
        v-for="(choice, index) in choices"
        :key="choice"
        class="choice-row"
        :data-active="activeIndex === index || undefined"
        :data-sending="sending === choice || undefined"
        @pointerenter="activeIndex = index"
      >
        <button
          type="button"
          class="choice-trigger"
          :data-choice-index="index"
          :disabled="sending !== undefined"
          :aria-busy="sending === choice"
          @focus="activeIndex = index"
          @click="onChoiceClick(choice, index, $event)"
        >
          <span class="choice-cursor" aria-hidden="true"><ChevronRight :size="14" :stroke-width="2.25" /></span>
          <span v-if="index < 9" class="choice-num" aria-hidden="true">{{ index + 1 }}</span>
          <span class="choice-text">{{ choice }}</span>
          <span v-if="sending === choice" class="choice-trailing is-busy" aria-hidden="true"><LoaderCircle class="is-spinning" :size="14" /></span>
          <span v-else class="choice-trailing choice-enter" aria-hidden="true"><CornerDownLeft :size="13" /></span>
        </button>
        <button
          v-if="insertPrompt !== undefined"
          type="button"
          class="ui-icon-button choice-insert"
          data-variant="ghost"
          data-size="xs"
          :disabled="sending !== undefined"
          :aria-label="t('quickReply.insert')"
          v-tooltip="t('quickReply.insert')"
          @click.stop="insertToComposer(choice)"
        >
          <MessageSquarePlus aria-hidden="true" />
        </button>
      </li>

      <li
        class="choice-row is-other"
        :data-active="activeIndex === otherIndex || otherOpen || undefined"
        :data-editing="otherOpen || undefined"
        @pointerenter="activeIndex = otherIndex"
      >
        <form v-if="otherOpen" class="choice-other-form" @keydown="ime.onFormKeydown" @submit.prevent="submitOther">
          <span class="choice-cursor" aria-hidden="true"><ChevronRight :size="14" :stroke-width="2.25" /></span>
          <span v-if="otherIndex < 9" class="choice-num" aria-hidden="true">{{ otherIndex + 1 }}</span>
          <input
            ref="otherInput"
            v-model="otherText"
            type="text"
            class="choice-other-input"
            :disabled="sending !== undefined"
            :placeholder="t('quickReply.otherPlaceholder')"
            :aria-label="t('quickReply.other')"
            @compositionstart="ime.onCompositionStart"
            @compositionend="ime.onCompositionEnd"
            @keydown="onOtherKeydown"
            @blur="onOtherBlur"
          >
          <button
            type="submit"
            class="ui-icon-button choice-other-send"
            data-variant="primary"
            data-size="xs"
            :disabled="!canSendOther"
            :aria-busy="sending !== undefined && sending === otherText.trim()"
            :aria-label="t('quickReply.sendCustom')"
            v-tooltip="t('quickReply.sendCustom')"
          >
            <LoaderCircle v-if="sending !== undefined && sending === otherText.trim()" class="is-spinning" aria-hidden="true" />
            <ArrowUp v-else aria-hidden="true" />
          </button>
        </form>
        <button
          v-else
          type="button"
          class="choice-trigger is-other-trigger"
          :data-choice-index="otherIndex"
          :disabled="sending !== undefined"
          @focus="activeIndex = otherIndex"
          @click="openOther"
        >
          <span class="choice-cursor" aria-hidden="true"><ChevronRight :size="14" :stroke-width="2.25" /></span>
          <span v-if="otherIndex < 9" class="choice-num" aria-hidden="true">{{ otherIndex + 1 }}</span>
          <span class="choice-text is-placeholder">{{ t("quickReply.other") }}</span>
          <span class="choice-trailing choice-other-icon" aria-hidden="true"><PencilLine :size="13" /></span>
        </button>
      </li>
    </ol>

    <div class="choices-footer" aria-hidden="true">
      <span class="choices-hint"><kbd class="ui-kbd">1–{{ Math.min(totalOptions, 9) }}</kbd>{{ t("quickReply.keys.pick") }}</span>
      <span class="choices-hint"><kbd class="ui-kbd">↑</kbd><kbd class="ui-kbd">↓</kbd>{{ t("quickReply.keys.navigate") }}</span>
      <span class="choices-hint"><kbd class="ui-kbd">↵</kbd>{{ t("quickReply.keys.send") }}</span>
      <span v-if="insertPrompt !== undefined" class="choices-hint"><kbd class="ui-kbd">{{ mac ? "⌥" : "Alt" }}</kbd>{{ t("quickReply.keys.insert") }}</span>
    </div>
  </div>
</template>

<style scoped>
.choices-card {
  margin: var(--space-3) 0 var(--space-2);
  border: 1px solid var(--border);
  border-radius: var(--radius-lg);
  background: var(--card);
  box-shadow: var(--shadow-xs);
  overflow: hidden;
  animation: ui-rise-in var(--duration-popover) var(--ease-spring) both;
}

.choices-list {
  display: flex;
  flex-direction: column;
  gap: 2px;
  margin: 0;
  padding: 5px;
  list-style: none;
}

.choice-row {
  position: relative;
  display: flex;
  min-width: 0;
  align-items: center;
  gap: 4px;
  border-radius: var(--control-sm-radius);
  transition: background-color var(--duration-fast) ease;
}

.choice-row[data-active],
.choice-row:hover:not(:has(:disabled)),
.choice-row:focus-within:not(:has(:disabled)) {
  background: color-mix(in oklab, var(--primary-soft) 72%, var(--hover));
}

.choice-row.is-other {
  margin-top: 6px;
}

.choice-row.is-other::before {
  content: "";
  position: absolute;
  top: -4px;
  right: 8px;
  left: 8px;
  height: 1px;
  background: color-mix(in oklab, var(--border) 72%, transparent);
  pointer-events: none;
}

.choice-trigger {
  display: flex;
  min-width: 0;
  flex: 1;
  min-height: var(--control-lg);
  align-items: center;
  gap: 10px;
  margin: 0;
  padding: 7px 10px;
  border: 0;
  border-radius: var(--control-sm-radius);
  background: transparent;
  color: var(--foreground);
  font: inherit;
  font-size: var(--text-base);
  font-weight: var(--weight-ui);
  line-height: var(--leading-snug);
  text-align: start;
  cursor: pointer;
  outline: none;
  transition: color var(--duration-fast) ease, transform var(--duration-press) var(--ease-out);
}

.choice-trigger:active:not(:disabled) {
  transform: scale(.995);
}

.choice-trigger:focus-visible {
  box-shadow: inset 0 0 0 1.5px var(--primary);
}

.choice-trigger:disabled {
  opacity: .55;
  cursor: not-allowed;
}

.choice-cursor {
  display: inline-flex;
  width: 14px;
  height: 14px;
  flex: none;
  align-items: center;
  justify-content: center;
  color: var(--primary-ink);
  opacity: 0;
  transform: translateX(-3px);
  transition: opacity var(--duration-fast) ease, transform var(--duration-fast) var(--ease-out);
}

.choice-row:is([data-active], :hover:not(:has(:disabled)), :focus-within) .choice-cursor {
  opacity: 1;
  transform: translateX(0);
}

.choice-num {
  display: inline-flex;
  min-width: 20px;
  height: 20px;
  flex: none;
  align-items: center;
  justify-content: center;
  padding: 0 4px;
  border: 1px solid var(--border);
  border-radius: var(--control-xs-radius);
  background: var(--muted);
  color: var(--muted-foreground);
  font-family: var(--font-mono);
  font-size: var(--text-xs);
  font-weight: var(--weight-medium);
  font-variant-numeric: tabular-nums;
  line-height: 1;
  transition: background-color var(--duration-fast) ease, border-color var(--duration-fast) ease, color var(--duration-fast) ease;
}

.choice-row:is([data-active], :hover:not(:has(:disabled)), :focus-within) .choice-num {
  border-color: color-mix(in oklab, var(--primary) 42%, var(--border));
  background: var(--primary-soft);
  color: var(--primary-ink);
}

.choice-text {
  min-width: 0;
  flex: 1;
  overflow-wrap: anywhere;
}

.choice-row:is([data-active], :hover:not(:has(:disabled)), :focus-within) .choice-text:not(.is-placeholder) {
  font-weight: var(--weight-medium);
}

.choice-text.is-placeholder {
  color: var(--muted-foreground);
}

.choice-row:is([data-active], :hover:not(:has(:disabled)), :focus-within) .choice-text.is-placeholder {
  color: var(--fg-2);
}

.choice-trailing {
  display: inline-flex;
  width: 16px;
  height: 16px;
  flex: none;
  align-items: center;
  justify-content: center;
  margin-left: auto;
  color: var(--muted-foreground);
}

.choice-trailing.is-busy {
  color: var(--primary-ink);
}

.choice-enter {
  color: var(--primary-ink);
  opacity: 0;
  transform: translateX(-2px);
  transition: opacity var(--duration-fast) ease, transform var(--duration-fast) var(--ease-out);
}

.choice-row:is([data-active], :hover:not(:has(:disabled)), :focus-within) .choice-enter {
  opacity: .8;
  transform: translateX(0);
}

.choice-other-icon {
  opacity: .65;
  transition: opacity var(--duration-fast) ease, color var(--duration-fast) ease;
}

.choice-row:is([data-active], :hover:not(:has(:disabled)), :focus-within) .choice-other-icon {
  color: var(--primary-ink);
  opacity: 1;
}

.choice-insert {
  flex: none;
  margin-right: 6px;
  color: var(--muted-foreground);
  opacity: 0;
  transition: opacity var(--duration-fast) ease, background-color var(--duration-hover) ease, color var(--duration-hover) ease;
}

.choice-row:is(:hover, :focus-within) .choice-insert,
.choice-insert:focus-visible {
  opacity: 1;
}

.choice-other-form {
  display: flex;
  min-width: 0;
  flex: 1;
  min-height: var(--control-lg);
  align-items: center;
  gap: 10px;
  padding: 5px 6px 5px 10px;
  border-radius: var(--control-sm-radius);
  box-shadow: inset 0 0 0 1.5px color-mix(in oklab, var(--primary) 55%, transparent);
}

.choice-other-input {
  min-width: 0;
  flex: 1;
  height: 26px;
  margin: 0;
  padding: 0;
  border: 0;
  background: transparent;
  color: var(--foreground);
  font: inherit;
  font-size: var(--text-base);
  line-height: var(--leading-snug);
  outline: none;
}

.choice-other-input::placeholder {
  color: var(--muted-foreground);
}

.choice-other-send {
  flex: none;
  border-radius: var(--control-xs-radius);
}

.choices-footer {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: var(--space-1) var(--space-3);
  padding: 6px 12px;
  border-top: 1px solid color-mix(in oklab, var(--border) 68%, transparent);
  background: color-mix(in oklab, var(--muted) 42%, transparent);
  color: var(--muted-foreground);
  font-size: var(--text-xs);
  line-height: 1.3;
}

.choices-hint {
  display: inline-flex;
  align-items: center;
  gap: 4px;
  white-space: nowrap;
}

.choices-hint .ui-kbd {
  min-width: 17px;
  height: 17px;
  padding: 0 4px;
  font-size: var(--text-2xs);
}

.choices-code {
  max-height: 360px;
  margin: var(--space-3) 0;
  overflow: auto;
  padding: var(--space-3);
  border-radius: var(--radius-lg);
  background: var(--muted);
  font: var(--text-sm)/var(--leading-mono) var(--font-mono);
  white-space: pre-wrap;
  overflow-wrap: anywhere;
}

@media (hover: none) {
  .choice-insert { opacity: 1; }
  .choices-footer { display: none; }
}

@media (pointer: coarse) {
  .choice-trigger,
  .choice-other-form { min-height: var(--hit-target); }
}

@media (prefers-reduced-motion: reduce) {
  .choices-card { animation: none; }
  .choice-row,
  .choice-trigger,
  .choice-cursor,
  .choice-num,
  .choice-enter,
  .choice-other-icon,
  .choice-insert { transition: none; }
  .choice-trigger:active:not(:disabled) { transform: none; }
}
</style>
