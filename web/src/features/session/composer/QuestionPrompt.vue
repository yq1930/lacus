<script setup lang="ts">
import { computed, nextTick, onActivated, onBeforeUnmount, onDeactivated, onMounted, ref, useId, watch } from "vue"
import { useI18n } from "vue-i18n"
import { AlertCircle, Check, ChevronRight, CornerDownLeft } from "lucide-vue-next"
import ChatMarkdown from "../../../components/ChatMarkdown.vue"
import { recentlyComposing } from "../../../components/dialog-ime"
import type { AskQuestion, PendingQuestion, QuestionAnswer } from "../../../rpc/protocol"
import { RpcError } from "../../../rpc/client"
import { shortcutContext } from "../../../app/shortcuts"
import { useChatStore } from "../../../stores/chat"
import { usePanesStore } from "../../../stores/panes"
import { useComposerDrafts } from "./composer-drafts"
import { takeFocus } from "./prompt-focus"

/**
 * The `ask_user` prompt: it takes the composer's place and asks the questions
 * of one waiting call one at a time, as the TUI does. Choosing an option of a
 * one-choice question with the pointer moves on to the next; Next moves on
 * from the others, Back returns, and the last question's "Send answers"
 * answers the call. "Decline" answers it with no answers. The prompt closes
 * when the batch's result reaches the timeline, so a rejected or late answer
 * keeps the form for another try. The choices and words, the question on
 * show, and whether the answers went stay with the call while another page
 * shows. When a question's options bring previews, the option pointed at,
 * else the focused one, else the chosen one shows its preview beside the
 * options, or under them in a narrow card.
 */
/** `keyboard`: this pane owns the keyboard, so the card takes focus as it replaces the composer. */
const props = defineProps<{ sessionId: string; question: PendingQuestion; keyboard?: boolean }>()
const { t } = useI18n()
const card = ref<HTMLElement>()
const titleId = useId()
const mac = shortcutContext().mac
const chat = useChatStore()
const panes = usePanesStore()
const drafts = useComposerDrafts()
const busy = ref(false)
const error = ref("")
const draftKey = computed(() => `session:${props.sessionId}:question:${JSON.stringify([props.question.branchId, props.question.requestId, props.question.callId])}`)
const kept = computed(() => drafts.keep(draftKey.value, () => ({ selected: {} as Record<string, string[]>, typed: {} as Record<string, string>, step: 0, sent: false })))
const selected = computed(() => kept.value.selected)
const typed = computed(() => kept.value.typed)
const sent = computed(() => kept.value.sent)
const total = computed(() => props.question.questions.length)
const step = computed({ get: () => Math.min(kept.value.step, total.value - 1), set: (value) => { kept.value.step = value } })
const current = computed(() => props.question.questions[step.value]!)
const last = computed(() => step.value === total.value - 1)
const badge = computed(() => sent.value ? t("question.sent") : total.value > 1 ? `${t("question.awaitingAnswer")} ${step.value + 1}/${total.value}` : t("question.awaitingAnswer"))
const radioGroup = (question: AskQuestion) => `question-${props.question.callId}-${question.id}`
const previewId = useId()
/** The option the pointer is over and the option keyboard focus is on, by label. */
const hovered = ref<string>()
const focused = ref<string>()
const activeIndex = ref(0)
const otherField = ref<HTMLInputElement>()
const otherComposing = ref(false)
const totalChoices = computed(() => current.value.options.length + (current.value.allowCustom ? 1 : 0))
/** `null` once a question without previews unmounts it. */
const previewPane = ref<HTMLElement | null>()
const previewed = computed(() => current.value.options.some((option) => option.preview !== undefined))
/** The option whose preview shows: pointed at, focused, chosen, recommended, or the first with one. */
const shown = computed<AskQuestion["options"][number] | undefined>(() => {
  const options = current.value.options
  const named = (label: string | undefined) => label === undefined ? undefined : options.find((option) => option.label === label)
  return named(hovered.value) ?? named(focused.value) ?? named(selected.value[current.value.id]?.[0])
    ?? options.find((option) => option.recommended) ?? options.find((option) => option.preview !== undefined) ?? options[0]
})
// Another preview starts at its top.
watch(() => shown.value?.label, () => {
  const pane = previewPane.value
  if (pane) pane.scrollTop = 0
})
/** When the pointer last went down on an option; keys that move through the options choose without moving on. */
let pointedAt = Number.NEGATIVE_INFINITY
let listening = false
let unmounted = false

