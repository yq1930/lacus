<script setup lang="ts">
import { computed, defineAsyncComponent, nextTick, onBeforeUnmount, onDeactivated, ref, useId, watch } from "vue"
import { useRouter } from "vue-router"
import { useI18n } from "vue-i18n"
import { ArrowUpRight, BellRing, Check, CheckCheck, CheckCircle2, ChevronDown, ChevronRight, FileText, HelpCircle, ShieldAlert, ShieldCheck, X } from "lucide-vue-next"
import { MAIN_BRANCH } from "../../rpc/protocol"
import { shortcutContext } from "../../app/shortcuts"
import { useDialogImeGuard } from "../../components/dialog-ime"
import { useSecretMask } from "../../secret-mask"
import { useChatStore } from "../../stores/chat"
import { useConnectionStore } from "../../stores/connection"
import { usePanesStore } from "../../stores/panes"
import { useToastStore } from "../../stores/toast"
import { useUiStore } from "../../stores/ui"
import { fileLanguage } from "../panes/files/file-language"
import { approvalReason } from "../session/backend-text"
import { diffLines, fileChangeKind, fileChangePath, type DiffLine } from "../session/transcript/tool-display"
import { useAttentionItems, type AttentionItem } from "./attention-items"

const DiffLines = defineAsyncComponent(() => import("../../components/DiffLines.vue"))

type FilterKind = "all" | "approvals" | "plans" | "questions"

const { t } = useI18n()
const router = useRouter()
const ui = useUiStore()
const chat = useChatStore()
const connection = useConnectionStore()
const panes = usePanesStore()
const toast = useToastStore()
const shown = useSecretMask()
const ime = useDialogImeGuard()
const mac = shortcutContext().mac
const titleId = useId()
const dialog = ref<HTMLDialogElement>()
const bodyEl = ref<HTMLElement>()
const filter = ref<FilterKind>("all")
const activeId = ref<string>()
const revisingPlanId = ref<string>()
const planFeedback = ref("")
const busyIds = ref<Record<string, boolean>>({})
const expandedDiffs = ref<Record<string, boolean>>({})
const batchProgress = ref<{ done: number; total: number }>()
let pressedBackdropOutside = false

const { items, counts } = useAttentionItems()

const safeApprovals = computed(() => items.value.filter(
  (item): item is Extract<AttentionItem, { kind: "approval" }> =>
    item.kind === "approval" && !item.isMember && item.risk?.level !== "danger" && !isBusy(item.id),
))

const availableFilters = computed<FilterKind[]>(() => {
  const list: FilterKind[] = ["all"]
  if (counts.value.approvals > 0) list.push("approvals")
  if (counts.value.plans > 0) list.push("plans")
  if (counts.value.questions > 0) list.push("questions")
  return list
})

const DIFF_PREVIEW_LINES = 10

function approvalDiff(item: Extract<AttentionItem, { kind: "approval" }>): { lines: DiffLine[]; shownLines: DiffLine[]; total: number; added: number; removed: number; lang?: string } | undefined {
  if (item.isMember) return undefined
  const kind = fileChangeKind(item.toolName)
  const input = item.approval.call.input
  const path = fileChangePath(input)
  let rawLines: DiffLine[] = []
  if (kind === "edit") {
    rawLines = diffLines(input, undefined)
  } else if (kind === "write" && typeof input.content === "string" && input.content !== "") {
    rawLines = input.content.split("\n").map((text, index) => ({ sign: "+" as const, line: index + 1, text }))
  }
  if (rawLines.length === 0) return undefined
  let added = 0
  let removed = 0
  for (const line of rawLines) {
    if (line.sign === "+") added++
    else if (line.sign === "-") removed++
  }
  const masked = rawLines.map((line) => ({ ...line, text: shown.value(line.text) }))
  const isExpanded = expandedDiffs.value[item.id] === true
  const shownLines = isExpanded ? masked : masked.slice(0, DIFF_PREVIEW_LINES)
  return {
    lines: masked,
    shownLines,
    total: masked.length,
    added,
    removed,
    ...(path === undefined ? {} : { lang: fileLanguage(path) }),
  }
}

function toggleDiffExpand(id: string): void {
  expandedDiffs.value = { ...expandedDiffs.value, [id]: expandedDiffs.value[id] !== true }
}

let unmounted = false

async function approveAllSafe(): Promise<void> {
  if (batchProgress.value !== undefined) return
  const snapshot = [...safeApprovals.value]
  if (snapshot.length === 0) return
  batchProgress.value = { done: 0, total: snapshot.length }
  let succeeded = 0
  let failed = 0
  // Every approval of the batch is busy from the start, so a single action cannot answer one beside it.
  const locked = new Set(snapshot.map((item) => item.id))
  for (const id of locked) setBusy(id, true)
  try {
    for (const item of snapshot) {
      if (unmounted || !ui.attentionDockOpen) break
      const stillPending = chat.views[item.sessionId]?.approvals.some(
        (approval) => approval.branchId === item.approval.branchId && approval.requestId === item.approval.requestId,
      )
      if (!stillPending) {
        locked.delete(item.id)
        setBusy(item.id, false)
        if (batchProgress.value !== undefined) {
          batchProgress.value = { done: batchProgress.value.done + 1, total: snapshot.length }
        }
        continue
      }
      try {
        await chat.respond(item.sessionId, item.approval, "allow")
        succeeded++
      } catch {
        failed++
      } finally {
        locked.delete(item.id)
        if (!unmounted) {
          setBusy(item.id, false)
          if (batchProgress.value !== undefined) {
            batchProgress.value = { done: batchProgress.value.done + 1, total: snapshot.length }
          }
        }
      }
    }
    if (!unmounted) {
      if (failed === 0 && succeeded > 0) {
        toast.push({ tone: "success", title: t("attention.batchApproved", { count: succeeded }, succeeded) })
      } else if (succeeded > 0) {
        toast.push({ tone: "info", title: t("attention.batchPartial", { succeeded, failed }) })
      } else if (failed > 0) {
        toast.push({ tone: "danger", title: t("attention.actionFailed") })
      }
    }
  } finally {
    if (!unmounted) {
      for (const id of locked) setBusy(id, false)
      batchProgress.value = undefined
    }
  }
}

