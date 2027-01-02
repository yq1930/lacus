<script setup lang="ts">
import { computed, onActivated, onBeforeUnmount, onDeactivated, onMounted, ref, watch } from "vue"
import { useI18n } from "vue-i18n"
import { ChevronLeft, Copy, GitBranch, LoaderCircle, MessageSquarePlus, RotateCcw } from "lucide-vue-next"
import { copyText } from "../../../clipboard"
import { maskSecrets } from "../../../secret-mask"
import { MAIN_BRANCH, type DraftAttachments } from "../../../rpc/protocol"
import { autoRecoveryFor, cancelAutoRecovery, clearAutoRecovery } from "../../../app/auto-recover"
import { useChatStore } from "../../../stores/chat"
import { useConnectionStore } from "../../../stores/connection"
import { usePreferencesStore } from "../../../stores/preferences"
import { useSessionsStore } from "../../../stores/sessions"
import { usePanesStore } from "../../../stores/panes"
import { useToastStore } from "../../../stores/toast"
import { useUiStore } from "../../../stores/ui"
import ApprovalPrompt from "../../session/composer/ApprovalPrompt.vue"
import ComposerPanel from "../../session/composer/ComposerPanel.vue"
import PlanReview from "../../session/composer/PlanReview.vue"
import QuestionPrompt from "../../session/composer/QuestionPrompt.vue"
import TimelineView from "../../session/transcript/TimelineView.vue"
import TurnChangesDialog from "../../session/transcript/TurnChangesDialog.vue"
import { latestAssistantReply, lineName, lineStateLabel, lineStateTone, shortId } from "./line-state"

const props = defineProps<{ sessionId: string; branchId: string }>()
const { t } = useI18n()
const chat = useChatStore()
const connection = useConnectionStore()
const ui = useUiStore()
const panes = usePanesStore()
const preferences = usePreferencesStore()
const composer = ref<InstanceType<typeof ComposerPanel>>()
const transcript = ref<InstanceType<typeof TimelineView>>()
const root = ref<HTMLElement>()
const toast = useToastStore()

const view = computed(() => chat.views[props.sessionId])
const branch = computed(() => view.value?.branches[props.branchId])
const line = computed(() => view.value?.lines.find((candidate) => candidate.id === props.branchId))
const approvals = computed(() => view.value?.approvals.filter((request) => request.branchId === props.branchId) ?? [])
const approval = computed(() => approvals.value[0])
const approvalKeyboard = computed(() => ui.approvalKeyboard(props.sessionId, props.branchId, view.value?.approvals ?? []))
/** Whether this line's question cards may take focus, by the approvals' rule. */
const promptKeyboard = computed(() => ui.approvalKeyboard(props.sessionId, props.branchId, [{ branchId: props.branchId }]))
const questions = computed(() => view.value?.questions.filter((ask) => ask.branchId === props.branchId) ?? [])
const reviews = computed(() => view.value?.reviews.filter((review) => review.branchId === props.branchId) ?? [])
const rulesAvailable = computed(() => connection.supports("permission.rules") && connection.supports("permission.set_rules"))
const searchFiles = computed(() => view.value?.methods.includes("session.files.search") ? (query: string) => chat.searchFiles(props.sessionId, query) : undefined)
const fileChanges = computed(() => view.value?.methods.includes("session.files.changes") === true && view.value.methods.includes("session.files.rewind"))
const changesDialog = ref<InstanceType<typeof TurnChangesDialog>>()
const cwd = computed(() => useSessionsStore().byId.get(props.sessionId)?.cwd)
const open = computed(() => line.value === undefined
  ? branch.value?.status !== "failed"
  : line.value.state.kind === "working" || line.value.state.kind === "waiting")
const title = computed(() => lineName(t, line.value, props.branchId))
const state = computed(() => line.value?.state ?? (branch.value?.running ? { kind: "working" as const } : { kind: "waiting" as const }))
const parentName = computed(() => {
  const parentId = line.value?.parentId
  if (parentId === null || parentId === undefined) return ""
  if (parentId === MAIN_BRANCH) return t("lines.main")
  const parent = view.value?.lines.find((candidate) => candidate.id === parentId)
  return parent === undefined ? shortId(parentId) : lineName(t, parent, parentId)
})
const cut = computed(() => line.value?.cut === null || line.value?.cut === undefined
  ? ""
  : t("lines.afterMessage", { count: line.value.cut.messages }))
const rows = computed(() => branch.value?.rows ?? [])
const running = computed(() => branch.value?.running ?? false)
const stopping = computed(() => branch.value?.stopping ?? false)
const latestReply = computed(() => latestAssistantReply(rows.value))

