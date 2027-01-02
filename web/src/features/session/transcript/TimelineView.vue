<script setup lang="ts">
import { computed, inject, nextTick, onActivated, onBeforeUnmount, onDeactivated, onMounted, provide, ref, shallowRef, watch, type ComponentPublicInstance } from "vue"
import { useI18n } from "vue-i18n"
import { useVirtualizer } from "@tanstack/vue-virtual"
import { ArrowDown, Ban, Check, ChevronDown, ChevronRight, ChevronsUpDown, CircleCheck, CircleX, Code2, Copy, FileDiff, GitBranch, GitFork, LoaderCircle, MessageSquarePlus, Minimize2, Pin, Play, RotateCcw, ShieldAlert, SlidersHorizontal, Sparkles, Square, TextQuote, Volume2, Wrench } from "lucide-vue-next"
import type { TimelineRow, TranscriptRows } from "../../../projection"
import { MAIN_BRANCH, type CriticProgress, type ModelId, type ModelRetry, type RetryCause, type SessionChapter, type SessionPrompt, type UsageTotals } from "../../../rpc/protocol"
import { copyText } from "../../../clipboard"
import { soloWindow } from "../../../desktop"
import { LINK_CONTEXT } from "../../../components/link-context"
import { recentlyComposing } from "../../../components/dialog-ime"
import { replyWords } from "../../../reply-words"
import ImagePreviewDialog from "../../../components/ImagePreviewDialog.vue"
import MessageContextMenu from "./MessageContextMenu.vue"
import RetryMenu from "./RetryMenu.vue"
import TimelineAssistantMessage from "./TimelineAssistantMessage.vue"
import TimelineContents from "./TimelineContents.vue"
import TimelineUserMessage from "./TimelineUserMessage.vue"
import TimelineShellRun from "./TimelineShellRun.vue"
import type { ShellRun } from "../shell-runs"
import TimelineWorkRow from "./TimelineWorkRow.vue"
import TimelineFindBar from "./TimelineFindBar.vue"
import { useTimelineFind } from "./timeline-find"
import TurnDeliverables from "./TurnDeliverables.vue"
import { groupRows, thoughtHeading, TRANSCRIPT_VIEW, type DisplayRow, type WorkItem } from "./work"
import { resolveToolDisplay } from "./tool-display"
import { stripAnsi } from "./ansi"
import { SECRET_MASK, maskSecrets } from "../../../secret-mask"
import { usePanesStore } from "../../../stores/panes"
import { useFilesStore } from "../../../stores/files"
import { useModelsStore } from "../../../stores/models"
import { useSessionsStore } from "../../../stores/sessions"
import { usePreferencesStore } from "../../../stores/preferences"
import { useToastStore } from "../../../stores/toast"
import { RAIL_MIN_MARKERS, railMarkers, timelineMarkers, type RailMarker, type TimelineMarker } from "../../../timeline-markers"
import { useComposerDrafts } from "../composer/composer-drafts"
import { withKeys } from "../../../app/shortcuts"
import { readAloudSupported, speak, speakableText, stopSpeaking } from "./read-aloud"
import { formatElapsedSeconds, formatTimelineTimestamp, formatTurnTime, TIMELINE_NOW } from "./timeline-time"
import { COMMAND_PLACE } from "./live-output"
import { EXPANDED_SECTIONS, sectionStateKey } from "./tool-panel"
import { compactionLabel as compactionDividerLabel, compactionTokenText, intelligenceAuditLabel as auditDividerLabel } from "./find"
import { cacheHitRatio, formatShare, formatTokens, formatUsd } from "../composer/usage-format"
import { cacheSavings, costOf } from "../../stats/stats"
import { purposeText } from "../../panes/lines/line-state"
import { loopEndedWords } from "../loop-words"
import { budgetNoticeWords } from "../budget-words"
import type { AutoRecoveryState } from "../../../app/auto-recover"
import { classifyError } from "./error-classify"
import type { MessageEditing, TurnRetry } from "../rewind"
import { extractCodeBlocks, type ReplyCodeBlock } from "../session-commands"

/**
 * `quotable`: the composer is shown, so a message can be quoted into it.
 * `branchable`: the shown line is open, so a user message can open a child line.
 * `rewindable`: the Session can go back to before a user message (rewind.ts); one sent mid-turn cannot.
 * `edit`: a user message can be edited in place and sent instead (rewind.ts); `editBlocked` says why not now.
 * `variant`: the main column or the narrower line panel.
 * `fileChanges`: the Session lists and undoes a turn's file changes.
 * `nextSteps`: the latest turn that changed files offers to review or commit them.
 * `sessionId`: the Session whose transcript view applies (normal without one): normal
 * groups and folds the agent's work; thinking folds only the tool calls and opens each
 * thought; verbose gives each step a row and opens it.
 * `prompts`: every message the main line took (`session.prompts`). The rail lists them
 * beside the loaded ones, and `loadThrough` loads the history back to one the rail jumps to.
 * `chapterMarks`: every chapter marked on the main line (`session.prompts`), which the rail
 * and the contents list as they do the messages.
 * `forkable`: a turn's footer offers to fork the Session at the turn's end.
 * `retryTurn`: a turn an operator message started offers to send that message again in a fork, its
 * model or another (rewind.ts); none while it cannot be done.
 * `continuableTurn`: the end of the line's latest turn; when that turn failed, its notice offers to retry.
 * `reply`: sends a quick reply (§4.16), while the user may answer; the latest reply's ```choices block gets it.
 */
const props = defineProps<{
  rows?: readonly TimelineRow[]
  transcript?: TranscriptRows
  loadOlder?: () => Promise<boolean>
  loadingOlder?: boolean
  olderError?: string
  running: boolean
  /** Live Intelligence Boost Critic audit running right after a turn finishes. */
  criticActive?: CriticProgress
  /** When the turn under way started, so its elapsed time survives a reload or a switch of Session. */
  runStartedAt?: number
  /** Escape stops the run under way here, which its processing row says. */
  interruptible?: boolean
  /** The pause before the model request under way tries again, which the processing row shows instead. */
  retry?: ModelRetry
  /** Pending desktop auto-recovery countdown for the latest failed/interrupted turn. */
  autoRecovery?: AutoRecoveryState
  /** Live token usage reported so far by completed model requests in the active turn. */
  activeTurnUsage?: UsageTotals
  /** Number of tool calls initiated so far in the active turn. */
  activeTurnSteps?: number
  /** Whether the Session supports context compaction for one-click context-limit recovery. */
  canCompact?: boolean
  quotable: boolean
  asideAvailable?: boolean
  branchable?: boolean
  rewindable?: boolean
  edit?: MessageEditing
  editBlocked?: string
  fileChanges?: boolean
  nextSteps?: boolean
  empty?: string
  variant?: "main" | "panel"
  sessionId?: string
  /** The Session's current model, for estimating a turn's cost. */
  model?: ModelId
  /** The line the transcript shows, the main line unless given. */
  branchId?: string
  prompts?: readonly SessionPrompt[]
  chapterMarks?: readonly SessionChapter[]
  loadThrough?: (sequence: number) => Promise<boolean>
  forkable?: boolean
  retryTurn?: TurnRetry
  continuableTurn?: number
  /** Shell mode runs started here that the timeline does not hold yet, or never will (`!!`). */
  shellRuns?: readonly ShellRun[]
  reply?: (text: string) => Promise<void>
}>()
const emit = defineEmits<{ quote: [text: string]; askAside: [text: string]; branch: [text: string, cut: number]; rewind: [message: Extract<TimelineRow, { kind: "user" }>]; openLine: [branchId: string]; openMember: [requestId: string]; changes: [turnId: string]; review: []; commit: []; fork: [at: number]; pickCopy: [markdown: string, blocks: ReplyCodeBlock[]]; stopShell: [runId: string]; dismissShell: [runId: string]; retry: []; compactAndRetry: []; cancelAutoRecovery: []; openProviders: []; skipCritic: [] }>()
const { t, locale } = useI18n()
const toast = useToastStore()
const shell = ref<HTMLElement>()
const viewport = ref<HTMLElement>()
const list = ref<HTMLElement>()
const findBar = ref<InstanceType<typeof TimelineFindBar>>()
const contentsRef = ref<InstanceType<typeof TimelineContents>>()
const messageMenu = ref<InstanceType<typeof MessageContextMenu>>()
/** One viewer for the whole timeline: a row unmounts as the view follows new output, which would take an open dialog with it. */
const imagePreview = ref<InstanceType<typeof ImagePreviewDialog>>()
const quoteBar = ref<HTMLElement>()
type QuotePill = { text: string; left: number; top: number; below: boolean }
const quotePill = ref<QuotePill>()
let quoteCheckTimer: ReturnType<typeof setTimeout> | undefined
const quotePillStyle = computed(() => quotePill.value === undefined ? undefined : { left: `${quotePill.value.left}px`, top: `${quotePill.value.top}px` })

function assistantOf(node: Node | null): Element | undefined {
  const element = node instanceof Element ? node : node?.parentElement
  const assistant = element?.closest<HTMLElement>('[data-role="assistant"]')
  return assistant !== null && assistant !== undefined && shell.value?.contains(assistant) === true ? assistant : undefined
}

function hideQuotePill(): void {
  quotePill.value = undefined
}

function updateQuotePill(): void {
  const selection = typeof window === "undefined" ? null : window.getSelection()
  if (selection === null || selection.isCollapsed || selection.rangeCount === 0) {
    hideQuotePill()
    return
  }
  const anchor = assistantOf(selection.anchorNode)
  const focus = assistantOf(selection.focusNode)
  if (anchor === undefined || focus === undefined || anchor !== focus) {
    hideQuotePill()
    return
  }
  const text = selection.toString().trim()
  if (text.length < 2) {
    hideQuotePill()
    return
  }
  const element = shell.value
  if (element === undefined) {
    hideQuotePill()
    return
  }
  const range = selection.getRangeAt(0)
  const rects = [...range.getClientRects()].filter((rect) => rect.width > 0 && rect.height > 0)
  const rect = rects.at(-1) ?? range.getBoundingClientRect()
  const shellRect = element.getBoundingClientRect()
  if ((rect.width === 0 && rect.height === 0) || rect.bottom < shellRect.top || rect.top > shellRect.bottom) {
    hideQuotePill()
    return
  }
  const center = Math.min(Math.max(rect.left + rect.width / 2 - shellRect.left, 72), Math.max(72, shellRect.width - 72))
  const below = rect.top - shellRect.top < 56
  quotePill.value = {
    text,
    left: center,
    top: below ? rect.bottom - shellRect.top + 8 : rect.top - shellRect.top - 8,
    below,
  }
}

function scheduleQuoteCheck(): void {
  if (quoteCheckTimer !== undefined) return
  quoteCheckTimer = setTimeout(() => {
    quoteCheckTimer = undefined
    updateQuotePill()
  }, 70)
}

function clearQuoteCheck(): void {
  clearTimeout(quoteCheckTimer)
  quoteCheckTimer = undefined
}

function onDocumentMouseUp(event: MouseEvent): void {
  if (event.button !== 0) return
  scheduleQuoteCheck()
}

function onQuoteSelectionChange(): void {
  if (quotePill.value !== undefined) {
    const selection = typeof window === "undefined" ? null : window.getSelection()
    if (selection === null || selection.isCollapsed || selection.rangeCount === 0) {
      clearQuoteCheck()
      hideQuotePill()
      return
    }
  }
  scheduleQuoteCheck()
}

function onQuotePointerDown(event: PointerEvent): void {
  if (quotePill.value === undefined) return
  const target = event.target
  if (target instanceof Node && quoteBar.value?.contains(target) === true) return
  hideQuotePill()
}

function onQuoteKeydown(event: KeyboardEvent): void {
  if (quotePill.value === undefined || event.key !== "Escape" || event.isComposing || event.keyCode === 229 || recentlyComposing()) return
  if (typeof document !== "undefined" && document.querySelector("dialog[open], details.session-menu[open], details.composer-popover[open]") !== null) return
  const target = event.target
  if (typeof Element !== "undefined" && target instanceof Element) {
    if (target.closest(".timeline-find") !== null) return
    const targetRegion = target.closest(".main-region, .split-region, .detail-panel")
    const ownRegion = shell.value?.closest(".main-region, .split-region, .detail-panel")
    if (targetRegion !== null && ownRegion != null && targetRegion !== ownRegion) return
  }
  event.preventDefault()
  event.stopPropagation()
  hideQuotePill()
}

function onQuoteContextMenu(): void {
  clearQuoteCheck()
  hideQuotePill()
}

function quoteSelectedText(): void {
  const pill = quotePill.value
  if (pill === undefined) return
  emit("quote", pill.text)
  if (typeof document !== "undefined") document.getSelection()?.removeAllRanges()
  hideQuotePill()
}

function askAsideSelectedText(): void {
  const pill = quotePill.value
  if (pill === undefined) return
  emit("askAside", pill.text)
  if (typeof document !== "undefined") document.getSelection()?.removeAllRanges()
  hideQuotePill()
}

async function copySelectedText(): Promise<void> {
  const pill = quotePill.value
  if (pill === undefined) return
  try {
    await copyText(shown(pill.text))
    if (unmounted) return
    toast.push({ tone: "success", title: t("timeline.copied") })
    hideQuotePill()
  } catch {
    if (!unmounted) toast.push({ tone: "danger", title: t("chat.copyFailed") })
  }
}
/** The user messages on the list now, by row key, so the message menu's Edit opens the editor in that row. */
const userRows = new Map<string, InstanceType<typeof TimelineUserMessage>>()
function trackUserRow(key: string, row: Element | ComponentPublicInstance | null): void {
  if (row === null) userRows.delete(key)
  else userRows.set(key, row as InstanceType<typeof TimelineUserMessage>)
}
/** Moving back down to within this distance of the end follows new output again. */
const FOLLOW_THRESHOLD_PX = 96
const following = ref(true)
/** Within this distance of the top, or a view's height if that is more, earlier history loads by itself. */
const OLDER_PREFETCH_PX = 1200
/** An automatic load of earlier history under way, from its request until the transcript has it. */
let fetchingOlder = false
/** The row at the top of the view, by its key, and where its top sits from the view's top edge. */
type ReadingPlace = { key: string; top: number }
/** Earlier rows on their way in: where the reader was just before they arrived, once they have. */
let arriving: { place: ReadingPlace | undefined; arrived: boolean } | undefined
/** A load of earlier history slow enough to show it, rather than flash for a moment. */
const slowOlder = ref(false)
let slowOlderTimer: ReturnType<typeof setTimeout> | undefined
/** The view's scroll position at the last scroll event, to tell which way a scrollbar drag moved it. */
let lastTop = 0
/** The view's height at the last scroll: a scroll that comes with a change of it is the layout's, not the reader's. */
let lastHeight: number | undefined
/** Which way the reader last moved the view with the wheel, touch or keys, and when. */
let handMove: { up: boolean; at: number } | undefined
/** Whether the pointer is down on the view, as when dragging its scrollbar. */
let pressing = false
let touchY: number | undefined
/**
 * Where the reader was in a Session's main transcript when the page last left it, and what they
 * had opened: the row at the top of the view and how far into it.
 */
type Place = { following: boolean; row?: string; offset: number; groups: Record<string, boolean>; items: Record<string, boolean> }
const place = props.sessionId === undefined || props.variant === "panel" ? undefined
  : useComposerDrafts().keep<Place>(`session:${props.sessionId}:transcript`, () => ({ following: true, offset: 0, groups: {}, items: {} }))