const filteredItems = computed<AttentionItem[]>(() => {
  if (filter.value === "all") return items.value
  if (filter.value === "approvals") return items.value.filter((item) => item.kind === "approval" || item.kind === "unloaded-approval")
  if (filter.value === "plans") return items.value.filter((item) => item.kind === "plan")
  return items.value.filter((item) => item.kind === "question")
})

const showFilters = computed(() => {
  const categories = [counts.value.approvals > 0, counts.value.plans > 0, counts.value.questions > 0].filter(Boolean).length
  return categories > 1
})

watch(counts, (next) => {
  if (filter.value === "approvals" && next.approvals === 0) filter.value = "all"
  else if (filter.value === "plans" && next.plans === 0) filter.value = "all"
  else if (filter.value === "questions" && next.questions === 0) filter.value = "all"
})

watch(() => filteredItems.value.map((item) => item.id), (ids) => {
  if (activeId.value !== undefined && ids.includes(activeId.value)) return
  activeId.value = ids[0]
}, { immediate: true })

function onDialogClose(): void {
  revisingPlanId.value = undefined
  planFeedback.value = ""
  ui.attentionDockOpen = false
}

function close(): void {
  revisingPlanId.value = undefined
  planFeedback.value = ""
  if (dialog.value?.open === true) dialog.value.close()
  ui.attentionDockOpen = false
}

watch(activeId, (next) => {
  if (revisingPlanId.value !== undefined && revisingPlanId.value !== next) {
    revisingPlanId.value = undefined
    planFeedback.value = ""
  }
})

watch(() => ui.attentionDockOpen, async (open) => {
  await nextTick()
  const element = dialog.value
  if (element === undefined || ui.attentionDockOpen !== open || !element.isConnected) return
  if (open && !element.open) {
    filter.value = "all"
    ime.composing.value = false
    element.showModal()
    activeId.value = filteredItems.value[0]?.id
    bodyEl.value?.focus({ preventScroll: true })
  } else if (!open && element.open) {
    element.close()
  }
}, { immediate: true })

onDeactivated(() => close())
onBeforeUnmount(() => {
  unmounted = true
  close()
})

function onCancel(event: Event): void {
  ime.cancel(event, () => {
    if (revisingPlanId.value !== undefined) cancelPlanRevision()
    else close()
  })
}

/** Fallback light-dismiss for browsers without native `closedby="any"` support (e.g. Safari/WKWebView). */
function isOutsideDialog(event: PointerEvent): boolean {
  const element = dialog.value
  if (element === undefined) return false
  const box = element.getBoundingClientRect()
  return event.clientX < box.left || event.clientX > box.right || event.clientY < box.top || event.clientY > box.bottom
}

function onDialogPointerDown(event: PointerEvent): void {
  if (typeof HTMLDialogElement !== "undefined" && "closedBy" in HTMLDialogElement.prototype) return
  pressedBackdropOutside = event.target === dialog.value && isOutsideDialog(event)
}

function onDialogPointerUp(event: PointerEvent): void {
  if (typeof HTMLDialogElement !== "undefined" && "closedBy" in HTMLDialogElement.prototype) return
  const shouldClose = pressedBackdropOutside && isOutsideDialog(event)
  pressedBackdropOutside = false
  if (shouldClose) dialog.value?.close()
}

function setBusy(id: string, value: boolean): void {
  if (value) busyIds.value = { ...busyIds.value, [id]: true }
  else {
    const { [id]: _, ...rest } = busyIds.value
    busyIds.value = rest
  }
}

function isBusy(id: string): boolean {
  return busyIds.value[id] === true
}

function actionLabelOf(item: Extract<AttentionItem, { kind: "approval" }>): string {
  if (item.isMember) return t("prompt.memberPending")
  return item.toolLabelKey === "prompt.useTool" ? item.toolName : t(item.toolLabelKey)
}

function reasonOf(item: Extract<AttentionItem, { kind: "approval" }>): string | undefined {
  return approvalReason(t, item.reason)
}

async function jumpTo(item: AttentionItem): Promise<void> {
  close()
  await router.push({ name: "chat-session", params: { sessionId: item.sessionId } })
  if (item.branchId !== MAIN_BRANCH) panes.openLine(item.sessionId, item.branchId)
}

function loadInline(item: Extract<AttentionItem, { kind: "unloaded-approval" }>): void {
  chat.open(item.sessionId)
}

