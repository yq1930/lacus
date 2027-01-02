<script setup lang="ts">
import { computed, nextTick, onActivated, onBeforeUnmount, onDeactivated, onMounted, provide, ref, shallowRef, watch, type Component } from "vue"
import { RouterLink, useRoute, useRouter } from "vue-router"
import { useI18n } from "vue-i18n"
import { ArrowLeftRight, Download, Gauge, ListChecks, Menu, PanelRight, Paperclip, Repeat, RotateCcw, Square, Target, TextSearch, Users, X } from "lucide-vue-next"
import { shortcutText } from "../../app/shortcuts"
import { soloWindow } from "../../desktop"
import BrandMark from "../../components/BrandMark.vue"
import ConfirmDialog from "../../components/ConfirmDialog.vue"
import RowActionMenu from "../../components/RowActionMenu.vue"
import ApprovalPrompt from "./composer/ApprovalPrompt.vue"
import ComposerPanel from "./composer/ComposerPanel.vue"
import type { ContextActions } from "./composer/ComposerContextMenu.vue"
import QueuedInputs from "./composer/QueuedInputs.vue"
import PlanReview from "./composer/PlanReview.vue"
import QuestionPrompt from "./composer/QuestionPrompt.vue"
import SessionHeaderMeta from "./header/SessionHeaderMeta.vue"
import SessionPaneMenu from "./header/SessionPaneMenu.vue"
import SessionRenameDialog from "../sidebar/SessionRenameDialog.vue"
import ExportDialog from "./ExportDialog.vue"
import CopyPickerDialog from "./CopyPickerDialog.vue"
import SessionTitleMenu from "./header/SessionTitleMenu.vue"
import TimelineView from "./transcript/TimelineView.vue"
import TranscriptViewMenu from "./header/TranscriptViewMenu.vue"
import TodoPanel from "../panes/plan/TodoPanel.vue"
import GoalBar from "./GoalBar.vue"
import LoopBar from "./LoopBar.vue"
import BudgetBar from "./BudgetBar.vue"
import MembersBar from "./MembersBar.vue"
import SideQuestionCard from "./SideQuestionCard.vue"
import TurnChangesDialog from "./transcript/TurnChangesDialog.vue"
import RewindDialog from "./RewindDialog.vue"
import { modelChoices, modelsNamed, sameModel, turnsSince, type MessageEditing, type ModelChoice, type RewindMessage, type RewindTurn, type TurnRetry } from "./rewind"
import { useRewind } from "./use-rewind"
import { budgetPercent } from "./budget-words"
import { goalStatusWords } from "./goal-words"
import { useComposerDrafts } from "./composer/composer-drafts"
import { restoreQueued } from "./composer/queued-draft"
import { carriesFiles } from "./composer/file-drop"
import { LINK_CONTEXT } from "../../components/link-context"
import { WIDGET_PROMPT } from "../../widgets"
import { unlinkMentions } from "../../mentions"
import { useSessionCommands } from "./session-commands"
import { useModelFallback } from "./model-fallback"
import { useShellRuns } from "./shell-runs"
import { MAIN_BRANCH, type ContextUsage, type DraftAttachments, type ModelId, type PermissionPreset, type SessionChapter, type SessionPrompt, type UsageReport } from "../../rpc/protocol"
import { readSkills } from "../../rpc/general-settings"
import type { ShellMode } from "../../rpc/shell"
import { autoRecoveryFor, cancelAutoRecovery, clearAutoRecovery } from "../../app/auto-recover"
import { useChatStore } from "../../stores/chat"
import { useConnectionStore } from "../../stores/connection"
import { useModelsStore } from "../../stores/models"
import { usePreferencesStore } from "../../stores/preferences"
import { useSessionsStore } from "../../stores/sessions"
import { useToastStore } from "../../stores/toast"
import { usePanesStore } from "../../stores/panes"
import { useUiStore, type Pane } from "../../stores/ui"
import { classifyDroppedItems, readDroppedFile, type DesktopDropEvent } from "../../desktop"
import { totalPendingMemberApprovals } from "../panes/members/member-live"
import { sessionEstimatedCost } from "../sidebar/session-metrics"
import { formatUsd } from "./composer/usage-format"
import { applyEfficiencyPreset, supportsModelEfficiency } from "../settings/model-efficiency"

defineOptions({ name: "ChatPage" })

/** A Session's transcript and composer; `pane` is "split" for the one shown beside the routed Session. */
const props = defineProps<{ sessionId: string; pane?: Pane; message?: unknown }>()
const active = ref(true)
const { t, locale } = useI18n()
const models = useModelsStore()
const preferences = usePreferencesStore()
const chat = useChatStore()
const connection = useConnectionStore()
const sessions = useSessionsStore()
const ui = useUiStore()
/** Used only in handlers: the chat-input test stubs the stores ChatPage reads while rendering. */
const panes = usePanesStore()
const toast = useToastStore()
const route = useRoute()
const router = useRouter()
const forkConfirm = ref<InstanceType<typeof ConfirmDialog>>()
const renameDialog = ref<InstanceType<typeof SessionRenameDialog>>()
const exportDialog = ref<InstanceType<typeof ExportDialog>>()
const copyPicker = ref<InstanceType<typeof CopyPickerDialog>>()
const drafts = useComposerDrafts()
const shellRuns = useShellRuns()

watch(() => props.sessionId, (id) => chat.open(id), { immediate: true })