function textFocus(): boolean {
  if (typeof document === "undefined") return false
  const active = document.activeElement
  if (active === null || active === undefined) return false
  const tag = active.tagName
  if (tag === "TEXTAREA") return true
  if (tag === "INPUT") {
    const type = (active as HTMLInputElement).type
    return type !== "checkbox" && type !== "radio" && type !== "button" && type !== "submit" && type !== "reset"
  }
  return (active as HTMLElement).isContentEditable === true
}

function outsideCard(target: EventTarget | null): boolean {
  if (typeof Element === "undefined" || !(target instanceof Element)) return false
  if (card.value?.contains(target) === true) return false
  const boundary = inDetailPanel() ? ".main-region, .split-region, .app-sidebar, .composer-panel" : ".detail-panel, .app-sidebar, .composer-panel"
  if (target.closest(boundary) !== null) return true
  return target.closest("input, textarea, [contenteditable]") !== null
}

function inDetailPanel(): boolean {
  return card.value?.closest(".detail-panel") != null
}

function onKeydown(event: KeyboardEvent): void {
  if (card.value?.isConnected !== true) return
  if (event.defaultPrevented) return
  if (!inDetailPanel() && panes?.focused) return
  if (event.isComposing || event.keyCode === 229 || recentlyComposing()) return
  if (typeof document !== "undefined" && document.querySelector("dialog[open], details.session-menu[open], details.composer-popover[open], .history-search-popover") !== null) return
  if (outsideCard(event.target)) return
  if (busy.value || sent.value) return
  // A key means the keyboard drives the next choice; an earlier pointer press must not make it advance.
  pointedAt = Number.NEGATIVE_INFINITY
  const primary = mac ? event.metaKey && !event.ctrlKey : event.ctrlKey && !event.metaKey
  if (primary && !event.altKey && !event.shiftKey && event.key === "Enter") {
    event.preventDefault()
    submit()
    return
  }
  if (event.altKey && !event.metaKey && !event.ctrlKey && !event.shiftKey && (event.key === "ArrowLeft" || event.key === "ArrowRight")) {
    if (total.value > 1 && !textFocus()) {
      event.preventDefault()
      moveStep(event.key === "ArrowLeft" ? -1 : 1)
    }
    return
  }
  if (event.metaKey || event.ctrlKey || event.altKey) return
  if (textFocus()) return
  if (event.key === "Escape" && !event.shiftKey && !event.repeat) {
    if (typeof document !== "undefined" && document.querySelector("details.session-menu[open], details.composer-popover[open]") !== null) return
    if (card.value?.closest(".main-region, .split-region, .detail-panel")?.querySelector(".timeline-find") != null) return
    event.preventDefault()
    void send(true)
    return
  }
  if (event.key === "ArrowDown" || event.key === "ArrowUp" || event.key === "Home" || event.key === "End") {
    const count = totalChoices.value
    if (count > 0) {
      event.preventDefault()
      let nextIdx: number
      if (event.key === "Home") nextIdx = 0
      else if (event.key === "End") nextIdx = count - 1
      else {
        const delta = event.key === "ArrowDown" ? 1 : -1
        nextIdx = (activeIndex.value + delta + count) % count
      }
      activeIndex.value = nextIdx
      const opt = current.value.options[nextIdx]
      if (opt !== undefined) {
        hovered.value = opt.label
        focused.value = opt.label
        const inputs = [...(card.value?.querySelectorAll<HTMLInputElement>(".question-option input") ?? [])]
        inputs[nextIdx]?.focus({ preventScroll: true })
      } else {
        hovered.value = undefined
        focused.value = undefined
        otherField.value?.focus()
      }
    }
    return
  }
  if (event.key === " " && !event.repeat) {
    const opt = current.value.options[activeIndex.value]
    if (opt !== undefined) {
      const target = event.target
      const onOtherInteractive = typeof Element !== "undefined" && target instanceof Element && target.closest("button, a, summary") !== null
      if (!onOtherInteractive) {
        const inputs = [...(card.value?.querySelectorAll<HTMLInputElement>(".question-option input") ?? [])]
        const focusedInputIdx = target instanceof HTMLInputElement ? inputs.indexOf(target) : -1
        if (focusedInputIdx === -1 || focusedInputIdx !== activeIndex.value) {
          event.preventDefault()
          pointedAt = Number.NEGATIVE_INFINITY
          choose(current.value, opt.label)
          inputs[activeIndex.value]?.focus({ preventScroll: true })
        }
      }
    }
    return
  }
  if (event.key === "Enter" && !event.shiftKey && !event.repeat) {
    const target = event.target
    const interactive = typeof Element !== "undefined" && target instanceof Element && target.closest("button, a, summary, [role='button']") !== null
    if (!interactive) {
      const opt = current.value.options[activeIndex.value]
      if (opt !== undefined && !current.value.multiSelect && !(selected.value[current.value.id] ?? []).includes(opt.label)) {
        event.preventDefault()
        pointedAt = Number.NEGATIVE_INFINITY
        choose(current.value, opt.label)
        if (!last.value) step.value += 1
        return
      }
      if (answered(current.value)) {
        event.preventDefault()
        submit()
      }
    }
    return
  }
  if (!/^[1-9]$/.test(event.key) || event.repeat) return
  const numIdx = Number(event.key) - 1
  const option = current.value.options[numIdx]
  if (option !== undefined) {
    event.preventDefault()
    activeIndex.value = numIdx
    hovered.value = option.label
    pointedAt = Number.NEGATIVE_INFINITY
    choose(current.value, option.label)
    return
  }
  if (current.value.allowCustom && numIdx === current.value.options.length) {
    event.preventDefault()
    activeIndex.value = numIdx
    otherField.value?.focus()
  }
}