async function runItemAction(id: string, work: () => Promise<void>, successTitle?: string): Promise<void> {
  if (isBusy(id)) return
  setBusy(id, true)
  try {
    await work()
    if (!unmounted && successTitle !== undefined) toast.push({ tone: "success", title: successTitle })
  } catch (cause) {
    if (!unmounted) {
      toast.push({
        tone: "danger",
        title: t("attention.actionFailed"),
        description: cause instanceof Error ? cause.message : String(cause),
      })
    }
  } finally {
    if (!unmounted) setBusy(id, false)
  }
}

function allowApproval(item: Extract<AttentionItem, { kind: "approval" }>, mode: "once" | "session" | "always"): void {
  void runItemAction(item.id, async () => {
    if (mode === "session") await chat.allowForSession(item.sessionId, item.approval, "file")
    else if (mode === "always") await chat.allowAlways(item.sessionId, item.approval)
    else await chat.respond(item.sessionId, item.approval, "allow")
  }, t("attention.approved"))
}

function denyApproval(item: Extract<AttentionItem, { kind: "approval" }>): void {
  void runItemAction(item.id, async () => {
    await chat.respond(item.sessionId, item.approval, "deny")
  }, t("attention.denied"))
}

function approvePlan(item: Extract<AttentionItem, { kind: "plan" }>): void {
  void runItemAction(item.id, async () => {
    await chat.reviewPlan(item.sessionId, item.review, true)
  }, t("attention.planApproved"))
}

function openPlanRevision(item: Extract<AttentionItem, { kind: "plan" }>): void {
  activeId.value = item.id
  if (revisingPlanId.value !== item.id) planFeedback.value = ""
  revisingPlanId.value = item.id
  void nextTick(() => {
    dialog.value?.querySelector<HTMLInputElement>("[data-plan-revise-input]")?.focus()
  })
}

function cancelPlanRevision(): void {
  revisingPlanId.value = undefined
  planFeedback.value = ""
  bodyEl.value?.focus({ preventScroll: true })
}

function submitPlanRevision(item: Extract<AttentionItem, { kind: "plan" }>): void {
  const feedback = planFeedback.value.trim()
  if (feedback === "" || isBusy(item.id)) return
  void runItemAction(item.id, async () => {
    await chat.reviewPlan(item.sessionId, item.review, false, feedback)
    if (!unmounted && revisingPlanId.value === item.id) {
      revisingPlanId.value = undefined
      planFeedback.value = ""
    }
  }, t("attention.planRevised"))
}

function onPlanFeedbackKeydown(event: KeyboardEvent, item: Extract<AttentionItem, { kind: "plan" }>): void {
  if (ime.active(event)) {
    if (event.key === "Enter" || event.key === "Escape") {
      event.preventDefault()
      event.stopPropagation()
    }
    return
  }
  if (event.key === "Escape") {
    event.preventDefault()
    event.stopPropagation()
    cancelPlanRevision()
    return
  }
  if (event.key === "Enter" && !event.shiftKey && !event.metaKey && !event.ctrlKey && !event.altKey) {
    if (planFeedback.value.trim() !== "") {
      event.preventDefault()
      event.stopPropagation()
      submitPlanRevision(item)
    }
  }
}

function inlineQuestion(item: Extract<AttentionItem, { kind: "question" }>) {
  const questions = item.question.questions
  if (questions.length !== 1) return undefined
  const only = questions[0]
  if (only === undefined || only.multiSelect || only.options.length === 0) return undefined
  return only
}

function answerQuickOption(item: Extract<AttentionItem, { kind: "question" }>, questionId: string, label: string): void {
  void runItemAction(item.id, async () => {
    await chat.answerQuestion(item.sessionId, item.question, [{ questionId, selected: [label] }])
  }, t("attention.questionAnswered"))
}

function declineQuestion(item: Extract<AttentionItem, { kind: "question" }>): void {
  void runItemAction(item.id, async () => {
    await chat.answerQuestion(item.sessionId, item.question, undefined)
  }, t("attention.questionDeclined"))
}

function scrollActiveIntoView(): void {
  void nextTick(() => {
    const element = dialog.value
    if (element === undefined) return
    const cards = [...element.querySelectorAll<HTMLElement>("[data-attention-id]")]
    cards.find((card) => card.dataset.attentionId === activeId.value)?.scrollIntoView?.({ block: "nearest" })
  })
}

function moveSelection(delta: 1 | -1): void {
  const list = filteredItems.value
  if (list.length === 0) return
  const index = list.findIndex((item) => item.id === activeId.value)
  const next = index < 0 ? 0 : (index + delta + list.length) % list.length
  activeId.value = list[next]!.id
  if (typeof document !== "undefined" && document.activeElement instanceof HTMLButtonElement && dialog.value?.contains(document.activeElement)) {
    bodyEl.value?.focus({ preventScroll: true })
  }
  scrollActiveIntoView()
}

const activeIndex = computed(() => filteredItems.value.findIndex((item) => item.id === activeId.value))
const activeItem = computed(() => activeIndex.value >= 0 ? filteredItems.value[activeIndex.value] : undefined)
const activeApprovalDiffToggleable = computed(() => {
  const current = activeItem.value
  if (current?.kind !== "approval" || current.isMember) return false
  const diff = approvalDiff(current)
  return diff !== undefined && diff.total > DIFF_PREVIEW_LINES
})
const activeInlineQuestion = computed(() => {
  const current = activeItem.value
  return current?.kind === "question" ? inlineQuestion(current) : undefined
})