const view = computed(() => chat.views[props.sessionId])
/** Any team member still running (even while main itself is running), for live dock visibility. */
const hasWorkingMembers = computed(() => (view.value?.members ?? []).some((member) => member.finish === undefined))
/** Members still at work while main is idle, which blocks rewind until stopped. */
const membersWorking = computed(() => view.value?.running === false && hasWorkingMembers.value)
const membersAwaitingApproval = computed(() => totalPendingMemberApprovals(view.value, chat.views))
const transcript = ref<InstanceType<typeof TimelineView>>()
const messageTarget = computed(() => {
  const value = props.message
  if (props.pane === "split" || typeof value !== "string" || !/^\d+$/.test(value)) return undefined
  const sequence = Number(value)
  if (Number.isSafeInteger(sequence) && sequence > 0) return sequence
})
watch([active, messageTarget, () => view.value?.status, transcript], async ([isActive, sequence, status, timeline], _, onCleanup) => {
  if (!isActive || sequence === undefined || status !== "ready" || timeline === undefined) return
  let stale = false
  onCleanup(() => { stale = true })
  const clearQuery = () => {
    if (route.name === "chat-session" && route.params.sessionId === props.sessionId && route.query.message !== undefined) {
      const { message: _, ...rest } = route.query
      void router.replace({ query: rest })
    }
  }
  if (timeline.jumpToMessage(sequence)) {
    clearQuery()
    return
  }
  const loaded = await chat.loadOlder(props.sessionId, sequence)
  await nextTick()
  if (stale) return
  if (!loaded || !timeline.jumpToMessage(sequence)) {
    toast.push({ tone: "danger", title: t("timeline.messageUnavailable") })
  }
  clearQuery()
}, { flush: "post", immediate: true })
/** Every message main took and every chapter marked on it, for the transcript rail and its contents; none where the daemon does not list them. */
const listed = ref<{ sessionId: string; prompts: readonly SessionPrompt[]; chapters: readonly SessionChapter[] }>()
const prompts = computed(() => listed.value?.sessionId === props.sessionId ? listed.value.prompts : [])
const chapterMarks = computed(() => listed.value?.sessionId === props.sessionId ? listed.value.chapters : [])
watch([() => props.sessionId, () => view.value?.status], async ([sessionId, status], _, onCleanup) => {
  let stale = false
  onCleanup(() => { stale = true })
  if (status !== "ready" || !connection.supports("session.prompts")) return
  try {
    const read = await chat.prompts(sessionId)
    if (!stale) listed.value = { sessionId, prompts: read.prompts, chapters: read.chapters }
  } catch {
    // The rail keeps the loaded messages.
  }
}, { immediate: true })
const summary = computed(() => sessions.byId.get(props.sessionId))
provide(LINK_CONTEXT, computed(() => summary.value === undefined ? undefined : { sessionId: props.sessionId, base: summary.value.cwd, filePane: props.pane !== "split" }))
/** The Session's name as `sessionName` gives it: a member without one of its own is named after its leader. */
const title = computed(() => {
  const session = summary.value
  const leader = session?.parentSessionId === undefined ? undefined : sessions.byId.get(session.parentSessionId)
  const leaderName = leader?.title ?? leader?.preview
  return session?.title ?? session?.preview ?? (leaderName === undefined ? t("sidebar.untitled") : t("sidebar.memberOf", { name: leaderName }))
})
watch(() => summary.value?.cwd, (cwd) => { if (cwd) sessions.rememberWorkspace(cwd) }, { immediate: true })
const approvals = computed(() => view.value?.approvals.filter((request) => request.branchId === MAIN_BRANCH) ?? [])
const approval = computed(() => approvals.value[0])
const questions = computed(() => view.value?.questions.filter((ask) => ask.branchId === MAIN_BRANCH) ?? [])
const reviews = computed(() => view.value?.reviews.filter((review) => review.branchId === MAIN_BRANCH) ?? [])
/** A prompt holds the composer's place, and with it the composer's stop button. */
const prompted = computed(() => approval.value !== undefined || questions.value.length > 0 || reviews.value.length > 0)
const planControl = computed(() => {
  const session = view.value
  const sessionId = props.sessionId
  if (session?.status !== "ready" || !session.methods.includes("session.plan.set")) return undefined
  return { active: session.planning, toggle: () => setPlanningFor(sessionId, !session.planning) }
})
const shellControl = computed(() => {
  const session = view.value
  if (session?.status !== "ready" || !session.methods.includes("shell.run")) return undefined
  return { run: (command: string, mode: ShellMode) => shellRuns.run(props.sessionId, command, mode), busy: shellRuns.busy(props.sessionId) }
})
async function stopShell(runId: string): Promise<void> {
  try {
    await shellRuns.stop(props.sessionId, runId)
  } catch (cause) {
    toast.push({ tone: "danger", title: cause instanceof Error ? cause.message : String(cause) })
  }
}
const rulesAvailable = computed(() => connection.supports("permission.rules") && connection.supports("permission.set_rules"))
const storesPastes = computed(() => view.value?.methods.includes("attachment.put") === true)
const searchFiles = computed(() => view.value?.methods.includes("session.files.search") ? (query: string) => chat.searchFiles(props.sessionId, query) : undefined)
const fileChanges = computed(() => view.value?.methods.includes("session.files.changes") === true && view.value.methods.includes("session.files.rewind"))
const changesDialog = ref<InstanceType<typeof TurnChangesDialog>>()
const rewindDialog = ref<InstanceType<typeof RewindDialog>>()
/** Rewind (file-rewind.md §11) goes back to before a main-line message: its conversation where the Session forks, its code where it undoes a turn's changes. */
const canFork = computed(() => connection.supports("session.fork"))
const rewindable = computed(() => view.value?.status === "ready" && (canFork.value || fileChanges.value))
/** The loaded main line's messages a rewind can go back before, oldest first: not one sent while a turn ran. */
const structuralRows = computed(() => view.value?.structuralRows ?? view.value?.rows ?? [])
const rewindMessages = computed<RewindMessage[]>(() => structuralRows.value.flatMap((row) => row.kind === "user" && row.midTurn !== true ? [{ key: row.key, text: row.text, images: row.images ?? [], at: row.at, cut: row.cut }] : []))
const rewindTurns = computed<RewindTurn[]>(() => structuralRows.value.flatMap((row) => row.kind === "turn-summary" ? [{ turnId: row.turnId, sequence: row.sequence, files: row.files }] : []))
/** Why nothing can be rewound now: the Session works or waits on the operator, or the daemon is out of reach. */
const rewindUnavailable = computed(() => {
  const session = view.value
  if (connection.phase !== "connected") return t("rewind.busy.offline")
  if (session === undefined) return undefined
  if (session.sessionRunning || session.running || session.stopping) return t("rewind.busy.running")
  if (session.approvals.length > 0 || session.questions.length > 0 || session.reviews.length > 0) return t("rewind.busy.prompt")
  if (membersWorking.value) return t("rewind.busy.members")
  if (session.loop !== undefined) return t("rewind.busy.loop")
  return undefined
})
const runningTasks = computed(() => (view.value?.backgroundTasks ?? []).filter((task) => task.finish === undefined).length)
const rewinding = useRewind({ pane: () => props.pane })
/** A user message's edit, sent in its place where the Session forks (file-rewind.md §11), with the files since restored when asked. */
const parkedEditsBySession = new Map<string, MessageEditing["parked"]>()
const messageEditing = computed<MessageEditing>(() => {
  const sessionId = props.sessionId
  let parked = parkedEditsBySession.get(sessionId)
  if (parked === undefined) {
    parked = new Map()
    parkedEditsBySession.set(sessionId, parked)
  }
  return {
    restorable: async (key) => {
      if (props.sessionId !== sessionId) return 0
      const message = rewindMessages.value.find((one) => one.key === key)
      return message === undefined || !fileChanges.value ? 0 : rewinding.restorableSince(sessionId, turnsSince(rewindTurns.value, message))
    },
    send: async (key, edit, restoreCode) => {
      if (props.sessionId !== sessionId) return
      const message = rewindMessages.value.find((one) => one.key === key)
      if (message === undefined) throw new Error(t("rewind.refused.turn"))
      const blocked = rewindUnavailable.value
      if (blocked !== undefined) throw new Error(blocked)
      await rewinding.resend(sessionId, message.cut, restoreCode && fileChanges.value ? turnsSince(rewindTurns.value, message) : undefined, edit, summary.value?.cwd)
    },
    parked,
  }
})
/**
 * A message sent again in a fork before it (file-rewind.md §11), as a turn's Retry and `/retry` do:
 * with `model` when another, the files since restored when asked.
 */
async function retryMessageFor(sessionId: string, key: string, model: ModelChoice | undefined, restoreCode: boolean): Promise<void> {
  if (props.sessionId !== sessionId) return
  const message = rewindMessages.value.find((one) => one.key === key)
  if (message === undefined) throw new Error(t("rewind.refused.turn"))
  const blocked = rewindUnavailable.value
  if (blocked !== undefined) throw new Error(blocked)
  const turns = restoreCode && fileChanges.value ? turnsSince(rewindTurns.value, message) : undefined
  await rewinding.resend(sessionId, message.cut, turns, { text: message.text, images: message.images }, summary.value?.cwd, model === undefined ? {} : { model })
}
/** A turn's Retry, where the Session can fork and nothing holds it now. */
const turnRetry = computed<TurnRetry | undefined>(() => {
  if (!(canFork.value && rewindable.value && rewindUnavailable.value === undefined)) return undefined
  const sessionId = props.sessionId
  return {
    model: view.value?.model,
    restorable: messageEditing.value.restorable,
    run: (key, model, restoreCode) => retryMessageFor(sessionId, key, model, restoreCode),
  }
})
/**
 * `/retry [model]`: the latest message that can be sent again, with the model the words name (one by
 * its name or id, or the only one whose name holds them), else with the Session's. False when nothing
 * was sent, so the composer gives the command back.
 */
