<script lang="ts">
/** When the operator last finished an approval in this page, and whether it was one of a waiting batch. */
let lastApprovedAt = Number.NEGATIVE_INFINITY
let lastApprovalHadQueue = false
const CONTINUOUS_APPROVAL_MS = 2_000
const CONTINUOUS_KEY_GRACE_MS = 80
</script>

<script setup lang="ts">
import { computed, defineAsyncComponent, nextTick, onActivated, onBeforeUnmount, onDeactivated, onMounted, ref, useId, watch } from "vue"
import { useI18n } from "vue-i18n"
import { ArrowUp, ChevronRight, Copy, Maximize2, Minimize2, Users } from "lucide-vue-next"
import type { ApprovalDecision, ApprovalRequest, MemberApprovalDescriptor } from "../../../rpc/protocol"
import { RpcError } from "../../../rpc/client"
import { getActivePinia } from "pinia"
import { copyText } from "../../../clipboard"
import { useSecretMask } from "../../../secret-mask"
import { recentlyComposing } from "../../../components/dialog-ime"
import { useChatStore } from "../../../stores/chat"
import { usePanesStore } from "../../../stores/panes"
import { useToastStore } from "../../../stores/toast"
import { fileLanguage } from "../../panes/files/file-language"
import type { TerminalSummary } from "../../../rpc/terminal"
import { alwaysRules, approvalRisk, dirGrant, dirGrantLabel, fileGrant, namesRules } from "../../../approvals"
import { approvalKeyDecision } from "../../panes/lines/line-state"
import { memberTask } from "../../panes/members/member-state"
import { diffLines, fileChangeKind, fileChangePath, resolveToolDisplay } from "../transcript/tool-display"
import { useComposerDrafts } from "./composer-drafts"
import { takeFocus } from "./prompt-focus"
import { approvalReason } from "../backend-text"

const DiffLines = defineAsyncComponent(() => import("../../../components/DiffLines.vue"))

/**
 * The tool approval prompt: it sits above the composer, names the action,
 * shows the call's input, and answers Deny or Allow (1/Enter/y, Escape/n); keys
 * pressed while it comes up, or in a run of typing, answer nothing. A
 * simple command also offers "Always allow" and a file tool offers "Allow for
 * this session"; each saves its rule or grant before it allows. "Reject and
 * say why" steers the operator's words into the line, then denies, so the
 * model reads them with the refusal at that tool result.
 */
const props = defineProps<{
  sessionId: string
  request: ApprovalRequest
  keyboard?: boolean
  rulesAvailable?: boolean
  /** Approvals waiting on the line, this one included; more than one shows this one's place. */
  waiting?: number
  /** The next waiting approvals, oldest first, shown as a compact queue preview. */
  upcoming?: readonly ApprovalRequest[]
}>()
const emit = defineEmits<{ openMember: [requestId: string] }>()
const { t } = useI18n()
/** Why it asks, in the interface's language; none when it would only name the mode. */
const reason = computed(() => approvalReason(t, props.request.reason))
const card = ref<HTMLElement>()
const titleId = useId()
const chat = useChatStore()
const pinia = getActivePinia()
const panes = pinia ? usePanesStore(pinia) : undefined
const toast = pinia ? useToastStore(pinia) : undefined
const shown = useSecretMask()
const drafts = useComposerDrafts()
const pending = ref(false)
const error = ref("")
const draftKey = computed(() => `session:${props.sessionId}:approval:${JSON.stringify([props.request.branchId, props.request.requestId])}`)
const kept = computed(() => drafts.keep(draftKey.value, () => ({ feedback: undefined as string | undefined, steered: false })))
/** The words sent with a denial; undefined while that field is closed. */
const feedback = computed({
  get: () => kept.value.feedback,
  set: (value) => {
    if (kept.value.feedback !== value) {
      kept.value.feedback = value
      kept.value.steered = false
    }
  },
})
const feedbackField = ref<HTMLInputElement>()