function onDialogKeydown(event: KeyboardEvent): void {
  if (ime.active(event)) {
    if (event.key === "Escape") event.stopPropagation()
    return
  }
  const target = event.target
  if (target instanceof HTMLElement && (target.isContentEditable || ["INPUT", "TEXTAREA", "SELECT"].includes(target.tagName))) return
  const current = activeItem.value
  if (event.altKey && !event.metaKey && !event.ctrlKey && !event.shiftKey && !event.repeat && /^Digit[1-9]$/.test(event.code)) {
    if (current?.kind === "question" && !isBusy(current.id)) {
      const single = inlineQuestion(current)
      const option = single?.options[Number(event.code.slice(5)) - 1]
      if (single !== undefined && option !== undefined) {
        event.preventDefault()
        answerQuickOption(current, single.id, option.label)
      }
    }
    return
  }
  if (event.metaKey || event.ctrlKey || event.altKey) return
  const lowerKey = event.key.toLowerCase()
  if (event.key === "ArrowDown" || (!event.shiftKey && lowerKey === "j")) {
    event.preventDefault()
    moveSelection(1)
    return
  }
  if (event.key === "ArrowUp" || (!event.shiftKey && lowerKey === "k")) {
    event.preventDefault()
    moveSelection(-1)
    return
  }
  if (showFilters.value && !event.shiftKey && !event.repeat && /^[1-4]$/.test(event.key)) {
    const nextFilter = availableFilters.value[Number(event.key) - 1]
    if (nextFilter !== undefined) {
      event.preventDefault()
      filter.value = nextFilter
      return
    }
  }
  if (!showFilters.value && !event.shiftKey && !event.repeat && /^[1-9]$/.test(event.key)) {
    if (current?.kind === "question" && !isBusy(current.id)) {
      const single = inlineQuestion(current)
      const option = single?.options[Number(event.key) - 1]
      if (single !== undefined && option !== undefined) {
        event.preventDefault()
        answerQuickOption(current, single.id, option.label)
        return
      }
    }
  }
  if (current === undefined) return
  if (event.key === "Enter" && !event.repeat && !(target instanceof HTMLButtonElement)) {
    event.preventDefault()
    void jumpTo(current)
    return
  }
  if (event.repeat || event.shiftKey) return
  if (current.kind === "approval" && !current.isMember && !isBusy(current.id)) {
    if (lowerKey === "y") {
      event.preventDefault()
      if (current.risk?.level === "danger") {
        toast.push({ tone: "danger", title: t("attention.dangerConfirmHint") })
        return
      }
      allowApproval(current, "once")
    } else if (lowerKey === "s" && current.canSessionGrant) {
      event.preventDefault()
      if (current.risk?.level === "danger") {
        toast.push({ tone: "danger", title: t("attention.dangerConfirmHint") })
        return
      }
      allowApproval(current, "session")
    } else if (lowerKey === "n") {
      event.preventDefault()
      denyApproval(current)
    } else if (lowerKey === "d" && activeApprovalDiffToggleable.value) {
      event.preventDefault()
      toggleDiffExpand(current.id)
    }
  } else if (current.kind === "plan" && !isBusy(current.id)) {
    if (lowerKey === "y") {
      event.preventDefault()
      approvePlan(current)
    } else if (lowerKey === "r") {
      event.preventDefault()
      openPlanRevision(current)
    }
  } else if (current.kind === "question" && !isBusy(current.id) && lowerKey === "n") {
    event.preventDefault()
    declineQuestion(current)
  }
}
</script>