/** The row the reader last read and how far into it, while the view goes back there. */
let returning: { row: string; offset: number } | undefined
const expandedGroups = ref<Record<string, boolean>>({ ...place?.groups })
/** Items the reader opened or closed; the others follow the view. */
const expandedItems = ref<Record<string, boolean>>({ ...place?.items })
const expandedSections = ref<Record<string, boolean>>({})
const expandedCompactions = ref<Record<string, boolean>>({})
const expandedAudits = ref<Record<string, boolean>>({})
provide(EXPANDED_SECTIONS, expandedSections)
const panes = usePanesStore()
const files = useFilesStore()
const models = useModelsStore()
const link = inject(LINK_CONTEXT, undefined)
const detailAvailable = computed(() => props.sessionId !== undefined && (link?.value === undefined || link.value.filePane === true))
const sessions = useSessionsStore()
const view = computed(() => props.sessionId === undefined ? "normal" : panes.transcriptOf(props.sessionId))
const shellCwd = computed(() => props.sessionId === undefined ? undefined : sessions.byId.get(props.sessionId)?.cwd)
let unmounted = false
provide(TRANSCRIPT_VIEW, view)
const preferences = usePreferencesStore()
const masking = computed(() => preferences.maskSecrets)
provide(SECRET_MASK, masking)
function shown(text: string): string {
  return masking.value ? maskSecrets(text) : text
}

/** A failure the reader knows by a plain heading, its raw text kept under the details. */
function failureHeading(text: string): string | undefined {
  const classified = classifyError(text)
  return classified.headingKey === undefined ? undefined : t(classified.headingKey)
}

type ContentFilter = "all" | "chat" | "edits" | "errors" | "audits"
const contentFilter = ref<ContentFilter>("all")

function matchesContentFilter(entry: DisplayRow, mode: ContentFilter): boolean {
  if (mode === "all") return true
  if (mode === "chat") {
    if (entry.kind === "chapter") return true
    if (entry.kind !== "row") return false
    const kind = entry.row.kind
    return kind === "user" || kind === "assistant" || kind === "turn-summary" || kind === "compaction" || kind === "intelligence-audit"
  }
  if (mode === "edits") {
    if (entry.kind === "work") return entry.items.some((item) => item.kind === "tool" && item.category === "edit")
    return entry.kind === "row" && entry.row.kind === "turn-summary" && entry.row.files > 0
  }
  if (mode === "audits") return entry.kind === "row" && entry.row.kind === "intelligence-audit"
  if (entry.kind === "work") return entry.items.some((item) => item.kind === "tool" && item.status === "error")
  if (entry.kind !== "row") return false
  if (entry.row.kind === "error") return true
  if (entry.row.kind === "turn-summary" && entry.row.outcome === "failed") return true
  return entry.row.kind === "shell" && (entry.row.status === "failed" || (entry.row.exit !== undefined && entry.row.exit !== "0"))
}

const emptyRows: readonly TimelineRow[] = []
const settledRows = computed(() => props.transcript?.settled ?? emptyRows)
const settled = computed(() => groupRows(settledRows.value, view.value))
const activeRows = computed(() => props.transcript?.active ?? props.rows ?? emptyRows)
const active = computed(() => groupRows(activeRows.value, view.value))
function countFilterStats(list: typeof settled.value): { edits: number; errors: number; audits: number; workGroups: number } {
  let edits = 0
  let errors = 0
  let audits = 0
  let workGroups = 0
  for (const entry of list) {
    if (entry.kind === "work") workGroups++
    if (matchesContentFilter(entry, "edits")) edits++
    if (matchesContentFilter(entry, "errors")) errors++
    if (matchesContentFilter(entry, "audits")) audits++
  }
  return { edits, errors, audits, workGroups }
}
const settledFilterStats = computed(() => countFilterStats(settled.value))
const activeFilterStats = computed(() => countFilterStats(active.value))
const filterStats = computed(() => ({
  total: settled.value.length + active.value.length,
  edits: settledFilterStats.value.edits + activeFilterStats.value.edits,
  errors: settledFilterStats.value.errors + activeFilterStats.value.errors,
  audits: settledFilterStats.value.audits + activeFilterStats.value.audits,
  workGroups: settledFilterStats.value.workGroups + activeFilterStats.value.workGroups,
}))
const filterBarOpen = ref(false)
const canOfferFilterBar = computed(() => props.variant !== "panel" && filterStats.value.total >= 4 && (filterStats.value.edits > 0 || filterStats.value.errors > 0 || filterStats.value.workGroups >= 2))
const showContentFilterBar = computed(() => props.variant !== "panel" && (filterBarOpen.value || contentFilter.value !== "all" || filterStats.value.errors > 0 || filterStats.value.audits > 0))
const showQuietFilterToggle = computed(() => canOfferFilterBar.value && !showContentFilterBar.value)
const visibleSettled = computed(() => contentFilter.value === "all" ? settled.value : settled.value.filter((entry) => matchesContentFilter(entry, contentFilter.value)))
const visibleActive = computed(() => contentFilter.value === "all" ? active.value : active.value.filter((entry) => matchesContentFilter(entry, contentFilter.value)))
const visibleWorkGroups = computed(() => {
  const result: Array<{ entry: Extract<DisplayRow, { kind: "work" }>; index: number }> = []
  const settledLen = visibleSettled.value.length
  for (let i = 0; i < settledLen; i++) {
    const entry = visibleSettled.value[i]!
    if (entry.kind === "work") result.push({ entry, index: i })
  }
  for (let i = 0; i < visibleActive.value.length; i++) {
    const entry = visibleActive.value[i]!
    if (entry.kind === "work") result.push({ entry, index: settledLen + i })
  }
  return result
})
const hasWorkGroups = computed(() => visibleWorkGroups.value.length > 0)
const allWorkExpanded = computed(() => hasWorkGroups.value && visibleWorkGroups.value.every(({ entry, index }) => {
  const current = expandedGroups.value[entry.key]
  return current !== undefined ? current : isWorkGroupLive(entry, index)
}))

function toggleAllWork(): boolean {
  const groups = visibleWorkGroups.value
  if (groups.length === 0) return false
  const expand = !allWorkExpanded.value
  const nextGroups = { ...expandedGroups.value }
  for (const { entry } of groups) {
    nextGroups[entry.key] = expand
    find.release(entry.key)
  }
  expandedGroups.value = nextGroups
  return true
}

function clipErrorTail(raw: string, maxLines = 12, maxChars = 700): string {
  const clean = stripAnsi(shown(raw)).replace(/\r\n?/g, "\n").trim()
  if (clean === "") return t("shell.noOutput")
  const tail = clean.split("\n").slice(-maxLines).join("\n").trim()
  return tail.length <= maxChars ? tail : `…${tail.slice(-maxChars)}`
}