async function retryLatest(words: string): Promise<boolean> {
  const sessionId = props.sessionId
  // The latest message, not the latest one a fork can go back before: one sent while a turn ran says why it cannot be retried.
  const latest = [...(view.value?.rows ?? [])].reverse().find((row) => row.kind === "user")
  const message = latest === undefined ? undefined : rewindMessages.value.find((one) => one.key === latest.key)
  const blocked = rewindUnavailable.value ?? (latest === undefined ? t("retry.nothing") : message === undefined ? t("retry.midTurn") : undefined)
  if (blocked !== undefined || message === undefined) {
    toast.push({ tone: "danger", title: t("retry.unavailable"), description: blocked })
    return false
  }
  let model: ModelChoice | undefined
  if (words !== "") {
    if (models.providers === undefined && models.available) await models.load()
    if (unmounted || props.sessionId !== sessionId) return false
    const choices = modelChoices(models.providers ?? [], view.value?.model)
    const found = modelsNamed(words, choices)
    // The same model from more than one provider is still one model: the Session's provider's comes first.
    const one = found.length > 0 && found.every((choice) => choice.modelId === found[0]!.modelId) ? found[0] : undefined
    if (one === undefined) {
      const names = [...new Set((found.length === 0 ? choices : found).map((choice) => choice.name))].slice(0, 8)
      toast.push({ tone: "danger", title: t(found.length === 0 ? "retry.unknownModel" : "retry.ambiguousModel", { name: words }), ...(names.length === 0 ? {} : { description: t("retry.modelChoices", { names: names.join(t("retry.nameSeparator")) }) }) })
      return false
    }
    model = sameModel(one, view.value?.model) ? undefined : one
  }
  try {
    await retryMessageFor(sessionId, message.key, model, false)
    return true
  } catch (cause) {
    toast.push({ tone: "danger", title: t("retry.failed"), description: cause instanceof Error ? cause.message : String(cause) })
    return false
  }
}
const split = computed(() => props.pane === "split")
/** The main line's messages, oldest first and the queued ones last, for the composer's ↑ recall. */
const sentMessages = computed(() => [
  ...(view.value?.messageHistory ?? []),
  ...(view.value?.queued ?? []).map((input) => input.text),
].filter((text) => text.trim() !== ""))
/** The App Server serves the permission methods on the connection; a Session may also list them. */
const permissionControl = computed(() => {
  const session = view.value
  const sessionId = props.sessionId
  const serves = (method: string) => connection.supports(method) || session?.methods.includes(method) === true
  if (session?.status !== "ready" || !serves("session.permission.get") || !serves("session.permission.update")) return undefined
  return { policy: session.permission, select: (preset: PermissionPreset) => setPermissionFor(sessionId, preset) }
})
/** In split view only the pane the operator is in answers approvals from the keyboard. */
const approvalKeyboard = computed(() => active.value && split.value === (ui.activePane === "split") && ui.approvalKeyboard(props.sessionId, MAIN_BRANCH, view.value?.approvals ?? []))
/** Whether main's question and plan cards may take focus: the pane is active and main shows, by the approvals' rule. */
const promptKeyboard = computed(() => active.value && split.value === (ui.activePane === "split") && ui.approvalKeyboard(props.sessionId, MAIN_BRANCH, [{ branchId: MAIN_BRANCH }]))
const composer = ref<InstanceType<typeof ComposerPanel>>()
watch(prompted, (isPrompted, wasPrompted) => {
  if (!active.value || !wasPrompted || isPrompted || split.value !== (ui.activePane === "split")) return
  void nextTick(() => {
    if (!active.value || typeof document === "undefined" || document.querySelector?.("dialog[open]") !== null) return
    const current = document.activeElement
    if (current === null || current === document.body) composer.value?.focus()
  })
})
/** A widget's `sendPrompt`: its text goes into the message box, for the user to send. */
provide(WIDGET_PROMPT, (text: string) => { void composer.value?.insert(text) })
/** Files dragged in from outside over any part of the pane, while the composer is there to take them. */
const dropping = ref(false)
const pageEl = ref<HTMLElement>()
let unmounted = false
const stoppingLocal = ref(false)

function clearDrop(): void {
  dropping.value = false
}

function onDragEnter(event: DragEvent): void {
  if (composer.value === undefined || !carriesFiles(event)) return
  event.preventDefault()
  dropping.value = true
}

function onDropOver(event: DragEvent): void {
  if (composer.value === undefined || !carriesFiles(event)) {
    dropping.value = false
    return
  }
  if (event.dataTransfer) event.dataTransfer.dropEffect = "copy"
}

function dropFiles(event: DragEvent): void {
  dropping.value = false
  if (!carriesFiles(event)) return
  const dropped = [...(event.dataTransfer?.files ?? [])]
  if (dropped.length > 0) composer.value?.attach(dropped)
  composer.value?.focus()
}

/** Whether a native drag event's page position lies over this Session's pane. */
function inPane(x: number, y: number): boolean {
  const box = pageEl.value?.getBoundingClientRect()
  return box !== undefined && x >= box.left && x <= box.right && y >= box.top && y <= box.bottom
}

async function attachDroppedPaths(paths: string[]): Promise<void> {
  const sessionId = props.sessionId
  const outcomes = await Promise.allSettled(paths.map((path) => readDroppedFile(path)))
  if (unmounted || props.sessionId !== sessionId) return
  const loaded = outcomes.flatMap((outcome) => outcome.status === "fulfilled" ? [outcome.value] : [])
  if (loaded.length > 0) composer.value?.attach(loaded)
  const failure = outcomes.find((outcome): outcome is PromiseRejectedResult => outcome.status === "rejected")
  if (failure !== undefined) {
    const reason: unknown = failure.reason
    const description = reason instanceof Error ? reason.message : typeof reason === "string" ? reason : undefined
    toast.push({ tone: "danger", title: t("composer.dropReadFailed"), ...(description === undefined || description === "" ? {} : { description }) })
  }
}

/** Finder drops arrive as native events with real paths and CSS-pixel positions. */
function onNativeDragDrop(event: Event): void {
  const detail = (event as CustomEvent<DesktopDropEvent>).detail
  if (detail === undefined || typeof detail !== "object") return
  if (detail.type === "leave") {
    dropping.value = false
    return
  }
  if (detail.type === "enter" || detail.type === "over") {
    dropping.value = composer.value !== undefined && inPane(detail.x, detail.y)
    return
  }
  if (detail.type !== "drop") return
  const inside = inPane(detail.x, detail.y)
  dropping.value = false
  if (!inside || composer.value === undefined) return
  const { mentions, attachPaths } = classifyDroppedItems(detail.items, summary.value?.cwd)
  if (mentions.length > 0) void composer.value.insertMentions(mentions)
  if (attachPaths.length > 0) void attachDroppedPaths(attachPaths)
  composer.value.focus()
}

let nativeDropAttached = false
function attachNativeDrop(): void {
  if (nativeDropAttached || typeof window === "undefined") return
  nativeDropAttached = true
  window.addEventListener?.("lacus:drag-drop", onNativeDragDrop)
  window.addEventListener?.("dragend", clearDrop)
  window.addEventListener?.("blur", clearDrop)
}
function detachNativeDrop(): void {
  if (!nativeDropAttached || typeof window === "undefined") return
  nativeDropAttached = false
  window.removeEventListener?.("lacus:drag-drop", onNativeDragDrop)
  window.removeEventListener?.("dragend", clearDrop)
  window.removeEventListener?.("blur", clearDrop)
}

onMounted(() => {
  active.value = true
  attachNativeDrop()
})
onActivated(() => {
  active.value = true
  chat.open(props.sessionId)
  attachNativeDrop()
  attachComposer()
  applyComposerInsert(ui.composerInsert)
  applyComposerImage(ui.composerImage)
  void applyTranscriptJump(ui.transcriptJumpRequest)
  if (view.value?.status === "ready" && !view.value.running && view.value.methods.includes("session.context.usage")) {
    void readContext().catch(() => {})
  }
  if (view.value?.status === "ready" && usageReportAvailable.value) {
    void readUsageReport()
  }
})
onDeactivated(() => {
  active.value = false
  dropping.value = false
  clearMenuActionTimer()
  detachNativeDrop()
  detachComposer()
})
onBeforeUnmount(() => {
  active.value = false
  unmounted = true
  dropping.value = false
  clearMenuActionTimer()
  detachNativeDrop()
  detachComposer()
})
const contextUsage = shallowRef<ContextUsage>()
watch(contextUsage, (reading) => {
  if (reading !== undefined && view.value?.sessionId === props.sessionId && view.value.contextUsage !== reading) view.value.contextUsage = reading
})
watch(() => view.value?.contextUsage, (reading) => {
  if (reading !== undefined && reading !== contextUsage.value) contextUsage.value = reading
})
const branchable = computed(() => connection.supports("session.branch_end") && view.value?.status === "ready")
const canNewLine = computed(() => connection.supports("session.branch_create") && view.value?.status === "ready")
watch(() => view.value?.status, (status) => { if (status === "ready") void models.load() }, { immediate: true })
useModelFallback({ view: () => view.value, cwd: () => summary.value?.cwd })
const { commands, failure, forkAt, aside, asideHistory, askAside } = useSessionCommands({
  sessionId: () => props.sessionId,
  pane: () => props.pane,
  view,
  summary,
  contextUsage,
  confirm: (message, options) => forkConfirm.value?.open(message, options) ?? Promise.resolve(false),
  askTitle: () => { if (summary.value !== undefined) void renameDialog.value?.open(summary.value) },
  askExport: (fileName) => { void exportDialog.value?.open(props.sessionId, title.value, fileName) },
  askCopy: (markdown, blocks) => { void copyPicker.value?.open(markdown, blocks) },
})
/** Asks the main line to commit the changes of the turn that just ended. */
async function commit(): Promise<void> {
  try {
    await chat.submit(props.sessionId, MAIN_BRANCH, t("timeline.commitPrompt"))
  } catch (cause) {
    failure(cause)
  }
}
const sessionCommands = computed(() => commands.value ? {
  ...commands.value,
  tasks: () => panes.show(props.sessionId, "tasks"),
  ...(rewindable.value ? { rewind: () => rewindDialog.value?.open() } : {}),
  ...(canFork.value && rewindable.value ? { retry: retryLatest } : {}),
} : undefined)
/** The header's panel button shows the right panel again on the view it last had, or hides it. */
const detailOpen = computed(() => panes.of(props.sessionId).open)
function toggleDetail(): void {
  if (detailOpen.value) panes.close(props.sessionId)
  else panes.show(props.sessionId, panes.of(props.sessionId).view)
}