const isMember = computed(() => props.request.call.name === "member_approval_allow")
const sessionGrant = computed(() => !isMember.value && fileGrant(props.request) !== undefined)
const directoryGrant = computed(() => !isMember.value ? dirGrant(props.request) : undefined)
const directoryLabel = computed(() => directoryGrant.value === undefined ? "" : dirGrantLabel(directoryGrant.value))
/** Whether this card was shown as one of several waiting approvals; a three-card batch still counts after the first. */
const queuedAtOpen = ref((props.waiting ?? 1) > 1)
watch(() => props.waiting, (waiting) => { if ((waiting ?? 1) > 1) queuedAtOpen.value = true })
const savedRules = computed(() => (isMember.value || props.rulesAvailable !== true ? undefined : alwaysRules(props.request)))
const alwaysAllowed = computed(() => savedRules.value !== undefined)
/** The rules the "always" option saves, named when they are not the command as written. */
const alwaysLabel = computed(() => {
  const rules = savedRules.value
  return rules !== undefined && namesRules(props.request, rules)
    ? t("prompt.allowAlwaysRules", { rules: rules.map((rule) => rule.command).join(" · ") })
    : t("prompt.allowAlways")
})
const member = ref<MemberApprovalDescriptor>()
const loading = ref(false)
const retryable = ref(true)
let unmounted = false
let memberLoadSeq = 0
async function loadMember(rechecking = false): Promise<boolean> {
  const seq = ++memberLoadSeq
  const sessionId = props.sessionId
  const request = props.request
  loading.value = true
  error.value = ""
  try {
    const detail = await chat.memberApproval(sessionId, request)
    if (unmounted || seq !== memberLoadSeq || (!rechecking && pending.value)) return false
    if (detail.state === "ended") { await chat.respond(sessionId, request, "deny"); return false }
    if (unmounted || seq !== memberLoadSeq || (!rechecking && pending.value)) return false
    member.value = detail.descriptor
    return true
  } catch (cause) {
    if (unmounted || seq !== memberLoadSeq) return false
    member.value = undefined
    retryable.value = !(cause instanceof RpcError && cause.code === -32601)
    error.value = cause instanceof Error ? cause.message : t("prompt.memberUnavailable")
    return false
  } finally {
    if (!unmounted && seq === memberLoadSeq) loading.value = false
  }
}
const action = computed(() => member.value?.call ?? props.request.call)
const input = computed(() => action.value.input)
const display = computed(() => resolveToolDisplay(action.value.name, input.value))
const actionLabel = computed(() => display.value.labelKey === "prompt.useTool" ? action.value.name : t(display.value.labelKey))
const risk = computed(() => approvalRisk(action.value))
/** Who asks: the member's task by its first line, as the members panel names it. */
const memberName = computed(() => {
  const descriptor = member.value
  if (descriptor === undefined) return ""
  const members = chat.views?.[props.sessionId]?.members ?? []
  const found = members.find((candidate) => candidate.requestId === descriptor.delegationId) ?? members.find((candidate) => candidate.sessionId === descriptor.member.sessionId)
  const task = found === undefined ? "" : memberTask(found)
  return task === "" ? t("members.member") : task
})
const title = computed(() => !isMember.value ? t("prompt.actionRequest", { action: actionLabel.value })
  : member.value === undefined ? t("prompt.memberPending")
    : t("prompt.memberActionRequest", { member: memberName.value, action: actionLabel.value }))

function text(key: string): string | undefined {
  const value = input.value[key]
  return typeof value === "string" && value.trim() !== "" ? value : undefined
}

const name = computed(() => action.value.name.trim().toLowerCase())
/** The app a computer use call would control. */
const computerApp = computed(() => name.value === "computer" ? text("app") : undefined)
/**
 * The terminal a `terminal_run` call would stop or close: its title and folder where the Terminal
 * tab lists it by the id the call names. The list is read from the terminals store's state, so the
 * card does not bring in the store and the connection behind it.
 */
const terminalTarget = computed(() => {
  const named = name.value === "terminal_run" && input.value.action !== "run" ? text("terminal") : undefined
  if (named === undefined) return undefined
  const state = getActivePinia()?.state.value.terminals as { bySession?: Record<string, TerminalSummary[]> } | undefined
  const listed = state?.bySession?.[props.sessionId]?.find((terminal) => terminal.terminalId === named || terminal.title === named)
  return listed === undefined ? { title: named } : { title: listed.title, cwd: listed.cwd }
})
const fileKind = computed(() => fileChangeKind(action.value.name))
const filePath = computed(() => fileChangePath(input.value))
const edit = computed(() => fileKind.value === "edit" ? diffLines(input.value, undefined) : [])
const content = computed(() => fileKind.value === "write" ? text("content") : undefined)
const writePath = computed(() => fileKind.value === "write" ? filePath.value : undefined)
const existingWriteContent = ref<string>()
const writeView = ref<"diff" | "full">("diff")
let writeReadSeq = 0
let writeReadPending = false
let interruptedMemberLoad = false
let interruptedWriteRead = false

async function loadExistingWriteFile(): Promise<void> {
  const seq = ++writeReadSeq
  existingWriteContent.value = undefined
  writeReadPending = false
  const path = writePath.value
  if (path === undefined || content.value === undefined || typeof chat.readFile !== "function") return
  writeReadPending = true
  try {
    const view = await chat.readFile(props.sessionId, path)
    if (unmounted || seq !== writeReadSeq) return
    if (view.kind === "text" && !view.truncated) existingWriteContent.value = view.text
  } catch {
    // New file or unreadable target: fall back cleanly to full-content preview.
  } finally {
    if (seq === writeReadSeq) writeReadPending = false
  }
}