/** Runs this line again after its latest turn failed; a second press waits for the first. */
const retrying = ref(false)
let retrySeq = 0
let unmounted = false

watch(() => [props.sessionId, props.branchId], () => {
  ++retrySeq
  retrying.value = false
  chat.ensureLine(props.sessionId, props.branchId)
}, { immediate: true })

function sendFor(sessionId: string, branchId: string, text: string, attachments: DraftAttachments): Promise<void> {
  clearAutoRecovery(sessionId, branchId)
  if (props.sessionId === sessionId && props.branchId === branchId) transcript.value?.jumpToLatest()
  return chat.submit(sessionId, branchId, text, attachments)
}

const send = computed(() => {
  const sessionId = props.sessionId
  const branchId = props.branchId
  return (text: string, attachments: DraftAttachments) => sendFor(sessionId, branchId, text, attachments)
})

async function retryTurn(): Promise<void> {
  if (retrying.value) return
  const seq = ++retrySeq
  const sessionId = props.sessionId
  const branchId = props.branchId
  retrying.value = true
  clearAutoRecovery(sessionId, branchId)
  transcript.value?.jumpToLatest()
  try {
    await chat.retry(sessionId, branchId)
  } catch (cause) {
    if (!unmounted && seq === retrySeq) {
      toast.push({ tone: "danger", title: cause instanceof Error ? cause.message : String(cause) })
    }
  } finally {
    if (!unmounted && seq === retrySeq && props.sessionId === sessionId && props.branchId === branchId) {
      retrying.value = false
    }
  }
}

function quote(text: string): void {
  void composer.value?.quote(text)
}

const stop = computed(() => {
  const sessionId = props.sessionId
  const branchId = props.branchId
  return () => chat.stop(sessionId, branchId)
})

function branchHere(text: string, at: number): void {
  ui.requestNewLine({ sessionId: props.sessionId, parentBranchId: props.branchId, at, text })
}

function openLine(branchId: string): void {
  chat.ensureLine(props.sessionId, branchId)
  panes.openLine(props.sessionId, branchId)
}

function end(): void {
  ui.requestEndLine({ sessionId: props.sessionId, branchId: props.branchId, purpose: title.value })
}

function newChild(): void {
  const at = branch.value?.lastTurnEnd
  if (at === undefined) return
  ui.requestNewLine({ sessionId: props.sessionId, parentBranchId: props.branchId, at, text: "" })
}

async function createBranchFor(sessionId: string, parentBranchId: string, prompt: string): Promise<void> {
  const at = chat.views[sessionId]?.branches[parentBranchId]?.lastTurnEnd
  if (at === undefined) throw new Error(t("lines.noFinishedTurn"))
  const branchId = await chat.createLine(sessionId, parentBranchId, at, prompt)
  panes.openLine(sessionId, branchId)
}

const createBranch = computed(() => {
  const sessionId = props.sessionId
  const parentBranchId = props.branchId
  return (prompt: string) => createBranchFor(sessionId, parentBranchId, prompt)
})

function retry(): void {
  chat.retryLine(props.sessionId, props.branchId)
}

function noModel(): void {
}

function backToLines(): void {
  panes.openLines(props.sessionId)
}

async function copyReply(): Promise<void> {
  const reply = latestReply.value
  if (reply === "") return
  const output = preferences.maskSecrets ? maskSecrets(reply) : reply
  try {
    await copyText(output)
    toast.push({ tone: "success", title: t("lines.replyCopied") })
  } catch {
    toast.push({ tone: "danger", title: t("chat.copyFailed") })
  }
}

function insertReply(): void {
  const reply = latestReply.value
  if (reply === "") return
  ui.requestComposerInsert(props.sessionId, preferences.maskSecrets ? maskSecrets(reply) : reply)
}

function onKeydown(event: KeyboardEvent): void {
  if (event.key !== "ArrowLeft" || !event.altKey || event.ctrlKey || event.metaKey || event.shiftKey) return
  if (event.defaultPrevented || event.isComposing || event.keyCode === 229) return
  if (root.value?.isConnected !== true) return
  if (typeof document !== "undefined" && typeof document.querySelector === "function" && document.querySelector("dialog[open]") !== null) return
  const targetNode = typeof Node !== "undefined" && event.target instanceof Node ? event.target : null
  if (!panes.focused && (targetNode === null || root.value.contains(targetNode) !== true)) return
  const target = event.target as { tagName?: unknown; isContentEditable?: unknown } | null | undefined
  if (target !== null && typeof target === "object") {
    if (target.isContentEditable === true) return
    if (typeof HTMLElement !== "undefined" && target instanceof HTMLElement && target.isContentEditable) return
    if (["INPUT", "TEXTAREA", "SELECT"].includes(String(target.tagName ?? "").toUpperCase())) return
  }
  event.preventDefault?.()
  event.stopPropagation?.()
  backToLines()
}
let listening = false
function attachKeys(): void {
  if (listening || typeof window === "undefined" || typeof window.addEventListener !== "function") return
  listening = true
  window.addEventListener("keydown", onKeydown, true)
}
function detachKeys(): void {
  if (!listening) return
  listening = false
  if (typeof window !== "undefined" && typeof window.removeEventListener === "function") window.removeEventListener("keydown", onKeydown, true)
}
onMounted(attachKeys)
onActivated(attachKeys)
onDeactivated(detachKeys)
onBeforeUnmount(() => {
  unmounted = true
  detachKeys()
})
</script>