// Text a panel puts into this Session's composer (the review comments of the changes panel, a file
// of the tree). A file link written `[@path](…)` goes in as the `@path` mention the picker inserts.
function applyComposerInsert(request: typeof ui.composerInsert): void {
  if (!active.value || request === undefined || request.sessionId !== props.sessionId) return
  ui.composerInsert = undefined
  const draft = drafts.get(`session:${props.sessionId}:main`)
  const { text, mentions } = unlinkMentions(request.text)
  draft.mentions = [...draft.mentions, ...mentions.filter((mention) => !draft.mentions.some((known) => known.label === mention.label && known.path === mention.path))]
  if (composer.value !== undefined) {
    if (mentions.length === 1 && text.trim() === mentions[0]!.label) void composer.value.insertMentions(mentions)
    else void composer.value.insert(text)
    void nextTick(() => composer.value?.focus())
    return
  }
  draft.text = draft.text === "" ? text : `${draft.text}\n\n${text}`
}
watch(() => ui.composerInsert, (request) => { applyComposerInsert(request) })

function applyComposerImage(request: typeof ui.composerImage): void {
  if (!active.value || request === undefined || request.sessionId !== props.sessionId || composer.value === undefined) return
  ui.composerImage = undefined
  composer.value.attach([request.file])
  void nextTick(() => composer.value?.focus())
}
watch(() => [ui.composerImage, composer.value, active.value] as const, ([request]) => { applyComposerImage(request) }, { flush: "post" })

// A shortcut opens a menu of the composer in the pane the operator is in; within the key press,
// which a file chooser needs.
watch(() => ui.composerMenu, (request) => {
  if (!active.value || request === undefined || request.pane !== (props.pane ?? "main")) return
  ui.composerMenu = undefined
  composer.value?.openMenu(request.menu)
}, { flush: "sync" })
// The command palette lists and runs the `/` commands of the composer in the pane it was opened from.
let unregisterComposer: (() => void) | undefined
function attachComposer(): void {
  if (unregisterComposer !== undefined) return
  unregisterComposer = ui.registerComposer(props.pane ?? "main", {
    commands: () => composer.value?.paletteCommands() ?? [],
    run: (name) => composer.value?.runFromPalette(name),
  })
}
function detachComposer(): void {
  unregisterComposer?.()
  unregisterComposer = undefined
}
attachComposer()

const listSkills = computed(() => {
  const cwd = summary.value?.cwd
  if (cwd === undefined || !connection.supports("skills.catalog")) return undefined
  return async () => (await connection.client.call("skills.catalog", { cwd }, readSkills)).entries.filter((skill) => skill.enabled && skill.shadowedBy === undefined && skill.userInvocable)
})
watch(() => props.sessionId, () => {
  contextUsage.value = view.value?.contextUsage
  ++convertAsideSeq
  convertingAside.value = false
})
watch(() => [props.sessionId, view.value?.status, view.value?.running] as const, async ([, status, running]) => {
  if (!active.value || status !== "ready" || running || !view.value?.methods.includes("session.context.usage")) return
  try {
    await readContext()
  } catch { /* the meter keeps its last reading; /usage reports the failure */ }
}, { immediate: true })

/** The current Session's lightweight usage summary for the composer's status bar pill. */
const usageReport = ref<UsageReport>()
watch(usageReport, (reading) => {
  if (reading !== undefined && view.value?.sessionId === props.sessionId) view.value.usageReport = reading
})
const usageReportAvailable = computed(() => view.value?.methods?.includes("session.usage.report") === true && typeof chat.usageReport === "function")
let usageSeq = 0
watch(() => props.sessionId, () => {
  usageReport.value = view.value?.usageReport
})
async function readUsageReport(): Promise<void> {
  if (!usageReportAvailable.value) return
  const sessionId = props.sessionId
  const seq = ++usageSeq
  try {
    const reading = await chat.usageReport(sessionId)
    if (sessionId === props.sessionId && seq === usageSeq) {
      usageReport.value = reading
      if (view.value?.sessionId === sessionId) view.value.usageReport = reading
    }
  } catch { /* the report popover shows its own read failures */ }
}
watch(() => [props.sessionId, view.value?.status, usageReportAvailable.value] as const, ([, status, available]) => {
  if (active.value && status === "ready" && available) void readUsageReport()
}, { immediate: true })
watch(() => view.value?.running, (running, before) => {
  if (active.value && before === true && running === false && usageReportAvailable.value) void readUsageReport()
})

/** Per-session USD soft budget guardrail: warns once at 80% and once at 100% per budget cap. */
const sessionCostUsd = computed(() => sessionEstimatedCost(view.value, (id) => models.priceOf(id)))
const budgetAlerted = new Map<string, { warn?: number; cap?: number }>()
watch([() => props.sessionId, sessionCostUsd, () => preferences?.sessionBudgetUsd ?? 0, active], ([sessionId, cost, cap, isActive]) => {
  if (!isActive || cap <= 0 || cost === undefined || !Number.isFinite(cost) || cost <= 0) return
  const seen = budgetAlerted.get(sessionId) ?? {}
  const currentLocale = locale?.value ?? "en"
  const capLabel = formatUsd(cap, currentLocale) ?? `$${cap}`
  const spentLabel = formatUsd(cost, currentLocale) ?? `$${cost.toFixed(2)}`
  const economyAction = supportsModelEfficiency()
    ? {
        label: t("usage.budgetSwitchEconomy"),
        run: () => {
          void applyEfficiencyPreset("economy")
            .then(() => toast.push({ tone: "success", title: t("switcher.optionSet", { setting: t("switcher.efficiencyPreset"), option: t("switcher.presetEconomy") }) }))
            .catch(failure)
        },
      }
    : undefined
  if (cost >= cap && seen.cap !== cap) {
    seen.cap = cap
    seen.warn = cap
    budgetAlerted.set(sessionId, seen)
    const action = view.value?.running
      ? { label: t("usage.budgetStopRun"), run: () => { void stop() } }
      : economyAction
    toast.push({
      tone: "danger",
      title: t("usage.budgetCapTitle", { cap: capLabel, spent: spentLabel }),
      ...(action === undefined ? {} : { action }),
      durationMs: 8000,
    })
  } else if (cost >= cap * 0.8 && cost < cap && seen.warn !== cap) {
    seen.warn = cap
    budgetAlerted.set(sessionId, seen)
    toast.push({
      tone: "info",
      title: t("usage.budgetWarnTitle", { percent: Math.round((cost / cap) * 100), cap: capLabel }),
      ...(economyAction === undefined ? {} : { action: economyAction }),
      durationMs: 6000,
    })
  }
})

/** Reads the main line's context window again, for the Session still shown. */
let contextSeq = 0
async function readContext(): Promise<void> {
  const sessionId = props.sessionId
  const seq = ++contextSeq
  const reading = await chat.usage(sessionId)
  if (sessionId === props.sessionId && seq === contextSeq) {
    contextUsage.value = reading
    if (view.value?.sessionId === sessionId) view.value.contextUsage = reading
  }
}

async function compactContext(): Promise<void> {
  const sessionId = props.sessionId
  try {
    const result = await chat.compact(sessionId)
    if (unmounted || props.sessionId !== sessionId) return
    toast.push({ tone: result.status === "completed" ? "success" : "info", title: t(result.status === "completed" ? "context.compacted" : "context.compactSkipped") })
  } catch (cause) {
    if (unmounted || props.sessionId !== sessionId) return
    toast.push({ tone: "danger", title: t("context.compactFailed"), description: cause instanceof Error ? cause.message : String(cause) })
    return
  }
  try {
    await readContext()
  } catch {
    // Compaction already succeeded; keep existing reading if usage refresh fails.
  }
}