<template>
  <dialog
    ref="dialog"
    class="ui-dialog attention-dock"
    data-size="lg"
    closedby="any"
    :aria-labelledby="titleId"
    @cancel="onCancel"
    @compositionstart="ime.onCompositionStart"
    @compositionend="ime.onCompositionEnd"
    @close="onDialogClose"
    @pointerdown="onDialogPointerDown"
    @pointerup="onDialogPointerUp"
    @keydown="onDialogKeydown"
  >
    <header class="ui-dialog-header attention-header">
      <div class="attention-title-wrap">
        <div class="attention-title-row">
          <BellRing :size="18" class="attention-title-icon" aria-hidden="true" />
          <h2 :id="titleId" class="ui-dialog-title">{{ t("attention.dockTitle") }}</h2>
          <span v-if="counts.total > 0" class="ui-badge" data-tone="warning" data-size="sm" data-mono>{{ counts.total }}</span>
        </div>
        <p class="attention-subtitle">{{ t("attention.dockSubtitle") }}</p>
      </div>
      <button type="button" class="ui-icon-button ui-dialog-close" data-variant="ghost" data-size="sm" :aria-label="t('common.close')" @click="close">
        <X aria-hidden="true" />
      </button>
    </header>

    <div v-if="showFilters || safeApprovals.length >= 2 || batchProgress" class="attention-toolbar">
      <div v-if="showFilters" class="attention-filters" role="group" :aria-label="t('attention.dockTitle')">
        <button type="button" class="ui-chip" :aria-pressed="filter === 'all'" @click="filter = 'all'">
          {{ t("attention.filterAll") }}<span class="ui-badge" data-size="sm" data-mono>{{ counts.total }}</span>
        </button>
        <button v-if="counts.approvals > 0" type="button" class="ui-chip" :aria-pressed="filter === 'approvals'" @click="filter = 'approvals'">
          {{ t("attention.filterApprovals") }}<span class="ui-badge" data-size="sm" data-mono>{{ counts.approvals }}</span>
        </button>
        <button v-if="counts.plans > 0" type="button" class="ui-chip" :aria-pressed="filter === 'plans'" @click="filter = 'plans'">
          {{ t("attention.filterPlans") }}<span class="ui-badge" data-size="sm" data-mono>{{ counts.plans }}</span>
        </button>
        <button v-if="counts.questions > 0" type="button" class="ui-chip" :aria-pressed="filter === 'questions'" @click="filter = 'questions'">
          {{ t("attention.filterQuestions") }}<span class="ui-badge" data-size="sm" data-mono>{{ counts.questions }}</span>
        </button>
      </div>
      <button
        v-if="safeApprovals.length >= 2 || batchProgress"
        type="button"
        class="ui-button attention-batch-safe"
        data-variant="secondary"
        data-size="xs"
        :disabled="batchProgress !== undefined"
        v-tooltip="t('attention.approveAllSafeHint')"
        @click="approveAllSafe"
      >
        <CheckCheck :size="14" aria-hidden="true" />
        <template v-if="batchProgress">{{ t("attention.approvingBatch", batchProgress) }}</template>
        <template v-else>{{ t("attention.approveAllSafe", { count: safeApprovals.length }) }}</template>
      </button>
    </div>

    <div ref="bodyEl" class="attention-body" tabindex="-1">
      <div v-if="filteredItems.length === 0" class="attention-empty" role="status">
        <CheckCircle2 :size="28" class="attention-empty-icon" aria-hidden="true" />
        <strong>{{ t("attention.allClear") }}</strong>
        <p>{{ t("attention.allClearHint") }}</p>
      </div>

      <ul v-else class="attention-list">
        <li
          v-for="item in filteredItems"
          :key="item.id"
          class="attention-card"
          :class="{ 'is-active': item.id === activeId, 'is-danger': item.kind === 'approval' && item.risk?.level === 'danger' }"
          :data-attention-id="item.id"
          @mouseenter="revisingPlanId === undefined && (activeId = item.id)"
        >
          <div class="attention-card-head">
            <div class="attention-card-meta">
              <span
                class="ui-badge"
                data-size="sm"
                :data-tone="item.kind === 'approval' && item.risk?.level === 'danger' ? 'danger' : item.kind === 'approval' || item.kind === 'unloaded-approval' ? 'warning' : 'primary'"
              >
                <ShieldAlert v-if="item.kind === 'approval' && item.risk?.level === 'danger'" :size="12" aria-hidden="true" />
                <ShieldCheck v-else-if="item.kind === 'approval' || item.kind === 'unloaded-approval'" :size="12" aria-hidden="true" />
                <FileText v-else-if="item.kind === 'plan'" :size="12" aria-hidden="true" />
                <HelpCircle v-else :size="12" aria-hidden="true" />
                {{ t(item.kind === 'plan' ? 'attention.kindPlan' : item.kind === 'question' ? 'attention.kindQuestion' : 'attention.kindApproval') }}
              </span>
              <span class="attention-session-title">{{ item.sessionTitle }}</span>
              <span v-if="item.workspace" class="attention-meta-chip">{{ item.workspace }}</span>
              <span v-if="item.branchLabel" class="attention-meta-chip">{{ item.branchLabel }}</span>
              <span v-if="item.isSubagent" class="ui-badge" data-size="sm">{{ t("attention.subagent") }}</span>
            </div>
            <button type="button" class="ui-button attention-jump" data-variant="ghost" data-size="xs" @click="jumpTo(item)">
              {{ t("attention.jump") }}<kbd v-if="item.id === activeId" class="ui-kbd attention-btn-kbd" aria-hidden="true">↵</kbd><ArrowUpRight :size="13" aria-hidden="true" />
            </button>
          </div>

          <template v-if="item.kind === 'approval'">
            <div class="attention-detail">
              <div class="attention-action-line">
                <strong>{{ actionLabelOf(item) }}</strong>
                <span v-if="item.risk" class="ui-badge" data-size="sm" :data-tone="item.risk.level">{{ t(item.risk.reason) }}</span>
              </div>
              <pre v-if="item.summary" class="attention-code">{{ shown(item.summary) }}</pre>
              <template v-for="(diff, dIdx) in [approvalDiff(item)]" :key="dIdx">
                <div v-if="diff" class="attention-diff">
                  <div class="attention-diff-head">
                    <span class="attention-diff-stats" aria-hidden="true">
                      <span v-if="diff.added > 0" class="is-added">+{{ diff.added }}</span>
                      <span v-if="diff.removed > 0" class="is-removed">−{{ diff.removed }}</span>
                    </span>
                    <button
                      v-if="diff.total > DIFF_PREVIEW_LINES"
                      type="button"
                      class="ui-button attention-diff-toggle"
                      data-variant="ghost"
                      data-size="xs"
                      :aria-expanded="expandedDiffs[item.id] === true"
                      @click="toggleDiffExpand(item.id)"
                    >
                      <ChevronDown v-if="expandedDiffs[item.id] === true" :size="12" aria-hidden="true" />
                      <ChevronRight v-else :size="12" aria-hidden="true" />
                      {{ expandedDiffs[item.id] === true ? t("attention.collapseDiff") : t("attention.expandDiff", { count: diff.total }) }}
                      <kbd v-if="item.id === activeId" class="ui-kbd attention-btn-kbd" aria-hidden="true">D</kbd>
                    </button>
                  </div>
                  <div class="attention-diff-body">
                    <DiffLines :lines="diff.shownLines" :lang="diff.lang" numbered />
                  </div>
                </div>
              </template>
              <p v-if="reasonOf(item)" class="attention-reason">{{ reasonOf(item) }}</p>
            </div>
            <div class="attention-actions">
              <template v-if="!item.isMember">
                <button
                  type="button"
                  class="ui-button"
                  :data-variant="item.risk?.level === 'danger' ? 'danger' : 'primary'"
                  data-size="sm"
                  :disabled="isBusy(item.id)"
                  @click="allowApproval(item, 'once')"
                >
                  <Check :size="14" aria-hidden="true" />{{ t("prompt.allowOnce") }}<kbd v-if="item.id === activeId && item.risk?.level !== 'danger'" class="ui-kbd attention-btn-kbd" aria-hidden="true">Y</kbd>
                </button>
                <button
                  v-if="item.canSessionGrant"
                  type="button"
                  class="ui-button"
                  data-variant="secondary"
                  data-size="sm"
                  :disabled="isBusy(item.id)"
                  @click="allowApproval(item, 'session')"
                >
                  {{ t("prompt.allowSession") }}<kbd v-if="item.id === activeId && item.risk?.level !== 'danger'" class="ui-kbd attention-btn-kbd" aria-hidden="true">S</kbd>
                </button>
                <button
                  v-if="item.canAlwaysAllow && connection.supports('permission.rules') && connection.supports('permission.set_rules')"
                  type="button"
                  class="ui-button"
                  data-variant="secondary"
                  data-size="sm"
                  :disabled="isBusy(item.id)"
                  @click="allowApproval(item, 'always')"
                >
                  {{ t("prompt.allowAlways") }}
                </button>
              </template>
              <button
                v-else
                type="button"
                class="ui-button"
                data-variant="primary"
                data-size="sm"
                @click="jumpTo(item)"
              >
                {{ t("prompt.viewMember") }}
              </button>
              <button
                type="button"
                class="ui-button"
                data-variant="ghost"
                data-size="sm"
                :disabled="isBusy(item.id)"
                @click="denyApproval(item)"
              >
                {{ t("prompt.reject") }}<kbd v-if="item.id === activeId && !item.isMember" class="ui-kbd attention-btn-kbd" aria-hidden="true">N</kbd>
              </button>
            </div>
          </template>

          <template v-else-if="item.kind === 'unloaded-approval'">
            <p class="attention-preview">{{ t("attention.unloadedNote", { count: item.pendingCount }, item.pendingCount) }}</p>
            <div class="attention-actions">
              <button type="button" class="ui-button" data-variant="primary" data-size="sm" @click="loadInline(item)">
                {{ t("attention.loadInline") }}
              </button>
              <button type="button" class="ui-button" data-variant="secondary" data-size="sm" @click="jumpTo(item)">
                {{ t("attention.jump") }}
              </button>
            </div>
          </template>

          <template v-else-if="item.kind === 'plan'">
            <p v-if="item.preview" class="attention-preview">{{ shown(item.preview) }}</p>
            <div class="attention-actions">
              <button type="button" class="ui-button" data-variant="primary" data-size="sm" :disabled="isBusy(item.id)" @click="approvePlan(item)">
                <Check :size="14" aria-hidden="true" />{{ t("attention.approvePlan") }}<kbd v-if="item.id === activeId" class="ui-kbd attention-btn-kbd" aria-hidden="true">Y</kbd>
              </button>
              <button type="button" class="ui-button" data-variant="secondary" data-size="sm" :disabled="isBusy(item.id)" :aria-expanded="revisingPlanId === item.id" @click="revisingPlanId === item.id ? cancelPlanRevision() : openPlanRevision(item)">
                {{ t("attention.revisePlan") }}<kbd v-if="item.id === activeId" class="ui-kbd attention-btn-kbd" aria-hidden="true">R</kbd>
              </button>
              <button type="button" class="ui-button" data-variant="ghost" data-size="sm" @click="jumpTo(item)">
                {{ t("attention.openPlan") }}
              </button>
            </div>
            <form v-if="revisingPlanId === item.id" class="attention-revise-form" @submit.prevent="submitPlanRevision(item)">
              <input
                v-model="planFeedback"
                data-plan-revise-input
                type="text"
                class="ui-field attention-revise-input"
                data-size="sm"
                :placeholder="t('attention.planFeedbackPlaceholder')"
                :aria-label="t('attention.planFeedbackPlaceholder')"
                :disabled="isBusy(item.id)"
                @keydown="onPlanFeedbackKeydown($event, item)"
                @compositionstart="ime.onCompositionStart"
                @compositionend="ime.onCompositionEnd"
                @blur="ime.composing.value = false"
              >
              <button type="submit" class="ui-button" data-variant="primary" data-size="sm" :disabled="isBusy(item.id) || planFeedback.trim() === ''">
                {{ t("attention.sendRevision") }}
              </button>
              <button type="button" class="ui-button" data-variant="ghost" data-size="sm" :disabled="isBusy(item.id)" @click="cancelPlanRevision">
                {{ t("common.cancel") }}
              </button>
            </form>
          </template>

          <template v-else>
            <p v-if="item.prompt" class="attention-preview">{{ shown(item.prompt) }}</p>
            <template v-for="(single, qIdx) in [inlineQuestion(item)]" :key="qIdx">
              <div v-if="single" class="attention-quick-options" role="group" :aria-label="t('attention.quickAnswerHint')">
                <button
                  v-for="(option, optIdx) in single.options"
                  :key="optIdx"
                  type="button"
                  class="ui-button attention-quick-option"
                  data-variant="secondary"
                  data-size="sm"
                  :disabled="isBusy(item.id)"
                  v-tooltip="option.description ? shown(option.description) : undefined"
                  @click="answerQuickOption(item, single.id, option.label)"
                >
                  <span class="attention-quick-option-label">{{ shown(option.label) }}</span>
                  <kbd v-if="item.id === activeId && optIdx < 9" class="ui-kbd attention-btn-kbd" aria-hidden="true">{{ showFilters ? (mac ? "⌥" : "Alt+") : "" }}{{ optIdx + 1 }}</kbd>
                </button>
              </div>
            </template>
            <div class="attention-actions">
              <button type="button" class="ui-button" :data-variant="inlineQuestion(item) ? 'secondary' : 'primary'" data-size="sm" @click="jumpTo(item)">
                {{ t("attention.answerInSession") }}
              </button>
              <button type="button" class="ui-button" data-variant="ghost" data-size="sm" :disabled="isBusy(item.id)" @click="declineQuestion(item)">
                {{ t("question.decline") }}<kbd v-if="item.id === activeId" class="ui-kbd attention-btn-kbd" aria-hidden="true">N</kbd>
              </button>
            </div>
          </template>
        </li>
      </ul>
    </div>

    <footer class="attention-footer" aria-hidden="true">
      <div class="attention-footer-keys">
        <span v-if="showFilters">{{ t("attention.keys.filter") }} <kbd class="ui-kbd">1–{{ availableFilters.length }}</kbd></span>
        <span>{{ t("attention.keys.select") }} <kbd class="ui-kbd">↑</kbd><kbd class="ui-kbd">↓</kbd><kbd class="ui-kbd">J</kbd><kbd class="ui-kbd">K</kbd></span>
        <span v-if="activeItem">{{ t("attention.keys.open") }} <kbd class="ui-kbd">↵</kbd></span>
        <span v-if="(activeItem?.kind === 'approval' && !activeItem.isMember && activeItem.risk?.level !== 'danger') || activeItem?.kind === 'plan'">{{ t("attention.keys.allow") }} <kbd class="ui-kbd">Y</kbd></span>
        <span v-if="activeItem?.kind === 'plan'">{{ t("attention.keys.revise") }} <kbd class="ui-kbd">R</kbd></span>
        <span v-if="activeInlineQuestion">{{ t("attention.keys.pickOption") }} <kbd class="ui-kbd">{{ showFilters ? (mac ? "⌥" : "Alt+") : "" }}{{ activeInlineQuestion.options.length === 1 ? "1" : `1–${Math.min(9, activeInlineQuestion.options.length)}` }}</kbd></span>
        <span v-if="activeItem?.kind === 'approval' && !activeItem.isMember && activeItem.canSessionGrant && activeItem.risk?.level !== 'danger'">{{ t("attention.keys.session") }} <kbd class="ui-kbd">S</kbd></span>
        <span v-if="(activeItem?.kind === 'approval' && !activeItem.isMember) || activeItem?.kind === 'question'">{{ t("attention.keys.deny") }} <kbd class="ui-kbd">N</kbd></span>
        <span v-if="activeApprovalDiffToggleable">{{ t("attention.keys.diff") }} <kbd class="ui-kbd">D</kbd></span>
        <span>{{ t("common.close") }} <kbd class="ui-kbd">Esc</kbd></span>
      </div>
      <span v-if="filteredItems.length > 0 && activeIndex >= 0" class="attention-footer-count">{{ activeIndex + 1 }} / {{ filteredItems.length }}</span>
    </footer>
  </dialog>
