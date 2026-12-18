<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, ref, useId, watch } from "vue"
import { useI18n } from "vue-i18n"
import { Copy, PanelRightOpen } from "lucide-vue-next"
import { copyText } from "../../../clipboard"
import { shortcutContext } from "../../../app/shortcuts"
import type { PendingPlan } from "../../../rpc/protocol"
import { RpcError } from "../../../rpc/client"
import { useChatStore } from "../../../stores/chat"
import { usePanesStore } from "../../../stores/panes"
import { useToastStore } from "../../../stores/toast"
import ChatMarkdown from "../../../components/ChatMarkdown.vue"
import { useComposerDrafts } from "./composer-drafts"
import { takeFocus } from "./prompt-focus"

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
const card = ref<HTMLElement>()
const feedbackField = ref<HTMLTextAreaElement>()
const titleId = useId()
const chat = useChatStore()
const panes = usePanesStore()
const toast = useToastStore()
const drafts = useComposerDrafts()
const mac = shortcutContext().mac
const approveKeys = mac ? "⌘Enter" : "Ctrl+Enter"
const reviseKeys = mac ? "⇧⌘Enter" : "Shift+Ctrl+Enter"
const draftKey = computed(() => `session:${props.sessionId}:plan:${JSON.stringify([props.review.branchId, props.review.requestId, props.review.callId])}`)
const kept = computed(() => drafts.keep(draftKey.value, () => ({ feedback: "", steered: false, sent: false })))
const feedback = computed({ get: () => kept.value.feedback, set: (value) => { kept.value.feedback = value } })
const reviseHint = computed(() => feedback.value.trim() === "" ? reviseKeys : approveKeys)
const sent = computed(() => kept.value.sent)
const busy = ref(false)
const error = ref("")
let listening = false

async function copyPlan(): Promise<void> {
  try {
    await copyText(props.review.plan)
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
  if (target.closest(".detail-panel, .app-sidebar, .composer-panel") !== null) return true
  return target.closest("input, textarea, [contenteditable]") !== null
}

function onKeydown(event: KeyboardEvent): void {
  if (event.defaultPrevented) return
  if (panes?.focused) return
  if (event.isComposing || event.keyCode === 229) return
  if (typeof document !== "undefined" && document.querySelector("dialog[open]") !== null) return
  if (outsideCard(event.target)) return
  const primary = mac ? event.metaKey && !event.ctrlKey : event.ctrlKey && !event.metaKey
  if (!primary || event.altKey || event.key !== "Enter") return
  if (busy.value || sent.value) return
  event.preventDefault()
  if (event.shiftKey || feedback.value.trim() !== "") {
    void decide(false)
    return
  }
  void decide(true)
}

function attach(): void {
  if (listening || props.keyboard === false || typeof window === "undefined" || typeof window.addEventListener !== "function") return
  window.addEventListener("keydown", onKeydown)
  listening = true
}

function detach(): void {
  if (!listening) return
  if (typeof window !== "undefined") window.removeEventListener?.("keydown", onKeydown)
  listening = false
}

onMounted(() => {
  attach()
  if (props.keyboard === true) takeFocus(card.value)
})
onBeforeUnmount(() => {
  detach()
  const { branchId, requestId, callId } = props.review
  if (chat.views[props.sessionId]?.reviews.some((plan) => plan.branchId === branchId && plan.requestId === requestId && plan.callId === callId) !== true) drafts.forget(draftKey.value)
})
watch(() => props.keyboard, (keyboard) => { if (keyboard === false) detach(); else attach() })

async function decide(approved: boolean): Promise<void> {
  const target = kept.value
  if (busy.value || target.sent) return
  busy.value = true
  error.value = ""
  try {
    const notes = target.feedback.trim()
    if (approved && notes !== "" && !target.steered) {
      await chat.submit(props.sessionId, props.review.branchId, notes, undefined, "steer")
      target.steered = true
    }
    await chat.reviewPlan(props.sessionId, props.review, approved, target.feedback)
    target.sent = true
  } catch (cause) {
    error.value = cause instanceof RpcError && cause.appError === "plan_not_pending" ? t("plan.notPending") : cause instanceof Error && cause.message ? cause.message : t("plan.failed")
  } finally {
    busy.value = false
  }
}
</script>

<template>
  <article ref="card" class="prompt-card" tabindex="-1" :aria-labelledby="titleId" data-inline-interaction-prompt>
    <header class="prompt-header">
      <h2 :id="titleId" class="prompt-title"><span class="wordmark prompt-brand" role="img" aria-label="Lacus"></span>{{ t("plan.title") }}</h2>
      <div class="plan-header-actions">
        <button type="button" class="ui-icon-button" data-variant="ghost" data-size="xs" :aria-label="t('plan.copy')" v-tooltip="t('plan.copy')" @click="copyPlan">
          <Copy aria-hidden="true" />
        </button>
        <button type="button" class="ui-icon-button" data-variant="ghost" data-size="xs" :aria-label="t('plan.openPanel')" v-tooltip="t('plan.openPanel')" @click="openPanel">
          <PanelRightOpen aria-hidden="true" />
        </button>
        <span class="ui-badge" data-tone="warning">{{ sent ? t("plan.sent") : t("plan.awaiting") }}</span>
      </div>
    </header>
    <div class="plan-body">
      <ChatMarkdown :content="review.plan" :final="true" :message-id="`plan-${review.requestId}-${review.callId}`" />
    </div>
    <textarea ref="feedbackField" v-model="feedback" class="ui-field plan-feedback" rows="2" :placeholder="t('plan.feedbackPlaceholder')" :aria-label="t('plan.feedback')" :disabled="busy || sent" />
    <p v-if="error" class="prompt-error" role="alert">{{ error }}</p>
    <div class="prompt-buttons">
      <span class="plan-action">
        <button type="button" class="ui-button" data-size="md" data-variant="ghost" :disabled="busy || sent" @click="decide(false)">{{ t("plan.keepPlanning") }}</button>
        <kbd v-if="keyboard !== false" class="ui-kbd" aria-hidden="true">{{ reviseHint }}</kbd>
      </span>
      <span class="plan-action">
        <button type="button" class="ui-button" data-size="md" data-variant="primary" :disabled="busy || sent" @click="decide(true)">{{ t(feedback.trim() === "" ? "plan.approve" : "plan.approveWithNotes") }}</button>
        <kbd v-if="keyboard !== false && feedback.trim() === ''" class="ui-kbd" aria-hidden="true">{{ approveKeys }}</kbd>
      </span>
    </div>
  </article>
</template>

<style scoped>
.plan-header-actions { display: inline-flex; flex: none; align-items: center; gap: var(--space-1); }
.plan-body { max-height: min(50vh, 420px); margin-top: var(--space-3); overflow-y: auto; overscroll-behavior: contain; }
.plan-feedback { width: 100%; margin-top: var(--space-3); resize: vertical; }
.plan-action { display: inline-flex; align-items: center; gap: var(--space-1); }
</style>