/** Moves where the main line compacts (`startup.autoCompactWindow`, `"auto"` for the model's window), then reads the window again. */
async function setContextWindow(tokens: number | "auto"): Promise<void> {
  const sessionId = props.sessionId
  await chat.setAutoCompact(sessionId, tokens)
  if (sessionId === props.sessionId) await readContext()
}

/** The composer's context popover reads the window again, compacts it and moves its threshold, where the Session serves those. */
const contextActions = computed<ContextActions | undefined>(() => {
  const methods = view.value?.methods ?? []
  if (!methods.includes("session.context.usage")) return undefined
  return {
    refresh: readContext,
    compact: methods.includes("session.context.compact") ? compactContext : undefined,
    setWindow: connection.supports("session.model.update") ? setContextWindow : undefined,
  }
})

// A turn that completes while this Session is shown asks for the message the user would send next,
// when the draft is empty and nothing else waits for the user (PromptSuggestion §4.2).
watch(() => [props.sessionId, view.value?.completedTurn] as const, ([sessionId, turnId], [shownBefore]) => {
  const session = view.value
  if (!active.value || turnId === undefined || sessionId !== shownBefore || session === undefined || !session.methods.includes("session.suggestion.request")) return
  if (session.approvals.length > 0 || session.questions.length > 0 || session.reviews.length > 0 || session.goal?.status.kind === "active" || session.loop !== undefined) return
  const draft = drafts.get(`session:${sessionId}:main`)
  if (draft.text !== "" || draft.images.length > 0 || draft.pastes.length > 0 || draft.files.length > 0) return
  void chat.suggestAfter(sessionId, turnId).catch(() => {})
})
/** The main line's goal while it is still being worked toward; a finished one leaves the bar. */
const shownGoal = computed(() => {
  const goal = view.value?.goal
  const kind = goal?.status.kind
  return kind === "active" || kind === "paused" || kind === "blocked" ? goal : undefined
})
const suggestion = computed(() => {
  const offer = view.value?.suggestion
  if (offer === undefined) return undefined
  const sessionId = props.sessionId
  return { text: offer.text, accept: () => chat.takeSuggestion(sessionId, "accept"), dismiss: () => chat.takeSuggestion(sessionId, "dismiss") }
})

type DockPanel = "goal" | "loop" | "budget" | "todos" | "members"
type DockPill = { id: DockPanel; label: string; meta: string; icon: Component; tone?: "primary" | "warning" }
const expandedDock = ref<DockPanel>()
const todoDone = computed(() => (view.value?.todos ?? []).filter((todo) => todo.status === "completed").length)
const workingMembers = computed(() => (view.value?.members ?? []).filter((member) => member.finish === undefined).length)
/** The passive status panels as a compact single-row strip above the composer. */
const statusPills = computed<DockPill[]>(() => {
  const pills: DockPill[] = []
  const goal = shownGoal.value
  if (goal !== undefined) pills.push({ id: "goal", label: t("goal.bar"), meta: goalStatusWords(goal.status, t), icon: Target, ...(goal.status.kind === "blocked" ? { tone: "warning" as const } : { tone: "primary" as const }) })
  const loop = view.value?.loop
  if (loop !== undefined) pills.push({ id: "loop", label: t("loop.bar"), meta: t("loop.runs", { count: loop.runs }), icon: Repeat, tone: "primary" })
  const budget = view.value?.budget
  if (budget !== undefined) pills.push({ id: "budget", label: t("budget.bar"), meta: `${budgetPercent(budget.spent, budget.target)}%`, icon: Gauge })
  const todos = view.value?.todos ?? []
  if (todos.length > 0) pills.push({ id: "todos", label: t("todo.title"), meta: `${todoDone.value}/${todos.length}`, icon: ListChecks })
  if (hasWorkingMembers.value) {
    const waiting = membersAwaitingApproval.value
    pills.push({
      id: "members",
      label: t("members.title"),
      meta: waiting > 0 ? t("members.awaitingCount", { count: waiting }) : t("members.runningCount", { count: workingMembers.value }),
      icon: Users,
      tone: waiting > 0 ? "warning" : "primary",
    })
  }
  return pills
})
function toggleDock(id: DockPanel): void {
  expandedDock.value = expandedDock.value === id ? undefined : id
}
const expandedStillActive = computed(() => {
  const id = expandedDock.value
  if (id === "goal") return shownGoal.value !== undefined
  if (id === "loop") return view.value?.loop !== undefined
  if (id === "budget") return view.value?.budget !== undefined
  if (id === "todos") return (view.value?.todos.length ?? 0) > 0
  if (id === "members") return hasWorkingMembers.value
  return true
})
watch(expandedStillActive, (available) => { if (!available) expandedDock.value = undefined }, { flush: "sync" })

/** Sends from the composer; the transcript goes to its end, as a sent message is read from there. */
function sendFor(sessionId: string, text: string, attachments: DraftAttachments): Promise<void> {
  clearAutoRecovery(sessionId, MAIN_BRANCH)
  if (props.sessionId === sessionId) transcript.value?.jumpToLatest()
  return chat.submit(sessionId, MAIN_BRANCH, text, attachments)
}
/** Sends the draft into the running turn at its next boundary instead of queueing it. */
function steerFor(sessionId: string, text: string, attachments: DraftAttachments): Promise<void> {
  clearAutoRecovery(sessionId, MAIN_BRANCH)
  if (props.sessionId === sessionId) transcript.value?.jumpToLatest()
  return chat.submit(sessionId, MAIN_BRANCH, text, attachments, "steer")
}
const send = computed(() => {
  const sessionId = props.sessionId
  return (text: string, attachments: DraftAttachments) => sendFor(sessionId, text, attachments)
})
const steer = computed(() => {
  const sessionId = props.sessionId
  return (text: string, attachments: DraftAttachments) => steerFor(sessionId, text, attachments)
})
const steerAvailable = computed(() => connection.phase === "connected")
/** A quick reply under the latest reply (§4.16) sends its words as the composer would, while the composer is there. */
const quickReply = computed(() => {
  if (prompted.value || view.value?.status !== "ready") return undefined
  const submit = send.value
  return (text: string) => submit(text, { images: [], pastes: [] })
})

/** Runs the main line again after its latest turn failed; a second press waits for the first. */
const retrying = ref(false)
let retrySeq = 0
let stopSeq = 0
async function retryTurn(): Promise<void> {
  if (retrying.value) return
  const seq = ++retrySeq
  retrying.value = true
  const sessionId = props.sessionId
  clearAutoRecovery(sessionId, MAIN_BRANCH)
  transcript.value?.jumpToLatest()
  try {
    await chat.retry(sessionId, MAIN_BRANCH)
  } catch (cause) {
    failure(cause)
  } finally {
    if (!unmounted && seq === retrySeq && props.sessionId === sessionId) retrying.value = false
  }
}

/** Compacts context and immediately retries the failed turn for context-limit recovery. */
async function compactAndRetry(): Promise<void> {
  if (retrying.value) return
  const seq = ++retrySeq
  retrying.value = true
  const sessionId = props.sessionId
  clearAutoRecovery(sessionId, MAIN_BRANCH)
  try {
    const compactResult = await chat.compact(sessionId)
    if (unmounted || seq !== retrySeq || props.sessionId !== sessionId) return
    if (compactResult.status !== "completed") {
      toast.push({
        tone: "info",
        title: t("context.compactSkipped"),
        ...(compactResult.reason ? { description: compactResult.reason } : {}),
      })
      return
    }
    transcript.value?.jumpToLatest()
    await chat.retry(sessionId, MAIN_BRANCH)
  } catch (cause) {
    failure(cause)
  } finally {
    if (!unmounted && seq === retrySeq && props.sessionId === sessionId) retrying.value = false
  }
}

async function setPlanningFor(sessionId: string, active: boolean): Promise<void> {
  await chat.setPlanning(sessionId, active)
}

/**
 * Stops main's run. The messages queued behind it are withdrawn first and come back to the
 * composer, as Claude Code's Esc puts them back, so none of them starts once the run has stopped.
 */
async function stop(): Promise<void> {
  if (stoppingLocal.value) return
  const seq = ++stopSeq
  stoppingLocal.value = true
  const sessionId = props.sessionId
  try {
    const session = view.value
    const queued = session?.methods.includes("session.input.withdraw") ? [...session.queued] : []
    const withdrawn = await Promise.allSettled(queued.map((input) => chat.withdrawInput(sessionId, input.id, undefined)))
    const deleted = queued.filter((_, index) => {
      const outcome = withdrawn[index]
      return outcome?.status === "fulfilled" && outcome.value.status === "deleted"
    })
    if (deleted.length > 0) restoreQueued(drafts.get(`session:${sessionId}:main`), deleted)
    await chat.stop(sessionId, MAIN_BRANCH)
  } finally {
    if (!unmounted && seq === stopSeq && props.sessionId === sessionId) stoppingLocal.value = false
  }
}