let active = false

function attach(): void {
  if (!active || listening || props.keyboard === false || typeof window === "undefined" || typeof window.addEventListener !== "function") return
  window.addEventListener("keydown", onKeydown)
  listening = true
}

function detach(): void {
  if (!listening) return
  if (typeof window !== "undefined") window.removeEventListener?.("keydown", onKeydown)
  listening = false
}

onMounted(() => {
  active = true
  attach()
  if (props.keyboard === true) takeFocus(card.value)
})
onActivated(() => {
  active = true
  attach()
})
onDeactivated(() => {
  active = false
  detach()
})
watch(() => props.keyboard, (keyboard) => { if (keyboard === false) detach(); else attach() })
// The next question replaces the controls focus was on; it moves to that question's choice, or its first option.
watch(step, () => {
  otherComposing.value = false
  hovered.value = undefined
  focused.value = undefined
  activeIndex.value = 0
  void nextTick(() => {
    const element = card.value
    const doc = element?.ownerDocument
    if (element === undefined || doc == null) return
    const active = doc.activeElement
    if (active !== null && active !== doc.body && !element.contains(active)) return
    if (active instanceof Element && active.closest(".question-steps") !== null) return
    const inputs = [...element.querySelectorAll<HTMLInputElement>(".question-item input")]
    ;(inputs.find((input) => input.checked) ?? inputs[0])?.focus()
  })
})
onBeforeUnmount(() => {
  unmounted = true
  active = false
  detach()
  const { branchId, requestId, callId } = props.question
  if (chat.views[props.sessionId]?.questions.some((ask) => ask.branchId === branchId && ask.requestId === requestId && ask.callId === callId) !== true) drafts.forget(draftKey.value)
})
watch(draftKey, () => {
  otherComposing.value = false
  error.value = ""
  busy.value = false
})

function typedAnswer(question: AskQuestion): string | undefined {
  const text = (typed.value[question.id] ?? "").trim()
  return question.allowCustom && text !== "" ? text : undefined
}

function answered(question: AskQuestion): boolean {
  return (selected.value[question.id]?.length ?? 0) > 0 || typedAnswer(question) !== undefined
}