const writeDiff = computed(() => {
  const next = content.value
  const existing = existingWriteContent.value
  if (next === undefined || existing === undefined || existing === next) return []
  return diffLines({ oldText: existing, newText: next }, undefined)
})
const writeDiffStats = computed(() => {
  let added = 0
  let removed = 0
  for (const line of writeDiff.value) {
    if (line.sign === "+") added++
    else if (line.sign === "-") removed++
  }
  return { added, removed }
})
const showingWriteDiff = computed(() => writeDiff.value.length > 0 && writeView.value === "diff")
const editDiffStats = computed(() => {
  let added = 0
  let removed = 0
  for (const line of edit.value) {
    if (line.sign === "+") added++
    else if (line.sign === "-") removed++
  }
  return { added, removed }
})
const activeDiffStats = computed(() => edit.value.length > 0 ? editDiffStats.value : writeDiff.value.length > 0 ? writeDiffStats.value : undefined)
const contentLineCount = computed(() => edit.value.length > 0 ? edit.value.length : content.value === undefined ? 0 : content.value.split("\n").length)
const longWrite = computed(() => edit.value.length > 20 || (!showingWriteDiff.value && content.value !== undefined && contentLineCount.value > 20))
const writeExpanded = ref(false)
const commandText = computed(() => text("command") ?? "")
const longCommand = computed(() => commandText.value.split("\n").length > 8 || commandText.value.length > 420)
const commandExpanded = ref(false)
const dangerRisk = computed(() => risk.value?.level === "danger")
const approveKey = computed(() => dangerRisk.value ? "⇧↵" : "↵")
const approveShortcuts = computed(() => dangerRisk.value ? "Shift+Enter" : "1 Enter Y")
type DecisionId = "allow" | "session" | "dir" | "always" | "deny" | "feedback"
const decisionIds = computed<DecisionId[]>(() => {
  const list: DecisionId[] = ["allow"]
  if (sessionGrant.value) list.push("session")
  if (directoryGrant.value !== undefined) list.push("dir")
  if (alwaysAllowed.value) list.push("always")
  list.push("deny")
  if (!isMember.value) list.push("feedback")
  return list
})
const activeIndex = ref(0)
const feedbackComposing = ref(false)
const dangerBlockedPulse = ref(false)
let dangerPulseTimer: ReturnType<typeof setTimeout> | undefined
function pulseDangerBlocked(): void {
  dangerBlockedPulse.value = true
  clearTimeout(dangerPulseTimer)
  dangerPulseTimer = setTimeout(() => { dangerBlockedPulse.value = false }, 1600)
}
function optionNumber(id: DecisionId): string {
  const idx = decisionIds.value.indexOf(id)
  return idx >= 0 ? String(idx + 1) : ""
}
function isOptionActive(id: DecisionId): boolean {
  return decisionIds.value[activeIndex.value] === id
}
function setOptionActive(id: DecisionId): void {
  const idx = decisionIds.value.indexOf(id)
  if (idx >= 0) activeIndex.value = idx
}
function isAllowChoice(id: DecisionId | Choice): boolean {
  return id === "allow" || id === "session" || id === "dir" || id === "always"
}
function activateDecision(id: DecisionId, allowDanger = false): void {
  if (id === "feedback") {
    openFeedback()
    return
  }
  if (isAllowChoice(id) && dangerRisk.value && !allowDanger) {
    pulseDangerBlocked()
    return
  }
  void respond(id)
}
const upcomingPreviews = computed(() => (props.upcoming ?? []).slice(0, 2).map((request) => {
  const resolved = resolveToolDisplay(request.call.name, request.call.input)
  const label = resolved.labelKey === "prompt.useTool" ? request.call.name : t(resolved.labelKey)
  const primary = [request.call.input.command, request.call.input.path, request.call.input.pattern, request.call.input.query, request.call.input.url]
    .find((value): value is string => typeof value === "string" && value.trim() !== "")?.trim()
  return { key: `${request.branchId}:${request.requestId}`, label, ...(primary === undefined ? {} : { primary }) }
}))
watch(() => props.request.requestId, () => {
  ++memberLoadSeq
  member.value = undefined
  loading.value = false
  error.value = ""
  retryable.value = true
  activeIndex.value = 0
  writeExpanded.value = false
  commandExpanded.value = false
  writeView.value = "diff"
  if (isMember.value) void loadMember()
})
watch(() => [props.sessionId, props.request.requestId, writePath.value, content.value] as const, () => {
  writeView.value = "diff"
  void loadExistingWriteFile()
}, { immediate: true })
/** The code or path the file panel's copy button puts on the clipboard. */
const fileCopy = computed(() => content.value ?? text("newText") ?? text("patch") ?? text("input") ?? filePath.value)
/** Input fields other than the ones a panel already shows; a `terminal_run` call's action is its title's, and its wait no one decides on. */
const extra = computed(() => Object.entries(input.value)
  .filter(([key]) => !["command", "cwd", "path", "file_path", "filePath", "pattern", "oldText", "newText", "content", "query", "url"].includes(key))
  .filter(([key]) => name.value !== "terminal_run" || !["action", "waitMs"].includes(key))
  .map(([key, value]) => ({ key, value: typeof value === "string" ? value : JSON.stringify(value) })))

type Choice = ApprovalDecision | "always" | "session" | "dir"

function markApproved(): void {
  lastApprovedAt = performance.now()
  lastApprovalHadQueue = queuedAtOpen.value
}

async function respond(choice: Choice): Promise<void> {
  if (pending.value || (choice === "allow" && isMember.value && (loading.value || member.value === undefined))) return
  const sessionId = props.sessionId
  const request = props.request
  const key = draftKey.value
  pending.value = true
  error.value = ""
  if (choice === "allow" && isMember.value) {
    const ok = await loadMember(true)
    if (!ok || unmounted || draftKey.value !== key) {
      if (!unmounted && draftKey.value === key) pending.value = false
      return
    }
  }
  try {
    if (choice === "always") await chat.allowAlways(sessionId, request)
    else if (choice === "session") await chat.allowForSession(sessionId, request)
    else if (choice === "dir") await chat.allowForSession(sessionId, request, "dir")
    else await chat.respond(sessionId, request, choice)
    markApproved()
    drafts.forget(key)
  } catch (cause) {
    if (!unmounted && draftKey.value === key) {
      error.value = cause instanceof Error && cause.message ? cause.message : t("prompt.permissionSubmitFailed")
      pending.value = false
    }
  }
}

function openFeedback(): void {
  setOptionActive("feedback")
  feedback.value = ""
  void nextTick(() => feedbackField.value?.focus())
}