<template>
  <section ref="root" class="line-conversation" :aria-label="t('lines.lineAria', { name: title })">
    <header class="line-crumb">
      <div class="line-crumb-main">
        <button type="button" class="ui-icon-button" data-variant="ghost" data-size="sm" :aria-label="t('lines.backToLines')" v-tooltip="{ text: t('lines.backToLines'), keys: 'Alt+←' }" @click="backToLines"><ChevronLeft aria-hidden="true" /></button>
        <GitBranch :size="14" aria-hidden="true" />
        <strong>{{ title }}</strong>
        <code>{{ shortId(branchId) }}</code>
        <span class="line-state" :data-tone="lineStateTone(state)">{{ lineStateLabel(t, state) }}</span>
        <span class="line-crumb-actions">
          <button type="button" class="ui-icon-button" data-variant="ghost" data-size="sm" :disabled="latestReply === ''" :aria-label="t('lines.copyLatestReply')" v-tooltip="t('lines.copyLatestReply')" @click="copyReply"><Copy aria-hidden="true" /></button>
          <button type="button" class="ui-icon-button" data-variant="ghost" data-size="sm" :disabled="latestReply === ''" :aria-label="t('lines.insertLatestReply')" v-tooltip="t('lines.insertLatestReply')" @click="insertReply"><MessageSquarePlus aria-hidden="true" /></button>
        </span>
      </div>
      <div class="line-crumb-meta">
        <span v-if="parentName">{{ t("lines.from", { name: parentName }) }}<template v-if="cut"> · {{ cut }}</template></span>
        <span v-else>{{ t("lines.main") }}</span>
        <button v-if="open && branch?.lastTurnEnd !== undefined" type="button" class="ui-button" data-variant="ghost" data-size="xs" @click="newChild">{{ t("lines.newChild") }}</button>
        <button v-if="open && line?.id !== 'main'" type="button" class="ui-button" data-variant="ghost" data-size="xs" @click="end">{{ t("lines.end") }}</button>
      </div>
    </header>

    <div v-if="!view || !branch || branch.status === 'loading'" class="line-loading" role="status">
      <LoaderCircle :size="16" class="is-spinning" aria-hidden="true" />
      <span>{{ t("common.loading") }}</span>
    </div>
    <div v-else-if="branch.status === 'failed'" class="line-loading line-error" role="alert">
      <p>{{ branch.error || t("lines.loadFailed") }}</p>
      <button type="button" class="ui-button" data-variant="secondary" data-size="sm" @click="retry">
        <RotateCcw aria-hidden="true" />{{ t("lines.retry") }}
      </button>
    </div>
    <template v-else>
      <TurnChangesDialog
        v-if="fileChanges"
        ref="changesDialog"
        :session-id="sessionId"
        :branch-id="branchId"
        :cwd="cwd"
        :load="(turnId) => chat.turnChanges(sessionId, branchId, turnId)"
        :rewind="(turnId, paths) => chat.rewindTurn(sessionId, branchId, turnId, paths)"
      />
      <TimelineView
        ref="transcript"
        :rows="rows"
        :running="running"
        :run-started-at="branch?.turnStartedAt"
        :retry="branch?.retry"
        :auto-recovery="autoRecoveryFor(sessionId, branchId)"
        :quotable="open && !approval && questions.length === 0 && reviews.length === 0"
        :continuable-turn="connection.phase === 'connected' ? branch.lastTurnEnd : undefined"
        :branchable="open && !approval && questions.length === 0 && reviews.length === 0"
        :file-changes="fileChanges"
        :empty="t('lines.empty')"
        variant="panel"
        :session-id="sessionId"
        :branch-id="branchId"
        :model="view.model"
        @changes="changesDialog?.open($event)"
        @branch="branchHere"
        @open-line="openLine"
        @open-member="(requestId) => panes.openMember(sessionId, requestId)"
        @quote="quote"
        @retry="retryTurn"
        @cancel-auto-recovery="cancelAutoRecovery(sessionId, branchId)"
      />
      <div v-if="approval" class="line-approval">
        <ApprovalPrompt :key="JSON.stringify([sessionId, approval.branchId, approval.requestId])" :session-id="sessionId" :request="approval" :keyboard="approvalKeyboard" :rules-available="rulesAvailable" :waiting="approvals.length" @open-member="(requestId) => panes.openMember(sessionId, requestId)" />
      </div>
      <div v-else-if="questions.length" class="line-approval question-prompts">
        <QuestionPrompt v-for="(question, index) in questions" :key="JSON.stringify([sessionId, question.branchId, question.requestId, question.callId])" :session-id="sessionId" :question="question" :keyboard="promptKeyboard && index === 0" />
      </div>
      <div v-else-if="reviews.length" class="line-approval question-prompts">
        <PlanReview v-for="(review, index) in reviews" :key="JSON.stringify([sessionId, review.branchId, review.requestId, review.callId])" :session-id="sessionId" :review="review" :keyboard="promptKeyboard && index === 0" />
      </div>
      <ComposerPanel
        v-else-if="open"
        ref="composer"
        :session-id="sessionId"
        :draft-key="`session:${sessionId}:${branchId}`"
        :running="running"
        :stopping="stopping"
        :model="view.model"
        :send="send"
        :stores-pastes="view?.methods.includes('attachment.put') === true"
        :search-files="searchFiles"
        :stop="stop"
        :model-selectable="false"
        :select-model="noModel"
        :placeholder="t('lines.placeholder')"
        :create-branch="connection.supports('session.branch_create') ? createBranch : undefined"
        :open-lines="() => panes.openLines(sessionId)"
        variant="panel"
      >
        <template #status>
          <span class="line-status" :data-tone="lineStateTone(state)">⑂ {{ lineStateLabel(t, state) }}</span>
        </template>
      </ComposerPanel>
      <div v-else class="line-readonly">
        <span>⑂ {{ lineStateLabel(t, state) }}</span>
        <span>{{ t("lines.readOnly") }}</span>
      </div>
    </template>
  </section>