const complete = computed(() => props.question.questions.every(answered))
const otherUnanswered = computed(() => props.question.questions.flatMap((q, index) => index !== step.value && !answered(q) ? [index] : []))
const currentSelectedCount = computed(() => (selected.value[current.value.id]?.length ?? 0) + (typedAnswer(current.value) !== undefined ? 1 : 0))

function point(): void {
  pointedAt = performance.now()
}

function choose(question: AskQuestion, label: string): void {
  if (busy.value || sent.value) return
  const chosen = selected.value[question.id] ?? []
  const pointed = performance.now() - pointedAt < 1000
  pointedAt = Number.NEGATIVE_INFINITY
  if (!question.multiSelect) {
    selected.value[question.id] = [label]
    typed.value[question.id] = ""
    if (pointed && !last.value) step.value += 1
  } else selected.value[question.id] = chosen.includes(label) ? chosen.filter((item) => item !== label) : [...chosen, label]
}

function next(): void {
  if (busy.value || sent.value) return
  if (!last.value && answered(current.value)) step.value += 1
}

function back(): void {
  if (busy.value || sent.value) return
  if (step.value > 0) step.value -= 1
}

function goTo(index: number): void {
  if (busy.value || sent.value) return
  const next = Math.min(Math.max(0, index), total.value - 1)
  if (next !== step.value) step.value = next
}

function moveStep(delta: 1 | -1): void {
  goTo(step.value + delta)
}

/** Enter in the typed answer: on to the next question, or the answers from the last. */
function submit(): void {
  if (otherComposing.value || recentlyComposing() || busy.value || sent.value) return
  if (last.value) void send(false)
  else next()
}

function typeAnswer(question: AskQuestion, text: string): void {
  if (busy.value || sent.value) return
  typed.value[question.id] = text
  if (!question.multiSelect && text.trim() !== "") selected.value[question.id] = []
}

function onOtherKeydown(event: KeyboardEvent): void {
  if (otherComposing.value || event.isComposing || event.keyCode === 229 || recentlyComposing()) {
    if (event.key === "Enter") event.preventDefault()
    if (event.key === "Escape") { event.preventDefault(); event.stopPropagation() }
    return
  }
  if (event.key === "Escape") {
    event.preventDefault()
    event.stopPropagation()
    otherField.value?.blur()
    card.value?.focus({ preventScroll: true })
    return
  }
  if (event.key === "ArrowUp" && (typed.value[current.value.id] ?? "") === "") {
    event.preventDefault()
    event.stopPropagation()
    const prev = Math.max(0, current.value.options.length - 1)
    activeIndex.value = prev
    hovered.value = current.value.options[prev]?.label
    otherField.value?.blur()
    card.value?.focus({ preventScroll: true })
  }
}

function answers(): QuestionAnswer[] {
  return props.question.questions.map((question) => {
    const custom = typedAnswer(question)
    return { questionId: question.id, selected: selected.value[question.id] ?? [], ...(custom === undefined ? {} : { custom }) }
  })
}

function onStepsKeydown(event: KeyboardEvent): void {
  if (event.metaKey || event.ctrlKey || event.altKey || event.shiftKey) return
  const count = total.value
  if (count <= 1) return
  let nextIdx: number | undefined
  if (event.key === "ArrowRight") nextIdx = (step.value + 1) % count
  else if (event.key === "ArrowLeft") nextIdx = (step.value - 1 + count) % count
  else if (event.key === "Home") nextIdx = 0
  else if (event.key === "End") nextIdx = count - 1
  if (nextIdx === undefined) return
  event.preventDefault()
  event.stopPropagation()
  goTo(nextIdx)
  void nextTick(() => {
    if (unmounted) return
    const tabs = [...(card.value?.querySelectorAll<HTMLButtonElement>(".question-step") ?? [])]
    tabs[nextIdx]?.focus({ preventScroll: true })
  })
}