async function denyWithFeedback(): Promise<void> {
  if (feedbackComposing.value || recentlyComposing()) return
  const words = feedback.value?.trim() ?? ""
  if (words === "") return respond("deny")
  if (pending.value) return
  const sessionId = props.sessionId
  const request = props.request
  const key = draftKey.value
  const targetDraft = kept.value
  pending.value = true
  error.value = ""
  try {
    if (!targetDraft.steered) {
      await chat.submit(sessionId, request.branchId, words, undefined, "steer")
      targetDraft.steered = true
    }
    await chat.respond(sessionId, request, "deny")
    markApproved()
    drafts.forget(key)
  } catch (cause) {
    if (!unmounted && draftKey.value === key) {
      error.value = cause instanceof Error && cause.message ? cause.message : t("prompt.permissionSubmitFailed")
      pending.value = false
    }
  }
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
    closeFeedback()
    return
  }
  if (event.key === "ArrowUp" && (feedback.value ?? "") === "") {
    event.preventDefault()
    event.stopPropagation()
    const prev = Math.max(0, decisionIds.value.indexOf("feedback") - 1)
    activeIndex.value = prev
    closeFeedback()
  }
}

async function copyAction(value: string | undefined): Promise<void> {
  if (value === undefined || value === "") return
  try {
    await copyText(shown.value(value))
    if (!unmounted) toast?.push({ tone: "success", title: t("prompt.copied") })
  } catch {
    if (!unmounted) toast?.push({ tone: "danger", title: t("chat.copyFailed") })
  }
}

/** A prompt that comes up while the operator types takes no keys for this long. */
const KEY_GRACE_MS = 600
/** A key this soon after the one before belongs to a run of typing, not to a decision. */
const TYPING_GAP_MS = 400
const MODIFIERS = new Set(["Shift", "Control", "Alt", "Meta", "CapsLock"])
let keysFrom = 0
let lastKeyAt = Number.NEGATIVE_INFINITY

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
  if (outsideCard(event.target)) return
  const target = event.target as { tagName?: unknown; isContentEditable?: unknown } | null | undefined
  if (target !== null && typeof target === "object") {
    const tag = target.tagName
    if (tag === "INPUT" || tag === "TEXTAREA" || tag === "SELECT" || target.isContentEditable === true) return
  }
  const dialogOpen = typeof document !== "undefined" && document.querySelector("dialog[open]") !== null
  if (props.keyboard === false || pending.value || dialogOpen) return
  if (
    typeof document !== "undefined"
    && document.querySelector("details.session-menu[open], details.composer-popover[open], .history-search-popover") !== null
  ) return
  if (event.isComposing || event.keyCode === 229 || recentlyComposing()) return
  if (!event.metaKey && !event.ctrlKey && !event.altKey) {
    const total = decisionIds.value.length
    if (event.key === "ArrowDown") {
      event.preventDefault()
      activeIndex.value = (activeIndex.value + 1) % total
      card.value?.focus({ preventScroll: true })
      return
    }
    if (event.key === "ArrowUp") {
      event.preventDefault()
      activeIndex.value = (activeIndex.value - 1 + total) % total
      card.value?.focus({ preventScroll: true })
      return
    }
    if (event.key === "Home") {
      event.preventDefault()
      activeIndex.value = 0
      card.value?.focus({ preventScroll: true })
      return
    }
    if (event.key === "End") {
      event.preventDefault()
      activeIndex.value = total - 1
      card.value?.focus({ preventScroll: true })
      return
    }
  }
  const now = performance.now()
  const typing = now - lastKeyAt < TYPING_GAP_MS
  if (!MODIFIERS.has(event.key)) lastKeyAt = now
  if (now < keysFrom || typing) return
  if (!event.metaKey && !event.ctrlKey && !event.altKey && !event.repeat) {
    if (!event.shiftKey && /^[1-9]$/.test(event.key)) {
      const id = decisionIds.value[Number(event.key) - 1]
      if (id !== undefined) {
        event.preventDefault()
        activeIndex.value = Number(event.key) - 1
        activateDecision(id, false)
        return
      }
    }
    if (event.key === "Enter") {
      const tag = target !== null && typeof target === "object" ? target.tagName : undefined
      if (tag !== "BUTTON" && tag !== "A" && tag !== "SUMMARY") {
        const id = decisionIds.value[activeIndex.value]
        if (id !== undefined) {
          event.preventDefault()
          activateDecision(id, event.shiftKey)
          return
        }
      }
    }
  }
  if (
    event.key === "Escape"
    && typeof document !== "undefined"
    && (document.querySelector("details.session-menu[open], details.composer-popover[open]") !== null
      || card.value?.closest(".main-region, .split-region, .detail-panel")?.querySelector(".timeline-find") != null)
  ) return
  const decision = approvalKeyDecision(event, {
    keyboard: props.keyboard,
    pending: pending.value,
    dialogOpen,
    session: sessionGrant.value,
    dir: directoryGrant.value !== undefined,
    always: alwaysAllowed.value,
    feedback: !isMember.value,
  })
  if (decision === undefined) return
  if (isAllowChoice(decision) && dangerRisk.value) {
    event.preventDefault()
    setOptionActive(decision)
    pulseDangerBlocked()
    return
  }
  event.preventDefault()
  if (decision === "feedback") {
    openFeedback()
    return
  }
  void respond(decision)
}