function stopRun(): void {
  if (stoppingLocal.value) return
  if (!view.value?.stopping && (view.value?.running === true || view.value?.criticActive !== undefined)) {
    stop().catch(failure)
  }
}

// ⌘F, which AppShell hands to the pane the operator is in: the transcript's find bar.
watch(() => ui.findRequest, (request) => {
  if (!active.value || request === undefined || request.pane !== (props.pane ?? "main")) return
  ui.findRequest = undefined
  void transcript.value?.openFind()
}, { flush: "sync" })

watch(() => ui.turnNavRequest, (request) => {
  if (!active.value || request === undefined || request.pane !== (props.pane ?? "main")) return
  ui.turnNavRequest = undefined
  transcript.value?.jumpAdjacentTurn(request.direction)
}, { flush: "sync" })

watch(() => ui.errorNavRequest, (request) => {
  if (!active.value || request === undefined || request.pane !== (props.pane ?? "main")) return
  ui.errorNavRequest = undefined
  transcript.value?.jumpToNextError()
}, { flush: "sync" })

watch(() => ui.workToggleRequest, (request) => {
  if (!active.value || request === undefined || request.pane !== (props.pane ?? "main")) return
  ui.workToggleRequest = undefined
  transcript.value?.toggleAllWork()
}, { flush: "sync" })

watch(() => ui.outlineRequest, (request) => {
  if (!active.value || request === undefined || request.pane !== (props.pane ?? "main")) return
  ui.outlineRequest = undefined
  transcript.value?.openOutline()
}, { flush: "sync" })

// A panel's "jump to row" request scrolls this Session's transcript, loading older history when needed.
async function applyTranscriptJump(request: typeof ui.transcriptJumpRequest): Promise<void> {
  if (!active.value || request === undefined || request.sessionId !== props.sessionId || view.value?.status !== "ready" || transcript.value === undefined) return
  ui.transcriptJumpRequest = undefined
  const sessionId = props.sessionId
  await nextTick()
  const timeline = transcript.value
  if (!active.value || timeline === undefined) return
  if (request.key !== undefined && timeline.jumpToRowKey(request.key)) return
  if (request.sequence === undefined || timeline.jumpToMessage(request.sequence)) return
  const loaded = await chat.loadOlder(sessionId, request.sequence).catch(() => false)
  await nextTick()
  if (!active.value || props.sessionId !== sessionId || timeline !== transcript.value) return
  if (request.key !== undefined && timeline.jumpToRowKey(request.key)) return
  if (loaded && timeline.jumpToMessage(request.sequence)) return
  toast.push({ tone: "danger", title: t("timeline.messageUnavailable") })
}
watch(() => [ui.transcriptJumpRequest, view.value?.status, transcript.value, active.value] as const, ([request]) => { void applyTranscriptJump(request) }, { flush: "post", immediate: true })

watch(() => props.sessionId, () => {
  ++retrySeq
  ++stopSeq
  stoppingLocal.value = false
  retrying.value = false
})

/** Puts the `/btw` answer into the composer, ready to send or edit. */
function promoteAside(text: string): void {
  ui.requestComposerInsert(props.sessionId, text)
  void nextTick(() => composer.value?.focus())
}

/** Asks a multi-turn `/btw` follow-up carrying the previous Q&A context without touching the main composer draft. */
function followUpAside(question: string): void {
  const current = aside.value
  if (current?.answer === undefined) {
    void askAside(question)
    return
  }
  const clippedAnswer = current.answer.length > 2400 ? `${current.answer.slice(0, 2400)}…` : current.answer
  const wire = `Previous side question: ${current.question}\nPrevious answer:\n${clippedAnswer}\n\nFollow-up question: ${question}`
  void askAside(question, wire)
}

const convertingAside = ref(false)
let convertAsideSeq = 0

/** Asks `/btw` to explain a highlighted passage from the transcript without touching the main draft. */
function askAsideSelection(selected: string): void {
  const trimmed = selected.trim()
  if (trimmed === "") return
  const oneLine = trimmed.replace(/\s+/g, " ")
  const snippet = oneLine.length > 96 ? `${oneLine.slice(0, 96)}…` : oneLine
  const display = t("aside.explainSelectionLabel", { snippet })
  const clipped = trimmed.length > 2400 ? `${trimmed.slice(0, 2400)}…` : trimmed
  const wire = `Explain this excerpt from the conversation concisely:\n\n> ${clipped.replace(/\n/g, "\n> ")}`
  void askAside(display, wire)
}

/** Promotes the current `/btw` side question & answer into a dedicated child branch line. */
async function convertAsideToBranch(): Promise<void> {
  if (convertingAside.value) return
  const current = aside.value
  if (current === undefined) return
  const targetSessionId = props.sessionId
  const targetAsideId = current.id
  const seq = ++convertAsideSeq
  const clippedAnswer = current.answer === undefined
    ? ""
    : (current.answer.length > 3000 ? `${current.answer.slice(0, 3000)}…` : current.answer)
  const prompt = clippedAnswer === ""
    ? current.question
    : `${t("aside.branchSeedHeader")}\n\n**Q:** ${current.question}\n\n**A:**\n${clippedAnswer}\n\n${t("aside.branchSeedFooter")}`
  convertingAside.value = true
  try {
    await createBranch(prompt)
    if (!unmounted && seq === convertAsideSeq && props.sessionId === targetSessionId && aside.value?.id === targetAsideId) {
      aside.value = undefined
    }
  } catch (cause) {
    failure(cause)
  } finally {
    if (!unmounted && seq === convertAsideSeq && props.sessionId === targetSessionId) convertingAside.value = false
  }
}

/** Asks the side question again, replacing the failed card with a pending one. */
function retryAside(): void {
  const current = aside.value
  if (current === undefined) return
  void askAside(current.question, current.wire)
}

const findKeys = shortcutText("findInSession")
let menuActionTimer: ReturnType<typeof setTimeout> | undefined
function clearMenuActionTimer(): void {
  clearTimeout(menuActionTimer)
  menuActionTimer = undefined
}

/** The header menu's find: after the menu has closed and handed the focus back to its trigger. */
function findFromMenu(): void {
  clearMenuActionTimer()
  menuActionTimer = setTimeout(() => {
    menuActionTimer = undefined
    if (!active.value || unmounted) return
    void transcript.value?.openFind()
  })
}

function jumpNextError(): void {
  transcript.value?.jumpToNextError()
}

function exportFromMenu(): void {
  clearMenuActionTimer()
  menuActionTimer = setTimeout(() => {
    menuActionTimer = undefined
    if (!active.value || unmounted) return
    void exportDialog.value?.open(props.sessionId, title.value)
  })
}

// Escape outside the composer's field, which AppShell hands to the pane it was pressed in: an open
// find bar closes first, so the key does not also stop the run; an inline prompt (approval,
// question, or plan review) keeps Escape for its own dismissal/decline.
watch(() => ui.interruptRequest, (request) => {
  if (!active.value || request === undefined || request.pane !== (props.pane ?? "main")) return
  ui.interruptRequest = undefined
  if (transcript.value?.dismissFind() === true) return
  if (!prompted.value) stopRun()
}, { flush: "sync" })

function selectModel(model: ModelId): Promise<void> {
  return chat.setModel(props.sessionId, model)
}

function openLine(branchId: string): void {
  chat.ensureLine(props.sessionId, branchId)
  panes.openLine(props.sessionId, branchId)
}

function branch(text: string, cut: number): void {
  ui.requestNewLine({ sessionId: props.sessionId, parentBranchId: MAIN_BRANCH, at: cut, text })
}

async function createBranchFor(sessionId: string, prompt: string): Promise<void> {
  const at = chat.views[sessionId]?.lastTurnEnd
  if (at === undefined) throw new Error(t("lines.noFinishedTurn"))
  const branchId = await chat.createLine(sessionId, MAIN_BRANCH, at, prompt)
  panes.openLine(sessionId, branchId)
}

async function createBranch(prompt: string): Promise<void> {
  return createBranchFor(props.sessionId, prompt)
}

const createBranchAction = computed(() => {
  const sessionId = props.sessionId
  return (prompt: string) => createBranchFor(sessionId, prompt)
})

