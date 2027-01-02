<script setup lang="ts">
import { computed, nextTick, onActivated, onBeforeUnmount, onDeactivated, onMounted, ref, useId, watch } from "vue"
import { useRoute, useRouter } from "vue-router"
import { useI18n } from "vue-i18n"
import { Archive, ArrowUp, Check, Code2, Copy, CornerDownLeft, CornerDownRight, Eraser, FileSearch, FileText, Folder, Gauge, History, Keyboard, LoaderCircle, Maximize2, Paperclip, Pin, Plus, Search, Sparkles, Square, SquareSlash, SquareTerminal, X } from "lucide-vue-next"
import type { ContextUsage, DraftAttachments, FileCandidate, ModelId, PermissionPreset, PermissionPolicy, UsageReport } from "../../../rpc/protocol"
import type { ShellMode } from "../../../rpc/shell"
import { linkMentions, unlinkMentions, type FileMention } from "../../../mentions"
import { parseTokenTarget } from "../../../budget"
import { cacheHitRatio, estimateTextTokens, formatShare, formatTokens, formatUsd } from "./usage-format"
import { copyText } from "../../../clipboard"
import { replyWords } from "../../../reply-words"
import { maskSecrets } from "../../../secret-mask"
import { extractCodeBlocks } from "../session-commands"
import { soloWindow } from "../../../desktop"
import { recentlyComposing, useDialogImeGuard } from "../../../components/dialog-ime"
import { useModelsStore } from "../../../stores/models"
import { useAppearanceStore } from "../../../stores/appearance"
import { useChatStore } from "../../../stores/chat"
import { useConnectionStore } from "../../../stores/connection"
import { useFilesStore } from "../../../stores/files"
import { useGitStore } from "../../../stores/git"
import { usePanesStore } from "../../../stores/panes"
import { usePreferencesStore } from "../../../stores/preferences"
import { useSessionsStore, workspaceName } from "../../../stores/sessions"
import { useTerminalsStore } from "../../../stores/terminals"
import { useToastStore } from "../../../stores/toast"
import { useUiStore } from "../../../stores/ui"
import { globalPromptHistory, normalizePlainPromptKey, normalizePromptKey, recordPromptHistory, togglePinnedPrompt } from "./prompt-history"
import { fuzzyMatch } from "../../../fuzzy-match"
import SessionUsageReport from "../../sidebar/SessionUsageReport.vue"
import { clampPopoverX } from "../../../components/popover-clamp"
import ComposerContextMenu, { type ContextActions } from "./ComposerContextMenu.vue"
import ComposerModeMenu, { CYCLE_MODES, type WorkMode } from "./ComposerModeMenu.vue"
import ComposerModelMenu from "./ComposerModelMenu.vue"
import WorkspaceFileDialog from "../../../components/WorkspaceFileDialog.vue"
import ImagePreviewDialog from "../../../components/ImagePreviewDialog.vue"
import RowActionMenu from "../../../components/RowActionMenu.vue"
import { FILE_ACCEPT, useComposerAttachments } from "./composer-attachments"
import { carriesFiles } from "./file-drop"
import { ARGUMENT_COMMANDS, COMMAND_ARGUMENTS, COMMAND_SKILLS, SETTINGS_COMMANDS, commandWords, fencedBlock, highlightParts, parseCommandArgument, promptCommand, readRecentCommands, rememberRecentCommand, skillMessage, useCommandMenu, type CommandArgOption, type CommandEntry, type MenuEntry } from "./composer-commands"
import { builtInStyles } from "../../settings/output-styles"
import type { BoostLevelSetting } from "../../../rpc/general-settings"
import { currentIntelligenceBoost, editIntelligenceBoost, hydrateIntelligenceBoost, supportsIntelligenceBoost } from "../../settings/intelligence-boost"
import { useSettingsText } from "../../../i18n/settings-general"
import { createComposerDraft, useComposerDrafts, type ComposerDraft, type StashedDraft } from "./composer-drafts"
import { useHistoryRecall } from "./composer-history"
import { estimateMentionTokens, mentionSpans, parseMentionQuery, stripMentionsFromText, useMentionPicker } from "./composer-mentions"
import { extractSymbols, type FileSymbol } from "../../panes/files/file-symbols"
import { quoteInto } from "./quote"
import { useOutputStyleCommand } from "./output-style-command"
import { shortcutContext, shortcutText, type ShortcutCommand } from "../../../app/shortcuts"
import { sessionChanges, workspacePath } from "../../panes/changes/session-changes"
import { reportCost } from "../../stats/stats"
import { formatPriceNumber } from "./model-meta"

/**
 * The Session commands the menu lists, each only when given. Errors are reported by the callee; one
 * that resolves `false` failed or refused its words, and they go back into the field.
 */
type CommandRun = Promise<boolean | void>
type SessionCommands = {
  compact?: (words?: string) => CommandRun
  usage?: () => CommandRun
  fork?: () => CommandRun
  /** Goes back to before an earlier message: its code, its conversation or both. */
  rewind?: () => void
  /** Receives the words after `/retry`, a model to retry the latest message with; empty keeps the model. */
  retry?: (words: string) => CommandRun
  /** Receives the words after `/goal`; empty shows the goal. */
  goal?: (words: string) => CommandRun
  /** Receives the words after `/loop`; empty shows the loop, `stop` ends it. */
  loop?: (words: string) => CommandRun
  /** Receives the words after `/effort`; empty lists the choices. */
  effort?: (words: string) => CommandRun
  /** Receives the words after `/tier`; empty shows the current tier and choices. */
  tier?: (words: string) => CommandRun
  /** Receives the words after `/rename`, the new title; empty asks for one. */
  rename?: (words: string) => CommandRun
  /** Receives the words after `/btw`, a question asked beside the work. */
  btw?: (words: string) => CommandRun
  status?: () => void
  /** Copies the last reply or a numbered code block from it (`/copy [block]`). */
  copy?: (words?: string) => CommandRun
  diff?: () => void
  /** Receives the words after `/export`, a file name; empty names the file after the Session. */
  export?: (words: string) => void
  tasks?: () => void
  workflow?: () => void
}

/**
 * The message composer: a growing text field, the model menu, the send button
 * and, while a run is in flight, a stop button beside it. Enter sends,
 * Shift+Enter breaks the line, Escape stops a run and, pressed twice at rest,
 * rewinds to an earlier message; Shift+Tab steps through the work modes and
 * ↑/↓ recall the line's earlier messages into an empty draft.
 * Where the Session runs shell commands, `!command` runs one for the agent to
 * see and `!!command` one only the operator sees. A suggested next message
 * shows in the empty field; Tab or → puts it in the draft without sending it.
 */
const props = withDefaults(defineProps<{
  running: boolean
  criticActive?: boolean
  stopping?: boolean
  /** True while an inline approval, question, or plan review prompt is open above the composer. */
  prompted?: boolean
  model: ModelId | undefined
  draftKey?: string
  /** False when this connection may not change the model; the menu then only names it. */
  modelSelectable: boolean
  /** Sends the text and the draft's attachments; resolves once the server accepted it. */
  send: (text: string, attachments: DraftAttachments) => Promise<void>
  /** Sends the text as a steer into the running turn instead of queueing it. */
  steer?: (text: string, attachments: DraftAttachments) => Promise<void>
  /** The Session whose usage report the status bar pill opens. */
  sessionId?: string
  /** The Session's lightweight usage summary for the status bar pill. */
  usageReport?: UsageReport
  /** False where a draft cannot carry attachments. */
  attachments?: boolean
  /** The Skills a `/` command can reference; the menu lists only built-in commands without it. */
  listSkills?: () => Promise<Array<{ name: string; description: string; argumentHint?: string }>>
  /** The latest context window reading, shown beside the model as a dial that opens what fills it. */
  contextUsage?: ContextUsage
  /** Plan mode of the line, when it can be switched here; the mode menu offers it beside the presets. */
  planMode?: { active: boolean; toggle: () => void | Promise<void> }
  /** True when the Session stores long pastes through `attachment.put`. */
  storesPastes?: boolean
  /** Finds the files an `@` mention offers for a query; absent where the Session serves no file search. */
  searchFiles?: (query: string) => Promise<FileCandidate[]>
  /** The Session policy and its independent controls; absent where permission methods are unavailable. */
  permission?: { policy: PermissionPolicy | undefined; select: (preset: PermissionPreset) => Promise<void> }
  stop?: () => Promise<void>
  selectModel: (model: ModelId) => Promise<void> | void
  reasoningEffort?: string
  selectEffort?: (effort: string | undefined) => Promise<string | void> | string | void
  /** The service tier in use; undefined is the model's default. */
  serviceTier?: string
  selectServiceTier?: (tier: string | undefined) => Promise<void> | void
  /** The narrower line panel: no model menu, less vertical chrome. */
  variant?: "main" | "panel"
  placeholder?: string
  createBranch?: (prompt: string) => Promise<void>
  openLines?: () => void
  /** What the context popover can do besides show the reading. */
  contextActions?: ContextActions
  /** Session commands the menu lists, each only when given. */
  sessionCommands?: SessionCommands
  /** The line's earlier messages, oldest first, as sent. */
  history?: readonly string[]
  /** Runs a shell mode command; `busy` while one of the Session's runs is running. */
  shell?: { run: (command: string, mode: ShellMode) => Promise<void>; busy: boolean }
  /** The message the Session suggests sending next; `accept` and `dismiss` hide it and report which. */
  suggestion?: { text: string; accept: () => void; dismiss: () => void }
  /** Withdraws the latest queued message back into the draft when ↑ is pressed in an empty composer. */
  pullQueued?: () => Promise<boolean>
}>(), { attachments: true })
const { t, locale } = useI18n()
const settingsText = useSettingsText()
const route = useRoute()
const router = useRouter()
const ui = useUiStore()
const connection = useConnectionStore()
const outputStyle = useOutputStyleCommand()
/** The context dial's popover, which `/context` opens. */
const contextMenu = ref<InstanceType<typeof ComposerContextMenu>>()

const models = useModelsStore()
const appearance = useAppearanceStore()
const chat = useChatStore()
const sessions = useSessionsStore()
const filesStore = useFilesStore()
const gitStore = useGitStore()
const panes = usePanesStore()
const toast = useToastStore()
const field = ref<HTMLTextAreaElement>()
const upload = ref<HTMLInputElement>()
const fileDialog = ref<InstanceType<typeof WorkspaceFileDialog>>()
const drafts = useComposerDrafts()
const dialogRoot = computed(() => props.sessionId === undefined ? "" : sessions.byId.get(props.sessionId)?.cwd ?? "")
const localDraft = createComposerDraft()
const draft = computed(() => props.draftKey === undefined ? localDraft : drafts.get(props.draftKey))
const modelMenu = ref<InstanceType<typeof ComposerModelMenu>>()
const modeMenu = ref<InstanceType<typeof ComposerModeMenu>>()
const menuId = useId()
const pasteDialogId = useId()
const text = computed({ get: () => draft.value.text, set: (value) => { draft.value.text = value } })
/** The draft as a shell command, when it starts with `!`. */
const shellCommand = computed(() => {
  if (props.shell === undefined || !text.value.startsWith("!")) return undefined
  const mode: ShellMode = text.value.startsWith("!!") ? "private" : "record"
  return { mode, command: text.value.slice(mode === "private" ? 2 : 1) }
})
// A token target the message sets (`+500k`, budget.ts): the App Server continues the reply until it is spent.
const tokenTarget = computed(() => shellCommand.value === undefined ? parseTokenTarget(text.value) : undefined)
const sending = computed({ get: () => draft.value.sending, set: (value) => { draft.value.sending = value } })
let controlEpoch = 0
const changingModel = ref(false)
const changingEffort = ref(false)
const changingServiceTier = ref(false)
const changingMode = ref(false)
/**
 * Auto, Accept edits and Plan, then Full access last, as Claude Code's bypass
 * mode. Ask and Read only stay presets (schedules and the CLI use them) but are
 * not offered here; a line already in one keeps showing it until another is chosen.
 */
const workModes = computed<WorkMode[]>(() => [
  ...(props.permission === undefined ? [] : ["auto", "workspace-write"] as const),
  ...(props.planMode === undefined ? [] : ["plan"] as const),
  ...(props.permission === undefined ? [] : ["full-access"] as const),
])
const workMode = computed<WorkMode | undefined>(() => props.planMode?.active ? "plan" : props.permission?.policy?.preset)
/** Shift+Tab steps through these, as the CLI cycles its permission modes; Full access is chosen in the menu, behind its confirmation. */
const cycleModes = computed<WorkMode[]>(() => workModes.value.filter((mode) => CYCLE_MODES.includes(mode)))
/** Read out once a mode changes by keyboard. */
const announcement = ref("")
const error = computed({ get: () => draft.value.error, set: (value) => { draft.value.error = value } })
const composing = ref(false)
const focused = ref(false)
const dismissed = ref(false)
const { images, pastes, files, empty: noAttachments, onPaste, onDrop, choose: chooseFiles, add: addFiles, removeImage, removePaste, updatePaste, removeFile } = useComposerAttachments(draft, { enabled: () => props.attachments, storesPastes: () => props.storesPastes === true })
const imagePreview = ref<InstanceType<typeof ImagePreviewDialog>>()
const previewId = ref<number>()
const previewImage = computed(() => images.value.find((image) => image.id === previewId.value))
watch(previewImage, (image) => { if (image === undefined) imagePreview.value?.close() })
const pasteDialog = ref<HTMLDialogElement>()
const pasteIme = useDialogImeGuard()
const previewPasteId = ref<number>()
const previewFileId = ref<number>()
const previewPaste = computed(() => pastes.value.find((paste) => paste.id === previewPasteId.value))
const previewFile = computed(() => files.value.find((file) => file.id === previewFileId.value))
const pasteMode = ref<"preview" | "edit">("preview")
const pasteDraft = ref("")
const pasteEditor = ref<HTMLTextAreaElement>()
const pasteCopied = ref(false)
let pasteCopiedTimer: ReturnType<typeof setTimeout> | undefined
function lineCount(value: string): number {
  let lines = 1
  for (let index = 0; index < value.length; index++) {
    if (value.charCodeAt(index) === 10) lines++
  }
  return lines
}

function segmentLineCount(value: string): number {
  return value === "" ? 0 : lineCount(value)
}

const draftTextChars = computed(() =>
  text.value.length
  + pastes.value.reduce((sum, paste) => sum + paste.text.length, 0)
  + files.value.reduce((sum, file) => sum + file.text.length, 0))
const draftTextLines = computed(() =>
  segmentLineCount(text.value)
  + pastes.value.reduce((sum, paste) => sum + segmentLineCount(paste.text), 0)
  + files.value.reduce((sum, file) => sum + segmentLineCount(file.text), 0))
const draftAttachmentCount = computed(() => images.value.length + pastes.value.length + files.value.length)
const draftTokens = computed(() => Math.ceil(
  estimateTextTokens(text.value)
  + pastes.value.reduce((sum, paste) => sum + estimateTextTokens(paste.text), 0)
  + files.value.reduce((sum, file) => sum + estimateTextTokens(file.text), 0)))
const modelPrice = computed(() => props.model === undefined ? undefined : models.priceOf(props.model))
const longContextThreshold = computed(() => props.model === undefined ? undefined : models.infoOf(props.model)?.longContextThreshold)
const draftCrossesLongContext = computed(() => {
  const threshold = longContextThreshold.value
  if (threshold === undefined || threshold <= 0) return false
  return (props.contextUsage?.estimatedInputTokens ?? 0) + draftTokens.value >= threshold
})
const draftCost = computed(() => {
  const price = modelPrice.value
  if (price === undefined || price.input <= 0 || draftTokens.value <= 0) return undefined
  if (draftTokens.value < 4000 && !draftCrossesLongContext.value) return undefined
  const cost = draftTokens.value * price.input / 1e6
  return Number.isFinite(cost) && cost > 0 ? cost : undefined
})
const draftCostLabel = computed(() => draftCost.value === undefined ? undefined : formatUsd(draftCost.value, locale.value))
const draftTokenHint = computed(() => t("composer.draftTokensHint", {
  chars: draftTextChars.value,
  lines: draftTextLines.value,
  attachments: draftAttachmentCount.value,
}))
const draftTokenHintText = computed(() => {
  const base = draftTokenHint.value
  const cost = draftCostLabel.value
  const price = modelPrice.value
  if (cost === undefined || price === undefined) return base
  return `${base}\n${t("composer.draftCostHint", { cost, price: `$${formatPriceNumber(price.input)}` })}`
})
const draftTokensText = computed(() => draftCostLabel.value === undefined
  ? t("composer.draftTokens", { tokens: formatTokens(draftTokens.value) })
  : t("composer.draftTokensCost", { tokens: formatTokens(draftTokens.value), cost: draftCostLabel.value }))
const draftTokenWarning = computed(() => {
  if (draftCrossesLongContext.value || attachedContextWarning.value !== undefined) return true
  const usage = props.contextUsage
  return usage !== undefined && usage.thresholdTokens > 0 && usage.estimatedInputTokens + draftTokens.value >= usage.thresholdTokens * 0.9
})

const compactingContext = ref(false)
const compactChipVisible = computed(() => {
  const usage = props.contextUsage
  return usage !== undefined
    && usage.thresholdTokens > 0
    && usage.estimatedInputTokens >= usage.thresholdTokens * 0.9
    && !props.running
    && props.contextActions?.compact !== undefined
})
async function compactContextNow(): Promise<void> {
  const run = props.contextActions?.compact
  if (run === undefined || compactingContext.value || props.running) return
  const epoch = controlEpoch
  compactingContext.value = true
  try {
    await run()
  } catch {
    // The action reports its own failure.
  } finally {
    if (epoch === controlEpoch) compactingContext.value = false
  }
}

