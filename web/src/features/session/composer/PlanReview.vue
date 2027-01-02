<script setup lang="ts">
import { computed, defineAsyncComponent, onActivated, onBeforeUnmount, onDeactivated, onMounted, ref, useId, watch } from "vue"
import { useI18n } from "vue-i18n"
import { ArrowUp, ChevronRight, Copy, CornerDownLeft, Maximize2, Minimize2, PanelRightOpen } from "lucide-vue-next"
import { copyText } from "../../../clipboard"
import { useSecretMask } from "../../../secret-mask"
import { shortcutContext } from "../../../app/shortcuts"
import { MAIN_BRANCH, type PendingPlan } from "../../../rpc/protocol"
import { RpcError } from "../../../rpc/client"
import { useChatStore } from "../../../stores/chat"
import { usePanesStore } from "../../../stores/panes"
import { useToastStore } from "../../../stores/toast"
import ChatMarkdown from "../../../components/ChatMarkdown.vue"
import { recentlyComposing } from "../../../components/dialog-ime"
import { extractSymbols, type FileSymbol } from "../../panes/files/file-symbols"
import { diffLines } from "../transcript/tool-display"
import { useComposerDrafts } from "./composer-drafts"
import { takeFocus } from "./prompt-focus"

const DiffLines = defineAsyncComponent(() => import("../../../components/DiffLines.vue"))

/**
 * The `exit_plan_mode` review: it takes the composer's place and shows the
 * submitted plan. Approving ends plan mode so the agent carries the plan out;
 * keeping on planning sends it back with the typed feedback. Feedback typed
 * before approving goes into the line first as a steer, since the approval
 * itself carries none, so the model reads it with the approval. The card
 * closes when the call's result reaches the timeline; its feedback, and
 * whether the decision went, stay with the call while another page shows.
 */
/** `keyboard`: this pane owns the keyboard, so the card takes focus as it replaces the composer. */
const props = defineProps<{ sessionId: string; review: PendingPlan; keyboard?: boolean }>()
const { t } = useI18n()
const shown = useSecretMask()
const card = ref<HTMLElement>()
const planBody = ref<HTMLElement>()
const feedbackField = ref<HTMLTextAreaElement>()
const titleId = useId()
const chat = useChatStore()
const panes = usePanesStore()
const toast = useToastStore()
const drafts = useComposerDrafts()
const mac = shortcutContext().mac
const approveKeys = mac ? "⌘↵" : "Ctrl+↵"
const reviseKeys = mac ? "⇧⌘↵" : "Shift+Ctrl+↵"
const draftKey = computed(() => `session:${props.sessionId}:plan:${JSON.stringify([props.review.branchId, props.review.requestId, props.review.callId])}`)
const kept = computed(() => drafts.keep(draftKey.value, () => ({ feedback: "", steered: "", sent: false })))
const feedback = computed({ get: () => kept.value.feedback, set: (value) => { kept.value.feedback = value } })
const hasNotes = computed(() => feedback.value.trim() !== "")
const activeIndex = ref(0)
const feedbackComposing = ref(false)
const sent = computed(() => kept.value.sent)
const busy = ref(false)
const error = ref("")
const planExpanded = ref(false)
const viewMode = ref<"plan" | "diff">("plan")
const branchRows = computed(() => {
  const view = chat.views[props.sessionId]
  if (view === undefined) return []
  if (props.review.branchId === MAIN_BRANCH) return view.structuralRows ?? view.rows
  return view.branches[props.review.branchId]?.rows ?? []
})
const planHistory = computed<Array<{ callId: string; plan: string }>>(() => {
  const found: Array<{ callId: string; plan: string }> = []
  for (const row of branchRows.value) {
    if (row?.kind !== "tool" || row.name !== "exit_plan_mode" || typeof row.input.plan !== "string") continue
    found.push({ callId: row.callId, plan: row.input.plan })
  }
  return found
})
const currentPlanIndex = computed(() => {
  const idx = planHistory.value.findIndex((entry) => entry.callId === props.review.callId)
  return idx >= 0 ? idx : planHistory.value.length
})
const previousPlan = computed<string | undefined>(() => {
  const idx = currentPlanIndex.value
  if (idx > 0) return planHistory.value[idx - 1]?.plan
  const baseline = props.review.branchId === MAIN_BRANCH ? chat.views[props.sessionId]?.approvedPlan : undefined
  return baseline !== undefined && baseline !== props.review.plan ? baseline : undefined
})
const planVersion = computed(() => currentPlanIndex.value > 0 ? currentPlanIndex.value + 1 : previousPlan.value !== undefined ? 2 : 1)
watch(previousPlan, (prev) => { if (prev === undefined) viewMode.value = "plan" })
const planDiffLines = computed(() => {
  const prev = previousPlan.value
  if (prev === undefined || prev === props.review.plan) return []
  return diffLines({ oldText: prev, newText: props.review.plan }, undefined)
})
const planDiffStats = computed(() => {
  let added = 0
  let removed = 0
  for (const line of planDiffLines.value) {
    if (line.sign === "+") added++
    else if (line.sign === "-") removed++
  }
  return { added, removed }
})
const planHeadings = computed(() => extractSymbols(props.review.plan, "plan.md"))
let listening = false
let unmounted = false
let flashTimer: ReturnType<typeof setTimeout> | undefined