let listening = false
let active = false
function attach(): void {
  if (!active || listening || props.keyboard === false || typeof window === "undefined" || typeof window.addEventListener !== "function") return
  const now = performance.now()
  const continuous = lastApprovalHadQueue && now - lastApprovedAt < CONTINUOUS_APPROVAL_MS
  keysFrom = now + (continuous ? CONTINUOUS_KEY_GRACE_MS : KEY_GRACE_MS)
  lastKeyAt = Number.NEGATIVE_INFINITY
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
  if (props.keyboard !== false) takeFocus(card.value)
  if (isMember.value) void loadMember()
})
onActivated(() => {
  active = true
  attach()
  if (interruptedMemberLoad) {
    interruptedMemberLoad = false
    if (isMember.value) void loadMember()
  }
  if (interruptedWriteRead) {
    interruptedWriteRead = false
    void loadExistingWriteFile()
  }
})
onDeactivated(() => {
  active = false
  interruptedMemberLoad = loading.value
  interruptedWriteRead = writeReadPending
  ++memberLoadSeq
  ++writeReadSeq
  loading.value = false
  writeReadPending = false
  clearTimeout(dangerPulseTimer)
  dangerPulseTimer = undefined
  dangerBlockedPulse.value = false
  feedbackComposing.value = false
  detach()
})

/** Closing the feedback field takes the focused field away; focus goes back to the card. */
function closeFeedback(): void {
  feedbackComposing.value = false
  feedback.value = undefined
  void nextTick(() => card.value?.focus({ preventScroll: true }))
}
watch(() => props.request.requestId, () => { feedbackComposing.value = false })
onBeforeUnmount(() => {
  active = false
  unmounted = true
  ++memberLoadSeq
  ++writeReadSeq
  clearTimeout(dangerPulseTimer)
  dangerPulseTimer = undefined
  detach()
  if (feedback.value === undefined) drafts.forget(draftKey.value)
})
watch(() => props.keyboard, () => props.keyboard === false ? detach() : attach())
</script>