/** Makes the split pane's Session the routed one, and the routed one the split. */
async function swapPanes(): Promise<void> {
  const main = route.params.sessionId
  if (typeof main !== "string") return
  await router.push(`/chat/${props.sessionId}`)
  ui.openSplit(main)
  ui.activePane = "main"
}

async function setPermissionFor(sessionId: string, preset: PermissionPreset): Promise<void> {
  const outcome = await chat.setPermission(sessionId, preset)
  if (outcome === "conflict") {
    toast.push({ tone: "info", title: t("permission.conflict") })
  }
}

let pullingQueued = false
async function pullLastQueued(): Promise<boolean> {
  const sessionId = props.sessionId
  const item = chat.views[sessionId]?.queued.at(-1)
  if (item === undefined) return false
  if (pullingQueued) return true
  pullingQueued = true
  try {
    const result = await chat.withdrawInput(sessionId, item.id, undefined)
    if (result.status === "deleted") {
      restoreQueued(drafts.get(`session:${sessionId}:main`), [item])
      return true
    }
    if (active.value && props.sessionId === sessionId) {
      toast.push({ tone: "info", title: t("queue.notHeld") })
    }
    return false
  } catch (cause) {
    if (active.value && props.sessionId === sessionId) {
      toast.push({ tone: "danger", title: t("command.failed"), description: cause instanceof Error ? cause.message : String(cause) })
    }
    return false
  } finally {
    pullingQueued = false
  }
}
</script>

<template>
  <section v-if="view?.status === 'closed'" class="removed-state route-page">
    <h1 data-route-heading tabindex="-1">{{ t("chat.removedTitle") }}</h1>
    <p>{{ t("chat.removedDescription") }}</p>
    <RouterLink to="/chat/new">{{ t("sidebar.newSession") }}</RouterLink>
  </section>

  <section v-else-if="view?.status === 'failed'" class="removed-state route-page">
    <h1 data-route-heading tabindex="-1">{{ title }}</h1>
    <p role="alert">{{ view.error }}</p>
    <button type="button" class="ui-button" data-variant="secondary" data-size="sm" @click="chat.reload(view.sessionId)">
      <RotateCcw aria-hidden="true" />{{ t("chat.retryLoad") }}
    </button>
  </section>

  <section v-else-if="!view || view.status === 'loading'" class="chat-loading" aria-busy="true">
    <h1 class="sr-only">{{ t("route.session") }}</h1>
    <BrandMark animated class="boot-mark" />
    <p>{{ t("common.loading") }}</p>
    <div class="ui-skeleton-stack chat-loading-skeleton" aria-hidden="true">
      <span class="ui-skeleton ui-skeleton-line" style="width: 72%" />
      <span class="ui-skeleton ui-skeleton-line" style="width: 92%" />
      <span class="ui-skeleton ui-skeleton-line" style="width: 58%" />
    </div>
  </section>

  <section v-else ref="pageEl" class="chat-page" @dragenter="onDragEnter">
    <ConfirmDialog ref="forkConfirm" />
    <SessionRenameDialog ref="renameDialog" />
    <ExportDialog ref="exportDialog" />
    <CopyPickerDialog ref="copyPicker" />
    <TurnChangesDialog
      v-if="fileChanges"
      ref="changesDialog"
      :session-id="sessionId"
      :cwd="summary?.cwd"
      :load="(turnId) => chat.turnChanges(sessionId, MAIN_BRANCH, turnId)"
      :rewind="(turnId, paths) => chat.rewindTurn(sessionId, MAIN_BRANCH, turnId, paths)"
    />
    <RewindDialog
      v-if="rewindable"
      ref="rewindDialog"
      :session-id="sessionId"
      :pane="pane"
      :messages="rewindMessages"
      :turns="rewindTurns"
      :cwd="summary?.cwd"
      :can-fork="canFork"
      :can-restore="fileChanges"
      :unavailable="rewindUnavailable"
      :background-tasks="runningTasks"
    />
    <div class="chat-page-top">
      <header class="session-header" data-tauri-drag-region="deep">
        <button v-if="ui.shellMode === 'compact' && !soloWindow" class="ui-icon-button session-nav" data-variant="ghost" data-size="md" type="button" :aria-label="t('sidebar.openMenu')" @click="ui.drawerOpen = true"><Menu aria-hidden="true" /></button>
        <div class="session-heading">
          <SessionTitleMenu v-if="!split && summary" :session-id="sessionId" :title="title" />
          <h1 v-else data-route-heading tabindex="-1" :title="title">{{ title }}</h1>
          <SessionHeaderMeta v-if="!split && summary" part="heading" :session-id="sessionId" />
        </div>
        <span v-if="view.sessionRunning" class="ui-badge session-running" data-tone="primary"><span class="status-dot" data-state="running" aria-hidden="true" />{{ t(view.stopping || stoppingLocal ? "status.stopping" : "status.running") }}<button v-if="prompted && view.running" type="button" class="session-stop" :aria-label="t('composer.stopResponse')" v-tooltip="t('composer.stopResponse')" :disabled="view.stopping || stoppingLocal" @click="stopRun"><Square fill="currentColor" aria-hidden="true" /></button></span>
        <div class="session-tools">
          <SessionHeaderMeta v-if="!split && summary" part="tools" :session-id="sessionId" @jump-error="jumpNextError" @open-context="composer?.openContext()" />
          <RowActionMenu v-if="!split && summary" :label="t('session.menu')">
            <button type="button" class="ui-menu-item" @click="findFromMenu"><TextSearch aria-hidden="true" /><span>{{ t("find.inSession") }}</span><kbd v-if="findKeys" class="ui-menu-meta">{{ findKeys }}</kbd></button>
            <button type="button" class="ui-menu-item" @click="exportFromMenu"><Download aria-hidden="true" /><span>{{ t("export.menu") }}</span></button>
            <hr class="ui-menu-separator">
            <TranscriptViewMenu :session-id="sessionId" />
            <hr class="ui-menu-separator">
            <SessionPaneMenu :session-id="sessionId" />
          </RowActionMenu>
          <button v-if="!split && summary" class="ui-icon-button" data-variant="ghost" data-size="sm" type="button" :aria-pressed="detailOpen" :aria-label="t('detail.toggle')" v-tooltip="t('detail.toggle')" @click="toggleDetail"><PanelRight aria-hidden="true" /></button>
          <template v-if="split">
            <button type="button" class="ui-icon-button" data-variant="ghost" data-size="sm" :aria-label="t('split.swap')" v-tooltip="t('split.swap')" @click="swapPanes"><ArrowLeftRight aria-hidden="true" /></button>
            <button type="button" class="ui-icon-button" data-variant="ghost" data-size="sm" :aria-label="t('split.close')" v-tooltip="t('split.close')" @click="ui.closeSplit"><X aria-hidden="true" /></button>
          </template>
        </div>
      </header>
    </div>
    <TimelineView
      ref="transcript"
      :transcript="view.transcript"
      :load-older="view.hasOlder ? () => chat.loadOlder(sessionId) : undefined"
      :loading-older="view.loadingOlder"
      :older-error="view.olderError"
      :running="view.running"
      :critic-active="view.criticActive"
      :run-started-at="view.turnStartedAt"
      :active-turn-usage="view.activeTurnUsage"
      :active-turn-steps="view.activeTurnSteps"
      :can-compact="view.methods.includes('session.context.compact')"
      :interruptible="!prompted"
      :retry="view.retry"
      :auto-recovery="autoRecoveryFor(sessionId, MAIN_BRANCH)"
      :session-id="sessionId"
      :model="view.model"
      :quotable="!approval && questions.length === 0 && reviews.length === 0"
      :aside-available="commands?.btw !== undefined"
      :continuable-turn="connection.phase === 'connected' ? view.lastTurnEnd : undefined"
      :branchable="branchable && !approval && questions.length === 0 && reviews.length === 0"
      :rewindable="rewindable && rewindUnavailable === undefined"
      :edit="canFork && rewindable ? messageEditing : undefined"
      :edit-blocked="rewindUnavailable"
      :file-changes="fileChanges"
      :next-steps="commands?.review !== undefined"
      :prompts="prompts"
      :chapter-marks="chapterMarks"
      :load-through="(sequence) => chat.loadOlder(sessionId, sequence)"
      :forkable="connection.supports('session.fork')"
      :retry-turn="turnRetry"
      :shell-runs="shellRuns.of(sessionId)"
      :reply="quickReply"
      @fork="forkAt"
      @pick-copy="(markdown, blocks) => copyPicker?.open(markdown, blocks)"
      @rewind="(message) => rewindDialog?.open({ key: message.key, text: message.text, images: message.images ?? [], at: message.at, cut: message.cut })"
      @changes="changesDialog?.open($event)"
      @review="commands?.review('')"
      @commit="commit"
      @branch="branch"
      @skip-critic="stopRun"
      @open-line="openLine"
      @open-member="(requestId) => panes.openMember(sessionId, requestId)"
      @quote="composer?.quote($event)"
      @ask-aside="askAsideSelection"
      @retry="retryTurn"
      @cancel-auto-recovery="cancelAutoRecovery(sessionId, MAIN_BRANCH)"
      @compact-and-retry="compactAndRetry"
      @open-providers="!soloWindow && router.push({ name: 'settings-providers' })"
      @stop-shell="stopShell"
      @dismiss-shell="(runId) => shellRuns.dismiss(sessionId, runId)"
    />
    <div class="composer-dock">
      <QueuedInputs :session-id="sessionId" :items="view.queued" :running="view.running" :editable="view.methods.includes('session.input.edit')" @pulled="composer?.focus()" />
      <div v-if="aside" class="composer-panel">
        <SideQuestionCard
          v-bind="aside"
          :history-index="asideHistory.index"
          :history-count="asideHistory.count"
          :can-convert-to-branch="canNewLine && view.lastTurnEnd !== undefined"
          :converting="convertingAside"
          @close="aside = undefined"
          @promote="promoteAside"
          @follow-up="followUpAside"
          @retry="retryAside"
          @prev="asideHistory.prev()"
          @next="asideHistory.next()"
          @convert-to-branch="convertAsideToBranch"
        />
      </div>
      <div v-if="approval" class="composer-panel prompt-dock">
        <ApprovalPrompt :key="JSON.stringify([sessionId, approval.branchId, approval.requestId])" :session-id="sessionId" :request="approval" :keyboard="approvalKeyboard" :rules-available="rulesAvailable" :waiting="approvals.length" :upcoming="approvals.slice(1, 3)" @open-member="(requestId) => panes.openMember(sessionId, requestId)" />
      </div>
      <div v-else-if="questions.length" class="composer-panel question-prompts prompt-dock">
        <QuestionPrompt v-for="(question, index) in questions" :key="JSON.stringify([sessionId, question.branchId, question.requestId, question.callId])" :session-id="sessionId" :question="question" :keyboard="promptKeyboard && index === 0" />
      </div>
      <div v-else-if="reviews.length" class="composer-panel question-prompts prompt-dock">
        <PlanReview v-for="(review, index) in reviews" :key="JSON.stringify([sessionId, review.branchId, review.requestId, review.callId])" :session-id="sessionId" :review="review" :keyboard="promptKeyboard && index === 0" />
      </div>
      <div v-if="expandedDock" class="composer-panel dock-expanded">
        <GoalBar v-if="expandedDock === 'goal' && shownGoal" :session-id="sessionId" :goal="shownGoal" :writable="view.methods.includes('session.goal.set') && connection.phase === 'connected'" />
        <LoopBar v-else-if="expandedDock === 'loop' && view.loop" :session-id="sessionId" :loop="view.loop" :running="view.running" :writable="view.methods.includes('session.repeat.set') && connection.phase === 'connected'" />
        <BudgetBar v-else-if="expandedDock === 'budget' && view.budget" :session-id="sessionId" :budget="view.budget" :running="view.running" :stopping="view.stopping || stoppingLocal" @stop="stopRun" />
        <TodoPanel v-else-if="expandedDock === 'todos' && view.todos.length" :session-id="sessionId" :todos="view.todos" />
        <MembersBar v-else-if="expandedDock === 'members' && hasWorkingMembers" :session-id="sessionId" @open="(requestId) => panes.openMember(sessionId, requestId)" />
      </div>
      <div v-if="statusPills.length > 0" class="composer-dock-strip" role="group" :aria-label="t('composer.statusStrip')">
        <button v-for="pill in statusPills" :key="pill.id" type="button" class="ui-chip dock-pill" :aria-pressed="expandedDock === pill.id" :data-tone="pill.tone" v-tooltip="pill.label" @click="toggleDock(pill.id)">
          <component :is="pill.icon" aria-hidden="true" />
          <span>{{ pill.label }}</span>
          <span class="dock-pill-count">{{ pill.meta }}</span>
        </button>
      </div>
    </div>
    <ComposerPanel
      ref="composer"
      :draft-key="`session:${sessionId}:main`"
      :running="view.running"
      :critic-active="view.criticActive !== undefined"
      :stopping="view.stopping || stoppingLocal"
      :prompted="prompted"
      :model="view.model"
      :send="send"
      :steer="steerAvailable ? steer : undefined"
      :session-id="sessionId"
      :usage-report="usageReport"
      :stores-pastes="storesPastes"
      :search-files="searchFiles"
      :permission="permissionControl"
      :stop="stop"
      :model-selectable="connection.supports('session.model.update')"
      :select-model="selectModel"
      :reasoning-effort="view.reasoningEffort"
      :select-effort="connection.supports('session.model.update') ? (value) => chat.setEffort(sessionId, value) : undefined"
      :service-tier="view.serviceTier"
      :select-service-tier="connection.supports('session.model.update') ? async (value) => { await chat.setServiceTier(sessionId, value) } : undefined"
      :create-branch="canNewLine ? createBranchAction : undefined"
      :open-lines="branchable ? () => panes.openLines(sessionId) : undefined"
      :session-commands="sessionCommands"
      :list-skills="listSkills"
      :context-usage="contextUsage"
      :context-actions="contextActions"
      :plan-mode="planControl"
      :history="sentMessages"
      :shell="shellControl"
      :suggestion="suggestion"
      :pull-queued="view.queued.length > 0 ? pullLastQueued : undefined"
    />
    <!-- Over the whole pane while files are dragged in; its children take no pointer, so leaving it means leaving the pane. -->
    <div v-if="dropping" class="chat-drop-zone" @dragenter.prevent @dragover.prevent="onDropOver" @dragleave.self="dropping = false" @drop.prevent="dropFiles">
      <span class="chat-drop-label"><Paperclip aria-hidden="true" />{{ t("composer.dropFiles") }}</span>
    </div>
  </section>