async function send(decline: boolean): Promise<void> {
  const target = kept.value
  const key = draftKey.value
  if (busy.value || target.sent || (!decline && !complete.value)) return
  busy.value = true
  error.value = ""
  try {
    await chat.answerQuestion(props.sessionId, props.question, decline ? undefined : answers())
    target.sent = true
  } catch (cause) {
    if (!unmounted && draftKey.value === key) {
      error.value = cause instanceof RpcError && cause.appError === "question_not_pending" ? t("question.notPending") : cause instanceof Error && cause.message ? cause.message : t("question.failed")
    }
  } finally {
    if (!unmounted && draftKey.value === key) busy.value = false
  }
}
</script>

<template>
  <article ref="card" class="prompt-card" tabindex="-1" :aria-labelledby="titleId" data-inline-interaction-prompt>
    <header class="prompt-header">
      <h2 :id="titleId" class="prompt-title"><span class="wordmark prompt-brand" role="img" aria-label="Lacus"></span>{{ total > 1 ? t("question.titleMany", { count: total }) : t("question.title") }}</h2>
      <span class="ui-badge" data-tone="warning">{{ badge }}</span>
    </header>

    <nav v-if="total > 1" class="question-steps" role="tablist" :aria-label="t('question.steps')" @keydown="onStepsKeydown">
      <button
        v-for="(item, index) in question.questions"
        :key="item.id"
        type="button"
        role="tab"
        class="question-step"
        :tabindex="index === step ? 0 : -1"
        :data-state="index === step ? 'active' : answered(item) ? 'answered' : 'unanswered'"
        :aria-selected="index === step"
        :aria-current="index === step ? 'step' : undefined"
        :aria-label="t('question.goToStep', { index: index + 1 })"
        :title="item.header || item.question"
        :disabled="busy || sent"
        @click="goTo(index)"
      >
        <Check v-if="answered(item)" class="question-step-check" aria-hidden="true" /><span v-else class="question-step-index">{{ index + 1 }}</span>
        <span class="question-step-label">{{ item.header || item.question }}</span>
      </button>
    </nav>

    <form class="question-list" @submit.prevent="submit">
      <fieldset :key="current.id" class="question-item" :class="{ 'has-preview': previewed }" :disabled="busy || sent">
        <legend>
          <span v-if="current.header" class="question-header">{{ current.header }}</span>
          {{ current.question }}
          <small v-if="current.multiSelect" class="question-hint">{{ t("question.selectMany") }}</small>
          <span v-if="current.multiSelect && currentSelectedCount > 0" class="ui-badge question-selected-badge" data-tone="primary" data-size="sm" data-mono>{{ t("question.selectedCount", { count: currentSelectedCount }, currentSelectedCount) }}</span>
        </legend>
        <div class="question-body">
          <div class="cc-choice-card question-choices-card" @pointerleave="hovered = undefined">
            <div class="cc-choice-list question-choices">
              <label
                v-for="(option, index) in current.options"
                :key="option.label"
                class="cc-choice-row question-option"
                :data-active="activeIndex === index || undefined"
                :data-selected="(selected[current.id] ?? []).includes(option.label) || undefined"
                :data-shown="previewed && shown?.label === option.label ? '' : undefined"
                @pointerdown="point"
                @pointerenter="hovered = option.label; activeIndex = index"
              >
                <ChevronRight class="cc-choice-cursor" :size="14" :stroke-width="2.25" aria-hidden="true" />
                <span v-if="index < 9" class="cc-choice-num" aria-hidden="true">{{ index + 1 }}</span>
                <input
                  :type="current.multiSelect ? 'checkbox' : 'radio'"
                  :class="current.multiSelect ? 'ui-check' : 'sr-only'"
                  :name="radioGroup(current)"
                  :checked="(selected[current.id] ?? []).includes(option.label)"
                  :aria-describedby="previewed && shown?.label === option.label ? previewId : undefined"
                  @focus="focused = option.label; activeIndex = index"
                  @change="choose(current, option.label)"
                >
                <span class="question-option-text">
                  <span class="question-option-label">{{ option.label }}<span v-if="option.recommended" class="ui-badge" data-tone="primary" data-size="sm">{{ t("question.recommended") }}</span></span>
                  <small v-if="option.description" class="question-option-description">{{ option.description }}</small>
                </span>
                <Check v-if="!current.multiSelect && (selected[current.id] ?? []).includes(option.label)" class="question-option-check" :size="14" aria-hidden="true" />
                <CornerDownLeft v-else-if="!current.multiSelect && activeIndex === index" class="question-option-enter" :size="13" aria-hidden="true" />
              </label>
              <label
                v-if="current.allowCustom"
                class="cc-choice-row is-other is-inline-editing question-other-row"
                :data-active="activeIndex === current.options.length || (typed[current.id] ?? '').trim() !== '' || undefined"
                :data-selected="(typed[current.id] ?? '').trim() !== '' || undefined"
                @pointerenter="activeIndex = current.options.length"
              >
                <ChevronRight class="cc-choice-cursor" :size="14" :stroke-width="2.25" aria-hidden="true" />
                <span v-if="current.options.length < 9" class="cc-choice-num" aria-hidden="true">{{ current.options.length + 1 }}</span>
                <input
                  ref="otherField"
                  class="cc-choice-inline-input question-other"
                  type="text"
                  :value="typed[current.id] ?? ''"
                  :placeholder="t('question.otherPlaceholder')"
                  :aria-label="t('question.other')"
                  @focus="activeIndex = current.options.length"
                  @blur="otherComposing = false"
                  @compositionstart="otherComposing = true"
                  @compositionend="otherComposing = false"
                  @input="typeAnswer(current, ($event.target as HTMLInputElement).value)"
                  @keydown="onOtherKeydown"
                >
              </label>
            </div>
            <div v-if="keyboard !== false" class="cc-choice-footer" aria-hidden="true">
              <span class="cc-choice-hint"><kbd class="ui-kbd">1–{{ Math.min(totalChoices, 9) }}</kbd>{{ t("question.keys.select") }}</span>
              <span class="cc-choice-hint"><kbd class="ui-kbd">↑</kbd><kbd class="ui-kbd">↓</kbd>{{ t("quickReply.keys.navigate") }}</span>
              <span v-if="total > 1" class="cc-choice-hint"><kbd class="ui-kbd">{{ mac ? "⌥" : "Alt" }}</kbd><kbd class="ui-kbd">←</kbd><kbd class="ui-kbd">→</kbd>{{ t("question.keys.steps") }}</span>
              <span class="cc-choice-hint"><kbd class="ui-kbd">{{ mac ? "⌘" : "Ctrl" }}</kbd><kbd class="ui-kbd">↵</kbd>{{ t("question.keys.submit") }}</span>
              <span class="cc-choice-hint"><kbd class="ui-kbd">Esc</kbd>{{ t("question.decline") }}</span>
            </div>
          </div>
          <section v-if="previewed && shown" :id="previewId" ref="previewPane" class="question-preview" :aria-label="t('question.preview', { label: shown.label })">
            <p class="question-preview-caption" aria-hidden="true">{{ t("question.preview", { label: shown.label }) }}</p>
            <!-- Every preview takes the same cell, so the card keeps the tallest one's height and nothing moves under the pointer. -->
            <div class="question-preview-stack">
              <div v-for="option in current.options" :key="option.label" class="question-preview-page" :data-hidden="option.label === shown.label ? undefined : ''">
                <ChatMarkdown
                  v-if="option.preview !== undefined"
                  :content="option.preview"
                  :final="true"
                  :message-id="`question-preview-${question.callId}-${current.id}-${option.label}`"
                />
                <p v-else class="question-preview-empty">{{ t("question.noPreview") }}</p>
              </div>
            </div>
          </section>
        </div>
      </fieldset>
    </form>

    <p v-if="error" class="prompt-error" role="alert">{{ error }}</p>
    <div class="prompt-buttons">
      <button v-if="total > 1 && last && otherUnanswered.length > 0" type="button" class="ui-button question-unanswered-jump" data-size="sm" data-variant="ghost" :disabled="busy || sent" @click="goTo(otherUnanswered[0]!)">
        <AlertCircle :size="14" aria-hidden="true" />
        <span>{{ t("question.unansweredJump", { count: otherUnanswered.length, step: otherUnanswered[0]! + 1 }, otherUnanswered.length) }}</span>
      </button>
      <button type="button" class="ui-button" data-size="md" data-variant="ghost" :disabled="busy || sent" @click="send(true)">{{ t("question.decline") }}</button>
      <button v-if="step > 0" type="button" class="ui-button" data-size="md" data-variant="ghost" :disabled="busy || sent" @click="back">{{ t("question.back") }}</button>
      <button v-if="!last" type="button" class="ui-button question-primary-btn" data-size="md" data-variant="primary" :disabled="busy || sent || !answered(current)" @click="next">{{ t("question.next") }}<kbd v-if="keyboard !== false" class="ui-kbd question-btn-kbd" aria-hidden="true">↵</kbd></button>
      <button v-else type="button" class="ui-button question-primary-btn" data-size="md" data-variant="primary" :aria-label="t('question.submit')" :disabled="busy || sent || !complete" @click="send(false)">{{ t("question.submit") }}<kbd v-if="keyboard !== false" class="ui-kbd question-btn-kbd" aria-hidden="true">{{ mac ? "⌘↵" : "Ctrl+↵" }}</kbd></button>
    </div>
  </article>