<template>
  <article ref="card" class="prompt-card" :data-risk="risk?.level" tabindex="-1" :aria-labelledby="titleId" data-inline-interaction-prompt>
    <header class="prompt-header">
      <div class="approval-title">
        <h2 :id="titleId" class="prompt-title"><Users v-if="isMember" class="prompt-member-icon" aria-hidden="true" /><span v-else class="wordmark prompt-brand" role="img" aria-label="Lacus"></span>{{ title }}</h2>
        <span v-if="risk" class="ui-badge" data-size="sm" :data-tone="risk.level" v-tooltip="t(risk.reason)">{{ t(risk.level === "danger" ? "prompt.risk.danger" : "prompt.risk.warning") }}</span>
      </div>
      <span class="ui-badge" data-tone="warning">{{ t("prompt.awaitingApproval") }}<template v-if="(waiting ?? 1) > 1"> 1/{{ waiting }}</template></span>
    </header>
    <p v-if="isMember && !member" class="prompt-subtitle">{{ loading ? t("prompt.memberLoading") : t("prompt.memberUnavailable") }}</p>
    <p v-else-if="computerApp" class="prompt-subtitle">{{ t("prompt.computerApp", { app: computerApp }) }}</p>
    <p v-else-if="!isMember && reason" class="prompt-subtitle">{{ reason }}</p>
    <p v-if="risk?.level === 'danger'" class="prompt-risk-banner" :class="{ 'is-danger-pulse': dangerBlockedPulse }" role="alert">
      <span class="approval-danger-reason">{{ t(risk.reason) }}</span>
      <span v-if="keyboard !== false" class="approval-danger-confirm-hint"><kbd class="ui-kbd">⇧↵</kbd>{{ t("prompt.dangerShiftEnter") }}</span>
    </p>

    <!-- A member's action shows as the member's own call would: its command, diff or input. -->
    <template v-if="!isMember || member">
    <div v-if="display.renderer === 'command'" class="approval-command-shell" :class="{ 'is-long-command': longCommand, 'is-expanded': longCommand && commandExpanded }">
      <div class="approval-command">
        <div><span class="approval-muted">$</span> {{ shown(text("command") ?? "") }}</div>
        <div v-if="text('cwd')" class="approval-muted">  cwd: {{ text("cwd") }}</div>
      </div>
      <div class="approval-command-actions">
        <button v-if="longCommand" type="button" class="ui-icon-button" data-variant="ghost" data-size="xs" :aria-label="t(commandExpanded ? 'prompt.collapseCommand' : 'prompt.expandCommand')" v-tooltip="t(commandExpanded ? 'prompt.collapseCommand' : 'prompt.expandCommand')" @click="commandExpanded = !commandExpanded">
          <Minimize2 v-if="commandExpanded" aria-hidden="true" />
          <Maximize2 v-else aria-hidden="true" />
        </button>
        <button v-if="text('command')" type="button" class="ui-icon-button" data-variant="ghost" data-size="xs" :aria-label="t('prompt.copyCommand')" v-tooltip="t('prompt.copyCommand')" @click="copyAction(text('command'))">
          <Copy aria-hidden="true" />
        </button>
      </div>
    </div>
    <div v-else-if="display.renderer === 'file'" class="approval-panel" :class="{ 'is-long-write': longWrite, 'is-expanded': longWrite && writeExpanded }">
      <div class="approval-panel-header approval-file-header">
        <span class="approval-file-title">{{ filePath ?? action.name }}</span>
        <span v-if="activeDiffStats && (activeDiffStats.added > 0 || activeDiffStats.removed > 0)" class="approval-diff-counts" aria-hidden="true">
          <span v-if="activeDiffStats.added > 0" class="is-added">+{{ activeDiffStats.added }}</span>
          <span v-if="activeDiffStats.removed > 0" class="is-removed">−{{ activeDiffStats.removed }}</span>
        </span>
        <div v-if="writeDiff.length > 0" class="ui-segmented approval-write-mode" role="group" :aria-label="t('files.viewMode')">
          <button type="button" :aria-pressed="writeView === 'diff'" @click="writeView = 'diff'">{{ t("prompt.writeDiff") }}</button>
          <button type="button" :aria-pressed="writeView === 'full'" @click="writeView = 'full'">{{ t("prompt.writeFull") }}</button>
        </div>
        <span v-if="longWrite" class="ui-badge approval-write-count" data-size="sm" data-mono>{{ t("prompt.writeLines", { count: contentLineCount }, contentLineCount) }}</span>
        <button v-if="longWrite" type="button" class="ui-icon-button approval-write-toggle" data-variant="ghost" data-size="xs" :aria-label="t(writeExpanded ? 'prompt.collapseWrite' : 'prompt.expandWrite')" v-tooltip="t(writeExpanded ? 'prompt.collapseWrite' : 'prompt.expandWrite')" @click="writeExpanded = !writeExpanded">
          <Minimize2 v-if="writeExpanded" aria-hidden="true" />
          <Maximize2 v-else aria-hidden="true" />
        </button>
        <button v-if="fileCopy" type="button" class="ui-icon-button approval-copy" data-variant="ghost" data-size="xs" :aria-label="t('prompt.copyCode')" v-tooltip="t('prompt.copyCode')" @click="copyAction(fileCopy)">
          <Copy aria-hidden="true" />
        </button>
      </div>
      <DiffLines v-if="edit.length" :lines="edit" :lang="filePath ? fileLanguage(filePath) : undefined" numbered view-switch />
      <DiffLines v-else-if="showingWriteDiff" :lines="writeDiff" :lang="filePath ? fileLanguage(filePath) : undefined" numbered view-switch />
      <div v-else-if="content !== undefined" class="approval-panel-body">
        <div v-for="(line, index) in shown(content).split('\n')" :key="index" class="approval-code-line"><span class="approval-line-number">{{ index + 1 }}</span>{{ line }}</div>
      </div>
    </div>
    <div v-else-if="display.renderer === 'search' || display.renderer === 'web'" class="approval-panel">
      <div class="approval-panel-header">{{ t("prompt.input") }}</div>
      <div class="approval-panel-body">
        <div v-if="text('pattern')">pattern: {{ text("pattern") }}</div>
        <div v-if="text('query')">query: {{ text("query") }}</div>
        <div v-if="text('url')">url: {{ text("url") }}</div>
        <div v-if="text('path')" class="approval-muted">path: {{ text("path") }}</div>
      </div>
    </div>
    <div v-else-if="terminalTarget" class="approval-panel">
      <div class="approval-panel-header">{{ terminalTarget.title }}</div>
      <div v-if="terminalTarget.cwd" class="approval-panel-body approval-muted">cwd: {{ terminalTarget.cwd }}</div>
    </div>
    <div v-else class="approval-panel">
      <div class="approval-panel-header approval-file-header is-mono">
        <span class="approval-file-title">{{ action.name }}</span>
        <button type="button" class="ui-icon-button approval-copy" data-variant="ghost" data-size="xs" :aria-label="t('prompt.copyInput')" v-tooltip="t('prompt.copyInput')" @click="copyAction(JSON.stringify(input, null, 2))">
          <Copy aria-hidden="true" />
        </button>
      </div>
      <pre class="approval-panel-body">{{ shown(JSON.stringify(input, null, 2)) }}</pre>
    </div>
    <div v-if="display.renderer !== 'generic' && extra.length" class="approval-panel">
      <div class="approval-panel-body approval-muted"><div v-for="line in extra" :key="line.key">{{ line.key }}: {{ shown(line.value) }}</div></div>
    </div>
    </template>

    <p v-if="error" class="prompt-error" role="alert">{{ error }}</p>
    <div class="cc-choice-card approval-choice-card">
      <div class="cc-choice-list approval-options" role="group" :aria-label="t('prompt.approvalOptions')">
        <button
          type="button"
          class="cc-choice-row approval-option is-primary-choice"
          :data-index="optionNumber('allow')"
          :data-active="isOptionActive('allow') || undefined"
          :aria-label="t('prompt.allowOnce')"
          :aria-keyshortcuts="keyboard !== false ? approveShortcuts : undefined"
          :data-key="keyboard !== false ? approveKey : undefined"
          :disabled="pending || (isMember && (loading || !member))"
          @pointerenter="setOptionActive('allow')"
          @focus="setOptionActive('allow')"
          @click="respond('allow')"
        ><span class="cc-choice-cursor is-css-chevron" aria-hidden="true" />{{ t("prompt.allowOnce") }}</button>
        <button
          v-if="sessionGrant"
          type="button"
          class="cc-choice-row approval-option"
          :data-index="optionNumber('session')"
          :data-active="isOptionActive('session') || undefined"
          :aria-keyshortcuts="keyboard !== false && !dangerRisk ? 'S' : undefined"
          :data-key="keyboard !== false && !dangerRisk ? 'S' : undefined"
          :disabled="pending"
          @pointerenter="setOptionActive('session')"
          @focus="setOptionActive('session')"
          @click="respond('session')"
        ><span class="cc-choice-cursor is-css-chevron" aria-hidden="true" />{{ t("prompt.allowSession") }}</button>
        <button
          v-if="directoryGrant"
          type="button"
          class="cc-choice-row approval-option"
          :data-index="optionNumber('dir')"
          :data-active="isOptionActive('dir') || undefined"
          :aria-keyshortcuts="keyboard !== false && !dangerRisk ? 'D' : undefined"
          :data-key="keyboard !== false && !dangerRisk ? 'D' : undefined"
          :disabled="pending"
          @pointerenter="setOptionActive('dir')"
          @focus="setOptionActive('dir')"
          @click="respond('dir')"
        ><span class="cc-choice-cursor is-css-chevron" aria-hidden="true" />{{ t("prompt.allowSessionDir", { dir: directoryLabel }) }}</button>
        <button
          v-if="alwaysAllowed"
          type="button"
          class="cc-choice-row approval-option"
          :data-index="optionNumber('always')"
          :data-active="isOptionActive('always') || undefined"
          :aria-keyshortcuts="keyboard !== false && !dangerRisk ? 'A' : undefined"
          :data-key="keyboard !== false && !dangerRisk ? 'A' : undefined"
          :disabled="pending"
          @pointerenter="setOptionActive('always')"
          @focus="setOptionActive('always')"
          @click="respond('always')"
        ><span class="cc-choice-cursor is-css-chevron" aria-hidden="true" />{{ alwaysLabel }}</button>
        <button
          type="button"
          class="cc-choice-row approval-option"
          :data-index="optionNumber('deny')"
          :data-active="isOptionActive('deny') || undefined"
          :aria-label="t('prompt.reject')"
          :aria-keyshortcuts="keyboard !== false ? 'Escape N' : undefined"
          :data-key="keyboard !== false ? 'Esc' : undefined"
          :disabled="pending"
          @pointerenter="setOptionActive('deny')"
          @focus="setOptionActive('deny')"
          @click="respond('deny')"
        ><span class="cc-choice-cursor is-css-chevron" aria-hidden="true" />{{ t("prompt.reject") }}</button>
        <div v-if="!isMember" class="cc-choice-divider" aria-hidden="true" />
        <form
          v-if="!isMember && feedback !== undefined"
          class="cc-choice-row is-inline-editing approval-feedback-row"
          data-active
          @submit.prevent="denyWithFeedback"
        >
          <ChevronRight class="cc-choice-cursor" :size="14" :stroke-width="2.25" aria-hidden="true" />
          <span class="cc-choice-num" aria-hidden="true">{{ optionNumber("feedback") }}</span>
          <input
            ref="feedbackField"
            v-model="feedback"
            class="cc-choice-inline-input"
            type="text"
            :disabled="pending"
            :placeholder="t('prompt.feedbackPlaceholder')"
            :aria-label="t('prompt.feedbackPlaceholder')"
            @blur="feedbackComposing = false"
            @compositionstart="feedbackComposing = true"
            @compositionend="feedbackComposing = false"
            @keydown="onFeedbackKeydown"
          >
          <button type="button" class="ui-button" data-size="xs" data-variant="ghost" :disabled="pending" @click="closeFeedback">{{ t("common.cancel") }}</button>
          <button type="submit" class="ui-icon-button" data-size="xs" data-variant="primary" :disabled="pending" :aria-label="t('prompt.rejectWithFeedback')" v-tooltip="t('prompt.rejectWithFeedback')">
            <ArrowUp aria-hidden="true" />
          </button>
        </form>
        <button
          v-else-if="!isMember"
          type="button"
          class="cc-choice-row approval-option is-feedback-trigger"
          :data-index="optionNumber('feedback')"
          :data-active="isOptionActive('feedback') || undefined"
          :aria-keyshortcuts="keyboard !== false ? 'F' : undefined"
          :data-key="keyboard !== false ? 'F' : undefined"
          :disabled="pending"
          @pointerenter="setOptionActive('feedback')"
          @focus="setOptionActive('feedback')"
          @click="openFeedback"
        ><span class="cc-choice-cursor is-css-chevron" aria-hidden="true" />{{ t("prompt.rejectAndSay") }}</button>
      </div>
      <div v-if="(isMember && member) || (isMember && error && retryable)" class="approval-member-actions">
        <button v-if="isMember && member" type="button" class="ui-button" data-size="sm" data-variant="ghost" @click="emit('openMember', member.delegationId)">{{ t("prompt.viewMember") }}</button>
        <button v-if="isMember && error && retryable" type="button" class="ui-button" data-size="sm" data-variant="secondary" :disabled="loading" @click="loadMember()">{{ t("prompt.retry") }}</button>
      </div>
      <div v-if="keyboard !== false" class="cc-choice-footer" aria-hidden="true">
        <span class="cc-choice-hint"><kbd class="ui-kbd">1–{{ decisionIds.length }}</kbd>{{ t("quickReply.keys.pick") }}</span>
        <span class="cc-choice-hint"><kbd class="ui-kbd">↑</kbd><kbd class="ui-kbd">↓</kbd>{{ t("quickReply.keys.navigate") }}</span>
        <span class="cc-choice-hint"><kbd class="ui-kbd">{{ dangerRisk ? "⇧↵" : "↵" }}</kbd>{{ t("prompt.keys.confirm") }}</span>
        <span class="cc-choice-hint"><kbd class="ui-kbd">Esc</kbd>{{ t("prompt.reject") }}</span>
      </div>
    </div>
    <div v-if="(waiting ?? 1) > 1 && upcomingPreviews.length > 0" class="prompt-upcoming" role="status">
      <span class="prompt-upcoming-label">{{ t("prompt.upcoming") }}</span>
      <span v-for="item in upcomingPreviews" :key="item.key" class="prompt-upcoming-item">
        <span class="prompt-upcoming-tool">{{ item.label }}</span><code v-if="item.primary" class="prompt-upcoming-primary">{{ item.primary }}</code>
      </span>
      <span v-if="(waiting ?? 1) - upcomingPreviews.length - 1 > 0" class="prompt-upcoming-more">+{{ (waiting ?? 1) - upcomingPreviews.length - 1 }}</span>
    </div>
  </article>