/** Scrolls the plan to a heading and briefly tints it lake blue; reduced-motion keeps the plain jump. */
function jumpToHeading(symbol: FileSymbol, index: number): void {
  const container = planBody.value
  if (container === undefined) return
  const headings = [...container.querySelectorAll<HTMLElement>("h1, h2, h3")]
  const named = symbol.name.trim()
  const target = headings[index]?.textContent?.trim() === named
    ? headings[index]
    : headings.find((heading) => heading.textContent?.trim() === named) ?? headings[index]
  if (target === undefined) return
  const reduce = typeof window !== "undefined" && typeof window.matchMedia === "function" && window.matchMedia("(prefers-reduced-motion: reduce)").matches
  target.scrollIntoView?.({ behavior: reduce ? "auto" : "smooth", block: "start" })
  for (const heading of headings) heading.classList.remove("is-plan-heading-flash")
  target.classList.add("is-plan-heading-flash")
  clearTimeout(flashTimer)
  flashTimer = setTimeout(() => target.classList.remove("is-plan-heading-flash"), 900)
}

async function copyPlan(): Promise<void> {
  try {
    await copyText(shown.value(props.review.plan))
    toast.push({ tone: "success", title: t("plan.copied") })
  } catch {
    toast.push({ tone: "danger", title: t("chat.copyFailed") })
  }
}