</template>

<style scoped>
.dock-expanded { animation: ui-rise-in var(--duration-popover) var(--ease-spring) both; }
.chat-loading-skeleton { max-width: 360px; margin-top: var(--space-2); }
@keyframes chat-drop-in { from { opacity: 0; } }
.chat-drop-zone { position: absolute; z-index: var(--z-popover); inset: 0; display: grid; place-items: center; background: color-mix(in oklab, var(--background) 70%, transparent); animation: chat-drop-in var(--duration-fast) var(--ease-out) both; }
.chat-drop-zone::before { position: absolute; inset: var(--space-3); border: 1.5px dashed var(--primary); border-radius: var(--radius-xl); background: var(--primary-soft); content: ""; pointer-events: none; }
.chat-drop-label { position: relative; display: inline-flex; align-items: center; gap: var(--space-2); font-size: var(--text-md); font-weight: var(--weight-medium); pointer-events: none; animation: ui-rise-in var(--duration-fast) var(--ease-spring) both; }
.chat-drop-label svg { width: 18px; height: 18px; color: var(--primary); }
.session-running { gap: 6px; }
.session-running > .status-dot { border: 0; }
.session-stop { display: inline-grid; width: 16px; height: 16px; margin-right: -4px; padding: 0; place-items: center; border: 0; border-radius: var(--radius-pill); background: transparent; color: inherit; cursor: pointer; transition: background-color var(--duration-hover) ease, transform var(--duration-press) var(--ease-out); }
.session-stop:hover { background: color-mix(in oklab, currentColor 16%, transparent); }
.session-stop:active:not(:disabled) { transform: scale(.92); }
.session-stop:focus-visible { outline: none; box-shadow: var(--focus-ring); }
.session-stop:disabled { opacity: .5; cursor: default; }
.session-stop > svg { width: 8px; height: 8px; }
.session-tools { display: flex; flex: none; align-items: center; gap: var(--space-1); }
@media (prefers-reduced-motion: reduce) {
  .dock-expanded, .chat-drop-zone, .chat-drop-label { animation: none; }
  .session-stop { transition: none; }
  .session-stop:active:not(:disabled) { transform: none; }
}
</style>