</template>

<style scoped>
.approval-title { display: flex; min-width: 0; flex: 1; align-items: center; gap: var(--space-2); }
.approval-title > .prompt-title { flex: 0 1 auto; }
.approval-option { width: 100%; overflow-wrap: anywhere; }
.approval-option > .cc-choice-cursor { order: -1; }
.approval-option.is-primary-choice { font-weight: var(--weight-medium); }
.approval-danger-reason { min-width: 0; flex: 1 1 auto; overflow-wrap: anywhere; }
.approval-danger-confirm-hint { display: inline-flex; flex: none; align-items: center; gap: 4px; margin-left: auto; font-size: var(--text-xs); font-weight: var(--weight-medium); white-space: nowrap; }
.approval-danger-confirm-hint .ui-kbd { height: 17px; min-width: 17px; padding: 0 4px; font-size: var(--text-2xs); }
.prompt-risk-banner { display: flex; flex-wrap: wrap; align-items: center; gap: var(--space-1) var(--space-2); white-space: normal; }
.prompt-risk-banner.is-danger-pulse { box-shadow: 0 0 0 2px color-mix(in oklab, var(--danger) 55%, transparent); }
@media (hover: none) { .approval-danger-confirm-hint { display: none; } }
.approval-option.is-feedback-trigger { color: var(--muted-foreground); }
.approval-option.is-feedback-trigger:is([data-active], :hover:not(:disabled), :focus-visible) { color: var(--fg-2); }
.approval-option[data-index]::before {
  content: attr(data-index);
  display: inline-flex; min-width: 20px; height: 20px; flex: none; align-items: center; justify-content: center; padding: 0 4px;
  border: 1px solid var(--border); border-radius: var(--control-xs-radius); background: var(--card); color: var(--muted-foreground);
  font-family: var(--font-mono); font-size: var(--text-xs); font-weight: var(--weight-medium); font-variant-numeric: tabular-nums; line-height: 1;
  transition: background-color var(--duration-fast) ease, border-color var(--duration-fast) ease, color var(--duration-fast) ease;
}
.approval-option[data-index]:is([data-active], :hover:not(:disabled), :focus-visible)::before {
  border-color: color-mix(in oklab, var(--primary) 42%, var(--border)); background: var(--primary-soft); color: var(--primary-ink);
}
.approval-option[data-key]::after {
  content: attr(data-key);
  margin-left: auto; flex: none; padding-left: var(--space-2);
  color: var(--muted-foreground); font: var(--text-xs)/1.2 var(--font-mono); white-space: nowrap; opacity: .72;
}
.approval-option[data-key]:is([data-active], :hover:not(:disabled), :focus-visible)::after { color: var(--primary-ink); opacity: .95; }
.approval-feedback-row { box-shadow: inset 0 0 0 1.5px color-mix(in oklab, var(--primary) 55%, transparent); }
.approval-member-actions { display: flex; flex-wrap: wrap; align-items: center; gap: var(--space-2); padding: var(--space-2) var(--space-3); border-top: 1px solid color-mix(in oklab, var(--border) 68%, transparent); }
/* Where the Lacus wordmark opens the title, a member card opens with the members icon, on the same baseline. */
.prompt-member-icon { width: 1em; height: 1em; margin-right: .3em; color: var(--muted-foreground); vertical-align: -.125em; }
.approval-command-shell { position: relative; margin-top: var(--space-3); }
.approval-command-shell > .approval-command { margin-top: 0; padding-right: 60px; }
.approval-command-shell.is-long-command:not(.is-expanded) > .approval-command { max-height: 168px; overflow: auto; }
.approval-command-shell.is-long-command.is-expanded > .approval-command { max-height: min(60vh, 560px); }
.approval-command-actions { position: absolute; top: var(--space-1); right: var(--space-1); display: inline-flex; align-items: center; gap: 2px; color: var(--muted-foreground); }
.approval-copy { position: absolute; top: var(--space-1); right: var(--space-1); color: var(--muted-foreground); }
.approval-file-header { display: flex; align-items: center; gap: var(--space-1); }
.approval-file-title { min-width: 0; flex: 1; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.approval-file-header > .approval-copy { position: static; flex: none; }
.approval-file-header > .approval-write-count, .approval-file-header > .approval-write-toggle, .approval-file-header > .approval-write-mode { flex: none; }
.approval-diff-counts { display: inline-flex; flex: none; align-items: center; gap: 4px; font-family: var(--font-mono); font-size: var(--text-2xs); font-variant-numeric: tabular-nums; }
.approval-diff-counts > .is-added { color: var(--success); }
.approval-diff-counts > .is-removed { color: var(--danger); }
</style>