function textFenceFor(text: string): string {
  let maxRun = 0
  for (const match of text.matchAll(/`+/g)) {
    if (match[0].length > maxRun) maxRun = match[0].length
  }
  return "`".repeat(Math.max(3, maxRun + 1))
}

/** Bundles visible error entries (masked & tail-trimmed) into one actionable diagnostic quote for the Agent. */
function sendVisibleErrorsToAgent(): void {
  const snippets: string[] = []
  const entries = [...visibleSettled.value, ...visibleActive.value]
  for (const entry of entries) {
    if (entry.kind === "row") {
      if (entry.row.kind === "error") {
        const body = clipErrorTail(entry.row.text)
        const fence = textFenceFor(body)
        snippets.push(`### Error\n${fence}text\n${body}\n${fence}`)
      } else if (entry.row.kind === "shell" && (entry.row.status === "failed" || (entry.row.exit !== undefined && entry.row.exit !== "0"))) {
        const exitText = entry.row.exit === undefined ? "" : ` (exit ${entry.row.exit})`
        const body = clipErrorTail(entry.row.output)
        const fence = textFenceFor(body)
        snippets.push(`### Shell \`${shown(entry.row.command)}\`${exitText}\n${fence}text\n${body}\n${fence}`)
      }
    } else if (entry.kind === "work") {
      for (const item of entry.items) {
        if (item.kind !== "tool" || (item.status !== "error" && item.result?.isError !== true)) continue
        const target = item.primary ? ` (${shown(item.primary)})` : ""
        const body = clipErrorTail(item.result?.text ?? "")
        const fence = textFenceFor(body)
        snippets.push(`### Tool \`${item.name}\`${target}\n${fence}text\n${body}\n${fence}`)
      }
    }
  }
  if (snippets.length === 0) return
  const kept = snippets.slice(-6)
  const payload = t("timeline.diagnoseErrorsPrompt", { count: kept.length, details: kept.join("\n\n") }, kept.length)
  emit("quote", payload)
}
const count = computed(() => visibleSettled.value.length + visibleActive.value.length)
/** A single standalone thinking step at the bottom already counts its own elapsed time, so the processing row steps aside for it. */
const thinkingVisibleAtBottom = computed(() => {
  const entry = active.value.at(-1)
  if (entry?.kind !== "work" || entry.items.length !== 1) return false
  const only = entry.items[0]!
  return only.kind === "thinking" && only.running
})
/** The latest running step under way, localized with its concrete target so the processing row never falls back to raw tool names. */
const activeStatus = computed(() => {
  let hasWork = false
  for (let groupIndex = active.value.length - 1; groupIndex >= 0; groupIndex--) {
    const entry = active.value[groupIndex]!
    if (entry.kind !== "work") continue
    hasWork = true
    for (let itemIndex = entry.items.length - 1; itemIndex >= 0; itemIndex--) {
      const item = entry.items[itemIndex]!
      if (item.kind === "thinking" && item.running) {
        const topic = thoughtHeading(item.content, "last")
        return topic === "" ? t("work.thinking") : t("work.thinkingTopic", { topic: shown(topic) })
      }
      if (item.kind === "tool" && item.status === "running") {
        const display = resolveToolDisplay(item.name, item.input)
        const verb = display.labelKey === "prompt.useTool" ? item.name : t(display.labelKey)
        const target = item.primary === undefined ? "" : ` · ${shown(item.primary)}`
        return `${verb}${target}`
      }
    }
  }
  return hasWork ? t("work.waitingModel") : t("work.processing")
})
/** New rows that arrived while the reader was scrolled away from the end. */
const unseenCount = ref(0)
const seenRowKeys = new Set<string>()
let settledArrivalsInitialized = false
let activeArrivalsInitialized = false
let previousSettledKeys: string[] = []
function noteSettledArrivals(): void {
  const keys = settledRows.value.map((row) => row.key)
  if (!settledArrivalsInitialized) {
    settledArrivalsInitialized = true
    for (const key of keys) seenRowKeys.add(key)
    previousSettledKeys = keys
    return
  }
  const previous = new Set(previousSettledKeys)
  let anchor = -1
  for (let index = 0; index < keys.length; index++) {
    if (previous.has(keys[index]!)) {
      anchor = index
      break
    }
  }
  let added = 0
  if (anchor !== -1) {
    for (let index = anchor; index < keys.length; index++) {
      const key = keys[index]!
      if (seenRowKeys.has(key)) continue
      seenRowKeys.add(key)
      added++
    }
  }
  for (const key of keys) seenRowKeys.add(key)
  previousSettledKeys = keys
  if (!following.value && added > 0) unseenCount.value += added
}
/** Active rows change on every streamed delta, so only their small list is compared each time. */
function noteActiveArrivals(): void {
  const keys = activeRows.value.map((row) => row.key)
  if (!activeArrivalsInitialized) {
    activeArrivalsInitialized = true
    for (const key of keys) seenRowKeys.add(key)
    return
  }
  let added = 0
  for (const key of keys) {
    if (seenRowKeys.has(key)) continue
    seenRowKeys.add(key)
    added++
  }
  if (!following.value && added > 0) unseenCount.value += added
}
watch(settledRows, noteSettledArrivals, { immediate: true })
watch(activeRows, noteActiveArrivals, { immediate: true })
watch(following, (nowFollowing) => { if (nowFollowing) unseenCount.value = 0 })
watch(() => [props.sessionId, props.branchId] as const, () => {
  settledArrivalsInitialized = false
  activeArrivalsInitialized = false
  previousSettledKeys = []
  seenRowKeys.clear()
  unseenCount.value = 0
  contentFilter.value = "all"
  filterBarOpen.value = false
  lastAdjacentJump = undefined
  lastErrorJump = undefined
  revealedWorkItem.value = undefined
  expandedGroups.value = {}
  expandedItems.value = {}
  expandedSections.value = {}
  expandedCompactions.value = {}
  expandedAudits.value = {}
  clearQuoteCheck()
  hideQuotePill()
  noteSettledArrivals()
  noteActiveArrivals()
})
/** The reply quick replies answer: the latest message, when it is the model's and complete, while no turn runs. */
const replyKey = computed(() => {
  if (props.running || props.reply === undefined) return undefined
  for (const rows of [activeRows.value, settledRows.value]) {
    for (let index = rows.length - 1; index >= 0; index -= 1) {
      const row = rows[index]!
      if (row.kind === "user") return undefined
      if (row.kind === "assistant") {
        if (row.streaming) return undefined
        if (row.text === "") continue
        return row.key
      }
    }
  }
  return undefined
})
function rowAt(index: number) {
  return index < visibleSettled.value.length ? visibleSettled.value[index]! : visibleActive.value[index - visibleSettled.value.length]!
}
watch(view, () => {
  expandedItems.value = {}
  expandedSections.value = {}
})

function itemExpanded(item: WorkItem): boolean {
  const manual = expandedItems.value[item.id]
  if (manual !== undefined) return manual
  if (item.kind === "thinking") return item.running || view.value === "thinking" || view.value === "verbose"
  return view.value === "verbose"
}

function toggleItem(item: WorkItem): void {
  expandedItems.value[item.id] = !itemExpanded(item)
  find.release(item.id)
}

function setItemsExpanded(items: readonly WorkItem[], value: boolean): void {
  const next = { ...expandedItems.value }
  for (const item of items) {
    next[item.id] = value
    find.release(item.id)
  }
  expandedItems.value = next
}

async function copyErrorText(text: string): Promise<void> {
  try {
    await copyText(shown(text))
    toast.push({ tone: "success", title: t("timeline.errorCopied") })
  } catch {
    toast.push({ tone: "danger", title: t("chat.copyFailed") })
  }
}

/** When the run under way began, as this view saw it, and a clock for its elapsed time. */
const runStart = ref<number>()
const now = ref(Date.now())
provide(TIMELINE_NOW, now)
provide(COMMAND_PLACE, computed(() => props.sessionId === undefined ? undefined : { sessionId: props.sessionId, branchId: props.branchId ?? MAIN_BRANCH }))
let attached = true
let ticker: ReturnType<typeof setInterval> | undefined
function startTicker(): void {
  if (ticker !== undefined || !attached || (!props.running && props.criticActive === undefined)) return
  now.value = Date.now()
  ticker = setInterval(() => { now.value = Date.now() }, 1000)
}
function stopTicker(): void {
  clearInterval(ticker)
  ticker = undefined
}
watch(() => [props.running, props.criticActive !== undefined] as const, ([running, critiquing], previous) => {
  stopTicker()
  now.value = Date.now()
  if (running && previous?.[0] !== true) runStart.value = now.value
  else if (!running) runStart.value = undefined
  if (running || critiquing) startTicker()
  if (critiquing && previous?.[1] !== true && following.value) scheduleToEnd()
}, { immediate: true })
const elapsed = computed(() => {
  const start = runStart.value === undefined ? undefined : props.runStartedAt ?? runStart.value
  return start === undefined ? "" : formatElapsedSeconds(now.value - start, locale.value)
})
const criticElapsed = computed(() => {
  const active = props.criticActive
  return active === undefined ? "" : formatElapsedSeconds(Math.max(0, now.value - active.startedAt), locale.value)
})
/** The status line's reason for each cause; a failure with an HTTP status names the status instead. */
const RETRY_REASONS: Record<RetryCause, "network" | "emptyReply" | "cutOff" | "other"> = { http: "other", network: "network", "empty-reply": "emptyReply", "cut-off": "cutOff", other: "other" }
/** Why the model request failed and when it tries again: the reason is read out once, the countdown is not. */
const retryNote = computed(() => {
  const retry = props.retry
  if (retry === undefined) return undefined
  const reason = retry.cause === "http" && retry.status !== undefined
    ? (retry.status === 429 ? t("work.retry.rateLimited") : t("work.retry.http", { status: retry.status }))
    : t(`work.retry.${RETRY_REASONS[retry.cause]}`)
  const seconds = Math.max(0, Math.ceil((retry.until - now.value) / 1000))
  const counts = { attempt: retry.attempt, attempts: retry.attempts }
  return { reason, wait: seconds > 0 ? t("work.retry.wait", { seconds, ...counts }) : t("work.retry.now", counts), message: retry.message }
})

function shortId(id: string): string {
  return id.slice(0, 8)
}

function memberStatusTone(status: Extract<TimelineRow, { kind: "member-result" }>["status"]): "success" | "danger" | "warning" {
  if (status === "completed") return "success"
  if (status === "failed") return "danger"
  return "warning"
}

type CompactionRow = Extract<TimelineRow, { kind: "compaction" }>

function compactionTokens(row: CompactionRow): string | undefined {
  return compactionTokenText(row)
}

function compactionHasDetails(row: CompactionRow): boolean {
  return compactionTokens(row) !== undefined
    || row.strategy !== undefined
    || row.trigger !== undefined
    || row.reason !== undefined
    || row.error !== undefined
    || row.entriesReplaced !== undefined
    || row.durationMs !== undefined
}

function toggleCompaction(key: string): void {
  expandedCompactions.value = { ...expandedCompactions.value, [key]: expandedCompactions.value[key] !== true }
}

type IntelligenceAuditRow = Extract<TimelineRow, { kind: "intelligence-audit" }>

function toggleAudit(key: string): void {
  expandedAudits.value = { ...expandedAudits.value, [key]: expandedAudits.value[key] !== true }
  find.release(key)
}

const copiedAudit = ref<string>()
let copiedAuditTimer: ReturnType<typeof setTimeout> | undefined
async function copyAuditRow(row: IntelligenceAuditRow): Promise<void> {
  const content = row.items.length > 0
    ? row.items.map((item, idx) => `${idx + 1}. ${shown(item)}`).join("\n")
    : shown(row.body)
  try {
    await copyText(content)
    if (unmounted) return
    copiedAudit.value = row.key
    clearTimeout(copiedAuditTimer)
    copiedAuditTimer = setTimeout(() => { copiedAudit.value = undefined }, 1500)
    toast.push({ tone: "success", title: t("timeline.audit.copied") })
  } catch {
    if (!unmounted) toast.push({ tone: "danger", title: t("chat.copyFailed") })
  }
}

function auditLabel(row: IntelligenceAuditRow): string {
  return auditDividerLabel(row, t)
}

function compactionTriggerLabel(trigger: string): string {
  if (trigger === "threshold") return t("timeline.compaction.trigger.threshold")
  if (trigger === "manual") return t("timeline.compaction.trigger.manual")
  if (trigger === "provider_output_budget_exhausted") return t("timeline.compaction.trigger.budget")
  return trigger
}

function compactionLabel(row: CompactionRow): string {
  return compactionDividerLabel(row, t)
}

function onBranch(row: TimelineRow, text: string): void {
  if (row.kind === "user") emit("branch", text, row.cut)
}

function quoteReply(text: string): void {
  emit("quote", text)
}

const virtualizer = useVirtualizer(computed(() => ({
  count: count.value,
  getScrollElement: () => viewport.value ?? null,
  estimateSize: () => 72,
  overscan: 6,
  // A view switch regroups the rows; for a moment the virtualizer still asks for keys up to the old count.
  getItemKey: (index: number) => index < count.value ? rowAt(index).key : index,
})))
// TanStack decides whether a resized row sits above the reader from
// measurementsCache, which it rebuilds only on the next getMeasurements, against
// an offset that already carries this batch's corrections. With several rows
// measured in one batch, a row above the reader was judged by its stale
// estimated start, read as below, and its growth pushed the view down. Judge it
// by its current start against where the viewport actually is.
virtualizer.value.shouldAdjustScrollPositionOnItemSizeChange = (item, _delta, instance) => {
  // The last row grows at its end as a reply streams in, below whatever the reader looks at in it,
  // so the view stays put; while following, the end is kept in view anyway.
  if (item.index === instance.options.count - 1) return false
  instance.getTotalSize()
  return startsAbove(instance.measurementsCache[item.index]?.start ?? item.start)
}

/** Whether a row starting at `start` in the list begins above the viewport's top edge. */
function startsAbove(start: number): boolean {
  const element = viewport.value
  if (element === undefined || list.value === undefined) return false
  // The list sits below the viewport's top padding; offsetTop is relative to the
  // positioned viewport.
  return start < element.scrollTop - list.value.offsetTop
}

function isWorkGroupLive(entry: DisplayRow, index: number): boolean {
  if (entry.kind !== "work") return false
  if (entry.items.some((item) => item.kind === "thinking" ? item.running : item.status === "running")) return true
  return props.running && index === count.value - 1
}

/**
 * Opens or closes a work group. A group closed from its label, stuck at the top
 * while its rows scroll past, comes back to the top of the view, so the reader
 * keeps their place instead of landing wherever the shorter timeline leaves them.
 */
async function toggleGroup(key: string, index: number): Promise<void> {
  const entry = rowAt(index)
  const current = expandedGroups.value[key]
  const open = current !== undefined ? current : isWorkGroupLive(entry, index)
  const start = virtualizer.value.measurementsCache[index]?.start
  const scrolledPast = open && start !== undefined && startsAbove(start)
  expandedGroups.value[key] = !open
  find.release(key)
  if (!scrolledPast) return
  following.value = false
  await nextTick()
  virtualizer.value.scrollToIndex(index, { align: "start" })
}

function expandGroup(key: string): void {
  expandedGroups.value[key] = true
  find.release(key)
}
const virtualRows = computed(() => virtualizer.value.getVirtualItems())
const totalSize = computed(() => virtualizer.value.getTotalSize())

/** The first row the view shows. */
function firstShown(): number {
  const offset = (viewport.value?.scrollTop ?? 0) - (list.value?.offsetTop ?? 0)
  return virtualizer.value.getVirtualItems().find((item) => item.end > offset)?.index ?? 0
}

const find = useTimelineFind({
  settled: visibleSettled,
  active: visibleActive,
  context: () => ({
    shown, t, failureHeading,
    sectionExpanded: (itemId, sectionId) => expandedSections.value[sectionStateKey(itemId, sectionId)] === true,
  }),
  viewport,
  list,
  scrollToRow: (index) => virtualizer.value.scrollToIndex(index, { align: "center" }),
  firstShown,
  expandedGroups,
  expandedItems,
  expandedAudits,
  itemExpanded,
  stopFollowing: () => {
    following.value = false
    settle()
  },
  topInset: () => {
    const bar = shell.value?.querySelector(".timeline-find")?.getBoundingClientRect()
    const top = viewport.value?.getBoundingClientRect().top
    return bar === undefined || top === undefined ? 0 : Math.max(0, bar.bottom - top)
  },
})
const findOpen = computed(() => find.open.value)

/** Opens the find bar on its query, or on the words selected in the transcript. */
async function openFind(): Promise<void> {
  find.show()
  await nextTick()
  findBar.value?.focus()
}

function closeFind(): void {
  const inside = shell.value?.querySelector(".timeline-find")?.contains(document.activeElement) === true
  find.close()
  // The keyboard goes back to the composer, as it came from there in the first place.
  if (inside) shell.value?.closest(".chat-page")?.querySelector<HTMLTextAreaElement>("textarea.composer-input")?.focus()
}

/** Escape pressed elsewhere in the pane: an open find bar closes before anything else. Whether there was one. */
function dismissFind(): boolean {
  if (!find.open.value) return false
  closeFind()
  return true
}

/** Loads all of the earlier history, for the find bar to search it, keeping the reader's place. */
function loadAllOlder(): void {
  const load = props.loadThrough
  if (load !== undefined) void showOlder(() => load(1))
}

/** The rail's markers, one per message the main line took and per chapter marked on it; the rail lists them top to bottom. */
const settledMarkers = computed(() => timelineMarkers(visibleSettled.value, t, turnCostOf))
/** Fingerprint of marker-relevant active rows so 60Hz thinking/long-text streaming never rebuilds rail markers. */
const activeMarkerSignature = computed(() => {
  const parts: string[] = [String(visibleSettled.value.length), contentFilter.value]
  for (const entry of visibleActive.value) {
    if (entry.kind === "chapter") {
      parts.push(`c:${entry.key}:${entry.sequence ?? ""}`)
    } else if (entry.kind === "work") {
      for (const item of entry.items) {
        if (item.kind === "tool") parts.push(`t:${item.id}:${item.status}`)
      }
    } else {
      const row = entry.row
      if (row.kind === "user") parts.push(`u:${row.key}:${row.sequence}`)
      else if (row.kind === "error") parts.push(`e:${row.key}`)
      else if (row.kind === "intelligence-audit") parts.push(`ia:${row.key}`)
      else if (row.kind === "turn-summary") parts.push(`s:${row.key}:${row.outcome}:${row.files}:${row.durationMs ?? ""}:${row.usage?.totalTokens ?? ""}`)
      else if (row.kind === "assistant") {
        const trimmed = row.text.trimStart()
        if (trimmed !== "") parts.push(`a:${row.key}:${row.streaming ? 1 : 0}:${trimmed.slice(0, 260)}`)
      }
    }
  }
  return parts.join("|")
})
const activeMarkers = shallowRef<TimelineMarker[]>([])
watch([activeMarkerSignature, () => props.model, () => models.providers, locale], () => {
  activeMarkers.value = timelineMarkers(visibleActive.value, t, turnCostOf).map((marker) => ({
    ...marker, index: marker.index + visibleSettled.value.length,
  }))
}, { immediate: true, flush: "sync" })
const markers = computed(() => railMarkers(settledMarkers.value.concat(activeMarkers.value), props.prompts ?? [], props.chapterMarks ?? []))
/** The messages whose turns are pinned as chapters; the rail marks them. */
const pinnable = computed(() => props.sessionId !== undefined && props.variant !== "panel")
const chapters = computed(() => new Set(props.sessionId === undefined ? [] : panes.chaptersOf(props.sessionId)))
const pinnedSequences = computed(() => [...chapters.value])
/** The contents (§4.17): the chapters the model marked and the pinned messages, oldest first, and the one being read. */
const contents = computed(() => markers.value.filter((marker) => marker.chapter === true || chapters.value.has(marker.sequence)))
const showRail = computed(() => props.variant !== "panel" && (markers.value.length >= RAIL_MIN_MARKERS || contents.value.length > 0))
/** Markers sit this far apart until the rail reaches its height; a long history packs them closer. */
const RAIL_PITCH_PX = 12
const RAIL_MAX_HEIGHT_PX = 420
const RAIL_MAX_TICKS = 32
/** A third of the way down the view, in the list's coordinates: the rail marks the message the row there belongs to. */
const readingOffset = ref(0)
const currentMarker = computed(() => {
  const index = virtualRows.value.find((item) => item.end > readingOffset.value)?.index ?? 0
  let current: string | undefined
  for (const marker of markers.value) if (marker.index !== undefined && marker.index <= index) current = marker.key
  return current
})
/** Long histories downsample their rail ticks so hit targets never overlap; chapters, ends and the current marker stay. */
const displayedMarkers = computed<RailMarker[]>(() => {
  const all = markers.value
  if ((props.prompts?.length ?? 0) <= RAIL_MAX_TICKS && all.length <= RAIL_MAX_TICKS) return all
  const current = currentMarker.value
  const keep = new Set<string>()
  const chapters = all.filter((marker) => marker.chapter === true)
  const chapterLimit = Math.floor(RAIL_MAX_TICKS / 2)
  if (chapters.length <= chapterLimit) {
    for (const marker of chapters) keep.add(marker.key)
  } else {
    for (let index = 0; index < chapterLimit; index++) {
      const at = chapterLimit <= 1 ? 0 : Math.round(index * (chapters.length - 1) / (chapterLimit - 1))
      const marker = chapters[at]
      if (marker !== undefined) keep.add(marker.key)
    }
  }
  const first = all[0]
  const last = all.at(-1)
  if (first !== undefined) keep.add(first.key)
  if (last !== undefined) keep.add(last.key)
  const active = all.find((marker) => marker.key === current)
  if (active !== undefined) keep.add(active.key)
  const optional = all.filter((marker) => marker.chapter !== true)
  const room = Math.max(1, RAIL_MAX_TICKS - keep.size)
  const stride = Math.max(1, Math.ceil(optional.length / room))
  for (let index = 0; index < optional.length; index += stride) keep.add(optional[index]!.key)
  return all.filter((marker) => keep.has(marker.key))
})
const railHeight = computed(() => Math.min(RAIL_MAX_HEIGHT_PX, (displayedMarkers.value.length - 1) * RAIL_PITCH_PX))
const jumpTarget = ref<number>()
let jumpTimer: ReturnType<typeof setTimeout> | undefined
let jumpFrame: number | undefined
let endFrame: number | undefined
/** Guard window for programmatic scroll-to-end updates so tall streaming blocks don't drop auto-follow. */
let autoScrollingUntil = 0
/** Last turn row index jumped to by `jumpAdjacentTurn` and scroll position at that moment. */
let lastAdjacentJump: { index: number; scrollTop: number } | undefined
let lastErrorJump: { index: number; scrollTop: number } | undefined
const revealedWorkItem = ref<string>()
const revealWorkNonce = ref(0)
const activeRevealWorkItem = computed(() => find.open.value ? find.revealedWorkItem.value : revealedWorkItem.value)
const activeRevealWorkNonce = computed(() => find.open.value ? find.index.value : revealWorkNonce.value)

function cancelEndFrame(): void {
  if (endFrame !== undefined && typeof cancelAnimationFrame === "function") cancelAnimationFrame(endFrame)
  endFrame = undefined
}

/** Batches streaming scroll-to-end work into one frame, applying synchronously before paint. */
function scheduleToEnd(): void {
  if (typeof requestAnimationFrame !== "function") {
    void toEnd()
    return
  }
  if (endFrame !== undefined) return
  endFrame = requestAnimationFrame(() => {
    endFrame = undefined
    if (!following.value) return
    const element = viewport.value
    if (element === undefined) return
    autoScrollingUntil = performance.now() + 120
    element.scrollTop = element.scrollHeight
  })
}

let markerJumpSeq = 0

/** Scrolls the message at `index` into the middle of the view and marks it for a moment. */
function jumpTo(index: number, behavior: "smooth" | "auto" = "auto"): void {
  ++markerJumpSeq
  lastAdjacentJump = undefined
  lastErrorJump = undefined
  settle()
  following.value = false
  autoScrollingUntil = 0
  cancelEndFrame()
  virtualizer.value.scrollToIndex(index, { align: "center", behavior })
  jumpTarget.value = index
  clearTimeout(jumpTimer)
  jumpTimer = setTimeout(() => { jumpTarget.value = undefined }, 1600)
  if (jumpFrame !== undefined && typeof cancelAnimationFrame === "function") cancelAnimationFrame(jumpFrame)
  jumpFrame = undefined
  if (typeof requestAnimationFrame === "function") {
    jumpFrame = requestAnimationFrame(() => {
      jumpFrame = undefined
      if (jumpTarget.value === index) virtualizer.value.scrollToIndex(index, { align: "center", behavior: "auto" })
    })
  }
}

function findMessageIndex(sequence: number): number {
  for (let index = 0; index < count.value; index++) {
    const entry = rowAt(index)
    if ((entry.kind === "chapter" && entry.sequence === sequence) || (entry.kind === "row" && (entry.row.kind === "user" || entry.row.kind === "assistant") && entry.row.sequence === sequence)) {
      return index
    }
  }
  return -1
}

/** Scrolls to the message, or the chapter, whose event is at `sequence`; false when it is not loaded. */
function jumpToMessage(sequence: number): boolean {
  let index = findMessageIndex(sequence)
  let filterReset = false
  if (index === -1 && contentFilter.value !== "all") {
    contentFilter.value = "all"
    index = findMessageIndex(sequence)
    filterReset = index !== -1
  }
  if (index === -1) return false
  if (filterReset) {
    const seq = ++markerJumpSeq
    void nextTick(() => {
      if (unmounted || !attached || seq !== markerJumpSeq) return
      const fresh = findMessageIndex(sequence)
      if (fresh !== -1) jumpTo(fresh, "auto")
    })
  } else {
    jumpTo(index, "auto")
  }
  return true
}

function findRowKeyTarget(key: string): { index: number; entry: DisplayRow; workItemId?: string } | undefined {
  for (let index = 0; index < count.value; index++) {
    const entry = rowAt(index)
    if (entry.kind === "work") {
      const matching = entry.items.find((item) => item.id === key)
      if (entry.key === key || matching !== undefined) {
        return { index, entry, ...(matching?.kind === "tool" ? { workItemId: matching.id } : {}) }
      }
      continue
    }
    if (entry.key === key) return { index, entry }
  }
  return undefined
}

/** Scrolls to the row with this key (or the work group holding that step), opening the group when folded. */
function jumpToRowKey(key: string): boolean {
  let target = findRowKeyTarget(key)
  let filterReset = false
  if (target === undefined && contentFilter.value !== "all") {
    contentFilter.value = "all"
    target = findRowKeyTarget(key)
    filterReset = target !== undefined
  }
  if (target === undefined) return false
  const { index, entry, workItemId } = target
  if (entry.kind === "work") {
    if (expandedGroups.value[entry.key] !== true) expandedGroups.value = { ...expandedGroups.value, [entry.key]: true }
    if (workItemId !== undefined) {
      revealedWorkItem.value = workItemId
      revealWorkNonce.value += 1
      expandedItems.value = { ...expandedItems.value, [workItemId]: true }
    }
  } else if (entry.kind === "row" && entry.row.kind === "intelligence-audit") {
    expandedAudits.value = { ...expandedAudits.value, [entry.row.key]: true }
  }
  if (filterReset) {
    const seq = ++markerJumpSeq
    void nextTick(() => {
      if (unmounted || !attached || seq !== markerJumpSeq) return
      const fresh = findRowKeyTarget(key)
      if (fresh !== undefined) jumpTo(fresh.index, "auto")
    })
  } else {
    jumpTo(index, "auto")
  }
  return true
}

/** Jumps to the previous or next loaded turn, or loads the history back to it; false at the ends. */
function jumpAdjacentTurn(direction: -1 | 1): boolean {
  const turns = markers.value.filter((marker) => marker.chapter !== true)
  if (turns.length === 0) return false
  const element = viewport.value
  const offset = element === undefined
    ? readingOffset.value
    : element.scrollTop - (list.value?.offsetTop ?? 0) + element.clientHeight / 2
  const currentScrollTop = element?.scrollTop ?? 0
  let index = virtualRows.value.find((item) => item.end > offset)?.index ?? 0
  if (lastAdjacentJump !== undefined && Math.abs(currentScrollTop - lastAdjacentJump.scrollTop) < 8) {
    index = lastAdjacentJump.index
  }
  let position = -1
  for (let at = 0; at < turns.length; at++) {
    const marker = turns[at]!
    if (marker.index !== undefined && marker.index <= index) position = at
  }
  if (position === -1 && direction === -1) {
    let earlier: RailMarker | undefined
    for (const marker of turns) {
      if (marker.index !== undefined) break
      earlier = marker
    }
    if (earlier === undefined) return false
    lastAdjacentJump = undefined
    void jumpToMarker(earlier)
    return true
  }
  let next: RailMarker | undefined
  if (position === -1 && direction === 1) {
    next = turns.find((marker) => marker.index !== undefined)
  } else {
    next = turns[position + direction]
  }
  if (next === undefined) return false
  if (next.index !== undefined) {
    jumpTo(next.index)
    lastAdjacentJump = { index: next.index, scrollTop: element?.scrollTop ?? 0 }
    if (typeof requestAnimationFrame === "function") {
      requestAnimationFrame(() => {
        if (lastAdjacentJump !== undefined && viewport.value !== undefined) {
          lastAdjacentJump = { index: lastAdjacentJump.index, scrollTop: viewport.value.scrollTop }
        }
      })
    }
    return true
  }
  lastAdjacentJump = undefined
  void jumpToMarker(next)
  return true
}
function openOutline(): boolean {
  if (contentsRef.value === undefined) return false
  void contentsRef.value.open()
  return true
}

defineExpose({ jumpToMessage, jumpToRowKey, jumpToLatest, jumpAdjacentTurn, jumpToNextError, toggleAllWork, openOutline, openFind, dismissFind })

/** Jumps to a rail marker's message, loading the history back to it first when it is not loaded. */
async function jumpToMarker(marker: RailMarker): Promise<void> {
  if (marker.index !== undefined) {
    jumpTo(marker.index)
    return
  }
  if (contentFilter.value !== "all" && jumpToMessage(marker.sequence)) return
  const seq = ++markerJumpSeq
  following.value = false
  const loaded = await props.loadThrough?.(marker.sequence) ?? false
  if (unmounted || !attached || seq !== markerJumpSeq) return
  await nextTick()
  if (unmounted || !attached || seq !== markerJumpSeq) return
  if (!loaded || !jumpToMessage(marker.sequence)) toast.push({ tone: "danger", title: t("timeline.messageUnavailable") })
}

/** Jumps directly to the next error row or failed tool step in the visible transcript, expanding collapsed work groups as needed. */
function jumpToNextError(): boolean {
  const entries = [...visibleSettled.value, ...visibleActive.value]
  const targets: Array<{ index: number; groupKey?: string; itemId?: string }> = []
  for (let at = 0; at < entries.length; at++) {
    const entry = entries[at]!
    if (entry.kind === "row") {
      if (entry.row.kind === "error" || (entry.row.kind === "shell" && (entry.row.status === "failed" || (entry.row.exit !== undefined && entry.row.exit !== "0")))) {
        targets.push({ index: at })
      }
    } else if (entry.kind === "work") {
      const failed = entry.items.find((item) => item.kind === "tool" && (item.status === "error" || item.result?.isError === true))
      if (failed !== undefined) targets.push({ index: at, groupKey: entry.key, itemId: failed.id })
    }
  }
  if (targets.length === 0) {
    if (contentFilter.value !== "all" && filterStats.value.errors > 0) {
      contentFilter.value = "all"
      const seq = ++markerJumpSeq
      void nextTick(() => {
        if (unmounted || !attached || seq !== markerJumpSeq) return
        jumpToNextError()
      })
      return true
    }
    return false
  }
  const element = viewport.value
  const offset = element === undefined
    ? readingOffset.value
    : element.scrollTop - (list.value?.offsetTop ?? 0) + element.clientHeight / 2
  const currentScrollTop = element?.scrollTop ?? 0
  let current = virtualRows.value.find((item) => item.end > offset)?.index ?? -1
  if (lastErrorJump !== undefined && Math.abs(currentScrollTop - lastErrorJump.scrollTop) < 8) {
    current = lastErrorJump.index
  }
  const next = targets.find((target) => target.index > current) ?? targets[0]!
  if (next.groupKey !== undefined && expandedGroups.value[next.groupKey] !== true) {
    expandedGroups.value = { ...expandedGroups.value, [next.groupKey]: true }
  }
  if (next.itemId !== undefined) {
    revealedWorkItem.value = next.itemId
    revealWorkNonce.value += 1
    expandedItems.value = { ...expandedItems.value, [next.itemId]: true }
  }
  jumpTo(next.index)
  lastErrorJump = { index: next.index, scrollTop: element?.scrollTop ?? 0 }
  if (typeof requestAnimationFrame === "function") {
    requestAnimationFrame(() => {
      if (lastErrorJump !== undefined && viewport.value !== undefined) {
        lastErrorJump = { index: lastErrorJump.index, scrollTop: viewport.value.scrollTop }
      }
    })
  }
  return true
}

/**
 * Per turn summary, by its key: the turn's last reply, the message that started it, and that message's
 * row key where a retry can send it again.
 */
type TurnFooter = { reply?: string; prompt?: number; promptKey?: string }
type TurnTail = { reply?: { key: string; text: string }; prompt?: number; promptKey?: string }
type TurnScan = { footers: Map<string, TurnFooter>; replies: Set<string>; errorPrompts: Map<string, string>; tail: TurnTail }
function scanTurns(entries: readonly DisplayRow[], initial?: TurnTail): TurnScan {
  const footers = new Map<string, TurnFooter>()
  /** The replies a footer copies and reads, which then show no actions of their own. */
  const replies = new Set<string>()
  const errorPrompts = new Map<string, string>()
  let reply = initial?.reply
  let prompt = initial?.prompt
  let promptKey = initial?.promptKey
  for (const entry of entries) {
    if (entry.kind !== "row") continue
    const row = entry.row
    if (row.kind === "user") {
      prompt = row.sequence
      // A message sent while a turn ran has no rest point before it to fork at: the turn's retry
      // sends again the message that started the turn.
      if (row.midTurn !== true) promptKey = row.key
      reply = undefined
    } else if (row.kind === "assistant" && row.text.trim() !== "") {
      reply = { key: row.key, text: row.text }
    } else if (row.kind === "error") {
      if (promptKey !== undefined) errorPrompts.set(row.key, promptKey)
    } else if (row.kind === "turn-summary") {
      footers.set(row.key, { ...(reply === undefined ? {} : { reply: reply.text }), ...(prompt === undefined ? {} : { prompt }), ...(promptKey === undefined ? {} : { promptKey }) })
      if (reply !== undefined) replies.add(reply.key)
      reply = undefined
      prompt = undefined
      promptKey = undefined
    }
  }
  return { footers, replies, errorPrompts, tail: { ...(reply === undefined ? {} : { reply }), ...(prompt === undefined ? {} : { prompt }), ...(promptKey === undefined ? {} : { promptKey }) } }
}
const settledTurns = computed(() => scanTurns(settled.value))
const activeTurns = computed(() => scanTurns(active.value, settledTurns.value.tail))
const noFooter: TurnFooter = {}
function footerOf(key: string): TurnFooter {
  return settledTurns.value.footers.get(key) ?? activeTurns.value.footers.get(key) ?? noFooter
}
function errorPromptKey(key: string): string | undefined {
  return settledTurns.value.errorPrompts.get(key) ?? activeTurns.value.errorPrompts.get(key)
}
function hasReplyActions(key: string): boolean {
  return settledTurns.value.replies.has(key) || activeTurns.value.replies.has(key)
}

/** The footers' clock: their times read now, then minutes and hours ago. */
const clock = ref(Date.now())
let clockTimer: ReturnType<typeof setInterval> | undefined
function startClock(): void {
  if (clockTimer !== undefined || !attached) return
  clock.value = Date.now()
  clockTimer = setInterval(() => { clock.value = Date.now() }, 30_000)
}
function stopClock(): void {
  clearInterval(clockTimer)
  clockTimer = undefined
}
function turnTime(at: number): string {
  return formatTurnTime(new Date(at), locale.value, clock.value)
}
/** How long a turn took, read beside the time it ended. */
function workedFor(durationMs: number): string {
  return t("timeline.workedFor", { duration: formatElapsedSeconds(durationMs, locale.value) })
}
/** When the turn ended and how long it took; below, what its model calls reported. */
function turnTimeDetail(row: Extract<TimelineRow, { kind: "turn-summary" }>): string {
  const time = formatTimelineTimestamp(new Date(row.at), locale.value)
  const when = row.durationMs === undefined ? time : `${time} · ${t("timeline.workedFor", { duration: formatElapsedSeconds(row.durationMs, locale.value) })}`
  return row.usage === undefined ? when : `${when}\n${turnUsageDetail(row)}`
}
const turnPrice = computed(() => props.model === undefined ? undefined : models.priceOf(props.model))
function turnCostOf(usage: UsageTotals): number | undefined {
  const price = turnPrice.value
  return price === undefined ? undefined : costOf(usage, price)
}
function turnCostText(row: Extract<TimelineRow, { kind: "turn-summary" }>): string | undefined {
  const usage = row.usage
  if (usage === undefined) return undefined
  const price = turnPrice.value
  if (price === undefined) return undefined
  const value = costOf(usage, price)
  if (!Number.isFinite(value) || value <= 0) return undefined
  return formatUsd(value, locale.value)
}
function turnThinkingText(row: Extract<TimelineRow, { kind: "turn-summary" }>): string | undefined {
  const usage = row.usage
  const reasoning = usage?.reasoningTokens
  if (usage === undefined || reasoning === undefined || reasoning <= 0 || usage.completionTokens <= 0) return undefined
  const share = Math.min(1, reasoning / usage.completionTokens)
  if (share < 0.5) return undefined
  return t("timeline.thinkingShare", { percent: `${Math.round(share * 100)}%` })
}
/** Structured token, thinking, cost and cache-saving breakdown for a turn's footer tooltip. */
function turnUsageDetail(row: Extract<TimelineRow, { kind: "turn-summary" }>): string {
  const usage = row.usage
  if (usage === undefined) return turnTimeDetail(row)
  const price = turnPrice.value
  const cost = price === undefined ? undefined : formatUsd(costOf(usage, price), locale.value)
  const saved = price === undefined ? undefined : cacheSavings(usage, price)
  const lines = [
    `${t("usage.prompt")}: ${formatTokens(usage.promptTokens)}`,
    `${t("usage.cacheRead")}: ${usage.cacheReadTokens === undefined ? "—" : formatTokens(usage.cacheReadTokens)}`,
    `${t("usage.cacheWrite")}: ${usage.cacheWriteTokens === undefined ? "—" : formatTokens(usage.cacheWriteTokens)}`,
    `${t("usage.completion")}: ${formatTokens(usage.completionTokens)}`,
    `${t("usage.thinking")}: ${usage.reasoningTokens === undefined ? "—" : formatTokens(usage.reasoningTokens)}`,
    `${t("usage.estimatedCost")}: ${cost ?? "—"}`,
    `${t("usage.cacheSavings")}: ${saved !== undefined && saved > 0 ? formatUsd(saved, locale.value) ?? "—" : "—"}`,
  ]
  if (cachePillTone(usage) === "warning") lines.push(t("timeline.cacheLowHint"))
  return lines.join("\n")
}
function cachePillTone(usage: UsageTotals): "primary" | "warning" | "muted" {
  const hit = cacheHitRatio(usage)
  if (hit !== undefined && (usage.cacheReadTokens ?? 0) > 0 && hit >= 0.75) return "primary"
  if (usage.promptTokens >= 8000 && (hit ?? 0) < 0.30) return "warning"
  return "muted"
}
const liveTelemetry = computed(() => {
  const parts: string[] = []
  const steps = props.activeTurnSteps ?? 0
  if (steps > 0) parts.push(t("timeline.liveSteps", { count: steps }, steps))
  const usage = props.activeTurnUsage
  if (usage !== undefined && usage.totalTokens > 0) {
    const cost = turnCostOf(usage)
    const formattedCost = cost !== undefined && Number.isFinite(cost) && cost > 0 ? formatUsd(cost, locale.value) : undefined
    parts.push(formattedCost ? `${formatTokens(usage.totalTokens)} tok (${formattedCost})` : `${formatTokens(usage.totalTokens)} tok`)
  }
  return parts.join(" · ")
})
function cachePillText(usage: UsageTotals): string {
  const hit = cacheHitRatio(usage)
  if (hit !== undefined && (usage.cacheReadTokens ?? 0) > 0) return t("timeline.cacheHit", { share: formatShare(hit), tokens: formatTokens(usage.promptTokens) })
  return t("timeline.cacheTokens", { tokens: formatTokens(usage.promptTokens) })
}
function openTurnDetails(): void {
  const sessionId = props.sessionId
  if (sessionId === undefined || !detailAvailable.value) return
  panes.show(sessionId, "details")
}

const copiedTurn = ref<string>()
let copiedTimer: ReturnType<typeof setTimeout> | undefined
async function copyReply(key: string, text: string): Promise<void> {
  try {
    await copyText(shown(replyWords(text, t)))
    if (unmounted) return
    copiedTurn.value = key
    clearTimeout(copiedTimer)
    copiedTimer = setTimeout(() => { copiedTurn.value = undefined }, 1500)
  } catch {
    if (!unmounted) toast.push({ tone: "danger", title: t("chat.copyFailed") })
  }
}
function hasReplyCodeBlocks(text: string): boolean {
  return extractCodeBlocks(replyWords(text, t)).length > 0
}
function openTurnCopyPicker(text: string): void {
  const markdown = replyWords(text, t)
  const blocks = extractCodeBlocks(markdown)
  if (blocks.length > 0) emit("pickCopy", markdown, blocks)
}
/** Opens a changed file from a work group's chip in the file panel, where the pane may show it. */
async function openWorkFile(path: string): Promise<void> {
  const sessionId = props.sessionId
  if (sessionId === undefined || !detailAvailable.value || !files.readable(sessionId)) return
  try {
    const opened = await files.open(sessionId, path, undefined, true)
    if (unmounted || props.sessionId !== sessionId) return
    if (!opened) {
      toast.push({ tone: "danger", title: t("terminal.fileNotInWorkspace"), description: path })
      return
    }
    panes.show(sessionId, "files")
  } catch (cause) {
    if (unmounted || props.sessionId !== sessionId) return
    toast.push({ tone: "danger", title: t("chat.openFailed"), description: cause instanceof Error ? cause.message : String(cause) })
  }
}

function openWorkChanges(): void {
  if (props.sessionId === undefined || !detailAvailable.value) return
  panes.show(props.sessionId, "changes")
}

const speechAvailable = readAloudSupported()
/** The turn summary whose reply is being read aloud. */
const reading = ref<string>()
function readAloud(key: string, text: string): void {
  if (reading.value === key) {
    reading.value = undefined
    stopSpeaking()
    return
  }
  const speech = speakableText(text)
  if (speech === "") {
    toast.push({ tone: "info", title: t("timeline.readAloudEmpty") })
    return
  }
  reading.value = key
  speak(speech, (failed) => {
    if (reading.value !== key) return
    reading.value = undefined
    if (failed) toast.push({ tone: "danger", title: t("timeline.readAloudFailed") })
  })
}
/**
 * Where the reader is, read from the rows on screen: the virtualizer may already count rows that
 * have yet to be laid out.
 */
function readingPlace(): ReadingPlace | undefined {
  const element = viewport.value
  if (element === undefined) return undefined
  const edge = element.getBoundingClientRect().top + element.clientTop
  for (const row of element.querySelectorAll<HTMLElement>(".virtual-timeline-row")) {
    const box = row.getBoundingClientRect()
    if (box.bottom > edge && row.dataset.key !== undefined) return { key: row.dataset.key, top: box.top - edge }
  }
  return undefined
}

/**
 * Loads earlier rows above the reader without moving what they read: the row at the top of the
 * view when the rows arrive stays where it was. That is read as they arrive, not as the load
 * starts, so a scroll the reader made meanwhile, as a flick carries on, stays too.
 */
async function showOlder(load = props.loadOlder): Promise<boolean> {
  following.value = false
  const arrival = { place: readingPlace(), arrived: false }
  arriving = arrival
  try {
    if (!(await load?.())) return false
    await nextTick()
  } finally {
    if (arriving === arrival) arriving = undefined
  }
  const element = viewport.value
  const place = arrival.place
  if (!arrival.arrived || place === undefined || element === undefined) return true
  const index = visibleSettled.value.findIndex((row) => String(row.key) === place.key)
  const activeIndex = index === -1 ? visibleActive.value.findIndex((row) => String(row.key) === place.key) : -1
  const position = index >= 0 ? index : activeIndex < 0 ? -1 : visibleSettled.value.length + activeIndex
  if (position === -1) return true
  virtualizer.value.getTotalSize()
  const start = virtualizer.value.measurementsCache[position]?.start
  if (start !== undefined) element.scrollTop = start + (list.value?.offsetTop ?? 0) - place.top
  return true
}

// Read before the rows that arrived are laid out, and before measuring them moves the view.
watch(settledRows, () => {
  if (arriving === undefined) return
  arriving.place = readingPlace() ?? arriving.place
  arriving.arrived = true
}, { flush: "pre" })

/**
 * Earlier history loads by itself as the reader nears the top, as Claude Code's transcript does,
 * and while the rows loaded do not fill the view. A failed load waits for its retry.
 */
function loadOlderNearTop(): void {
  const element = viewport.value
  const load = props.loadOlder
  if (!attached || element === undefined || !element.isConnected || load === undefined || fetchingOlder || props.loadingOlder || props.olderError || returning !== undefined) return
  if (element.scrollTop > Math.max(OLDER_PREFETCH_PX, element.clientHeight)) return
  const fits = element.scrollHeight - element.clientHeight <= 1
  // Following the end of rows taller than the view: it has yet to scroll there.
  if (following.value && !fits) return
  fetchingOlder = true
  // Rows that fit keep following their end; anywhere else the reader keeps their row.
  const done: Promise<boolean> = following.value ? load() : showOlder()
  // Retry only after rows arrived: a load turned away while history resyncs would otherwise
  // retry in place, spinning the microtask queue until the resync never gets to run.
  void done.then((loaded) => {
    fetchingOlder = false
    if (attached && loaded) void nextTick(loadOlderNearTop)
  }, () => {
    fetchingOlder = false
  })
}

watch(() => props.loadingOlder === true, (loading) => {
  clearTimeout(slowOlderTimer)
  if (loading) slowOlderTimer = setTimeout(() => { slowOlder.value = true }, 250)
  else slowOlder.value = false
})
watch(() => props.loadOlder, () => { if (attached) void nextTick(loadOlderNearTop) })

function measure(element: Element | ComponentPublicInstance | null): void {
  if (element === null) {
    virtualizer.value.measureElement(null)
    return
  }
  if (attached && element instanceof Element && element.isConnected) {
    virtualizer.value.measureElement(element)
  }
}

/**
 * The view follows new output from the end. Any move up by the reader leaves it, however small, so
 * output streaming in no longer pulls them back; moving back down near the end, or reaching it,
 * follows again. A move the reader did not make leaves it only when it lands far from the end, and
 * not when the view itself shrank, as when a prompt takes the composer's place: the resize then
 * brings the end back into view.
 */
let lastScrollOffset = 0
let readingFrame: number | undefined
let pendingReadingOffset = 0

function cancelReadingFrame(): void {
  if (readingFrame !== undefined && typeof cancelAnimationFrame === "function") cancelAnimationFrame(readingFrame)
  readingFrame = undefined
}

function onScroll(): void {
  const element = viewport.value
  if (element === undefined) return
  clearQuoteCheck()
  hideQuotePill()
  const top = element.scrollTop
  const distance = element.scrollHeight - top - element.clientHeight
  const up = pressing ? top < lastTop : handMove !== undefined && performance.now() - handMove.at < 500 ? handMove.up : undefined
  const resizing = lastHeight !== undefined && lastHeight !== element.clientHeight
  lastHeight = element.clientHeight
  const autoScrolling = endFrame !== undefined || performance.now() < autoScrollingUntil
  if (distance <= 1) following.value = true
  else if (up === undefined ? distance > FOLLOW_THRESHOLD_PX && !resizing && !autoScrolling : up) {
    following.value = false
    autoScrollingUntil = 0
    cancelEndFrame()
  }
  else if (up === false && distance <= FOLLOW_THRESHOLD_PX) following.value = true
  if (up !== undefined && lastAdjacentJump !== undefined && Math.abs(top - lastAdjacentJump.scrollTop) >= 8) lastAdjacentJump = undefined
  if (up !== undefined && lastErrorJump !== undefined && Math.abs(top - lastErrorJump.scrollTop) >= 8) lastErrorJump = undefined
  lastTop = top
  const listOffset = top - (list.value?.offsetTop ?? 0)
  if (element.isConnected) lastScrollOffset = listOffset
  const nextReadingOffset = listOffset + element.clientHeight / 3
  if (typeof requestAnimationFrame !== "function") {
    readingOffset.value = nextReadingOffset
  } else {
    pendingReadingOffset = nextReadingOffset
    if (readingFrame === undefined) {
      readingFrame = requestAnimationFrame(() => {
        readingFrame = undefined
        if (attached) readingOffset.value = pendingReadingOffset
      })
    }
  }
  loadOlderNearTop()
}

/** The reader moves the view: a move up stops following at once, before output can pull it back. */
function moved(up: boolean): void {
  settle()
  handMove = { up, at: performance.now() }
  if (up) {
    autoScrollingUntil = 0
    cancelEndFrame()
    if ((viewport.value?.scrollTop ?? 0) > 0) following.value = false
  }
}

function onWheel(event: WheelEvent): void {
  if (event.deltaY !== 0) moved(event.deltaY < 0)
}

const KEYS_UP = new Set(["ArrowUp", "PageUp", "Home"])
const KEYS_DOWN = new Set(["ArrowDown", "PageDown", "End"])
function onKey(event: KeyboardEvent): void {
  if (event.isComposing || event.keyCode === 229) return
  settle()
  const target = event.target
  if (target instanceof HTMLElement && (target.isContentEditable || ["INPUT", "TEXTAREA", "SELECT"].includes(target.tagName))) return
  if (KEYS_UP.has(event.key) || (event.key === " " && event.shiftKey)) moved(true)
  else if (KEYS_DOWN.has(event.key) || event.key === " ") moved(false)
}

function onTouchStart(event: TouchEvent): void {
  settle()
  touchY = event.touches[0]?.clientY
}

function onTouchMove(event: TouchEvent): void {
  const y = event.touches[0]?.clientY
  // A finger moving down brings earlier rows into view.
  if (y !== undefined && touchY !== undefined && y !== touchY) moved(y > touchY)
  touchY = y
}

function pressed(): void {
  pressing = true
  settle()
}

function released(): void {
  pressing = false
}

async function toEnd(): Promise<void> {
  await nextTick()
  if (!following.value) return
  const element = viewport.value
  if (element !== undefined) {
    autoScrollingUntil = performance.now() + 120
    element.scrollTop = element.scrollHeight
  }
}

function jumpToLatest(): void {
  ++markerJumpSeq
  lastAdjacentJump = undefined
  lastErrorJump = undefined
  following.value = true
  cancelEndFrame()
  void toEnd()
}

// New rows and rows that grow as they stream keep the end in view while following.
watch([count, totalSize, () => active.value.at(-1) ?? settled.value.at(-1), () => props.running, () => props.shellRuns?.length, () => props.shellRuns?.at(-1)?.output.length], () => {
  if (!attached) return
  if (returning !== undefined) returnToPlace()
  else if (following.value) scheduleToEnd()
  if (props.loadOlder !== undefined && (!following.value || lastHeight === undefined || totalSize.value <= lastHeight + 1)) {
    void nextTick(loadOlderNearTop)
  }
})

/**
 * Scrolls to the row being returned to. Rows show at an estimated height until they are
 * measured, so a try can fall short of it; each measurement tries again until the view gets
 * there or the reader scrolls. False when the row is gone.
 */
function returnToPlace(): boolean {
  const element = viewport.value
  if (returning === undefined || element === undefined) return false
  let index = -1
  for (let position = 0; position < count.value && index === -1; position++) if (rowAt(position).key === returning.row) index = position
  virtualizer.value.getTotalSize()
  const start = index === -1 ? undefined : virtualizer.value.measurementsCache[index]?.start
  if (start === undefined) {
    returning = undefined
    return false
  }
  const target = start + returning.offset + (list.value?.offsetTop ?? 0)
  element.scrollTop = target
  if (Math.abs(element.scrollTop - target) < 1) returning = undefined
  return true
}

function settle(): void {
  returning = undefined
}

// The cards and the queue below the view change its height without a scroll: keep the end in view.
const resized = new ResizeObserver(() => {
  if (viewport.value !== undefined) lastHeight = viewport.value.clientHeight
  if (returning === undefined && following.value) scheduleToEnd()
  void nextTick(loadOlderNearTop)
})
let observingResize = false
function attachResize(): void {
  if (observingResize || viewport.value === undefined) return
  observingResize = true
  resized.observe(viewport.value)
}
function detachResize(): void {
  observingResize = false
  resized.disconnect()
}
let globalListeners = false
function attachGlobalListeners(): void {
  if (globalListeners || typeof window === "undefined" || typeof document === "undefined") return
  globalListeners = true
  window.addEventListener("pointerup", released)
  window.addEventListener("pointercancel", released)
  document.addEventListener("mouseup", onDocumentMouseUp)
  document.addEventListener("selectionchange", onQuoteSelectionChange)
  document.addEventListener("pointerdown", onQuotePointerDown, true)
  document.addEventListener("keydown", onQuoteKeydown, true)
  document.addEventListener("contextmenu", onQuoteContextMenu, true)
}
function detachGlobalListeners(): void {
  if (!globalListeners) return
  globalListeners = false
  if (typeof window !== "undefined") {
    window.removeEventListener("pointerup", released)
    window.removeEventListener("pointercancel", released)
  }
  if (typeof document !== "undefined") {
    document.removeEventListener("mouseup", onDocumentMouseUp)
    document.removeEventListener("selectionchange", onQuoteSelectionChange)
    document.removeEventListener("pointerdown", onQuotePointerDown, true)
    document.removeEventListener("keydown", onQuoteKeydown, true)
    document.removeEventListener("contextmenu", onQuoteContextMenu, true)
  }
}

onMounted(() => {
  attached = true
  if (models.available && models.providers === undefined) void models.load()
  startClock()
  startTicker()
  attachGlobalListeners()
  attachResize()
  if (place !== undefined && !place.following && place.row !== undefined) {
    returning = { row: place.row, offset: place.offset }
    following.value = false
    if (returnToPlace()) return
    following.value = true
  }
  void toEnd().then(loadOlderNearTop)
})
/** Remembers where the reader is in the main transcript, so a `<KeepAlive>` tab can return there. */
function saveReadingPlace(): void {
  const element = viewport.value
  if (place === undefined || element === undefined) return
  const offset = element.isConnected ? element.scrollTop - (list.value?.offsetTop ?? 0) : lastScrollOffset
  const anchor = virtualizer.value.getVirtualItems().find((item) => item.end > offset)
  Object.assign(place, {
    following: following.value,
    row: anchor === undefined ? undefined : String(anchor.key),
    offset: anchor === undefined ? 0 : offset - anchor.start,
    groups: expandedGroups.value,
    items: expandedItems.value,
  })
}

/** Stops timers, speech and previews that cannot continue while the view is away. */
function releaseTransient(): void {
  pressing = false
  handMove = undefined
  touchY = undefined
  if (reading.value !== undefined) {
    stopSpeaking()
    reading.value = undefined
  }
  clearTimeout(jumpTimer)
  clearTimeout(copiedTimer)
  clearTimeout(slowOlderTimer)
  jumpTarget.value = undefined
  copiedTurn.value = undefined
  slowOlder.value = false
  if (jumpFrame !== undefined && typeof cancelAnimationFrame === "function") cancelAnimationFrame(jumpFrame)
  jumpFrame = undefined
  cancelEndFrame()
  cancelReadingFrame()
  imagePreview.value?.close()
}

onActivated(() => {
  attached = true
  attachGlobalListeners()
  startClock()
  if (props.running || props.criticActive !== undefined) startTicker()
  attachResize()
  void nextTick(() => {
    if (!attached) return
    const container = list.value
    if (container !== undefined) {
      for (const el of container.querySelectorAll(".virtual-timeline-row")) {
        if (el.isConnected) virtualizer.value.measureElement(el)
      }
    }
    if (jumpTarget.value !== undefined) return
    if (following.value) {
      void toEnd()
      return
    }
    if (returning !== undefined) {
      returnToPlace()
      return
    }
    const saved = place
    if (saved?.row === undefined) return
    returning = { row: saved.row, offset: saved.offset }
    if (!returnToPlace()) {
      returning = undefined
      following.value = true
      void toEnd()
    }
  })
})
onDeactivated(() => {
  ++markerJumpSeq
  saveReadingPlace()
  releaseTransient()
  attached = false
  stopTicker()
  stopClock()
  clearTimeout(copiedAuditTimer)
  clearQuoteCheck()
  hideQuotePill()
  find.close()
  detachGlobalListeners()
  detachResize()
})
onBeforeUnmount(() => {
  unmounted = true
  ++markerJumpSeq
  saveReadingPlace()
  releaseTransient()
  attached = false
  stopTicker()
  stopClock()
  clearTimeout(copiedAuditTimer)
  clearQuoteCheck()
  hideQuotePill()
  detachGlobalListeners()
  detachResize()
})
</script>

<template>
  <div ref="shell" class="timeline-shell" :data-variant="variant ?? 'main'" :data-view="view" :data-rail="showRail || undefined">
    <!-- Earlier history loads as the reader scrolls up; over the top of the view, a slow load shows and a failed one offers to try again. -->
    <div v-if="loadOlder && ((loadingOlder && slowOlder) || (olderError && !loadingOlder))" class="timeline-older-anchor">
      <p class="timeline-older" :role="loadingOlder ? 'status' : 'alert'" :data-find="find.open.value || undefined">
        <template v-if="loadingOlder"><LoaderCircle class="is-spinning" aria-hidden="true" />{{ t("timeline.loadingOlder") }}</template>
        <template v-else>{{ t("timeline.olderFailed") }}<button type="button" class="ui-button" data-variant="ghost" data-size="xs" @click="showOlder()">{{ t("timeline.retry") }}</button></template>
      </p>
    </div>
    <!-- Over the top of the view, as a browser's find bar. -->
    <div v-if="find.open.value" class="timeline-find-anchor">
      <TimelineFindBar
        ref="findBar"
        v-model:query="find.query.value"
        v-model:match-case="find.matchCase.value"
        v-model:use-regex="find.useRegex.value"
        v-model:scope="find.scope.value"
        :total="find.total.value"
        :current="find.index.value"
        :capped="find.capped.value"
        :settled="find.settledQuery.value"
        :invalid-regex="find.invalidRegex.value"
        :older="loadOlder !== undefined && loadThrough !== undefined"
        :loading-older="loadingOlder === true"
        @next="find.next"
        @previous="find.previous"
        @close="closeFind"
        @load-older="loadAllOlder"
      />
    </div>
    <div v-if="showContentFilterBar" class="timeline-filter-anchor">
      <div class="timeline-filter-bar" role="group" :aria-label="t('timeline.filterLabel')">
        <button type="button" class="ui-chip timeline-filter-pill" :aria-pressed="contentFilter === 'all'" @click="contentFilter = 'all'">{{ t("timeline.filterAll") }}</button>
        <button type="button" class="ui-chip timeline-filter-pill" :aria-pressed="contentFilter === 'chat'" @click="contentFilter = 'chat'">{{ t("timeline.filterChat") }}</button>
        <button v-if="filterStats.edits > 0 || contentFilter === 'edits'" type="button" class="ui-chip timeline-filter-pill" :aria-pressed="contentFilter === 'edits'" @click="contentFilter = 'edits'">{{ t("timeline.filterEdits") }}<span class="ui-badge" data-size="sm" data-mono>{{ filterStats.edits }}</span></button>
        <button v-if="filterStats.errors > 0 || contentFilter === 'errors'" type="button" class="ui-chip timeline-filter-pill" :data-tone="filterStats.errors > 0 ? 'danger' : undefined" :aria-pressed="contentFilter === 'errors'" @click="contentFilter = 'errors'">{{ t("timeline.filterErrors") }}<span class="ui-badge" data-size="sm" data-tone="danger" data-mono>{{ filterStats.errors }}</span></button>
        <button v-if="filterStats.audits > 0 || contentFilter === 'audits'" type="button" class="ui-chip timeline-filter-pill" :aria-pressed="contentFilter === 'audits'" @click="contentFilter = 'audits'">{{ t("timeline.filterAudits") }}<span class="ui-badge" data-size="sm" data-tone="primary" data-mono>{{ filterStats.audits }}</span></button>
        <button v-if="contentFilter === 'errors' && filterStats.errors > 0" type="button" class="ui-button timeline-filter-diagnose" data-variant="secondary" data-size="xs" @click="sendVisibleErrorsToAgent">
          <Wrench :size="12" aria-hidden="true" />{{ t("timeline.sendErrorsToAgent") }}
        </button>
        <button v-if="hasWorkGroups" type="button" class="ui-chip timeline-filter-pill" :aria-pressed="allWorkExpanded" v-tooltip="withKeys(t(allWorkExpanded ? 'timeline.collapseAllWork' : 'timeline.expandAllWork'), 'toggleAllWork')" @click="toggleAllWork">
          <ChevronsUpDown :size="12" aria-hidden="true" />{{ t(allWorkExpanded ? "timeline.collapseAllWork" : "timeline.expandAllWork") }}
        </button>
        <button v-if="contentFilter !== 'all'" type="button" class="ui-button timeline-filter-reset" data-variant="ghost" data-size="xs" @click="contentFilter = 'all'">{{ t("timeline.filterReset") }}</button>
        <button v-else-if="filterBarOpen && filterStats.errors === 0 && filterStats.audits === 0" type="button" class="ui-icon-button timeline-filter-close" data-variant="ghost" data-size="xs" :aria-label="t('common.close')" @click="filterBarOpen = false">
          <Minimize2 :size="12" aria-hidden="true" />
        </button>
      </div>
    </div>
    <div v-else-if="showQuietFilterToggle" class="timeline-filter-toggle-anchor">
      <button type="button" class="ui-icon-button timeline-filter-toggle" data-variant="ghost" data-size="xs" :aria-label="t('timeline.filterLabel')" v-tooltip="t('timeline.filterLabel')" @click="filterBarOpen = true">
        <SlidersHorizontal :size="13" aria-hidden="true" />
      </button>
    </div>
    <div ref="viewport" class="timeline app-scroll-viewport" @scroll.passive="onScroll" @wheel.passive="onWheel" @touchstart.passive="onTouchStart" @touchmove.passive="onTouchMove" @pointerdown="pressed" @keydown="onKey">
      <div v-if="count === 0 && contentFilter !== 'all'" class="timeline-empty timeline-filter-empty" role="status">
        <p>{{ t("timeline.filterEmpty") }}</p>
        <button type="button" class="ui-button" data-variant="secondary" data-size="sm" @click="contentFilter = 'all'">{{ t("timeline.filterReset") }}</button>
      </div>
      <p v-else-if="count === 0 && !running" class="timeline-empty">{{ empty ?? t("chat.emptyTimeline") }}</p>
      <div ref="list" class="virtual-timeline" :style="{ height: `${totalSize}px`, position: 'relative' }">
        <div
          v-for="item in virtualRows"
          :key="String(item.key)"
          :ref="measure"
          class="virtual-timeline-row"
          :class="{ 'is-jump-target': item.index === jumpTarget }"
          :data-index="item.index"
          :data-key="String(item.key)"
          :style="{ position: 'absolute', top: `${item.start}px`, left: 0, width: '100%' }"
        >
          <template v-for="entry in [rowAt(item.index)]" :key="entry.key">
            <TimelineWorkRow
              v-if="entry.kind === 'work'"
              :items="entry.items"
              :expanded="expandedGroups[entry.key]"
              :active-turn="running && item.index === count - 1"
              :item-expanded="itemExpanded"
              :reveal-item-id="activeRevealWorkItem"
              :reveal-nonce="activeRevealWorkNonce"
              :session-id="sessionId"
              :cwd="shellCwd"
              :file-pane="detailAvailable"
              @toggle="toggleGroup(entry.key, item.index)"
              @expand="expandGroup(entry.key)"
              @toggle-item="toggleItem"
              @set-items-expanded="setItemsExpanded"
              @open-image="imagePreview?.open($event)"
              @open-file="openWorkFile"
              @open-changes="openWorkChanges"
            />
            <div v-else-if="entry.kind === 'chapter'" class="timeline-chapter">
              <h2 class="timeline-chapter-title"><span data-find>{{ shown(entry.title) }}</span></h2>
              <p v-if="entry.summary" class="timeline-chapter-summary" data-find>{{ shown(entry.summary) }}</p>
            </div>
            <TimelineUserMessage v-else-if="entry.row.kind === 'user'" :key="`${props.sessionId ?? ''}:${props.branchId ?? ''}:${entry.row.key}`" :reveal="find.revealedUser.value === entry.row.key" :loop-run="entry.row.loopRun" :text="entry.row.text" :skills="entry.row.skills" :images="entry.row.images" :at="entry.row.at" :quotable="quotable" :branchable="branchable === true" :rewindable="rewindable === true && entry.row.midTurn !== true" :edit="entry.row.midTurn === true ? undefined : edit" :edit-blocked="editBlocked" :row-key="entry.row.key" :ref="(row) => trackUserRow(entry.row.key, row)" @branch="onBranch(entry.row, $event)" @rewind="emit('rewind', entry.row)" @quote="emit('quote', $event)" @open-image="(src, gallery) => imagePreview?.open(src, gallery)" @contextmenu.prevent="messageMenu?.open($event, entry.row)" />
            <TimelineAssistantMessage v-else-if="entry.row.kind === 'assistant'" :text="entry.row.text" :final="!entry.row.streaming" :message-id="entry.row.key" :actions="!hasReplyActions(entry.row.key)" :reply="entry.row.key === replyKey ? reply : undefined" :quote="quotable ? quoteReply : undefined" @contextmenu.prevent="messageMenu?.open($event, entry.row)" />
            <button
              v-else-if="entry.row.kind === 'line'"
              type="button"
              class="timeline-line-marker"
              :disabled="entry.row.failed === true"
              :aria-label="t('lines.openLine', { name: shown(purposeText(t, entry.row.purpose) || shortId(entry.row.branchId)) })"
              @click="entry.row.failed !== true && emit('openLine', entry.row.branchId)"
            >
              <GitBranch :size="14" aria-hidden="true" />
              <span class="timeline-line-name">{{ shown(purposeText(t, entry.row.purpose) || shortId(entry.row.branchId)) }}</span>
              <code>{{ shortId(entry.row.branchId) }}</code>
              <span v-if="entry.row.failed" class="timeline-line-failed">{{ t("lines.state.creationFailed") }}</span>
              <span v-else-if="entry.row.before" class="timeline-line-cut">{{ t("timeline.beforeMessage", { message: shown(entry.row.before) }) }}</span>
            </button>
            <button v-else-if="entry.row.kind === 'member-result'" type="button" class="timeline-member-result" :data-status="entry.row.status" @click="emit('openMember', entry.row.requestId)">
              <span class="timeline-member-head">
                <span class="timeline-member-state" :data-status="entry.row.status" aria-hidden="true">
                  <CircleCheck v-if="entry.row.status === 'completed'" :size="14" />
                  <CircleX v-else-if="entry.row.status === 'failed'" :size="14" />
                  <Ban v-else :size="14" />
                </span>
                <span class="ui-badge timeline-member-status" data-size="sm" :data-tone="memberStatusTone(entry.row.status)">{{ t(`members.status.${entry.row.status}`) }}</span>
                <span class="timeline-member-task" data-find>{{ shown(entry.row.task || t("members.member")) }}</span>
                <span v-if="entry.row.worktree" class="timeline-member-worktree" role="img" :aria-label="t('members.worktree')" v-tooltip="t('members.worktreeHint')">
                  <GitBranch :size="12" aria-hidden="true" />
                </span>
                <span v-if="entry.row.durationMs !== undefined" class="timeline-member-duration">{{ formatElapsedSeconds(entry.row.durationMs, locale) }}</span>
                <span class="timeline-member-open" aria-hidden="true">{{ t("members.openDetails") }}<ChevronRight :size="12" /></span>
              </span>
              <span v-if="entry.row.summary" class="timeline-member-summary" data-find>{{ shown(entry.row.summary) }}</span>
            </button>
            <p v-else-if="entry.row.kind === 'line-ended'" class="timeline-notice">
              {{ entry.row.issuer === "itself" ? t("timeline.lineEndedItself") : entry.row.issuer === "operation" ? t("timeline.lineEndedByOperation") : t("timeline.lineEndedWith", { id: entry.row.ancestor ?? "" }) }}
            </p>
            <p v-else-if="entry.row.kind === 'source-message'" class="timeline-line-notice">
              <span class="timeline-line-from">{{ t("timeline.fromLine", { id: entry.row.from }) }}<template v-if="entry.row.steer"> {{ t("timeline.steer") }}</template><template v-if="entry.row.final">, {{ t("timeline.final") }}</template></span>
              <span data-find>{{ shown(entry.row.body) }}</span>
            </p>
            <p v-else-if="entry.row.kind === 'source-idle'" class="timeline-line-notice">{{ t("timeline.lineWaiting", { id: entry.row.branch, status: entry.row.status }) }}</p>
            <p v-else-if="entry.row.kind === 'source-ended'" class="timeline-line-notice">{{ t("timeline.lineEnded", { id: entry.row.branch }) }}</p>
            <div v-else-if="entry.row.kind === 'error'" class="notice-row error-row">
              <template v-for="classified in [classifyError(entry.row.text)]" :key="entry.row.key">
                <div class="error-heading">
                  <div class="error-copy-block">
                    <strong v-if="classified.headingKey !== undefined" role="alert" data-find>{{ t(classified.headingKey) }}</strong>
                    <span v-else role="alert" data-find>{{ shown(entry.row.text) }}</span>
                    <p v-if="classified.hintKey !== undefined" class="error-hint">{{ t(classified.hintKey) }}</p>
                  </div>
                  <div class="error-actions">
                    <button type="button" class="ui-icon-button error-copy" data-variant="ghost" data-size="xs" :aria-label="t('timeline.copyError')" v-tooltip="t('timeline.copyError')" @click="copyErrorText(entry.row.text)">
                      <Copy aria-hidden="true" />
                    </button>
                    <button v-if="classified.kind === 'auth' && !soloWindow" type="button" class="ui-button" data-variant="secondary" data-size="sm" @click="emit('openProviders')">
                      <SlidersHorizontal aria-hidden="true" />{{ t("timeline.openProviders") }}
                    </button>
                    <template v-if="!running && quotable && entry.row.turnEnd !== undefined && entry.row.turnEnd === continuableTurn">
                      <span v-if="autoRecovery !== undefined && autoRecovery.turnEnd === entry.row.turnEnd" class="error-auto-recovery" role="status">
                        <LoaderCircle :size="13" class="is-spinning" aria-hidden="true" />
                        <span>{{ autoRecovery.running
                          ? t(autoRecovery.kind === "compact-and-retry" ? "timeline.autoCompactingNow" : "timeline.autoRetryingNow")
                          : t(autoRecovery.kind === "compact-and-retry" ? "timeline.autoCompactCountdown" : "timeline.autoRetryCountdown", {
                              seconds: autoRecovery.remainingSec,
                              attempt: autoRecovery.attempt,
                              max: autoRecovery.maxAttempts,
                            }) }}</span>
                        <button v-if="!autoRecovery.running" type="button" class="ui-button" data-variant="ghost" data-size="xs" @click="emit('cancelAutoRecovery')">{{ t("timeline.cancelAutoRetry") }}</button>
                      </span>
                      <button v-if="classified.kind === 'context-limit' && canCompact" type="button" class="ui-button" data-variant="primary" data-size="sm" @click="emit('compactAndRetry')">
                        <Minimize2 aria-hidden="true" />{{ t("timeline.compactAndRetry") }}
                      </button>
                      <button type="button" class="ui-button" data-variant="secondary" data-size="sm" @click="emit('retry')"><RotateCcw aria-hidden="true" />{{ t("timeline.retry") }}</button>
                      <RetryMenu v-if="retryTurn !== undefined && errorPromptKey(entry.row.key) !== undefined" :retry="retryTurn" :prompt-key="errorPromptKey(entry.row.key)!" />
                    </template>
                  </div>
                </div>
                <details v-if="classified.headingKey !== undefined" class="stream-failure-detail ui-disclosure">
                  <summary><ChevronRight class="ui-disclosure-icon" aria-hidden="true" />{{ t("timeline.errorDetails") }}</summary>
                  <p>{{ shown(entry.row.text) }}</p>
                </details>
              </template>
            </div>
            <div v-else-if="entry.row.kind === 'interrupted'" class="notice-row interrupted-row">
              <span data-find>{{ t(entry.row.cause === "quit" ? "timeline.interruptedQuit" : "timeline.interruptedRestart") }}</span>
              <span v-if="!running && quotable && autoRecovery !== undefined && autoRecovery.turnEnd === entry.row.turnEnd" class="error-auto-recovery" role="status">
                <LoaderCircle :size="13" class="is-spinning" aria-hidden="true" />
                <span>{{ autoRecovery.running
                  ? t("timeline.autoRetryingNow")
                  : t("timeline.autoRetryCountdown", { seconds: autoRecovery.remainingSec, attempt: autoRecovery.attempt, max: autoRecovery.maxAttempts }) }}</span>
                <button v-if="!autoRecovery.running" type="button" class="ui-button" data-variant="ghost" data-size="xs" @click="emit('cancelAutoRecovery')">{{ t("timeline.cancelAutoRetry") }}</button>
              </span>
              <button v-if="!running && quotable && entry.row.turnEnd === continuableTurn" type="button" class="ui-button" data-variant="secondary" data-size="sm" @click="emit('retry')"><Play aria-hidden="true" />{{ t("timeline.continue") }}</button>
            </div>
            <div v-else-if="entry.row.kind === 'compaction'" class="timeline-compaction" :data-state="entry.row.state">
              <div class="compaction-divider-line">
                <span aria-hidden="true" />
                <component
                  :is="compactionHasDetails(entry.row) ? 'button' : 'div'"
                  class="compaction-divider-label"
                  :type="compactionHasDetails(entry.row) ? 'button' : undefined"
                  :aria-expanded="compactionHasDetails(entry.row) ? expandedCompactions[entry.row.key] === true : undefined"
                  :aria-label="shown(compactionLabel(entry.row))"
                  @click="compactionHasDetails(entry.row) && toggleCompaction(entry.row.key)"
                >
                  <LoaderCircle v-if="entry.row.state === 'running'" :size="13" class="is-spinning" aria-hidden="true" />
                  <CircleCheck v-else-if="entry.row.state === 'completed'" :size="13" class="is-compaction-ok" aria-hidden="true" />
                  <CircleX v-else-if="entry.row.state === 'failed'" :size="13" class="is-warning" aria-hidden="true" />
                  <Ban v-else :size="13" class="is-warning" aria-hidden="true" />
                  <span :class="{ 'is-running': entry.row.state === 'running' }" data-find>{{ shown(compactionLabel(entry.row)) }}</span>
                  <ChevronRight v-if="compactionHasDetails(entry.row)" :size="12" :class="{ 'is-open': expandedCompactions[entry.row.key] === true }" aria-hidden="true" />
                </component>
                <span aria-hidden="true" />
              </div>
              <div v-if="expandedCompactions[entry.row.key] === true && compactionHasDetails(entry.row)" class="compaction-panel">
                <p v-if="compactionTokens(entry.row)" class="compaction-panel-code">{{ compactionTokens(entry.row) }}</p>
                <p v-if="entry.row.strategy" class="compaction-panel-note">{{ shown(t("timeline.compaction.strategy", { strategy: entry.row.strategy })) }}</p>
                <p v-if="entry.row.trigger" class="compaction-panel-note">{{ shown(t("timeline.compaction.trigger", { trigger: compactionTriggerLabel(entry.row.trigger) })) }}</p>
                <p v-if="entry.row.entriesReplaced !== undefined" class="compaction-panel-note">{{ t("timeline.compaction.entries", { count: entry.row.entriesReplaced }) }}</p>
                <p v-if="entry.row.durationMs !== undefined" class="compaction-panel-note">{{ t("timeline.compaction.duration", { duration: formatElapsedSeconds(entry.row.durationMs, locale) }) }}</p>
                <p v-if="entry.row.reason" class="compaction-panel-text">{{ shown(entry.row.reason) }}</p>
                <p v-if="entry.row.error" class="compaction-panel-text">{{ shown(entry.row.error) }}</p>
              </div>
            </div>
            <div v-else-if="entry.row.kind === 'intelligence-audit'" class="timeline-audit" :data-stage="entry.row.stage">
              <div class="compaction-divider-line">
                <span aria-hidden="true" />
                <button
                  type="button"
                  class="compaction-divider-label"
                  :aria-expanded="expandedAudits[entry.row.key] === true"
                  :aria-label="auditLabel(entry.row)"
                  @click="toggleAudit(entry.row.key)"
                >
                  <ShieldAlert v-if="entry.row.stage === 'verification-gate'" :size="13" class="is-warning" aria-hidden="true" />
                  <Sparkles v-else :size="13" class="is-audit-critic" aria-hidden="true" />
                  <span data-find>{{ auditLabel(entry.row) }}</span>
                  <ChevronRight :size="12" :class="{ 'is-open': expandedAudits[entry.row.key] === true }" aria-hidden="true" />
                </button>
                <span aria-hidden="true" />
              </div>
              <div v-if="expandedAudits[entry.row.key] === true" class="compaction-panel audit-panel">
                <button
                  type="button"
                  class="ui-icon-button audit-panel-copy"
                  data-variant="ghost"
                  data-size="xs"
                  :aria-label="t('timeline.audit.copy')"
                  v-tooltip="t('timeline.audit.copy')"
                  @click="copyAuditRow(entry.row)"
                >
                  <Check v-if="copiedAudit === entry.row.key" class="is-copied" aria-hidden="true" />
                  <Copy v-else aria-hidden="true" />
                </button>
                <ol v-if="entry.row.items.length > 0" class="audit-items">
                  <li v-for="(item, idx) in entry.row.items" :key="idx" class="compaction-panel-text" data-find>{{ shown(item) }}</li>
                </ol>
                <p v-else class="compaction-panel-text" data-find>{{ shown(entry.row.body) }}</p>
              </div>
            </div>
            <TimelineShellRun v-else-if="entry.row.kind === 'shell'" :command="entry.row.command" :output="entry.row.output" :outcome="entry.row" :session-id="sessionId" :cwd="shellCwd" :reveal="find.revealedShell.value?.key === entry.row.key ? find.revealedShell.value.seq : undefined" />
            <div v-else-if="entry.row.kind === 'turn-summary'" class="turn-summary" :data-latest="item.index === count - 1 || undefined">
              <span v-for="footer in [footerOf(entry.row.key)]" :key="entry.row.key" class="turn-footer">
                <span class="turn-footer-actions">
                  <button v-if="footer.reply !== undefined" class="ui-icon-button" data-variant="ghost" data-size="sm" type="button" v-tooltip="t('message.copyMarkdown')" :aria-label="t('message.copyMarkdown')" @click="copyReply(entry.row.key, footer.reply)">
                    <Check v-if="copiedTurn === entry.row.key" class="is-copied" aria-hidden="true" />
                    <Copy v-else aria-hidden="true" />
                  </button>
                  <button v-if="footer.reply !== undefined && variant !== 'panel' && hasReplyCodeBlocks(footer.reply)" class="ui-icon-button" data-variant="ghost" data-size="sm" type="button" v-tooltip="t('message.copyCodeBlocks')" :aria-label="t('message.copyCodeBlocks')" @click="openTurnCopyPicker(footer.reply)">
                    <Code2 aria-hidden="true" />
                  </button>
                  <button v-if="forkable" class="ui-icon-button" data-variant="ghost" data-size="sm" type="button" v-tooltip="t('timeline.forkHere')" :aria-label="t('timeline.forkHere')" @click="emit('fork', entry.row.sequence)">
                    <GitFork aria-hidden="true" />
                  </button>
                  <RetryMenu v-if="retryTurn !== undefined && footer.promptKey !== undefined" :retry="retryTurn" :prompt-key="footer.promptKey" />
                  <button v-if="pinnable && footer.prompt !== undefined" class="ui-icon-button" data-variant="ghost" data-size="sm" type="button" :aria-pressed="chapters.has(footer.prompt)" v-tooltip="t(chapters.has(footer.prompt) ? 'timeline.unpinChapter' : 'timeline.pinChapter')" :aria-label="t(chapters.has(footer.prompt) ? 'timeline.unpinChapter' : 'timeline.pinChapter')" @click="panes.toggleChapter(sessionId!, footer.prompt)">
                    <Pin :class="{ 'is-pinned': chapters.has(footer.prompt) }" aria-hidden="true" />
                  </button>
                  <button v-if="speechAvailable && footer.reply !== undefined" class="ui-icon-button" data-variant="ghost" data-size="sm" type="button" :aria-pressed="reading === entry.row.key" v-tooltip="t(reading === entry.row.key ? 'timeline.stopReading' : 'timeline.readAloud')" :aria-label="t(reading === entry.row.key ? 'timeline.stopReading' : 'timeline.readAloud')" @click="readAloud(entry.row.key, footer.reply)">
                    <Square v-if="reading === entry.row.key" aria-hidden="true" />
                    <Volume2 v-else aria-hidden="true" />
                  </button>
                </span>
                <time class="turn-footer-time" :datetime="new Date(entry.row.at).toISOString()" v-tooltip="turnTimeDetail(entry.row)">{{ turnTime(entry.row.at) }}</time>
                <span v-if="entry.row.durationMs !== undefined" class="turn-footer-duration">{{ workedFor(entry.row.durationMs) }}</span>
                <button v-if="entry.row.usage !== undefined" type="button" class="turn-footer-cache" :data-tone="cachePillTone(entry.row.usage)" :disabled="!detailAvailable" v-tooltip="turnUsageDetail(entry.row)" @click="openTurnDetails">{{ cachePillText(entry.row.usage) }}</button>
                <span v-if="turnCostText(entry.row)" class="turn-footer-cost" v-tooltip="turnUsageDetail(entry.row)">{{ turnCostText(entry.row) }}</span>
                <span v-if="turnThinkingText(entry.row)" class="turn-footer-thinking" v-tooltip="turnUsageDetail(entry.row)">{{ turnThinkingText(entry.row) }}</span>
              </span>
              <button v-if="fileChanges && entry.row.files > 0" type="button" class="timeline-turn-files" @click="emit('changes', entry.row.turnId)">
                <FileDiff :size="14" aria-hidden="true" />
                <span>{{ t("timeline.turnFiles", { count: entry.row.files }, entry.row.files) }}</span>
              </button>
              <span v-if="nextSteps && !running && entry.row.files > 0 && item.index === count - 1" class="turn-next-steps">
                <button type="button" class="ui-button" data-variant="secondary" data-size="sm" @click="emit('review')">{{ t("timeline.reviewChanges") }}</button>
                <button type="button" class="ui-button" data-variant="secondary" data-size="sm" @click="emit('commit')">{{ t("timeline.commitChanges") }}</button>
              </span>
              <TurnDeliverables :files="entry.row.deliveries ?? []" :reply="footerOf(entry.row.key).reply" />
            </div>
            <p v-else-if="entry.row.kind === 'loop-ended'" class="timeline-notice">{{ shown(loopEndedWords(entry.row.reason, entry.row.note, t)) }}</p>
            <p v-else-if="entry.row.kind === 'budget'" class="timeline-notice">{{ shown(budgetNoticeWords(entry.row, t)) }}</p>
            <p v-else-if="entry.row.kind === 'files-rewound'" class="timeline-notice">{{ t("timeline.filesRewound", { count: entry.row.count }, entry.row.count) }}</p>
            <p v-else class="timeline-notice">{{ t("timeline.noticeStopped") }}</p>
          </template>
        </div>
      </div>
      <div v-if="shellRuns?.length" class="timeline-shell-runs">
        <TimelineShellRun
          v-for="run in shellRuns"
          :key="run.runId"
          :command="run.command"
          :output="run.output"
          :outcome="run.result"
          :private="run.mode === 'private'"
          :stopping="run.stopping"
          :error="run.error ?? (run.result?.recordError === undefined ? undefined : t('shell.notRecorded', { reason: run.result.recordError }))"
          :session-id="sessionId"
          :cwd="shellCwd"
          dismissible
          @stop="emit('stopShell', run.runId)"
          @dismiss="emit('dismissShell', run.runId)"
        />
      </div>
      <div v-if="running && (retryNote !== undefined || !thinkingVisibleAtBottom)" class="processing-row" role="status"><LoaderCircle :size="14" class="is-spinning" aria-hidden="true" /><span v-if="retryNote" class="processing-retry" v-tooltip="shown(retryNote.message) || undefined">{{ retryNote.reason }}</span><span v-else class="processing-label">{{ activeStatus }}</span><span class="processing-meta" aria-hidden="true"><template v-if="retryNote">{{ retryNote.wait }} · </template>{{ elapsed }}<template v-if="liveTelemetry"> · <span class="processing-telemetry">{{ liveTelemetry }}</span></template><template v-if="interruptible"> · {{ t("work.interruptHint") }}</template></span></div>
      <div v-else-if="!running && criticActive" class="processing-row processing-critic" role="status"><Sparkles :size="14" class="is-critic-pulse" aria-hidden="true" /><span class="processing-label">{{ criticActive.phase === "escalation" ? t("timeline.escalationRunning") : criticActive.filesCount && criticActive.filesCount > 0 ? t("timeline.criticRunningFiles", { count: criticActive.filesCount }, criticActive.filesCount) : t("timeline.criticRunning") }}<template v-if="criticActive.model"> · {{ criticActive.model }}</template></span><span v-if="criticElapsed" class="processing-meta" aria-hidden="true">{{ criticElapsed }}</span><button v-if="interruptible" type="button" class="ui-button processing-skip-critic" data-variant="ghost" data-size="xs" @click="emit('skipCritic')">{{ t("timeline.skipReview") }}</button></div>
    </div>
    <nav v-if="showRail" class="timeline-rail" :data-find="findOpen || undefined" :style="{ height: `${railHeight}px` }" :aria-label="t('timeline.rail')">
      <TimelineContents v-if="markers.length >= RAIL_MIN_MARKERS || contents.length > 0" ref="contentsRef" :entries="markers" :pinned="pinnedSequences" :current="currentMarker" @jump="jumpToMarker" />
      <button
        v-for="(marker, position) in displayedMarkers"
        :key="marker.key"
        type="button"
        class="timeline-marker"
        :data-current="marker.key === currentMarker || undefined"
        :data-chapter="chapters.has(marker.sequence) || undefined"
        :data-kind="marker.chapter ? 'chapter' : undefined"
        :data-align="displayedMarkers.length > 1 && position / (displayedMarkers.length - 1) > 0.65 ? 'bottom' : undefined"
        :style="{ top: `${displayedMarkers.length > 1 ? (position / (displayedMarkers.length - 1)) * 100 : 0}%` }"
        :aria-label="marker.chapter ? t('timeline.chapterMarker', { title: shown(marker.prompt) }) : shown(marker.prompt)"
        @click="jumpToMarker(marker)"
      >
        <span class="timeline-marker-card">
          <span v-if="marker.chapter" class="timeline-marker-eyebrow">{{ t("timeline.chapter") }}</span>
          <span class="timeline-marker-prompt">{{ shown(marker.prompt) }}</span>
          <span v-if="marker.reply" class="timeline-marker-reply">{{ shown(marker.reply) }}</span>
        </span>
      </button>
    </nav>
    <MessageContextMenu ref="messageMenu" :quotable="quotable" :branchable="branchable === true" :rewindable="rewindable === true" :editable="edit !== undefined && editBlocked === undefined" @quote="emit('quote', $event)" @branch="(text, cut) => emit('branch', text, cut)" @rewind="emit('rewind', $event)" @edit="userRows.get($event.key)?.startEdit()" />
    <ImagePreviewDialog ref="imagePreview" :label="t('message.viewImage')" :alt="t('message.image')" />
    <Transition name="quote-pill">
      <div v-if="quotePill" ref="quoteBar" class="quote-pill" :data-placement="quotePill.below ? 'below' : 'above'" :style="quotePillStyle" role="toolbar" :aria-label="t('timeline.selectionActions')">
        <button v-if="quotable" type="button" class="ui-button quote-pill-action" data-variant="primary" data-size="xs" @mousedown.prevent @click="quoteSelectedText">
          <TextQuote aria-hidden="true" />{{ t("timeline.quoteSelection") }}
        </button>
        <button v-if="asideAvailable" type="button" class="ui-button quote-pill-action" data-variant="secondary" data-size="xs" @mousedown.prevent @click="askAsideSelectedText">
          <MessageSquarePlus aria-hidden="true" />{{ t("timeline.askAsideSelection") }}
        </button>
        <button type="button" class="ui-button quote-pill-action" data-variant="secondary" data-size="xs" @mousedown.prevent @click="copySelectedText">
          <Copy aria-hidden="true" />{{ t("timeline.copy") }}
        </button>
      </div>
    </Transition>
    <Transition name="jump-latest" mode="out-in">
      <button v-if="!following && (running || unseenCount > 0)" class="ui-button jump-latest jump-latest-pill" :class="{ 'is-unread': unseenCount > 0 }" data-variant="secondary" data-size="sm" type="button" :aria-label="unseenCount > 0 ? t('timeline.newArrivals', { count: unseenCount }, unseenCount) : t('timeline.scrollToBottom')" v-tooltip="t('timeline.scrollToBottom')" @click="jumpToLatest">
        <span v-if="running" class="status-dot" data-state="running" aria-hidden="true" />
        <span v-if="unseenCount > 0" class="jump-latest-count">{{ t("timeline.newArrivals", { count: unseenCount }, unseenCount) }}</span>
        <span v-else>{{ t("timeline.streamingJump") }}</span>
        <ArrowDown aria-hidden="true" />
      </button>
      <button v-else-if="!following" class="ui-icon-button jump-latest" data-variant="secondary" data-size="md" type="button" :aria-label="t('timeline.scrollToBottom')" v-tooltip="t('timeline.scrollToBottom')" @click="jumpToLatest">
        <ChevronDown aria-hidden="true" />
      </button>
    </Transition>
  </div>
</template>

<style scoped>
.timeline-older-anchor { position: relative; z-index: 3; height: 0; }
.timeline-older { position: absolute; top: var(--space-2); left: 50%; display: inline-flex; align-items: center; gap: var(--space-2); margin: 0; padding: var(--space-1) var(--space-2) var(--space-1) var(--space-3); border: 1px solid var(--border); border-radius: var(--radius-pill); background: var(--card); box-shadow: var(--shadow-pop); color: var(--muted-foreground); font-size: var(--text-sm); white-space: nowrap; transform: translateX(-50%); animation: ui-reveal-in var(--duration-fast) var(--ease-out) both; }
.timeline-older:has(> svg) { padding-right: var(--space-3); }
.timeline-older > svg { width: 14px; height: 14px; flex: none; }
/* The find bar holds the top right corner: the note goes below it. */
.timeline-older[data-find] { top: calc(var(--space-2) + 48px); }
/* The rail sits at the transcript's right edge, centered; its markers stretch leftward on hover and
   hover cards open leftward inside the transcript. A narrow transcript widens its right padding. */
.timeline-shell[data-rail] > .timeline { padding-right: max(clamp(var(--space-3), 4vw, var(--space-12)), 48px); }
.timeline-rail { position: absolute; top: 50%; right: var(--space-3); z-index: 2; width: 26px; max-height: calc(100% - 128px); transform: translateY(-50%); }
/* The find bar holds the top right corner: move the rail down and shorten it so its contents button and top ticks clear the bar. */
.timeline-rail[data-find] { top: calc(50% + 28px); max-height: calc(100% - 176px); }
.timeline-marker { position: absolute; right: 0; left: auto; width: 12px; height: 2px; padding: 0; border: 0; border-radius: 1px; background: var(--muted-foreground); opacity: 0.4; cursor: pointer; transition: width var(--duration-hover) var(--ease-out), opacity var(--duration-hover) ease, background-color var(--duration-hover) ease; }
.timeline-marker::before { position: absolute; inset: -5px -4px; content: ""; }
.timeline-marker[data-current] { width: 16px; opacity: 0.9; }
.timeline-marker[data-chapter] { background: var(--primary); opacity: 0.9; }
/* A chapter the model marked is the rail's major tick: longer and darker than a message's. */
.timeline-marker[data-kind="chapter"] { width: 18px; background: var(--foreground); opacity: 0.55; }
.timeline-marker[data-kind="chapter"][data-current] { width: 20px; opacity: 0.9; }
.timeline-marker:hover, .timeline-marker:focus-visible { width: 20px; background: var(--foreground); opacity: 1; }
.timeline-marker[data-kind="chapter"]:is(:hover, :focus-visible) { width: 24px; }
.timeline-marker-card { position: absolute; top: -10px; right: 20px; left: auto; display: none; width: 280px; max-width: min(280px, calc(100vw - 80px)); max-height: 160px; overflow: hidden; padding: var(--space-2) var(--space-3); border: 1px solid var(--border); border-radius: var(--radius-lg); background: var(--card); box-shadow: var(--shadow-sm); font-size: var(--text-xs); text-align: left; pointer-events: none; transform-origin: right center; --popover-enter-x: 6px; --popover-enter-y: 0; }
.timeline-marker[data-align="bottom"] .timeline-marker-card { top: auto; bottom: -10px; }
.timeline-marker:hover .timeline-marker-card, .timeline-marker:focus-visible .timeline-marker-card { display: grid; gap: var(--space-1); animation: ui-popover-in var(--duration-fast) var(--ease-spring) both; }
.timeline-marker-prompt { display: -webkit-box; overflow: hidden; -webkit-line-clamp: 3; -webkit-box-orient: vertical; color: var(--foreground); }
.timeline-marker-reply { display: -webkit-box; overflow: hidden; -webkit-line-clamp: 2; -webkit-box-orient: vertical; color: var(--muted-foreground); }
.timeline-marker-eyebrow { color: var(--muted-foreground); font-size: var(--text-2xs); font-weight: var(--weight-medium); letter-spacing: 0.04em; text-transform: uppercase; }
.timeline-marker[data-kind="chapter"] .timeline-marker-prompt { font-weight: var(--weight-medium); }
.timeline-turn-files { display: inline-flex; width: auto; max-width: 100%; height: var(--control-sm); flex: none; align-items: center; justify-content: center; gap: 6px; padding: 0 var(--space-2); border: 1px solid color-mix(in oklab, var(--border) 80%, transparent); border-radius: var(--radius-pill); background: color-mix(in oklab, var(--muted) 55%, transparent); color: var(--muted-foreground); font: inherit; font-size: var(--text-sm); line-height: 1.2; cursor: pointer; transition: background-color var(--duration-hover) ease, border-color var(--duration-hover) ease, color var(--duration-hover) ease, transform var(--duration-press) var(--ease-out); }
.timeline-turn-files:hover { border-color: var(--border-strong); background: var(--hover); color: var(--foreground); }
.timeline-turn-files:active { transform: scale(.97); }
.timeline-turn-files:focus-visible { outline: none; box-shadow: var(--focus-ring); }
.timeline-turn-files > svg { flex: none; }
.timeline-turn-files > span { min-width: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.timeline-find-anchor { position: relative; z-index: 3; height: 0; }
.timeline-filter-anchor { position: relative; z-index: 2; display: flex; justify-content: center; padding: var(--space-1) var(--space-3) 0; pointer-events: none; }
.timeline-filter-toggle-anchor { position: relative; z-index: 2; height: 0; pointer-events: none; }
.timeline-filter-toggle { position: absolute; top: var(--space-2); right: var(--space-3); pointer-events: auto; color: var(--muted-foreground); opacity: 0.45; transition: opacity var(--duration-hover) ease, background-color var(--duration-hover) ease, color var(--duration-hover) ease; }
.timeline-filter-toggle:is(:hover, :focus-visible) { opacity: 1; color: var(--foreground); }
@media (hover: none) { .timeline-filter-toggle { opacity: 0.85; } }
.timeline-filter-close { flex: none; color: var(--muted-foreground); }
.timeline-filter-bar { display: inline-flex; flex-wrap: wrap; align-items: center; gap: 4px; padding: 3px 6px; border: 1px solid var(--border); border-radius: var(--radius-pill); background: color-mix(in oklab, var(--card) 92%, transparent); box-shadow: var(--shadow-xs); backdrop-filter: blur(8px); pointer-events: auto; }
.timeline-filter-pill { height: 22px; padding: 0 8px; font-size: var(--text-2xs); gap: 4px; }
.timeline-filter-pill .ui-badge { min-width: 16px; height: 16px; padding: 0 4px; font-size: var(--text-2xs); }
.timeline-filter-reset { height: 22px; padding-inline: 8px; font-size: var(--text-2xs); }
.timeline-filter-empty { display: flex; flex-direction: column; align-items: center; gap: var(--space-2); }
.turn-summary { display: flex; min-width: 0; flex-wrap: wrap; align-items: center; gap: var(--space-1) var(--space-3); color: var(--muted-foreground); font-size: var(--text-sm); }
.timeline-compaction .is-compaction-ok { color: var(--success); }
.turn-footer { display: inline-flex; align-items: center; gap: var(--space-1); }
.turn-footer-actions { display: inline-flex; align-items: center; gap: var(--space-1); opacity: 0.42; transition: opacity var(--duration-hover) ease; }
.turn-summary:is(:hover, :focus-within, [data-latest]) .turn-footer-actions { opacity: 1; }
@media (hover: none) {
  .turn-footer-actions { opacity: 1; }
}
.turn-footer-time { margin-left: var(--space-1); font-size: var(--text-xs); white-space: nowrap; }
.turn-footer-duration { font-size: var(--text-xs); white-space: nowrap; }
.turn-footer-duration::before { margin-right: var(--space-1); content: "·"; }
.turn-footer-cost { color: var(--muted-foreground); font-family: var(--font-mono); font-size: var(--text-2xs); font-variant-numeric: tabular-nums; white-space: nowrap; }
.turn-footer-thinking { display: inline-flex; height: 18px; align-items: center; justify-content: center; padding: 0 6px; border: 1px solid color-mix(in oklab, var(--border) 80%, transparent); border-radius: var(--radius-pill); background: color-mix(in oklab, var(--muted) 55%, transparent); color: var(--muted-foreground); font-size: var(--text-2xs); font-variant-numeric: tabular-nums; line-height: 1.15; white-space: nowrap; }
.is-copied { color: var(--success); }
.is-pinned { color: var(--primary); fill: currentColor; }
.turn-next-steps { display: inline-flex; flex-wrap: wrap; gap: var(--space-2); }
.virtual-timeline-row.is-jump-target :deep(.user-bubble) { box-shadow: var(--focus-ring); transition: box-shadow var(--duration-popover) var(--ease-out); }
.virtual-timeline-row.is-jump-target :deep(.timeline-row[data-role="assistant"]) { box-shadow: var(--focus-ring); border-radius: var(--radius-lg); transition: box-shadow var(--duration-popover) var(--ease-out); }

.jump-latest-enter-active, .jump-latest-leave-active { transition: opacity var(--duration-hover) var(--ease-out), transform var(--duration-hover) var(--ease-out); }
.jump-latest-enter-from, .jump-latest-leave-to { opacity: 0; transform: translateY(4px); }
.jump-latest-count { font-variant-numeric: tabular-nums; }
.quote-pill { position: absolute; z-index: var(--z-popover); display: flex; align-items: center; gap: 3px; padding: 3px; border: 1px solid color-mix(in oklab, var(--primary) 35%, var(--border)); border-radius: var(--radius-pill); background: var(--card); box-shadow: var(--shadow-pop); transform: translate(-50%, -100%); }
.quote-pill[data-placement="below"] { transform: translate(-50%, 0); }
.quote-pill-action { border-radius: var(--radius-pill); white-space: nowrap; }
.quote-pill-action > svg { width: 12px; height: 12px; }
.quote-pill-enter-active, .quote-pill-leave-active { transition: opacity var(--duration-hover) var(--ease-out); }
.quote-pill-enter-from, .quote-pill-leave-to { opacity: 0; }
.jump-latest-pill.is-unread[data-variant] { border-color: color-mix(in oklab, var(--primary) 45%, var(--border)); background: color-mix(in oklab, var(--primary) 12%, var(--card)); color: var(--primary-ink); }
.jump-latest-pill.is-unread[data-variant]:hover:not(:disabled) { border-color: var(--primary); background: color-mix(in oklab, var(--primary) 16%, var(--card)); }
@media (prefers-reduced-motion: reduce) {
  .jump-latest-enter-active, .jump-latest-leave-active, .quote-pill-enter-active, .quote-pill-leave-active, .timeline-marker, .timeline-turn-files, .turn-footer-actions { transition: none; }
  .timeline-turn-files:active { transform: none; }
  .timeline-older, .timeline-marker:hover .timeline-marker-card, .timeline-marker:focus-visible .timeline-marker-card { animation: none; }
}
.error-heading { display: flex; flex-wrap: wrap; align-items: flex-start; gap: var(--space-2); text-align: start; }
.error-copy-block { display: grid; flex: 1 1 16rem; min-width: 0; gap: 2px; }
.error-hint { margin: 0; color: var(--muted-foreground); font-size: var(--text-xs); line-height: var(--leading-snug); }
.error-actions { display: inline-flex; flex: none; flex-wrap: wrap; align-items: center; gap: var(--space-1); margin-inline-start: auto; }
.error-actions > .error-copy { flex: none; color: var(--muted-foreground); }
.error-auto-recovery { display: inline-flex; align-items: center; gap: var(--space-1); padding: 2px var(--space-2); border: 1px solid color-mix(in oklab, var(--primary) 26%, var(--border)); border-radius: var(--radius-pill); background: var(--primary-soft); color: var(--primary-ink); font-size: var(--text-xs); font-variant-numeric: tabular-nums; }
.error-auto-recovery .is-spinning { color: var(--primary); }
.processing-telemetry { font-family: var(--font-mono); font-size: var(--text-xs); font-variant-numeric: tabular-nums; }
/* A turn Lacus cut off: the dashed notice, its words leading and "Continue" at the end. */
.interrupted-row { display: flex; flex-wrap: wrap; align-items: center; gap: var(--space-2); text-align: start; }
.interrupted-row > span { flex: 1 1 16rem; min-width: 0; }
.interrupted-row > .ui-button { margin-inline-start: auto; }
.stream-failure-detail { margin-top: var(--space-2); color: var(--muted-foreground); }
.stream-failure-detail p { margin: var(--space-1) 0 0; overflow-wrap: anywhere; }
</style>