</template>

<style scoped>
.line-conversation { display: flex; min-width: 0; min-height: 0; flex: 1; flex-direction: column; background: var(--background); }
.line-conversation > :deep(.timeline-shell) { min-height: 0; flex: 1 1 auto; }
.line-crumb { display: flex; min-width: 0; flex: none; flex-direction: column; gap: var(--space-1); padding: var(--space-2) var(--space-3); border-bottom: 1px solid var(--border); }
.line-crumb-main, .line-crumb-meta { display: flex; min-width: 0; align-items: center; gap: var(--space-2); }
.line-crumb-meta { flex-wrap: wrap; }
.line-crumb-main > svg { flex: none; color: var(--primary); }
.line-crumb-main strong { min-width: 0; flex: 0 1 auto; overflow: hidden; color: var(--foreground); font-size: var(--text-md); font-weight: var(--weight-medium); text-overflow: ellipsis; white-space: nowrap; }
.line-crumb-main code { flex: none; color: var(--muted-foreground); font-family: var(--font-mono); font-size: var(--text-xs); }
.line-crumb-actions { display: inline-flex; flex: none; align-items: center; gap: 1px; margin-left: auto; }
.line-crumb-meta { color: var(--muted-foreground); font-size: var(--text-xs); }
.line-crumb-meta > span { min-width: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.line-crumb-meta > button { flex: none; }
.line-crumb-meta > button:first-of-type { margin-left: auto; }
.line-state[data-tone="primary"], .line-status[data-tone="primary"] { color: var(--primary-ink); }
.line-state[data-tone="warning"], .line-status[data-tone="warning"] { color: color-mix(in oklab, var(--warning) 72%, var(--foreground)); }
.line-state[data-tone="danger"], .line-status[data-tone="danger"] { color: var(--danger); }
.line-state { flex: none; }
.line-loading { display: flex; min-height: 0; flex: 1; align-items: center; justify-content: center; gap: var(--space-2); color: var(--muted-foreground); font-size: var(--text-sm); }
.line-error { flex-direction: column; padding: var(--space-4); text-align: center; }
.line-error p { margin: 0; color: var(--danger); }
.line-approval { flex: none; padding: var(--space-2) var(--space-3) var(--space-3); }
.line-readonly { display: flex; flex: none; flex-direction: column; gap: var(--space-1); padding: var(--space-3); border-top: 1px solid var(--border); color: var(--muted-foreground); font-size: var(--text-sm); }
.line-status { color: var(--muted-foreground); font-size: var(--text-xs); }
</style>