</template>

<style scoped>
.question-list { display: grid; gap: var(--space-3); margin-top: var(--space-3); container: question / inline-size; }
.question-item { min-width: 0; margin: 0; padding: 0; border: 0; }
.question-item legend { margin-bottom: var(--space-2); font-size: var(--text-sm); font-weight: var(--weight-medium); }
.question-header { margin-right: var(--space-2); color: var(--muted-foreground); }
.question-hint { margin-left: var(--space-2); color: var(--muted-foreground); font-weight: var(--weight-regular); }
.question-selected-badge { margin-left: var(--space-2); vertical-align: middle; }
.question-unanswered-jump { margin-right: auto; gap: 5px; color: var(--warning); }
.question-primary-btn { gap: 6px; }
.question-btn-kbd { height: 16px; min-width: 16px; padding: 0 4px; border-color: color-mix(in oklab, var(--primary-foreground) 35%, transparent); background: color-mix(in oklab, var(--primary-foreground) 16%, transparent); color: var(--primary-foreground); }
.question-choices-card { margin-top: 0; }
.question-option { font-size: var(--text-md); }
.question-option-check { flex: none; margin-left: auto; margin-top: 2px; color: var(--primary-ink); }
.question-option-enter { flex: none; margin-left: auto; margin-top: 2px; color: var(--muted-foreground); opacity: .75; }
.question-option-text { display: grid; min-width: 0; flex: 1; gap: 2px; }
.question-option-label { display: flex; flex-wrap: wrap; align-items: center; gap: var(--space-2); }
.question-option[data-selected] .question-option-label { font-weight: var(--weight-medium); }
.question-option-description { color: var(--muted-foreground); font-size: var(--text-xs); line-height: var(--leading-snug); }
.question-other-row { align-items: center; }
.question-other { min-height: 22px; }
.question-body { display: grid; gap: var(--space-3); }
.question-choices { min-width: 0; }
.has-preview .question-body { grid-template-columns: minmax(0, 2fr) minmax(0, 3fr); align-items: start; }
.has-preview .question-option[data-shown] { background: color-mix(in oklab, var(--primary-soft) 78%, var(--hover)); }
.question-preview { display: grid; min-width: 0; max-height: min(42vh, 360px); gap: var(--space-2); overflow: auto; overscroll-behavior: contain; padding: var(--space-3); border-radius: var(--radius-lg); background: var(--muted); }
.question-preview-caption { margin: 0; overflow: hidden; color: var(--muted-foreground); font-size: var(--text-xs); text-overflow: ellipsis; white-space: nowrap; }
.question-preview-stack { display: grid; min-width: 0; }
.question-preview-page { grid-area: 1 / 1; min-width: 0; }
.question-preview-page[data-hidden] { visibility: hidden; }
.question-preview-empty { margin: 0; color: var(--muted-foreground); font-size: var(--text-sm); }
@container question (max-width: 540px) {
  .has-preview .question-body { grid-template-columns: minmax(0, 1fr); }
  .question-preview { max-height: min(28vh, 220px); }
}
</style>