</template>

<style scoped>
.attention-dock { width: min(720px, calc(100vw - var(--space-8))); height: min(640px, calc(100dvh - var(--space-8))); flex-direction: column; }
.attention-dock[open] { display: flex; }
.attention-header { align-items: flex-start; gap: var(--space-3); }
.attention-title-wrap { display: flex; flex-direction: column; gap: 2px; min-width: 0; }
.attention-title-row { display: flex; align-items: center; gap: var(--space-2); }
.attention-title-icon { color: var(--primary-ink); flex: none; }
.attention-subtitle { margin: 0; color: var(--muted-foreground); font-size: var(--text-sm); }
.attention-toolbar { display: flex; flex-wrap: wrap; align-items: center; justify-content: space-between; gap: var(--space-2); margin-top: var(--space-3); }
.attention-filters { display: flex; gap: var(--space-1); overflow-x: auto; scrollbar-width: none; }
.attention-filters::-webkit-scrollbar { display: none; }
.attention-filters .ui-chip:has(> .ui-badge) { gap: 5px; padding-right: 4px; }
.attention-filters .ui-badge { min-width: 18px; height: 18px; padding: 0 5px; font-size: var(--text-2xs); }
.attention-batch-safe { flex: none; margin-left: auto; }
.attention-diff { overflow: hidden; border: 1px solid var(--border); border-radius: var(--radius-md); background: var(--background); }
.attention-diff-head { display: flex; align-items: center; justify-content: space-between; gap: var(--space-2); padding: 4px var(--space-2); border-bottom: 1px solid color-mix(in oklab, var(--border) 70%, transparent); background: color-mix(in oklab, var(--muted) 55%, transparent); }
.attention-diff-stats { display: inline-flex; align-items: center; gap: 6px; font-family: var(--font-mono); font-size: var(--text-2xs); font-variant-numeric: tabular-nums; }
.attention-diff-stats .is-added { color: var(--success); }
.attention-diff-stats .is-removed { color: var(--danger); }
.attention-diff-toggle { gap: 3px; }
.attention-diff-body { max-height: 220px; overflow: auto; }
.attention-body { min-height: 0; flex: 1; overflow-y: auto; overscroll-behavior: contain; margin: var(--space-3) calc(-1 * var(--space-5)) 0; padding: 0 var(--space-5) var(--space-4); }
.attention-body:focus { outline: none; }
.attention-empty { display: flex; flex-direction: column; align-items: center; justify-content: center; gap: var(--space-2); min-height: 220px; text-align: center; color: var(--muted-foreground); }
.attention-empty-icon { color: var(--primary-ink); opacity: 0.8; }
.attention-empty strong { color: var(--foreground); font-size: var(--text-md); }
.attention-empty p { margin: 0; max-width: 360px; font-size: var(--text-sm); }
.attention-list { display: flex; flex-direction: column; gap: var(--space-3); margin: 0; padding: 0; list-style: none; }
.attention-card { display: flex; flex-direction: column; gap: var(--space-2); padding: var(--space-3); border: 1px solid var(--border); border-radius: var(--radius-lg); background: var(--card); transition: border-color var(--duration-hover) ease, background var(--duration-hover) ease; }
.attention-card.is-active { border-color: color-mix(in oklab, var(--primary) 50%, var(--border)); background: color-mix(in oklab, var(--primary-soft) 35%, var(--card)); }
.attention-card.is-danger { border-color: color-mix(in oklab, var(--danger) 45%, var(--border)); }
.attention-card-head { display: flex; align-items: center; justify-content: space-between; gap: var(--space-2); }
.attention-card-meta { display: flex; flex-wrap: wrap; align-items: center; gap: 6px; min-width: 0; }
.attention-session-title { font-size: var(--text-sm); font-weight: var(--weight-semibold); color: var(--foreground); overflow: hidden; text-overflow: ellipsis; white-space: nowrap; max-width: 260px; }
.attention-meta-chip { font-size: var(--text-xs); color: var(--muted-foreground); padding: 1px 6px; border-radius: var(--radius-sm); background: var(--muted); max-width: 180px; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.attention-jump { flex: none; }
.attention-detail { display: flex; flex-direction: column; gap: 6px; }
.attention-action-line { display: flex; flex-wrap: wrap; align-items: center; gap: var(--space-2); font-size: var(--text-sm); color: var(--foreground); }
.attention-code { margin: 0; padding: var(--space-2) var(--space-3); border-radius: var(--radius-md); background: var(--muted); color: var(--foreground); font-family: var(--font-mono); font-size: var(--text-xs); line-height: 1.45; white-space: pre-wrap; word-break: break-word; max-height: 96px; overflow-y: auto; }
.attention-reason, .attention-preview { margin: 0; font-size: var(--text-sm); color: var(--muted-foreground); line-height: 1.45; }
.attention-quick-options { display: flex; flex-wrap: wrap; align-items: center; gap: var(--space-1); }
.attention-quick-option { max-width: 100%; }
.attention-quick-option-label { min-width: 0; overflow: hidden; text-overflow: ellipsis; }
.attention-actions { display: flex; flex-wrap: wrap; align-items: center; gap: var(--space-2); padding-top: 2px; }
.attention-revise-form { display: flex; flex-wrap: wrap; align-items: center; gap: var(--space-2); margin-top: 2px; }
.attention-revise-input { flex: 1 1 160px; min-width: 160px; }
.attention-btn-kbd { margin-left: 4px; opacity: 0.8; }
.attention-actions .ui-button[data-variant="primary"] .attention-btn-kbd { border-color: color-mix(in oklab, currentColor 35%, transparent); background: color-mix(in oklab, currentColor 14%, transparent); color: inherit; }
.attention-footer { display: flex; align-items: center; justify-content: space-between; gap: var(--space-3); padding-top: var(--space-2); margin-top: var(--space-2); border-top: 1px solid var(--border); color: var(--muted-foreground); font-size: var(--text-xs); }
.attention-footer-keys { display: flex; flex-wrap: wrap; align-items: center; gap: var(--space-1) var(--space-3); }
.attention-footer-keys .ui-kbd { margin-left: 3px; }
.attention-footer-count { flex: none; font-family: var(--font-mono); font-variant-numeric: tabular-nums; }
</style>