function openPanel(): void {
  panes.show(props.sessionId, "plan")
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

function onFeedbackKeydown(event: KeyboardEvent): void {
  if (feedbackComposing.value || event.isComposing || event.keyCode === 229 || recentlyComposing()) {
    if (event.key === "Enter") event.preventDefault()
    if (event.key === "Escape") { event.preventDefault(); event.stopPropagation() }
    return
  }
  if (event.key === "Escape") {
    event.preventDefault()
    event.stopPropagation()
    feedbackField.value?.blur()
    card.value?.focus({ preventScroll: true })
    return
  }
  if (event.key === "ArrowUp" && feedback.value === "") {
    event.preventDefault()
    event.stopPropagation()
    activeIndex.value = 1
    feedbackField.value?.blur()
    card.value?.focus({ preventScroll: true })
    return
  }
  if (event.key === "Enter" && !event.shiftKey && !event.metaKey && !event.ctrlKey && !event.altKey) {
    if (hasNotes.value) {
      event.preventDefault()
      event.stopPropagation()
      void decide(false)
    }
  }
}

function textFocus(): boolean {
  if (typeof document === "undefined") return false
  const active = document.activeElement
  if (active === null || active === undefined) return false
  const tag = active.tagName
  return tag === "TEXTAREA" || tag === "INPUT" || (active as HTMLElement).isContentEditable === true
}

function onKeydown(event: KeyboardEvent): void {
  if (card.value?.isConnected !== true) return
  if (event.defaultPrevented) return
  if (!inDetailPanel() && panes?.focused) return
  if (event.isComposing || event.keyCode === 229 || recentlyComposing()) return
  if (typeof document !== "undefined" && document.querySelector("dialog[open], details.session-menu[open], details.composer-popover[open], .history-search-popover") !== null) return
  if (outsideCard(event.target)) return
  if (busy.value || sent.value) return
  const primary = mac ? event.metaKey && !event.ctrlKey : event.ctrlKey && !event.metaKey
  if (primary && !event.altKey && event.key === "Enter") {
    event.preventDefault()
    if (event.shiftKey) {
      void decide(false)
      return
    }
    void decide(true)
    return
  }
  if (event.metaKey || event.ctrlKey || event.altKey || textFocus()) return
  if (event.key === "Escape" && !event.shiftKey && !event.repeat) {
    if (typeof document !== "undefined" && document.querySelector("details.session-menu[open], details.composer-popover[open]") !== null) return
    if (card.value?.closest(".main-region, .split-region, .detail-panel")?.querySelector(".timeline-find") != null) return
    event.preventDefault()
    void decide(false)
    return
  }
  if (event.key === "ArrowDown") {
    event.preventDefault()
    activeIndex.value = (activeIndex.value + 1) % 3
    if (activeIndex.value === 2) feedbackField.value?.focus()
    else card.value?.focus({ preventScroll: true })
    return
  }
  if (event.key === "ArrowUp") {
    event.preventDefault()
    activeIndex.value = (activeIndex.value + 2) % 3
    if (activeIndex.value === 2) feedbackField.value?.focus()
    else card.value?.focus({ preventScroll: true })
    return
  }
  if (event.key === "1" && !event.repeat) {
    event.preventDefault()
    activeIndex.value = 0
    void decide(true)
    return
  }
  if (event.key === "2" && !event.repeat) {
    event.preventDefault()
    activeIndex.value = 1
    void decide(false)
    return
  }
  if (event.key === "3" && !event.repeat) {
    event.preventDefault()
    activeIndex.value = 2
    feedbackField.value?.focus()
    return
  }
  if (event.key === "Enter" && !event.shiftKey && !event.repeat) {
    const target = event.target
    const interactive = typeof Element !== "undefined" && target instanceof Element && target.closest("button, a, summary, [role='button']") !== null
    if (interactive) return
    event.preventDefault()
    if (activeIndex.value === 0) void decide(true)
    else if (activeIndex.value === 1) void decide(false)
    else feedbackField.value?.focus()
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
  clearTimeout(flashTimer)
  flashTimer = undefined
})
onBeforeUnmount(() => {
  active = false
  unmounted = true
  detach()
  clearTimeout(flashTimer)
  flashTimer = undefined
  const { branchId, requestId, callId } = props.review
  if (chat.views[props.sessionId]?.reviews.some((plan) => plan.branchId === branchId && plan.requestId === requestId && plan.callId === callId) !== true) drafts.forget(draftKey.value)
})
watch(() => props.keyboard, (keyboard) => { if (keyboard === false) detach(); else attach() })
watch(draftKey, () => {
  feedbackComposing.value = false
  busy.value = false
  error.value = ""
  activeIndex.value = 0
  planExpanded.value = false
  viewMode.value = "plan"
})

async function decide(approved: boolean): Promise<void> {
  const target = kept.value
  if (busy.value || target.sent) return
  const sessionId = props.sessionId
  const review = props.review
  const key = draftKey.value
  busy.value = true
  error.value = ""
  try {
    const notes = target.feedback.trim()
    const steered = typeof target.steered === "string" ? target.steered : ""
    const alreadySteered = notes !== "" && steered === notes
    if (approved && notes !== "" && !alreadySteered) {
      await chat.submit(sessionId, review.branchId, notes, undefined, "steer")
      target.steered = notes
    }
    // Notes an earlier try already sent as a steer are not sent again as the plan's feedback.
    await chat.reviewPlan(sessionId, review, approved, alreadySteered ? "" : target.feedback)
    target.sent = true
  } catch (cause) {
    if (!unmounted && draftKey.value === key) {
      error.value = cause instanceof RpcError && cause.appError === "plan_not_pending" ? t("plan.notPending") : cause instanceof Error && cause.message ? cause.message : t("plan.failed")
    }
  } finally {
    if (!unmounted && draftKey.value === key) busy.value = false
  }
}
</script>

<template>
  <article ref="card" class="prompt-card" tabindex="-1" :aria-labelledby="titleId" data-inline-interaction-prompt>
    <header class="prompt-header">
      <div class="plan-title-group">
        <h2 :id="titleId" class="prompt-title"><span class="wordmark prompt-brand" role="img" aria-label="Lacus"></span>{{ t("plan.title") }}</h2>
        <span v-if="planVersion >= 2" class="ui-badge" data-size="sm" data-mono>{{ t("plan.versionBadge", { version: planVersion }) }}</span>
      </div>
      <div class="plan-header-actions">
        <template v-if="previousPlan">
          <span v-if="planDiffLines.length > 0" class="plan-diff-stats" aria-hidden="true">
            <span v-if="planDiffStats.added > 0" class="is-added">+{{ planDiffStats.added }}</span>
            <span v-if="planDiffStats.removed > 0" class="is-removed">−{{ planDiffStats.removed }}</span>
          </span>
          <div class="ui-segmented plan-view-switch" role="group" :aria-label="t('plan.viewMode')">
            <button type="button" :aria-pressed="viewMode === 'plan'" @click="viewMode = 'plan'">{{ t("plan.viewPlan") }}</button>
            <button type="button" :aria-pressed="viewMode === 'diff'" @click="viewMode = 'diff'">{{ t("plan.diffWithPrev", { version: planVersion - 1 }) }}</button>
          </div>
        </template>
        <button type="button" class="ui-icon-button" data-variant="ghost" data-size="xs" :aria-label="t(planExpanded ? 'plan.collapse' : 'plan.expand')" :aria-expanded="planExpanded" v-tooltip="t(planExpanded ? 'plan.collapse' : 'plan.expand')" @click="planExpanded = !planExpanded">
          <Minimize2 v-if="planExpanded" aria-hidden="true" />
          <Maximize2 v-else aria-hidden="true" />
        </button>
        <button type="button" class="ui-icon-button" data-variant="ghost" data-size="xs" :aria-label="t('plan.copy')" v-tooltip="t('plan.copy')" @click="copyPlan">
          <Copy aria-hidden="true" />
        </button>
        <button type="button" class="ui-icon-button" data-variant="ghost" data-size="xs" :aria-label="t('plan.openPanel')" v-tooltip="t('plan.openPanel')" @click="openPanel">
          <PanelRightOpen aria-hidden="true" />
        </button>
        <span class="ui-badge" data-tone="warning">{{ sent ? t("plan.sent") : t("plan.awaiting") }}</span>
      </div>
    </header>
    <nav v-if="viewMode === 'plan' && planHeadings.length >= 2" class="plan-toc" :aria-label="t('plan.sections')">
      <button v-for="(heading, index) in planHeadings" :key="`${heading.line}:${index}`" type="button" class="plan-toc-pill" :data-depth="heading.depth" :title="heading.name" @click="jumpToHeading(heading, index)">
        <span class="plan-toc-label">{{ heading.name }}</span>
      </button>
    </nav>
    <div ref="planBody" class="plan-body" :class="{ 'is-expanded': planExpanded }">
      <template v-if="viewMode === 'diff' && previousPlan">
        <DiffLines v-if="planDiffLines.length > 0" :lines="planDiffLines" lang="markdown" numbered view-switch />
        <p v-else class="plan-diff-empty">{{ t("plan.noDiff") }}</p>
      </template>
      <ChatMarkdown v-else :content="review.plan" :final="true" :message-id="`plan-${review.requestId}-${review.callId}`" />
    </div>
    <p v-if="error" class="prompt-error" role="alert">{{ error }}</p>
    <div class="cc-choice-card plan-choice-card">
      <div class="cc-choice-list" role="group" :aria-label="t('plan.title')">
        <button
          type="button"
          class="cc-choice-row plan-option is-primary-choice"
          :data-active="activeIndex === 0 || undefined"
          :disabled="busy || sent"
          @pointerenter="activeIndex = 0"
          @focus="activeIndex = 0"
          @click="decide(true)"
        >
          <ChevronRight class="cc-choice-cursor" :size="14" :stroke-width="2.25" aria-hidden="true" />
          <span class="cc-choice-num" aria-hidden="true">1</span>
          <span class="plan-option-label">{{ t(hasNotes ? "plan.approveWithNotes" : "plan.approve") }}</span>
          <span class="plan-option-trailing" aria-hidden="true"><CornerDownLeft :size="13" /></span>
        </button>
        <button
          type="button"
          class="cc-choice-row plan-option"
          :data-active="activeIndex === 1 || undefined"
          :disabled="busy || sent"
          @pointerenter="activeIndex = 1"
          @focus="activeIndex = 1"
          @click="decide(false)"
        >
          <ChevronRight class="cc-choice-cursor" :size="14" :stroke-width="2.25" aria-hidden="true" />
          <span class="cc-choice-num" aria-hidden="true">2</span>
          <span class="plan-option-label">{{ t("plan.keepPlanning") }}</span>
          <span v-if="keyboard !== false" class="plan-option-shortcut" aria-hidden="true">Esc · {{ reviseKeys }}</span>
        </button>
        <div
          class="cc-choice-row is-other is-inline-editing plan-feedback-row"
          :data-active="activeIndex === 2 || hasNotes || undefined"
          @pointerenter="activeIndex = 2"
          @click="feedbackField?.focus()"
        >
          <ChevronRight class="cc-choice-cursor" :size="14" :stroke-width="2.25" aria-hidden="true" />
          <span class="cc-choice-num" aria-hidden="true">3</span>
          <textarea
            ref="feedbackField"
            v-model="feedback"
            class="cc-choice-inline-input plan-feedback"
            rows="1"
            :placeholder="t('plan.feedbackPlaceholder')"
            :aria-label="t('plan.feedback')"
            :disabled="busy || sent"
            @focus="activeIndex = 2"
            @blur="feedbackComposing = false"
            @compositionstart="feedbackComposing = true"
            @compositionend="feedbackComposing = false"
            @keydown="onFeedbackKeydown"
          />
          <button
            v-if="hasNotes"
            type="button"
            class="ui-icon-button plan-feedback-send"
            data-variant="primary"
            data-size="xs"
            :disabled="busy || sent"
            :aria-label="t('plan.keepPlanning')"
            v-tooltip="t('plan.keepPlanning')"
            @click.stop="decide(false)"
          >
            <ArrowUp aria-hidden="true" />
          </button>
        </div>
      </div>
      <div v-if="keyboard !== false" class="cc-choice-footer" aria-hidden="true">
        <span class="cc-choice-hint"><kbd class="ui-kbd">1–3</kbd>{{ t("quickReply.keys.pick") }}</span>
        <span class="cc-choice-hint"><kbd class="ui-kbd">↑</kbd><kbd class="ui-kbd">↓</kbd>{{ t("quickReply.keys.navigate") }}</span>
        <span class="cc-choice-hint"><kbd class="ui-kbd">{{ approveKeys }}</kbd>{{ t(hasNotes ? "plan.approveWithNotes" : "plan.approve") }}</span>
        <span class="cc-choice-hint"><kbd class="ui-kbd">Esc</kbd>{{ t("plan.keepPlanning") }}</span>
      </div>
    </div>
  </article>
</template>

<style scoped>
.prompt-header { flex-wrap: wrap; justify-content: space-between; }
.plan-title-group { display: inline-flex; min-width: 0; flex: 1 1 auto; align-items: center; gap: var(--space-2); }
.plan-title-group > .prompt-title { flex: 0 1 auto; }
.plan-header-actions { display: inline-flex; min-width: 0; max-width: 100%; flex: 0 1 auto; flex-wrap: wrap; align-items: center; justify-content: flex-end; gap: var(--space-1); margin-left: auto; }
.plan-diff-stats { display: inline-flex; align-items: center; gap: 4px; font-family: var(--font-mono); font-size: var(--text-xs); font-variant-numeric: tabular-nums; }
.plan-diff-stats .is-added { color: var(--success); }
.plan-diff-stats .is-removed { color: var(--danger); }
.plan-view-switch { height: var(--control-xs); padding: 2px; border-radius: var(--control-sm-radius); }
.plan-view-switch > button { height: 20px; padding: 0 var(--space-2); border-radius: var(--control-xs-radius); font-size: var(--text-xs); }
.plan-diff-empty { margin: var(--space-3) 0; color: var(--muted-foreground); font-size: var(--text-sm); text-align: center; }
.plan-toc { display: flex; min-width: 0; max-width: 100%; align-items: center; gap: var(--space-1); margin-top: var(--space-3); overflow-x: auto; overscroll-behavior: contain; padding-bottom: 2px; scrollbar-width: none; white-space: nowrap; }
.plan-toc::-webkit-scrollbar { display: none; }
.plan-toc-pill { display: inline-flex; min-width: 0; height: 24px; flex: none; align-items: center; justify-content: center; padding: 0 var(--space-2); border: 1px solid var(--border); border-radius: var(--radius-pill); background: var(--background); color: var(--muted-foreground); font: inherit; font-size: var(--text-xs); line-height: 1.2; cursor: pointer; transition: background-color var(--duration-hover) ease, border-color var(--duration-hover) ease, color var(--duration-hover) ease, transform var(--duration-press) var(--ease-out); }
.plan-toc-pill:hover { background: var(--hover); color: var(--foreground); }
.plan-toc-pill:active { transform: scale(.97); }
.plan-toc-pill:focus-visible { outline: none; box-shadow: var(--focus-ring); }
.plan-toc-pill[data-depth="1"] { padding-left: var(--space-3); }
.plan-toc-pill[data-depth="2"] { padding-left: var(--space-4); }
.plan-toc-label { min-width: 0; max-width: 200px; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.plan-body { max-height: 420px; margin-top: var(--space-3); overflow-y: auto; overscroll-behavior: contain; transition: max-height var(--duration-slow) var(--ease-out); }
.plan-toc + .plan-body { margin-top: var(--space-2); }
.plan-body.is-expanded { max-height: min(75vh, 720px); }
.plan-body :deep(.is-plan-heading-flash) { border-radius: var(--control-xs-radius); background-color: color-mix(in oklab, var(--primary) 22%, transparent); box-shadow: inset 3px 0 0 var(--primary); animation: plan-heading-flash 900ms var(--ease-out); }
.plan-option { width: 100%; }
.plan-option.is-primary-choice { font-weight: var(--weight-medium); }
.plan-option-label { min-width: 0; flex: 1; overflow-wrap: anywhere; }
.plan-option-trailing { display: inline-flex; width: 16px; height: 16px; flex: none; align-items: center; justify-content: center; margin-left: auto; color: var(--primary-ink); opacity: 0; transition: opacity var(--duration-fast) ease; }
.plan-option:is([data-active], :hover:not(:disabled), :focus-visible) .plan-option-trailing { opacity: .82; }
.plan-option-shortcut { flex: none; margin-left: auto; color: var(--muted-foreground); font: var(--text-xs)/1.2 var(--font-mono); opacity: .72; }
.plan-feedback-row { align-items: flex-start; cursor: text; }
.plan-feedback-row > .cc-choice-cursor, .plan-feedback-row > .cc-choice-num { margin-top: 2px; }
.plan-feedback { min-height: 22px; max-height: 120px; field-sizing: content; }
.plan-feedback-send { flex: none; border-radius: var(--control-xs-radius); }
@keyframes plan-heading-flash {
  from { background-color: color-mix(in oklab, var(--primary) 22%, transparent); box-shadow: inset 3px 0 0 var(--primary); }
  to { background-color: transparent; box-shadow: inset 3px 0 0 transparent; }
}
@media (prefers-reduced-motion: reduce) {
  .plan-body :deep(.is-plan-heading-flash) { animation: none; }
  .plan-toc-pill, .plan-body { transition: none; }
  .plan-toc-pill:active { transform: none; }
}
</style>