const activeMentions = computed(() => {
  const seen = new Set<string>()
  return draft.value.mentions.filter((mention) => {
    const key = `${mention.label}\0${mention.path}`
    if (seen.has(key) || mentionSpans(text.value, mention.label).length === 0) return false
    seen.add(key)
    return true
  })
})
const activeMentionChips = computed(() => {
  const opened = props.sessionId === undefined ? [] : (filesStore?.bySession?.[props.sessionId] ?? [])
  return activeMentions.value.map((mention) => {
    const target = mentionTarget(mention)
    const match = opened.find((file) => file.path === target.path)
    const cachedText = match?.draft ?? (match?.view?.kind === "text" ? match.view.text : undefined)
    const est = estimateMentionTokens(mention, cachedText, estimateTextTokens)
    const tokens = est?.tokens ?? 0
    const tooltip = tokens > 0
      ? `${mention.path} · ~${formatTokens(tokens)}`
      : mention.path
    return { mention, tokens, ranged: est?.ranged ?? false, tooltip }
  })
})
const attachedContextTokens = computed(() => Math.ceil(
  pastes.value.reduce((sum, paste) => sum + estimateTextTokens(paste.text), 0)
  + files.value.reduce((sum, file) => sum + estimateTextTokens(file.text), 0)
  + activeMentionChips.value.reduce((sum, item) => sum + item.tokens, 0),
))
const attachedContextWarning = computed<{ tokens: string; percent: number } | undefined>(() => {
  const usage = props.contextUsage
  if (usage === undefined) return undefined
  const limit = usage.thresholdTokens > 0 ? usage.thresholdTokens : usage.contextWindow
  if (limit <= 0) return undefined
  const remaining = Math.max(0, limit - usage.estimatedInputTokens)
  const attached = attachedContextTokens.value
  if (remaining <= 0 || attached < Math.max(2_000, remaining * 0.15)) return undefined
  return {
    tokens: formatTokens(attached),
    percent: Math.min(999, Math.round((attached / remaining) * 100)),
  }
})
const attachmentTotal = computed(() => draftAttachmentCount.value + activeMentions.value.length)
const canClearDraft = computed(() => draftTextLines.value > 1 || draftTextChars.value >= 120)
function mentionTarget(mention: FileMention): { path: string; range?: { start: number; end: number } } {
  const parsed = parseMentionQuery(mention.label.replace(/^@/, ""))
  let range = parsed.range
  if (range === undefined) {
    const match = /#L(\d+)(?:-L?(\d+))?$/i.exec(mention.path)
    if (match !== null) {
      const start = Number(match[1])
      const end = match[2] === undefined ? start : Number(match[2])
      if (Number.isSafeInteger(start) && start > 0 && Number.isSafeInteger(end) && end > 0) {
        range = { start: Math.min(start, end), end: Math.max(start, end) }
      }
    }
  }
  return { path: mention.path.replace(/#L\d+(?:-L?\d+)?$/i, ""), ...(range === undefined ? {} : { range }) }
}
async function openMention(mention: FileMention): Promise<void> {
  const sessionId = props.sessionId
  if (sessionId === undefined) return
  const target = mentionTarget(mention)
  try {
    const range = target.range === undefined
      ? undefined
      : target.range.end > target.range.start ? { line: target.range.start, endLine: target.range.end } : { line: target.range.start }
    const opened = await filesStore.open(sessionId, target.path, range)
    if (!composerActive || props.sessionId !== sessionId) return
    if (!opened) {
      toast.push({ tone: "danger", title: t("terminal.fileNotInWorkspace"), description: target.path })
      return
    }
    panes.show(sessionId, "files")
  } catch (cause) {
    if (!composerActive || props.sessionId !== sessionId) return
    toast.push({ tone: "danger", title: t("chat.openFailed"), description: cause instanceof Error ? cause.message : String(cause) })
  }
}
function removeMention(mention: FileMention): void {
  const target = draft.value
  const spans = mentionSpans(target.text, mention.label)
  if (spans.length > 0) {
    let next = ""
    let cursor = 0
    for (const span of spans) {
      next += target.text.slice(cursor, span.start)
      cursor = span.end
      if (target.text[cursor] === " ") cursor++
    }
    next += target.text.slice(cursor)
    target.text = next.replace(/[ \t]+$/, "")
    forgetRecall()
    void nextTick(() => {
      resize()
      field.value?.focus()
    })
  }
  target.mentions = target.mentions.filter((item) => !(item.label === mention.label && item.path === mention.path))
}
const pasteBodyText = computed(() => {
  const paste = previewPaste.value
  if (paste !== undefined) return pasteMode.value === "edit" ? pasteDraft.value : paste.text
  return previewFile.value?.text
})
const previewPasteMeta = computed(() => {
  const value = pasteBodyText.value
  if (value === undefined) return undefined
  return { lines: lineCount(value), chars: value.length, tokens: Math.ceil(estimateTextTokens(value)) }
})
const previewLineCount = computed(() => pasteBodyText.value === undefined ? 0 : lineCount(pasteBodyText.value))
watch(pastes, (list) => {
  if (previewPasteId.value !== undefined && !list.some((paste) => paste.id === previewPasteId.value)) closePaste()
})
watch(files, (list) => {
  if (previewFileId.value !== undefined && !list.some((file) => file.id === previewFileId.value)) closePaste()
})

const CHIP_HEAVY_TOKENS = 4_000
const CHIP_HEAVY_LINES = 100
const chipCostFormat = computed(() => new Intl.NumberFormat(locale.value, {
  style: "currency", currency: "USD", currencyDisplay: "narrowSymbol", minimumFractionDigits: 2, maximumFractionDigits: 4,
}))
const attachmentTokens = computed(() =>
  pastes.value.reduce((sum, paste) => sum + Math.ceil(estimateTextTokens(paste.text)), 0)
  + files.value.reduce((sum, file) => sum + Math.ceil(estimateTextTokens(file.text)), 0))
type AttachmentEstimate = { tokens: number; warning: boolean; costLabel?: string }
function chipEstimate(text: string): AttachmentEstimate {
  const tokens = Math.ceil(estimateTextTokens(text))
  if (tokens <= 0) return { tokens: 0, warning: false }
  const threshold = longContextThreshold.value
  const crosses = threshold !== undefined && threshold > 0
    && (props.contextUsage?.estimatedInputTokens ?? 0) + Math.max(tokens, attachmentTokens.value) >= threshold
  const warning = tokens >= CHIP_HEAVY_TOKENS || lineCount(text) > CHIP_HEAVY_LINES || crosses
  const price = modelPrice.value
  const input = price === undefined ? undefined : props.serviceTier === "flex" ? price.input * 0.5 : price.input
  const cost = warning && input !== undefined && input > 0 ? tokens * input / 1e6 : undefined
  return { tokens, warning, ...(cost === undefined || cost <= 0 ? {} : { costLabel: `≈${chipCostFormat.value.format(cost)}` }) }
}
const pasteChips = computed(() => pastes.value.map((paste) => ({ paste, ...chipEstimate(paste.text) })))
const fileChips = computed(() => files.value.map((file) => ({ file, ...chipEstimate(file.text) })))

function showImage(id: number): void {
  previewId.value = id
  const index = images.value.findIndex((candidate) => candidate.id === id)
  const image = index >= 0 ? images.value[index] : undefined
  if (image !== undefined) imagePreview.value?.open(image.url, { items: images.value.map((candidate) => candidate.url), index })
}

function showPaste(id: number): void {
  previewPasteId.value = id
  previewFileId.value = undefined
  pasteMode.value = "preview"
  pasteDraft.value = pastes.value.find((paste) => paste.id === id)?.text ?? ""
  pasteCopied.value = false
  clearTimeout(pasteCopiedTimer)
  pasteIme.composing.value = false
  const dialog = pasteDialog.value
  if (dialog !== undefined && dialog.open !== true) dialog.showModal()
}

function showFile(id: number): void {
  previewFileId.value = id
  previewPasteId.value = undefined
  pasteMode.value = "preview"
  pasteDraft.value = ""
  pasteCopied.value = false
  clearTimeout(pasteCopiedTimer)
  pasteIme.composing.value = false
  const dialog = pasteDialog.value
  if (dialog !== undefined && dialog.open !== true) dialog.showModal()
}

const expandDialog = ref<HTMLDialogElement>()
const expandField = ref<HTMLTextAreaElement>()
const expandDialogId = useId()
const expandIme = useDialogImeGuard()
const expandMono = ref(false)
const draftLineCount = computed(() => text.value === "" ? 0 : text.value.split("\n").length)
const showExpandButton = computed(() => draftLineCount.value >= 4 || text.value.length >= 240)

function openExpandedEditor(): void {
  const dialog = expandDialog.value
  if (dialog === undefined) return
  expandIme.composing.value = false
  const start = field.value?.selectionStart ?? text.value.length
  const end = field.value?.selectionEnd ?? text.value.length
  if (dialog.open !== true) dialog.showModal()
  void nextTick(() => {
    const editor = expandField.value
    if (editor === undefined) return
    editor.focus()
    editor.setSelectionRange(start, end)
  })
}

function closeExpandedEditor(restoreFocus = true): void {
  const dialog = expandDialog.value
  const start = expandField.value?.selectionStart ?? text.value.length
  const end = expandField.value?.selectionEnd ?? text.value.length
  expandIme.composing.value = false
  if (dialog?.open === true) dialog.close()
  if (restoreFocus && composerActive) {
    void nextTick(() => {
      resize()
      const element = field.value
      if (element === undefined) return
      element.focus()
      element.setSelectionRange(start, end)
    })
  }
}

function onExpandBackdrop(event: MouseEvent): void {
  const element = expandDialog.value
  if (element === undefined || event.target !== element) return
  const box = element.getBoundingClientRect()
  if (event.clientX < box.left || event.clientX > box.right || event.clientY < box.top || event.clientY > box.bottom) closeExpandedEditor()
}

function onExpandKeydown(event: KeyboardEvent): void {
  if (expandIme.active(event)) return
  if (event.key === "Enter" && (mac ? event.metaKey : event.ctrlKey) && !event.altKey && !event.shiftKey) {
    event.preventDefault()
    if (!canSend.value) return
    closeExpandedEditor(false)
    void submit()
  }
}

async function enterShellMode(): Promise<void> {
  if (props.shell === undefined) return
  if (!text.value.startsWith("!")) {
    text.value = text.value === "" ? "! " : `! ${text.value}`
  }
  await nextTick()
  resize()
  const element = field.value
  if (element !== undefined) {
    element.focus()
    element.setSelectionRange(text.value.length, text.value.length)
  }
}

async function setShellMode(mode: ShellMode): Promise<void> {
  if (shellCommand.value === undefined) return
  const currentPrefix = text.value.startsWith("!!") ? "!!" : "!"
  const nextPrefix = mode === "private" ? "!!" : "!"
  if (currentPrefix === nextPrefix) return
  const rest = text.value.slice(currentPrefix.length)
  // Avoid turning `!!!cmd` into `!!cmd` (still private) when switching to record mode.
  const effectivePrefix = mode === "record" && rest.startsWith("!") ? "! " : nextPrefix
  const delta = effectivePrefix.length - currentPrefix.length
  const start = Math.max(effectivePrefix.length, (field.value?.selectionStart ?? text.value.length) + delta)
  const end = Math.max(effectivePrefix.length, (field.value?.selectionEnd ?? text.value.length) + delta)
  text.value = `${effectivePrefix}${rest}`
  await nextTick()
  resize()
  const element = field.value
  if (element !== undefined) {
    element.focus()
    element.setSelectionRange(start, end)
  }
}

async function exitShellMode(): Promise<void> {
  if (shellCommand.value === undefined) return
  text.value = text.value.replace(/^!+[ \t]?/, "")
  await nextTick()
  resize()
  const element = field.value
  if (element !== undefined) {
    element.focus()
    element.setSelectionRange(text.value.length, text.value.length)
  }
}

function closePaste(): void {
  if (pasteDialog.value?.open === true) pasteDialog.value.close()
  previewPasteId.value = undefined
  previewFileId.value = undefined
  pasteMode.value = "preview"
  pasteDraft.value = ""
  pasteCopied.value = false
  clearTimeout(pasteCopiedTimer)
}

function onPasteBackdrop(event: MouseEvent): void {
  const element = pasteDialog.value
  if (element === undefined || event.target !== element) return
  const box = element.getBoundingClientRect()
  if (event.clientX < box.left || event.clientX > box.right || event.clientY < box.top || event.clientY > box.bottom) closePaste()
}

function pasteClosed(): void {
  previewPasteId.value = undefined
  previewFileId.value = undefined
  pasteMode.value = "preview"
  pasteDraft.value = ""
  pasteCopied.value = false
  clearTimeout(pasteCopiedTimer)
}

function setPasteMode(mode: "preview" | "edit"): void {
  if (previewPaste.value === undefined) return
  if (mode === "edit") {
    pasteDraft.value = previewPaste.value.text
    pasteMode.value = "edit"
    void nextTick(() => pasteEditor.value?.focus())
    return
  }
  pasteMode.value = "preview"
}

function savePasteEdit(paste: { id: number; text: string }): void {
  if (pasteDraft.value.trim() === "") return
  updatePaste(paste.id, pasteDraft.value)
  closePaste()
}

/** Trims the previewed paste or text file down to its last lines, keeping the rest of the draft as it is. */
function keepLastPreviewLines(count = 80): void {
  const value = pasteBodyText.value
  if (value === undefined) return
  const lines = value.replace(/\r\n?/g, "\n").split("\n")
  if (lines.length <= count) return
  const kept = lines.slice(-count).join("\n")
  const paste = previewPaste.value
  if (paste !== undefined) {
    updatePaste(paste.id, kept)
    return
  }
  const file = previewFile.value
  if (file !== undefined) files.value = files.value.map((item) => item.id === file.id ? { ...item, text: kept } : item)
}

async function copyPasteText(): Promise<void> {
  const value = pasteBodyText.value
  if (value === undefined || value === "") return
  try {
    await copyText(value)
    pasteCopied.value = true
    clearTimeout(pasteCopiedTimer)
    pasteCopiedTimer = setTimeout(() => { pasteCopied.value = false }, 1500)
  } catch (cause) {
    toast.push({ tone: "danger", title: t("chat.copyFailed"), description: cause instanceof Error ? cause.message : String(cause) })
  }
}

function deletePaste(paste: { id: number; text: string }): void {
  removePaste(paste.id)
  closePaste()
}

async function expandPaste(paste: { id: number; text: string }): Promise<void> {
  const current = text.value
  text.value = current === "" ? paste.text : `${current}${current.endsWith("\n") ? "" : "\n"}${paste.text}`
  closePaste()
  removePaste(paste.id)
  forgetRecall()
  await nextTick()
  resize()
  const element = field.value
  element?.focus()
  element?.setSelectionRange(text.value.length, text.value.length)
}
const changedPathSet = computed(() => {
  const sessionId = props.sessionId
  if (sessionId === undefined) return new Set<string>()
  const cwd = sessions.byId.get(sessionId)?.cwd
  if (cwd === undefined) return new Set<string>()
  const set = new Set<string>()
  const changed = gitStore?.changesFor?.(cwd)
  if (changed !== undefined) for (const path of Object.keys(changed)) set.add(path.replace(/^\.\//, ""))
  const view = chat.views[sessionId]
  if (view !== undefined) for (const file of sessionChanges(view.structuralRows ?? view.rows, cwd)) set.add(workspacePath(file.path, cwd).replace(/^\.\//, ""))
  return set
})

const SMART_CONTEXT_PREFIX = "smart://"
const SMART_CONTEXT_MAX_CHARS = 6000
type SmartContextId = "diff" | "staged" | "terminal" | "errors"
const SMART_CONTEXT_ITEMS: readonly { id: SmartContextId; descKey: string }[] = [
  { id: "diff", descKey: "composer.smartContext.diffDesc" },
  { id: "staged", descKey: "composer.smartContext.stagedDesc" },
  { id: "terminal", descKey: "composer.smartContext.terminalDesc" },
  { id: "errors", descKey: "composer.smartContext.errorsDesc" },
]
const preferences = usePreferencesStore()
const terminalsStore = useTerminalsStore()

function isSmartCandidate(candidate: FileCandidate): boolean {
  return candidate.absolutePath.startsWith(SMART_CONTEXT_PREFIX)
}

function smartContextDescription(candidate: FileCandidate): string | undefined {
  if (!isSmartCandidate(candidate)) return undefined
  const id = candidate.absolutePath.slice(SMART_CONTEXT_PREFIX.length) as SmartContextId
  const found = SMART_CONTEXT_ITEMS.find((item) => item.id === id)
  return found === undefined ? undefined : t(found.descKey)
}

function clipSmartContext(text: string): string {
  if (text.length <= SMART_CONTEXT_MAX_CHARS) return text
  return `${text.slice(0, SMART_CONTEXT_MAX_CHARS).trimEnd()}\n… (truncated)`
}

let smartContextSeq = 0
let composerActive = true
function isSmartContextCurrent(seq: number, key: string | undefined): boolean {
  return composerActive && seq === smartContextSeq && props.draftKey === key
}

async function resolveSmartContext(id: SmartContextId, isCurrent: () => boolean): Promise<string | undefined> {
  const sessionId = props.sessionId
  const cwd = sessionId === undefined ? undefined : sessions.byId.get(sessionId)?.cwd
  if (id === "diff" || id === "staged") {
    if (cwd === undefined || !gitStore?.changesAvailable) {
      if (isCurrent()) toast.push({ tone: "info", title: t(id === "staged" ? "composer.smartContext.emptyStaged" : "composer.smartContext.emptyDiff") })
      return undefined
    }
    const changes = await gitStore.changes(cwd)
    if (!isCurrent()) return undefined
    const files = id === "staged" ? changes.staged : [...changes.unstaged, ...changes.untracked]
    if (files.length === 0) {
      if (isCurrent()) toast.push({ tone: "info", title: t(id === "staged" ? "composer.smartContext.emptyStaged" : "composer.smartContext.emptyDiff") })
      return undefined
    }
    const header = files.map((file) => `${file.status} ${file.path}`).join("\n")
    const diffTargets = (id === "staged" ? changes.staged : changes.unstaged).filter((file) => !file.binary).slice(0, 4)
    const diffs = await Promise.all(diffTargets.map((file) => gitStore.diff(cwd, file.path, id === "staged").catch(() => undefined)))
    if (!isCurrent()) return undefined
    const chunks = diffs
      .filter((entry): entry is NonNullable<typeof entry> => entry !== undefined && entry.diff.trim() !== "")
      .map((entry) => `# ${entry.path}\n${entry.diff.trim()}`)
    const body = chunks.length > 0 ? `${header}\n\n${chunks.join("\n\n")}` : header
    return `${fencedBlock(clipSmartContext(body), "diff")}\n`
  }
  if (id === "terminal") {
    if (sessionId === undefined || terminalsStore === undefined) {
      if (isCurrent()) toast.push({ tone: "info", title: t("composer.smartContext.emptyTerminal") })
      return undefined
    }
    const activeId = terminalsStore.active?.[sessionId]
    const list = terminalsStore.bySession?.[sessionId] ?? []
    const ordered = [
      ...(activeId === undefined ? [] : [activeId]),
      ...list.map((terminal) => terminal.terminalId).filter((terminalId) => terminalId !== activeId),
    ]
    let output = ""
    for (const terminalId of ordered) {
      const text = terminalsStore.recentTextOf(terminalId, 40)
      if (text !== "") { output = text; break }
    }
    if (output === "") {
      if (isCurrent()) toast.push({ tone: "info", title: t("composer.smartContext.emptyTerminal") })
      return undefined
    }
    return `${fencedBlock(clipSmartContext(output), "text")}\n`
  }
  const view = sessionId === undefined ? undefined : chat.views[sessionId]
  const rows = view?.structuralRows ?? view?.rows ?? []
  const errors: string[] = []
  for (let index = rows.length - 1; index >= 0 && errors.length < 6; index--) {
    const row = rows[index]!
    if (row.kind === "error") {
      errors.push(`[error] ${row.text.trim()}`)
    } else if (row.kind === "tool" && row.result?.isError === true) {
      const body = row.result.text.trim()
      errors.push(`[${row.name}] ${body === "" ? "Tool failed" : body.slice(0, 800)}`)
    }
  }
  if (errors.length === 0) {
    if (isCurrent()) toast.push({ tone: "info", title: t("composer.smartContext.emptyErrors") })
    return undefined
  }
  return `${fencedBlock(clipSmartContext(errors.reverse().join("\n\n")), "text")}\n`
}

function acceptSmartContext(candidate: FileCandidate, replace: (inserted: string) => void): boolean {
  if (!isSmartCandidate(candidate)) return false
  const id = candidate.absolutePath.slice(SMART_CONTEXT_PREFIX.length) as SmartContextId
  const seq = ++smartContextSeq
  const key = props.draftKey
  const isCurrent = () => isSmartContextCurrent(seq, key)
  replace("")
  void resolveSmartContext(id, isCurrent).then((snippet) => {
    if (snippet === undefined || !isCurrent()) return
    void insert(snippet)
  }).catch((cause: unknown) => {
    if (!isCurrent()) return
    toast.push({
      tone: "danger",
      title: t("composer.smartContext.failed", { name: `@${id}` }),
      description: cause instanceof Error ? cause.message : String(cause),
    })
  })
  return true
}

/** Open and changed files already loaded come first in the `@` picker, with no extra request. */
function mentionMark(candidate: FileCandidate): { rank: number; badge?: "open" | "changed" | "context" } | undefined {
  if (isSmartCandidate(candidate)) {
    return { rank: mentionQueryPath.value.trim() !== "" ? -1 : 3, badge: "context" }
  }
  const sessionId = props.sessionId
  if (sessionId === undefined) return undefined
  const active = filesStore?.active?.[sessionId]
  if (active !== undefined && active === candidate.absolutePath) return { rank: 0, badge: "open" }
  const open = filesStore?.bySession?.[sessionId] ?? []
  if (open.some((file) => file.path === candidate.absolutePath)) return { rank: 1, badge: "open" }
  const cwd = sessions.byId.get(sessionId)?.cwd
  if (cwd !== undefined && changedPathSet.value.has(candidate.relativePath.replace(/^\.\//, ""))) return { rank: 2, badge: "changed" }
  return undefined
}

/** The open tabs, the Session's changes and Git's cached changes, offered before the workspace search answers. */
function localMentionCandidates(query: string): FileCandidate[] {
  const sessionId = props.sessionId
  if (sessionId === undefined) return []
  const cwd = sessions.byId.get(sessionId)?.cwd
  const entries = new Map<string, FileCandidate>()
  const add = (candidate: FileCandidate): void => {
    if (candidate.absolutePath === "" || entries.has(candidate.absolutePath)) return
    entries.set(candidate.absolutePath, candidate)
  }
  const trimmed = query.trim().toLowerCase()
  const inGit = cwd !== undefined && gitStore?.places?.[cwd]?.root !== undefined
  const hasTerminal = (terminalsStore?.bySession?.[sessionId] ?? []).some((terminal) => terminalsStore?.recentTextOf?.(terminal.terminalId, 1) !== "")
  const view = chat.views[sessionId]
  const hasErrors = (view?.structuralRows ?? view?.rows ?? []).some((row) => row.kind === "error" || (row.kind === "tool" && row.result?.isError === true))
  for (const smart of SMART_CONTEXT_ITEMS) {
    const relevant = (smart.id === "diff" || smart.id === "staged") ? inGit
      : smart.id === "terminal" ? hasTerminal
        : hasErrors
    const matched = trimmed === "" ? relevant : fuzzyMatch(trimmed, smart.id) !== null
    if (matched) add({ relativePath: smart.id, absolutePath: `${SMART_CONTEXT_PREFIX}${smart.id}`, dir: false })
  }
  for (const file of filesStore?.bySession?.[sessionId] ?? []) {
    const relative = (file.view?.relativePath ?? (cwd === undefined ? file.path : workspacePath(file.path, cwd))).replace(/^\.\//, "")
    add({ relativePath: relative, absolutePath: file.path, dir: false })
  }
  if (cwd !== undefined) {
    const root = cwd.replace(/\/+$/, "")
    const changed = gitStore?.changesFor?.(cwd)
    if (changed !== undefined) {
      for (const path of Object.keys(changed)) {
        const relative = path.replace(/^\.\//, "")
        add({ relativePath: relative, absolutePath: root === "" ? relative : `${root}/${relative}`, dir: false })
      }
    }
    if (view !== undefined) {
      for (const file of sessionChanges(view.structuralRows ?? view.rows, cwd)) {
        const relative = workspacePath(file.path, cwd).replace(/^\.\//, "")
        const absolute = file.path.startsWith("/") ? file.path : root === "" ? relative : `${root}/${relative}`
        add({ relativePath: relative, absolutePath: absolute, dir: false })
      }
    }
  }
  const needle = query.trim().toLowerCase()
  const matched = needle === "" ? [...entries.values()] : [...entries.values()].filter((candidate) => {
    const path = candidate.relativePath.toLowerCase()
    if (path.includes(needle)) return true
    let at = 0
    for (const char of needle) {
      at = path.indexOf(char, at)
      if (at === -1) return false
      at++
    }
    return true
  })
  return matched
    .map((candidate, index) => ({ candidate, index, rank: mentionMark(candidate)?.rank ?? Number.MAX_SAFE_INTEGER }))
    .sort((left, right) => left.rank - right.rank || left.index - right.index)
    .map((entry) => entry.candidate)
    .slice(0, 40)
}

const mentionSymbolCache = new Map<string, { absolutePath: string; relativePath: string; symbols: FileSymbol[]; lineCount: number }>()

async function readMentionSymbols(pathQuery: string): Promise<{ absolutePath: string; relativePath: string; symbols: FileSymbol[]; lineCount: number } | undefined> {
  const sessionId = props.sessionId
  if (sessionId === undefined) return undefined
  const normalized = pathQuery.trim().replace(/^\.\//, "")
  if (normalized === "") return undefined
  const cacheKey = `${sessionId}\0${normalized}`
  const cached = mentionSymbolCache.get(cacheKey)
  if (cached !== undefined) return cached
  let targetCandidate: FileCandidate | undefined = localMentionCandidates(normalized).find((c) => !c.dir && !c.absolutePath.startsWith(SMART_CONTEXT_PREFIX) && (c.relativePath === normalized || c.relativePath.endsWith(`/${normalized}`)))
  if (targetCandidate === undefined && props.searchFiles !== undefined) {
    const found = await props.searchFiles(normalized).catch(() => [])
    targetCandidate = found.find((c) => !c.dir && c.relativePath === normalized) ?? found.find((c) => !c.dir)
  }
  if (targetCandidate === undefined) return undefined
  const openCached = filesStore?.bySession?.[sessionId]?.find((f) => f.path === targetCandidate!.absolutePath)?.view
  const text = openCached?.kind === "text"
    ? openCached.text
    : await chat.readFile(sessionId, targetCandidate.absolutePath).then((view) => view.kind === "text" ? view.text : undefined, () => undefined)
  if (text === undefined || text === "") return undefined
  const symbols = extractSymbols(text, targetCandidate.relativePath)
  const lineCount = Math.max(1, text.split(/\r\n|\r|\n/).length)
  const resolved = { absolutePath: targetCandidate.absolutePath, relativePath: targetCandidate.relativePath, symbols, lineCount }
  if (mentionSymbolCache.size >= 24) mentionSymbolCache.delete(mentionSymbolCache.keys().next().value!)
  mentionSymbolCache.set(cacheKey, resolved)
  return resolved
}

const { candidates, active: candidateActive, open: mentionOpen, shown: mentionShown, searching: mentionSearching, parsedQuery: mentionParsed, parsedSymbolQuery: mentionSymbolParsed, update: updateMention, accept: acceptCandidate, insert: insertFile, move: moveCandidate, dismiss: dismissMention, reset: resetMention } = useMentionPicker({ field, draft, focused, search: () => shellCommand.value === undefined ? props.searchFiles : undefined, resize, local: localMentionCandidates, mark: mentionMark, onAcceptSpecial: acceptSmartContext, readSymbols: readMentionSymbols })
const mentionQueryPath = computed(() => mentionSymbolParsed.value?.symbolQuery ?? mentionParsed.value?.path ?? "")
const mentionRange = computed(() => mentionParsed.value?.range)
const mentionRangeLabel = computed(() => {
  const range = mentionRange.value
  if (range === undefined) return ""
  return range.end > range.start ? `L${range.start}–L${range.end}` : `L${range.start}`
})
const { recall, forget: forgetRecall } = useHistoryRecall({ field, draft, history: () => props.history ?? [], resize })
const mentionMenuId = useId()
const historyMenuId = useId()
const historySearchOpen = ref(false)
const historyScope = ref<"session" | "all">("session")
const historyPinnedOnly = ref(false)
const historySearchQuery = ref("")
const historySearchIndex = ref(0)
const historySearchInput = ref<HTMLInputElement>()
const historySearchPopover = ref<HTMLElement>()
const historyComposing = ref(false)
let savedHistoryDraft: { text: string; mentions: FileMention[]; start: number; end: number } | undefined

type HistoryEntry = { key: string; raw: string; text: string; mentions: FileMention[]; lines: number; order: number; workspace?: string; pinned?: boolean }
const pinnedPromptSet = computed(() => {
  const keys = new Set<string>()
  for (const item of globalPromptHistory.value) {
    if (item.pinned !== true) continue
    const exact = normalizePromptKey(item.text)
    if (exact !== "") keys.add(exact)
    const plain = normalizePlainPromptKey(item.text)
    if (plain !== "") keys.add(plain)
  }
  return keys
})
const hasPinnedPrompts = computed(() => pinnedPromptSet.value.size > 0)
watch(hasPinnedPrompts, (has) => { if (!has) historyPinnedOnly.value = false })
const sessionHistoryEntries = computed<HistoryEntry[]>(() => {
  const rawList = props.history ?? []
  const seen = new Set<string>()
  const entries: HistoryEntry[] = []
  for (let index = rawList.length - 1; index >= 0; index--) {
    const raw = rawList[index]!
    const unlinked = unlinkMentions(raw)
    const normalized = unlinked.text.trim()
    if (normalized === "" || seen.has(normalized)) continue
    seen.add(normalized)
    entries.push({
      key: `s:${index}:${normalized.slice(0, 32)}`,
      raw,
      text: unlinked.text,
      mentions: unlinked.mentions,
      lines: lineCount(unlinked.text),
      order: entries.length + 1,
    })
  }
  return entries
})
const globalHistoryEntries = computed<HistoryEntry[]>(() => {
  const seen = new Map<string, number>()
  const entries: HistoryEntry[] = []
  for (let index = 0; index < globalPromptHistory.value.length; index++) {
    const item = globalPromptHistory.value[index]!
    const unlinked = unlinkMentions(item.text)
    const normalized = unlinked.text.trim()
    if (normalized === "") continue
    const existingIndex = seen.get(normalized)
    if (existingIndex !== undefined) {
      if (item.pinned === true) entries[existingIndex]!.pinned = true
      continue
    }
    seen.set(normalized, entries.length)
    entries.push({
      key: `g:${index}:${item.at}:${normalized.slice(0, 32)}`,
      raw: item.text,
      text: unlinked.text,
      mentions: unlinked.mentions,
      lines: lineCount(unlinked.text),
      order: entries.length + 1,
      ...(item.workspace ? { workspace: item.workspace } : {}),
      ...(item.pinned === true ? { pinned: true } : {}),
    })
  }
  return entries
})
const hasAnyHistory = computed(() => sessionHistoryEntries.value.length > 0 || globalHistoryEntries.value.length > 0)
const dedupedHistory = computed<HistoryEntry[]>(() => historyScope.value === "all" ? globalHistoryEntries.value : sessionHistoryEntries.value)
const historyTerms = computed(() => historySearchQuery.value.trim().toLocaleLowerCase().split(/\s+/).filter(Boolean))
const historyHighlightPattern = computed<RegExp | null>(() => {
  const terms = historyTerms.value
  if (terms.length === 0) return null
  const escaped = [...new Set(terms)].sort((a, b) => b.length - a.length).map((term) => term.replace(/[.*+?^${}()|[\]\\]/g, "\\$&"))
  return new RegExp(`(${escaped.join("|")})`, "gi")
})
const filteredHistory = computed(() => {
  const terms = historyTerms.value
  const pinned = pinnedPromptSet.value
  const base = dedupedHistory.value.map((entry) => ({
    ...entry,
    pinned: entry.pinned === true
      || pinned.has(normalizePromptKey(entry.raw))
      || pinned.has(normalizePlainPromptKey(entry.text)),
  }))
  const scoped = historyPinnedOnly.value ? base.filter((entry) => entry.pinned) : base
  const matched = terms.length === 0
    ? scoped
    : scoped.filter((entry) => {
        const lower = `${entry.text} ${entry.workspace ?? ""}`.toLocaleLowerCase()
        return terms.every((term) => lower.includes(term))
      })
  return [...matched].sort((left, right) => Number(right.pinned) - Number(left.pinned))
})
watch([historySearchQuery, historyScope, historyPinnedOnly], () => { historySearchIndex.value = 0 })
watch(() => filteredHistory.value.length, (len) => {
  if (historySearchIndex.value >= len) historySearchIndex.value = Math.max(0, len - 1)
})

function toggleHistoryPin(entry: HistoryEntry): void {
  const sentCwd = props.sessionId === undefined ? undefined : sessions.byId.get(props.sessionId)?.cwd
  togglePinnedPrompt(entry.raw, {
    ...(props.sessionId ? { sessionId: props.sessionId } : {}),
    ...(sentCwd ? { workspace: workspaceName(sentCwd) } : {}),
  })
}
watch([historySearchIndex, historySearchOpen], () => {
  if (!historySearchOpen.value) return
  void nextTick(() => {
    if (typeof document === "undefined" || typeof document.getElementById !== "function") return
    document.getElementById(`${historyMenuId}-${historySearchIndex.value}`)?.scrollIntoView?.({ block: "nearest" })
  })
})

function historyHighlightParts(value: string): Array<{ text: string; hit: boolean }> {
  const pattern = historyHighlightPattern.value
  if (pattern === null) return [{ text: value, hit: false }]
  const parts: Array<{ text: string; hit: boolean }> = []
  let last = 0
  for (const match of value.matchAll(pattern)) {
    const index = match.index ?? 0
    if (index > last) parts.push({ text: value.slice(last, index), hit: false })
    parts.push({ text: match[0], hit: true })
    last = index + match[0].length
  }
  if (last < value.length) parts.push({ text: value.slice(last), hit: false })
  return parts.length === 0 ? [{ text: value, hit: false }] : parts
}

function openHistorySearch(): void {
  if (!hasAnyHistory.value) return
  historyScope.value = sessionHistoryEntries.value.length > 0 ? "session" : "all"
  const element = field.value
  savedHistoryDraft = {
    text: draft.value.text,
    mentions: [...draft.value.mentions],
    start: element?.selectionStart ?? draft.value.text.length,
    end: element?.selectionEnd ?? draft.value.text.length,
  }
  historySearchQuery.value = ""
  historyPinnedOnly.value = false
  historySearchIndex.value = 0
  historyComposing.value = false
  historySearchOpen.value = true
  void nextTick(() => historySearchInput.value?.focus())
}

function closeHistorySearch(restore: boolean, focusField = true): void {
  if (!historySearchOpen.value) return
  historySearchOpen.value = false
  const snapshot = savedHistoryDraft
  savedHistoryDraft = undefined
  if (restore && snapshot !== undefined) {
    draft.value.text = snapshot.text
    draft.value.mentions = snapshot.mentions
    void nextTick(() => {
      resize()
      if (!focusField) return
      field.value?.focus()
      field.value?.setSelectionRange(snapshot.start, snapshot.end)
    })
  }
}

function moveHistorySearch(step: 1 | -1): void {
  const count = filteredHistory.value.length
  if (count === 0) return
  historySearchIndex.value = (historySearchIndex.value + step + count) % count
}

function applyHistoryEntry(entry: HistoryEntry, append = false): void {
  const snapshot = savedHistoryDraft
  historySearchOpen.value = false
  savedHistoryDraft = undefined
  const target = draft.value
  if (append && snapshot !== undefined && snapshot.text !== "") {
    const sep = snapshot.text.endsWith("\n") ? "" : "\n"
    target.text = `${snapshot.text}${sep}${entry.text}`
    const merged = [...snapshot.mentions]
    for (const mention of entry.mentions) {
      if (!merged.some((known) => known.label === mention.label && known.path === mention.path)) merged.push(mention)
    }
    target.mentions = merged
  } else {
    target.text = entry.text
    target.mentions = [...entry.mentions]
  }
  forgetRecall()
  void nextTick(() => {
    resize()
    const end = target.text.length
    field.value?.focus()
    field.value?.setSelectionRange(end, end)
  })
}

function onHistorySearchKeydown(event: KeyboardEvent): void {
  const historyModR = event.ctrlKey && !event.metaKey && !event.altKey && !event.shiftKey && event.key.toLowerCase() === "r"
  if (historyModR) event.preventDefault()
  if (event.isComposing || historyComposing.value || event.keyCode === 229 || recentlyComposing()) {
    if (event.key === "Enter") event.preventDefault()
    if (event.key === "Escape") { event.preventDefault(); event.stopPropagation() }
    return
  }
  if (event.key === "Escape") {
    event.preventDefault()
    event.stopPropagation()
    closeHistorySearch(true)
    return
  }
  if (event.key === "ArrowDown" || historyModR) {
    event.preventDefault()
    event.stopPropagation()
    moveHistorySearch(1)
    return
  }
  if (event.key === "ArrowUp") {
    event.preventDefault()
    event.stopPropagation()
    moveHistorySearch(-1)
    return
  }
  if (event.key === "Tab" && !event.shiftKey && !event.ctrlKey && !event.metaKey && !event.altKey) {
    event.preventDefault()
    event.stopPropagation()
    const entry = filteredHistory.value[historySearchIndex.value]
    if (entry !== undefined) applyHistoryEntry(entry, true)
    return
  }
  if (event.key === "Enter" && !event.shiftKey && !event.ctrlKey && !event.metaKey && !event.altKey) {
    event.preventDefault()
    event.stopPropagation()
    const entry = filteredHistory.value[historySearchIndex.value]
    if (entry !== undefined) applyHistoryEntry(entry, false)
  }
}

watch(() => props.draftKey, () => {
  smartContextSeq++
  ++controlEpoch
  changingModel.value = false
  changingEffort.value = false
  changingServiceTier.value = false
  changingMode.value = false
  compactingContext.value = false
  mentionSymbolCache.clear()
  composing.value = false
  argDismissed.value = undefined
  resetMention()
  forgetRecall()
  if (historySearchOpen.value) {
    historySearchOpen.value = false
    savedHistoryDraft = undefined
  }
  historyPinnedOnly.value = false
  fileDialog.value?.close()
  imagePreview.value?.close()
  previewId.value = undefined
  closePaste()
  closeExpandedEditor(false)
  void nextTick(resize)
})
// The draft also changes from outside the field: a send, a failed send, a stop that returns queued messages.
watch(text, () => void nextTick(resize))

/** The built-in commands, each with whether it applies here now. */
function builtInCommands(): CommandEntry[] {
  return [
    { category: "model", name: "model", available: props.modelSelectable && models.available && !changingModel.value },
    { category: "model", name: "models", available: props.modelSelectable && models.available && !changingModel.value },
    { category: "session", name: "branch", available: props.createBranch !== undefined },
    { category: "session", name: "compact", available: props.sessionCommands?.compact !== undefined },
    { category: "session", name: "usage", available: props.sessionCommands?.usage !== undefined },
    { category: "session", name: "cost", available: props.usageReport !== undefined || props.sessionCommands?.usage !== undefined },
    { category: "session", name: "fork", available: props.sessionCommands?.fork !== undefined },
    { category: "session", name: "rewind", available: props.sessionCommands?.rewind !== undefined },
    { category: "session", name: "retry", available: props.sessionCommands?.retry !== undefined },
    { category: "session", name: "rename", available: props.sessionCommands?.rename !== undefined },
    { category: "session", name: "btw", available: props.sessionCommands?.btw !== undefined },
    { category: "session", name: "goal", available: props.sessionCommands?.goal !== undefined },
    { category: "session", name: "loop", available: props.sessionCommands?.loop !== undefined },
    { category: "session", name: "init", available: true },
    { category: "session", name: "review", available: true },
    { category: "session", name: "security-review", available: true },
    { category: "session", name: "deep-review", available: true },
    { category: "session", name: "diff", available: props.sessionCommands?.diff !== undefined },
    { category: "session", name: "tasks", available: props.sessionCommands?.tasks !== undefined },
    { category: "session", name: "workflow", available: props.sessionCommands?.workflow !== undefined },
    { category: "session", name: "status", available: props.sessionCommands?.status !== undefined },
    { category: "session", name: "copy", available: props.sessionCommands?.copy !== undefined },
    { category: "session", name: "export", available: props.sessionCommands?.export !== undefined },
    { category: "model", name: "effort", available: props.sessionCommands?.effort !== undefined },
    { category: "model", name: "tier", available: props.sessionCommands?.tier !== undefined },
    { category: "model", name: "permissions", available: props.permission !== undefined && props.variant !== "panel" },
    { category: "session", name: "lines", available: props.openLines !== undefined },
    { category: "session", name: "plan", available: props.planMode !== undefined },
    { category: "session", name: "new", available: !soloWindow },
    { category: "session", name: "clear", available: !soloWindow },
    { category: "session", name: "resume", available: !soloWindow },
    { category: "session", name: "context", available: contextShown.value || props.sessionCommands?.usage !== undefined },
    { category: "session", name: "help", available: true },
    ...Object.keys(SETTINGS_COMMANDS).map((name) => ({ category: "settings", name, available: !soloWindow && (name !== "output-style" || connection.supports("settings.view")) })),
  ]
}

const recentCommands = ref(readRecentCommands())
function noteRecentCommand(name: string): void {
  if (name.trim() === "") return
  recentCommands.value = rememberRecentCommand(name)
}
function commandDescription(command: MenuEntry): string {
  return command.category === "skill" || command.category === "recent" ? command.description ?? "" : t(`composer.command.${command.name}`)
}

const { matches, commandMode, open: menuOpen, active: activeIndex, query: commandQuery, move: moveCommand } = useCommandMenu({
  text,
  focused,
  composing,
  dismissed,
  commands: builtInCommands,
  describe: (entry) => entry.category === "skill" ? entry.description ?? "" : t(`composer.command.${entry.name}`),
  listSkills: () => props.listSkills,
  recent: () => recentCommands.value,
})
const commandQueryText = computed(() => commandQuery.value ?? "")
const argMenuId = useId()
const argDismissed = ref<string>()
const argParsed = computed(() => (menuOpen.value || composing.value || dismissed.value ? undefined : parseCommandArgument(text.value)))
watch(() => argParsed.value?.command, (cmd) => {
  if (argDismissed.value !== undefined && cmd !== argDismissed.value) argDismissed.value = undefined
  if ((cmd === "retry" || cmd === "model") && models.providers === undefined && models.available) void models.load()
  if (cmd === "boost" && currentIntelligenceBoost.value === undefined && supportsIntelligenceBoost()) void hydrateIntelligenceBoost()
}, { flush: "sync" })
const argOptions = computed<CommandArgOption[]>(() => {
  const parsed = argParsed.value
  if (parsed === undefined) return []
  let options: CommandArgOption[] = []
  if (parsed.command === "effort" && props.sessionCommands?.effort !== undefined) {
    const info = props.model === undefined ? undefined : models.infoOf(props.model)
    const levels = info?.reasoningEfforts ?? ["low", "medium", "high"]
    options = [
      { value: "default", label: "default", description: t("composer.effortDefault"), active: props.reasoningEffort === undefined, immediate: true },
      ...levels.filter((level) => level !== "default").map((level) => ({
        value: level,
        label: level,
        description: COMPOSER_EFFORT_LABELS[level] ? t(COMPOSER_EFFORT_LABELS[level]!) : level,
        active: props.reasoningEffort === level,
        immediate: true,
      })),
    ]
  } else if (parsed.command === "tier" && props.sessionCommands?.tier !== undefined) {
    const info = props.model === undefined ? undefined : models.infoOf(props.model)
    const tiers = info?.serviceTiers ?? []
    options = [
      { value: "default", label: "default", description: t("composer.commandArg.default"), active: props.serviceTier === undefined || props.serviceTier === "default", immediate: true },
      ...tiers.filter((tier) => tier !== "default").map((tier) => ({
        value: tier,
        label: tier,
        active: props.serviceTier === tier,
        immediate: true,
      })),
    ]
  } else if (parsed.command === "goal" && props.sessionCommands?.goal !== undefined) {
    options = [
      { value: "", label: "status", description: t("composer.commandArg.goalStatus"), immediate: true },
      { value: "pause", label: "pause", description: t("composer.commandArg.goalPause"), immediate: true },
      { value: "resume", label: "resume", description: t("composer.commandArg.goalResume"), immediate: true },
      { value: "clear", label: "clear", description: t("composer.commandArg.goalClear"), immediate: true },
    ]
  } else if (parsed.command === "loop" && props.sessionCommands?.loop !== undefined) {
    options = [
      ...["5m", "15m", "30m", "1h"].map((interval) => ({
        value: interval,
        label: interval,
        description: t("composer.commandArg.loopPreset", { interval }),
        immediate: false,
      })),
      { value: "stop", label: "stop", description: t("composer.commandArg.loopStop"), immediate: true },
    ]
  } else if (parsed.command === "output-style" && connection.supports("settings.view")) {
    options = builtInStyles(settingsText).map((style) => ({
      value: style.value || "default",
      label: style.value || "default",
      description: style.name,
      immediate: true,
    }))
  } else if (
    (parsed.command === "model" && props.modelSelectable && models.available && !changingModel.value)
    || (parsed.command === "retry" && props.sessionCommands?.retry !== undefined)
  ) {
    const providerList = models.providers ?? []
    const idCounts = new Map<string, number>()
    for (const provider of providerList) {
      for (const model of provider.models) {
        idCounts.set(model.id, (idCounts.get(model.id) ?? 0) + 1)
      }
    }
    const seen = new Set<string>()
    for (const provider of providerList) {
      for (const model of provider.models) {
        const qualified = `${provider.providerId}/${model.id}`
        if (seen.has(qualified)) continue
        seen.add(qualified)
        const value = (idCounts.get(model.id) ?? 0) > 1 ? qualified : model.id
        options.push({
          value,
          label: model.name || model.id,
          description: provider.name,
          active: props.model?.providerId === provider.providerId && props.model?.modelId === model.id,
          immediate: true,
        })
      }
    }
  } else if (parsed.command === "copy" && props.sessionCommands?.copy !== undefined && props.sessionId !== undefined) {
    const last = [...(chat.views[props.sessionId]?.rows ?? [])].reverse().find((row) => row.kind === "assistant" && row.text.trim() !== "")
    if (last?.kind === "assistant") {
      const markdown = replyWords(last.text, t)
      const lineCount = markdown === "" ? 0 : markdown.replace(/\r\n?/g, "\n").split("\n").length
      options.push({
        value: "0",
        label: `0 · ${t("copyPicker.fullReply")}`,
        description: t("copyPicker.lines", { count: lineCount }, lineCount),
        immediate: true,
      })
      for (const block of extractCodeBlocks(markdown)) {
        const preview = preferences.maskSecrets ? maskSecrets(block.preview) : block.preview
        const lang = block.language ? ` ${block.language}` : ""
        const linesText = t("copyPicker.lines", { count: block.lines }, block.lines)
        options.push({
          value: String(block.index),
          label: `${block.index} · ${t("copyPicker.codeBlock", { index: block.index })}${lang}`,
          description: preview === "" ? linesText : `${linesText} · ${preview}`,
          immediate: true,
        })
      }
    }
  } else if (parsed.command === "theme") {
    options = [
      { value: "system", label: "system", description: t("composer.commandArg.themeSystem"), active: appearance.theme === "system", immediate: true },
      { value: "light", label: "light", description: t("composer.commandArg.themeLight"), active: appearance.theme === "light", immediate: true },
      { value: "dark", label: "dark", description: t("composer.commandArg.themeDark"), active: appearance.theme === "dark", immediate: true },
    ]
  } else if (parsed.command === "boost" && supportsIntelligenceBoost()) {
    const level = currentIntelligenceBoost.value?.level
    options = [
      { value: "off", label: "off", description: t("composer.commandArg.boostOff"), active: level === "off", immediate: true },
      { value: "balanced", label: "balanced", description: t("composer.commandArg.boostBalanced"), active: level === "balanced", immediate: true },
      { value: "max", label: "max", description: t("composer.commandArg.boostMax"), active: level === "max", immediate: true },
    ]
  } else if (parsed.command === "permissions" && props.permission !== undefined && props.variant !== "panel") {
    const modeArgValue = (mode: WorkMode): string => (mode === "workspace-write" ? "accept-edits" : mode)
    options = workModes.value.map((mode) => ({
      value: modeArgValue(mode),
      label: modeArgValue(mode),
      description: t(`composer.mode.${mode}`),
      active: workMode.value === mode,
      immediate: true,
    }))
  }
  const query = parsed.query
  if (query === "") return options
  return options.filter((opt) =>
    opt.label.toLowerCase().includes(query)
    || opt.value.toLowerCase().includes(query)
    || (opt.description ?? "").toLowerCase().includes(query),
  )
})
const argActiveIndex = ref(0)
const argMenuOpen = computed(() => focused.value && !menuOpen.value && !mentionOpen.value && argParsed.value !== undefined && argDismissed.value !== argParsed.value.command && argOptions.value.length > 0)
watch(argOptions, () => { argActiveIndex.value = 0 }, { flush: "sync" })
function moveArgOption(step: 1 | -1): void {
  const count = argOptions.value.length
  if (count === 0) return
  argActiveIndex.value = (argActiveIndex.value + step + count) % count
}
async function applyArgOption(option: CommandArgOption, runNow: boolean): Promise<void> {
  const parsed = argParsed.value
  if (parsed === undefined || composing.value) return
  const shouldSubmit = runNow && option.immediate === true
  if (option.value === "") {
    text.value = `/${parsed.command}`
  } else {
    text.value = shouldSubmit ? `/${parsed.command} ${option.value}` : `/${parsed.command} ${option.value} `
  }
  forgetRecall()
  await nextTick()
  resize()
  if (shouldSubmit) {
    await submit()
    return
  }
  const element = field.value
  element?.focus()
  element?.setSelectionRange(text.value.length, text.value.length)
}
const COMMAND_SHORTCUTS: Partial<Record<string, ShortcutCommand>> = {
  diff: "toggleDiff",
  model: "openModelMenu",
  models: "openModelMenu",
  effort: "cycleEffort",
  copy: "copyLastReply",
  permissions: "openModeMenu",
  help: "showShortcuts",
  config: "openSettings",
  resume: "searchSessions",
  new: "newSession",
  clear: "newSession",
}
const commandShortcuts = new Map<string, string>()
for (const [name, command] of Object.entries(COMMAND_SHORTCUTS) as Array<[string, ShortcutCommand]>) {
  const keys = shortcutText(command)
  if (keys !== undefined) commandShortcuts.set(name, keys)
}
function commandShortcut(name: string): string | undefined {
  return commandShortcuts.get(name)
}
const shortcutsKey = shortcutText("showShortcuts") ?? (typeof navigator !== "undefined" && navigator.userAgent.includes("Mac") ? "⌘/" : "Ctrl+/")
watch([activeIndex, menuOpen], () => {
  if (!menuOpen.value) return
  void nextTick(() => {
    if (typeof document === "undefined" || typeof document.getElementById !== "function") return
    document.getElementById(`${menuId}-${activeIndex.value}`)?.scrollIntoView?.({ block: "nearest" })
  })
})
watch([candidateActive, mentionShown], () => {
  if (!mentionShown.value || candidates.value.length === 0) return
  void nextTick(() => {
    if (typeof document === "undefined" || typeof document.getElementById !== "function") return
    document.getElementById(`${mentionMenuId}-${candidateActive.value}`)?.scrollIntoView?.({ block: "nearest" })
  })
})
/** As Claude Code's composer: the context window's dial, once there is a reading of it. */
const contextShown = computed(() => props.contextUsage !== undefined && props.contextUsage.contextWindow > 0)
/** The stop button stays while a run is under way; a draft then puts the send button beside it, which queues. */
const showStop = computed(() => props.running && props.stop !== undefined)
const showSend = computed(() => !showStop.value || text.value.trim() !== "" || !noAttachments.value)
const draftEmpty = computed(() => text.value === "" && noAttachments.value)
/**
 * The suggestion shows only in an empty draft with no input method composing into it: anything put
 * in the draft hides it, and emptying the draft shows it again. `v-model` holds back composed text
 * until the composition ends, so composing hides it too.
 */
const offer = computed(() => draftEmpty.value && !composing.value ? props.suggestion : undefined)

async function acceptSuggestion(): Promise<void> {
  const suggestion = offer.value
  if (suggestion === undefined) return
  text.value = suggestion.text
  suggestion.accept()
  forgetRecall()
  await nextTick()
  resize()
  const element = field.value
  element?.focus()
  element?.setSelectionRange(text.value.length, text.value.length)
}
const canSend = computed(() => (shellCommand.value === undefined ? text.value.trim() !== "" || !noAttachments.value : shellCommand.value.command.trim() !== "" && props.shell?.busy !== true) && !sending.value && !draft.value.reading && !changingModel.value && !changingEffort.value && !changingServiceTier.value && !changingMode.value)
/** A running turn can take a steer when the draft is a normal message and the caller offers `steer`. */
const steered = computed(() => props.running && props.steer !== undefined && shellCommand.value === undefined && !commandMode.value)
const showSteer = computed(() => steered.value && showSend.value)
/** In a run, tell the reader Enter queues and ⌥Enter steers before they type. */
const runningHint = computed(() => {
  if (!props.running || shellCommand.value !== undefined || commandMode.value) return undefined
  return t(steered.value ? "composer.runningSteerHint" : "composer.runningQueueHint")
})
const inputPlaceholder = computed(() => offer.value?.text ?? runningHint.value ?? props.placeholder ?? t("composer.sendMessage"))
const usageSummary = computed(() => {
  const report = props.usageReport
  if (report === undefined || report.calls <= 0) return undefined
  const hit = cacheHitRatio(report)
  const tokens = formatTokens(report.totalTokens)
  const rawCost = reportCost(report, (id) => models.priceOf(id), props.model)
  const cost = formatUsd(rawCost, locale.value)
  const lowCache = report.calls >= 3 && hit !== undefined && hit < 0.4
  const budgetCap = preferences?.sessionBudgetUsd ?? 0
  const budgetTone = budgetCap > 0 && rawCost !== undefined
    ? rawCost >= budgetCap ? "danger" : rawCost >= budgetCap * 0.8 ? "warning" : undefined
    : undefined
  const text = cost === undefined
    ? hit === undefined ? t("composer.usageChipTokens", { tokens }) : t("composer.usageChip", { share: formatShare(hit), tokens })
    : hit === undefined
      ? t("composer.usageChipTokensCost", { tokens, cost })
      : t("composer.usageChipCost", { share: formatShare(hit), cost })
  return {
    text,
    tone: budgetTone ?? (lowCache ? "warning" : undefined),
    tooltip: lowCache ? t("composer.lowCacheHint") : t("usage.session"),
  }
})

const usageDetails = ref<HTMLDetailsElement>()
const usageContent = ref<HTMLElement>()
const usageShiftX = ref(0)
const usageOpen = ref(false)
const usageContentStyle = computed(() => usageShiftX.value === 0 ? undefined : { translate: `${usageShiftX.value}px 0` })
function onUsageResize(): void {
  if (usageDetails.value?.open === true) usageShiftX.value = clampPopoverX(usageContent.value)
}
onMounted(() => {
  composerActive = true
  if (typeof window !== "undefined") window.addEventListener?.("resize", onUsageResize)
})
onActivated(() => {
  composerActive = true
  if (typeof window !== "undefined") window.addEventListener?.("resize", onUsageResize)
})
onDeactivated(() => {
  composerActive = false
  smartContextSeq++
  ++controlEpoch
  changingModel.value = false
  changingEffort.value = false
  changingServiceTier.value = false
  changingMode.value = false
  compactingContext.value = false
  mentionSymbolCache.clear()
  composing.value = false
  focused.value = false
  lastEscape = Number.NEGATIVE_INFINITY
  clearEscRewind()
  dismissModeToast()
  cancelResizeFrame()
  if (historySearchOpen.value) closeHistorySearch(true, false)
  if (typeof document !== "undefined") document.removeEventListener("pointerdown", onHistoryOutsidePointer, true)
  if (pasteDialog.value?.open === true) closePaste()
  if (expandDialog.value?.open === true) closeExpandedEditor(false)
  clearTimeout(pasteCopiedTimer)
  if (usageDetails.value) usageDetails.value.open = false
  usageOpen.value = false
  usageShiftX.value = 0
  if (typeof window !== "undefined") window.removeEventListener?.("resize", onUsageResize)
})
onBeforeUnmount(() => {
  composerActive = false
  smartContextSeq++
  ++controlEpoch
  lastEscape = Number.NEGATIVE_INFINITY
  clearEscRewind()
  dismissModeToast()
  cancelResizeFrame()
  closePaste()
  closeExpandedEditor(false)
  clearTimeout(pasteCopiedTimer)
  if (usageDetails.value) usageDetails.value.open = false
  if (typeof window !== "undefined") window.removeEventListener?.("resize", onUsageResize)
})
async function onUsageToggle(): Promise<void> {
  usageOpen.value = usageDetails.value?.open === true
  if (!usageOpen.value) {
    usageShiftX.value = 0
    return
  }
  await nextTick()
  if (usageDetails.value?.open === true) usageShiftX.value = clampPopoverX(usageContent.value)
}
function dismissUsage(event: KeyboardEvent): void {
  if (event.isComposing || event.keyCode === 229) return
  if (usageDetails.value?.open !== true) return
  event.preventDefault()
  event.stopPropagation()
  usageOpen.value = false
  usageShiftX.value = 0
  usageDetails.value.open = false
  usageDetails.value.querySelector("summary")?.focus()
}
function closeUsage(): void {
  usageOpen.value = false
  usageShiftX.value = 0
  if (usageDetails.value) usageDetails.value.open = false
}
watch(() => props.sessionId, () => {
  usageOpen.value = false
  usageShiftX.value = 0
  if (usageDetails.value) usageDetails.value.open = false
})

let resizeFrame: number | undefined
function cancelResizeFrame(): void {
  if (resizeFrame !== undefined && typeof cancelAnimationFrame === "function") cancelAnimationFrame(resizeFrame)
  resizeFrame = undefined
}
function applyResize(): void {
  const element = field.value
  if (!element) return
  element.style.height = "auto"
  element.style.height = `${Math.min(element.scrollHeight, 300)}px`
}
function resize(): void {
  if (typeof requestAnimationFrame !== "function") {
    applyResize()
    return
  }
  if (resizeFrame !== undefined) return
  resizeFrame = requestAnimationFrame(() => {
    resizeFrame = undefined
    applyResize()
  })
}

type DraftSnapshot = Pick<ComposerDraft, "text" | "mentions" | "images" | "pastes" | "files">
function snapshotDraft(target: ComposerDraft): DraftSnapshot {
  return {
    text: target.text,
    mentions: [...target.mentions],
    images: [...target.images],
    pastes: [...target.pastes],
    files: [...target.files],
  }
}

const localStash = ref<StashedDraft>()
function readStash(key: string | undefined): StashedDraft | undefined {
  return key === undefined ? localStash.value : drafts.stashOf(key)
}
function writeStash(key: string | undefined, value: StashedDraft | undefined): void {
  if (key === undefined) {
    localStash.value = value
    return
  }
  drafts.setStash(key, value)
}
const hasStashableDraft = computed(() => text.value.trim() !== "" || !noAttachments.value)
const stashed = computed(() => readStash(props.draftKey))
const stashAttachmentCount = computed(() => {
  const saved = stashed.value
  if (saved === undefined) return 0
  return saved.images.length + saved.pastes.length + saved.files.length + saved.mentions.length
})
const stashPreview = computed(() => {
  const saved = stashed.value
  if (saved === undefined) return ""
  const oneLine = saved.text.replace(/\s+/g, " ").trim()
  if (oneLine !== "") return oneLine
  const count = stashAttachmentCount.value
  return count > 0 ? t("composer.stashAttachments", { count }, count) : ""
})

function applyStashedToDraft(target: ComposerDraft, saved: StashedDraft): void {
  let maxId = target.nextId
  for (const image of saved.images) if (image.id > maxId) maxId = image.id
  for (const paste of saved.pastes) if (paste.id > maxId) maxId = paste.id
  for (const file of saved.files) if (file.id > maxId) maxId = file.id
  target.text = saved.text
  target.mentions = saved.mentions.map((mention) => ({ ...mention }))
  target.images = saved.images.map((image) => ({ ...image }))
  target.pastes = saved.pastes.map((paste) => ({ ...paste }))
  target.files = saved.files.map((file) => ({ ...file }))
  target.nextId = maxId
}

function stashOrPopDraft(): void {
  if (sending.value || draft.value.reading > 0) return
  const target = draft.value
  const key = props.draftKey
  const saved = readStash(key)
  const hasCurrent = hasStashableDraft.value
  if (!hasCurrent && saved === undefined) return
  smartContextSeq++
  if (hasCurrent && saved === undefined) {
    writeStash(key, { ...snapshotDraft(target), at: Date.now() })
    target.text = ""
    target.mentions = []
    target.images = []
    target.pastes = []
    target.files = []
    forgetRecall()
    void nextTick(() => {
      resize()
      field.value?.focus()
    })
    return
  }
  if (!hasCurrent && saved !== undefined) {
    applyStashedToDraft(target, saved)
    writeStash(key, undefined)
    forgetRecall()
    void nextTick(() => {
      resize()
      const end = target.text.length
      field.value?.focus()
      field.value?.setSelectionRange(end, end)
    })
    return
  }
  if (hasCurrent && saved !== undefined) {
    const current = { ...snapshotDraft(target), at: Date.now() }
    applyStashedToDraft(target, saved)
    writeStash(key, current)
    forgetRecall()
    void nextTick(() => {
      resize()
      const end = target.text.length
      field.value?.focus()
      field.value?.setSelectionRange(end, end)
    })
  }
}

function discardStash(): void {
  writeStash(props.draftKey, undefined)
}

/** Puts a cleared draft's attachments back ahead of any added since, without dropping the new ones. */
function restoreAttachments(target: ComposerDraft, snapshot: DraftSnapshot): void {
  const mentions = [...snapshot.mentions]
  for (const mention of target.mentions) {
    if (!mentions.some((known) => known.label === mention.label && known.path === mention.path)) mentions.push(mention)
  }
  target.mentions = mentions
  const mergeById = <T extends { id: number }>(saved: readonly T[], added: readonly T[]): T[] => {
    const merged = [...saved]
    for (const item of added) {
      if (!merged.some((known) => known.id === item.id)) merged.push(item)
    }
    return merged
  }
  target.images = mergeById(snapshot.images, target.images)
  target.pastes = mergeById(snapshot.pastes, target.pastes)
  target.files = mergeById(snapshot.files, target.files)
}

function clearAllAttachmentsWithUndo(): void {
  const target = draft.value
  const count = attachmentTotal.value
  if (count < 3) return
  const snapshot = snapshotDraft(target)
  smartContextSeq++
  const strippedText = stripMentionsFromText(target.text, activeMentions.value)
  target.text = strippedText
  target.mentions = []
  target.images = []
  target.pastes = []
  target.files = []
  void nextTick(resize)
  toast.push({
    tone: "info",
    title: t("composer.attachmentsCleared", { count }),
    action: {
      label: t("common.undo"),
      run: () => {
        if (target.text === strippedText) {
          target.text = snapshot.text
        } else if (snapshot.text !== "") {
          const at = strippedText === "" ? -1 : target.text.indexOf(strippedText)
          if (at !== -1) {
            target.text = target.text.slice(0, at) + snapshot.text + target.text.slice(at + strippedText.length)
          } else {
            target.text = `${snapshot.text}${snapshot.text.endsWith("\n") || target.text.startsWith("\n") ? "" : "\n"}${target.text}`
          }
        }
        restoreAttachments(target, snapshot)
        void nextTick(resize)
      },
    },
    durationMs: 5000,
  })
}

function clearDraftWithUndo(): void {
  const target = draft.value
  if (!canClearDraft.value) return
  const snapshot = snapshotDraft(target)
  smartContextSeq++
  target.text = ""
  target.mentions = []
  target.images = []
  target.pastes = []
  target.files = []
  forgetRecall()
  void nextTick(resize)
  toast.push({
    tone: "info",
    title: t("composer.draftCleared"),
    action: {
      label: t("common.undo"),
      run: () => {
        const typed = target.text
        const separator = snapshot.text === "" || typed === "" || snapshot.text.endsWith("\n") || typed.startsWith("\n") ? "" : "\n"
        target.text = `${snapshot.text}${separator}${typed}`
        restoreAttachments(target, snapshot)
        forgetRecall()
        void nextTick(() => {
          resize()
          field.value?.focus()
        })
      },
    },
    durationMs: 5000,
  })
}

async function submit(mode: "queue" | "steer" = "queue"): Promise<void> {
  if (!canSend.value || composing.value) return
  smartContextSeq++
  const target = draft.value
  const shell = shellCommand.value
  if (shell !== undefined && props.shell !== undefined) {
    target.text = ""
    target.error = ""
    forgetRecall()
    await nextTick()
    resize()
    void props.shell.run(shell.command, shell.mode)
    return
  }
  if (commandMode.value) {
    const entry = matches.value[activeIndex.value]
    if (entry !== undefined) await runMenuEntry(entry)
    return
  }
  const message = text.value
  const branchWords = dismissed.value ? undefined : commandWords(message, "branch")
  if (branchWords === "") {
    noteRecentCommand("branch")
    await runCommand("branch")
    return
  }
  const costAvailable = props.usageReport !== undefined || props.sessionCommands?.usage !== undefined
  const costWords = dismissed.value || !costAvailable ? undefined : commandWords(message, "cost")
  if (costWords === "") {
    await runCommand("cost")
    return
  }
  for (const name of ["compact", "goal", "loop", "effort", "tier", "rename", "btw", "copy", "export", "retry"] as const) {
    const handler = props.sessionCommands?.[name]
    const words = dismissed.value || handler === undefined ? undefined : commandWords(message, name)
    if (handler === undefined || words === undefined) continue
    noteRecentCommand(name)
    text.value = ""
    await nextTick()
    resize()
    if (await handler(words) === false) restoreCommand(target, message)
    return
  }
  // `/model [query]` (or `/models [query]`) switches models inline or opens the model menu.
  const modelWords = dismissed.value || !props.modelSelectable || !models.available || changingModel.value
    ? undefined
    : (commandWords(message, "model") ?? commandWords(message, "models"))
  if (modelWords !== undefined) {
    noteRecentCommand("model")
    text.value = ""
    await nextTick()
    resize()
    if (modelWords === "") {
      modelMenu.value?.open()
      return
    }
    const keyAtStart = props.draftKey
    if (models.providers === undefined) await models.load().catch(() => undefined)
    if (props.draftKey !== keyAtStart) return
    const query = modelWords.trim().toLowerCase()
    const allModels = (models.providers ?? []).flatMap((provider) =>
      provider.models.map((candidate) => ({
        providerId: provider.providerId,
        providerName: provider.name,
        modelId: candidate.id,
        name: candidate.name || candidate.id,
        qualified: `${provider.providerId}/${candidate.id}`,
      })),
    )
    const exact = allModels.filter((entry) =>
      entry.qualified.toLowerCase() === query
      || entry.modelId.toLowerCase() === query
      || entry.name.toLowerCase() === query,
    )
    const matched = exact.length > 0
      ? exact
      : allModels.filter((entry) =>
          entry.qualified.toLowerCase().includes(query)
          || entry.name.toLowerCase().includes(query)
          || entry.providerName.toLowerCase().includes(query),
        )
    if (matched.length === 0) {
      toast.push({ tone: "info", title: t("command.modelNotFound", { query: modelWords }) })
      restoreCommand(target, message)
      return
    }
    const chosen = matched.length === 1
      ? matched[0]
      : matched.every((entry) => entry.modelId === matched[0]!.modelId)
        ? (matched.find((entry) => entry.providerId === props.model?.providerId) ?? matched[0])
        : undefined
    if (chosen === undefined) {
      const preview = [...new Set(matched.map((entry) => entry.name))].slice(0, 5).join(", ")
      toast.push({ tone: "info", title: t("command.modelAmbiguous", { query: modelWords, matches: preview }) })
      restoreCommand(target, message)
      return
    }
    await onModel({ providerId: chosen.providerId, modelId: chosen.modelId })
    if (target.error === "") {
      toast.push({ tone: "success", title: t("command.modelSwitched", { model: chosen.name }) })
    }
    return
  }
  // `/output-style` with a style's name chooses it, as Claude Code's does; on its own it opens the page.
  const styleWords = dismissed.value || !connection.supports("settings.view") ? undefined : commandWords(message, "output-style")
  if (styleWords !== undefined) {
    noteRecentCommand("output-style")
    text.value = ""
    await nextTick()
    resize()
    if (styleWords === "") await openSettings("output-style", () => restoreCommand(target, "/output-style"))
    else if (!await outputStyle.choose(styleWords)) restoreCommand(target, message)
    return
  }
  // `/theme <system|light|dark>` switches appearance inline without leaving the session; bare `/theme` opens Settings.
  const themeWords = dismissed.value ? undefined : commandWords(message, "theme")
  if (themeWords !== undefined) {
    noteRecentCommand("theme")
    text.value = ""
    await nextTick()
    resize()
    if (themeWords === "") {
      await openSettings("theme", () => restoreCommand(target, "/theme"))
    } else {
      const normalized = themeWords.toLowerCase()
      if (normalized === "system" || normalized === "light" || normalized === "dark") {
        appearance.theme = normalized
        toast.push({ tone: "success", title: t("command.themeSet", { theme: normalized }) })
      } else {
        toast.push({ tone: "info", title: t("command.themeUnknown") })
        restoreCommand(target, message)
      }
    }
    return
  }
  // `/boost <off|balanced|max>` switches Intelligence Boost inline; bare `/boost` opens Agent defaults.
  const boostWords = dismissed.value ? undefined : commandWords(message, "boost")
  if (boostWords !== undefined) {
    noteRecentCommand("boost")
    text.value = ""
    await nextTick()
    resize()
    if (boostWords === "") {
      await openSettings("boost", () => restoreCommand(target, "/boost"))
    } else if (!supportsIntelligenceBoost()) {
      toast.push({ tone: "info", title: t("command.boostUnavailable") })
      restoreCommand(target, message)
    } else {
      const normalized = boostWords.toLowerCase() as BoostLevelSetting
      if (normalized === "off" || normalized === "balanced" || normalized === "max") {
        try {
          await editIntelligenceBoost({ level: normalized })
          if (!composerActive) return
          const label = normalized === "off" ? t("composer.boostOff") : normalized === "max" ? t("composer.boostMax") : t("composer.boostBalanced")
          toast.push({ tone: "success", title: t("switcher.optionSet", { setting: t("switcher.intelligenceBoost"), option: label }) })
        } catch (cause) {
          if (!composerActive) return
          toast.push({ tone: "danger", title: t("command.failed"), description: cause instanceof Error ? cause.message : String(cause) })
          restoreCommand(target, message)
        }
      } else {
        toast.push({ tone: "info", title: t("command.boostUnknown") })
        restoreCommand(target, message)
      }
    }
    return
  }
  // `/permissions <auto|accept-edits|plan|full-access>` switches mode inline (full-access still confirms via menu).
  const permWords = dismissed.value || props.permission === undefined || props.variant === "panel"
    ? undefined
    : commandWords(message, "permissions")
  if (permWords !== undefined) {
    noteRecentCommand("permissions")
    text.value = ""
    await nextTick()
    resize()
    if (permWords === "") {
      modeMenu.value?.open()
      return
    }
    const normalized = permWords.toLowerCase()
    const resolved: WorkMode | undefined = normalized === "auto"
      ? "auto"
      : normalized === "accept-edits" || normalized === "workspace-write" || normalized === "edits"
        ? "workspace-write"
        : normalized === "plan"
          ? (props.planMode !== undefined ? "plan" : undefined)
          : normalized === "full-access" || normalized === "bypass"
            ? "full-access"
            : undefined
    if (resolved === undefined || !workModes.value.includes(resolved)) {
      toast.push({ tone: "info", title: t("command.permissionsUnknown") })
      restoreCommand(target, message)
      return
    }
    if (resolved === "full-access" && workMode.value !== "full-access") {
      // Preserve explicit confirmation gate before entering full-access mode.
      modeMenu.value?.open()
      return
    }
    const keyAtStart = props.draftKey
    await onMode(resolved)
    if (composerActive && props.draftKey === keyAtStart && error.value === "" && workMode.value === resolved) {
      const label = t("composer.mode.switched", { mode: t(`composer.mode.${resolved}`) })
      announcement.value = label
      dismissModeToast()
      modeToastId = toast.push({ tone: "info", title: label, durationMs: 1800 })
    }
    return
  }
  const draftKey = props.draftKey
  const sessionId = props.sessionId
  const storesPastes = props.storesPastes
  const createBranch = props.createBranch
  const sender = mode === "steer" && props.running && props.steer !== undefined ? props.steer : props.send
  // A prompt command sends its prompt, the words after it as the focus, behind the reference that loads its
  // Skill; a failed send gives back what was typed.
  const asked = dismissed.value || branchWords !== undefined ? undefined : promptCommand(message)
  if (asked !== undefined) noteRecentCommand(asked.name)
  const request = asked === undefined ? message : asked.words === "" ? t(asked.prompt) : `${t(asked.prompt)}\n\n${t(asked.focus, { focus: asked.words })}`
  let outgoing = asked?.skill === undefined ? request : `$skill: ${asked.skill}\n${request}`
  target.sending = true
  target.error = ""
  // The words leave the field as the send starts, so what is typed meanwhile is a new message; a
  // failure puts them back ahead of it. Attachments stay until the server takes them.
  target.text = ""
  const listSkills = props.listSkills
  try {
    // A typed `/skill-name words` loads that Skill with the words as its arguments.
    if (asked === undefined && !dismissed.value && branchWords === undefined && message.startsWith("/") && listSkills !== undefined) {
      let listed: Array<{ name: string; description: string; argumentHint?: string }>
      try { listed = await listSkills() } catch { listed = [] }
      if (props.draftKey !== draftKey) {
        if (message.trim() !== "") target.text = target.text === "" ? message : `${message}\n\n${target.text}`
        return
      }
      const rewritten = skillMessage(message, listed.filter((skill) => !COMMAND_SKILLS.has(skill.name)))
      if (rewritten !== undefined) outgoing = rewritten
    }
    if (branchWords !== undefined) {
      if (!createBranch) throw new Error(t("composer.branchUnavailable"))
      await createBranch(branchWords)
    } else {
      const sentMentions = target.mentions
      const sentImages = target.images
      const sentPastes = target.pastes
      const sentFiles = target.files
      const outgoingText = linkMentions(outgoing, sentMentions)
      const images = sentImages.map((image) => image.block)
      const pastes = sentPastes.map((paste) => paste.text)
      const files = sentFiles.length ? sentFiles.map(({ id: _id, ...file }) => file) : undefined
      // Pastes and document/text files upload through separate `attachment.put`
      // RPC calls when the server stores attachments; only the submit frame's
      // own text, inline images, and attachment references count toward its cap.
      const framePayload = storesPastes
        ? { text: outgoingText, images, attachmentCount: pastes.length + (files?.length ?? 0), fileNames: sentFiles.map((file) => file.name) }
        : { text: outgoingText, images, pastes, ...(files ? { files } : {}) }
      if (new TextEncoder().encode(JSON.stringify(framePayload)).length > 14 * 1024 * 1024) throw new Error(t("composer.messageTooLarge"))
      await sender(outgoingText, { images, pastes, ...(files ? { files } : {}) })
      const sentCwd = sessionId === undefined ? undefined : sessions.byId.get(sessionId)?.cwd
      recordPromptHistory(outgoingText, {
        ...(sessionId ? { sessionId } : {}),
        ...(sentCwd ? { workspace: workspaceName(sentCwd) } : {}),
      })
      target.mentions = target.mentions.filter((mention) => !sentMentions.includes(mention))
      target.images = target.images.filter((image) => !sentImages.includes(image))
      target.pastes = target.pastes.filter((paste) => !sentPastes.includes(paste))
      target.files = target.files.filter((file) => !sentFiles.includes(file))
      if (composerActive
        && props.draftKey === draftKey
        && !historySearchOpen.value
        && target.reading === 0
        && target.text === ""
        && target.mentions.length === 0
        && target.images.length === 0
        && target.pastes.length === 0
        && target.files.length === 0) {
        const saved = readStash(draftKey)
        if (saved !== undefined) {
          applyStashedToDraft(target, saved)
          writeStash(draftKey, undefined)
          toast.push({ tone: "info", title: t("composer.stashRestored") })
          void nextTick(resize)
        }
      }
    }
    if (props.draftKey === draftKey) forgetRecall()
  } catch (cause) {
    if (message.trim() !== "") target.text = target.text === "" ? message : `${message}\n\n${target.text}`
    target.error = cause instanceof Error ? cause.message : String(cause)
  } finally {
    target.sending = false
  }
}

async function stop(): Promise<void> {
  const target = draft.value
  target.error = ""
  try {
    await props.stop?.()
  } catch (cause) {
    target.error = cause instanceof Error ? cause.message : String(cause)
  }
}

async function onModel(model: ModelId): Promise<void> {
  if (changingModel.value || changingEffort.value || changingServiceTier.value) return
  const epoch = controlEpoch
  const target = draft.value
  changingModel.value = true
  target.error = ""
  try {
    await props.selectModel(model)
  } catch (cause) {
    target.error = cause instanceof Error ? cause.message : String(cause)
  } finally {
    if (epoch === controlEpoch) changingModel.value = false
  }
}

const COMPOSER_EFFORT_LABELS: Record<string, string> = {
  none: "composer.effortNone",
  minimal: "composer.effortMinimal",
  low: "composer.effortLow",
  medium: "composer.effortMedium",
  high: "composer.effortHigh",
  xhigh: "composer.effortXhigh",
  max: "composer.effortMax",
  ultra: "composer.effortUltra",
}

async function onEffort(effort: string | undefined, notify = false): Promise<void> {
  if (!props.selectEffort || changingEffort.value || changingModel.value || changingServiceTier.value) return
  const epoch = controlEpoch
  const target = draft.value
  changingEffort.value = true
  target.error = ""
  try {
    const outcome = await props.selectEffort(effort)
    if (composerActive && epoch === controlEpoch && notify && outcome !== "unchanged") {
      const name = effort === undefined
        ? t("composer.effortDefault")
        : (COMPOSER_EFFORT_LABELS[effort] ? t(COMPOSER_EFFORT_LABELS[effort]!) : effort)
      toast.push({ tone: "info", title: t("composer.effortCycled", { effort: name }) })
    }
  } catch (cause) {
    target.error = cause instanceof Error ? cause.message : String(cause)
  } finally {
    if (epoch === controlEpoch) changingEffort.value = false
  }
}

async function onServiceTier(tier: string | undefined): Promise<void> {
  if (!props.selectServiceTier || changingServiceTier.value || changingModel.value || changingEffort.value) return
  const epoch = controlEpoch
  const target = draft.value
  changingServiceTier.value = true
  target.error = ""
  try {
    await props.selectServiceTier(tier)
  } catch (cause) {
    target.error = cause instanceof Error ? cause.message : String(cause)
  } finally {
    if (epoch === controlEpoch) changingServiceTier.value = false
  }
}

/** The context menu reports tier failures beside its Flex shortcut, so let the error propagate. */
async function onContextSwitchTier(tier: string): Promise<void> {
  if (!props.selectServiceTier || changingServiceTier.value || changingModel.value || changingEffort.value) return
  const epoch = controlEpoch
  const target = draft.value
  changingServiceTier.value = true
  target.error = ""
  try {
    await props.selectServiceTier(tier)
  } finally {
    if (epoch === controlEpoch) changingServiceTier.value = false
  }
}

async function togglePlan(): Promise<void> {
  const target = draft.value
  try {
    await props.planMode?.toggle()
  } catch (cause) {
    target.error = cause instanceof Error ? cause.message : String(cause)
  }
}

/**
 * Plan mode turns on over the current preset; any other mode first ends plan
 * mode, which restores the preset it replaced, then sets the chosen preset.
 */
async function onMode(mode: WorkMode): Promise<void> {
  if (changingMode.value) return
  const epoch = controlEpoch
  const target = draft.value
  const planMode = props.planMode
  const permission = props.permission
  changingMode.value = true
  target.error = ""
  try {
    if (mode === "plan") {
      if (planMode?.active === false) await planMode.toggle()
      return
    }
    const planning = planMode?.active === true
    if (planning) await planMode?.toggle()
    if (permission !== undefined && (planning || permission.policy?.preset !== mode)) await permission.select(mode)
  } catch (cause) {
    target.error = cause instanceof Error ? cause.message : String(cause)
  } finally {
    if (epoch === controlEpoch) changingMode.value = false
  }
}

let modeToastId: number | undefined
function dismissModeToast(): void {
  if (modeToastId !== undefined) {
    toast.dismiss?.(modeToastId)
    modeToastId = undefined
  }
}

async function cycleMode(): Promise<void> {
  const modes = cycleModes.value
  const current = workMode.value === undefined ? -1 : modes.indexOf(workMode.value)
  const next = modes[(current + 1) % modes.length]!
  const key = props.draftKey
  await onMode(next)
  if (!composerActive || props.draftKey !== key) return
  if (error.value === "" && workMode.value === next) {
    const label = t("composer.mode.switched", { mode: t(`composer.mode.${next}`) })
    announcement.value = label
    dismissModeToast()
    modeToastId = toast.push({ tone: "info", title: label, durationMs: 1800 })
  }
}

async function runMenuEntry(entry: MenuEntry): Promise<void> {
  if (entry.category !== "skill") return runCommand(entry.name)
  if (composing.value) return
  error.value = ""
  text.value = `$skill: ${entry.name} `
  await nextTick()
  resize()
  field.value?.focus()
}

/** Tab completes the highlighted command into the field so Enter, not Tab, decides whether it runs. */
async function completeMenuEntry(entry: MenuEntry): Promise<void> {
  if (composing.value) return
  if (entry.category === "skill") text.value = `$skill: ${entry.name} `
  else if (ARGUMENT_COMMANDS.includes(entry.name) || COMMAND_ARGUMENTS[entry.name] !== undefined) text.value = `/${entry.name} `
  else text.value = `/${entry.name}`
  forgetRecall()
  await nextTick()
  resize()
  const element = field.value
  element?.focus()
  element?.setSelectionRange(text.value.length, text.value.length)
}

/**
 * A failed command's words go back into the draft that ran it, even after a switch to another Session,
 * but only into an empty field: ahead of newly typed words they would turn those into its argument.
 */
function restoreCommand(target: ComposerDraft, words: string): void {
  if (target.text === "") target.text = words
}

/**
 * Runs a built-in command. From the menu its `/name` in the field gives way; from the command palette
 * (`palette`) the draft stays, unless the command takes words and so fills the field with its name.
 */
async function runCommand(name: string, palette = false): Promise<void> {
  if (composing.value) return
  error.value = ""
  noteRecentCommand(name)
  const target = draft.value
  // WebKit takes a clipboard write only within the key press or click that asked for it.
  const copying = name === "copy" ? props.sessionCommands?.copy?.() : undefined
  const argument = ARGUMENT_COMMANDS.includes(name)
  if (argument || !palette) text.value = argument ? `/${name} ` : ""
  // A failed command goes back into the field only where it was typed there.
  const giveBack = (): void => { if (!palette) restoreCommand(target, `/${name}`) }
  await nextTick()
  resize()
  if (argument) field.value?.focus()
  else if (name === "models" || name === "model") modelMenu.value?.open()
  else if (name === "plan") await togglePlan()
  else if (name === "lines") props.openLines?.()
  else if (name === "new" || name === "clear") {
    if (soloWindow) {
      giveBack()
      return
    }
    try {
      const activeId = props.sessionId ?? (typeof route.params.sessionId === "string" ? route.params.sessionId : undefined)
      const cwd = activeId === undefined ? undefined : sessions.byId.get(activeId)?.cwd
      await router.push({ name: "chat-new", ...(cwd === undefined ? {} : { query: { cwd } }) })
    } catch (cause) {
      target.error = cause instanceof Error ? cause.message : String(cause)
      giveBack()
    }
  } else if (name === "permissions") modeMenu.value?.open()
  else if (name === "copy") { if (await copying === false) giveBack() }
  else if (name === "export") props.sessionCommands?.export?.("")
  else if (name === "retry") { if (await props.sessionCommands?.retry?.("") === false) giveBack() }
  else if (name === "compact" || name === "usage" || name === "fork") { if (await props.sessionCommands?.[name]?.() === false) giveBack() }
  else if (name === "status" || name === "diff" || name === "tasks" || name === "workflow" || name === "rewind") props.sessionCommands?.[name]?.()
  else if (name === "resume") {
    if (soloWindow) giveBack()
    else ui.switcherOpen = true
  } else if (name === "help") ui.shortcutsOpen = true
  else if (name === "cost") {
    if (usageDetails.value) {
      usageDetails.value.open = true
      void onUsageToggle()
      usageDetails.value.querySelector("summary")?.focus()
    } else if (usageSummary.value !== undefined) {
      toast.push({ tone: "info", title: t("usage.session"), description: usageSummary.value.text })
    } else {
      toast.push({ tone: "info", title: t("command.costUnavailable") })
    }
  } else if (name === "context") {
    if (contextMenu.value) contextMenu.value.open()
    else if (await props.sessionCommands?.usage?.() === false) giveBack()
  } else if (Object.hasOwn(SETTINGS_COMMANDS, name)) {
    if (soloWindow) giveBack()
    else await openSettings(name, giveBack, target)
  }
}

/** Opens the Settings page a command names, as Claude Code's `/config`, `/mcp` and the like open theirs; a failed navigation gives the command back. */
async function openSettings(name: string, giveBack: () => void, target = draft.value): Promise<void> {
  if (soloWindow) {
    giveBack()
    return
  }
  const page = SETTINGS_COMMANDS[name]
  try {
    await router.push(page ? `/settings/${page}` : "/settings")
  } catch (cause) {
    target.error = cause instanceof Error ? cause.message : String(cause)
    giveBack()
  }
}

/**
 * What the command palette offers of the built-in commands: the ones available here that none of its
 * own rows already runs (a new Session, the switcher, the shortcuts, Settings, the model and mode
 * menus). One that takes words fills the field with its name, so it is offered only while the draft is empty.
 */
const PALETTE_SKIPPED: ReadonlySet<string> = new Set(["new", "clear", "resume", "help", "models", "permissions"])
function paletteCommands(): { category: string; name: string }[] {
  return builtInCommands()
    .filter((command) => command.available && command.category !== "settings" && !PALETTE_SKIPPED.has(command.name) && (draftEmpty.value || !ARGUMENT_COMMANDS.includes(command.name)))
    .map(({ category, name }) => ({ category, name }))
}

/** How soon a second Escape must follow the first to count as Esc Esc, and when the last one came. */
const DOUBLE_ESCAPE_MS = 500
let lastEscape = Number.NEGATIVE_INFINITY
const escRewindArmed = ref(false)
let escRewindTimer: ReturnType<typeof setTimeout> | undefined
function clearEscRewind(): void {
  clearTimeout(escRewindTimer)
  escRewindTimer = undefined
  escRewindArmed.value = false
}
function armEscRewind(): void {
  clearTimeout(escRewindTimer)
  escRewindArmed.value = true
  escRewindTimer = setTimeout(() => {
    escRewindTimer = undefined
    escRewindArmed.value = false
  }, DOUBLE_ESCAPE_MS)
}
const mac = shortcutContext().mac
watch(() => props.draftKey, () => {
  lastEscape = Number.NEGATIVE_INFINITY
  clearEscRewind()
})
watch(() => props.running || props.criticActive || props.prompted || !draftEmpty.value, (blocked) => {
  if (!blocked) return
  lastEscape = Number.NEGATIVE_INFINITY
  clearEscRewind()
})
function onHistoryOutsidePointer(event: PointerEvent): void {
  if (!historySearchOpen.value) return
  const target = event.target
  if (target instanceof Node && historySearchPopover.value?.contains(target) === true) return
  closeHistorySearch(true, false)
}

function onHistoryFocusOut(event: FocusEvent): void {
  if (!historySearchOpen.value) return
  const next = event.relatedTarget
  if (next instanceof Node && historySearchPopover.value?.contains(next) !== true) closeHistorySearch(true, false)
}

watch(historySearchOpen, (open) => {
  if (typeof document === "undefined") return
  if (open) document.addEventListener("pointerdown", onHistoryOutsidePointer, true)
  else document.removeEventListener("pointerdown", onHistoryOutsidePointer, true)
})
onBeforeUnmount(() => {
  if (typeof document !== "undefined") document.removeEventListener("pointerdown", onHistoryOutsidePointer, true)
})

function popoverOpen(): boolean {
  if (historySearchOpen.value) return true
  return typeof document !== "undefined" && typeof document.querySelector === "function" && document.querySelector("details.composer-popover[open]") !== null
}

function onKeydown(event: KeyboardEvent): void {
  if (event.ctrlKey && !event.metaKey && !event.altKey && !event.shiftKey && event.key.toLowerCase() === "r") {
    event.preventDefault()
    if (event.isComposing || composing.value || event.keyCode === 229 || pasteIme.recentlyComposing()) return
    if (hasAnyHistory.value) {
      event.stopPropagation()
      if (historySearchOpen.value) moveHistorySearch(1)
      else openHistorySearch()
    }
    return
  }
  if (event.ctrlKey && !event.metaKey && !event.altKey && !event.shiftKey && event.key.toLowerCase() === "g") {
    event.preventDefault()
    if (event.isComposing || composing.value || event.keyCode === 229 || pasteIme.recentlyComposing()) return
    event.stopPropagation()
    openExpandedEditor()
    return
  }
  if (event.altKey && !event.metaKey && !event.ctrlKey && !event.shiftKey && event.code === "KeyS") {
    if (event.isComposing || composing.value || event.keyCode === 229 || pasteIme.recentlyComposing()) return
    if (hasStashableDraft.value || stashed.value !== undefined) {
      event.preventDefault()
      event.stopPropagation()
      stashOrPopDraft()
    }
    return
  }
  if (event.isComposing || composing.value || event.keyCode === 229 || pasteIme.recentlyComposing()) return
  if (historySearchOpen.value) {
    onHistorySearchKeydown(event)
    return
  }
  if (mentionOpen.value && candidates.value.length > 0) {
    if (event.key === "ArrowDown" || event.key === "ArrowUp") {
      event.preventDefault()
      moveCandidate(event.key === "ArrowDown" ? 1 : -1)
      return
    }
    if ((event.key === "Enter" && !event.shiftKey && !event.altKey) || event.key === "Tab") {
      event.preventDefault()
      acceptCandidate(candidates.value[candidateActive.value]!)
      return
    }
  }
  if (mentionOpen.value && event.key === "Escape") {
    event.preventDefault()
    event.stopPropagation()
    dismissMention()
    return
  }
  if (menuOpen.value && event.key === "Tab" && !event.shiftKey && !event.metaKey && !event.ctrlKey && !event.altKey) {
    event.preventDefault()
    const entry = matches.value[activeIndex.value]
    if (entry !== undefined) void completeMenuEntry(entry)
    return
  }
  if (event.key === "Escape" && menuOpen.value && !dismissed.value) {
    event.preventDefault()
    event.stopPropagation()
    dismissed.value = true
    return
  }
  if (menuOpen.value && (event.key === "ArrowDown" || event.key === "ArrowUp")) {
    event.preventDefault()
    moveCommand(event.key === "ArrowDown" ? 1 : -1)
    return
  }
  if (argMenuOpen.value && event.key === "Tab" && !event.shiftKey && !event.metaKey && !event.ctrlKey && !event.altKey) {
    event.preventDefault()
    const option = argOptions.value[argActiveIndex.value]
    if (option !== undefined) void applyArgOption(option, false)
    return
  }
  if (argMenuOpen.value && event.key === "Escape") {
    event.preventDefault()
    event.stopPropagation()
    argDismissed.value = argParsed.value?.command
    return
  }
  if (argMenuOpen.value && (event.key === "ArrowDown" || event.key === "ArrowUp")) {
    event.preventDefault()
    moveArgOption(event.key === "ArrowDown" ? 1 : -1)
    return
  }
  if (argMenuOpen.value && event.key === "Enter" && !event.shiftKey && !event.altKey && !event.metaKey && !event.ctrlKey) {
    const option = argOptions.value[argActiveIndex.value]
    if (option !== undefined) {
      event.preventDefault()
      void applyArgOption(option, true)
      return
    }
  }
  const plain = !event.altKey && !event.ctrlKey && !event.metaKey
  if (offer.value !== undefined && plain && !event.shiftKey && (event.key === "Tab" || event.key === "ArrowRight")) {
    event.preventDefault()
    lastEscape = Number.NEGATIVE_INFINITY
    clearEscRewind()
    void acceptSuggestion()
    return
  }
  if (offer.value !== undefined && plain && event.key === "Escape" && !props.running && !props.criticActive && !popoverOpen()) {
    event.preventDefault()
    lastEscape = Number.NEGATIVE_INFINITY
    clearEscRewind()
    offer.value.dismiss()
    return
  }
  // As Claude Code's Esc Esc: a second Escape soon after the first, in an empty draft at rest, goes back to an earlier message.
  if (event.key === "Escape" && plain && !event.shiftKey && !event.repeat && !props.running && !props.criticActive && !props.prompted && draftEmpty.value && props.sessionCommands?.rewind !== undefined && !popoverOpen()) {
    const previous = lastEscape
    lastEscape = event.timeStamp
    if (event.timeStamp - previous < DOUBLE_ESCAPE_MS) {
      event.preventDefault()
      lastEscape = Number.NEGATIVE_INFINITY
      clearEscRewind()
      props.sessionCommands.rewind()
      return
    }
    armEscRewind()
  } else if (event.key !== "Escape") {
    lastEscape = Number.NEGATIVE_INFINITY
    clearEscRewind()
  }
  if (event.key === "Tab" && event.shiftKey && plain && props.variant !== "panel" && cycleModes.value.length > 1) {
    event.preventDefault()
    if (!changingMode.value) void cycleMode()
    return
  }
  // Escape closes an open menu first (AppShell); otherwise it stops the run (or skips an active Critic review), as the CLI's Esc interrupts.
  // When an inline interaction prompt (approval/question/plan review) is open, leave Escape alone so the prompt stays intact.
  if (event.key === "Escape" && plain && (props.running || props.criticActive) && !props.prompted && props.stop !== undefined && !props.stopping && !popoverOpen()) {
    event.preventDefault()
    void stop()
    return
  }
  if (event.key === "ArrowUp" && plain && !event.shiftKey && draftEmpty.value && props.pullQueued !== undefined) {
    event.preventDefault()
    const key = props.draftKey
    void props.pullQueued().then((pulled) => {
      if (!composerActive || props.draftKey !== key) return
      if (pulled) {
        forgetRecall()
        void nextTick(() => {
          resize()
          const element = field.value
          element?.focus()
          element?.setSelectionRange(text.value.length, text.value.length)
        })
      } else {
        recall(-1)
      }
    })
    return
  }
  if ((event.key === "ArrowUp" || event.key === "ArrowDown") && plain && !event.shiftKey && recall(event.key === "ArrowUp" ? -1 : 1)) {
    event.preventDefault()
    return
  }
  if (event.key === "Enter" && event.altKey && !event.metaKey && !event.ctrlKey && !event.shiftKey) {
    if (steered.value && canSend.value) {
      event.preventDefault()
      void submit("steer")
    }
    return
  }
  if (event.key === "Enter" && !event.shiftKey && !event.altKey && !event.metaKey && !event.ctrlKey) {
    event.preventDefault()
    void submit()
  }
}

/** Puts `block` at the end of the draft as a paragraph of its own and focuses the field. */
async function insert(block: string): Promise<void> {
  const gap = text.value === "" || text.value.endsWith("\n\n") ? "" : text.value.endsWith("\n") ? "\n" : "\n\n"
  text.value = `${text.value}${gap}${block}`
  forgetRecall()
  await nextTick()
  resize()
  const element = field.value
  element?.focus()
  element?.setSelectionRange(text.value.length, text.value.length)
}

/** Inserts dropped or linked files inline as `@path` mentions at the caret, or at the end when unfocused. */
async function insertMentions(items: readonly FileMention[]): Promise<void> {
  if (items.length === 0) return
  const target = draft.value
  const fresh = items.filter((item, index) => !target.mentions.some((known) => known.label === item.label && known.path === item.path)
    && items.findIndex((other) => other.label === item.label && other.path === item.path) === index)
  if (fresh.length > 0) target.mentions = [...target.mentions, ...fresh]
  const element = field.value
  let start = target.text.length
  let end = target.text.length
  if (focused.value && element !== undefined) {
    start = element.selectionStart
    end = element.selectionEnd
  }
  const labels = items.map((item) => item.label).join(" ")
  const before = target.text.slice(0, start)
  const after = target.text.slice(end)
  const prefix = before !== "" && !/\s$/.test(before) ? " " : ""
  const suffix = after === "" || !/^\s/.test(after) ? " " : ""
  target.text = `${before}${prefix}${labels}${suffix}${after}`
  forgetRecall()
  await nextTick()
  resize()
  const caret = before.length + prefix.length + labels.length + suffix.length
  element?.focus()
  element?.setSelectionRange(caret, caret)
}

function referenceFile(file: { relativePath: string; absolutePath?: string; line?: number }): void {
  const path = file.absolutePath
  if (path === undefined) return
  insertFile({ relativePath: file.relativePath, absolutePath: path, dir: false }, file.line)
}

/** Quotes `message` at the end of the draft (see quote.ts). */
async function quote(message: string): Promise<void> {
  text.value = quoteInto(text.value, message)
  await nextTick()
  resize()
  const element = field.value
  element?.focus()
  element?.setSelectionRange(text.value.length, text.value.length)
}

onMounted(() => { resize(); field.value?.focus() })
/** Opens the mode or model menu, cycles effort, or opens the file chooser, as their shortcuts do. */
function openMenu(menu: "mode" | "model" | "attach" | "cycleEffort"): void {
  if (menu === "mode") modeMenu.value?.open()
  else if (menu === "model") modelMenu.value?.open()
  else if (menu === "cycleEffort") modelMenu.value?.cycleEffort()
  else if (!sending.value && !draft.value.reading) upload.value?.click()
}

async function openSlashCommands(): Promise<void> {
  if (composing.value) return
  if (text.value.trim() === "") {
    text.value = "/"
    dismissed.value = false
    forgetRecall()
  }
  await nextTick()
  resize()
  const element = field.value
  element?.focus()
  element?.setSelectionRange(text.value.length, text.value.length)
}

/** A file drag is a drop target here; text dragged into the field keeps the field's own handling. */
function onDragOver(event: DragEvent): void {
  if (carriesFiles(event)) event.preventDefault()
}

defineExpose({
  focus: () => field.value?.focus(), quote, insert, insertMentions, openMenu, paletteCommands,
  openContext: () => contextMenu.value?.open(),
  /** Runs a command the command palette chose, leaving the draft as it is. */
  runFromPalette: (name: string) => { void runCommand(name, true) },
  /** Files dropped elsewhere on the pane attach here, as a drop on the composer would. */
  attach: (dropped: File[]) => { if (props.attachments) void addFiles(dropped) },
})
</script>

<template>
  <section class="composer-panel" :data-variant="variant ?? 'main'" :aria-label="t('chat.composer')">
    <p v-if="error" class="inline-error" role="alert">{{ error }}</p>
    <div class="composer-surface" :data-shell="shellCommand ? '' : undefined" :data-mode="variant !== 'panel' ? workMode : undefined" @click.self="field?.focus()" @dragover="onDragOver" @drop="onDrop">
      <div v-if="stashed" class="draft-stash-bar" role="region" :aria-label="t('composer.stashLabel')">
        <Archive :size="13" aria-hidden="true" />
        <span class="draft-stash-label">{{ t("composer.stashLabel") }}</span>
        <span class="draft-stash-preview" :title="stashed.text || stashPreview">{{ stashPreview }}</span>
        <span v-if="stashAttachmentCount > 0 && stashed.text.trim() !== ''" class="ui-badge" data-size="sm" data-mono>{{ t("composer.stashAttachments", { count: stashAttachmentCount }, stashAttachmentCount) }}</span>
        <button type="button" class="ui-button draft-stash-action" data-variant="ghost" data-size="xs" :disabled="sending || draft.reading > 0" @mousedown.prevent @click="stashOrPopDraft">{{ t(!hasStashableDraft ? "composer.stashRestore" : "composer.stashSwap") }} <kbd class="ui-kbd">{{ mac ? "⌥S" : "Alt+S" }}</kbd></button>
        <button type="button" class="ui-icon-button" data-variant="ghost" data-size="xs" :aria-label="t('composer.stashDiscard')" v-tooltip="t('composer.stashDiscard')" @mousedown.prevent @click="discardStash"><X aria-hidden="true" /></button>
      </div>
      <div v-if="images.length > 0 || pastes.length > 0 || files.length > 0 || activeMentions.length > 0" class="draft-attachments">
        <span v-for="image in images" :key="image.id" class="draft-chip">
          <button type="button" class="draft-thumb-trigger" :aria-label="t('composer.previewImage')" aria-haspopup="dialog" v-tooltip="t('composer.previewImage')" @click="showImage(image.id)">
            <img :src="image.url" alt="" class="draft-thumb" draggable="false">
          </button>
          <button type="button" class="ui-icon-button" data-variant="ghost" data-size="xs" :aria-label="t('composer.removeAttachment')" @click="removeImage(image.id)"><X aria-hidden="true" /></button>
        </span>
        <span v-for="chip in pasteChips" :key="chip.paste.id" class="draft-chip" :data-warning="chip.warning || undefined" :title="chip.warning ? t('composer.heavyAttachment') : undefined">
          <button type="button" class="draft-paste-trigger" :aria-label="t('composer.previewPastedText', { lines: lineCount(chip.paste.text) })" aria-haspopup="dialog" v-tooltip="t('composer.previewPastedText', { lines: lineCount(chip.paste.text) })" @click="showPaste(chip.paste.id)">{{ t("composer.pastedText", { lines: lineCount(chip.paste.text) }) }}</button>
          <span v-if="chip.tokens > 0" class="draft-chip-meta">~{{ formatTokens(chip.tokens) }}</span>
          <span v-if="chip.costLabel" class="draft-chip-cost">{{ chip.costLabel }}</span>
          <button type="button" class="ui-icon-button" data-variant="ghost" data-size="xs" :aria-label="t('composer.removeAttachment')" @click="removePaste(chip.paste.id)"><X aria-hidden="true" /></button>
        </span>
        <span v-for="chip in fileChips" :key="chip.file.id" class="draft-chip" :data-warning="chip.warning || undefined" :title="chip.warning ? t('composer.heavyAttachment') : chip.file.name">
          <FileText :size="14" aria-hidden="true" />
          <button v-if="chip.file.text !== ''" type="button" class="draft-file-trigger" :aria-label="t('composer.previewFileText', { name: chip.file.name, lines: lineCount(chip.file.text) })" aria-haspopup="dialog" v-tooltip="t('composer.previewFileText', { name: chip.file.name, lines: lineCount(chip.file.text) })" @click="showFile(chip.file.id)">{{ chip.file.name }}</button>
          <span v-else class="draft-file-name">{{ chip.file.name }}</span>
          <span v-if="chip.tokens > 0" class="draft-chip-meta">~{{ formatTokens(chip.tokens) }}</span>
          <span v-if="chip.costLabel" class="draft-chip-cost">{{ chip.costLabel }}</span>
          <button type="button" class="ui-icon-button" data-variant="ghost" data-size="xs" :aria-label="t('composer.removeFile', { name: chip.file.name })" @click="removeFile(chip.file.id)"><X aria-hidden="true" /></button>
        </span>
        <span v-for="chip in activeMentionChips" :key="`mention:${chip.mention.label}:${chip.mention.path}`" class="ui-chip draft-mention-chip" data-mono @click="openMention(chip.mention)">
          <button type="button" class="draft-mention-open" :aria-label="t('composer.openMention', { path: chip.mention.label })" v-tooltip="chip.tooltip" @click.stop="openMention(chip.mention)">
            <FileText :size="12" aria-hidden="true" /><span class="draft-mention-label">{{ chip.mention.label }}</span><span v-if="chip.tokens > 0" class="draft-chip-meta">~{{ formatTokens(chip.tokens) }}</span>
          </button>
          <button type="button" class="ui-chip-remove" :aria-label="t('composer.removeMention', { name: chip.mention.label })" v-tooltip="t('composer.removeMention', { name: chip.mention.label })" @click.stop="removeMention(chip.mention)">
            <X aria-hidden="true" />
          </button>
        </span>
        <button v-if="attachmentTotal >= 3" type="button" class="ui-chip draft-clear-all" :disabled="sending || draft.reading > 0" @click="clearAllAttachmentsWithUndo">
          <span class="draft-clear-count">{{ attachmentTotal }}</span>{{ t("composer.clearAll") }}
        </button>
      </div>
      <p v-if="attachedContextWarning" class="composer-budget-warn" role="status">
        {{ t("composer.mentionTokenBudgetWarn", attachedContextWarning) }}
      </p>
      <p v-if="draft.reading" role="status" class="attachment-status">{{ t("composer.readingFiles") }}</p>
      <div v-if="historySearchOpen" ref="historySearchPopover" :id="historyMenuId" class="command-menu ui-popover history-search-popover" @focusout="onHistoryFocusOut">
        <div class="history-search-head">
          <div class="ui-field-wrap">
            <Search :size="14" aria-hidden="true" />
            <input
              ref="historySearchInput"
              v-model="historySearchQuery"
              class="ui-field"
              data-size="xs"
              type="search"
              role="combobox"
              :aria-controls="`${historyMenuId}-list`"
              aria-expanded="true"
              :placeholder="t('composer.historySearchPlaceholder')"
              :aria-label="t('composer.historySearchPlaceholder')"
              :aria-activedescendant="filteredHistory.length > 0 ? `${historyMenuId}-${historySearchIndex}` : undefined"
              @blur="historyComposing = false"
              @keydown="onHistorySearchKeydown"
              @compositionstart="historyComposing = true"
              @compositionend="historyComposing = false"
            >
          </div>
          <button v-if="hasPinnedPrompts" type="button" class="ui-chip history-pinned-filter" :aria-pressed="historyPinnedOnly" @mousedown.prevent @click="historyPinnedOnly = !historyPinnedOnly"><Pin :size="12" aria-hidden="true" />{{ t("composer.historyPinnedOnly") }}</button>
          <div v-if="sessionHistoryEntries.length > 0 && globalHistoryEntries.length > 0" class="ui-segmented history-scope-toggle" role="group" :aria-label="t('composer.historySearch')">
            <button type="button" :aria-pressed="historyScope === 'session'" @mousedown.prevent @click="historyScope = 'session'">{{ t("composer.historyScopeSession") }}</button>
            <button type="button" :aria-pressed="historyScope === 'all'" @mousedown.prevent @click="historyScope = 'all'">{{ t("composer.historyScopeAll") }}</button>
          </div>
          <button type="button" class="ui-icon-button" data-variant="ghost" data-size="xs" :aria-label="t('common.close')" @click="closeHistorySearch(true)"><X aria-hidden="true" /></button>
        </div>
        <div :id="`${historyMenuId}-list`" class="history-search-list" role="grid" :aria-label="t('composer.historySearch')">
          <div
            v-for="(entry, index) in filteredHistory"
            :id="`${historyMenuId}-${index}`"
            :key="entry.key"
            class="history-search-row"
            role="row"
            :aria-selected="index === historySearchIndex"
            :data-highlighted="index === historySearchIndex ? '' : undefined"
            @mouseenter="historySearchIndex = index"
          >
            <div class="history-search-cell" role="gridcell">
              <button
                type="button"
                class="ui-menu-item history-search-item"
                :data-highlighted="index === historySearchIndex ? '' : undefined"
                @mousedown.prevent
                @click.stop="applyHistoryEntry(entry, false)"
              >
                <span class="history-search-text">
                  <template v-for="(part, partIndex) in historyHighlightParts(entry.text)" :key="partIndex">
                    <mark v-if="part.hit" class="history-search-hit">{{ part.text }}</mark>
                    <template v-else>{{ part.text }}</template>
                  </template>
                </span>
                <span class="history-search-meta">
                  <span v-if="historyScope === 'all' && entry.workspace" class="ui-badge history-search-workspace" data-size="sm">{{ entry.workspace }}</span>
                  <span class="ui-badge" data-size="sm" data-mono>#{{ entry.order }}</span>
                  <span v-if="entry.lines > 1" class="ui-badge" data-size="sm" data-mono>{{ t("composer.historySearchLines", { count: entry.lines }) }}</span>
                </span>
              </button>
            </div>
            <div class="history-pin-cell" role="gridcell">
              <button
                type="button"
                class="ui-icon-button history-pin-btn"
                data-variant="ghost"
                data-size="xs"
                :aria-pressed="entry.pinned === true"
                :aria-label="t(entry.pinned ? 'composer.historyUnpin' : 'composer.historyPin')"
                v-tooltip="t(entry.pinned ? 'composer.historyUnpin' : 'composer.historyPin')"
                @mousedown.prevent
                @click.stop="toggleHistoryPin(entry)"
              >
                <Pin :size="12" aria-hidden="true" />
              </button>
            </div>
          </div>
          <p v-if="filteredHistory.length === 0" class="mention-status" role="status">{{ t("composer.historySearchEmpty") }}</p>
        </div>
        <div class="cc-choice-footer composer-popover-footer" aria-hidden="true">
          <span class="cc-choice-hint"><kbd class="ui-kbd">↑</kbd><kbd class="ui-kbd">↓</kbd>{{ t("quickReply.keys.navigate") }}</span>
          <span class="cc-choice-hint"><kbd class="ui-kbd">↵</kbd>{{ t("composer.keyReplace") }}</span>
          <span class="cc-choice-hint"><kbd class="ui-kbd">Tab</kbd>{{ t("composer.keyAppend") }}</span>
          <span class="cc-choice-hint"><kbd class="ui-kbd">Esc</kbd>{{ t("composer.keyRestore") }}</span>
        </div>
      </div>
      <div v-if="menuOpen" :id="menuId" class="command-menu ui-popover" role="listbox" :aria-label="t('composer.commands')">
        <template v-for="(command, index) in matches" :key="`${command.category}:${command.name}`">
          <div v-if="index === 0 || matches[index - 1]?.category !== command.category" class="command-group-head">
            <span class="command-group-title">{{ t(`composer.category.${command.category}`) }}</span>
            <span v-if="command.category === 'recent'" class="command-group-hint" aria-hidden="true"><kbd class="ui-kbd">Tab</kbd><span>·</span><kbd class="ui-kbd">Enter</kbd></span>
          </div>
          <button
            :id="`${menuId}-${index}`"
            type="button"
            role="option"
            class="ui-menu-item command-item"
            :aria-selected="index === activeIndex"
            :data-highlighted="index === activeIndex ? '' : undefined"
            @mousedown.prevent
            @mouseenter="activeIndex = index"
            @click.stop="runMenuEntry(command)"
          >
            <span class="command-name">/<template v-for="(part, partIndex) in highlightParts(command.name, commandQueryText)" :key="partIndex"><mark v-if="part.hit" class="menu-match">{{ part.text }}</mark><template v-else>{{ part.text }}</template></template><span v-if="command.category !== 'skill' && COMMAND_ARGUMENTS[command.name] !== undefined" class="command-argument">{{ ` ${COMMAND_ARGUMENTS[command.name]}` }}</span><span v-else-if="command.category === 'skill' && command.argument" class="command-argument">{{ ` ${command.argument}` }}</span></span>
            <span class="command-description"><template v-for="(part, partIndex) in highlightParts(commandDescription(command), commandQueryText)" :key="partIndex"><mark v-if="part.hit" class="menu-match">{{ part.text }}</mark><template v-else>{{ part.text }}</template></template></span>
            <kbd v-if="command.category !== 'skill' && commandShortcut(command.name) !== undefined" class="ui-kbd command-shortcut">{{ commandShortcut(command.name) }}</kbd>
            <CornerDownLeft v-else :size="12" class="menu-enter-hint command-shortcut" aria-hidden="true" />
          </button>
        </template>
        <div class="cc-choice-footer composer-popover-footer" aria-hidden="true">
          <span class="cc-choice-hint"><kbd class="ui-kbd">↑</kbd><kbd class="ui-kbd">↓</kbd>{{ t("quickReply.keys.navigate") }}</span>
          <span class="cc-choice-hint"><kbd class="ui-kbd">Tab</kbd>{{ t("composer.keyComplete") }}</span>
          <span class="cc-choice-hint"><kbd class="ui-kbd">↵</kbd>{{ t("quickReply.keys.pick") }}</span>
          <span class="cc-choice-hint"><kbd class="ui-kbd">Esc</kbd>{{ t("composer.keyClose") }}</span>
        </div>
      </div>
      <div v-if="argMenuOpen && argParsed" :id="argMenuId" class="command-menu ui-popover" role="listbox" :aria-label="t('composer.commandArgHeading', { command: argParsed.command })">
        <div class="command-group-head">
          <span class="command-group-title">{{ t("composer.commandArgHeading", { command: argParsed.command }) }}</span>
          <span class="command-group-hint" aria-hidden="true"><kbd class="ui-kbd">Tab</kbd><span>·</span><kbd class="ui-kbd">Enter</kbd></span>
        </div>
        <button
          v-for="(option, index) in argOptions"
          :id="`${argMenuId}-${index}`"
          :key="option.value"
          type="button"
          role="option"
          class="ui-menu-item command-item"
          :aria-selected="index === argActiveIndex"
          :data-highlighted="index === argActiveIndex ? '' : undefined"
          @mousedown.prevent
          @mouseenter="argActiveIndex = index"
          @click.stop="applyArgOption(option, true)"
        >
          <span class="command-name"><template v-for="(part, partIndex) in highlightParts(option.label, argParsed.query)" :key="partIndex"><mark v-if="part.hit" class="menu-match">{{ part.text }}</mark><template v-else>{{ part.text }}</template></template></span>
          <span v-if="option.description" class="command-description">{{ option.description }}</span>
          <Check v-if="option.active" :size="13" class="command-shortcut" aria-hidden="true" />
          <CornerDownLeft v-else :size="12" class="menu-enter-hint command-shortcut" aria-hidden="true" />
        </button>
        <div class="cc-choice-footer composer-popover-footer" aria-hidden="true">
          <span class="cc-choice-hint"><kbd class="ui-kbd">↑</kbd><kbd class="ui-kbd">↓</kbd>{{ t("quickReply.keys.navigate") }}</span>
          <span class="cc-choice-hint"><kbd class="ui-kbd">Tab</kbd>{{ t("composer.keyComplete") }}</span>
          <span class="cc-choice-hint"><kbd class="ui-kbd">↵</kbd>{{ t("quickReply.keys.pick") }}</span>
          <span class="cc-choice-hint"><kbd class="ui-kbd">Esc</kbd>{{ t("composer.keyClose") }}</span>
        </div>
      </div>
      <div v-if="mentionShown" :id="mentionMenuId" class="command-menu ui-popover" role="listbox" :aria-label="t('composer.files')">
        <div v-if="mentionSymbolParsed !== undefined" class="mention-header">
          <span class="ui-badge mention-range-badge" data-tone="primary" data-size="sm">{{ t("composer.mentionSymbol") }}</span>
          <span class="mention-header-path">{{ t("composer.mentionSymbolsIn", { path: mentionSymbolParsed.path }) }}</span>
        </div>
        <div v-else-if="mentionRange !== undefined" class="mention-header">
          <span class="ui-badge mention-range-badge" data-tone="primary" data-size="sm" data-mono :aria-label="t('composer.mentionLineRange', { range: mentionRangeLabel })">{{ mentionRangeLabel }}</span>
          <span class="mention-header-path">{{ mentionQueryPath }}</span>
        </div>
        <p v-if="mentionSearching && candidates.length > 0" class="mention-searching-row" role="status">
          <LoaderCircle :size="12" class="is-spinning" aria-hidden="true" />
          <span>{{ t("composer.searchingFiles") }}</span>
        </p>
        <div
          v-for="(candidate, index) in candidates"
          :key="candidate.absolutePath"
          class="mention-entry"
          :data-highlighted="index === candidateActive || undefined"
          @mousedown.prevent
          @mouseenter="candidateActive = index"
          @click.stop="acceptCandidate(candidate)"
        >
          <span class="mention-icon" aria-hidden="true">
            <Code2 v-if="candidate.symbol" :size="14" />
            <Sparkles v-else-if="isSmartCandidate(candidate)" :size="14" />
            <Folder v-else-if="candidate.dir" :size="14" />
            <FileText v-else :size="14" />
          </span>
          <button
            :id="`${mentionMenuId}-${index}`"
            type="button"
            role="option"
            class="ui-menu-item mention-item"
            :aria-selected="index === candidateActive"
            :data-highlighted="index === candidateActive ? '' : undefined"
            @mousedown.prevent
            @click.stop="acceptCandidate(candidate)"
          >
            <template v-if="candidate.symbol">
              <span class="mention-path"><span class="mention-base"><template v-for="(part, partIndex) in highlightParts(candidate.symbol.name, mentionQueryPath)" :key="partIndex"><mark v-if="part.hit" class="menu-match">{{ part.text }}</mark><template v-else>{{ part.text }}</template></template></span></span>
              <span class="ui-badge mention-badge" data-size="sm" data-mono>L{{ candidate.symbol.startLine }}–L{{ candidate.symbol.endLine }}</span>
              <span class="ui-badge mention-badge" data-size="sm" data-tone="primary">{{ candidate.symbol.kind }}</span>
            </template>
            <template v-else>
              <span class="mention-path"><span v-if="candidate.relativePath.includes('/')" class="mention-dir"><template v-for="(part, partIndex) in highlightParts(candidate.relativePath.slice(0, candidate.relativePath.lastIndexOf('/') + 1), mentionQueryPath)" :key="partIndex"><mark v-if="part.hit" class="menu-match">{{ part.text }}</mark><template v-else>{{ part.text }}</template></template></span><span class="mention-base"><template v-for="(part, partIndex) in highlightParts(candidate.relativePath.includes('/') ? candidate.relativePath.slice(candidate.relativePath.lastIndexOf('/') + 1) : candidate.relativePath, mentionQueryPath)" :key="partIndex"><mark v-if="part.hit" class="menu-match">{{ part.text }}</mark><template v-else>{{ part.text }}</template></template><template v-if="candidate.dir">/</template></span></span>
              <span v-if="smartContextDescription(candidate)" class="mention-smart-desc">{{ smartContextDescription(candidate) }}</span>
              <span v-if="candidate.badge" class="ui-badge mention-badge" data-size="sm" :data-tone="candidate.badge === 'changed' ? 'warning' : 'primary'">{{ t(candidate.badge === "open" ? "composer.mentionOpen" : candidate.badge === "changed" ? "composer.mentionChanged" : "composer.mentionContext") }}</span>
            </template>
          </button>
          <CornerDownLeft :size="12" class="menu-enter-hint mention-enter-hint" aria-hidden="true" />
        </div>
        <p v-if="candidates.length === 0" class="mention-status" role="status">{{ t(mentionSearching ? "composer.searchingFiles" : mentionSymbolParsed !== undefined ? "composer.mentionNoSymbols" : "composer.noFiles") }}</p>
        <div v-if="candidates.length > 0" class="cc-choice-footer composer-popover-footer" aria-hidden="true">
          <span class="cc-choice-hint"><kbd class="ui-kbd">↑</kbd><kbd class="ui-kbd">↓</kbd>{{ t("quickReply.keys.navigate") }}</span>
          <span class="cc-choice-hint"><kbd class="ui-kbd">↵</kbd>{{ t("composer.keyInsert") }}</span>
          <span class="cc-choice-hint"><kbd class="ui-kbd">Esc</kbd>{{ t("composer.keyClose") }}</span>
        </div>
      </div>
      <div v-if="shellCommand" class="composer-shell-hint composer-shell-bar">
        <span class="ui-badge" data-tone="info"><SquareTerminal :size="13" aria-hidden="true" />{{ t(shellCommand.mode === "private" ? "composer.shellPrivate" : "composer.shellRecord") }}</span>
        <div class="composer-shell-controls">
          <div class="ui-segmented composer-shell-switch" role="group" :aria-label="t('composer.shellModeEntry')">
            <button type="button" :aria-pressed="shellCommand.mode === 'record'" @mousedown.prevent @click="setShellMode('record')">{{ t("composer.shellModeShare") }}</button>
            <button type="button" :aria-pressed="shellCommand.mode === 'private'" @mousedown.prevent @click="setShellMode('private')">{{ t("composer.shellModeLocal") }}</button>
          </div>
          <button type="button" class="ui-icon-button" data-variant="ghost" data-size="xs" :aria-label="t('composer.shellModeExit')" v-tooltip="t('composer.shellModeExit')" @mousedown.prevent @click="exitShellMode"><X aria-hidden="true" /></button>
        </div>
      </div>
      <p v-else-if="tokenTarget !== undefined" class="composer-shell-hint"><span class="ui-badge" data-tone="info" :title="t('budget.hint')"><Gauge :size="13" aria-hidden="true" />{{ t("budget.composerHint", { target: formatTokens(tokenTarget) }) }}</span></p>
      <div class="composer-input-row">
        <div class="composer-field">
          <textarea
            ref="field"
            v-model="text"
            class="composer-input"
            rows="1"
            :placeholder="inputPlaceholder"
            :data-offer="offer ? '' : undefined"
            :aria-label="placeholder ?? t('composer.sendMessage')"
            :aria-controls="menuOpen ? menuId : argMenuOpen ? argMenuId : mentionShown ? mentionMenuId : undefined"
            :aria-expanded="menuOpen || argMenuOpen || mentionShown"
            :aria-activedescendant="menuOpen ? `${menuId}-${activeIndex}` : argMenuOpen ? `${argMenuId}-${argActiveIndex}` : mentionShown && candidates.length > 0 ? `${mentionMenuId}-${candidateActive}` : undefined"
            @input="resize(); updateMention()"
            @keydown="onKeydown"
            @keyup="updateMention"
            @click="updateMention"
            @paste="onPaste"
            @focus="focused = true"
            @blur="focused = false; composing = false; lastEscape = Number.NEGATIVE_INFINITY; clearEscRewind()"
            @compositionstart="composing = true"
            @compositionend="composing = false"
          />
          <span v-if="offer" class="composer-offer" aria-hidden="true">{{ offer.text }}</span>
        </div>
        <button v-if="offer" type="button" class="composer-suggestion-key" :aria-label="t('composer.useSuggestion')" v-tooltip="t('composer.useSuggestion')" @mousedown.prevent @click="acceptSuggestion"><kbd class="ui-kbd">Tab</kbd></button>
      </div>
      <p v-if="escRewindArmed" class="composer-rewind-hint" role="status">
        <kbd class="ui-kbd">Esc</kbd>
        <span>{{ t("composer.escRewindHint") }}</span>
      </p>
      <p v-else-if="runningHint && (!draftEmpty || offer !== undefined)" class="composer-running-hint" aria-hidden="true">
        <span class="cc-choice-hint"><kbd class="ui-kbd">↵</kbd>{{ t("composer.keyQueue") }}</span>
        <span v-if="steered" class="cc-choice-hint"><kbd class="ui-kbd">{{ mac ? "⌥↵" : "Alt+↵" }}</kbd>{{ t("composer.keySteer") }}</span>
        <span v-if="showStop && !prompted" class="cc-choice-hint"><kbd class="ui-kbd">Esc</kbd>{{ t("composer.keyStop") }}</span>
      </p>
      <div class="composer-controls" role="toolbar" :aria-label="t('composer.controls')">
        <div class="composer-controls-start">
          <input v-if="attachments" ref="upload" type="file" class="sr-only" tabindex="-1" :aria-label="t('composer.attachFiles')" :accept="FILE_ACCEPT" multiple @change="chooseFiles" />
          <RowActionMenu v-if="attachments || searchFiles || shell !== undefined" :label="t('composer.add')" :icon="Plus">
            <template #trigger="{ open, expanded }">
              <button type="button" class="ui-icon-button composer-add" data-variant="ghost" data-size="md" :aria-label="t('composer.add')" aria-haspopup="dialog" :aria-expanded="expanded" v-tooltip="t('composer.add')" @click.stop="open($event.currentTarget as HTMLElement)"><Plus aria-hidden="true" /></button>
            </template>
            <button v-if="attachments" type="button" class="ui-menu-item" :disabled="sending || !!draft.reading" @click="upload?.click()"><Paperclip aria-hidden="true" />{{ t("composer.attachFiles") }}</button>
            <button v-if="searchFiles" type="button" class="ui-menu-item" @click="fileDialog?.open()"><FileSearch aria-hidden="true" />{{ t("composer.workspaceFiles") }}</button>
            <button v-if="shell !== undefined" type="button" class="ui-menu-item" @click="enterShellMode"><SquareTerminal aria-hidden="true" /><span>{{ t("composer.shellModeEntry") }}</span><kbd class="ui-kbd ui-menu-meta">!</kbd></button>
            <hr class="ui-menu-separator">
            <button type="button" class="ui-menu-item" @click="openSlashCommands"><SquareSlash aria-hidden="true" /><span>{{ t("composer.slashCommands") }}</span><kbd class="ui-kbd ui-menu-meta">/</kbd></button>
            <button type="button" class="ui-menu-item" @click="ui.shortcutsOpen = true"><Keyboard aria-hidden="true" /><span>{{ t("composer.keyboardShortcuts") }}</span><kbd class="ui-kbd ui-menu-meta">{{ shortcutsKey }}</kbd></button>
          </RowActionMenu>
          <ComposerModeMenu v-if="workModes.length && variant !== 'panel'" ref="modeMenu" :modes="workModes" :current="workMode" :policy="permission?.policy" :disabled="changingMode" @select="onMode" />
          <button v-if="hasAnyHistory" type="button" class="ui-icon-button composer-history-trigger" data-variant="ghost" data-size="sm" :aria-label="t('composer.historySearch')" v-tooltip="{ text: t('composer.historySearch'), keys: 'Ctrl+R' }" @click="openHistorySearch">
            <History aria-hidden="true" />
          </button>
        </div>
        <div class="composer-controls-end">
          <button v-if="showExpandButton" type="button" class="ui-icon-button composer-expand-trigger" data-variant="ghost" data-size="sm" :aria-label="t('composer.expandDraft')" v-tooltip="{ text: t('composer.expandDraft'), keys: 'Ctrl+G' }" @click="openExpandedEditor">
            <Maximize2 aria-hidden="true" />
          </button>
          <button v-if="hasStashableDraft" type="button" class="ui-icon-button composer-stash-trigger" data-variant="ghost" data-size="sm" :disabled="sending || draft.reading > 0" :aria-label="t('composer.stashDraft')" v-tooltip="{ text: t('composer.stashDraft'), keys: mac ? '⌥S' : 'Alt+S' }" @click="stashOrPopDraft">
            <Archive aria-hidden="true" />
          </button>
          <button v-if="canClearDraft" type="button" class="ui-icon-button composer-clear-draft" data-variant="ghost" data-size="sm" :disabled="sending || draft.reading > 0" :aria-label="t('composer.clearDraft')" v-tooltip="t('composer.clearDraft')" @click="clearDraftWithUndo">
            <Eraser aria-hidden="true" />
          </button>
          <span v-if="draftTextChars >= 400 || draftAttachmentCount > 0 || draftTokens >= 4000" class="ui-badge composer-draft-tokens" data-size="sm" data-mono :data-tone="draftTokenWarning ? 'warning' : undefined" v-tooltip="draftTokenHintText">{{ draftTokensText }}</span>
          <div v-if="(usageSummary && sessionId) || (contextShown && contextUsage) || compactChipVisible" class="composer-telemetry">
            <details v-if="usageSummary && sessionId" ref="usageDetails" class="composer-popover usage-menu" @toggle="onUsageToggle" @keydown.esc="dismissUsage">
              <summary class="ui-button usage-chip" data-variant="ghost" data-size="xs" aria-haspopup="dialog" :aria-label="usageSummary.text" :data-tone="usageSummary.tone" v-tooltip="usageSummary.tooltip"><span class="usage-chip-text">{{ usageSummary.text }}</span></summary>
              <div ref="usageContent" class="composer-popover-content is-end ui-popover usage-popover" :style="usageContentStyle" data-width="lg" role="dialog" :aria-label="t('usage.session')">
                <SessionUsageReport v-if="usageOpen" :session-id="sessionId" @jumped="closeUsage" />
              </div>
            </details>
            <ComposerContextMenu v-if="contextShown && contextUsage" ref="contextMenu" :model="model" :usage="contextUsage" :running="running" :actions="contextActions" :draft-tokens="draftTokens" :service-tier="serviceTier" :on-switch-tier="selectServiceTier === undefined ? undefined : onContextSwitchTier" />
            <button v-if="compactChipVisible" type="button" class="ui-chip composer-compact-chip" :disabled="compactingContext" :aria-busy="compactingContext" v-tooltip="t('context.compact')" @click.stop="compactContextNow">{{ t("composer.compactChip") }}</button>
          </div>
          <span v-if="variant !== 'panel' && ((usageSummary && sessionId) || (contextShown && contextUsage) || compactChipVisible)" class="composer-divider" role="separator" aria-orientation="vertical" aria-hidden="true" />
          <ComposerModelMenu v-if="variant !== 'panel'" ref="modelMenu" :model="model" :selectable="modelSelectable" :disabled="changingModel || changingEffort || changingServiceTier" :effort="reasoningEffort" :effort-selectable="selectEffort !== undefined" :service-tier="serviceTier" :service-tier-selectable="selectServiceTier !== undefined" @select="onModel" @effort="onEffort" @service-tier="onServiceTier" />
          <button v-if="showStop" class="ui-icon-button composer-stop" data-variant="contrast" data-size="md" type="button" :aria-label="t('composer.stopResponse')" v-tooltip="prompted ? t('composer.stopResponse') : { text: t('composer.stopResponse'), keys: 'Esc' }" :disabled="stopping" @click.stop="stop()">
            <Square fill="currentColor" aria-hidden="true" />
          </button>
          <button v-if="showSteer" class="ui-button composer-steer composer-action" data-variant="secondary" data-size="md" type="button" :aria-label="t('composer.steerNow')" v-tooltip="{ text: t('composer.keySteer'), keys: mac ? '⌥↵' : 'Alt+↵' }" :disabled="!canSend" @click.stop="submit('steer')">
            <CornerDownRight aria-hidden="true" /><span class="composer-action-label">{{ t("composer.steer") }}</span>
          </button>
          <button v-if="showSend" :class="showSteer ? 'ui-button composer-action composer-send' : 'ui-icon-button composer-send'" data-variant="primary" data-size="md" type="button" :aria-label="t(steered ? 'composer.queue' : 'composer.send')" v-tooltip="t(steered ? 'composer.queueHint' : 'composer.send')" :disabled="!canSend" @click.stop="submit()">
            <ArrowUp :stroke-width="2.25" aria-hidden="true" /><span v-if="showSteer" class="composer-action-label">{{ t("composer.queueShort") }}</span>
          </button>
        </div>
      </div>
    </div>
    <span class="sr-only" role="status" aria-live="polite">{{ announcement }}</span>
    <div v-if="$slots.status" class="composer-statusbar">
      <div class="composer-status-start"><slot name="status" /></div>
    </div>
  </section>
  <ImagePreviewDialog ref="imagePreview" :label="t('composer.previewImage')" :alt="t('composer.imageAttachment')" @close="previewId = undefined" />
  <dialog ref="pasteDialog" class="ui-dialog paste-preview" data-size="lg" :aria-labelledby="pasteDialogId" @cancel="pasteIme.cancel($event, closePaste)" @compositionstart="pasteIme.onCompositionStart" @compositionend="pasteIme.onCompositionEnd" @close="pasteClosed" @click="onPasteBackdrop" @keydown.esc.stop>
    <header class="ui-dialog-header">
      <div>
        <h2 :id="pasteDialogId" class="ui-dialog-title">{{ previewFile ? previewFile.name : t("composer.pastedTextPreview") }}</h2>
        <p v-if="previewPasteMeta" class="ui-dialog-description">{{ t("composer.pastePreviewMeta", previewPasteMeta) }}</p>
      </div>
      <div v-if="previewPaste" class="ui-segmented paste-preview-modes" role="group" :aria-label="t('composer.pasteMode')">
        <button type="button" :aria-pressed="pasteMode === 'preview'" @click="setPasteMode('preview')">{{ t("composer.pastePreview") }}</button>
        <button type="button" :aria-pressed="pasteMode === 'edit'" @click="setPasteMode('edit')">{{ t("composer.pasteEdit") }}</button>
      </div>
      <button type="button" class="ui-icon-button ui-dialog-close" data-variant="ghost" data-size="sm" :aria-label="t('common.close')" @click="closePaste"><X aria-hidden="true" /></button>
    </header>
    <div v-if="previewPaste || previewFile" class="paste-preview-body">
      <textarea v-if="pasteMode === 'edit'" ref="pasteEditor" v-model="pasteDraft" class="ui-field paste-preview-editor" data-mono rows="12" spellcheck="false" :aria-label="t('composer.pasteEditLabel')" @compositionstart="pasteIme.onCompositionStart" @compositionend="pasteIme.onCompositionEnd" />
      <pre v-else class="paste-preview-text" tabindex="0">{{ pasteBodyText }}</pre>
    </div>
    <footer class="ui-dialog-footer">
      <button v-if="previewPaste" type="button" class="ui-button paste-preview-delete" data-variant="danger-ghost" @click="deletePaste(previewPaste)">{{ t("composer.deletePaste") }}</button>
      <button v-if="(previewPaste || previewFile) && pasteMode !== 'edit' && previewLineCount > 100" type="button" class="ui-button paste-preview-trim" data-variant="secondary" @click="keepLastPreviewLines(80)">{{ t("composer.keepLastLines", { count: 80 }) }}</button>
      <button v-if="previewPaste || previewFile" type="button" class="ui-button paste-preview-copy" data-variant="secondary" :disabled="!pasteBodyText" @click="copyPasteText"><Check v-if="pasteCopied" aria-hidden="true" /><Copy v-else aria-hidden="true" />{{ t(pasteCopied ? "common.copied" : "common.copy") }}</button>
      <button type="button" class="ui-button" data-variant="secondary" @click="closePaste">{{ t("common.close") }}</button>
      <button v-if="previewPaste && pasteMode === 'edit'" type="button" class="ui-button" data-variant="primary" :disabled="pasteDraft.trim() === ''" @click="savePasteEdit(previewPaste)">{{ t("common.save") }}</button>
      <button v-else-if="previewPaste" type="button" class="ui-button" data-variant="primary" @click="expandPaste(previewPaste)">{{ t("composer.expandPaste") }}</button>
    </footer>
  </dialog>
  <dialog ref="expandDialog" class="ui-dialog composer-expand-dialog" data-size="lg" :aria-labelledby="expandDialogId" @cancel="expandIme.cancel($event, () => closeExpandedEditor())" @compositionstart="expandIme.onCompositionStart" @compositionend="expandIme.onCompositionEnd" @click="onExpandBackdrop" @keydown="onExpandKeydown" @keydown.esc.stop>
    <header class="ui-dialog-header">
      <div>
        <h2 :id="expandDialogId" class="ui-dialog-title">{{ t("composer.expandedEditorTitle") }}</h2>
        <p class="ui-dialog-description">{{ t("composer.expandedEditorStats", { lines: draftLineCount, chars: text.length }) }}<template v-if="draftTokens > 0"> · {{ draftTokensText }}</template></p>
      </div>
      <div class="composer-expand-header-actions">
        <button type="button" class="ui-chip" :aria-pressed="expandMono" @mousedown.prevent @click="expandMono = !expandMono">{{ t("composer.expandedEditorMono") }}</button>
        <button type="button" class="ui-icon-button ui-dialog-close" data-variant="ghost" data-size="sm" :aria-label="t('composer.expandedEditorCollapse')" @click="closeExpandedEditor()"><X aria-hidden="true" /></button>
      </div>
    </header>
    <div class="composer-expand-body">
      <textarea
        ref="expandField"
        v-model="text"
        class="ui-field composer-expand-input"
        :data-mono="expandMono ? '' : undefined"
        rows="16"
        :placeholder="placeholder ?? t('composer.sendMessage')"
        :aria-label="t('composer.expandedEditorTitle')"
        @compositionstart="expandIme.onCompositionStart"
        @compositionend="expandIme.onCompositionEnd"
        @blur="expandIme.composing.value = false"
      />
    </div>
    <footer class="ui-dialog-footer">
      <button type="button" class="ui-button" data-variant="secondary" @click="closeExpandedEditor()">{{ t("composer.expandedEditorCollapse") }} <kbd class="ui-kbd">Esc</kbd></button>
      <button type="button" class="ui-button" data-variant="primary" :disabled="!canSend" @click="closeExpandedEditor(false); void submit()">{{ t(steered ? "composer.queue" : "composer.send") }} <kbd class="ui-kbd">{{ mac ? "⌘↵" : "Ctrl+↵" }}</kbd></button>
    </footer>
  </dialog>
  <WorkspaceFileDialog v-if="searchFiles" ref="fileDialog" :session-id="sessionId" :search="searchFiles" :root="dialogRoot" :show-reference-hint="false" @select="insertFile" @reference="referenceFile" />
</template>

<style scoped>
.draft-file-name { max-width: 220px; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.draft-file-trigger { display: inline-flex; min-width: 0; max-width: 220px; align-items: center; overflow: hidden; padding: 2px 4px; border: 0; border-radius: var(--control-xs-radius); background: none; color: inherit; font: inherit; line-height: 1.2; text-overflow: ellipsis; white-space: nowrap; cursor: pointer; transition: color var(--duration-hover) ease; }
.draft-file-trigger:hover { color: var(--primary-ink); }
.draft-file-trigger:focus-visible { outline: none; box-shadow: var(--focus-ring); }
.attachment-status { padding: var(--space-2); color: var(--muted-foreground); font-size: var(--text-sm); }
.composer-budget-warn { margin: 0 0 var(--space-1); padding: 4px var(--space-2); border: 1px solid color-mix(in oklab, var(--warning) 36%, var(--border)); border-radius: var(--control-sm-radius); background: var(--warning-soft); color: color-mix(in oklab, var(--warning) 80%, var(--foreground)); font-size: var(--text-xs); line-height: 1.35; }
.composer-input { display: block; width: 100%; min-width: 0; flex: 1; min-height: 38px; max-height: 300px; resize: none; padding: 0; border: 0; background: transparent; color: var(--foreground); font: var(--text-base)/var(--leading-normal) var(--font-sans); outline: none; }
.composer-input::placeholder { color: color-mix(in oklab, var(--muted-foreground) 85%, transparent); }
.composer-field { position: relative; display: flex; flex: 1; min-width: 0; }
/* The offer is drawn over the field so it can end in an ellipsis, which a textarea's placeholder cannot; the placeholder keeps it for assistive technology. */
.composer-input[data-offer] { overflow: hidden; white-space: nowrap; }
.composer-input[data-offer]::placeholder { color: transparent; }
.composer-offer { position: absolute; inset: 0; overflow: hidden; color: var(--muted-foreground); font: var(--text-base)/var(--leading-normal) var(--font-sans); white-space: nowrap; text-overflow: ellipsis; pointer-events: none; }
.composer-suggestion-key { display: inline-flex; flex: none; align-self: center; padding: 0; border: 0; border-radius: var(--control-xs-radius); background: none; cursor: pointer; transition: transform var(--duration-press) var(--ease-out); }
.composer-suggestion-key:active { transform: scale(.96); }
.composer-suggestion-key:focus-visible { box-shadow: var(--focus-ring); }
.composer-add { border-radius: var(--radius-pill); color: var(--muted-foreground); }
.composer-add > svg { width: 16px; height: 16px; }
.composer-history-trigger { border-radius: var(--radius-pill); color: var(--muted-foreground); }
.composer-panel[data-variant="panel"] { padding: var(--space-2) var(--space-3) var(--space-3); }
.composer-panel[data-variant="panel"] .composer-surface { padding: 8px 8px 6px 12px; border-radius: var(--radius-xl); }
.composer-panel[data-variant="panel"] .composer-input { min-height: 44px; }
.command-menu { position: absolute; bottom: calc(100% + var(--space-2)); left: 0; width: 100%; max-width: none; max-height: min(320px, 50dvh); overflow-y: auto; transform-origin: bottom left; --popover-enter-y: 4px; }
.command-item { display: grid; grid-template-columns: clamp(136px, 32%, 210px) minmax(0, 1fr) auto; align-items: center; gap: var(--space-2); }
.command-shortcut { justify-self: end; }
.command-description { color: var(--muted-foreground); }
.command-group-head { display: flex; align-items: center; justify-content: space-between; gap: var(--space-2); padding: var(--space-2) var(--space-2) 2px; color: var(--muted-foreground); font-size: var(--text-2xs); font-weight: var(--weight-medium); letter-spacing: .04em; text-transform: uppercase; }
.command-group-head:first-child { padding-top: var(--space-1); }
.command-group-hint { display: inline-flex; align-items: center; gap: 3px; font-weight: var(--weight-regular); letter-spacing: 0; text-transform: none; }
.command-group-hint .ui-kbd { height: 16px; min-width: 16px; padding: 0 4px; }
.menu-match { padding: 0 1px; border-radius: 2px; background: var(--primary-soft); color: var(--primary-ink); }
.command-name { font-family: var(--font-mono); font-weight: var(--weight-medium); }
.command-name, .command-description { min-width: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.command-argument { color: var(--muted-foreground); font-size: var(--text-xs); font-weight: var(--weight-regular); }
.usage-menu { flex: none; }
.usage-chip { min-width: 0; max-width: 220px; padding-inline: 6px; border-radius: var(--radius-pill); color: var(--muted-foreground); font-family: var(--font-mono); font-size: var(--text-xs); font-weight: var(--weight-regular); font-variant-numeric: tabular-nums; }
.usage-chip-text { min-width: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.usage-chip[data-tone="warning"] { color: color-mix(in oklab, var(--warning) 78%, var(--foreground)); }
.usage-chip[data-tone="danger"] { color: var(--danger); }
.mention-smart-desc { margin-left: var(--space-2); color: var(--muted-foreground); font-size: var(--text-xs); overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.history-scope-toggle { flex: none; }
.history-search-workspace { max-width: 110px; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.usage-popover { display: grid; max-height: min(520px, 70dvh); overflow-y: auto; padding: var(--space-3) var(--space-4) var(--space-4); }
.mention-entry { display: flex; min-width: 0; align-items: center; border-radius: var(--control-md-radius); cursor: pointer; transition: background-color var(--duration-hover) ease; }
.mention-entry:hover, .mention-entry[data-highlighted] { background: var(--hover); }
.mention-entry .mention-item { display: flex; width: auto; min-width: 0; flex: 1; align-items: center; gap: var(--space-2); padding-left: 0; }
.mention-entry .mention-item:is(:hover, [data-highlighted]) { background: transparent; }
.mention-icon { display: inline-flex; width: var(--control-md); height: var(--control-md); flex: none; align-items: center; justify-content: center; color: var(--muted-foreground); pointer-events: none; }
.mention-entry:is(:hover, [data-highlighted]) .mention-icon { color: var(--primary-ink); }
.mention-header { display: flex; min-width: 0; align-items: center; gap: var(--space-2); padding: var(--space-1) var(--space-3) var(--space-2); border-bottom: 1px solid var(--border); color: var(--muted-foreground); font-size: var(--text-xs); }
.mention-range-badge { flex: none; background: var(--primary-soft); color: var(--primary-ink); font-family: var(--font-mono); }
.mention-header-path { min-width: 0; overflow: hidden; font-family: var(--font-mono); text-overflow: ellipsis; white-space: nowrap; }
.mention-path { display: inline-flex; min-width: 0; flex: 1; align-items: baseline; overflow: hidden; font-family: var(--font-mono); }
.mention-dir { min-width: 0; flex: 0 1 auto; overflow: hidden; color: var(--muted-foreground); font-size: var(--text-xs); text-overflow: ellipsis; white-space: nowrap; }
.mention-base { flex: 0 0 auto; color: var(--foreground); font-weight: var(--weight-medium); white-space: nowrap; }
.mention-badge { flex: none; margin-left: auto; }
.mention-status { margin: 0; padding: var(--space-2) var(--space-3); color: var(--muted-foreground); font-size: var(--text-xs); }
.draft-attachments { display: flex; flex-wrap: wrap; gap: var(--space-2); padding: 0 2px var(--space-1); }
.draft-chip { display: inline-flex; min-width: 0; align-items: center; gap: var(--space-1); padding: 2px var(--space-1) 2px var(--space-2); border: 1px solid var(--border); border-radius: var(--control-sm-radius); background: var(--muted); font-size: var(--text-xs); line-height: 1.2; animation: ui-rise-in var(--duration-fast) var(--ease-spring) both; }
.draft-chip[data-warning] { border-color: color-mix(in oklab, var(--warning) 45%, var(--border)); background: var(--warning-soft); }
.draft-chip-meta { flex: none; color: var(--muted-foreground); font-family: var(--font-mono); font-size: var(--text-2xs); font-variant-numeric: tabular-nums; white-space: nowrap; }
.draft-chip-cost { flex: none; color: color-mix(in oklab, var(--warning) 72%, var(--foreground)); font-family: var(--font-mono); font-size: var(--text-2xs); font-variant-numeric: tabular-nums; white-space: nowrap; }
.draft-chip[data-warning] .draft-chip-meta { color: color-mix(in oklab, var(--warning) 72%, var(--foreground)); }
.draft-mention-chip { max-width: min(100%, 320px); }
.draft-mention-open { display: inline-flex; min-width: 0; align-items: center; gap: var(--space-1); padding: 0; border: 0; background: none; color: inherit; font: inherit; line-height: 1.2; cursor: pointer; transition: color var(--duration-hover) ease; }
.draft-mention-open:hover { color: var(--primary-ink); }
.draft-mention-open:focus-visible { outline: none; box-shadow: var(--focus-ring); }
.draft-mention-label { min-width: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.composer-draft-tokens { flex: none; border: 1px solid color-mix(in oklab, var(--primary) 24%, var(--border)); background: color-mix(in oklab, var(--primary) 6%, var(--card)); color: var(--muted-foreground); }
.composer-expand-trigger { border-radius: var(--radius-pill); color: var(--muted-foreground); }
.composer-shell-bar { display: flex; flex-wrap: wrap; align-items: center; justify-content: space-between; gap: var(--space-2); }
.composer-shell-controls { display: inline-flex; align-items: center; gap: var(--space-1); }
.composer-shell-switch > button { padding-inline: var(--space-2); font-size: var(--text-2xs); }
.composer-expand-header-actions { display: inline-flex; align-items: center; gap: var(--space-2); }
.composer-expand-body { margin-top: var(--space-3); }
.composer-expand-input { width: 100%; min-height: min(50dvh, 420px); max-height: 62dvh; resize: vertical; line-height: var(--leading-relaxed); }
.composer-expand-input[data-mono] { font-family: var(--font-mono); font-size: var(--text-sm); }
.composer-draft-tokens[data-tone="warning"] { border-color: color-mix(in oklab, var(--warning) 40%, var(--border)); background: var(--warning-soft); color: color-mix(in oklab, var(--warning) 72%, var(--foreground)); }
.composer-clear-draft, .composer-stash-trigger { flex: none; color: var(--muted-foreground); }
.draft-stash-bar { display: flex; min-width: 0; align-items: center; gap: var(--space-2); margin-bottom: var(--space-1); padding: 4px var(--space-2); border: 1px dashed color-mix(in oklab, var(--primary) 34%, var(--border)); border-radius: var(--control-sm-radius); background: color-mix(in oklab, var(--primary) 5%, var(--muted)); color: var(--muted-foreground); font-size: var(--text-xs); }
.draft-stash-bar > svg { flex: none; color: var(--primary-ink); }
.draft-stash-label { flex: none; color: var(--foreground); font-weight: var(--weight-medium); white-space: nowrap; }
.draft-stash-preview { min-width: 0; flex: 1; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.draft-stash-action { flex: none; gap: 4px; }
.history-pinned-filter { flex: none; gap: 4px; height: 24px; padding-inline: 8px; font-size: var(--text-xs); }
.history-search-row { display: flex; min-width: 0; align-items: flex-start; gap: 2px; border-radius: var(--control-md-radius); }
.history-search-cell { display: flex; min-width: 0; flex: 1; }
.history-pin-cell { display: flex; flex: none; }
.history-search-row:hover, .history-search-row[data-highlighted] { background: var(--hover); }
.history-search-row .history-search-item { flex: 1; }
.history-search-row .history-search-item:is(:hover, [data-highlighted]) { background: transparent; }
.history-pin-btn { flex: none; margin-top: 4px; margin-right: 4px; color: var(--muted-foreground); opacity: 0.45; transition: opacity var(--duration-hover) ease, color var(--duration-hover) ease; }
.history-search-row:hover .history-pin-btn, .history-search-row[data-highlighted] .history-pin-btn, .history-pin-btn[aria-pressed="true"], .history-pin-btn:focus-visible { opacity: 1; }
.history-pin-btn[aria-pressed="true"] { color: var(--primary-ink); }
.draft-clear-all { gap: 5px; color: var(--muted-foreground); }
.draft-clear-count { color: var(--primary-ink); font-family: var(--font-mono); font-variant-numeric: tabular-nums; }
.composer-compact-chip { flex: none; }
.draft-thumb { width: 36px; height: 36px; border-radius: var(--control-xs-radius); object-fit: cover; }
.draft-thumb-trigger { display: grid; flex: none; padding: 0; border: 0; border-radius: var(--control-xs-radius); background: none; cursor: zoom-in; }
.draft-thumb-trigger:focus-visible { box-shadow: var(--focus-ring); }
.draft-paste-trigger { display: inline-flex; min-width: 0; align-items: center; padding: 2px 4px; border: 0; border-radius: var(--control-xs-radius); background: none; color: inherit; font: inherit; line-height: 1.2; cursor: pointer; transition: color var(--duration-hover) ease; }
.draft-paste-trigger:hover { color: var(--primary-ink); }
.draft-paste-trigger:focus-visible { outline: none; box-shadow: var(--focus-ring); }
.paste-preview-body { margin-top: var(--space-4); }
.paste-preview-text { max-height: min(50dvh, 360px); margin: 0; padding: var(--space-3); overflow: auto; overscroll-behavior: contain; border: 1px solid var(--border); border-radius: var(--radius-lg); background: var(--muted); color: var(--foreground); font: var(--text-sm)/var(--leading-mono) var(--font-mono); white-space: pre-wrap; overflow-wrap: anywhere; }
.paste-preview-editor { display: block; width: 100%; max-height: min(50dvh, 360px); font-family: var(--font-mono); font-size: var(--text-sm); line-height: var(--leading-mono); resize: vertical; }
.paste-preview-modes { flex: none; margin-left: auto; }
.paste-preview-copy { gap: 5px; }
.paste-preview-trim { gap: 5px; }
.paste-preview-delete { margin-right: auto; }
.composer-surface[data-shell] { border-color: color-mix(in oklab, var(--info) 55%, var(--border)); }
.composer-shell-hint { display: flex; margin: 0; padding: var(--space-1) var(--space-1) 0; }
.command-keys { margin: var(--space-1) 0 0; padding: var(--space-2); border-top: 1px solid var(--border); color: var(--muted-foreground); font-size: var(--text-xs); }
.history-search-popover { display: flex; flex-direction: column; padding: var(--space-1); overflow: hidden; }
.history-search-head { display: flex; align-items: center; gap: var(--space-1); padding: var(--space-1); border-bottom: 1px solid var(--border); }
.history-search-head > .ui-field-wrap { min-width: 0; flex: 1; }
.history-search-list { min-height: 0; max-height: 220px; overflow-y: auto; padding: var(--space-1) 0; }
.history-search-item { display: flex; min-width: 0; height: auto; align-items: flex-start; gap: var(--space-2); padding: var(--space-2); text-align: left; }
.history-search-text { display: -webkit-box; min-width: 0; flex: 1; overflow: hidden; font-size: var(--text-xs); line-height: 1.45; white-space: pre-wrap; overflow-wrap: anywhere; -webkit-line-clamp: 2; -webkit-box-orient: vertical; }
.history-search-hit { border-radius: 2px; background: var(--highlight); color: inherit; }
.history-search-meta { display: inline-flex; flex: none; align-items: center; gap: var(--space-1); }
@container composer (max-width: 480px) {
  .command-item { grid-template-columns: auto minmax(0, 1fr) auto; }
  .command-category { display: none; }
}
@media (prefers-reduced-motion: reduce) {
  .draft-chip { animation: none; }
  .composer-suggestion-key, .draft-file-trigger, .draft-mention-open, .draft-paste-trigger { transition: none; }
  .composer-suggestion-key:active { transform: none; }
}

</style>
